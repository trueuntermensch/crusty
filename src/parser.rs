// src/parser.rs - C99-ish parser with symbol table
use crate::ast::*;
use crate::backend::Target;
use crate::lexer::Tok;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn collect_mutated_syms_expr(e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Assign(_, l, r) => {
            if let Expr::Ident(s) = l.as_ref() { out.insert(*s); }
            collect_mutated_syms_expr(l, out);
            collect_mutated_syms_expr(r, out);
        }
        Expr::IncDec { e, .. } => {
            if let Expr::Ident(s) = e.as_ref() { out.insert(*s); }
            collect_mutated_syms_expr(e, out);
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            if let Expr::Ident(s) = inner.as_ref() { out.insert(*s); }
            collect_mutated_syms_expr(inner, out);
        }
        Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) | Expr::ComplexPart { e: a, .. } => {
            collect_mutated_syms_expr(a, out);
        }
        Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
            collect_mutated_syms_expr(a, out);
            collect_mutated_syms_expr(b, out);
        }
        Expr::Cond(c, a, b) => {
            collect_mutated_syms_expr(c, out);
            collect_mutated_syms_expr(a, out);
            collect_mutated_syms_expr(b, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_mutated_syms_expr(callee, out);
            for a in args { collect_mutated_syms_expr(a, out); }
        }
        Expr::Comma(v) => { for x in v { collect_mutated_syms_expr(x, out); } }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es { collect_mutated_syms_expr(&en.value, out); }
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts { collect_mutated_syms_stmt(s, out); }
            collect_mutated_syms_expr(value, out);
        }
        _ => {}
    }
}

fn collect_mutated_syms_stmt(s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::Decl(vars) => {
            for vd in vars {
                if let Some(i) = &vd.init { collect_mutated_syms_expr(i, out); }
            }
        }
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => collect_mutated_syms_expr(e, out),
        Stmt::If { cond, then, els } => {
            collect_mutated_syms_expr(cond, out);
            collect_mutated_syms_stmt(then, out);
            if let Some(e) = els { collect_mutated_syms_stmt(e, out); }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_mutated_syms_expr(cond, out);
            collect_mutated_syms_stmt(body, out);
        }
        Stmt::For { init, cond, step, body } => {
            if let Some(i) = init { collect_mutated_syms_stmt(i, out); }
            if let Some(c) = cond { collect_mutated_syms_expr(c, out); }
            if let Some(st) = step { collect_mutated_syms_expr(st, out); }
            collect_mutated_syms_stmt(body, out);
        }
        Stmt::Switch { tag, cases } => {
            collect_mutated_syms_expr(tag, out);
            for c in cases { collect_mutated_syms_stmt(&c.body, out); }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v { collect_mutated_syms_stmt(st, out); }
        }
        Stmt::Label { body, .. } => collect_mutated_syms_stmt(body, out),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            for o in outputs {
                if let Expr::Ident(sym) = o.expr.as_ref() { out.insert(*sym); }
                collect_mutated_syms_expr(&o.expr, out);
            }
            for i in inputs { collect_mutated_syms_expr(&i.expr, out); }
        }
        _ => {}
    }
}

fn collect_used_syms_expr(e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Ident(s) => { out.insert(*s); }
        Expr::Assign(op, l, r) => {
            if *op != AssignOp::Set {
                collect_used_syms_expr(l, out);
            } else if !matches!(l.as_ref(), Expr::Ident(_)) {
                collect_used_syms_expr(l, out);
            }
            collect_used_syms_expr(r, out);
        }
        Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
            collect_used_syms_expr(a, out);
            collect_used_syms_expr(b, out);
        }
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::Field(a, _)
        | Expr::PtrField(a, _)
        | Expr::IncDec { e: a, .. }
        | Expr::ComplexPart { e: a, .. } => collect_used_syms_expr(a, out),
        Expr::Cond(c, a, b) => {
            collect_used_syms_expr(c, out);
            collect_used_syms_expr(a, out);
            collect_used_syms_expr(b, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_used_syms_expr(callee, out);
            for a in args { collect_used_syms_expr(a, out); }
        }
        Expr::Comma(v) => {
            for x in v { collect_used_syms_expr(x, out); }
        }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es { collect_used_syms_expr(&en.value, out); }
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts { collect_used_syms_stmt(s, out); }
            collect_used_syms_expr(value, out);
        }
        _ => {}
    }
}

fn collect_used_syms_stmt(s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::Decl(vars) => {
            for vd in vars {
                if let Some(i) = &vd.init { collect_used_syms_expr(i, out); }
            }
        }
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => collect_used_syms_expr(e, out),
        Stmt::If { cond, then, els } => {
            collect_used_syms_expr(cond, out);
            collect_used_syms_stmt(then, out);
            if let Some(e) = els { collect_used_syms_stmt(e, out); }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_used_syms_expr(cond, out);
            collect_used_syms_stmt(body, out);
        }
        Stmt::For { init, cond, step, body } => {
            if let Some(i) = init { collect_used_syms_stmt(i, out); }
            if let Some(c) = cond { collect_used_syms_expr(c, out); }
            if let Some(st) = step { collect_used_syms_expr(st, out); }
            collect_used_syms_stmt(body, out);
        }
        Stmt::Switch { tag, cases } => {
            collect_used_syms_expr(tag, out);
            for c in cases { collect_used_syms_stmt(&c.body, out); }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v { collect_used_syms_stmt(st, out); }
        }
        Stmt::Label { body, .. } => collect_used_syms_stmt(body, out),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            for o in outputs { collect_used_syms_expr(&o.expr, out); }
            for i in inputs { collect_used_syms_expr(&i.expr, out); }
        }
        _ => {}
    }
}

fn collect_local_decls_stmt(s: &Stmt, out: &mut Vec<(SymId, u32)>) {
    let mut line = 1u32;
    fn rec(s: &Stmt, line: &mut u32, out: &mut Vec<(SymId, u32)>) {
        match s {
            Stmt::Loc { line: l, .. } => *line = *l,
            Stmt::Decl(vars) => {
                for vd in vars { out.push((vd.sym, *line)); }
            }
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                for st in v { rec(st, line, out); }
            }
            Stmt::If { then, els, .. } => {
                rec(then, line, out);
                if let Some(e) = els { rec(e, line, out); }
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Label { body, .. } => rec(body, line, out),
            Stmt::For { init, body, .. } => {
                if let Some(i) = init { rec(i, line, out); }
                rec(body, line, out);
            }
            Stmt::Switch { cases, .. } => {
                for c in cases { rec(&c.body, line, out); }
            }
            _ => {}
        }
    }
    rec(s, &mut line, out);
}

fn subst_sym_const_expr(e: Expr, map: &HashMap<SymId, Expr>) -> Expr {
    match e {
        Expr::Ident(s) => map.get(&s).cloned().unwrap_or(Expr::Ident(s)),
        Expr::UnaryOp(UnOp::Addr, inner) => match *inner {
            Expr::UnaryOp(UnOp::Deref, ptr) => subst_sym_const_expr(*ptr, map),
            other => Expr::UnaryOp(UnOp::Addr, Box::new(subst_sym_const_expr(other, map))),
        },
        Expr::Cast(to, inner) => Expr::Cast(to, Box::new(subst_sym_const_expr(*inner, map))),
        Expr::Qual(q, inner) => Expr::Qual(q, Box::new(subst_sym_const_expr(*inner, map))),
        other => other,
    }
}

fn subst_sym_const_in_calls_expr(e: Expr, map: &HashMap<SymId, Expr>) -> Expr {
    match e {
        Expr::Call { callee, args, ret_buf } => Expr::Call {
            callee: Box::new(subst_sym_const_in_calls_expr(*callee, map)),
            args: args.into_iter().map(|a| {
                let a = subst_sym_const_in_calls_expr(a, map);
                subst_sym_const_expr(a, map)
            }).collect(),
            ret_buf,
        },
        Expr::BinOp(op, l, r) => Expr::BinOp(op, Box::new(subst_sym_const_in_calls_expr(*l, map)), Box::new(subst_sym_const_in_calls_expr(*r, map))),
        Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(subst_sym_const_in_calls_expr(*a, map))),
        Expr::Cast(to, a) => Expr::Cast(to, Box::new(subst_sym_const_in_calls_expr(*a, map))),
        Expr::Qual(q, a) => Expr::Qual(q, Box::new(subst_sym_const_in_calls_expr(*a, map))),
        Expr::Cond(c, a, b) => Expr::Cond(
            Box::new(subst_sym_const_in_calls_expr(*c, map)),
            Box::new(subst_sym_const_in_calls_expr(*a, map)),
            Box::new(subst_sym_const_in_calls_expr(*b, map)),
        ),
        Expr::Assign(op, l, r) => Expr::Assign(op, Box::new(subst_sym_const_in_calls_expr(*l, map)), Box::new(subst_sym_const_in_calls_expr(*r, map))),
        Expr::Index(a, b) => Expr::Index(Box::new(subst_sym_const_in_calls_expr(*a, map)), Box::new(subst_sym_const_in_calls_expr(*b, map))),
        Expr::Field(a, n) => Expr::Field(Box::new(subst_sym_const_in_calls_expr(*a, map)), n),
        Expr::PtrField(a, n) => Expr::PtrField(Box::new(subst_sym_const_in_calls_expr(*a, map)), n),
        Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| subst_sym_const_in_calls_expr(x, map)).collect()),
        Expr::InitList(es) => Expr::InitList(es.into_iter().map(|en| InitEntry { designator: en.designator, value: subst_sym_const_in_calls_expr(en.value, map) }).collect()),
        Expr::CompoundLit { sym, entries } => Expr::CompoundLit { sym, entries: entries.into_iter().map(|en| InitEntry { designator: en.designator, value: subst_sym_const_in_calls_expr(en.value, map) }).collect() },
        Expr::StmtExpr { stmts, value } => Expr::StmtExpr { stmts: stmts.into_iter().map(|s| subst_sym_const_in_calls_stmt(s, map)).collect(), value: Box::new(subst_sym_const_in_calls_expr(*value, map)) },
        Expr::BuiltinConstP(a) => Expr::BuiltinConstP(Box::new(subst_sym_const_in_calls_expr(*a, map))),
        other => other,
    }
}

fn subst_sym_const_in_calls_stmt(s: Stmt, map: &HashMap<SymId, Expr>) -> Stmt {
    match s {
        Stmt::Decl(vars) => Stmt::Decl(vars.into_iter().map(|mut vd| { vd.init = vd.init.map(|i| subst_sym_const_in_calls_expr(i, map)); vd }).collect()),
        Stmt::Expr(e) => Stmt::Expr(subst_sym_const_in_calls_expr(e, map)),
        Stmt::Return(e) => Stmt::Return(e.map(|x| subst_sym_const_in_calls_expr(x, map))),
        Stmt::If { cond, then, els } => Stmt::If { cond: subst_sym_const_in_calls_expr(cond, map), then: Box::new(subst_sym_const_in_calls_stmt(*then, map)), els: els.map(|x| Box::new(subst_sym_const_in_calls_stmt(*x, map))) },
        Stmt::While { cond, body } => Stmt::While { cond: subst_sym_const_in_calls_expr(cond, map), body: Box::new(subst_sym_const_in_calls_stmt(*body, map)) },
        Stmt::DoWhile { body, cond } => Stmt::DoWhile { body: Box::new(subst_sym_const_in_calls_stmt(*body, map)), cond: subst_sym_const_in_calls_expr(cond, map) },
        Stmt::For { init, cond, step, body } => Stmt::For {
            init: init.map(|i| Box::new(subst_sym_const_in_calls_stmt(*i, map))),
            cond: cond.map(|c| subst_sym_const_in_calls_expr(c, map)),
            step: step.map(|st| subst_sym_const_in_calls_expr(st, map)),
            body: Box::new(subst_sym_const_in_calls_stmt(*body, map)),
        },
        Stmt::Switch { tag, cases } => Stmt::Switch {
            tag: subst_sym_const_in_calls_expr(tag, map),
            cases: cases.into_iter().map(|c| CaseDef { exprs: c.exprs, is_default: c.is_default, body: subst_sym_const_in_calls_stmt(c.body, map) }).collect(),
        },
        Stmt::Block(v) => Stmt::Block(v.into_iter().map(|st| subst_sym_const_in_calls_stmt(st, map)).collect()),
        Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|st| subst_sym_const_in_calls_stmt(st, map)).collect()),
        Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope { sp_save, stmts: stmts.into_iter().map(|st| subst_sym_const_in_calls_stmt(st, map)).collect() },
        Stmt::Label { name, body } => Stmt::Label { name, body: Box::new(subst_sym_const_in_calls_stmt(*body, map)) },
        other => other,
    }
}

fn subst_rvalue_consts_expr(e: Expr, map: &HashMap<SymId, Expr>) -> Expr {
    match e {
        Expr::Ident(s) => map.get(&s).cloned().unwrap_or(Expr::Ident(s)),
        Expr::Call { callee, args, ret_buf } => Expr::Call {
            callee: Box::new(subst_rvalue_consts_expr(*callee, map)),
            args: args.into_iter().map(|a| subst_rvalue_consts_expr(a, map)).collect(),
            ret_buf,
        },
        Expr::BinOp(op, l, r) => Expr::BinOp(op, Box::new(subst_rvalue_consts_expr(*l, map)), Box::new(subst_rvalue_consts_expr(*r, map))),
        Expr::UnaryOp(UnOp::Addr, a) => match *a {
            Expr::Ident(s) => Expr::UnaryOp(UnOp::Addr, Box::new(Expr::Ident(s))),
            other => Expr::UnaryOp(UnOp::Addr, Box::new(subst_rvalue_consts_expr(other, map))),
        },
        Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(subst_rvalue_consts_expr(*a, map))),
        Expr::Cast(to, a) => Expr::Cast(to, Box::new(subst_rvalue_consts_expr(*a, map))),
        Expr::Qual(q, a) => Expr::Qual(q, Box::new(subst_rvalue_consts_expr(*a, map))),
        Expr::Cond(c, a, b) => Expr::Cond(
            Box::new(subst_rvalue_consts_expr(*c, map)),
            Box::new(subst_rvalue_consts_expr(*a, map)),
            Box::new(subst_rvalue_consts_expr(*b, map)),
        ),
        Expr::Assign(op, l, r) => {
            let nl = match *l {
                Expr::Ident(s) => Expr::Ident(s),
                other => subst_rvalue_consts_expr(other, map),
            };
            Expr::Assign(op, Box::new(nl), Box::new(subst_rvalue_consts_expr(*r, map)))
        }
        Expr::Index(a, b) => Expr::Index(Box::new(subst_rvalue_consts_expr(*a, map)), Box::new(subst_rvalue_consts_expr(*b, map))),
        Expr::Field(a, n) => Expr::Field(Box::new(subst_rvalue_consts_expr(*a, map)), n),
        Expr::PtrField(a, n) => Expr::PtrField(Box::new(subst_rvalue_consts_expr(*a, map)), n),
        Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| subst_rvalue_consts_expr(x, map)).collect()),
        Expr::InitList(es) => Expr::InitList(es.into_iter().map(|en| InitEntry { designator: en.designator, value: subst_rvalue_consts_expr(en.value, map) }).collect()),
        Expr::CompoundLit { sym, entries } => Expr::CompoundLit { sym, entries: entries.into_iter().map(|en| InitEntry { designator: en.designator, value: subst_rvalue_consts_expr(en.value, map) }).collect() },
        Expr::StmtExpr { stmts, value } => Expr::StmtExpr { stmts: stmts.into_iter().map(|s| subst_rvalue_consts_stmt(s, map)).collect(), value: Box::new(subst_rvalue_consts_expr(*value, map)) },
        Expr::BuiltinConstP(a) => Expr::BuiltinConstP(Box::new(subst_rvalue_consts_expr(*a, map))),
        other => other,
    }
}

fn subst_rvalue_consts_stmt(s: Stmt, map: &HashMap<SymId, Expr>) -> Stmt {
    match s {
        Stmt::Decl(vars) => Stmt::Decl(vars.into_iter().map(|mut vd| { vd.init = vd.init.map(|i| subst_rvalue_consts_expr(i, map)); vd }).collect()),
        Stmt::Expr(e) => Stmt::Expr(subst_rvalue_consts_expr(e, map)),
        Stmt::Return(e) => Stmt::Return(e.map(|x| subst_rvalue_consts_expr(x, map))),
        Stmt::If { cond, then, els } => Stmt::If { cond: subst_rvalue_consts_expr(cond, map), then: Box::new(subst_rvalue_consts_stmt(*then, map)), els: els.map(|x| Box::new(subst_rvalue_consts_stmt(*x, map))) },
        Stmt::While { cond, body } => Stmt::While { cond: subst_rvalue_consts_expr(cond, map), body: Box::new(subst_rvalue_consts_stmt(*body, map)) },
        Stmt::DoWhile { body, cond } => Stmt::DoWhile { body: Box::new(subst_rvalue_consts_stmt(*body, map)), cond: subst_rvalue_consts_expr(cond, map) },
        Stmt::For { init, cond, step, body } => Stmt::For {
            init: init.map(|i| Box::new(subst_rvalue_consts_stmt(*i, map))),
            cond: cond.map(|c| subst_rvalue_consts_expr(c, map)),
            step: step.map(|st| subst_rvalue_consts_expr(st, map)),
            body: Box::new(subst_rvalue_consts_stmt(*body, map)),
        },
        Stmt::Switch { tag, cases } => Stmt::Switch {
            tag: subst_rvalue_consts_expr(tag, map),
            cases: cases.into_iter().map(|c| CaseDef { exprs: c.exprs, is_default: c.is_default, body: subst_rvalue_consts_stmt(c.body, map) }).collect(),
        },
        Stmt::Block(v) => Stmt::Block(v.into_iter().map(|st| subst_rvalue_consts_stmt(st, map)).collect()),
        Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|st| subst_rvalue_consts_stmt(st, map)).collect()),
        Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope { sp_save, stmts: stmts.into_iter().map(|st| subst_rvalue_consts_stmt(st, map)).collect() },
        Stmt::Label { name, body } => Stmt::Label { name, body: Box::new(subst_rvalue_consts_stmt(*body, map)) },
        other => other,
    }
}

fn stmt_ends_with_break_or_ret(s: &Stmt) -> bool {
    match s {
        Stmt::Break | Stmt::Return(_) | Stmt::Continue => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().rev().find(|x| !matches!(x, Stmt::Empty | Stmt::Loc { .. })).map_or(false, stmt_ends_with_break_or_ret)
        }
        _ => false,
    }
}

fn stmt_has_label(s: &Stmt) -> bool {
    match s {
        Stmt::Label { .. } | Stmt::CaseLabel(_) => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_label),
        Stmt::If { then, els, .. } => stmt_has_label(then) || els.as_ref().map_or(false, |e| stmt_has_label(e)),
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => stmt_has_label(body),
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_label(&c.body)),
        _ => false,
    }
}

fn stmt_has_break_or_continue(s: &Stmt) -> bool {
    match s {
        Stmt::Break | Stmt::Continue => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_break_or_continue),
        Stmt::If { then, els, .. } => {
            stmt_has_break_or_continue(then) || els.as_ref().map_or(false, |e| stmt_has_break_or_continue(e))
        }
        Stmt::Label { body, .. } => stmt_has_break_or_continue(body),
        _ => false,
    }
}

fn stmt_is_noop(s: &Stmt) -> bool {
    match s {
        Stmt::Empty | Stmt::Loc { .. } => true,
        Stmt::Seq(v) | Stmt::Block(v) => v.iter().all(stmt_is_noop),
        _ => false,
    }
}

pub struct Parser {
    pub toks: Vec<Tok>,
    /// Source span per token (parallel to `toks`).
    pub tok_spans: Vec<crate::lexer::Span>,
    /// Input file name, used in diagnostics.
    pub file_name: String,
    pub pos: usize,
    pub syms: Vec<Sym>,
    pub scopes: Vec<HashMap<String, SymId>>,
    pub types: TypeInterner,
    pub expr_arena: AstArena<Expr>,
    pub stmt_arena: AstArena<Stmt>,
    pub struct_scopes: Vec<HashMap<String, TypeId>>,
    /// C23 fixed-underlying-type enums: tag -> repr type.
    pub enum_scopes: HashMap<String, TypeId>,
    pub funcs: Vec<FuncDef>,
    pub globals: Vec<GlobalVar>,
    pub frame_size: usize,
    pub in_func: bool,
    /// Target architecture for ABI layout (`sizeof`, `_Alignof`, struct layout).
    pub target: crate::backend::Target,
    /// size of `long` in bytes (4 on ILP32 targets such as ARM32)
    pub long_size: usize,
    /// `static` seen by the most recent parse_type_spec call.
    last_static: bool,
    /// `_Thread_local` seen by the most recent parse_type_spec call.
    last_tls: bool,
    /// `_Alignas(N)` seen by the most recent parse_type_spec call.
    pending_align: Option<usize>,
    /// `vector_size(N)` seen in the most recent attribute skip.
    pending_vector: Option<usize>,
    /// `extern` seen by the most recent parse_type_spec call.
    last_extern: bool,
    /// C23 `auto` type deduction seen by the most recent parse_type_spec call.
    last_auto: bool,
    /// C23 `constexpr` seen by the most recent parse_type_spec call.
    last_constexpr: bool,
    /// `inline` seen by the most recent parse_type_spec call.
    last_inline: bool,
    last_register: bool,
    /// `__attribute__((gnu_inline))` seen on the current declaration.
    last_gnu_inline: bool,
    eval_builtin_const_p: bool,
    last_weak: bool,
    last_alias: Option<String>,
    /// `__asm__("sym")` seen on declaration specifiers.
    last_asm_name: Option<String>,
    pub aliases: Vec<(String, String, bool)>,
    pub weak_externs: Vec<String>,
    /// File-scope linkage & type table for redeclaration checks: `(is_static, is_extern, ty)`.
    file_linkage: HashMap<String, (bool, bool, TypeId)>,
    /// `__attribute__((packed))` seen on declaration specifiers.
    pending_packed: bool,
    /// Inline function definitions `(func_idx, is_gnu_inline)` for C99 linkage.
    inline_defs: Vec<(usize, bool)>,
    /// Global names with any non-`inline` or external definition in this TU.
    non_inline_decls: std::collections::HashSet<String>,
    /// Symbols declared `constexpr` (for constness checks).
    constexpr_syms: std::collections::HashSet<SymId>,
    static_counter: usize,
    cur_func: String,
    /// VLA dimension expressions stashed by `parse_suffixes_q`.
    pending_vla: Vec<(SymId, Expr)>,
    /// Headers opened by the preprocessor, with a system-header flag.
    pub deps: Vec<(std::path::PathBuf, bool)>,
    /// Current recursive-descent nesting depth (expressions/statements).
    depth: usize,
    /// `[[gnu::...]]` and `__attribute__((...))` parsed on the current declaration specifiers.
    last_attrs: GnuAttrs,
    /// Union tags/names marked `__attribute__((transparent_union))`.
    transparent_unions: HashSet<String>,
    /// Active `__attribute__((cleanup(fn)))` scopes: `(var_sym, fn_sym)`.
    cleanup_scopes: Vec<Vec<(SymId, SymId)>>,
    /// `cleanup_scopes` depths for `break` and `continue` targets.
    break_depths: Vec<usize>,
    continue_depths: Vec<usize>,
    /// Current `#pragma pack(N)` alignment and stack.
    pack_current: Option<usize>,
    pack_stack: Vec<Option<usize>>,
    /// Active GNU `__label__` local label scopes (`orig_name -> mangled_name`).
    local_label_scopes: Vec<HashMap<String, String>>,
    /// Standard dialect from `-std` (drives feature gating).
    pub std_mode: crate::cpp::StdMode,
    /// Top-level `asm("...")` template strings, emitted verbatim.
    pub top_asm: Vec<String>,
    /// Optimisation level from `-O` (drives AST inlining; folding is always on).
    pub opt_level: u8,
    /// Token positions + types of every parameter list parsed (for
    /// generalized function definitions with parenthesized declarators).
    param_spans: Vec<(usize, Vec<TRef>)>,
    /// When set, parameter symbols are allocated for the parameter list
    /// starting at this token position (function-definition reparse).
    collect_params_at: Option<usize>,
    def_params: Vec<SymId>,
    /// Set when `_Decimal32/_Decimal64/_Decimal128` is referenced in this TU.
    uses_decimal: bool,
    /// Recorded local shadowing events: `(file, line, col, name, shadowed_line)`.
    shadow_warnings: Vec<(String, u32, u32, String, u32)>,
    /// Recorded function declarations/definitions with `()` instead of `(void)`.
    unprototyped_funcs: Vec<(String, u32, u32, String)>,
}

/// Compiler warning configuration (`-Wall`, `-Wextra`, `-Wformat`, `-Wuninitialized`,
/// `-Wshadow`, `-Wconversion`, `-Wstrict-prototypes`, `-w`, `-Wno-*`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WarnOpts {
    pub return_type: bool,
    pub format: bool,
    pub uninitialized: bool,
    pub unused_var: bool,
    pub unused_param: bool,
    pub shadow: bool,
    pub conversion: bool,
    pub strict_prototypes: bool,
    pub suppress_all: bool,
}

impl WarnOpts {
    pub fn wall() -> Self {
        Self {
            return_type: true,
            format: true,
            uninitialized: true,
            unused_var: true,
            ..Self::default()
        }
    }

    pub fn any_enabled(self) -> bool {
        !self.suppress_all
            && (self.return_type
                || self.format
                || self.uninitialized
                || self.unused_var
                || self.unused_param
                || self.shadow
                || self.conversion
                || self.strict_prototypes)
    }

    pub fn apply_flag(&mut self, flag: &str) {
        match flag {
            "-w" => self.suppress_all = true,
            "-Wall" => {
                self.return_type = true;
                self.format = true;
                self.uninitialized = true;
                self.unused_var = true;
            }
            "-Wextra" => {
                self.unused_param = true;
            }
            "-Wreturn-type" => self.return_type = true,
            "-Wno-return-type" => self.return_type = false,
            "-Wformat" => self.format = true,
            "-Wno-format" => self.format = false,
            "-Wuninitialized" | "-Wmaybe-uninitialized" => self.uninitialized = true,
            "-Wno-uninitialized" | "-Wno-maybe-uninitialized" => self.uninitialized = false,
            "-Wunused" => {
                self.unused_var = true;
                self.unused_param = true;
            }
            "-Wno-unused" => {
                self.unused_var = false;
                self.unused_param = false;
            }
            "-Wunused-variable" => self.unused_var = true,
            "-Wno-unused-variable" => self.unused_var = false,
            "-Wunused-parameter" => self.unused_param = true,
            "-Wno-unused-parameter" => self.unused_param = false,
            "-Wshadow" => self.shadow = true,
            "-Wno-shadow" => self.shadow = false,
            "-Wconversion" | "-Wsign-conversion" => self.conversion = true,
            "-Wno-conversion" | "-Wno-sign-conversion" => self.conversion = false,
            "-Wstrict-prototypes" => self.strict_prototypes = true,
            "-Wno-strict-prototypes" => self.strict_prototypes = false,
            _ => {}
        }
    }
}

/// Maximum nesting depth accepted by the recursive-descent parser.
/// Anything deeper is rejected with an error instead of overflowing
/// the host stack.
const MAX_DEPTH: usize = 8192;

#[derive(Default, Clone)]
struct GnuAttrs {
    vector_size: Option<usize>,
    packed: bool,
    aligned: Option<usize>,
    asm_name: Option<String>,
    pub gnu_inline: bool,
    pub weak: bool,
    pub alias: Option<String>,
    pub visibility: Option<String>,
    pub section: Option<String>,
    pub constructor: Option<Option<u32>>,
    pub destructor: Option<Option<u32>>,
    pub always_inline: bool,
    pub noinline: bool,
    pub noreturn: bool,
    pub used: bool,
    pub unused: bool,
    pub deprecated: bool,
    pub warn_unused_result: bool,
    pub transparent_union: bool,
    pub may_alias: bool,
    pub mode: Option<String>,
    pub cleanup: Option<String>,
}

impl GnuAttrs {
    fn merge(&mut self, other: GnuAttrs) {
        if let Some(v) = other.vector_size { self.vector_size = Some(v); }
        self.packed |= other.packed;
        self.gnu_inline |= other.gnu_inline;
        self.weak |= other.weak;
        self.always_inline |= other.always_inline;
        self.noinline |= other.noinline;
        self.noreturn |= other.noreturn;
        self.used |= other.used;
        self.unused |= other.unused;
        self.deprecated |= other.deprecated;
        self.warn_unused_result |= other.warn_unused_result;
        self.transparent_union |= other.transparent_union;
        self.may_alias |= other.may_alias;
        if let Some(a) = other.alias { self.alias = Some(a); }
        if let Some(v) = other.visibility { self.visibility = Some(v); }
        if let Some(s) = other.section { self.section = Some(s); }
        if let Some(c) = other.constructor { self.constructor = Some(c); }
        if let Some(d) = other.destructor { self.destructor = Some(d); }
        if let Some(m) = other.mode { self.mode = Some(m); }
        if let Some(c) = other.cleanup { self.cleanup = Some(c); }
        if let Some(a) = other.aligned {
            self.aligned = Some(self.aligned.map_or(a, |x| x.max(a)));
        }
        if let Some(s) = other.asm_name { self.asm_name = Some(s); }
    }
}

struct ParamList { types: Vec<TRef>, quals: Vec<QNode>, varargs: bool }

/// Slot allocation for inlined temporaries: mirrors `place_local` sizing.
fn alloc_inline_slot(
    frame_next: &mut usize,
    ty: &Type,
    align: Option<usize>,
    target: crate::backend::Target,
) -> usize {
    let nat = align_up(type_size_for(target, ty), 8).max(8);
    let a = align.unwrap_or(8).max(8).max(type_align_for(target, ty));
    *frame_next = align_up(*frame_next, a);
    *frame_next += align_up(nat, a);
    if align.is_some() || a > 8 {
        *frame_next += a;
    }
    *frame_next
}

/// True when the subtree contains something that blocks AST inlining of
/// the enclosing function (compound literals / statement expressions
/// with hidden syms, materialized struct-return calls, direct
/// self-calls), or when the node budget is exceeded.
fn unwrap_single_stmt(s: &Stmt) -> &Stmt {
    match s {
        Stmt::Block(v) if v.len() == 1 => unwrap_single_stmt(&v[0]),
        other => other,
    }
}

fn extract_inline_ret_chain(stmts: &[Stmt]) -> Option<Expr> {
    let clean: Vec<&Stmt> = stmts
        .iter()
        .filter(|s| !matches!(s, Stmt::Empty | Stmt::Loc { .. }))
        .collect();
    if clean.is_empty() {
        return None;
    }
    match unwrap_single_stmt(clean[0]) {
        Stmt::Return(Some(e)) if clean.len() == 1 => Some(e.clone()),
        Stmt::If { cond, then, els: Some(el) } if clean.len() == 1 => {
            if let (Stmt::Return(Some(te)), Stmt::Return(Some(ee))) =
                (unwrap_single_stmt(then), unwrap_single_stmt(el))
            {
                Some(Expr::Cond(
                    Box::new(cond.clone()),
                    Box::new(te.clone()),
                    Box::new(ee.clone()),
                ))
            } else {
                None
            }
        }
        Stmt::If { cond, then, els: None } if clean.len() >= 2 => {
            if let Stmt::Return(Some(te)) = unwrap_single_stmt(then) {
                let tail: Vec<Stmt> = clean[1..].iter().map(|s| (*s).clone()).collect();
                let rest = extract_inline_ret_chain(&tail)?;
                Some(Expr::Cond(
                    Box::new(cond.clone()),
                    Box::new(te.clone()),
                    Box::new(rest),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn extract_inline_body(body: &[Stmt]) -> Option<(&[Stmt], Expr)> {
    extract_inline_body_for(body, false)
}

fn extract_inline_body_for(body: &[Stmt], is_void: bool) -> Option<(&[Stmt], Expr)> {
    let mut split = 0usize;
    while split < body.len() && matches!(body[split], Stmt::Decl(_) | Stmt::Empty | Stmt::Loc { .. }) {
        split += 1;
    }
    if let Some(ret) = extract_inline_ret_chain(&body[split..]) {
        return Some((&body[..split], ret));
    }
    if is_void && body[split..].iter().all(|s| matches!(s, Stmt::Empty | Stmt::Loc { .. } | Stmt::Return(None))) {
        return Some((&body[..split], Expr::Cast(TID_VOID, Box::new(Expr::Int(0)))));
    }
    None
}

fn expr_uses_sym(e: &Expr, target: SymId) -> bool {
    match e {
        Expr::Ident(s) => *s == target,
        Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::IncDec { e: a, .. }
        | Expr::Field(a, _) | Expr::PtrField(a, _) | Expr::ComplexPart { e: a, .. }
        | Expr::VaStart { ap: a, .. } | Expr::VaArg(a, _) | Expr::VaEnd(a) => expr_uses_sym(a, target),
        Expr::BinOp(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b)
        | Expr::VaCopy { dst: a, src: b, .. } => expr_uses_sym(a, target) || expr_uses_sym(b, target),
        Expr::Comma(v) => v.iter().any(|x| expr_uses_sym(x, target)),
        Expr::Cond(c, a, b) => expr_uses_sym(c, target) || expr_uses_sym(a, target) || expr_uses_sym(b, target),
        Expr::Call { callee, args, .. } => {
            expr_uses_sym(callee, target) || args.iter().any(|a| expr_uses_sym(a, target))
        }
        Expr::Sizeof { e: Some(a), .. } | Expr::BuiltinConstP(a) => expr_uses_sym(a, target),
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            es.iter().any(|en| expr_uses_sym(&en.value, target))
        }
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|s| stmt_uses_sym(s, target)) || expr_uses_sym(value, target)
        }
        _ => false,
    }
}

fn stmt_uses_sym(s: &Stmt, target: SymId) -> bool {
    match s {
        Stmt::Decl(vars) => vars.iter().any(|v| v.init.as_ref().map_or(false, |e| expr_uses_sym(e, target))),
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => expr_uses_sym(e, target),
        Stmt::If { cond, then, els } => {
            expr_uses_sym(cond, target) || stmt_uses_sym(then, target) || els.as_ref().map_or(false, |e| stmt_uses_sym(e, target))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            expr_uses_sym(cond, target) || stmt_uses_sym(body, target)
        }
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |x| stmt_uses_sym(x, target))
                || cond.as_ref().map_or(false, |x| expr_uses_sym(x, target))
                || step.as_ref().map_or(false, |x| expr_uses_sym(x, target))
                || stmt_uses_sym(body, target)
        }
        Stmt::Switch { tag, cases } => {
            expr_uses_sym(tag, target) || cases.iter().any(|c| stmt_uses_sym(&c.body, target))
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(|x| stmt_uses_sym(x, target)),
        Stmt::Label { body, .. } => stmt_uses_sym(body, target),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            outputs.iter().any(|o| expr_uses_sym(&o.expr, target))
                || inputs.iter().any(|i| expr_uses_sym(&i.expr, target))
        }
        _ => false,
    }
}

fn scan_stmt_inline(s: &Stmt, self_sym: SymId, count: &mut usize, allow_stmt_expr: bool) -> bool {
    *count += 1;
    if *count > 16384 {
        return true;
    }
    match s {
        Stmt::Block(v) | Stmt::Seq(v) => v.iter().any(|x| scan_stmt_inline(x, self_sym, count, allow_stmt_expr)),
        Stmt::VlaScope { .. } | Stmt::Vla { .. } => true,
        Stmt::Decl(vars) => vars
            .iter()
            .any(|v| v.init.as_ref().map_or(false, |e| scan_expr_inline(e, self_sym, count, allow_stmt_expr))),
        Stmt::Expr(e) => scan_expr_inline(e, self_sym, count, allow_stmt_expr),
        Stmt::If { cond, then, els } => {
            scan_expr_inline(cond, self_sym, count, allow_stmt_expr)
                || scan_stmt_inline(then, self_sym, count, allow_stmt_expr)
                || els.as_ref().map_or(false, |e| scan_stmt_inline(e, self_sym, count, allow_stmt_expr))
        }
        Stmt::While { cond, body } => scan_expr_inline(cond, self_sym, count, allow_stmt_expr) || scan_stmt_inline(body, self_sym, count, allow_stmt_expr),
        Stmt::DoWhile { body, cond } => scan_stmt_inline(body, self_sym, count, allow_stmt_expr) || scan_expr_inline(cond, self_sym, count, allow_stmt_expr),
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |i| scan_stmt_inline(i, self_sym, count, allow_stmt_expr))
                || cond.as_ref().map_or(false, |c| scan_expr_inline(c, self_sym, count, allow_stmt_expr))
                || step.as_ref().map_or(false, |s| scan_expr_inline(s, self_sym, count, allow_stmt_expr))
                || scan_stmt_inline(body, self_sym, count, allow_stmt_expr)
        }
        Stmt::Switch { tag, cases } => {
            scan_expr_inline(tag, self_sym, count, allow_stmt_expr)
                || cases.iter().any(|c| {
                    c.exprs.iter().any(|e| scan_expr_inline(e, self_sym, count, allow_stmt_expr))
                        || scan_stmt_inline(&c.body, self_sym, count, allow_stmt_expr)
                })
        }
        Stmt::Return(e) => e.as_ref().map_or(false, |x| scan_expr_inline(x, self_sym, count, allow_stmt_expr)),
        Stmt::Label { body, .. } => scan_stmt_inline(body, self_sym, count, allow_stmt_expr),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            outputs.iter().any(|o| scan_expr_inline(&o.expr, self_sym, count, allow_stmt_expr))
                || inputs.iter().any(|i| scan_expr_inline(&i.expr, self_sym, count, allow_stmt_expr))
        }
        _ => false,
    }
}

fn scan_expr_inline(e: &Expr, self_sym: SymId, count: &mut usize, allow_stmt_expr: bool) -> bool {
    *count += 1;
    if *count > 16384 {
        return true;
    }
    match e {
        Expr::CompoundLit { entries, .. } => {
            !allow_stmt_expr
                || entries.iter().any(|en| scan_expr_inline(&en.value, self_sym, count, allow_stmt_expr))
        }
        Expr::StmtExpr { stmts, value } => {
            !allow_stmt_expr
                || stmts.iter().any(|s| scan_stmt_inline(s, self_sym, count, allow_stmt_expr))
                || scan_expr_inline(value, self_sym, count, allow_stmt_expr)
        }
        Expr::Call { callee, args, ret_buf } => {
            if ret_buf.is_some() {
                return true;
            }
            if matches!(callee.as_ref(), Expr::Ident(s) if *s == self_sym) {
                return true;
            }
            scan_expr_inline(callee, self_sym, count, allow_stmt_expr)
                || args.iter().any(|a| scan_expr_inline(a, self_sym, count, allow_stmt_expr))
        }
        Expr::BinOp(_, a, b) => scan_expr_inline(a, self_sym, count, allow_stmt_expr) || scan_expr_inline(b, self_sym, count, allow_stmt_expr),
        Expr::UnaryOp(_, a) => scan_expr_inline(a, self_sym, count, allow_stmt_expr),
        Expr::Cast(_, a) | Expr::Qual(_, a) => scan_expr_inline(a, self_sym, count, allow_stmt_expr),
        Expr::Cond(a, b, c) => {
            scan_expr_inline(a, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(b, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(c, self_sym, count, allow_stmt_expr)
        }
        Expr::Assign(_, a, b) => scan_expr_inline(a, self_sym, count, allow_stmt_expr) || scan_expr_inline(b, self_sym, count, allow_stmt_expr),
        Expr::IncDec { e, .. } => scan_expr_inline(e, self_sym, count, allow_stmt_expr),
        Expr::Index(a, b) => scan_expr_inline(a, self_sym, count, allow_stmt_expr) || scan_expr_inline(b, self_sym, count, allow_stmt_expr),
        Expr::Field(a, _) | Expr::PtrField(a, _) => scan_expr_inline(a, self_sym, count, allow_stmt_expr),
        Expr::Comma(v) => v.iter().any(|x| scan_expr_inline(x, self_sym, count, allow_stmt_expr)),
        Expr::InitList(es) => es.iter().any(|en| scan_expr_inline(&en.value, self_sym, count, allow_stmt_expr)),
        Expr::Sizeof { e, .. } => e.as_ref().map_or(false, |x| scan_expr_inline(x, self_sym, count, allow_stmt_expr)),
        Expr::BuiltinConstP(a) => scan_expr_inline(a, self_sym, count, allow_stmt_expr),
        Expr::ComplexLit { re, im, .. } => scan_expr_inline(re, self_sym, count, allow_stmt_expr) || scan_expr_inline(im, self_sym, count, allow_stmt_expr),
        Expr::ComplexPart { e, .. } => scan_expr_inline(e, self_sym, count, allow_stmt_expr),
        Expr::AtomicOp { ptr, val, expected, .. } => {
            scan_expr_inline(ptr, self_sym, count, allow_stmt_expr)
                || val.as_ref().map_or(false, |x| scan_expr_inline(x, self_sym, count, allow_stmt_expr))
                || expected.as_ref().map_or(false, |x| scan_expr_inline(x, self_sym, count, allow_stmt_expr))
        }
        Expr::VaArg(ap, _) => scan_expr_inline(ap, self_sym, count, allow_stmt_expr),
        _ => false,
    }
}

impl Parser {
    pub fn intern_ty(&mut self, ty: Type) -> TypeId {
        self.types.intern(ty)
    }

    pub fn ty(&self, id: TypeId) -> &Type {
        self.types.ty(id)
    }

    pub fn tref(&self, id: TypeId) -> &TRef {
        self.types.get(id)
    }

    pub fn sym_ty(&self, sym: SymId) -> &Type {
        self.types.ty(self.syms[sym].ty)
    }

    pub fn new(src: String) -> Result<Parser, String> {
        Self::new_file(src, None)
    }

    pub fn new_file(src: String, this_file: Option<std::path::PathBuf>) -> Result<Parser, String> {
        Self::new_with_includes(src, this_file, vec![])
    }

    pub fn new_with_includes(src: String, this_file: Option<std::path::PathBuf>, include_dirs: Vec<std::path::PathBuf>) -> Result<Parser, String> {
        Self::new_with_options(src, this_file, include_dirs, vec![], vec![], crate::backend::Target::X86_64, vec![], crate::cpp::StdMode::default_permissive())
    }

    /// Like `new_with_includes`, but applies command-line `-D`/`-U` first.
    /// `target` selects predefined macros and `long` width; `forced_includes`
    /// are the `-include` files processed before the main source.
    pub fn new_with_options(
        src: String,
        this_file: Option<std::path::PathBuf>,
        include_dirs: Vec<std::path::PathBuf>,
        defines: Vec<(String, String)>,
        undefs: Vec<String>,
        target: crate::backend::Target,
        forced_includes: Vec<std::path::PathBuf>,
        std_mode: crate::cpp::StdMode,
    ) -> Result<Parser, String> {
        let mut pp = crate::cpp::Cpp::with_target_and_std(include_dirs, target, std_mode);
        pp.set_forced_includes(forced_includes);
        for (n, v) in &defines { pp.define(n, v); }
        for n in &undefs { pp.undef(n); }
        let src = pp.run(&src, this_file.as_deref())?;
        let deps = pp.deps().to_vec();
        let file_name = this_file.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        Self::new_from_preprocessed(src, file_name, deps, target, std_mode)
    }

    pub fn new_from_preprocessed(
        src: String,
        file_name: String,
        deps: Vec<(std::path::PathBuf, bool)>,
        target: crate::backend::Target,
        std_mode: crate::cpp::StdMode,
    ) -> Result<Parser, String> {
        let (toks, tok_spans) = crate::lexer::Lexer::lex_with_spans(&src)?;
        Ok(Parser {
            toks,
            tok_spans,
            file_name,
            pos: 0,
            syms: vec![],
            scopes: vec![HashMap::new()],
            types: TypeInterner::new(),
            expr_arena: AstArena::default(),
            stmt_arena: AstArena::default(),
            struct_scopes: vec![HashMap::new()],
            enum_scopes: HashMap::new(),
            funcs: vec![],
            globals: vec![],
            frame_size: 0,
            in_func: false,
            target,
            long_size: if matches!(target, crate::backend::Target::Arm | crate::backend::Target::X86) { 4 } else { 8 },
            last_static: false,
            last_tls: false,
            pending_align: None,
            pending_vector: None,
            last_extern: false,
            last_auto: false,
            last_constexpr: false,
            last_inline: false,
            last_register: false,
            last_gnu_inline: false,
            eval_builtin_const_p: false,
            last_weak: false,
            last_alias: None,
            last_asm_name: None,
            aliases: Vec::new(),
            weak_externs: Vec::new(),
            file_linkage: HashMap::new(),
            pending_packed: false,
            inline_defs: vec![],
            non_inline_decls: std::collections::HashSet::new(),
            constexpr_syms: std::collections::HashSet::new(),
            static_counter: 0,
            cur_func: String::new(),
            pending_vla: Vec::new(),
            deps,
            depth: 0,
            last_attrs: GnuAttrs::default(),
            transparent_unions: HashSet::new(),
            cleanup_scopes: Vec::new(),
            break_depths: Vec::new(),
            continue_depths: Vec::new(),
            pack_current: None,
            pack_stack: Vec::new(),
            local_label_scopes: Vec::new(),
            std_mode,
            top_asm: vec![],
            opt_level: 2,
            param_spans: vec![],
            collect_params_at: None,
            def_params: vec![],
            uses_decimal: false,
            shadow_warnings: vec![],
            unprototyped_funcs: vec![],
        })
    }

    /// Gate a standard-spelled feature on the selected `-std` level.
    /// GNU modes and the permissive default allow everything; the
    /// `__`-prefixed GNU spellings are not gated (implementation namespace).
    fn require_std(&self, min_rank: u8, feat: &str) -> Result<(), String> {
        if self.std_mode.allows(min_rank) {
            Ok(())
        } else {
            Err(format!("{} requires a newer C standard than -std={} provides", feat, self.std_mode.label()))
        }
    }

    // ---------- token helpers ----------
    pub fn cur(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn advance(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() { self.pos += 1; }
        t
    }
    fn is_punct(&self, s: &str) -> bool {
        matches!(self.cur(), Some(Tok::Punct(p)) if p == s)
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.cur(), Some(Tok::Ident(s)) if s == kw)
    }
    fn expect_punct(&mut self, s: &str) -> Result<(), String> {
        if self.is_punct(s) {
            self.advance();
            Ok(())
        } else {
            if std::env::var_os("CRUSTY_DEBUG").is_some() {
                let lo = self.pos.saturating_sub(25);
                let hi = (self.pos + 25).min(self.toks.len());
                eprintln!("expect_punct({:?}) at {}: {:?}", s, self.pos, &self.toks[lo..hi]);
            }
            Err(format!("expected '{}', found {:?}", s, self.cur()))
        }
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        match self.advance() {
            Some(Tok::Ident(s)) => Ok(s),
            other => Err(format!("expected identifier, found {:?}", other)),
        }
    }
    fn at_end(&self) -> bool { self.pos >= self.toks.len() }

    fn is_cpp(&self) -> bool {
        #[cfg(feature = "cxx")]
        {
            crusty_cxx::is_cxx_filename(&self.file_name)
        }
        #[cfg(not(feature = "cxx"))]
        {
            false
        }
    }
    pub fn type_size(&self, ty: &Type) -> usize {
        type_size_for(self.target, ty)
    }
    pub fn type_align(&self, ty: &Type) -> usize {
        type_align_for(self.target, ty)
    }
    fn compute_layout(&self, fields: &[StructField], is_union: bool, packed: bool) -> Vec<FieldLayout> {
        compute_layout_for(self.target, fields, is_union, packed)
    }
    fn struct_return_mem(&self, ty: &Type) -> bool {
        struct_return_mem_for(self.target, ty)
    }

    // ---------- symbols ----------
    fn lookup(&self, name: &str) -> Option<SymId> {
        for s in self.scopes.iter().rev() {
            if let Some(id) = s.get(name) { return Some(*id); }
        }
        None
    }
    fn define(&mut self, name: &str, ty: Type, is_global: bool) -> SymId {
        let tid = self.intern_ty(ty);
        let id = self.syms.len();
        self.syms.push(Sym {
            name: name.to_string(),
            ty: tid,
            slot: None,
            is_func: false,
            is_typedef: false,
            is_global,
            defined: false,
            const_value: None,
            align: None,
            tls: false,
            qnode: QNode::default(),
            asm_name: None,
            is_vla: false,
            is_weak: false,
            visibility: None,
            section: None,
            is_noreturn: false,
            is_register: false,
            decl_line: self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1),
        });
        let (dline, dcol) = self
            .tok_spans
            .get(self.pos)
            .map(|s| (s.line as u32, s.col as u32))
            .unwrap_or((1, 1));
        if !name.is_empty() && !is_global && self.scopes.len() > 1 {
            for scope in self.scopes[..self.scopes.len() - 1].iter().rev() {
                if let Some(&old_id) = scope.get(name) {
                    if !self.syms[old_id].is_typedef && !self.syms[old_id].is_func {
                        self.shadow_warnings.push((
                            self.file_name.clone(),
                            dline,
                            dcol,
                            name.to_string(),
                            self.syms[old_id].decl_line,
                        ));
                        break;
                    }
                }
            }
        }
        self.scopes.last_mut().unwrap().insert(name.to_string(), id);
        id
    }
    fn typedef_of_q(&self, name: &str) -> Option<(Type, QNode, Option<usize>)> {
        let id = self.lookup(name)?;
        if self.syms[id].is_typedef {
            Some((
                self.resolve_ty(self.ty(self.syms[id].ty)),
                self.syms[id].qnode.clone(),
                self.syms[id].align,
            ))
        } else {
            None
        }
    }
    fn struct_lookup(&self, name: &str) -> Option<&Type> {
        self.struct_scopes.iter().rev()
            .find_map(|m| m.get(name).copied())
            .map(|id| self.ty(id))
    }

    /// Resolve a `struct S` reference that was parsed before S's definition
    /// became visible (e.g. a member declared while S was only forward-
    /// declared).  Without this, `sizeof(*p)` would see the placeholder
    /// 8-byte incomplete type.
    pub fn resolve_ty(&self, ty: &Type) -> Type {
        match ty {
            Type::Struct { name: Some(n), fields: None, align: ref_align, packed: ref_packed, .. } => {
                match self.struct_lookup(n) {
                    Some(Type::Struct { fields: Some(f), is_union, align, packed, .. }) => {
                        let merged = match (*align, *ref_align) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                        Type::Struct {
                            name: Some(n.clone()),
                            fields: Some(f.clone()),
                            is_union: *is_union,
                            align: merged,
                            packed: *packed || *ref_packed,
                        }
                    }
                    _ => ty.clone(),
                }
            }
            Type::Array(e, n) => Type::Array(Rc::new(self.resolve_ty(e)), *n),
            Type::Vla(e, d) => Type::Vla(Rc::new(self.resolve_ty(e)), *d),
            _ => ty.clone(),
        }
    }
    fn va_list_type(&self) -> Type {
        match self.target {
            Target::X86_64 => Type::Array(Rc::new(Type::Ptr(Rc::new(Type::Void))), Some(3)),
            Target::Aarch64 => Type::Array(Rc::new(Type::Ptr(Rc::new(Type::Void))), Some(4)),
            Target::RiscV64 | Target::LoongArch64 | Target::Ppc64 | Target::Arm | Target::X86 => Type::Ptr(Rc::new(Type::Void)),
        }
    }
    fn va_area_bytes(&self) -> usize {
        match self.target {
            Target::X86_64 => 176,
            Target::Aarch64 => 192,
            Target::RiscV64 | Target::LoongArch64 | Target::Ppc64 | Target::Arm | Target::X86 => 1,
        }
    }
    fn type_size_expr(&self, ty: &Type) -> Expr {
        match ty {
            Type::Vla(elem, dim) => Expr::BinOp(
                BinOp::Mul,
                Box::new(Expr::Cast(TID_I64, Box::new(Expr::Ident(*dim)))),
                Box::new(self.type_size_expr(elem)),
            ),
            Type::Array(elem, Some(n)) if crate::ast::type_has_vla(elem) => Expr::BinOp(
                BinOp::Mul,
                Box::new(Expr::Int(*n as i64)),
                Box::new(self.type_size_expr(elem)),
            ),
            other => Expr::Int(self.type_size(&self.resolve_ty(other)) as i64),
        }
    }
    fn define_struct(&mut self, name: &str, ty: Type, also_typedef: bool) {
        let tid = self.intern_ty(ty.clone());
        self.struct_scopes.last_mut().unwrap().insert(name.to_string(), tid);
        // In C, struct/union tags live in their own namespace separate from
        // variables, functions, and typedefs. Bare tag lookup without `struct`
        // is only allowed for C++ `class` or C++ source files.
        if also_typedef || self.is_cpp() {
            let id = self.define(name, ty, false);
            self.syms[id].is_typedef = true;
        }
    }
    fn define_outer(&mut self, name: &str, ty: Type) -> SymId {
        let tid = self.intern_ty(ty);
        let idx = self.scopes.len().saturating_sub(2);
        if let Some(&prev_id) = self.scopes[idx].get(name) {
            if self.syms[prev_id].is_func {
                self.syms[prev_id].ty = tid;
                return prev_id;
            }
        }
        let id = self.syms.len();
        self.syms.push(Sym {
            name: name.to_string(),
            ty: tid,
            slot: None,
            is_func: false,
            is_typedef: false,
            is_global: true,
            defined: false,
            const_value: None,
            align: None,
            tls: false,
            qnode: QNode::default(),
            asm_name: None,
            is_vla: false,
            is_weak: false,
            visibility: None,
            section: None,
            is_noreturn: false,
            is_register: false,
            decl_line: self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1),
        });
        self.scopes[idx].insert(name.to_string(), id);
        id
    }

    fn alloc_local(&mut self, name: &str, ty: Type) -> SymId {
        self.alloc_local_aligned(name, ty, None)
    }

    fn alloc_local_aligned(&mut self, name: &str, ty: Type, align: Option<usize>) -> SymId {
        let sym = self.define(name, ty.clone(), false);
        self.place_local(sym, ty, align);
        sym
    }

    /// Compound literal with static storage duration (file scope, or
    /// inside a static object's initializer): a real .data object.
    fn alloc_static_compound(&mut self, ty: Type, entries: Vec<InitEntry>) -> SymId {
        self.static_counter += 1;
        let name = format!(".Lcompound{}", self.static_counter);
        let sym = self.define(&name, ty, true);
        self.syms[sym].defined = true;
        self.globals.push(GlobalVar {
            sym,
            init: Some(Expr::InitList(entries)),
            is_static: true,
            tls: false,
        });
        sym
    }

    /// Give an already-defined local its stack slot (used when the name must be
    /// visible inside its own initializer, e.g. `T *p = alloc(sizeof(*p))`).
    fn place_local(&mut self, sym: SymId, ty: Type, align: Option<usize>) {
        let nat = align_up(self.type_size(&ty), 8).max(8);
        // Effective alignment: explicit _Alignas, at least 8, and at least
        // the type's natural alignment (covers struct-level _Alignas types).
        // Only the 16-byte stack alignment is guaranteed by the frame setup;
        // wider implicit object alignment (e.g. 32/64-byte vector types) is
        // capped on the stack so aligned and plain local_addr() agree.
        let natural = self.type_align(&ty);
        let eff_align = match align { Some(a) => a.max(8), None => natural.min(16).max(8) };
        let a = align.unwrap_or(8).max(8).max(eff_align);
        let sym_align = if align.is_some() || a > 8 { Some(a) } else { None };
        self.frame_size = align_up(self.frame_size, a);
        self.frame_size += align_up(nat, a);
        if sym_align.is_some() { self.frame_size += a; } // room to align down
        self.syms[sym].ty = self.intern_ty(ty);
        self.syms[sym].slot = Some(self.frame_size);
        self.syms[sym].align = sym_align;
    }

    /// Location (`file:line:col`) of the current token, for diagnostics.
    pub fn cur_loc(&self) -> String {
        let sp = self.tok_spans.get(self.pos)
            .or_else(|| self.tok_spans.last());
        match sp {
            Some(sp) if !self.file_name.is_empty() =>
                format!("{}:{}:{}", self.file_name, sp.line, sp.col),
            Some(sp) => format!("line {}, column {}", sp.line, sp.col),
            None => self.file_name.clone(),
        }
    }

    // ---------- top level ----------
    pub fn parse_program(&mut self) -> Result<(), String> {
        match self.parse_program_inner() {
            Ok(()) => Ok(()),
            Err(e) => {
                let loc = self.cur_loc();
                if loc.is_empty() { Err(e) } else { Err(format!("{} (at {})", e, loc)) }
            }
        }
    }

    fn consume_pragmas(&mut self) {
        while let Some(Tok::Ident(kw)) = self.cur().cloned() {
            match kw.as_str() {
                "__crusty_pragma_pack" => {
                    self.advance();
                    if self.is_punct("(") {
                        self.advance();
                        let mut toks = Vec::new();
                        let mut depth = 1i32;
                        while !self.at_end() && depth > 0 {
                            if self.is_punct("(") { depth += 1; }
                            else if self.is_punct(")") {
                                depth -= 1;
                                if depth == 0 { self.advance(); break; }
                            }
                            if let Some(t) = self.cur().cloned() { toks.push(t); }
                            self.advance();
                        }
                        if toks.is_empty() {
                            self.pack_current = None;
                        } else {
                            let is_push = matches!(toks.first(), Some(Tok::Ident(s)) if s == "push");
                            let is_pop = matches!(toks.first(), Some(Tok::Ident(s)) if s == "pop");
                            let num = toks.iter().rev().find_map(|t| match t {
                                Tok::Int(v) if *v > 0 && (*v as usize).is_power_of_two() => Some(*v as usize),
                                Tok::UInt(v) if *v > 0 && (*v as usize).is_power_of_two() => Some(*v as usize),
                                _ => None,
                            });
                            if is_push {
                                self.pack_stack.push(self.pack_current);
                                if let Some(n) = num {
                                    self.pack_current = Some(n);
                                }
                            } else if is_pop {
                                self.pack_current = self.pack_stack.pop().flatten();
                            } else if let Some(n) = num {
                                self.pack_current = Some(n);
                            }
                        }
                    }
                }
                "__crusty_pragma_weak" => {
                    self.advance();
                    if self.is_punct("(") {
                        self.advance();
                        let mut toks = Vec::new();
                        let mut depth = 1i32;
                        while !self.at_end() && depth > 0 {
                            if self.is_punct("(") { depth += 1; }
                            else if self.is_punct(")") {
                                depth -= 1;
                                if depth == 0 { self.advance(); break; }
                            }
                            if let Some(t) = self.cur().cloned() { toks.push(t); }
                            self.advance();
                        }
                        if toks.len() == 3 && toks[1] == Tok::Punct("=".into()) {
                            if let (Tok::Ident(a), Tok::Ident(b)) = (&toks[0], &toks[2]) {
                                self.aliases.push((a.clone(), b.clone(), true));
                            }
                        } else if let Some(Tok::Ident(s)) = toks.first() {
                            self.weak_externs.push(s.clone());
                            if let Some(&id) = self.scopes[0].get(s) {
                                self.syms[id].is_weak = true;
                            }
                        }
                    }
                }
                "__crusty_pragma_ctrl" => {
                    self.advance();
                    self.skip_attr_parens();
                }
                _ => break,
            }
        }
    }

    fn parse_program_inner(&mut self) -> Result<(), String> {
        while !self.at_end() {
            self.consume_pragmas();
            if self.at_end() { break; }
            if self.is_punct(";") { self.advance(); continue; }
            self.parse_item()?;
        }
        // Tentative definitions (`static const T tab[];` followed by an
        // initialised definition) must only produce one symbol, as GCC does.
        // Symbols are looked up by name because a redefinition allocates a
        // fresh SymId.
        let names: Vec<String> = self.globals.iter().map(|g| self.syms[g.sym].link_name().to_string()).collect();
        let initialized: HashSet<&str> = self.globals.iter().zip(&names)
            .filter(|(g, _)| g.init.is_some()).map(|(_, n)| n.as_str()).collect();
        let mut emitted: HashSet<String> = HashSet::new();
        let mut keep = vec![true; self.globals.len()];
        for (i, g) in self.globals.iter().enumerate() {
            if g.init.is_some() { continue; }
            if initialized.contains(names[i].as_str()) || !emitted.insert(names[i].clone()) {
                keep[i] = false;
            }
        }
        let mut idx = 0;
        self.globals.retain(|_| { let k = keep[idx]; idx += 1; k });
        // Resolve C99 `inline` linkage: pure inline definitions (no external
        // declaration or non-gnu_inline `extern inline` in this TU) emit with
        // internal linkage so shared header helpers link cleanly across TUs.
        for &(fidx, gnu_inline) in &self.inline_defs {
            let lname = self.funcs[fidx].name.clone();
            if gnu_inline || !self.non_inline_decls.contains(&lname) {
                self.funcs[fidx].is_static = true;
            }
        }
        if self.uses_decimal {
            self.inject_decimal_rt()?;
        }
        if self.opt_level >= 1 {
            self.fold_program();
        }
        self.inline_program();
        self.eval_builtin_const_p = true;
        if self.opt_level >= 1 {
            self.fold_program();
        }
        self.check_program()?;
        Ok(())
    }

    /// Lazily parse self-contained BID runtime helpers into this TU so
    /// `_Decimal32/64/128` programs have zero `libgcc` dependency.
    fn inject_decimal_rt(&mut self) -> Result<(), String> {
        let (rt_toks, rt_spans) = crate::lexer::Lexer::lex_with_spans(crate::decimal_rt::DECIMAL_RT_C)?;
        let saved_toks = std::mem::replace(&mut self.toks, rt_toks);
        let saved_spans = std::mem::replace(&mut self.tok_spans, rt_spans);
        let saved_pos = std::mem::replace(&mut self.pos, 0);
        let saved_file = std::mem::replace(&mut self.file_name, "<decimal_rt>".to_string());
        let res = (|| {
            while !self.at_end() {
                if self.is_punct(";") { self.advance(); continue; }
                self.parse_item()?;
            }
            Ok(())
        })();
        self.toks = saved_toks;
        self.tok_spans = saved_spans;
        self.pos = saved_pos;
        self.file_name = saved_file;
        res
    }

    pub fn collect_warnings(&self) -> Vec<String> {
        self.collect_warnings_with(WarnOpts::wall())
    }

    pub fn collect_warnings_with(&self, opts: WarnOpts) -> Vec<String> {
        let mut out = Vec::new();
        if !opts.any_enabled() {
            return out;
        }
        if opts.shadow {
            for (file, line, col, name, old_line) in &self.shadow_warnings {
                out.push(format!(
                    "{}:{}:{}: declaration of '{}' shadows a previous local (line {}) [-Wshadow]",
                    file, line, col, name, old_line
                ));
            }
        }
        if opts.strict_prototypes {
            for (file, line, col, name) in &self.unprototyped_funcs {
                out.push(format!(
                    "{}:{}:{}: function declaration '{}' isn't a prototype [-Wstrict-prototypes]",
                    file, line, col, name
                ));
            }
        }
        for f in &self.funcs {
            let fs = &self.syms[f.sym];
            if !fs.defined || f.body.is_empty() { continue; }
            if opts.return_type && !matches!(self.ty(f.ret), Type::Void) && !fs.is_noreturn && f.name != "main" {
                let ends_ret = matches!(f.body.last(), Some(Stmt::Return(_)));
                if !ends_ret {
                    out.push(format!(
                        "{}:{}:1: in function '{}': control may reach end of non-void function [-Wreturn-type]",
                        self.file_name, f.line, f.name
                    ));
                }
            }
            if opts.unused_var || opts.unused_param {
                let mut used = HashSet::new();
                for st in &f.body {
                    collect_used_syms_stmt(st, &mut used);
                }
                if opts.unused_param {
                    for &p in &f.params {
                        let ps = &self.syms[p];
                        if !ps.name.is_empty() && !used.contains(&p) {
                            out.push(format!(
                                "{}:{}:1: in function '{}': unused parameter '{}' [-Wunused-parameter]",
                                self.file_name, ps.decl_line, f.name, ps.name
                            ));
                        }
                    }
                }
                if opts.unused_var {
                    let mut locals = Vec::new();
                    for st in &f.body {
                        collect_local_decls_stmt(st, &mut locals);
                    }
                    for (sym, line) in locals {
                        let ls = &self.syms[sym];
                        if !ls.name.is_empty() && !ls.is_global && !used.contains(&sym) {
                            out.push(format!(
                                "{}:{}:1: in function '{}': unused variable '{}' [-Wunused-variable]",
                                self.file_name, line, f.name, ls.name
                            ));
                        }
                    }
                }
            }
            if opts.uninitialized {
                let mut uninit: HashSet<SymId> = HashSet::new();
                let mut cur_loc = (f.line, 1u32);
                for st in &f.body {
                    self.check_uninit_stmt(st, &mut uninit, &mut cur_loc, &mut out);
                }
            }
            if opts.format || opts.conversion {
                let mut cur_loc = (f.line, 1u32);
                for st in &f.body {
                    self.check_expr_warnings_stmt(st, self.ty(f.ret), opts, &mut cur_loc, &mut out);
                }
            }
        }
        out
    }

    fn check_uninit_stmt(
        &self,
        s: &Stmt,
        uninit: &mut HashSet<SymId>,
        loc: &mut (u32, u32),
        out: &mut Vec<String>,
    ) {
        match s {
            Stmt::Loc { line, col } => *loc = (*line, *col),
            Stmt::Decl(vars) => {
                for vd in vars {
                    if let Some(ref init) = vd.init {
                        self.check_uninit_expr(init, uninit, *loc, out);
                        uninit.remove(&vd.sym);
                    } else {
                        let sym = &self.syms[vd.sym];
                        let rty = self.resolve_ty(self.ty(sym.ty));
                        if !sym.is_global
                            && !sym.is_volatile()
                            && !matches!(rty, Type::Array(..) | Type::Struct { .. })
                        {
                            uninit.insert(vd.sym);
                        }
                    }
                }
            }
            Stmt::Expr(e) => self.check_uninit_expr(e, uninit, *loc, out),
            Stmt::Return(Some(e)) => self.check_uninit_expr(e, uninit, *loc, out),
            Stmt::Block(v) | Stmt::Seq(v) => {
                for x in v {
                    self.check_uninit_stmt(x, uninit, loc, out);
                }
            }
            Stmt::If { cond, then, els } => {
                self.check_uninit_expr(cond, uninit, *loc, out);
                let mut mutated = HashSet::new();
                collect_mutated_syms_stmt(then, &mut mutated);
                if let Some(el) = els {
                    collect_mutated_syms_stmt(el, &mut mutated);
                }
                for m in &mutated {
                    uninit.remove(m);
                }
            }
            Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::Switch { .. }
            | Stmt::Label { .. } => {
                let mut mutated = HashSet::new();
                collect_mutated_syms_stmt(s, &mut mutated);
                for m in &mutated {
                    uninit.remove(m);
                }
            }
            _ => {}
        }
    }

    fn check_uninit_expr(
        &self,
        e: &Expr,
        uninit: &mut HashSet<SymId>,
        loc: (u32, u32),
        out: &mut Vec<String>,
    ) {
        match e {
            Expr::Ident(sym) => {
                if uninit.contains(sym) {
                    out.push(format!(
                        "{}:{}:{}: '{}' is used uninitialized [-Wuninitialized]",
                        self.file_name, loc.0, loc.1, self.syms[*sym].name
                    ));
                    uninit.remove(sym);
                }
            }
            Expr::Assign(AssignOp::Set, lhs, rhs) => {
                self.check_uninit_expr(rhs, uninit, loc, out);
                if let Expr::Ident(sym) = lhs.as_ref() {
                    uninit.remove(sym);
                } else {
                    self.check_uninit_expr(lhs, uninit, loc, out);
                }
            }
            Expr::Assign(_, lhs, rhs) | Expr::BinOp(_, lhs, rhs) | Expr::Index(lhs, rhs) => {
                self.check_uninit_expr(lhs, uninit, loc, out);
                self.check_uninit_expr(rhs, uninit, loc, out);
            }
            Expr::UnaryOp(UnOp::Addr, inner) => {
                if let Expr::Ident(sym) = inner.as_ref() {
                    uninit.remove(sym);
                } else {
                    self.check_uninit_expr(inner, uninit, loc, out);
                }
            }
            Expr::IncDec { e: inner, .. } => {
                if let Expr::Ident(sym) = inner.as_ref() {
                    if uninit.contains(sym) {
                        out.push(format!(
                            "{}:{}:{}: '{}' is used uninitialized [-Wuninitialized]",
                            self.file_name, loc.0, loc.1, self.syms[*sym].name
                        ));
                        uninit.remove(sym);
                    }
                } else {
                    self.check_uninit_expr(inner, uninit, loc, out);
                }
            }
            Expr::UnaryOp(_, a)
            | Expr::Cast(_, a)
            | Expr::Qual(_, a)
            | Expr::Field(a, _)
            | Expr::PtrField(a, _) => self.check_uninit_expr(a, uninit, loc, out),
            Expr::Cond(c, t, f) => {
                self.check_uninit_expr(c, uninit, loc, out);
                let mut ut = uninit.clone();
                let mut uf = uninit.clone();
                self.check_uninit_expr(t, &mut ut, loc, out);
                self.check_uninit_expr(f, &mut uf, loc, out);
                uninit.retain(|s| ut.contains(s) && uf.contains(s));
            }
            Expr::Call { callee, args, .. } => {
                self.check_uninit_expr(callee, uninit, loc, out);
                for a in args {
                    self.check_uninit_expr(a, uninit, loc, out);
                }
            }
            Expr::Comma(v) => {
                for x in v {
                    self.check_uninit_expr(x, uninit, loc, out);
                }
            }
            _ => {}
        }
    }

    fn check_expr_warnings_stmt(
        &self,
        s: &Stmt,
        fn_ret: &Type,
        opts: WarnOpts,
        loc: &mut (u32, u32),
        out: &mut Vec<String>,
    ) {
        match s {
            Stmt::Loc { line, col } => *loc = (*line, *col),
            Stmt::Decl(vars) => {
                for vd in vars {
                    if let Some(ref init) = vd.init {
                        self.check_expr_warnings_expr(init, opts, *loc, out);
                        if opts.conversion {
                            self.check_narrowing(self.sym_ty(vd.sym), init, *loc, out);
                        }
                    }
                }
            }
            Stmt::Expr(e) => self.check_expr_warnings_expr(e, opts, *loc, out),
            Stmt::Return(Some(e)) => {
                self.check_expr_warnings_expr(e, opts, *loc, out);
                if opts.conversion {
                    self.check_narrowing(fn_ret, e, *loc, out);
                }
            }
            Stmt::If { cond, then, els } => {
                self.check_expr_warnings_expr(cond, opts, *loc, out);
                self.check_expr_warnings_stmt(then, fn_ret, opts, loc, out);
                if let Some(el) = els {
                    self.check_expr_warnings_stmt(el, fn_ret, opts, loc, out);
                }
            }
            Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                self.check_expr_warnings_expr(cond, opts, *loc, out);
                self.check_expr_warnings_stmt(body, fn_ret, opts, loc, out);
            }
            Stmt::For { init, cond, step, body } => {
                if let Some(i) = init {
                    self.check_expr_warnings_stmt(i, fn_ret, opts, loc, out);
                }
                if let Some(c) = cond {
                    self.check_expr_warnings_expr(c, opts, *loc, out);
                }
                if let Some(st) = step {
                    self.check_expr_warnings_expr(st, opts, *loc, out);
                }
                self.check_expr_warnings_stmt(body, fn_ret, opts, loc, out);
            }
            Stmt::Block(v) | Stmt::Seq(v) => {
                for x in v {
                    self.check_expr_warnings_stmt(x, fn_ret, opts, loc, out);
                }
            }
            Stmt::Switch { tag, cases } => {
                self.check_expr_warnings_expr(tag, opts, *loc, out);
                for c in cases {
                    self.check_expr_warnings_stmt(&c.body, fn_ret, opts, loc, out);
                }
            }
            Stmt::Label { body, .. } => self.check_expr_warnings_stmt(body, fn_ret, opts, loc, out),
            _ => {}
        }
    }

    fn check_expr_warnings_expr(
        &self,
        e: &Expr,
        opts: WarnOpts,
        loc: (u32, u32),
        out: &mut Vec<String>,
    ) {
        match e {
            Expr::Assign(op, lhs, rhs) => {
                self.check_expr_warnings_expr(lhs, opts, loc, out);
                self.check_expr_warnings_expr(rhs, opts, loc, out);
                if opts.conversion && *op == AssignOp::Set {
                    let lty = self.expr_type(lhs);
                    self.check_narrowing(&lty, rhs, loc, out);
                }
            }
            Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
                self.check_expr_warnings_expr(a, opts, loc, out);
                self.check_expr_warnings_expr(b, opts, loc, out);
            }
            Expr::UnaryOp(_, a)
            | Expr::Cast(_, a)
            | Expr::Qual(_, a)
            | Expr::Field(a, _)
            | Expr::PtrField(a, _)
            | Expr::IncDec { e: a, .. } => self.check_expr_warnings_expr(a, opts, loc, out),
            Expr::Cond(c, t, f) => {
                self.check_expr_warnings_expr(c, opts, loc, out);
                self.check_expr_warnings_expr(t, opts, loc, out);
                self.check_expr_warnings_expr(f, opts, loc, out);
            }
            Expr::Comma(v) => {
                for x in v {
                    self.check_expr_warnings_expr(x, opts, loc, out);
                }
            }
            Expr::Call { callee, args, .. } => {
                self.check_expr_warnings_expr(callee, opts, loc, out);
                for a in args {
                    self.check_expr_warnings_expr(a, opts, loc, out);
                }
                if opts.format {
                    if let Expr::Ident(fsym) = callee.as_ref() {
                        let fname = self.syms[*fsym].name.as_str();
                        let fmt_idx = match fname {
                            "printf" | "scanf" => Some(0usize),
                            "fprintf" | "sprintf" | "fscanf" | "sscanf" => Some(1usize),
                            "snprintf" => Some(2usize),
                            _ => None,
                        };
                        if let Some(fi) = fmt_idx {
                            if let Some(Expr::Str(bytes)) = args.get(fi) {
                                self.check_format_args(fname, bytes, &args[fi + 1..], loc, out);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn ty_spelling(ty: &Type) -> String {
        match ty {
            Type::Void => "void".into(),
            Type::Bool => "_Bool".into(),
            Type::I8 => "signed char".into(),
            Type::U8 => "unsigned char".into(),
            Type::I16 => "short".into(),
            Type::U16 => "unsigned short".into(),
            Type::I32 => "int".into(),
            Type::U32 => "unsigned int".into(),
            Type::I64 => "long".into(),
            Type::U64 => "unsigned long".into(),
            Type::F32 => "float".into(),
            Type::F64 => "double".into(),
            Type::F80 => "long double".into(),
            Type::Ptr(p) => format!("{} *", Self::ty_spelling(p)),
            Type::Array(e, _) => format!("{} []", Self::ty_spelling(e)),
            Type::Struct { name: Some(n), .. } => format!("struct {}", n),
            _ => "type".into(),
        }
    }

    fn check_narrowing(&self, dst: &Type, rhs: &Expr, loc: (u32, u32), out: &mut Vec<String>) {
        if matches!(rhs, Expr::Cast(..)) {
            return;
        }
        let d = self.resolve_ty(dst);
        if let Some(iv) = match rhs {
            Expr::Int(v) => Some(*v as i128),
            Expr::UInt(v) => Some(*v as i128),
            Expr::Char(v) => Some(*v as i128),
            _ => None,
        } {
            let fits = match d {
                Type::Bool => iv == 0 || iv == 1,
                Type::I8 => (-128..=127).contains(&iv),
                Type::U8 => (0..=255).contains(&iv),
                Type::I16 => (-32768..=32767).contains(&iv),
                Type::U16 => (0..=65535).contains(&iv),
                Type::I32 => (i32::MIN as i128..=i32::MAX as i128).contains(&iv),
                Type::U32 => (0..=u32::MAX as i128).contains(&iv),
                _ => true,
            };
            if fits {
                return;
            }
        }
        let s = self.resolve_ty(&self.expr_type(rhs));
        let rank = |t: &Type| -> Option<u8> {
            match t {
                Type::Bool => Some(0),
                Type::I8 | Type::U8 => Some(1),
                Type::I16 | Type::U16 => Some(2),
                Type::I32 | Type::U32 => Some(3),
                Type::I64 | Type::U64 => Some(4),
                Type::F32 => Some(5),
                Type::F64 => Some(6),
                Type::F80 => Some(7),
                _ => None,
            }
        };
        let is_float = |t: &Type| matches!(t, Type::F32 | Type::F64 | Type::F80);
        if let (Some(dr), Some(sr)) = (rank(&d), rank(&s)) {
            if sr > dr || (is_float(&s) && !is_float(&d)) {
                out.push(format!(
                    "{}:{}:{}: conversion from '{}' to '{}' may alter value [-Wconversion]",
                    self.file_name,
                    loc.0,
                    loc.1,
                    Self::ty_spelling(&s),
                    Self::ty_spelling(&d)
                ));
            }
        }
    }

    fn check_format_args(
        &self,
        fname: &str,
        fmt_bytes: &[u8],
        vargs: &[Expr],
        loc: (u32, u32),
        out: &mut Vec<String>,
    ) {
        let mut specs: Vec<u8> = Vec::new();
        let mut i = 0usize;
        while i < fmt_bytes.len() {
            if fmt_bytes[i] != b'%' {
                i += 1;
                continue;
            }
            i += 1;
            if i >= fmt_bytes.len() {
                break;
            }
            if fmt_bytes[i] == b'%' {
                i += 1;
                continue;
            }
            while i < fmt_bytes.len() && matches!(fmt_bytes[i], b'-' | b'+' | b' ' | b'#' | b'0') {
                i += 1;
            }
            if i < fmt_bytes.len() && fmt_bytes[i] == b'*' {
                specs.push(b'd');
                i += 1;
            } else {
                while i < fmt_bytes.len() && fmt_bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < fmt_bytes.len() && fmt_bytes[i] == b'.' {
                i += 1;
                if i < fmt_bytes.len() && fmt_bytes[i] == b'*' {
                    specs.push(b'd');
                    i += 1;
                } else {
                    while i < fmt_bytes.len() && fmt_bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            while i < fmt_bytes.len() && matches!(fmt_bytes[i], b'h' | b'l' | b'j' | b'z' | b't' | b'L') {
                i += 1;
            }
            if i < fmt_bytes.len() {
                specs.push(fmt_bytes[i]);
                i += 1;
            }
        }
        if vargs.len() < specs.len() {
            out.push(format!(
                "{}:{}:{}: too few arguments for format '{}' (expected {}, got {}) [-Wformat]",
                self.file_name, loc.0, loc.1, fname, specs.len(), vargs.len()
            ));
        } else if vargs.len() > specs.len() {
            out.push(format!(
                "{}:{}:{}: too many arguments for format '{}' (expected {}, got {}) [-Wformat]",
                self.file_name, loc.0, loc.1, fname, specs.len(), vargs.len()
            ));
        }
        let is_scanf = matches!(fname, "scanf" | "fscanf" | "sscanf");
        for (sp, arg) in specs.iter().zip(vargs.iter()) {
            let aty = self.resolve_ty(&self.expr_type(arg));
            if is_scanf {
                if !matches!(aty, Type::Ptr(_) | Type::Array(..)) {
                    out.push(format!(
                        "{}:{}:{}: format '%{}' in '{}' expects pointer argument, got '{}' [-Wformat]",
                        self.file_name, loc.0, loc.1, *sp as char, fname, Self::ty_spelling(&aty)
                    ));
                }
                continue;
            }
            match sp {
                b's' => {
                    if !matches!(aty, Type::Ptr(_) | Type::Array(..)) {
                        out.push(format!(
                            "{}:{}:{}: format '%s' expects 'char *', got '{}' [-Wformat]",
                            self.file_name, loc.0, loc.1, Self::ty_spelling(&aty)
                        ));
                    }
                }
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'c' => {
                    if !is_int_ty(&aty) {
                        out.push(format!(
                            "{}:{}:{}: format '%{}' expects integer argument, got '{}' [-Wformat]",
                            self.file_name, loc.0, loc.1, *sp as char, Self::ty_spelling(&aty)
                        ));
                    }
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                    if !matches!(aty, Type::F32 | Type::F64 | Type::F80) {
                        out.push(format!(
                            "{}:{}:{}: format '%{}' expects floating-point argument, got '{}' [-Wformat]",
                            self.file_name, loc.0, loc.1, *sp as char, Self::ty_spelling(&aty)
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    // ---------- constant folding / algebraic simplification ----------
    fn fold_program(&mut self) {
        for i in 0..self.globals.len() {
            if let Some(init) = self.globals[i].init.take() {
                let folded_init = self.fold_expr(init);
                let g = &self.globals[i];
                let sym = g.sym;
                if g.is_static
                    && !self.syms[sym].is_volatile()
                    && self.syms[sym].qnode.quals.is_const
                    && is_int_ty(&self.resolve_ty(self.sym_ty(sym)))
                    && self.syms[sym].const_value.is_none()
                {
                    if let Some(v) = self.const_eval_ice(&folded_init) {
                        self.syms[sym].const_value = Some(v);
                    }
                }
                self.globals[i].init = Some(folded_init);
            }
        }
        for i in 0..self.funcs.len() {
            let body = std::mem::take(&mut self.funcs[i].body);
            let mut folded: Vec<Stmt> = self.fold_stmt_list(body);
            let map = self.collect_invariant_local_consts(&folded);
            if !map.is_empty() {
                folded = self.fold_stmt_list(
                    folded
                        .into_iter()
                        .map(|s| subst_rvalue_consts_stmt(s, &map))
                        .collect(),
                );
            }
            self.funcs[i].body = folded;
        }
    }

    fn collect_invariant_local_consts(&self, body: &[Stmt]) -> HashMap<SymId, Expr> {
        let mut init_vals: HashMap<SymId, i64> = HashMap::new();
        let mut bad: HashSet<SymId> = HashSet::new();
        fn scan_decl_stmt(p: &Parser, s: &Stmt, init_vals: &mut HashMap<SymId, i64>, bad: &mut HashSet<SymId>) {
            match s {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        let ty = p.sym_ty(vd.sym);
                        if p.syms[vd.sym].is_global
                            || !is_int_ty(ty)
                            || p.syms[vd.sym].qnode.quals.is_volatile
                        {
                            bad.insert(vd.sym);
                            continue;
                        }
                        if let Some(ref init) = vd.init {
                            if let Some(v) = p.const_eval_ice(init) {
                                if init_vals.insert(vd.sym, v).is_some() {
                                    bad.insert(vd.sym);
                                }
                            } else {
                                bad.insert(vd.sym);
                            }
                        } else {
                            bad.insert(vd.sym);
                        }
                    }
                }
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    for x in v { scan_decl_stmt(p, x, init_vals, bad); }
                }
                Stmt::If { then, els, .. } => {
                    scan_decl_stmt(p, then, init_vals, bad);
                    if let Some(e) = els { scan_decl_stmt(p, e, init_vals, bad); }
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Label { body, .. } => {
                    scan_decl_stmt(p, body, init_vals, bad);
                }
                Stmt::For { init, body, .. } => {
                    if let Some(i) = init { scan_decl_stmt(p, i, init_vals, bad); }
                    scan_decl_stmt(p, body, init_vals, bad);
                }
                Stmt::Switch { cases, .. } => {
                    for c in cases { scan_decl_stmt(p, &c.body, init_vals, bad); }
                }
                _ => {}
            }
        }
        fn check_expr(p: &Parser, e: &Expr, init_vals: &HashMap<SymId, i64>, bad: &mut HashSet<SymId>) {
            match e {
                Expr::Assign(op, l, r) => {
                    if let Expr::Ident(sym) = l.as_ref() {
                        if *op != AssignOp::Set || init_vals.get(sym).copied() != p.const_eval_ice(r) {
                            bad.insert(*sym);
                        }
                    } else {
                        check_expr(p, l, init_vals, bad);
                    }
                    check_expr(p, r, init_vals, bad);
                }
                Expr::IncDec { e, .. } => {
                    if let Expr::Ident(sym) = e.as_ref() { bad.insert(*sym); }
                    check_expr(p, e, init_vals, bad);
                }
                Expr::UnaryOp(UnOp::Addr, inner) => {
                    if let Expr::Ident(sym) = inner.as_ref() { bad.insert(*sym); }
                    check_expr(p, inner, init_vals, bad);
                }
                Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) | Expr::ComplexPart { e: a, .. } => {
                    check_expr(p, a, init_vals, bad);
                }
                Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
                    check_expr(p, a, init_vals, bad);
                    check_expr(p, b, init_vals, bad);
                }
                Expr::Cond(c, a, b) => {
                    check_expr(p, c, init_vals, bad);
                    check_expr(p, a, init_vals, bad);
                    check_expr(p, b, init_vals, bad);
                }
                Expr::Call { callee, args, .. } => {
                    check_expr(p, callee, init_vals, bad);
                    for a in args { check_expr(p, a, init_vals, bad); }
                }
                Expr::Comma(v) => { for x in v { check_expr(p, x, init_vals, bad); } }
                Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                    for en in es { check_expr(p, &en.value, init_vals, bad); }
                }
                Expr::StmtExpr { stmts, value } => {
                    for s in stmts { check_stmt(p, s, init_vals, bad); }
                    check_expr(p, value, init_vals, bad);
                }
                _ => {}
            }
        }
        fn check_stmt(p: &Parser, s: &Stmt, init_vals: &HashMap<SymId, i64>, bad: &mut HashSet<SymId>) {
            match s {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        if let Some(ref i) = vd.init { check_expr(p, i, init_vals, bad); }
                    }
                }
                Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => check_expr(p, e, init_vals, bad),
                Stmt::If { cond, then, els } => {
                    check_expr(p, cond, init_vals, bad);
                    check_stmt(p, then, init_vals, bad);
                    if let Some(e) = els { check_stmt(p, e, init_vals, bad); }
                }
                Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                    check_expr(p, cond, init_vals, bad);
                    check_stmt(p, body, init_vals, bad);
                }
                Stmt::For { init, cond, step, body } => {
                    if let Some(i) = init { check_stmt(p, i, init_vals, bad); }
                    if let Some(c) = cond { check_expr(p, c, init_vals, bad); }
                    if let Some(st) = step { check_expr(p, st, init_vals, bad); }
                    check_stmt(p, body, init_vals, bad);
                }
                Stmt::Switch { tag, cases } => {
                    check_expr(p, tag, init_vals, bad);
                    for c in cases { check_stmt(p, &c.body, init_vals, bad); }
                }
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    for x in v { check_stmt(p, x, init_vals, bad); }
                }
                Stmt::Label { body, .. } => check_stmt(p, body, init_vals, bad),
                Stmt::InlineAsmExt { outputs, inputs, .. } => {
                    for o in outputs {
                        if let Expr::Ident(sym) = o.expr.as_ref() { bad.insert(*sym); }
                        check_expr(p, &o.expr, init_vals, bad);
                    }
                    for i in inputs { check_expr(p, &i.expr, init_vals, bad); }
                }
                _ => {}
            }
        }
        for s in body { scan_decl_stmt(self, s, &mut init_vals, &mut bad); }
        for s in body { check_stmt(self, s, &init_vals, &mut bad); }
        let mut out = HashMap::new();
        for (sym, v) in init_vals {
            if !bad.contains(&sym) {
                let ty = self.syms[sym].ty.clone();
                out.insert(sym, Expr::Cast(ty, Box::new(Expr::Int(v))));
            }
        }
        out
    }

    fn expr_u64_bounds_with(&self, e: &Expr, bounds: &HashMap<SymId, (u64, u64)>) -> Option<(u64, u64)> {
        if let Some(v) = self.const_eval_ice(e) {
            let ty = self.resolve_ty(&self.expr_type(e));
            if is_int_ty(&ty) && (!is_signed_ty(&ty) || v >= 0) {
                return Some((v as u64, v as u64));
            }
            return None;
        }
        match e {
            Expr::Ident(s) => bounds.get(s).copied(),
            Expr::Qual(_, inner) => self.expr_u64_bounds_with(inner, bounds),
            Expr::Cast(to, inner) => {
                let rto = self.resolve_ty(self.ty(*to));
                let (lo, hi) = self.expr_u64_bounds_with(inner, bounds)?;
                match rto {
                    Type::Bool => Some((if hi == 0 { 0 } else if lo > 0 { 1 } else { 0 }, if hi == 0 { 0 } else { 1 })),
                    Type::U8 => if hi <= u8::MAX as u64 { Some((lo, hi)) } else { Some((0, u8::MAX as u64)) },
                    Type::U16 => if hi <= u16::MAX as u64 { Some((lo, hi)) } else { Some((0, u16::MAX as u64)) },
                    Type::U32 => if hi <= u32::MAX as u64 { Some((lo, hi)) } else { Some((0, u32::MAX as u64)) },
                    Type::U64 => Some((lo, hi)),
                    Type::I8 | Type::I16 | Type::I32 | Type::I64 => {
                        let max_pos = match rto {
                            Type::I8 => i8::MAX as u64,
                            Type::I16 => i16::MAX as u64,
                            Type::I32 => i32::MAX as u64,
                            _ => i64::MAX as u64,
                        };
                        if hi <= max_pos { Some((lo, hi)) } else { None }
                    }
                    _ => None,
                }
            }
            Expr::Cond(_, a, b) => {
                let (la, ha) = self.expr_u64_bounds_with(a, bounds)?;
                let (lb, hb) = self.expr_u64_bounds_with(b, bounds)?;
                Some((la.min(lb), ha.max(hb)))
            }
            Expr::BinOp(BinOp::BitOr, a, b) => {
                let (la, ha) = self.expr_u64_bounds_with(a, bounds)?;
                let (lb, hb) = self.expr_u64_bounds_with(b, bounds)?;
                let mask = |v: u64| if v == 0 { 0 } else { u64::MAX >> v.leading_zeros() };
                Some((la | lb, mask(ha) | mask(hb)))
            }
            Expr::BinOp(BinOp::BitAnd, a, b) => {
                if let Some((_la, ha)) = self.expr_u64_bounds_with(a, bounds) {
                    if let Some((_lb, hb)) = self.expr_u64_bounds_with(b, bounds) {
                        return Some((0, ha.min(hb)));
                    }
                    return Some((0, ha));
                }
                if let Some((_, hb)) = self.expr_u64_bounds_with(b, bounds) {
                    return Some((0, hb));
                }
                None
            }
            _ => None,
        }
    }

    fn fold_bounds_expr(&self, e: Expr, bounds: &HashMap<SymId, (u64, u64)>) -> Expr {
        let e = match e {
            Expr::BinOp(op, l, r) => Expr::BinOp(
                op,
                Box::new(self.fold_bounds_expr(*l, bounds)),
                Box::new(self.fold_bounds_expr(*r, bounds)),
            ),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(self.fold_bounds_expr(*a, bounds))),
            Expr::Cast(to, a) => Expr::Cast(to, Box::new(self.fold_bounds_expr(*a, bounds))),
            Expr::Qual(q, a) => Expr::Qual(q, Box::new(self.fold_bounds_expr(*a, bounds))),
            Expr::Cond(a, b, c) => Expr::Cond(
                Box::new(self.fold_bounds_expr(*a, bounds)),
                Box::new(self.fold_bounds_expr(*b, bounds)),
                Box::new(self.fold_bounds_expr(*c, bounds)),
            ),
            Expr::Assign(op, l, r) => Expr::Assign(op, Box::new(*l), Box::new(self.fold_bounds_expr(*r, bounds))),
            Expr::Call { callee, args, ret_buf } => Expr::Call {
                callee,
                args: args.into_iter().map(|a| self.fold_bounds_expr(a, bounds)).collect(),
                ret_buf,
            },
            Expr::StmtExpr { stmts, value } => {
                let mut local_bounds = bounds.clone();
                let mut new_stmts = Vec::with_capacity(stmts.len());
                for mut s in stmts {
                    if stmt_has_label(&s) {
                        local_bounds = bounds.clone();
                    } else {
                        let mut mutated = HashSet::new();
                        collect_mutated_syms_stmt(&s, &mut mutated);
                        s = self.fold_bounds_stmt(s, &local_bounds);
                        for m in &mutated {
                            local_bounds.remove(m);
                        }
                        if let Stmt::Decl(vars) = &s {
                            for vd in vars {
                                if !self.syms[vd.sym].is_global && !self.syms[vd.sym].is_volatile() {
                                    if let Some(init) = &vd.init {
                                        if let Some(b) = self.expr_u64_bounds_with(init, &local_bounds) {
                                            local_bounds.insert(vd.sym, b);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    new_stmts.push(s);
                }
                Expr::StmtExpr {
                    stmts: new_stmts,
                    value: Box::new(self.fold_bounds_expr(*value, &local_bounds)),
                }
            }
            other => other,
        };
        if let Expr::BinOp(op, ref l, ref r) = e {
            if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne) {
                let lty = self.resolve_ty(&self.expr_type(l));
                let rty = self.resolve_ty(&self.expr_type(r));
                if is_int_ty(&lty) && is_int_ty(&rty) && self.is_pure_expr(l) && self.is_pure_expr(r) {
                    if let (Some((la, ha)), Some((lb, hb))) =
                        (self.expr_u64_bounds_with(l, bounds), self.expr_u64_bounds_with(r, bounds))
                    {
                        let res = match op {
                            BinOp::Lt => if ha < lb { Some(1) } else if la >= hb { Some(0) } else { None },
                            BinOp::Le => if ha <= lb { Some(1) } else if la > hb { Some(0) } else { None },
                            BinOp::Gt => if la > hb { Some(1) } else if ha <= lb { Some(0) } else { None },
                            BinOp::Ge => if la >= hb { Some(1) } else if ha < lb { Some(0) } else { None },
                            BinOp::Eq => if ha < lb || hb < la { Some(0) } else if la == ha && lb == hb && la == lb { Some(1) } else { None },
                            BinOp::Ne => if ha < lb || hb < la { Some(1) } else if la == ha && lb == hb && la == lb { Some(0) } else { None },
                            _ => None,
                        };
                        if let Some(v) = res {
                            return Expr::Int(v);
                        }
                    }
                }
            }
        }
        e
    }

    fn fold_bounds_stmt(&self, s: Stmt, bounds: &HashMap<SymId, (u64, u64)>) -> Stmt {
        match s {
            Stmt::Expr(e) => Stmt::Expr(self.fold_bounds_expr(e, bounds)),
            Stmt::Return(Some(e)) => Stmt::Return(Some(self.fold_bounds_expr(e, bounds))),
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.fold_bounds_expr(cond, bounds),
                then: Box::new(self.fold_bounds_stmt(*then, bounds)),
                els: els.map(|e| Box::new(self.fold_bounds_stmt(*e, bounds))),
            },
            Stmt::Block(v) => Stmt::Block(v.into_iter().map(|x| self.fold_bounds_stmt(x, bounds)).collect()),
            Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| self.fold_bounds_stmt(x, bounds)).collect()),
            Stmt::Decl(vars) => Stmt::Decl(
                vars.into_iter()
                    .map(|mut vd| {
                        vd.init = vd.init.map(|e| self.fold_bounds_expr(e, bounds));
                        vd
                    })
                    .collect(),
            ),
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: Box::new(self.fold_bounds_stmt(*body, bounds)),
                cond: self.fold_bounds_expr(cond, bounds),
            },
            other => other,
        }
    }

    fn cond_implies_nonneg(&self, c: &Expr) -> Option<SymId> {
        let unwrap_sym = |e: &Expr| -> Option<SymId> {
            match e {
                Expr::Ident(s) if !self.syms[*s].is_global && !self.syms[*s].is_volatile() => Some(*s),
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => match inner.as_ref() {
                    Expr::Ident(s) if !self.syms[*s].is_global && !self.syms[*s].is_volatile() => Some(*s),
                    _ => None,
                },
                _ => None,
            }
        };
        if let Expr::BinOp(op, l, r) = c {
            if matches!(op, BinOp::Gt | BinOp::Ge) {
                if let (Some(sym), Some(v)) = (unwrap_sym(l), self.const_eval_ice(r)) {
                    if v >= 0 {
                        return Some(sym);
                    }
                }
            } else if matches!(op, BinOp::Lt | BinOp::Le) {
                if let (Some(v), Some(sym)) = (self.const_eval_ice(l), unwrap_sym(r)) {
                    if v >= 0 {
                        return Some(sym);
                    }
                }
            }
        }
        None
    }

    fn apply_nonneg_to_expr(&self, e: Expr, sym: SymId) -> Expr {
        let is_nonneg_cmp = |cmp: &Expr| -> bool {
            if let Expr::BinOp(BinOp::Ge, l, r) = cmp {
                let lhs_is_sym = match l.as_ref() {
                    Expr::Ident(s) => *s == sym,
                    Expr::Cast(to, inner) => {
                        is_signed_ty(&self.resolve_ty(self.ty(*to))) && matches!(inner.as_ref(), Expr::Ident(s) if *s == sym)
                    }
                    _ => false,
                };
                lhs_is_sym && self.const_eval_ice(r) == Some(0)
            } else {
                false
            }
        };
        if is_nonneg_cmp(&e) {
            return Expr::Int(1);
        }
        match e {
            Expr::BuiltinConstP(a) if is_nonneg_cmp(&a) => Expr::Int(1),
            Expr::BinOp(op, l, r) => Expr::BinOp(
                op,
                Box::new(self.apply_nonneg_to_expr(*l, sym)),
                Box::new(self.apply_nonneg_to_expr(*r, sym)),
            ),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(self.apply_nonneg_to_expr(*a, sym))),
            Expr::Cast(to, a) => Expr::Cast(to, Box::new(self.apply_nonneg_to_expr(*a, sym))),
            Expr::Qual(q, a) => Expr::Qual(q, Box::new(self.apply_nonneg_to_expr(*a, sym))),
            Expr::Cond(a, b, c) => Expr::Cond(
                Box::new(self.apply_nonneg_to_expr(*a, sym)),
                Box::new(self.apply_nonneg_to_expr(*b, sym)),
                Box::new(self.apply_nonneg_to_expr(*c, sym)),
            ),
            Expr::Assign(op, l, r) => Expr::Assign(op, Box::new(*l), Box::new(self.apply_nonneg_to_expr(*r, sym))),
            Expr::Call { callee, args, ret_buf } => Expr::Call {
                callee,
                args: args.into_iter().map(|a| self.apply_nonneg_to_expr(a, sym)).collect(),
                ret_buf,
            },
            Expr::StmtExpr { stmts, value } => {
                let mut extra_syms: Vec<SymId> = Vec::new();
                for st in &stmts {
                    if let Stmt::Decl(vars) = st {
                        for vd in vars {
                            if let Some(Expr::Ident(s)) = vd.init.as_ref() {
                                if *s == sym || extra_syms.contains(s) {
                                    extra_syms.push(vd.sym);
                                }
                            }
                        }
                    }
                }
                let mut stmts = self.apply_nonneg_to_stmt_list(stmts, sym);
                let mut val = self.apply_nonneg_to_expr(*value, sym);
                for es in extra_syms {
                    stmts = self.apply_nonneg_to_stmt_list(stmts, es);
                    val = self.apply_nonneg_to_expr(val, es);
                }
                Expr::StmtExpr {
                    stmts,
                    value: Box::new(val),
                }
            }
            other => other,
        }
    }

    fn apply_nonneg_to_stmt_list(&self, v: Vec<Stmt>, sym: SymId) -> Vec<Stmt> {
        let mut active = true;
        let mut out = Vec::with_capacity(v.len());
        for s in v {
            if !active || stmt_has_label(&s) {
                active = false;
                out.push(s);
                continue;
            }
            let mut mutated = HashSet::new();
            collect_mutated_syms_stmt(&s, &mut mutated);
            if mutated.contains(&sym) {
                // Still apply to RHS of the mutating statement? Only if safe; stop after this stmt.
                out.push(self.apply_nonneg_to_stmt(s, sym));
                active = false;
            } else {
                out.push(self.apply_nonneg_to_stmt(s, sym));
            }
        }
        out
    }

    fn apply_nonneg_to_stmt(&self, s: Stmt, sym: SymId) -> Stmt {
        match s {
            Stmt::Block(v) => Stmt::Block(self.apply_nonneg_to_stmt_list(v, sym)),
            Stmt::Seq(v) => Stmt::Seq(self.apply_nonneg_to_stmt_list(v, sym)),
            Stmt::Decl(vars) => Stmt::Decl(
                vars.into_iter()
                    .map(|mut vd| {
                        vd.init = vd.init.map(|e| self.apply_nonneg_to_expr(e, sym));
                        vd
                    })
                    .collect(),
            ),
            Stmt::Expr(e) => Stmt::Expr(self.apply_nonneg_to_expr(e, sym)),
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.apply_nonneg_to_expr(cond, sym),
                then: Box::new(self.apply_nonneg_to_stmt(*then, sym)),
                els: els.map(|e| Box::new(self.apply_nonneg_to_stmt(*e, sym))),
            },
            Stmt::Return(Some(e)) => Stmt::Return(Some(self.apply_nonneg_to_expr(e, sym))),
            other => other,
        }
    }

    fn fold_stmt_list(&self, v: Vec<Stmt>) -> Vec<Stmt> {
        let empty = HashSet::new();
        self.fold_stmt_list_with(v, &empty)
    }

    fn fold_stmt_list_with(&self, v: Vec<Stmt>, outer_gotos: &HashSet<String>) -> Vec<Stmt> {
        fn ends_uncond(s: &Stmt) -> bool {
            match s {
                Stmt::Return(..) | Stmt::Goto { .. } | Stmt::Break | Stmt::Continue => true,
                Stmt::Block(b) | Stmt::Seq(b) => {
                    b.iter().rev().find(|x| !matches!(x, Stmt::Empty | Stmt::Loc { .. })).map_or(false, ends_uncond)
                }
                Stmt::If { then, els: Some(els), .. } => ends_uncond(then) && ends_uncond(els),
                _ => false,
            }
        }
        let mut reachable_gotos: HashSet<String> = HashSet::new();
        fn collect_gotos_expr(e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::StmtExpr { stmts, value } => {
                    for s in stmts { collect_gotos_stmt(s, out); }
                    collect_gotos_expr(value, out);
                }
                Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                    collect_gotos_expr(a, out); collect_gotos_expr(b, out);
                }
                Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) => {
                    collect_gotos_expr(a, out);
                }
                Expr::Cond(a, b, c) => {
                    collect_gotos_expr(a, out); collect_gotos_expr(b, out); collect_gotos_expr(c, out);
                }
                Expr::Call { callee, args, .. } => {
                    collect_gotos_expr(callee, out);
                    for a in args { collect_gotos_expr(a, out); }
                }
                _ => {}
            }
        }
        fn collect_gotos_stmt(s: &Stmt, out: &mut HashSet<String>) {
            match s {
                Stmt::Goto { label } => { out.insert(label.clone()); }
                Stmt::Expr(e) | Stmt::Return(Some(e)) => collect_gotos_expr(e, out),
                Stmt::Decl(vars) => {
                    for vd in vars {
                        if let Some(init) = &vd.init { collect_gotos_expr(init, out); }
                    }
                }
                Stmt::Block(v) | Stmt::Seq(v) => { for x in v { collect_gotos_stmt(x, out); } }
                Stmt::If { cond, then, els } => {
                    collect_gotos_expr(cond, out);
                    collect_gotos_stmt(then, out);
                    if let Some(e) = els { collect_gotos_stmt(e, out); }
                }
                Stmt::While { cond, body } => { collect_gotos_expr(cond, out); collect_gotos_stmt(body, out); }
                Stmt::DoWhile { body, cond } => { collect_gotos_stmt(body, out); collect_gotos_expr(cond, out); }
                Stmt::For { init, cond, step, body } => {
                    if let Some(i) = init { collect_gotos_stmt(i, out); }
                    if let Some(c) = cond { collect_gotos_expr(c, out); }
                    if let Some(st) = step { collect_gotos_expr(st, out); }
                    collect_gotos_stmt(body, out);
                }
                Stmt::Switch { tag, cases } => {
                    collect_gotos_expr(tag, out);
                    for c in cases { collect_gotos_stmt(&c.body, out); }
                }
                Stmt::Label { body, .. } => collect_gotos_stmt(body, out),
                Stmt::InlineAsmExt { labels, .. } => {
                    for l in labels { out.insert(l.clone()); }
                }
                _ => {}
            }
        }
        fn stmt_has_target_label(s: &Stmt, targets: &HashSet<String>, outer: &HashSet<String>) -> bool {
            match s {
                Stmt::Label { name, body } => {
                    targets.contains(name) || outer.contains(name) || stmt_has_target_label(body, targets, outer)
                }
                Stmt::Block(v) | Stmt::Seq(v) => v.iter().any(|x| stmt_has_target_label(x, targets, outer)),
                Stmt::If { then, els, .. } => {
                    stmt_has_target_label(then, targets, outer)
                        || els.as_ref().map_or(false, |e| stmt_has_target_label(e, targets, outer))
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => stmt_has_target_label(body, targets, outer),
                Stmt::For { init, body, .. } => {
                    init.as_ref().map_or(false, |i| stmt_has_target_label(i, targets, outer))
                        || stmt_has_target_label(body, targets, outer)
                }
                Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_target_label(&c.body, targets, outer)),
                _ => false,
            }
        }
        let mut out = Vec::with_capacity(v.len());
        let mut terminated = false;
        let mut active_consts: HashMap<SymId, Expr> = HashMap::new();
        let mut active_bounds: HashMap<SymId, (u64, u64)> = HashMap::new();
        for idx in 0..v.len() {
            let mut x = v[idx].clone();
            if terminated && !stmt_has_target_label(&x, &reachable_gotos, outer_gotos) {
                continue;
            }
            if stmt_has_label(&x) {
                let mut mutated_later = HashSet::new();
                for later in &v[idx..] {
                    collect_mutated_syms_stmt(later, &mut mutated_later);
                }
                active_consts.retain(|sym, _| !mutated_later.contains(sym));
                active_bounds.retain(|sym, _| !mutated_later.contains(sym));
            }
            if !active_consts.is_empty() || !active_bounds.is_empty() {
                let mut mutated_in_x = HashSet::new();
                collect_mutated_syms_stmt(&x, &mut mutated_in_x);
                if !active_bounds.is_empty() {
                    for m in &mutated_in_x {
                        active_bounds.remove(m);
                    }
                    if !active_bounds.is_empty() {
                        x = self.fold_bounds_stmt(x, &active_bounds);
                    }
                }
                if !active_consts.is_empty() {
                    active_consts.retain(|sym, rhs| {
                        !mutated_in_x.contains(sym)
                            && !mutated_in_x.iter().any(|m| expr_uses_sym(rhs, *m))
                    });
                    if !active_consts.is_empty() {
                        x = subst_rvalue_consts_stmt(x, &active_consts);
                    }
                }
            }
            let fx = self.fold_stmt_with(x, outer_gotos);
            if terminated && !stmt_has_target_label(&fx, &reachable_gotos, outer_gotos) {
                continue;
            }
            collect_gotos_stmt(&fx, &mut reachable_gotos);
            match &fx {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        active_consts.remove(&vd.sym);
                        active_bounds.remove(&vd.sym);
                        if !self.syms[vd.sym].is_global && !self.syms[vd.sym].is_volatile() {
                            if let Some(init) = &vd.init {
                                if let Some(val) = self.const_eval_ice(init) {
                                    let ty = self.resolve_ty(self.sym_ty(vd.sym));
                                    if let Some(cexpr) = self.make_int_const(val, &ty) {
                                        active_consts.insert(vd.sym, cexpr);
                                    }
                                } else if self.is_sym_const_expr(init) {
                                    active_consts.insert(vd.sym, init.clone());
                                }
                                if let Some(b) = self.expr_u64_bounds_with(init, &active_bounds) {
                                    active_bounds.insert(vd.sym, b);
                                }
                            }
                        }
                    }
                }
                Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) => {
                    if let Expr::Ident(sym) = lhs.as_ref() {
                        if !self.syms[*sym].is_global && !self.syms[*sym].is_volatile() {
                            if let Some(val) = self.const_eval_ice(rhs) {
                                let ty = self.resolve_ty(self.sym_ty(*sym));
                                if let Some(cexpr) = self.make_int_const(val, &ty) {
                                    active_consts.insert(*sym, cexpr);
                                }
                            } else if self.is_sym_const_expr(rhs) {
                                active_consts.insert(*sym, (**rhs).clone());
                            }
                            if let Some(b) = self.expr_u64_bounds_with(rhs, &active_bounds) {
                                active_bounds.insert(*sym, b);
                            }
                        }
                    }
                }
                Stmt::Expr(Expr::Assign(AssignOp::BitOr, lhs, rhs)) => {
                    if let Expr::Ident(sym) = lhs.as_ref() {
                        if !self.syms[*sym].is_global && !self.syms[*sym].is_volatile() {
                            if let (Some((lo1, hi1)), Some((lo2, hi2))) = (
                                active_bounds.get(sym).copied(),
                                self.expr_u64_bounds_with(rhs, &active_bounds),
                            ) {
                                let mask = |v: u64| if v == 0 { 0 } else { u64::MAX >> v.leading_zeros() };
                                active_bounds.insert(*sym, (lo1 | lo2, mask(hi1) | mask(hi2)));
                            }
                        }
                    }
                }
                _ => {}
            }
            if !matches!(fx, Stmt::Empty | Stmt::Loc { .. }) {
                terminated = ends_uncond(&fx);
            }
            out.push(fx);
        }
        out
    }

    fn fold_stmt(&self, s: Stmt) -> Stmt {
        let empty = HashSet::new();
        self.fold_stmt_with(s, &empty)
    }

    fn fold_stmt_with(&self, s: Stmt, outer_gotos: &HashSet<String>) -> Stmt {
        match s {
            Stmt::Block(v) => Stmt::Block(self.fold_stmt_list_with(v, outer_gotos)),
            Stmt::Seq(v) => Stmt::Seq(self.fold_stmt_list_with(v, outer_gotos)),
            Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
                sp_save,
                stmts: stmts.into_iter().map(|x| self.fold_stmt_with(x, outer_gotos)).collect(),
            },
            Stmt::Decl(vars) => {
                let mut kept: Vec<VarDef> = vars
                    .into_iter()
                    .filter(|vd| !(vd.init.is_none() && matches!(self.sym_ty(vd.sym), Type::Func { .. })))
                    .map(|mut vd| {
                        if let Some(i) = vd.init.take() {
                            vd.init = Some(self.fold_expr(i));
                        }
                        vd
                    })
                    .collect();
                if kept.is_empty() {
                    Stmt::Empty
                } else {
                    Stmt::Decl(std::mem::take(&mut kept))
                }
            }
            Stmt::Expr(e) => {
                let fe = self.fold_expr(e);
                if self.is_pure_expr(&fe) {
                    Stmt::Empty
                } else {
                    Stmt::Expr(fe)
                }
            }
            Stmt::If { cond, then, els } => {
                let c = self.fold_expr(cond);
                let t = self.fold_stmt_with(*then, outer_gotos);
                let e = els.map(|x| Box::new(self.fold_stmt_with(*x, outer_gotos)));
                if !stmt_has_label(&t) && !e.as_ref().map_or(false, |x| stmt_has_label(x))
                    && !matches!(self.expr_type(&c), Type::I128 | Type::U128 | Type::BitInt(..))
                {
                    if let Some(v) = self.const_eval_ice(&c) {
                        return if v != 0 { t } else { e.map(|x| *x).unwrap_or(Stmt::Empty) };
                    }
                    if self.expr_always_zero(&c) {
                        let branch = e.map(|x| *x).unwrap_or(Stmt::Empty);
                        return if self.is_pure_expr(&c) { branch } else { Stmt::Block(vec![Stmt::Expr(c), branch]) };
                    }
                    if self.expr_always_nonzero(&c) {
                        return if self.is_pure_expr(&c) { t } else { Stmt::Block(vec![Stmt::Expr(c), t]) };
                    }
                    if let Expr::StmtExpr { stmts, value } = &c {
                        if !stmts.iter().any(stmt_has_label) {
                            if let Some(v) = self.const_eval_ice(value) {
                                let branch = if v != 0 { t } else { e.map(|x| *x).unwrap_or(Stmt::Empty) };
                                let mut combined = stmts.clone();
                                combined.push(branch);
                                return Stmt::Block(combined);
                            }
                        }
                    }
                }
                Stmt::If { cond: c, then: Box::new(t), els: e }
            }
            Stmt::While { cond, body } => {
                let c = self.fold_expr(cond);
                let mut b_in = *body;
                if let Some(nn_sym) = self.cond_implies_nonneg(&c) {
                    b_in = self.apply_nonneg_to_stmt(b_in, nn_sym);
                }
                let b = self.fold_stmt(b_in);
                if !stmt_has_label(&b) && !matches!(self.expr_type(&c), Type::I128 | Type::U128 | Type::BitInt(..)) {
                    if let Some(0) = self.const_eval_ice(&c) {
                        return Stmt::Empty;
                    }
                }
                Stmt::While { cond: c, body: Box::new(b) }
            }
            Stmt::DoWhile { body, cond } => {
                let b = self.fold_stmt(*body);
                let c = self.fold_expr(cond);
                if !stmt_has_break_or_continue(&b)
                    && !matches!(self.expr_type(&c), Type::I128 | Type::U128 | Type::BitInt(..))
                {
                    if let Some(0) = self.const_eval_ice(&c) {
                        return b;
                    }
                }
                Stmt::DoWhile {
                    body: Box::new(b),
                    cond: c,
                }
            }
            Stmt::For { init, cond, step, body } => {
                let init = init.map(|i| Box::new(self.fold_stmt_with(*i, outer_gotos)));
                let cond = cond.map(|c| self.fold_expr(c));
                let mut step = step.map(|s| self.fold_expr(s));
                let mut body_gotos = outer_gotos.clone();
                if let Some(ref st) = step {
                    fn collect_expr_gotos(e: &Expr, out: &mut HashSet<String>) {
                        match e {
                            Expr::StmtExpr { stmts, value } => {
                                for s in stmts { collect_stmt_gotos(s, out); }
                                collect_expr_gotos(value, out);
                            }
                            Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                                collect_expr_gotos(a, out); collect_expr_gotos(b, out);
                            }
                            Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) => collect_expr_gotos(a, out),
                            Expr::Cond(a, b, c) => {
                                collect_expr_gotos(a, out); collect_expr_gotos(b, out); collect_expr_gotos(c, out);
                            }
                            _ => {}
                        }
                    }
                    fn collect_stmt_gotos(s: &Stmt, out: &mut HashSet<String>) {
                        match s {
                            Stmt::Goto { label } => { out.insert(label.clone()); }
                            Stmt::Block(v) | Stmt::Seq(v) => { for x in v { collect_stmt_gotos(x, out); } }
                            Stmt::If { then, els, .. } => {
                                collect_stmt_gotos(then, out);
                                if let Some(e) = els { collect_stmt_gotos(e, out); }
                            }
                            Stmt::Expr(e) => collect_expr_gotos(e, out),
                            _ => {}
                        }
                    }
                    collect_expr_gotos(st, &mut body_gotos);
                }
                let body = Box::new(self.fold_stmt_with(*body, &body_gotos));
                // If `cond` is `s.field != C` and `body` doesn't mutate `s` or take `&s`,
                // then `s.field != C` holds on entry to `step`; prune `case C:` from switches on `s.field` in `step`.
                if let (Some(Expr::BinOp(BinOp::Ne, l, r)), Some(st)) = (&cond, step.as_mut()) {
                    if let (Expr::Field(base, fname), Some(cval)) = (l.as_ref(), self.const_eval_ice(r)) {
                        if let Expr::Ident(s_sym) = base.as_ref() {
                            if !self.syms[*s_sym].is_global && !self.syms[*s_sym].is_volatile() && !stmt_uses_sym(&body, *s_sym) {
                                let taken = std::mem::replace(st, Expr::Int(0));
                                *st = self.prune_switch_case_in_expr(taken, *s_sym, fname, cval);
                            }
                        }
                    }
                }
                Stmt::For { init, cond, step, body }
            }
            Stmt::Switch { tag, cases } => {
                let tag = self.fold_expr(tag);
                let cases: Vec<CaseDef> = cases
                    .into_iter()
                    .map(|c| CaseDef {
                        exprs: c.exprs.into_iter().map(|e| self.fold_expr(e)).collect(),
                        is_default: c.is_default,
                        body: self.fold_stmt(c.body),
                    })
                    .collect();
                if let Some(tv) = self.const_eval_ice(&tag) {
                    if !cases.iter().any(|c| stmt_has_label(&c.body))
                        && cases.iter().all(|c| c.exprs.iter().all(|e| self.const_eval_ice(e).is_some()))
                    {
                        let mut matched: Option<usize> = None;
                        let mut default_idx: Option<usize> = None;
                        for (i, c) in cases.iter().enumerate() {
                            if c.is_default {
                                default_idx = Some(i);
                            } else if c.exprs.iter().any(|e| self.const_eval_ice(e) == Some(tv)) {
                                matched = Some(i);
                                break;
                            }
                        }
                        match matched.or(default_idx) {
                            None => return Stmt::Empty,
                            Some(mi) => {
                                let kept = if stmt_ends_with_break_or_ret(&cases[mi].body) {
                                    vec![cases[mi].clone()]
                                } else {
                                    // Preserve possible fallthrough from mi onward.
                                    cases[mi..].to_vec()
                                };
                                return Stmt::Switch { tag, cases: kept };
                            }
                        }
                    }
                }
                Stmt::Switch { tag, cases }
            },
            Stmt::Return(e) => Stmt::Return(e.map(|x| self.fold_expr(x))),
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: Box::new(self.fold_stmt(*body)),
            },
            Stmt::Vla { sym, size, elem_size } => Stmt::Vla {
                sym,
                size: self.fold_expr(size),
                elem_size,
            },
            Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels } => Stmt::InlineAsmExt {
                template,
                outputs: outputs.into_iter().map(|mut o| { o.expr = Box::new(self.fold_expr(*o.expr)); o }).collect(),
                inputs: inputs.into_iter().map(|mut o| { o.expr = Box::new(self.fold_expr(*o.expr)); o }).collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    fn expr_no_side_effect(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) | Expr::Float(_) | Expr::Str(_) => true,
            Expr::Ident(sym) => !self.syms[*sym].is_volatile(),
            Expr::BinOp(_, a, b) => self.expr_no_side_effect(a) && self.expr_no_side_effect(b),
            Expr::UnaryOp(_, a) => !self.expr_qnode(e).quals.is_volatile && self.expr_no_side_effect(a),
            Expr::Cast(_, a) => self.expr_no_side_effect(a),
            Expr::Qual(q, a) => !q.quals.is_volatile && self.expr_no_side_effect(a),
            Expr::Cond(a, b, c) => self.expr_no_side_effect(a) && self.expr_no_side_effect(b) && self.expr_no_side_effect(c),
            Expr::Sizeof { e, .. } => e.as_ref().map_or(true, |x| self.expr_no_side_effect(x)),
            Expr::BuiltinConstP(_) => true,
            Expr::Field(a, _) | Expr::PtrField(a, _) => {
                !self.expr_qnode(e).quals.is_volatile && self.expr_no_side_effect(a)
            }
            Expr::Index(a, b) => {
                !self.expr_qnode(e).quals.is_volatile && self.expr_no_side_effect(a) && self.expr_no_side_effect(b)
            }
            Expr::Comma(v) => v.iter().all(|x| self.expr_no_side_effect(x)),
            Expr::StmtExpr { stmts, value } => {
                let mut locals: HashSet<SymId> = HashSet::new();
                fn stmt_ok(p: &Parser, s: &Stmt, locals: &mut HashSet<SymId>) -> bool {
                    match s {
                        Stmt::Empty | Stmt::Loc { .. } | Stmt::Break | Stmt::Continue | Stmt::Goto { .. } => true,
                        Stmt::Decl(vars) => vars.iter().all(|vd| {
                            if p.syms[vd.sym].is_global || p.syms[vd.sym].is_volatile() {
                                return false;
                            }
                            locals.insert(vd.sym);
                            vd.init.as_ref().map_or(true, |i| p.expr_no_side_effect(i))
                        }),
                        Stmt::Expr(Expr::Assign(_, lhs, rhs)) => {
                            matches!(lhs.as_ref(), Expr::Ident(s) if locals.contains(s))
                                && p.expr_no_side_effect(rhs)
                        }
                        Stmt::Expr(e) => p.expr_no_side_effect(e),
                        Stmt::Block(v) | Stmt::Seq(v) => v.iter().all(|x| stmt_ok(p, x, locals)),
                        Stmt::If { cond, then, els } => {
                            p.expr_no_side_effect(cond)
                                && stmt_ok(p, then, locals)
                                && els.as_ref().map_or(true, |e| stmt_ok(p, e, locals))
                        }
                        Stmt::Label { body, .. } => stmt_ok(p, body, locals),
                        _ => false,
                    }
                }
                stmts.iter().all(|s| stmt_ok(self, s, &mut locals)) && self.expr_no_side_effect(value)
            }
            _ => false,
        }
    }

    fn is_pure_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) | Expr::Float(_) | Expr::Str(_) => true,
            Expr::Ident(sym) => !self.syms[*sym].is_volatile(),
            Expr::BinOp(_, a, b) => self.is_pure_expr(a) && self.is_pure_expr(b),
            Expr::UnaryOp(UnOp::Deref, _) => false,
            Expr::UnaryOp(UnOp::Addr, a) => match a.as_ref() {
                Expr::Ident(_) => true,
                Expr::Field(base, _) | Expr::PtrField(base, _) | Expr::UnaryOp(UnOp::Deref, base) => {
                    self.is_pure_expr(base)
                }
                Expr::Index(base, idx) => self.is_pure_expr(base) && self.is_pure_expr(idx),
                _ => self.is_pure_expr(a),
            },
            Expr::UnaryOp(_, a) => self.is_pure_expr(a),
            Expr::Cast(_, a) => self.is_pure_expr(a),
            Expr::Qual(q, a) => !q.quals.is_volatile && self.is_pure_expr(a),
            Expr::Cond(a, b, c) => self.is_pure_expr(a) && self.is_pure_expr(b) && self.is_pure_expr(c),
            Expr::Sizeof { e, .. } => e.as_ref().map_or(true, |x| self.is_pure_expr(x)),
            Expr::BuiltinConstP(_) => true,
            Expr::Index(_, _) | Expr::PtrField(_, _) => false,
            Expr::Field(a, _) => !self.expr_qnode(e).quals.is_volatile && self.is_pure_expr(a),
            Expr::Comma(v) => v.iter().all(|x| self.is_pure_expr(x)),
            Expr::InitList(es) => es.iter().all(|en| self.is_pure_expr(&en.value)),
            Expr::CompoundLit { entries, .. } => entries.iter().all(|en| self.is_pure_expr(&en.value)),
            _ => false,
        }
    }

    fn make_int_const(&self, v: i64, ty: &Type) -> Option<Expr> {
        let repl = Expr::Int(v);
        if self.expr_type(&repl) == *ty {
            return Some(repl);
        }
        if let Some(tid) = TypeInterner::prim_id(ty) {
            if !matches!(ty, Type::Void | Type::I128 | Type::U128 | Type::F32 | Type::F64 | Type::F80) {
                return Some(Expr::Cast(tid, Box::new(repl)));
            }
        }
        None
    }

    fn expr_always_zero(&self, e: &Expr) -> bool {
        if self.const_eval_ice(e) == Some(0) {
            return true;
        }
        match e {
            Expr::UnaryOp(UnOp::Not, inner) => self.expr_always_nonzero(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.expr_always_zero(inner),
            Expr::StmtExpr { value, .. } => self.expr_always_zero(value),
            Expr::BinOp(BinOp::LogAnd, l, r) => self.expr_always_zero(l) || self.expr_always_zero(r),
            _ => false,
        }
    }

    fn expr_always_nonzero(&self, e: &Expr) -> bool {
        if self.const_eval_ice(e).map_or(false, |v| v != 0) {
            return true;
        }
        match e {
            Expr::UnaryOp(UnOp::Not, inner) => self.expr_always_zero(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.expr_always_nonzero(inner),
            Expr::StmtExpr { value, .. } => self.expr_always_nonzero(value),
            Expr::BinOp(BinOp::LogOr, l, r) => self.expr_always_nonzero(l) || self.expr_always_nonzero(r),
            _ => false,
        }
    }

    fn prune_switch_case_in_expr(&self, e: Expr, sym: SymId, fname: &str, cval: i64) -> Expr {
        fn unwrap_addr_sym(e: &Expr) -> Option<SymId> {
            match e {
                Expr::UnaryOp(UnOp::Addr, inner) => match inner.as_ref() {
                    Expr::Ident(s) => Some(*s),
                    _ => None,
                },
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => unwrap_addr_sym(inner),
                _ => None,
            }
        }
        fn is_sym_field(tag: &Expr, sym: SymId, ptr_syms: &HashSet<SymId>, fname: &str) -> bool {
            let t = match tag {
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => inner.as_ref(),
                other => other,
            };
            match t {
                Expr::Field(b, f) if f == fname => matches!(b.as_ref(), Expr::Ident(s) if *s == sym),
                Expr::PtrField(b, f) if f == fname => match b.as_ref() {
                    Expr::Ident(p) => ptr_syms.contains(p),
                    other => unwrap_addr_sym(other) == Some(sym),
                },
                _ => false,
            }
        }
        fn prune_stmt(p: &Parser, s: Stmt, sym: SymId, ptr_syms: &mut HashSet<SymId>, fname: &str, cval: i64) -> Stmt {
            match s {
                Stmt::Decl(ref vars) => {
                    for vd in vars {
                        if let Some(ref init) = vd.init {
                            if unwrap_addr_sym(init) == Some(sym) {
                                ptr_syms.insert(vd.sym);
                            }
                        }
                    }
                    s
                }
                Stmt::Block(v) => Stmt::Block(v.into_iter().map(|x| prune_stmt(p, x, sym, ptr_syms, fname, cval)).collect()),
                Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| prune_stmt(p, x, sym, ptr_syms, fname, cval)).collect()),
                Stmt::Switch { tag, cases } if is_sym_field(&tag, sym, ptr_syms, fname) => {
                    let cases: Vec<CaseDef> = cases
                        .into_iter()
                        .filter_map(|mut c| {
                            if c.is_default {
                                return Some(c);
                            }
                            c.exprs.retain(|ce| p.const_eval_ice(ce) != Some(cval));
                            if c.exprs.is_empty() { None } else { Some(c) }
                        })
                        .collect();
                    Stmt::Switch { tag, cases }
                }
                other => other,
            }
        }
        match e {
            Expr::StmtExpr { stmts, value } => {
                let mut ptr_syms = HashSet::new();
                let stmts = stmts.into_iter().map(|s| prune_stmt(self, s, sym, &mut ptr_syms, fname, cval)).collect();
                Expr::StmtExpr {
                    stmts,
                    value: Box::new(self.prune_switch_case_in_expr(*value, sym, fname, cval)),
                }
            }
            other => other,
        }
    }

    fn fold_binop(&self, op: BinOp, e: &Expr) -> Option<Expr> {
        let (l, r) = match e {
            Expr::BinOp(_, l, r) => (l, r),
            _ => return None,
        };
        let ty = self.resolve_ty(&self.expr_type(e));
        // Integer constant folding (type-guarded so sizeof semantics hold).
        if is_int_ty(&ty) {
            if let Some(v) = self.const_eval_ice(e) {
                if let Some(c) = self.make_int_const(v, &ty) {
                    return Some(c);
                }
            }
        }
        // Float literal folding (double domain only).
        if matches!(ty, Type::F64) {
            if let (Expr::Float(a), Expr::Float(b)) = (&**l, &**r) {
                let v = match op {
                    BinOp::Add => a + b,
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => a / b,
                    _ => f64::NAN,
                };
                if !v.is_nan() || matches!(op, BinOp::Div) {
                    return Some(Expr::Float(v));
                }
            }
        }
        let zero_int = matches!(&**r, Expr::Int(0) | Expr::Char(0));
        let zero_int_l = matches!(&**l, Expr::Int(0) | Expr::Char(0));
        let one_int = matches!(&**r, Expr::Int(1) | Expr::Char(1));
        let one_int_l = matches!(&**l, Expr::Int(1) | Expr::Char(1));
        let zero_f = matches!(&**r, Expr::Float(f) if *f == 0.0);
        let one_f = matches!(&**r, Expr::Float(f) if *f == 1.0);
        let one_f_l = matches!(&**l, Expr::Float(f) if *f == 1.0);
        let neg1_int = matches!(&**r, Expr::Int(-1));
        let neg1_int_l = matches!(&**l, Expr::Int(-1));
        let same_ident = matches!((&**l, &**r), (Expr::Ident(a), Expr::Ident(b)) if a == b);
        let int0 = || {
            let repl = Expr::Int(0);
            if self.expr_type(&repl) == ty {
                Some(repl)
            } else {
                None
            }
        };
        match op {
            BinOp::Add => {
                if is_int_ty(&ty) && zero_int {
                    return Some((**l).clone());
                }
                if is_int_ty(&ty) && zero_int_l {
                    return Some((**r).clone());
                }
            }
            BinOp::Sub => {
                if (is_int_ty(&ty) && zero_int) || (matches!(ty, Type::F64) && zero_f) {
                    return Some((**l).clone());
                }
                if is_int_ty(&ty) && same_ident && self.is_pure_expr(l) {
                    return int0();
                }
            }
            BinOp::Mul => {
                if (is_int_ty(&ty) && one_int) || (matches!(ty, Type::F64) && one_f) {
                    return Some((**l).clone());
                }
                if (is_int_ty(&ty) && one_int_l) || (matches!(ty, Type::F64) && one_f_l) {
                    return Some((**r).clone());
                }
                if is_int_ty(&ty) && zero_int && self.is_pure_expr(l) {
                    return int0();
                }
                if is_int_ty(&ty) && zero_int_l && self.is_pure_expr(r) {
                    return int0();
                }
                if is_int_ty(&ty) {
                    if let Expr::Int(k) = **r {
                        if k > 0 && (k as u64).is_power_of_two() {
                            let shift = k.trailing_zeros() as i64;
                            return Some(Expr::BinOp(BinOp::Shl, Box::new((**l).clone()), Box::new(Expr::Int(shift))));
                        }
                    }
                }
            }
            BinOp::Div => {
                if (is_int_ty(&ty) && one_int) || (matches!(ty, Type::F64) && one_f) {
                    return Some((**l).clone());
                }
                if !is_signed_ty(&ty) && is_int_ty(&ty) {
                    if let Expr::Int(k) = **r {
                        if k > 0 && (k as u64).is_power_of_two() {
                            let shift = k.trailing_zeros() as i64;
                            return Some(Expr::BinOp(BinOp::Shr, Box::new((**l).clone()), Box::new(Expr::Int(shift))));
                        }
                    }
                }
            }
            BinOp::Mod => {
                if !is_signed_ty(&ty) && is_int_ty(&ty) {
                    if let Expr::Int(k) = **r {
                        if k > 0 && (k as u64).is_power_of_two() {
                            return Some(Expr::BinOp(BinOp::BitAnd, Box::new((**l).clone()), Box::new(Expr::Int(k - 1))));
                        }
                    }
                }
            }
            BinOp::BitOr | BinOp::BitXor => {
                if is_int_ty(&ty) && zero_int {
                    return Some((**l).clone());
                }
                if is_int_ty(&ty) && zero_int_l {
                    return Some((**r).clone());
                }
                if matches!(op, BinOp::BitXor) && is_int_ty(&ty) && same_ident && self.is_pure_expr(l) {
                    return int0();
                }
            }
            BinOp::BitAnd => {
                if is_int_ty(&ty) && (zero_int || self.const_eval_ice(r) == Some(0)) && self.expr_no_side_effect(l) {
                    let repl = Expr::Int(0);
                    return Some(if self.expr_type(&repl) == ty {
                        repl
                    } else if let Some(tid) = TypeInterner::prim_id(&ty) {
                        Expr::Cast(tid, Box::new(repl))
                    } else {
                        return None;
                    });
                }
                if is_int_ty(&ty) && (zero_int_l || self.const_eval_ice(l) == Some(0)) && self.expr_no_side_effect(r) {
                    let repl = Expr::Int(0);
                    return Some(if self.expr_type(&repl) == ty {
                        repl
                    } else if let Some(tid) = TypeInterner::prim_id(&ty) {
                        Expr::Cast(tid, Box::new(repl))
                    } else {
                        return None;
                    });
                }
                if is_int_ty(&ty) && neg1_int {
                    return Some((**l).clone());
                }
                if is_int_ty(&ty) && neg1_int_l {
                    return Some((**r).clone());
                }
            }
            BinOp::LogAnd => {
                if is_int_ty(&ty) && (zero_int || self.const_eval_ice(r) == Some(0)) && self.expr_no_side_effect(l) {
                    return int0();
                }
                if is_int_ty(&ty) && (zero_int_l || self.const_eval_ice(l) == Some(0)) {
                    return int0();
                }
                if is_int_ty(&ty) && self.expr_always_zero(l) {
                    if self.is_pure_expr(l) {
                        return int0();
                    }
                    return Some(Expr::StmtExpr {
                        stmts: vec![Stmt::Expr((**l).clone())],
                        value: Box::new(Expr::Int(0)),
                    });
                }
                if is_int_ty(&ty) && self.expr_always_zero(r) && self.is_pure_expr(l) {
                    return Some(Expr::StmtExpr {
                        stmts: vec![Stmt::Expr((**r).clone())],
                        value: Box::new(Expr::Int(0)),
                    });
                }
            }
            BinOp::LogOr => {
                if is_int_ty(&ty)
                    && self.const_eval_ice(r).map_or(false, |v| v != 0)
                    && self.expr_no_side_effect(l)
                {
                    if let Some(c) = self.make_int_const(1, &ty) {
                        return Some(c);
                    }
                }
                if is_int_ty(&ty) && self.const_eval_ice(l).map_or(false, |v| v != 0) {
                    if let Some(c) = self.make_int_const(1, &ty) {
                        return Some(c);
                    }
                }
                if is_int_ty(&ty) && self.expr_always_nonzero(l) {
                    if self.is_pure_expr(l) {
                        if let Some(c) = self.make_int_const(1, &ty) {
                            return Some(c);
                        }
                    }
                    return Some(Expr::StmtExpr {
                        stmts: vec![Stmt::Expr((**l).clone())],
                        value: Box::new(Expr::Int(1)),
                    });
                }
                if is_int_ty(&ty) && self.expr_always_nonzero(r) && self.is_pure_expr(l) {
                    return Some(Expr::StmtExpr {
                        stmts: vec![Stmt::Expr((**r).clone())],
                        value: Box::new(Expr::Int(1)),
                    });
                }
            }
            BinOp::Shl | BinOp::Shr => {
                if is_int_ty(&ty) && zero_int {
                    return Some((**l).clone());
                }
            }
            _ => {}
        }
        None
    }

    fn fold_expr(&self, e: Expr) -> Expr {
        match e {
            Expr::BinOp(op, l, r) => {
                let l = self.fold_expr(*l);
                let r = self.fold_expr(*r);
                let joined = Expr::BinOp(op, Box::new(l), Box::new(r));
                self.fold_binop(op, &joined).unwrap_or(joined)
            }
            Expr::UnaryOp(op, a) => {
                let a = self.fold_expr(*a);
                let joined = Expr::UnaryOp(op, Box::new(a));
                if matches!(op, UnOp::Neg | UnOp::Plus | UnOp::Not | UnOp::BitNot) {
                    if let Some(v) = self.const_eval_ice(&joined) {
                        let jty = self.resolve_ty(&self.expr_type(&joined));
                        if let Some(c) = self.make_int_const(v, &jty) {
                            return c;
                        }
                    }
                }
                joined
            }
            Expr::Cast(to, inner) => {
                let inner = self.fold_expr(*inner);
                let ity = self.expr_type(&inner);
                if ity == *self.ty(to) && !matches!(&inner, Expr::Qual(..)) {
                    return inner;
                }
                match (self.ty(to), &inner) {
                    (Type::F64, Expr::Int(v)) => return Expr::Float(*v as f64),
                    (Type::F64, Expr::UInt(v)) => return Expr::Float(*v as f64),
                    (Type::F64, Expr::Char(v)) => return Expr::Float(*v as f64),
                    _ => {}
                }
                Expr::Cast(to, Box::new(inner))
            }
            Expr::Qual(q, inner) => Expr::Qual(q, Box::new(self.fold_expr(*inner))),
            Expr::Cond(c, a, b) => {
                let c = self.fold_expr(*c);
                let a = self.fold_expr(*a);
                let b = self.fold_expr(*b);
                if let Some(t) = self.const_truthy(&c) {
                    return if t { a } else { b };
                }
                if let (Some(va), Some(vb)) = (self.const_eval_ice(&a), self.const_eval_ice(&b)) {
                    if va == vb && self.is_pure_expr(&c) && self.expr_type(&a) == self.expr_type(&b) {
                        let ty = self.expr_type(&a);
                        let repl = Expr::Int(va);
                        if self.expr_type(&repl) == ty {
                            return repl;
                        }
                        if let Some(tid) = TypeInterner::prim_id(&ty) {
                            return Expr::Cast(tid, Box::new(repl));
                        }
                    }
                }
                Expr::Cond(Box::new(c), Box::new(a), Box::new(b))
            }
            Expr::Call { callee, args, ret_buf } => {
                let args: Vec<Expr> = args.into_iter().map(|x| self.fold_expr(x)).collect();
                if ret_buf.is_none() {
                    if let Some(ans) = self.eval_const_bit_builtin(&callee, &args) {
                        return Expr::Int(ans);
                    }
                }
                Expr::Call {
                    callee,
                    args,
                    ret_buf,
                }
            }
            Expr::Assign(op, l, r) => {
                let l = self.fold_expr(*l);
                let r = self.fold_expr(*r);
                if op == AssignOp::BitAnd && self.const_eval_ice(&r) == Some(0) && self.is_pure_expr(&l) {
                    let ty = self.resolve_ty(&self.expr_type(&l));
                    if let Some(z) = self.make_int_const(0, &ty) {
                        return Expr::Assign(AssignOp::Set, Box::new(l), Box::new(z));
                    }
                }
                Expr::Assign(op, Box::new(l), Box::new(r))
            }
            Expr::IncDec { inc, pre, e } => Expr::IncDec { inc, pre, e: Box::new(self.fold_expr(*e)) },
            Expr::Index(a, b) => Expr::Index(Box::new(self.fold_expr(*a)), Box::new(self.fold_expr(*b))),
            Expr::Field(a, n) => Expr::Field(Box::new(self.fold_expr(*a)), n),
            Expr::PtrField(a, n) => Expr::PtrField(Box::new(self.fold_expr(*a)), n),
            Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| self.fold_expr(x)).collect()),
            Expr::InitList(es) => Expr::InitList(
                es.into_iter()
                    .map(|en| InitEntry { designator: en.designator, value: self.fold_expr(en.value) })
                    .collect(),
            ),
            Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
                sym,
                entries: entries
                    .into_iter()
                    .map(|en| InitEntry { designator: en.designator, value: self.fold_expr(en.value) })
                    .collect(),
            },
            Expr::Sizeof { ty, e } => Expr::Sizeof {
                ty,
                e: e.map(|x| Box::new(self.fold_expr(*x))),
            },
            Expr::BuiltinConstP(a) => {
                let a = self.fold_expr(*a);
                if self.eval_builtin_const_p {
                    let v = if self.const_eval_ice(&a).is_some() || self.const_eval_f64(&a).is_some() { 1 } else { 0 };
                    Expr::Int(v)
                } else {
                    Expr::BuiltinConstP(Box::new(a))
                }
            }
            Expr::StmtExpr { stmts, value } => {
                let mut stmts = self.fold_stmt_list(stmts);
                let mut value = self.fold_expr(*value);
                let map = self.collect_invariant_local_consts(&stmts);
                if !map.is_empty() {
                    stmts = self.fold_stmt_list(
                        stmts.into_iter().map(|s| subst_rvalue_consts_stmt(s, &map)).collect(),
                    );
                    value = self.fold_expr(subst_rvalue_consts_expr(value, &map));
                }
                // Drop dead pure local variable declarations whose symbols are no longer referenced.
                for i in 0..stmts.len() {
                    if !matches!(stmts[i], Stmt::Decl(_)) {
                        continue;
                    }
                    let mut keep = Vec::new();
                    if let Stmt::Decl(vars) = &stmts[i] {
                        for vd in vars {
                            if self.syms[vd.sym].is_volatile()
                                || vd.init.as_ref().map_or(false, |e| !self.is_pure_expr(e))
                            {
                                keep.push(true);
                                continue;
                            }
                            let sym = vd.sym;
                            if vd.init.is_none() && matches!(self.sym_ty(sym), Type::Func { .. }) {
                                keep.push(false);
                                continue;
                            }
                            let used_elsewhere = expr_uses_sym(&value, sym)
                                || stmts.iter().enumerate().any(|(j, s)| j != i && stmt_uses_sym(s, sym));
                            keep.push(used_elsewhere);
                        }
                    }
                    if let Stmt::Decl(vars) = &mut stmts[i] {
                        let mut k = 0;
                        vars.retain(|_| {
                            let r = keep[k];
                            k += 1;
                            r
                        });
                        if vars.is_empty() {
                            stmts[i] = Stmt::Empty;
                        }
                    }
                }
                if stmts.iter().all(stmt_is_noop) {
                    return value;
                }
                if let Expr::Ident(rs) = &value {
                    fn flatten_noops<'a>(s: &'a Stmt, out: &mut Vec<&'a Stmt>) {
                        match s {
                            Stmt::Empty | Stmt::Loc { .. } => {}
                            Stmt::Block(v) | Stmt::Seq(v) => {
                                for x in v { flatten_noops(x, out); }
                            }
                            other => out.push(other),
                        }
                    }
                    let mut flat = Vec::new();
                    for s in &stmts {
                        flatten_noops(s, &mut flat);
                    }
                    // Pattern from try_inline_general after dead branch elimination:
                    // [(optional Decl(rs)), Expr(rs = rhs), (optional Goto(lbl)), (optional Label(lbl, Empty))]
                    let core = match flat.last() {
                        Some(Stmt::Label { name, body }) if stmt_is_noop(body) => {
                            let without_lbl = &flat[..flat.len() - 1];
                            match without_lbl.last() {
                                Some(Stmt::Goto { label }) if label == name => &without_lbl[..without_lbl.len() - 1],
                                _ => without_lbl,
                            }
                        }
                        _ => &flat[..],
                    };
                    if let Some(Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs))) = core.last() {
                        if matches!(lhs.as_ref(), Expr::Ident(s) if *s == *rs)
                            && !expr_uses_sym(rhs, *rs)
                            && core[..core.len() - 1].iter().all(|s| match s {
                                Stmt::Decl(vars) => vars.iter().all(|vd| {
                                    (vd.sym == *rs && vd.init.is_none())
                                        || (!expr_uses_sym(rhs, vd.sym)
                                            && vd.init.as_ref().map_or(true, |e| self.is_pure_expr(e)))
                                }),
                                _ => false,
                            })
                        {
                            return (**rhs).clone();
                        }
                    }
                }
                Expr::StmtExpr {
                    stmts,
                    value: Box::new(value),
                }
            }
            Expr::ComplexLit { ty, re, im } => Expr::ComplexLit {
                ty,
                re: Box::new(self.fold_expr(*re)),
                im: Box::new(self.fold_expr(*im)),
            },
            Expr::ComplexPart { imag, e } => Expr::ComplexPart { imag, e: Box::new(self.fold_expr(*e)) },
            Expr::AtomicOp { kind, ptr, val, expected } => Expr::AtomicOp {
                kind,
                ptr: Box::new(self.fold_expr(*ptr)),
                val: val.map(|x| Box::new(self.fold_expr(*x))),
                expected: expected.map(|x| Box::new(self.fold_expr(*x))),
            },
            Expr::VaArg(ap, ty) => Expr::VaArg(Box::new(self.fold_expr(*ap)), ty),
            other => other,
        }
    }

    // ---------- small-function inlining (AST level, -O2) ----------
    fn inline_program(&mut self) {
        self.propagate_local_sym_consts();
        let passes = match self.opt_level {
            0 => 1,
            1 => 1,
            2 | 4 => 3,
            _ => 4,
        };
        for _ in 0..passes {
            let mut def_idx: HashMap<SymId, usize> = HashMap::new();
            for (idx, f) in self.funcs.iter().enumerate() {
                if self.syms[f.sym].defined && (!f.body.is_empty() || !def_idx.contains_key(&f.sym)) {
                    def_idx.insert(f.sym, idx);
                }
            }
            let mut targets: HashMap<SymId, usize> = HashMap::new();
            for (idx, f) in self.funcs.iter().enumerate() {
                if def_idx.get(&f.sym) != Some(&idx) {
                    continue;
                }
                if self.func_inlinable(f) || self.func_asm_goto_inlinable(f) || self.func_general_inlinable(f) {
                    targets.insert(f.sym, idx);
                }
            }
            if targets.is_empty() {
                break;
            }
            for ci in 0..self.funcs.len() {
                let caller_sym = self.funcs[ci].sym;
                let mut frame_next = self.funcs[ci].frame_size;
                let body = std::mem::take(&mut self.funcs[ci].body);
                let body: Vec<Stmt> = body
                    .into_iter()
                    .map(|s| self.inline_stmt(s, caller_sym, &targets, &mut frame_next))
                    .collect();
                self.funcs[ci].body = body;
                self.funcs[ci].frame_size = frame_next;
            }
            if self.opt_level >= 1 {
                self.fold_program();
            }
        }
    }

    fn propagate_local_sym_consts(&mut self) {
        for ci in 0..self.funcs.len() {
            let mut mutated = HashSet::new();
            for s in &self.funcs[ci].body {
                collect_mutated_syms_stmt(s, &mut mutated);
            }
            let mut map: HashMap<SymId, Expr> = HashMap::new();
            for s in &self.funcs[ci].body {
                if let Stmt::Decl(vars) = s {
                    for vd in vars {
                        if !self.syms[vd.sym].is_global && !mutated.contains(&vd.sym) {
                            if let Some(init) = &vd.init {
                                if self.is_sym_const_expr(init) {
                                    map.insert(vd.sym, init.clone());
                                }
                            }
                        }
                    }
                }
            }
            if !map.is_empty() {
                let body = std::mem::take(&mut self.funcs[ci].body);
                self.funcs[ci].body = body.into_iter().map(|s| subst_sym_const_in_calls_stmt(s, &map)).collect();
            }
        }
    }

    fn func_inlinable(&self, f: &FuncDef) -> bool {
        if f.noinline {
            return false;
        }
        if self.opt_level == 0 && !f.always_inline {
            return false;
        }
        let s = &self.syms[f.sym];
        if !s.defined {
            return false;
        }
        match self.ty(s.ty) {
            Type::Func { varargs, .. } if !varargs => {}
            _ => return false,
        }
        if f.sret.is_some() || f.va_area.is_some() || f.params.len() > 8 {
            return false;
        }
        let fret = self.ty(f.ret);
        if self.struct_return_mem(fret) {
            return false;
        }
        if matches!(fret, Type::F80 | Type::Complex(_)) || crate::codegen::is_wide_type(fret) {
            return false;
        }
        let is_void = matches!(fret, Type::Void);
        let (decl_slice, ret_expr) = match extract_inline_body_for(&f.body, is_void) {
            Some(x) => x,
            None => return false,
        };
        if f.params.iter().any(|p| {
            let ty = self.sym_ty(*p);
            let bad_ty = matches!(ty, Type::Struct { .. } | Type::Array(..) | Type::Func { .. } | Type::F80 | Type::Complex(_))
                || crate::codegen::is_wide_type(ty);
            bad_ty && (decl_slice.iter().any(|st| stmt_uses_sym(st, *p)) || expr_uses_sym(&ret_expr, *p))
        }) {
            return false;
        }
        let mut count = 0usize;
        for stmt in decl_slice {
            match stmt {
                Stmt::Empty | Stmt::Loc { .. } => {}
                Stmt::Decl(vars) => {
                    if vars.iter().any(|v| self.syms[v.sym].is_global) {
                        return false;
                    }
                    if scan_stmt_inline(stmt, f.sym, &mut count, false) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        let max_nodes = if f.always_inline {
            512
        } else {
            match self.opt_level {
                1 => 32,
                2 => 96,
                3 => 200,
                4 => 16,
                _ => 0,
            }
        };
        !scan_expr_inline(&ret_expr, f.sym, &mut count, false) && count <= max_nodes
    }

    fn clone_sym_in_frame(&mut self, old: SymId, frame_next: &mut usize) -> SymId {
        let mut ns = self.syms[old].clone();
        let slot = alloc_inline_slot(frame_next, self.ty(ns.ty), ns.align, self.target);
        ns.slot = Some(slot);
        self.syms.push(ns);
        self.syms.len() - 1
    }

    /// Recognise `static __always_inline` helpers whose body is an inline
    /// `asm` / `asm goto` statement optionally followed by `return <expr>;`
    /// or labelled `return <expr>;` arms (e.g. Linux's `_static_cpu_has`,
    /// `rip_rel_ptr`, `alternative_msr_write`). When called with constant
    /// integer or symbolic-address arguments, we substitute them directly so
    /// `"i"` constraints fold.
    fn func_asm_goto_inlinable(&self, f: &FuncDef) -> bool {
        if !f.always_inline || f.noinline || !self.syms[f.sym].defined {
            return false;
        }
        if f.params.is_empty() || f.params.len() > 4 || f.sret.is_some() || f.va_area.is_some() {
            return false;
        }
        let Some(asm_idx) = f.body.iter().position(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty)) else {
            return false;
        };
        let has_labels = match &f.body[asm_idx] {
            Stmt::InlineAsmExt { labels, .. } => !labels.is_empty(),
            _ => return false,
        };
        if has_labels {
            f.body[asm_idx + 1..].iter().all(|s| {
                matches!(s, Stmt::Loc { .. } | Stmt::Empty)
                    || matches!(s, Stmt::Label { body, .. } if unwrap_label_ret(body).is_some())
            })
        } else {
            let non_loc: Vec<&Stmt> = f.body[asm_idx..].iter().filter(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty)).collect();
            non_loc.len() == 1
                || (non_loc.len() == 2 && unwrap_label_ret(non_loc[1]).is_some())
        }
    }

    fn is_sym_const_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.is_sym_const_expr(inner),
            Expr::UnaryOp(UnOp::Addr, inner) => self.is_sym_lvalue(inner),
            Expr::Ident(sym) => {
                let s = &self.syms[*sym];
                (s.is_global || s.is_func) && matches!(self.ty(s.ty), Type::Array(..) | Type::Func { .. })
            }
            Expr::Field(base, _) => {
                matches!(self.expr_type(e), Type::Array(..)) && self.is_sym_lvalue(base)
            }
            Expr::BinOp(BinOp::Add, l, r) => {
                (self.is_sym_const_expr(l) && self.const_eval_ice(r).is_some())
                    || (self.is_sym_const_expr(r) && self.const_eval_ice(l).is_some())
            }
            _ => false,
        }
    }

    fn is_sym_lvalue(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => {
                let s = &self.syms[*sym];
                s.is_global || s.is_func
            }
            Expr::Field(base, _) => self.is_sym_lvalue(base),
            Expr::Index(arr, idx) => self.is_sym_lvalue(arr) && self.const_eval_ice(idx).is_some(),
            Expr::UnaryOp(UnOp::Deref, inner) => self.is_sym_const_expr(inner),
            Expr::Qual(_, inner) => self.is_sym_lvalue(inner),
            Expr::Cast(to, inner) if matches!(self.ty(*to), Type::Ptr(_)) => self.is_sym_lvalue(inner),
            _ => false,
        }
    }

    fn subst_const_expr(&self, e: Expr, cmap: &HashMap<SymId, Expr>) -> Expr {
        let e = subst_rvalue_consts_expr(e, cmap);
        self.fold_expr(e)
    }

    fn try_inline_asm_goto(&mut self, tidx: usize, args: &[Expr], frame_next: &mut usize) -> Option<Expr> {
        let (params, ret_ty, template, outputs, inputs, clobbers, labels, tail) = {
            let f = &self.funcs[tidx];
            if !self.func_asm_goto_inlinable(f) || args.len() != f.params.len() {
                return None;
            }
            let asm_idx = f.body.iter().position(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty))?;
            let (template, outputs, inputs, clobbers, labels) = match &f.body[asm_idx] {
                Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels } => {
                    (template.clone(), outputs.clone(), inputs.clone(), clobbers.clone(), labels.clone())
                }
                _ => return None,
            };
            (f.params.clone(), f.ret.clone(), template, outputs, inputs, clobbers, labels, f.body[asm_idx + 1..].to_vec())
        };
        let mut any_const = false;
        let mut cmap: HashMap<SymId, Expr> = HashMap::new();
        let mut pre_stmts: Vec<Stmt> = Vec::new();
        for (&psym, arg) in params.iter().zip(args.iter()) {
            if let Some(v) = self.const_eval_ice(arg) {
                any_const = true;
                let pty_id = self.syms[psym].ty;
                let val = Expr::Int(v);
                let cexpr = if self.expr_type(&val) == *self.ty(pty_id) {
                    val
                } else {
                    Expr::Cast(pty_id, Box::new(val))
                };
                cmap.insert(psym, cexpr);
            } else if self.is_sym_const_expr(arg) {
                any_const = true;
                cmap.insert(psym, arg.clone());
            } else {
                let pty = self.sym_ty(psym).clone();
                let tmp = self.alloc_sym_in_frame(pty, frame_next);
                pre_stmts.push(Stmt::Decl(vec![VarDef { sym: tmp, init: Some(arg.clone()) }]));
                cmap.insert(psym, Expr::Ident(tmp));
            }
        }
        if !any_const {
            return None;
        }
        // Only require all-const when the body uses asm goto labels.
        if !labels.is_empty() && !pre_stmts.is_empty() {
            return None;
        }
        // Any parameter written by an output operand gets a dedicated temp local
        // so `inputs` can keep the substituted constant (e.g. `rip_rel_ptr`).
        let mut out_map: HashMap<SymId, Expr> = HashMap::new();
        let new_outputs: Vec<AsmOperand> = outputs
            .into_iter()
            .map(|mut o| {
                if let Expr::Ident(psym) = o.expr.as_ref() {
                    if params.contains(psym) {
                        let out_sym = out_map.entry(*psym).or_insert_with(|| {
                            let pty = self.sym_ty(*psym).clone();
                            let tmp = self.alloc_sym_in_frame(pty, frame_next);
                            pre_stmts.push(Stmt::Decl(vec![VarDef { sym: tmp, init: None }]));
                            Expr::Ident(tmp)
                        }).clone();
                        o.expr = Box::new(out_sym);
                        return o;
                    }
                }
                o.expr = Box::new(self.subst_const_expr(*o.expr, &cmap));
                o
            })
            .collect();
        let new_inputs: Vec<AsmOperand> = inputs
            .into_iter()
            .map(|mut o| { o.expr = Box::new(self.subst_const_expr(*o.expr, &cmap)); o })
            .collect();
        if labels.is_empty() {
            let mut stmts = pre_stmts;
            stmts.push(Stmt::InlineAsmExt {
                template,
                outputs: new_outputs,
                inputs: new_inputs,
                clobbers,
                labels: vec![],
            });
            let value = match tail.first() {
                Some(Stmt::Return(Some(rexpr))) => {
                    let mut rmap = cmap;
                    for (k, v) in out_map {
                        rmap.insert(k, v);
                    }
                    self.subst_const_expr(rexpr.clone(), &rmap)
                }
                _ => Expr::Int(0),
            };
            return Some(Expr::StmtExpr { stmts, value: Box::new(value) });
        }
        let rest: Vec<(String, Expr)> = tail
            .iter()
            .filter_map(|s| match s {
                Stmt::Label { name, body } => unwrap_label_ret(body).map(|e| (name.clone(), e.clone())),
                _ => None,
            })
            .collect();
        self.static_counter += 1;
        let tag = self.static_counter;
        let mut lmap: HashMap<String, String> = HashMap::new();
        let new_labels: Vec<String> = labels
            .iter()
            .map(|l| {
                let nl = format!("__inl_{}_{}", tag, l);
                lmap.insert(l.clone(), nl.clone());
                nl
            })
            .collect();
        let mut new_template = template;
        for (old, new_l) in &lmap {
            new_template = new_template.replace(&format!("%l[{}]", old), &format!("%l[{}]", new_l));
        }
        let res_sym = self.alloc_sym_in_frame(self.ty(ret_ty).clone(), frame_next);
        let end_label = format!("__inl_{}_end", tag);
        let mut stmts: Vec<Stmt> = pre_stmts;
        stmts.push(Stmt::Decl(vec![VarDef { sym: res_sym, init: None }]));
        stmts.push(Stmt::InlineAsmExt {
            template: new_template,
            outputs: new_outputs,
            inputs: new_inputs,
            clobbers,
            labels: new_labels,
        });
        for (lname, rexpr) in rest {
            let nl = lmap.get(&lname).cloned().unwrap_or_else(|| format!("__inl_{}_{}", tag, lname));
            let val = self.subst_const_expr(rexpr, &cmap);
            stmts.push(Stmt::Label {
                name: nl,
                body: Box::new(Stmt::Seq(vec![
                    Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res_sym)), Box::new(val))),
                    Stmt::Goto { label: end_label.clone() },
                ])),
            });
        }
        stmts.push(Stmt::Label { name: end_label, body: Box::new(Stmt::Empty) });
        Some(Expr::StmtExpr { stmts, value: Box::new(Expr::Ident(res_sym)) })
    }

    fn alloc_sym_in_frame(&mut self, ty: Type, frame_next: &mut usize) -> SymId {
        let slot = alloc_inline_slot(frame_next, &ty, None, self.target);
        let tid = self.intern_ty(ty);
        let ns = Sym {
            name: String::new(),
            ty: tid,
            slot: Some(slot),
            is_func: false,
            is_typedef: false,
            is_global: false,
            defined: true,
            const_value: None,
            align: None,
            tls: false,
            qnode: QNode::default(),
            asm_name: None,
            is_vla: false,
            is_weak: false,
            is_noreturn: false,
            is_register: false,
            visibility: None,
            section: None,
            decl_line: 0,
        };
        self.syms.push(ns);
        self.syms.len() - 1
    }

    fn func_general_inlinable(&self, f: &FuncDef) -> bool {
        if f.noinline || !(f.always_inline || (f.is_static && f.is_inline)) {
            return false;
        }
        if self.opt_level == 0 && !f.always_inline {
            return false;
        }
        let s = &self.syms[f.sym];
        if !s.defined {
            return false;
        }
        match self.ty(s.ty) {
            Type::Func { varargs, .. } if !varargs => {}
            _ => return false,
        }
        if f.sret.is_some() || f.va_area.is_some() || f.params.len() > 8 {
            return false;
        }
        let fret = self.ty(f.ret);
        if self.struct_return_mem(fret)
            || matches!(fret, Type::F80 | Type::Complex(_))
            || crate::codegen::is_wide_type(fret)
        {
            return false;
        }
        if f.params.iter().any(|p| {
            let ty = self.sym_ty(*p);
            matches!(ty, Type::Array(..) | Type::Func { .. } | Type::F80 | Type::Complex(_))
                || crate::codegen::is_wide_type(ty)
        }) {
            return false;
        }
        let max_nodes = if f.always_inline { 16384 } else { 256 };
        let mut count = 0usize;
        fn scan_general(p: &Parser, s: &Stmt, self_sym: SymId, count: &mut usize, max_nodes: usize) -> bool {
            *count += 1;
            if *count > max_nodes {
                return true;
            }
            match s {
                Stmt::Empty | Stmt::Loc { .. } => false,
                Stmt::Decl(vars) => vars.iter().any(|v| {
                    let is_local_extern_fn = v.init.is_none()
                        && (!p.syms[v.sym].defined || matches!(p.sym_ty(v.sym), Type::Func { .. }));
                    (p.syms[v.sym].is_global && !is_local_extern_fn)
                        || p.syms[v.sym].is_vla
                        || v.init.as_ref().map_or(false, |e| scan_expr_inline(e, self_sym, count, true))
                }),
                Stmt::Expr(e) => scan_expr_inline(e, self_sym, count, true),
                Stmt::Return(opt) => opt.as_ref().map_or(false, |e| scan_expr_inline(e, self_sym, count, true)),
                Stmt::If { cond, then, els } => {
                    scan_expr_inline(cond, self_sym, count, true)
                        || scan_general(p, then, self_sym, count, max_nodes)
                        || els.as_ref().map_or(false, |e| scan_general(p, e, self_sym, count, max_nodes))
                }
                Stmt::Block(v) | Stmt::Seq(v) => v.iter().any(|x| scan_general(p, x, self_sym, count, max_nodes)),
                Stmt::Switch { tag, cases } => {
                    scan_expr_inline(tag, self_sym, count, true)
                        || cases.iter().any(|c| {
                            c.exprs.iter().any(|e| scan_expr_inline(e, self_sym, count, true))
                                || scan_general(p, &c.body, self_sym, count, max_nodes)
                        })
                }
                Stmt::While { cond, body } => {
                    scan_expr_inline(cond, self_sym, count, true)
                        || scan_general(p, body, self_sym, count, max_nodes)
                }
                Stmt::DoWhile { body, cond } => {
                    scan_general(p, body, self_sym, count, max_nodes)
                        || scan_expr_inline(cond, self_sym, count, true)
                }
                Stmt::For { init, cond, step, body } => {
                    init.as_ref().map_or(false, |i| scan_general(p, i, self_sym, count, max_nodes))
                        || cond.as_ref().map_or(false, |c| scan_expr_inline(c, self_sym, count, true))
                        || step.as_ref().map_or(false, |s| scan_expr_inline(s, self_sym, count, true))
                        || scan_general(p, body, self_sym, count, max_nodes)
                }
                Stmt::Break | Stmt::Continue | Stmt::Goto { .. } | Stmt::InlineAsm(_) => false,
                Stmt::InlineAsmExt { outputs, inputs, .. } => {
                    outputs.iter().any(|o| scan_expr_inline(&o.expr, self_sym, count, true))
                        || inputs.iter().any(|i| scan_expr_inline(&i.expr, self_sym, count, true))
                }
                Stmt::Label { body, .. } => scan_general(p, body, self_sym, count, max_nodes),
                _ => true,
            }
        }
        !f.body.iter().any(|st| scan_general(self, st, f.sym, &mut count, max_nodes)) && count <= max_nodes
    }

    fn try_inline_general(&mut self, tidx: usize, args: Vec<Expr>, frame_next: &mut usize) -> Option<Expr> {
        if !self.func_general_inlinable(&self.funcs[tidx]) {
            return None;
        }
        let (params, body, ret_ty) = {
            let f = &self.funcs[tidx];
            (f.params.clone(), f.body.clone(), f.ret.clone())
        };
        if args.len() != params.len() {
            return None;
        }
        let mut mutated = HashSet::new();
        for st in &body {
            collect_mutated_syms_stmt(st, &mut mutated);
        }
        let mut map: HashMap<SymId, SymId> = HashMap::new();
        let mut const_map: HashMap<SymId, Expr> = HashMap::new();
        let mut stmts: Vec<Stmt> = Vec::new();
        for (psym, arg) in params.iter().zip(args) {
            let used = body.iter().any(|st| stmt_uses_sym(st, *psym));
            if !used {
                if !self.is_pure_expr(&arg) {
                    stmts.push(Stmt::Expr(arg));
                }
                continue;
            }
            if !mutated.contains(psym) && (self.is_sym_const_expr(&arg) || self.const_eval_ice(&arg).is_some()) {
                let pty_id = self.syms[*psym].ty;
                let cexpr = if self.expr_type(&arg) == *self.ty(pty_id) {
                    arg
                } else {
                    Expr::Cast(pty_id, Box::new(arg))
                };
                const_map.insert(*psym, cexpr);
                continue;
            }
            let temp = self.clone_sym_in_frame(*psym, frame_next);
            map.insert(*psym, temp);
            stmts.push(Stmt::Decl(vec![VarDef { sym: temp, init: Some(arg) }]));
        }
        fn collect_decl_syms_expr(e: &Expr, out: &mut Vec<SymId>) {
            match e {
                Expr::StmtExpr { stmts, value } => {
                    for s in stmts { collect_decl_syms_rec(s, out); }
                    collect_decl_syms_expr(value, out);
                }
                Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                    collect_decl_syms_expr(a, out);
                    collect_decl_syms_expr(b, out);
                }
                Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) => {
                    collect_decl_syms_expr(a, out);
                }
                Expr::Cond(a, b, c) => {
                    collect_decl_syms_expr(a, out);
                    collect_decl_syms_expr(b, out);
                    collect_decl_syms_expr(c, out);
                }
                Expr::Call { callee, args, .. } => {
                    collect_decl_syms_expr(callee, out);
                    for a in args { collect_decl_syms_expr(a, out); }
                }
                Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                    for en in es { collect_decl_syms_expr(&en.value, out); }
                }
                _ => {}
            }
        }
        fn collect_decl_syms_rec(s: &Stmt, out: &mut Vec<SymId>) {
            match s {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        out.push(vd.sym);
                        if let Some(init) = &vd.init {
                            collect_decl_syms_expr(init, out);
                        }
                    }
                }
                Stmt::Expr(e) => collect_decl_syms_expr(e, out),
                Stmt::Return(Some(e)) => collect_decl_syms_expr(e, out),
                Stmt::Block(v) | Stmt::Seq(v) => {
                    for x in v { collect_decl_syms_rec(x, out); }
                }
                Stmt::If { cond, then, els } => {
                    collect_decl_syms_expr(cond, out);
                    collect_decl_syms_rec(then, out);
                    if let Some(e) = els { collect_decl_syms_rec(e, out); }
                }
                Stmt::Switch { tag, cases } => {
                    collect_decl_syms_expr(tag, out);
                    for c in cases { collect_decl_syms_rec(&c.body, out); }
                }
                Stmt::While { cond, body } => {
                    collect_decl_syms_expr(cond, out);
                    collect_decl_syms_rec(body, out);
                }
                Stmt::DoWhile { body, cond } => {
                    collect_decl_syms_rec(body, out);
                    collect_decl_syms_expr(cond, out);
                }
                Stmt::For { init, cond, step, body } => {
                    if let Some(i) = init { collect_decl_syms_rec(i, out); }
                    if let Some(c) = cond { collect_decl_syms_expr(c, out); }
                    if let Some(s) = step { collect_decl_syms_expr(s, out); }
                    collect_decl_syms_rec(body, out);
                }
                Stmt::Label { body, .. } => collect_decl_syms_rec(body, out),
                Stmt::InlineAsmExt { outputs, inputs, .. } => {
                    for o in outputs { collect_decl_syms_expr(&o.expr, out); }
                    for i in inputs { collect_decl_syms_expr(&i.expr, out); }
                }
                _ => {}
            }
        }
        let mut locals = Vec::new();
        for st in &body {
            collect_decl_syms_rec(st, &mut locals);
        }
        for lsym in locals {
            if !self.syms[lsym].is_global {
                let ns = self.clone_sym_in_frame(lsym, frame_next);
                map.insert(lsym, ns);
            }
        }
        self.static_counter += 1;
        let inl_tag = self.static_counter;
        fn remap_labels_expr(e: Expr, tag: usize) -> Expr {
            match e {
                Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
                    stmts: stmts.into_iter().map(|s| remap_labels_stmt(s, tag)).collect(),
                    value: Box::new(remap_labels_expr(*value, tag)),
                },
                Expr::BinOp(op, a, b) => Expr::BinOp(op, Box::new(remap_labels_expr(*a, tag)), Box::new(remap_labels_expr(*b, tag))),
                Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(remap_labels_expr(*a, tag))),
                Expr::Cast(to, a) => Expr::Cast(to, Box::new(remap_labels_expr(*a, tag))),
                Expr::Qual(q, a) => Expr::Qual(q, Box::new(remap_labels_expr(*a, tag))),
                Expr::Cond(a, b, c) => Expr::Cond(
                    Box::new(remap_labels_expr(*a, tag)),
                    Box::new(remap_labels_expr(*b, tag)),
                    Box::new(remap_labels_expr(*c, tag)),
                ),
                Expr::Assign(op, a, b) => Expr::Assign(op, Box::new(remap_labels_expr(*a, tag)), Box::new(remap_labels_expr(*b, tag))),
                Expr::IncDec { inc, pre, e } => Expr::IncDec { inc, pre, e: Box::new(remap_labels_expr(*e, tag)) },
                Expr::Index(a, b) => Expr::Index(Box::new(remap_labels_expr(*a, tag)), Box::new(remap_labels_expr(*b, tag))),
                Expr::Field(a, n) => Expr::Field(Box::new(remap_labels_expr(*a, tag)), n),
                Expr::PtrField(a, n) => Expr::PtrField(Box::new(remap_labels_expr(*a, tag)), n),
                Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| remap_labels_expr(x, tag)).collect()),
                Expr::Call { callee, args, ret_buf } => Expr::Call {
                    callee: Box::new(remap_labels_expr(*callee, tag)),
                    args: args.into_iter().map(|x| remap_labels_expr(x, tag)).collect(),
                    ret_buf,
                },
                other => other,
            }
        }
        fn remap_labels_stmt(s: Stmt, tag: usize) -> Stmt {
            match s {
                Stmt::Label { name, body } => Stmt::Label {
                    name: format!("__inl_g_{}_{}", tag, name),
                    body: Box::new(remap_labels_stmt(*body, tag)),
                },
                Stmt::Goto { label } => Stmt::Goto {
                    label: format!("__inl_g_{}_{}", tag, label),
                },
                Stmt::Expr(e) => Stmt::Expr(remap_labels_expr(e, tag)),
                Stmt::Return(opt) => Stmt::Return(opt.map(|e| remap_labels_expr(e, tag))),
                Stmt::Decl(vars) => Stmt::Decl(
                    vars.into_iter()
                        .map(|mut vd| {
                            vd.init = vd.init.map(|i| remap_labels_expr(i, tag));
                            vd
                        })
                        .collect(),
                ),
                Stmt::Block(v) => Stmt::Block(v.into_iter().map(|x| remap_labels_stmt(x, tag)).collect()),
                Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| remap_labels_stmt(x, tag)).collect()),
                Stmt::If { cond, then, els } => Stmt::If {
                    cond: remap_labels_expr(cond, tag),
                    then: Box::new(remap_labels_stmt(*then, tag)),
                    els: els.map(|e| Box::new(remap_labels_stmt(*e, tag))),
                },
                Stmt::While { cond, body } => Stmt::While {
                    cond: remap_labels_expr(cond, tag),
                    body: Box::new(remap_labels_stmt(*body, tag)),
                },
                Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                    body: Box::new(remap_labels_stmt(*body, tag)),
                    cond: remap_labels_expr(cond, tag),
                },
                Stmt::For { init, cond, step, body } => Stmt::For {
                    init: init.map(|i| Box::new(remap_labels_stmt(*i, tag))),
                    cond: cond.map(|c| remap_labels_expr(c, tag)),
                    step: step.map(|st| remap_labels_expr(st, tag)),
                    body: Box::new(remap_labels_stmt(*body, tag)),
                },
                Stmt::Switch { tag: t, cases } => Stmt::Switch {
                    tag: remap_labels_expr(t, tag),
                    cases: cases
                        .into_iter()
                        .map(|c| CaseDef {
                            exprs: c.exprs,
                            is_default: c.is_default,
                            body: remap_labels_stmt(c.body, tag),
                        })
                        .collect(),
                },
                Stmt::InlineAsmExt { mut template, outputs, inputs, clobbers, labels } => {
                    let new_labels = labels
                        .into_iter()
                        .map(|l| {
                            let nl = format!("__inl_g_{}_{}", tag, l);
                            template = template.replace(&format!("%l[{}]", l), &format!("%l[{}]", nl));
                            nl
                        })
                        .collect();
                    Stmt::InlineAsmExt {
                        template,
                        outputs,
                        inputs,
                        clobbers,
                        labels: new_labels,
                    }
                }
                other => other,
            }
        }
        let mut folded_body = Vec::with_capacity(body.len());
        for st in body {
            let st = if const_map.is_empty() { st } else { subst_rvalue_consts_stmt(st, &const_map) };
            let st = self.remap_stmt(st, &map);
            let st = remap_labels_stmt(st, inl_tag);
            folded_body.push(self.fold_stmt(st));
        }
        fn stmt_has_return(s: &Stmt) -> bool {
            match s {
                Stmt::Return(_) => true,
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_return),
                Stmt::If { then, els, .. } => stmt_has_return(then) || els.as_ref().map_or(false, |e| stmt_has_return(e)),
                Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_return(&c.body)),
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } | Stmt::Label { body, .. } => {
                    stmt_has_return(body)
                }
                _ => false,
            }
        }
        let is_void = matches!(self.ty(ret_ty), Type::Void);
        let last_non_noop = folded_body.iter().rposition(|s| !stmt_is_noop(s));
        if let Some(last_i) = last_non_noop {
            if matches!(folded_body[last_i], Stmt::Return(_)) && !folded_body[..last_i].iter().any(stmt_has_return) {
                let mut rest = folded_body.drain(..last_i).collect::<Vec<_>>();
                let ret_stmt = folded_body.remove(0);
                stmts.append(&mut rest);
                let opt_e = match ret_stmt {
                    Stmt::Return(opt_e) => opt_e,
                    _ => None,
                };
                let value = if is_void {
                    if let Some(e) = opt_e {
                        stmts.push(Stmt::Expr(e));
                    }
                    Expr::Cast(TID_VOID, Box::new(Expr::Int(0)))
                } else {
                    opt_e.unwrap_or(Expr::Int(0))
                };
                if stmts.iter().all(stmt_is_noop) {
                    return Some(value);
                }
                return Some(Expr::StmtExpr { stmts, value: Box::new(value) });
            }
        }
        if is_void && !folded_body.iter().any(stmt_has_return) {
            stmts.append(&mut folded_body);
            let value = Expr::Cast(TID_VOID, Box::new(Expr::Int(0)));
            if stmts.iter().all(stmt_is_noop) {
                return Some(value);
            }
            return Some(Expr::StmtExpr {
                stmts,
                value: Box::new(value),
            });
        }
        let res_sym = if is_void { None } else { Some(self.alloc_sym_in_frame(self.ty(ret_ty).clone(), frame_next)) };
        let end_label = format!("__inl_g_{}_end", inl_tag);
        fn rewrite_returns(s: Stmt, res_sym: Option<SymId>, end_label: &str) -> Stmt {
            match s {
                Stmt::Return(opt_e) => {
                    let mut seq = Vec::new();
                    if let Some(e) = opt_e {
                        if let Some(rs) = res_sym {
                            seq.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(rs)), Box::new(e))));
                        } else {
                            seq.push(Stmt::Expr(e));
                        }
                    }
                    seq.push(Stmt::Goto { label: end_label.to_string() });
                    Stmt::Seq(seq)
                }
                Stmt::Block(v) => Stmt::Block(v.into_iter().map(|x| rewrite_returns(x, res_sym, end_label)).collect()),
                Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| rewrite_returns(x, res_sym, end_label)).collect()),
                Stmt::If { cond, then, els } => Stmt::If {
                    cond,
                    then: Box::new(rewrite_returns(*then, res_sym, end_label)),
                    els: els.map(|e| Box::new(rewrite_returns(*e, res_sym, end_label))),
                },
                Stmt::While { cond, body } => Stmt::While {
                    cond,
                    body: Box::new(rewrite_returns(*body, res_sym, end_label)),
                },
                Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                    body: Box::new(rewrite_returns(*body, res_sym, end_label)),
                    cond,
                },
                Stmt::For { init, cond, step, body } => Stmt::For {
                    init: init.map(|i| Box::new(rewrite_returns(*i, res_sym, end_label))),
                    cond,
                    step,
                    body: Box::new(rewrite_returns(*body, res_sym, end_label)),
                },
                Stmt::Label { name, body } => Stmt::Label {
                    name,
                    body: Box::new(rewrite_returns(*body, res_sym, end_label)),
                },
                Stmt::Switch { tag, cases } => Stmt::Switch {
                    tag,
                    cases: cases
                        .into_iter()
                        .map(|c| CaseDef {
                            exprs: c.exprs,
                            is_default: c.is_default,
                            body: rewrite_returns(c.body, res_sym, end_label),
                        })
                        .collect(),
                },
                other => other,
            }
        }
        for st in folded_body {
            stmts.push(rewrite_returns(st, res_sym, &end_label));
        }
        stmts.push(Stmt::Label { name: end_label, body: Box::new(Stmt::Empty) });
        let value = match res_sym {
            Some(rs) => Expr::Ident(rs),
            None => Expr::Cast(TID_VOID, Box::new(Expr::Int(0))),
        };
        Some(Expr::StmtExpr { stmts, value: Box::new(value) })
    }

    fn try_inline_call(&mut self, tidx: usize, args: Vec<Expr>, frame_next: &mut usize) -> Option<Expr> {
        let (params, decl_groups, ret_expr) = {
            let f = &self.funcs[tidx];
            let is_void = matches!(self.ty(f.ret), Type::Void);
            let (decl_slice, ret) = match extract_inline_body_for(&f.body, is_void) {
                Some(x) => x,
                None => return None,
            };
            let mut decls: Vec<Vec<VarDef>> = Vec::new();
            for stmt in decl_slice {
                match stmt {
                    Stmt::Empty | Stmt::Loc { .. } => {}
                    Stmt::Decl(v) => decls.push(v.clone()),
                    _ => return None,
                }
            }
            (f.params.clone(), decls, ret)
        };
        if args.len() != params.len() {
            return None;
        }
        let mut map: HashMap<SymId, SymId> = HashMap::new();
        let mut cmap: HashMap<SymId, Expr> = HashMap::new();
        let mut stmts: Vec<Stmt> = Vec::new();
        for (psym, arg) in params.iter().zip(args) {
            let used = decl_groups.iter().any(|g| g.iter().any(|vd| vd.init.as_ref().map_or(false, |e| expr_uses_sym(e, *psym))))
                || expr_uses_sym(&ret_expr, *psym);
            if !used {
                if !self.is_pure_expr(&arg) {
                    stmts.push(Stmt::Expr(arg));
                }
                continue;
            }
            if self.is_sym_const_expr(&arg) || self.const_eval_ice(&arg).is_some() {
                let pty_id = self.syms[*psym].ty;
                let cexpr = if self.expr_type(&arg) == *self.ty(pty_id) {
                    arg
                } else {
                    Expr::Cast(pty_id, Box::new(arg))
                };
                cmap.insert(*psym, cexpr);
                continue;
            }
            let temp = self.clone_sym_in_frame(*psym, frame_next);
            map.insert(*psym, temp);
            stmts.push(Stmt::Decl(vec![VarDef { sym: temp, init: Some(arg) }]));
        }
        for vd_list in decl_groups {
            let mut new_vars = Vec::new();
            for vd in vd_list {
                let ns = self.clone_sym_in_frame(vd.sym, frame_next);
                map.insert(vd.sym, ns);
                let init = vd.init.map(|e| {
                    let e = self.remap_expr(e, &map);
                    if cmap.is_empty() { e } else { self.subst_const_expr(e, &cmap) }
                });
                new_vars.push(VarDef { sym: ns, init });
            }
            stmts.push(Stmt::Decl(new_vars));
        }
        let value = {
            let v = self.remap_expr(ret_expr, &map);
            if cmap.is_empty() { v } else { self.subst_const_expr(v, &cmap) }
        };
        if stmts.iter().all(stmt_is_noop) {
            Some(value)
        } else {
            Some(Expr::StmtExpr { stmts, value: Box::new(value) })
        }
    }

    fn remap_expr(&self, e: Expr, map: &HashMap<SymId, SymId>) -> Expr {
        match e {
            Expr::Ident(s) => Expr::Ident(map.get(&s).copied().unwrap_or(s)),
            Expr::BinOp(op, l, r) => Expr::BinOp(op, Box::new(self.remap_expr(*l, map)), Box::new(self.remap_expr(*r, map))),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(self.remap_expr(*a, map))),
            Expr::Cast(to, a) => Expr::Cast(to, Box::new(self.remap_expr(*a, map))),
            Expr::Qual(q, a) => Expr::Qual(q, Box::new(self.remap_expr(*a, map))),
            Expr::Cond(a, b, c) => Expr::Cond(
                Box::new(self.remap_expr(*a, map)),
                Box::new(self.remap_expr(*b, map)),
                Box::new(self.remap_expr(*c, map)),
            ),
            Expr::Call { callee, args, ret_buf } => Expr::Call {
                callee: Box::new(self.remap_expr(*callee, map)),
                args: args.into_iter().map(|a| self.remap_expr(a, map)).collect(),
                ret_buf,
            },
            Expr::Assign(op, l, r) => Expr::Assign(op, Box::new(self.remap_expr(*l, map)), Box::new(self.remap_expr(*r, map))),
            Expr::IncDec { inc, pre, e } => Expr::IncDec { inc, pre, e: Box::new(self.remap_expr(*e, map)) },
            Expr::Index(a, b) => Expr::Index(Box::new(self.remap_expr(*a, map)), Box::new(self.remap_expr(*b, map))),
            Expr::Field(a, n) => Expr::Field(Box::new(self.remap_expr(*a, map)), n),
            Expr::PtrField(a, n) => Expr::PtrField(Box::new(self.remap_expr(*a, map)), n),
            Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| self.remap_expr(x, map)).collect()),
            Expr::InitList(es) => Expr::InitList(
                es.into_iter()
                    .map(|en| InitEntry { designator: en.designator, value: self.remap_expr(en.value, map) })
                    .collect(),
            ),
            Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
                sym,
                entries: entries
                    .into_iter()
                    .map(|en| InitEntry { designator: en.designator, value: self.remap_expr(en.value, map) })
                    .collect(),
            },
            Expr::Sizeof { ty, e } => Expr::Sizeof { ty, e: e.map(|x| Box::new(self.remap_expr(*x, map))) },
            Expr::BuiltinConstP(a) => Expr::BuiltinConstP(Box::new(self.remap_expr(*a, map))),
            Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
                stmts: stmts
                    .into_iter()
                    .map(|s| self.remap_stmt(s, map))
                    .collect(),
                value: Box::new(self.remap_expr(*value, map)),
            },
            Expr::ComplexLit { ty, re, im } => Expr::ComplexLit {
                ty,
                re: Box::new(self.remap_expr(*re, map)),
                im: Box::new(self.remap_expr(*im, map)),
            },
            Expr::ComplexPart { imag, e } => Expr::ComplexPart { imag, e: Box::new(self.remap_expr(*e, map)) },
            Expr::AtomicOp { kind, ptr, val, expected } => Expr::AtomicOp {
                kind,
                ptr: Box::new(self.remap_expr(*ptr, map)),
                val: val.map(|x| Box::new(self.remap_expr(*x, map))),
                expected: expected.map(|x| Box::new(self.remap_expr(*x, map))),
            },
            Expr::VaArg(ap, ty) => Expr::VaArg(Box::new(self.remap_expr(*ap, map)), ty),
            other => other,
        }
    }

    fn remap_stmt(&self, s: Stmt, map: &HashMap<SymId, SymId>) -> Stmt {
        match s {
            Stmt::Block(v) => Stmt::Block(v.into_iter().map(|x| self.remap_stmt(x, map)).collect()),
            Stmt::Decl(vars) => Stmt::Decl(
                vars.into_iter()
                    .map(|vd| VarDef {
                        sym: map.get(&vd.sym).copied().unwrap_or(vd.sym),
                        init: vd.init.map(|e| self.remap_expr(e, map)),
                    })
                    .collect(),
            ),
            Stmt::Expr(e) => Stmt::Expr(self.remap_expr(e, map)),
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.remap_expr(cond, map),
                then: Box::new(self.remap_stmt(*then, map)),
                els: els.map(|e| Box::new(self.remap_stmt(*e, map))),
            },
            Stmt::While { cond, body } => Stmt::While {
                cond: self.remap_expr(cond, map),
                body: Box::new(self.remap_stmt(*body, map)),
            },
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: Box::new(self.remap_stmt(*body, map)),
                cond: self.remap_expr(cond, map),
            },
            Stmt::For { init, cond, step, body } => Stmt::For {
                init: init.map(|i| Box::new(self.remap_stmt(*i, map))),
                cond: cond.map(|c| self.remap_expr(c, map)),
                step: step.map(|s| self.remap_expr(s, map)),
                body: Box::new(self.remap_stmt(*body, map)),
            },
            Stmt::Switch { tag, cases } => Stmt::Switch {
                tag: self.remap_expr(tag, map),
                cases: cases
                    .into_iter()
                    .map(|c| CaseDef {
                        exprs: c.exprs.into_iter().map(|e| self.remap_expr(e, map)).collect(),
                        is_default: c.is_default, body: self.remap_stmt(c.body, map),
                    })
                    .collect(),
            },
            Stmt::Return(e) => Stmt::Return(e.map(|x| self.remap_expr(x, map))),
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: Box::new(self.remap_stmt(*body, map)),
            },
            Stmt::Vla { sym, size, elem_size } => Stmt::Vla {
                sym: map.get(&sym).copied().unwrap_or(sym),
                size: self.remap_expr(size, map),
                elem_size,
            },
            Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
                sp_save: map.get(&sp_save).copied().unwrap_or(sp_save),
                stmts: stmts.into_iter().map(|x| self.remap_stmt(x, map)).collect(),
            },
            Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| self.remap_stmt(x, map)).collect()),
            Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels } => Stmt::InlineAsmExt {
                template,
                outputs: outputs.into_iter().map(|mut o| { o.expr = Box::new(self.remap_expr(*o.expr, map)); o }).collect(),
                inputs: inputs.into_iter().map(|mut o| { o.expr = Box::new(self.remap_expr(*o.expr, map)); o }).collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    fn inline_stmt(
        &mut self,
        s: Stmt,
        caller: SymId,
        targets: &HashMap<SymId, usize>,
        frame_next: &mut usize,
    ) -> Stmt {
        match s {
            Stmt::Block(v) => Stmt::Block(
                v.into_iter()
                    .map(|x| self.inline_stmt(x, caller, targets, frame_next))
                    .collect(),
            ),
            Stmt::Seq(v) => Stmt::Seq(
                v.into_iter()
                    .map(|x| self.inline_stmt(x, caller, targets, frame_next))
                    .collect(),
            ),
            Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
                sp_save,
                stmts: stmts.into_iter()
                    .map(|x| self.inline_stmt(x, caller, targets, frame_next))
                    .collect(),
            },
            Stmt::Decl(vars) => Stmt::Decl(
                vars.into_iter()
                    .map(|mut vd| {
                        if let Some(i) = vd.init.take() {
                            vd.init = Some(self.inline_expr(i, caller, targets, frame_next));
                        }
                        vd
                    })
                    .collect(),
            ),
            Stmt::Expr(e) => Stmt::Expr(self.inline_expr(e, caller, targets, frame_next)),
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.inline_expr(cond, caller, targets, frame_next),
                then: Box::new(self.inline_stmt(*then, caller, targets, frame_next)),
                els: els.map(|e| Box::new(self.inline_stmt(*e, caller, targets, frame_next))),
            },
            Stmt::While { cond, body } => Stmt::While {
                cond: self.inline_expr(cond, caller, targets, frame_next),
                body: Box::new(self.inline_stmt(*body, caller, targets, frame_next)),
            },
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: Box::new(self.inline_stmt(*body, caller, targets, frame_next)),
                cond: self.inline_expr(cond, caller, targets, frame_next),
            },
            Stmt::For { init, cond, step, body } => Stmt::For {
                init: init.map(|i| Box::new(self.inline_stmt(*i, caller, targets, frame_next))),
                cond: cond.map(|c| self.inline_expr(c, caller, targets, frame_next)),
                step: step.map(|s| self.inline_expr(s, caller, targets, frame_next)),
                body: Box::new(self.inline_stmt(*body, caller, targets, frame_next)),
            },
            Stmt::Switch { tag, cases } => Stmt::Switch {
                tag: self.inline_expr(tag, caller, targets, frame_next),
                cases: cases
                    .into_iter()
                    .map(|c| CaseDef {
                        exprs: c
                            .exprs
                            .into_iter()
                            .map(|e| self.inline_expr(e, caller, targets, frame_next))
                            .collect(),
                        is_default: c.is_default, body: self.inline_stmt(c.body, caller, targets, frame_next),
                    })
                    .collect(),
            },
            Stmt::Return(e) => Stmt::Return(e.map(|x| self.inline_expr(x, caller, targets, frame_next))),
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: Box::new(self.inline_stmt(*body, caller, targets, frame_next)),
            },
            Stmt::Vla { sym, size, elem_size } => Stmt::Vla {
                sym,
                size: self.inline_expr(size, caller, targets, frame_next),
                elem_size,
            },
            Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels } => Stmt::InlineAsmExt {
                template,
                outputs: outputs.into_iter().map(|mut o| { o.expr = Box::new(self.inline_expr(*o.expr, caller, targets, frame_next)); o }).collect(),
                inputs: inputs.into_iter().map(|mut o| { o.expr = Box::new(self.inline_expr(*o.expr, caller, targets, frame_next)); o }).collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    fn inline_expr(
        &mut self,
        e: Expr,
        caller: SymId,
        targets: &HashMap<SymId, usize>,
        frame_next: &mut usize,
    ) -> Expr {
        match e {
            Expr::Call { callee, args, ret_buf } => {
                let args: Vec<Expr> = args
                    .into_iter()
                    .map(|a| self.inline_expr(a, caller, targets, frame_next))
                    .collect();
                if ret_buf.is_none() {
                    if let Expr::Ident(fsym) = &*callee {
                        let fsym = *fsym;
                        if fsym != caller {
                            if let Some(&tidx) = targets.get(&fsym) {
                                if self.funcs[tidx].params.len() == args.len() {
                                    if let Some(done) = self.try_inline_call(tidx, args.clone(), frame_next) {
                                        return done;
                                    }
                                    if let Some(done) = self.try_inline_asm_goto(tidx, &args, frame_next) {
                                        return done;
                                    }
                                    if let Some(done) = self.try_inline_general(tidx, args.clone(), frame_next) {
                                        return done;
                                    }
                                }
                            }
                        }
                    }
                }
                Expr::Call { callee, args, ret_buf }
            }
            Expr::BinOp(op, l, r) => Expr::BinOp(
                op,
                Box::new(self.inline_expr(*l, caller, targets, frame_next)),
                Box::new(self.inline_expr(*r, caller, targets, frame_next)),
            ),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(self.inline_expr(*a, caller, targets, frame_next))),
            Expr::Cast(to, a) => Expr::Cast(to, Box::new(self.inline_expr(*a, caller, targets, frame_next))),
            Expr::Qual(q, a) => Expr::Qual(q, Box::new(self.inline_expr(*a, caller, targets, frame_next))),
            Expr::Cond(a, b, c) => Expr::Cond(
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
                Box::new(self.inline_expr(*b, caller, targets, frame_next)),
                Box::new(self.inline_expr(*c, caller, targets, frame_next)),
            ),
            Expr::Assign(op, l, r) => Expr::Assign(
                op,
                Box::new(self.inline_expr(*l, caller, targets, frame_next)),
                Box::new(self.inline_expr(*r, caller, targets, frame_next)),
            ),
            Expr::IncDec { inc, pre, e } => Expr::IncDec {
                inc,
                pre,
                e: Box::new(self.inline_expr(*e, caller, targets, frame_next)),
            },
            Expr::Index(a, b) => Expr::Index(
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
                Box::new(self.inline_expr(*b, caller, targets, frame_next)),
            ),
            Expr::Field(a, n) => Expr::Field(Box::new(self.inline_expr(*a, caller, targets, frame_next)), n),
            Expr::PtrField(a, n) => Expr::PtrField(Box::new(self.inline_expr(*a, caller, targets, frame_next)), n),
            Expr::Comma(v) => Expr::Comma(
                v.into_iter()
                    .map(|x| self.inline_expr(x, caller, targets, frame_next))
                    .collect(),
            ),
            Expr::InitList(es) => Expr::InitList(
                es.into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.inline_expr(en.value, caller, targets, frame_next),
                    })
                    .collect(),
            ),
            Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
                sym,
                entries: entries
                    .into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.inline_expr(en.value, caller, targets, frame_next),
                    })
                    .collect(),
            },
            Expr::Sizeof { ty, e } => Expr::Sizeof {
                ty,
                e: e.map(|x| Box::new(self.inline_expr(*x, caller, targets, frame_next))),
            },
            Expr::BuiltinConstP(a) => Expr::BuiltinConstP(Box::new(self.inline_expr(*a, caller, targets, frame_next))),
            Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
                stmts: stmts
                    .into_iter()
                    .map(|s| self.inline_stmt(s, caller, targets, frame_next))
                    .collect(),
                value: Box::new(self.inline_expr(*value, caller, targets, frame_next)),
            },
            Expr::ComplexLit { ty, re, im } => Expr::ComplexLit {
                ty,
                re: Box::new(self.inline_expr(*re, caller, targets, frame_next)),
                im: Box::new(self.inline_expr(*im, caller, targets, frame_next)),
            },
            Expr::ComplexPart { imag, e } => Expr::ComplexPart {
                imag,
                e: Box::new(self.inline_expr(*e, caller, targets, frame_next)),
            },
            Expr::AtomicOp { kind, ptr, val, expected } => Expr::AtomicOp {
                kind,
                ptr: Box::new(self.inline_expr(*ptr, caller, targets, frame_next)),
                val: val.map(|x| Box::new(self.inline_expr(*x, caller, targets, frame_next))),
                expected: expected.map(|x| Box::new(self.inline_expr(*x, caller, targets, frame_next))),
            },
            Expr::VaArg(ap, ty) => Expr::VaArg(Box::new(self.inline_expr(*ap, caller, targets, frame_next)), ty),
            other => other,
        }
    }

    /// Reject member accesses on a fully-known struct/union that name a
    /// nonexistent field. Without this the compiler silently used offset 0.
    fn record_file_decl(&mut self, name: &str, is_static: bool, is_extern: bool, ty: &Type) -> Result<(), String> {
        if let Some((prev_static, _prev_extern, prev_ty)) = self.file_linkage.get(name).cloned() {
            if is_static && !prev_static {
                return Err(format!("static declaration of '{}' follows non-static declaration", name));
            }
            if !is_static && !is_extern && prev_static
                && !(self.std_mode.is_gnu() && matches!(ty, Type::Func { .. }))
            {
                return Err(format!("non-static declaration of '{}' follows static declaration", name));
            }
            if !self.decls_compatible(self.ty(prev_ty), ty) {
                return Err(format!("conflicting types for '{}'", name));
            }
        } else {
            let tid = self.intern_ty(ty.clone());
            self.file_linkage.insert(name.to_string(), (is_static, is_extern, tid));
        }
        Ok(())
    }

    fn decls_compatible(&self, a: &Type, b: &Type) -> bool {
        let a = self.resolve_ty(a);
        let b = self.resolve_ty(b);
        match (&a, &b) {
            (Type::Func { ret: r1, params: p1, varargs: v1 }, Type::Func { ret: r2, params: p2, varargs: v2 }) => {
                if !self.decls_compatible(r1, r2) { return false; }
                if (p1.is_empty() && !*v1) || (p2.is_empty() && !*v2) {
                    return true;
                }
                *v1 == *v2 && p1.len() == p2.len()
                    && p1.iter().zip(p2.iter()).all(|(x, y)| self.decls_compatible(x, y))
            }
            (Type::Array(e1, n1), Type::Array(e2, n2)) => {
                self.decls_compatible(e1, e2) && (n1.is_none() || n2.is_none() || n1 == n2)
            }
            (Type::Ptr(x), Type::Ptr(y)) => self.decls_compatible(x, y),
            (Type::Struct { name: n1, is_union: u1, .. }, Type::Struct { name: n2, is_union: u2, .. }) => {
                u1 == u2 && (n1 == n2 || n1.is_none() || n2.is_none())
            }
            (Type::Atomic(x), Type::Atomic(y)) => self.decls_compatible(x, y),
            _ => a == b,
        }
    }

    fn check_program(&self) -> Result<(), String> {
        for f in &self.funcs {
            if !self.syms[f.sym].defined {
                continue;
            }
            let ret_ty = self.resolve_ty(self.ty(f.ret));
            for s in &f.body {
                self.check_stmt(s, &ret_ty).map_err(|e| format!("in '{}': {}", f.name, e))?;
            }
            self.check_vla_gotos(&f.body)?;
        }
        for g in &self.globals {
            if let Some(init) = &g.init {
                self.check_expr(init)?;
            }
        }
        Ok(())
    }

    fn check_vla_gotos(&self, body: &[Stmt]) -> Result<(), String> {
        let mut labels: HashMap<String, Vec<usize>> = HashMap::new();
        let mut gotos: Vec<(String, Vec<usize>)> = Vec::new();
        let mut next_vla = 1usize;
        fn walk(
            s: &Stmt,
            path: &mut Vec<usize>,
            next_vla: &mut usize,
            labels: &mut HashMap<String, Vec<usize>>,
            gotos: &mut Vec<(String, Vec<usize>)>,
        ) {
            match s {
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    let saved = path.len();
                    for x in v {
                        walk(x, path, next_vla, labels, gotos);
                    }
                    path.truncate(saved);
                }
                Stmt::Vla { .. } => {
                    let id = *next_vla;
                    *next_vla += 1;
                    path.push(id);
                }
                Stmt::Label { name, body } => {
                    labels.insert(name.clone(), path.clone());
                    walk(body, path, next_vla, labels, gotos);
                }
                Stmt::Goto { label } => {
                    gotos.push((label.clone(), path.clone()));
                }
                Stmt::If { then, els, .. } => {
                    walk(then, path, next_vla, labels, gotos);
                    if let Some(e) = els { walk(e, path, next_vla, labels, gotos); }
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
                    walk(body, path, next_vla, labels, gotos);
                }
                Stmt::For { init, body, .. } => {
                    let saved = path.len();
                    if let Some(i) = init { walk(i, path, next_vla, labels, gotos); }
                    walk(body, path, next_vla, labels, gotos);
                    path.truncate(saved);
                }
                Stmt::Switch { cases, .. } => {
                    for c in cases {
                        walk(&c.body, path, next_vla, labels, gotos);
                    }
                }
                _ => {}
            }
        }
        let mut path = Vec::new();
        for s in body {
            walk(s, &mut path, &mut next_vla, &mut labels, &mut gotos);
        }
        for (target, gpath) in gotos {
            if let Some(lpath) = labels.get(&target) {
                if lpath.iter().any(|id| !gpath.contains(id)) {
                    return Err(format!("cannot jump into scope of variably modified type at label '{}'", target));
                }
            }
        }
        Ok(())
    }

    fn check_stmt(&self, s: &Stmt, ret_ty: &Type) -> Result<(), String> {
        match s {
            Stmt::Empty | Stmt::Loc { .. } | Stmt::Break | Stmt::Continue | Stmt::Goto { .. } | Stmt::InlineAsm(_) => Ok(()),
            Stmt::InlineAsmExt { outputs, inputs, .. } => {
                for op in outputs.iter().chain(inputs.iter()) {
                    self.check_expr(&op.expr)?;
                }
                Ok(())
            }
            Stmt::CaseLabel(Some(e)) => self.check_expr(e),
            Stmt::CaseLabel(None) => Ok(()),
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                for s in v { self.check_stmt(s, ret_ty)?; } Ok(())
            }
            Stmt::Expr(e) => self.check_expr(e),
            Stmt::Return(Some(e)) => {
                self.check_expr(e)?;
                let et = self.resolve_ty(&self.expr_type(e));
                if matches!(ret_ty, Type::Void) {
                    if !matches!(et, Type::Void) {
                        return Err("'return' with a value, in function returning void".into());
                    }
                } else {
                    self.check_assign_types(ret_ty, &et, e)?;
                }
                Ok(())
            }
            Stmt::Return(None) => {
                if !matches!(ret_ty, Type::Void) && !self.std_mode.is_gnu() {
                    return Err("non-void function should return a value".into());
                }
                Ok(())
            }
            Stmt::Decl(vars) => {
                for v in vars {
                    if let Some(init) = &v.init {
                        self.check_expr(init)?;
                    }
                }
                Ok(())
            }
            Stmt::If { cond, then, els } => {
                self.check_expr(cond)?;
                self.check_stmt(then, ret_ty)?;
                if let Some(e) = els { self.check_stmt(e, ret_ty)?; }
                Ok(())
            }
            Stmt::While { cond, body } => { self.check_expr(cond)?; self.check_stmt(body, ret_ty) }
            Stmt::DoWhile { body, cond } => { self.check_stmt(body, ret_ty)?; self.check_expr(cond) }
            Stmt::For { init, cond, step, body } => {
                if let Some(i) = init { self.check_stmt(i, ret_ty)?; }
                if let Some(c) = cond { self.check_expr(c)?; }
                if let Some(st) = step { self.check_expr(st)?; }
                self.check_stmt(body, ret_ty)
            }
            Stmt::Switch { tag, cases } => {
                self.check_expr(tag)?;
                let tt = self.resolve_ty(&self.expr_type(tag));
                if !crate::ast::is_int_ty(&tt) {
                    return Err(format!("statement requires expression of integer type ('{}' invalid)", ty_label(&tt)));
                }
                let mut seen_default = false;
                let mut seen_vals: HashSet<i128> = HashSet::new();
                for c in cases {
                    if c.is_default {
                        if seen_default {
                            return Err("multiple default labels in one switch".into());
                        }
                        seen_default = true;
                    }
                    for e in &c.exprs {
                        self.check_expr(e)?;
                        if let Some(v) = self.const_eval_i128(e) {
                            if !seen_vals.insert(v) {
                                return Err(format!("duplicate case value '{}'", v));
                            }
                        }
                    }
                    self.check_stmt(&c.body, ret_ty)?;
                }
                Ok(())
            }
            Stmt::Label { body, .. } => self.check_stmt(body, ret_ty),
            Stmt::Vla { size, .. } => self.check_expr(size),
        }
    }

    fn is_lvalue_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => !matches!(self.resolve_ty(self.sym_ty(*sym)), Type::Func { .. }),
            Expr::UnaryOp(UnOp::Deref, _) | Expr::Index(..) | Expr::PtrField(..) => true,
            Expr::Field(base, _) | Expr::ComplexPart { e: base, .. } => self.is_lvalue_expr(base),
            Expr::Qual(_, inner) => self.is_lvalue_expr(inner),
            Expr::CompoundLit { .. } => true,
            _ => false,
        }
    }

    fn is_bitfield_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Field(base, name) | Expr::PtrField(base, name) => {
                let bt = self.resolve_ty(&self.expr_type(base));
                let st = match &bt {
                    Type::Struct { .. } => Some(bt),
                    Type::Ptr(inner) => Some(self.resolve_ty(inner)),
                    _ => None,
                };
                if let Some(st) = st {
                    if let Some(l) = self.find_field(&st, name) {
                        return l.1.bit.is_some();
                    }
                }
                false
            }
            Expr::Qual(_, inner) => self.is_bitfield_expr(inner),
            _ => false,
        }
    }

    fn check_assign_types(&self, dst: &Type, src: &Type, _rhs: &Expr) -> Result<(), String> {
        let d = self.resolve_ty(dst);
        let s = self.resolve_ty(src);
        if matches!(d, Type::Void) || matches!(s, Type::Void) {
            return Err(format!("incompatible types assigning '{}' to '{}'", ty_label(&s), ty_label(&d)));
        }
        if let Type::Struct { name: dn, is_union: du, fields: df, .. } = &d {
            match &s {
                Type::Struct { name: sn, is_union: su, .. } if du == su && (dn == sn || dn.is_none() || sn.is_none()) => return Ok(()),
                _ => {
                    if *du {
                        if let (Some(un), Some(fl)) = (dn, df) {
                            if self.transparent_unions.contains(un)
                                && fl.iter().any(|f| self.check_assign_types(&f.ty, &s, _rhs).is_ok())
                            {
                                return Ok(());
                            }
                        }
                    }
                    return Err(format!("assigning to '{}' from incompatible type '{}'", ty_label(&d), ty_label(&s)));
                }
            }
        }
        if matches!(s, Type::Struct { .. }) {
            return Err(format!("assigning to '{}' from incompatible type '{}'", ty_label(&d), ty_label(&s)));
        }
        Ok(())
    }

    fn check_expr(&self, e: &Expr) -> Result<(), String> {
        match e {
            Expr::Int(_) | Expr::UInt(_) | Expr::Float(_) | Expr::Char(_)
            | Expr::DecimalLit { .. }
            | Expr::F80Lit(_) | Expr::Str(_) | Expr::WStr(..) | Expr::Ident(_) | Expr::VaEnd(_) => Ok(()),
            Expr::Call { callee, args, .. } => {
                self.check_expr(callee)?;
                for a in args { self.check_expr(a)?; }
                let ct = self.resolve_ty(&self.expr_type(callee));
                let fty = match &ct {
                    Type::Func { .. } => Some(&ct),
                    Type::Ptr(inner) if matches!(inner.as_ref(), Type::Func { .. }) => Some(inner.as_ref()),
                    _ => None,
                };
                if let Some(Type::Func { params, .. }) = fty {
                    for (a, p) in args.iter().zip(params.iter()) {
                        let at = self.resolve_ty(&self.expr_type(a));
                        let rp = self.resolve_ty(p);
                        if let Type::Struct { name: Some(un), is_union: true, fields: Some(fl), .. } = &rp {
                            if self.transparent_unions.contains(un)
                                && fl.iter().any(|f| self.check_assign_types(&f.ty, &at, a).is_ok())
                            {
                                continue;
                            }
                        }
                        self.check_assign_types(p, &at, a)?;
                    }
                }
                Ok(())
            }
            Expr::BinOp(op, a, b) => {
                self.check_expr(a)?;
                self.check_expr(b)?;
                let lt = self.resolve_ty(&self.expr_type(a));
                let rt = self.resolve_ty(&self.expr_type(b));
                let is_ptr = |t: &Type| matches!(t, Type::Ptr(_) | Type::Array(..) | Type::Vla(..));
                match op {
                    BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                        if is_ptr(&lt) || is_ptr(&rt) {
                            return Err(format!("invalid operands to binary expression ('{}' and '{}')", ty_label(&lt), ty_label(&rt)));
                        }
                    }
                    BinOp::Add => {
                        if is_ptr(&lt) && is_ptr(&rt) {
                            return Err("invalid operands to binary '+' (have two pointers)".into());
                        }
                        if (is_ptr(&lt) && !crate::ast::is_int_ty(&rt)) || (is_ptr(&rt) && !crate::ast::is_int_ty(&lt)) {
                            return Err(format!("invalid operands to binary '+' ('{}' and '{}')", ty_label(&lt), ty_label(&rt)));
                        }
                    }
                    BinOp::Sub => {
                        if is_ptr(&rt) && !is_ptr(&lt) {
                            return Err("invalid operands to binary '-' (integer minus pointer)".into());
                        }
                        if is_ptr(&lt) && !is_ptr(&rt) && !crate::ast::is_int_ty(&rt) {
                            return Err(format!("invalid operands to binary '-' ('{}' and '{}')", ty_label(&lt), ty_label(&rt)));
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            Expr::UnaryOp(op, a) => {
                self.check_expr(a)?;
                let at = self.resolve_ty(&self.expr_type(a));
                match op {
                    UnOp::Deref => {
                        if !matches!(at, Type::Ptr(_) | Type::Array(..) | Type::Vla(..) | Type::Func { .. }) {
                            return Err(format!("indirection requires pointer operand ('{}' invalid)", ty_label(&at)));
                        }
                    }
                    UnOp::Addr => {
                        if !self.is_lvalue_expr(a) && !matches!(at, Type::Func { .. } | Type::Array(..)) {
                            return Err("lvalue required as unary '&' operand".into());
                        }
                        if self.is_bitfield_expr(a) {
                            return Err("address of bit-field requested".into());
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            Expr::IncDec { e, .. } => {
                self.check_expr(e)?;
                if !self.is_lvalue_expr(e) {
                    return Err("expression is not assignable".into());
                }
                let et = self.resolve_ty(&self.expr_type(e));
                if matches!(et, Type::Array(..) | Type::Func { .. } | Type::Void) {
                    return Err(format!("cannot increment/decrement value of type '{}'", ty_label(&et)));
                }
                Ok(())
            }
            Expr::Assign(_, l, r) => {
                self.check_expr(l)?;
                self.check_expr(r)?;
                if !self.is_lvalue_expr(l) {
                    return Err("expression is not assignable".into());
                }
                let lt = self.resolve_ty(&self.expr_type(l));
                if matches!(lt, Type::Array(..) | Type::Func { .. }) {
                    return Err(format!("array or function type '{}' is not assignable", ty_label(&lt)));
                }
                let rt = self.resolve_ty(&self.expr_type(r));
                self.check_assign_types(&lt, &rt, r)?;
                Ok(())
            }
            Expr::Cast(_, a) | Expr::Qual(_, a) => self.check_expr(a),
            Expr::Cond(a, b, c) => {
                self.check_expr(a)?; self.check_expr(b)?; self.check_expr(c)
            }
            Expr::Sizeof { ty, e } => {
                if let Some(e) = e {
                    self.check_expr(e)?;
                }
                let target_ty = if let Some(t) = ty {
                    self.resolve_ty(self.ty(*t))
                } else if let Some(inner) = e {
                    if matches!(inner.as_ref(), Expr::Str(_)) {
                        return Ok(());
                    }
                    self.resolve_ty(&self.expr_type(inner))
                } else {
                    return Ok(());
                };
                if matches!(target_ty, Type::Void) && !self.std_mode.is_gnu() {
                    return Err("invalid application of 'sizeof' to a void type".into());
                }
                if let Type::Struct { .. } = &target_ty {
                    if self.resolve_struct(&target_ty).map_or(true, |fs| fs.is_empty() && matches!(target_ty, Type::Struct { fields: None, .. })) {
                        return Err(format!("invalid application of 'sizeof' to an incomplete type '{}'", ty_label(&target_ty)));
                    }
                }
                if matches!(target_ty, Type::Array(_, None)) {
                    return Err(format!("invalid application of 'sizeof' to an incomplete type '{}'", ty_label(&target_ty)));
                }
                Ok(())
            }
            Expr::Index(a, b) => { self.check_expr(a)?; self.check_expr(b) }
            Expr::Field(base, name) | Expr::PtrField(base, name) => {
                self.check_expr(base)?;
                let bt = self.expr_type(base);
                let st = match &bt {
                    Type::Struct { .. } => Some(bt.clone()),
                    Type::Ptr(inner) if matches!(inner.as_ref(), Type::Struct { .. }) =>
                        Some((**inner).clone()),
                    _ => None,
                };
                if let Some(st) = st {
                    if self.resolve_struct(&st).is_some()
                        && self.find_field_meta(&st, name).is_none()
                    {
                        return Err(format!(
                            "no member named '{}' in '{}'",
                            name, ty_label(&st)
                        ));
                    }
                }
                Ok(())
            }
            Expr::Comma(v) => {
                for e in v { self.check_expr(e)?; }
                Ok(())
            }
            Expr::InitList(entries) | Expr::CompoundLit { entries, .. } => {
                for ent in entries { self.check_expr(&ent.value)?; }
                Ok(())
            }
            Expr::VaStart { ap, .. } => self.check_expr(ap),
            Expr::VaArg(a, _) => self.check_expr(a),
            Expr::VaCopy { dst, src, .. } => {
                self.check_expr(dst)?; self.check_expr(src)
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts { self.check_stmt(s, &Type::Void)?; }
                self.check_expr(value)
            }
            Expr::ComplexLit { re, im, .. } => { self.check_expr(re)?; self.check_expr(im) }
            Expr::ComplexPart { e, .. } => self.check_expr(e),
            Expr::AtomicOp { ptr, val, expected, .. } => {
                self.check_expr(ptr)?;
                if let Some(v) = val { self.check_expr(v)?; }
                if let Some(x) = expected { self.check_expr(x)?; }
                Ok(())
            }
            Expr::BuiltinConstP(a) => self.check_expr(a),
        }
    }

    fn parse_item(&mut self) -> Result<(), String> {
        while self.skip_c23_attr()? {}
        while self.is_kw("__extension__") { self.advance(); }
        if self.at_asm_keyword() {
            let template = self.parse_asm_body()?;
            if self.is_punct(";") { self.advance(); }
            self.top_asm.push(template);
            return Ok(());
        }
        if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
            if self.is_kw("_Static_assert") { self.require_std(3, "_Static_assert")?; }
            self.parse_static_assert()?;
            return Ok(());
        }
        if self.is_kw("typedef") {
            self.advance();
            let (base, base_q) = self.parse_type_spec_q()?;
            let spec_align = self.pending_align;
            if self.last_auto {
                return Err("'auto' cannot be used in a typedef".into());
            }
            if self.last_constexpr {
                return Err("'constexpr' cannot be used in a typedef".into());
            }
            loop {
                let (name, ty, q, d_attrs) = self.parse_declarator_q(base.clone(), base_q.clone())?;
                let name = name.ok_or("typedef without name")?;
                let id = self.define(&name, ty, false);
            self.syms[id].is_typedef = true;
            self.syms[id].qnode = q;
            self.syms[id].align = match (spec_align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if d_attrs.transparent_union || self.last_attrs.transparent_union {
                if let Type::Struct { name: un, fields, is_union: true, align, packed } = self.ty(self.syms[id].ty).clone() {
                    let eff_name = if un.is_none() {
                        self.static_counter += 1;
                        let n = format!("__anon_tu_{}", self.static_counter);
                        let new_tid = self.intern_ty(Type::Struct { name: Some(n.clone()), fields, is_union: true, align, packed });
                        self.syms[id].ty = new_tid;
                        n
                    } else {
                        un.unwrap()
                    };
                    self.transparent_unions.insert(eff_name);
                }
            }
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(";")?;
            return Ok(());
        }
        let save = self.pos;
        let (base, base_q) = match self.parse_type_spec_q() {
            Ok(t) => t,
            Err(_) => { if std::env::var_os("CRUSTY_DEBUG").is_some() { let lo = self.pos.saturating_sub(10); let hi = (self.pos + 10).min(self.toks.len()); eprintln!("decl start fail at {}: {:?}", self.pos, &self.toks[lo..hi]); } self.pos = save; return Err("expected a declaration or function definition".into()); }
        };
        let is_extern = self.last_extern;
        let is_static_decl = self.last_static;
        let is_tls_decl = self.last_tls;
        let is_constexpr = self.last_constexpr;
        let is_inline_decl = self.last_inline;
        let is_register_decl = self.last_register;
        let is_gnu_inline_decl = self.last_gnu_inline;
        let is_weak_decl = self.last_weak;
        let spec_alias = self.last_alias.clone();
        let spec_asm_name = self.last_asm_name.clone();
        let mut spec_attrs = self.last_attrs.clone();
        if self.last_auto {
            // C23 deduced declaration at file scope: plain identifier,
            // single declarator, initializer required.
            let _ = self.parse_gnu_attrs()?;
            if self.is_punct("*") || self.is_punct("(") || self.is_punct("[") {
                return Err("'auto' requires a plain identifier as declarator".into());
            }
            let name = self.expect_ident()?;
            let d_attrs = self.parse_gnu_attrs()?;
            if !self.is_punct("=") {
                return Err("'auto' requires an initialized declaration".into());
            }
            self.advance();
            let init = self.parse_initializer()?;
            if matches!(init, Expr::InitList(_)) {
                return Err("'auto' cannot deduce a type from a braced initializer list".into());
            }
            let ty = self.deduce_auto_ty(&init);
            if self.is_punct(",") {
                return Err("'auto' may only be used with a single declarator".into());
            }
            let sym = self.define(&name, ty.clone(), true);
            if matches!(ty, Type::Func { .. }) || d_attrs.alias.is_none() {
                self.record_file_decl(&name, is_static_decl, is_extern, &ty)?;
            }
            self.syms[sym].align = match (self.pending_align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            self.syms[sym].tls = is_tls_decl;
            self.syms[sym].qnode = QNode::from_quals(base_q.quals);
            self.syms[sym].asm_name = d_attrs.asm_name.or(spec_asm_name);
            self.syms[sym].is_weak = is_weak_decl || d_attrs.weak || spec_attrs.weak;
            self.syms[sym].visibility = d_attrs.visibility.or_else(|| spec_attrs.visibility.clone());
            self.syms[sym].section = d_attrs.section.or_else(|| spec_attrs.section.clone());
            self.syms[sym].is_noreturn = d_attrs.noreturn || spec_attrs.noreturn;
            if is_constexpr {
                self.check_constexpr_init(&ty, &init)?;
                self.constexpr_syms.insert(sym);
                if let Some(v) = self.const_eval_ice(&init) { self.syms[sym].const_value = Some(v); }
            }
            self.globals.push(GlobalVar { sym, init: Some(init), is_static: is_static_decl, tls: is_tls_decl });
            self.expect_punct(";")?;
            return Ok(());
        }
        // Function definition with a parenthesized declarator, e.g.
        // `void (*f(int))(void) { ... }` (returns a function pointer):
        // trial-parse the declarator; if it yields a function and a
        // body follows, reparse it collecting parameter symbols.
        if self.is_punct("(") {
            let save2 = self.pos;
            let saved_flags = (
                self.last_auto,
                self.last_constexpr,
                self.last_static,
                self.last_extern,
                self.last_tls,
                self.pending_align,
                std::mem::take(&mut self.pending_vla),
                self.last_inline,
                self.last_gnu_inline,
                self.last_asm_name.clone(),
            );
            self.param_spans.clear();
            let trial = self.parse_declarator_q(base.clone(), base_q.clone());
            if let Ok((Some(name), Type::Func { ret, params: ptypes, varargs }, _, trial_attrs)) = &trial {
                if self.is_punct("{") {
                    if let Some((span_pos, _)) = self.param_spans.iter().find(|(_, ts)| *ts == *ptypes).cloned() {
                        let ret = (**ret).clone();
                        let varargs = *varargs;
                        let trial_asm = trial_attrs.asm_name.clone();
                        let trial_gnu_inl = trial_attrs.gnu_inline;
                        let trial_vla = std::mem::take(&mut self.pending_vla);
                        let (la, lc, ls, le, lt, pa, pv, li, lg, lasm) = saved_flags;
                        self.last_auto = la;
                        self.last_constexpr = lc;
                        self.last_static = ls;
                        self.last_extern = le;
                        self.last_tls = lt;
                        self.pending_align = pa;
                        self.pending_vla = pv;
                        self.last_inline = li;
                        self.last_gnu_inline = lg;
                        self.last_asm_name = lasm.clone();
                        self.pos = save2;
                        self.in_func = true;
                        self.frame_size = 0;
                        let prior_asm = self.scopes[0].get(name).and_then(|&id| self.syms[id].asm_name.clone());
                        let asm_name = trial_asm.or(lasm).or(prior_asm);
                        let link_name = asm_name.clone().unwrap_or_else(|| name.clone());
                        self.cur_func = link_name.clone();
                        self.scopes.push(HashMap::new());
                        self.def_params.clear();
                        self.collect_params_at = Some(span_pos);
                        let _ = self.parse_declarator_q(base.clone(), base_q.clone())?;
                        self.collect_params_at = None;
                        let _ = trial_vla;
                        let param_vla = std::mem::take(&mut self.pending_vla);
                        let params: Vec<SymId> = self
                            .def_params
                            .iter()
                            .cloned()
                            .filter(|p| !matches!(self.sym_ty(*p), Type::Void))
                            .collect();
                        let param_types: Vec<TRef> =
                            params.iter().map(|p| self.tref(self.syms[*p].ty).clone()).collect();
                        let fsym = self.define_outer(
                            name,
                            Type::Func { ret: Rc::new(ret.clone()), params: param_types, varargs },
                        );
                        self.syms[fsym].is_func = true;
                        self.syms[fsym].defined = true;
                        self.syms[fsym].asm_name = asm_name;
                        let prior_weak = self.scopes[0].get(name).map_or(false, |&id| self.syms[id].is_weak);
                        self.syms[fsym].is_weak = is_weak_decl || trial_attrs.weak || spec_attrs.weak || prior_weak;
                        self.syms[fsym].visibility = trial_attrs.visibility.clone().or_else(|| spec_attrs.visibility.clone());
                        self.syms[fsym].section = trial_attrs.section.clone().or_else(|| spec_attrs.section.clone());
                        self.syms[fsym].is_noreturn = trial_attrs.noreturn || spec_attrs.noreturn;
                        let sret = if self.struct_return_mem(&ret) {
                            Some(self.alloc_local("", Type::Ptr(Rc::new(ret.clone()))))
                        } else {
                            None
                        };
                        let va_area = if varargs {
                            Some(self.alloc_local("", Type::Array(Rc::new(Type::U8), Some(self.va_area_bytes()))))
                        } else {
                            None
                        };
        let body = self.parse_block()?;
                        let mut body = match body {
                            Stmt::Block(v) => v,
                            other => vec![other],
                        };
                        if !param_vla.is_empty() {
                            let pdefs = param_vla.into_iter().map(|(sym, e)| VarDef { sym, init: Some(e) }).collect();
                            body.insert(0, Stmt::Decl(pdefs));
                        }
                        let fidx = self.funcs.len();
                        let gnu_inl = is_gnu_inline_decl || trial_gnu_inl;
                        if !is_static_decl {
                            if is_inline_decl {
                                if (is_extern && !gnu_inl) || (!is_extern && gnu_inl) {
                                    self.non_inline_decls.insert(link_name.clone());
                                }
                                self.inline_defs.push((fidx, is_extern && gnu_inl));
                            } else {
                                self.non_inline_decls.insert(link_name.clone());
                            }
                        }
                        let ret_id = self.intern_ty(ret);
                        self.funcs.push(FuncDef {
                            name: link_name,
                            sym: fsym,
                            ret: ret_id,
                            params,
                            body,
                            frame_size: self.frame_size,
                            sret,
                            va_area,
                            is_static: is_static_decl,
                            constructor: trial_attrs.constructor.or(spec_attrs.constructor),
                            destructor: trial_attrs.destructor.or(spec_attrs.destructor),
                            always_inline: trial_attrs.always_inline || spec_attrs.always_inline,
                            is_inline: is_inline_decl,
                            noinline: trial_attrs.noinline || spec_attrs.noinline,
                            line: self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1),
                        });
                        self.scopes.pop();
                        self.in_func = false;
                        return Ok(());
                    }
                }
            }
            let (la, lc, ls, le, lt, pa, pv, li, lg, lasm) = saved_flags;
            self.last_auto = la;
            self.last_constexpr = lc;
            self.last_static = ls;
            self.last_extern = le;
            self.last_tls = lt;
            self.pending_align = pa;
            self.pending_vla = pv;
            self.last_inline = li;
            self.last_gnu_inline = lg;
            self.last_asm_name = lasm;
            self.pos = save2;
        }
        // Function definition/prototype: [*...] Ident '(' — this also covers
        // pointer return types such as `void *malloc(unsigned long);`.
        let save_fn = self.pos;
        let mut ret_quals_list: Vec<Quals> = Vec::new();
        while self.is_punct("*") {
            self.advance();
            let mut pq = Quals::default();
            loop {
                if self.is_kw("const") || self.is_kw("__const") || self.is_kw("__const__") {
                    pq.is_const = true; self.advance();
                } else if self.is_kw("volatile") || self.is_kw("__volatile") || self.is_kw("__volatile__") {
                    pq.is_volatile = true; self.advance();
                } else if self.is_kw("restrict") || self.is_kw("__restrict")
                    || self.is_kw("__restrict__") || self.is_kw("__restrict_arr") {
                    pq.is_restrict = true; self.advance();
                } else if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                    let a = self.parse_gnu_attrs()?;
                    spec_attrs.merge(a);
                } else {
                    break;
                }
            }
            ret_quals_list.push(pq);
        }
        if let Some(Tok::Ident(name)) = self.cur() {
            if self.toks.get(self.pos + 1).map(|t| t == &Tok::Punct("(".to_string())).unwrap_or(false) {
                let fname = name.clone();
                let mut ret = base.clone();
                let mut ret_q = base_q.clone();
                for pq in ret_quals_list {
                    ret = Type::Ptr(Rc::new(ret));
                    ret_q = QNode::wrap(pq, ret_q);
                }
                self.advance(); // name
                if is_constexpr {
                    return Err("'constexpr' cannot be used on a function declaration".into());
                }
                self.parse_func_def_full(
                    ret, fname, is_static_decl, is_extern, is_inline_decl, is_gnu_inline_decl, ret_q, spec_asm_name.clone(), spec_attrs.clone(),
                )?;
                if self.is_punct(",") {
                    self.advance();
                } else {
                    return Ok(());
                }
            }
        }
        if !self.is_punct(",") {
            self.pos = save_fn;
        }
        // global var decl list
        let align = self.pending_align;
        loop {
            let (name, ty, mut q, d_attrs) = self.parse_declarator_q(base.clone(), base_q.clone())?;
            let Some(name) = name else { break; }; // struct/enum definitions, etc.
            let prior = self.scopes[0].get(&name).copied();
            let eff_align = match (align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let prior_asm = prior.and_then(|pid| self.syms[pid].asm_name.clone());
            let asm_name = d_attrs.asm_name.or_else(|| spec_asm_name.clone()).or(prior_asm);
            let eff_tls = is_tls_decl || prior.map_or(false, |pid| self.syms[pid].tls);
            let mut ty = ty;
            if matches!(ty, Type::Array(_, None)) {
                if let Some(pid) = prior {
                    if matches!(self.sym_ty(pid), Type::Array(_, Some(_))) {
                        ty = self.sym_ty(pid).clone();
                    }
                }
            }
            let sym = self.define(&name, ty.clone(), true);
            if matches!(ty, Type::Func { .. }) || d_attrs.alias.is_none() {
                self.record_file_decl(&name, is_static_decl, is_extern, &ty)?;
            }
            self.syms[sym].align = eff_align;
            self.syms[sym].tls = eff_tls;
            self.syms[sym].asm_name = asm_name;
            self.syms[sym].is_weak = is_weak_decl || d_attrs.weak || spec_attrs.weak || prior.map_or(false, |pid| self.syms[pid].is_weak);
            self.syms[sym].visibility = d_attrs.visibility.or_else(|| spec_attrs.visibility.clone())
                .or_else(|| prior.and_then(|pid| self.syms[pid].visibility.clone()));
            self.syms[sym].section = d_attrs.section.or_else(|| spec_attrs.section.clone())
                .or_else(|| prior.and_then(|pid| self.syms[pid].section.clone()));
            self.syms[sym].is_noreturn = d_attrs.noreturn || spec_attrs.noreturn
                || prior.map_or(false, |pid| self.syms[pid].is_noreturn);
            if is_register_decl {
                self.syms[sym].is_register = true;
            }
            if matches!(ty, Type::Func { .. }) {
                self.syms[sym].is_func = true;
                if let Some(pid) = prior {
                    self.syms[sym].defined = self.syms[pid].defined;
                }
                if !is_static_decl && (!is_inline_decl || (is_extern && !is_gnu_inline_decl)) {
                    self.non_inline_decls.insert(self.syms[sym].link_name().to_string());
                }
            }
            if self.is_punct("=") {
                self.advance();
                let init = self.parse_initializer()?;
                ty = self.complete_array(ty, &init);
                if is_constexpr {
                    self.check_constexpr_init(&ty, &init)?;
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = self.const_eval_ice(&init) { self.syms[sym].const_value = Some(v); }
                    q.quals.is_const = true;
                }
                self.syms[sym].ty = self.intern_ty(ty);
                self.syms[sym].qnode = q;
                self.globals.push(GlobalVar { sym, init: Some(init), is_static: is_static_decl, tls: eff_tls });
            } else if is_constexpr {
                return Err("'constexpr' requires an initialized declaration".into());
            } else {
                self.syms[sym].qnode = q;
                let is_w = self.syms[sym].is_weak;
                if let Some(target) = d_attrs.alias.or_else(|| spec_alias.clone()) {
                    self.aliases.push((self.syms[sym].link_name().to_string(), target, is_w));
                } else if is_w && (is_extern || matches!(self.sym_ty(sym), Type::Func { .. })) {
                    self.weak_externs.push(self.syms[sym].link_name().to_string());
                } else if !is_extern && !is_register_decl && !matches!(self.sym_ty(sym), Type::Func { .. }) {
                    self.globals.push(GlobalVar { sym, init: None, is_static: is_static_decl, tls: eff_tls });
                }
            }
            if self.is_punct(",") { self.advance(); continue; }
            break;
        }
        self.expect_punct(";")?;
        Ok(())
    }

    fn parse_func_def_full(
        &mut self,
        ret: Type,
        name: String,
        is_static: bool,
        is_extern: bool,
        is_inline: bool,
        gnu_inline: bool,
        _ret_q: QNode,
        spec_asm_name: Option<String>,
        spec_attrs: GnuAttrs,
    ) -> Result<(), String> {
        self.expect_punct("(")?;
        self.in_func = true;
        self.frame_size = 0;
        // Parameters live in their own scope so a parameter may shadow the
        // function's own name (e.g. `uint64_t shuffle(..., *shuffle, ...)`).
        self.scopes.push(HashMap::new());
        let mut params = vec![];
        let mut varargs = false;
        let is_kr = !self.is_punct(")")
            && !self.is_punct("...")
            && !self.peek_decl()
            && matches!(self.cur(), Some(Tok::Ident(_)));
        let tail_attrs = if is_kr {
            let mut kr_names = Vec::new();
            loop {
                if self.is_punct(")") { break; }
                kr_names.push(self.expect_ident()?);
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(")")?;
            let ta = self.parse_gnu_attrs()?;
            let mut kr_types: HashMap<String, (Type, QNode, Option<usize>)> = HashMap::new();
            while !self.is_punct("{") && !self.is_punct(";") && !self.is_punct(",") && !self.at_end() {
                let (kbase, kbase_q) = self.parse_type_spec_q()?;
                let kspec_align = self.pending_align;
                loop {
                    let (kname, kty, kq, kd_attrs) = self.parse_declarator_q(kbase.clone(), kbase_q.clone())?;
                    let (kty, kq) = match kty {
                        Type::Array(e, _) => (Type::Ptr(e), QNode::wrap(Quals::default(), kq.child())),
                        Type::Func { .. } => (Type::Ptr(Rc::new(kty)), QNode::wrap(Quals::default(), kq)),
                        other => (other, kq),
                    };
                    let kalign = match (kspec_align, kd_attrs.aligned) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(kn) = kname {
                        kr_types.insert(kn, (kty, kq, kalign));
                    }
                    if self.is_punct(",") { self.advance(); continue; }
                    break;
                }
                self.expect_punct(";")?;
            }
            for kn in kr_names {
                let (kty, kq, kalign) = kr_types.remove(&kn)
                    .unwrap_or((Type::I32, QNode::default(), None));
                let sym = self.alloc_local_aligned(&kn, kty, kalign);
                self.syms[sym].qnode = kq;
                params.push(sym);
            }
            ta
        } else {
            loop {
                if self.is_punct(")") { break; }
                if self.is_punct("...") { self.advance(); varargs = true; break; }
                if self.is_punct(",") { self.advance(); continue; }
                let (ty, pq) = self.parse_type_spec_q()?;
                let spec_align = self.pending_align;
                if self.last_auto {
                    return Err("storage class specified for parameter (C23 'auto' deduction is not allowed on parameters)".into());
                }
                if self.last_constexpr {
                    return Err("'constexpr' is not allowed on parameters".into());
                }
                let (_n, ty, pq, d_attrs) = self.parse_declarator_q(ty, pq)?;
                // Array and function parameters adjust to pointers.
                let (ty, pq) = match ty {
                    Type::Array(e, _) => (Type::Ptr(e), QNode::wrap(Quals::default(), pq.child())),
                    Type::Func { .. } => (Type::Ptr(Rc::new(ty)), QNode::wrap(Quals::default(), pq)),
                    other => (other, pq),
                };
                let palign = match (spec_align, d_attrs.aligned) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                let sym = self.alloc_local_aligned(_n.as_deref().unwrap_or(""), ty, palign);
                self.syms[sym].qnode = pq;
                params.push(sym);
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(")")?;
            self.parse_gnu_attrs()?
        };
        let gnu_inline = gnu_inline || tail_attrs.gnu_inline;
        let is_weak = self.last_weak || tail_attrs.weak || spec_attrs.weak
            || self.scopes[0].get(&name).map_or(false, |&id| self.syms[id].is_weak);
        let prior_asm = self.scopes[0].get(&name).and_then(|&id| self.syms[id].asm_name.clone());
        let asm_name = tail_attrs.asm_name.or(spec_asm_name).or(prior_asm);
        let link_name = asm_name.clone().unwrap_or_else(|| name.clone());
        self.cur_func = link_name.clone();
        if params.is_empty() {
            let (ul, uc) = self
                .tok_spans
                .get(self.pos)
                .map(|s| (s.line as u32, s.col as u32))
                .unwrap_or((1, 1));
            self.unprototyped_funcs
                .push((self.file_name.clone(), ul, uc, name.clone()));
        }
        let visible: Vec<SymId> = params
            .iter()
            .cloned()
            .filter(|p| !matches!(self.sym_ty(*p), Type::Void))
            .collect();
        let param_types: Vec<TRef> = visible
            .iter()
            .map(|p| self.tref(self.syms[*p].ty).clone())
            .collect();
        if self.is_punct(";") || self.is_punct(",") {
            // function prototype (or comma-separated list of prototypes)
            if self.is_punct(";") {
                self.advance();
            }
            let (fsym, already_defined) = if let Some(&prev_id) = self.scopes[0].get(&name).filter(|&&id| self.syms[id].defined) {
                (prev_id, true)
            } else {
                (self.define_outer(&name, Type::Func { ret: Rc::new(ret.clone()), params: param_types.clone(), varargs }), false)
            };
            self.record_file_decl(&name, is_static, is_extern, &Type::Func { ret: Rc::new(ret.clone()), params: param_types, varargs })?;
            self.syms[fsym].is_func = true;
            self.syms[fsym].asm_name = asm_name;
            self.syms[fsym].is_weak = is_weak;
            self.syms[fsym].visibility = tail_attrs.visibility.clone().or_else(|| spec_attrs.visibility.clone()).or_else(|| self.syms[fsym].visibility.clone());
            self.syms[fsym].section = tail_attrs.section.clone().or_else(|| spec_attrs.section.clone()).or_else(|| self.syms[fsym].section.clone());
            self.syms[fsym].is_noreturn = self.syms[fsym].is_noreturn || tail_attrs.noreturn || spec_attrs.noreturn;
            if let Some(target) = tail_attrs.alias.clone().or_else(|| spec_attrs.alias.clone()) {
                self.aliases.push((link_name.clone(), target, is_weak));
            } else if is_weak {
                self.weak_externs.push(link_name.clone());
            }
            if !is_static && (!is_inline || (is_extern && !gnu_inline)) {
                self.non_inline_decls.insert(link_name.clone());
            }
            if !already_defined {
                let ret_id = self.intern_ty(ret.clone());
                self.funcs.push(FuncDef {
                    name: link_name,
                    sym: fsym,
                    ret: ret_id,
                    params,
                    body: vec![],
                    frame_size: 0,
                    sret: None,
                    va_area: None,
                    is_static,
                    constructor: None,
                    destructor: None,
                    always_inline: tail_attrs.always_inline || spec_attrs.always_inline,
                    is_inline,
                    noinline: tail_attrs.noinline || spec_attrs.noinline,
                    line: self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1),
                });
            }
            self.scopes.pop();
            self.in_func = false;
            return Ok(());
        }
        // definition: skip `void` params (no slots)
        let params: Vec<SymId> = visible;
        let fsym = self.define_outer(&name, Type::Func { ret: Rc::new(ret.clone()), params: param_types.clone(), varargs });
        self.record_file_decl(&name, is_static, is_extern, &Type::Func { ret: Rc::new(ret.clone()), params: param_types, varargs })?;
        self.syms[fsym].is_func = true;
        self.syms[fsym].defined = true;
        self.syms[fsym].asm_name = asm_name;
        self.syms[fsym].is_weak = is_weak;
        self.syms[fsym].visibility = tail_attrs.visibility.clone().or_else(|| spec_attrs.visibility.clone());
        self.syms[fsym].section = tail_attrs.section.clone().or_else(|| spec_attrs.section.clone());
        self.syms[fsym].is_noreturn = tail_attrs.noreturn || spec_attrs.noreturn;
        let sret = if self.struct_return_mem(&ret) {
            Some(self.alloc_local("", Type::Ptr(Rc::new(ret.clone()))))
        } else {
            None
        };
        let va_area = if varargs {
            Some(self.alloc_local("", Type::Array(Rc::new(Type::U8), Some(self.va_area_bytes()))))
        } else {
            None
        };
        let param_vla = std::mem::take(&mut self.pending_vla);
        let fn_line = self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1);
        let body = self.parse_block()?;
        let mut body = match body {
            Stmt::Block(v) => v,
            other => vec![other],
        };
        if !param_vla.is_empty() {
            let pdefs = param_vla.into_iter().map(|(sym, e)| VarDef { sym, init: Some(e) }).collect();
            body.insert(0, Stmt::Decl(pdefs));
        }
        let fidx = self.funcs.len();
        if !is_static {
            if is_inline {
                if (is_extern && !gnu_inline) || (!is_extern && gnu_inline) {
                    self.non_inline_decls.insert(link_name.clone());
                }
                self.inline_defs.push((fidx, is_extern && gnu_inline));
            } else {
                self.non_inline_decls.insert(link_name.clone());
            }
        }
        let ret_id = self.intern_ty(ret);
        self.funcs.push(FuncDef {
            name: link_name,
            sym: fsym,
            ret: ret_id,
            params,
            body,
            frame_size: self.frame_size,
            sret,
            va_area,
            is_static,
            constructor: tail_attrs.constructor.or(spec_attrs.constructor),
            destructor: tail_attrs.destructor.or(spec_attrs.destructor),
            always_inline: tail_attrs.always_inline || spec_attrs.always_inline,
            is_inline,
            noinline: tail_attrs.noinline || spec_attrs.noinline,
            line: fn_line,
        });
        self.scopes.pop();
        self.in_func = false;
        Ok(())
    }

    // ---------- types ----------
    fn parse_type_spec(&mut self) -> Result<Type, String> {
        Ok(self.parse_type_spec_q()?.0)
    }

    fn parse_type_spec_q(&mut self) -> Result<(Type, QNode), String> {
        self.last_static = false;
        self.last_tls = false;
        self.pending_align = None;
        self.last_extern = false;
        self.last_auto = false;
        self.last_constexpr = false;
        self.last_inline = false;
        self.last_register = false;
        self.last_gnu_inline = false;
        self.last_weak = false;
        self.last_alias = None;
        self.last_asm_name = None;
        self.pending_packed = false;
        self.last_attrs = GnuAttrs::default();
        let mut c23_attrs = GnuAttrs::default();
        while self.parse_c23_attr_into(&mut c23_attrs)? {}
        self.last_attrs.merge(c23_attrs);
        let mut ty: Option<Type> = None;
        let mut typedef_q: Option<QNode> = None;
        let mut quals = Quals::default();
        let mut saw = false;
        let mut saw_storage = false;
        let mut is_unsigned = false;
        let mut complex_pending = false;
        let mut atomic_pending = false;
        let mut auto_seen = false;
        let mut long_count = 0u8;
        let mut saw_double = false;
        loop {
            let s = match self.cur() {
                Some(Tok::Ident(s)) => s.clone(),
                _ => break,
            };
            if ty.is_none() {
                if let Some((t, q, t_align)) = self.typedef_of_q(&s) {
                    self.advance();
                    ty = Some(t);
                    typedef_q = Some(q);
                    if let Some(a) = t_align {
                        self.pending_align = Some(self.pending_align.map_or(a, |x| x.max(a)));
                    }
                    saw = true;
                    continue;
                }
            }
            match s.as_str() {
                "void" => { ty = Some(Type::Void); saw = true; self.advance(); }
                "char" => { ty = Some(Type::I8); saw = true; self.advance(); }
                "short" => { ty = Some(Type::I16); saw = true; self.advance(); }
                "int" => { if ty.is_none() { ty = Some(Type::I32); } saw = true; self.advance(); }
                "_Decimal32" | "__Decimal32" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal32); saw = true; self.advance();
                }
                "_Decimal64" | "__Decimal64" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal64); saw = true; self.advance();
                }
                "_Decimal128" | "__Decimal128" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal128); saw = true; self.advance();
                }
                // `_BitInt(N)`: map to the smallest storage that holds N bits.
                "_BitInt" => {
                    self.require_std(5, "_BitInt")?;
                    self.advance();
                    self.expect_punct("(")?;
                    let e = self.parse_assign()?;
                    self.expect_punct(")")?;
                    let n = self.const_eval_ice(&e).map(|v| v.max(1) as usize).unwrap_or(32);
                    if n > 128 {
                        return Err(format!("_BitInt({}) is not supported (maximum 128 bits)", n));
                    }
                    ty = Some(Type::BitInt(n as u16, !is_unsigned));
                    saw = true;
                }
                "long" => {
                    self.advance();
                    long_count += 1;
                    ty = Some(if saw_double {
                        Type::F80
                    } else if long_count >= 2 || self.long_size == 8 {
                        Type::I64
                    } else {
                        Type::I32
                    });
                    saw = true;
                }
                "float" => { ty = Some(Type::F32); saw = true; self.advance(); }
                "double" => {
                    self.advance();
                    saw_double = true;
                    ty = Some(if long_count >= 1 { Type::F80 } else { Type::F64 });
                    saw = true;
                }
                "signed" | "__signed" | "__signed__" => { self.advance(); saw = true; }
                "unsigned" | "__unsigned" | "__unsigned__" => { self.advance(); is_unsigned = true; saw = true; }
                "struct" => { if ty.is_some() { break; } ty = Some(self.parse_struct_spec(false, false)?); saw = true; }
                // C++-ish `class Name {...}` only when a tag follows; in C,
                // `class` is an ordinary identifier (`const T *class;`).
                "class" if matches!(self.toks.get(self.pos + 1), Some(Tok::Ident(_))) => {
                    if ty.is_some() { break; }
                    ty = Some(self.parse_struct_spec(false, true)?); saw = true;
                }
                "union" => { if ty.is_some() { break; } ty = Some(self.parse_struct_spec(true, false)?); saw = true; }
                "enum" => { if ty.is_some() { break; } ty = Some(self.parse_enum_spec()?); saw = true; }
                // GNU `__auto_type`: deduce from the declarator's
                // initializer by lookahead (used by glibc <stdatomic.h>).
                "__auto_type" => {
                    self.advance();
                    let base_pos = self.pos;
                    let mut found_eq = None;
                    let mut depth = 0i32;
                    let mut j = self.pos;
                    while j < self.toks.len() {
                        match &self.toks[j] {
                            Tok::Punct(p) if p == "(" || p == "[" => depth += 1,
                            Tok::Punct(p) if p == ")" || p == "]" => depth -= 1,
                            Tok::Punct(p) if p == "=" && depth == 0 => { found_eq = Some(j); break; }
                            Tok::Punct(p) if (p == ";" || p == ",") && depth == 0 => break,
                            _ => {}
                        }
                        j += 1;
                    }
                    let (deduced, dq) = match found_eq {
                        Some(eq) => {
                            self.pos = eq + 1;
                            match self.parse_assign() {
                                Ok(e) => (self.expr_type(&e), self.expr_qnode(&e)),
                                Err(_) => (Type::I32, QNode::default()),
                            }
                        }
                        None => (Type::I32, QNode::default()),
                    };
                    self.pos = base_pos;
                    ty = Some(deduced);
                    typedef_q = Some(dq);
                    saw = true;
                }
                // C23 `typeof` / `typeof_unqual`.
                "typeof" | "typeof_unqual" | "__typeof__" | "__typeof" => {
                    let is_unqual = s == "typeof_unqual";
                    if s == "typeof" || is_unqual { self.require_std(5, "typeof/typeof_unqual")?; }
                    self.advance();
                    self.expect_punct("(")?;
                    let save = self.pos;
                    let (mut t, mut q) = if let Ok((inner, iq, _)) = self.parse_type_name_q() {
                        if self.is_punct(")") {
                            (inner, iq)
                        } else {
                            self.pos = save;
                            let e = self.parse_expr()?;
                            (self.expr_type(&e), self.expr_qnode(&e))
                        }
                    } else {
                        self.pos = save;
                        let e = self.parse_expr()?;
                        (self.expr_type(&e), self.expr_qnode(&e))
                    };
                    self.expect_punct(")")?;
                    if is_unqual {
                        if let Type::Atomic(inner) = t {
                            t = (*inner).clone();
                        }
                        q = q.strip_top(&t);
                    }
                    ty = Some(t);
                    typedef_q = Some(q);
                    saw = true;
                }
                // `_Complex` / `__complex__` qualifier (before or after the
                // floating type: `_Complex double`, `double _Complex`).
                "_Complex" | "__complex__" | "complex" => {
                    self.advance();
                    match ty.clone() {
                        Some(t) if matches!(t, Type::F32 | Type::F64 | Type::F80) => {
                            ty = Some(Type::Complex(Rc::new(t)));
                        }
                        _ => { complex_pending = true; }
                    }
                    saw = true;
                }
                // `_Bool` (C99) / `bool` (C23); stored as 1-byte int.
                "_Bool" => { ty = Some(Type::Bool); saw = true; self.advance(); }
                "bool" if !saw && self.std_mode.allows(5) => {
                    ty = Some(Type::Bool); saw = true; self.advance();
                }
                "__int128" | "__int128_t" => { ty = Some(Type::I128); saw = true; self.advance(); }
                "__uint128_t" | "__unsigned_int128" => { ty = Some(Type::U128); saw = true; self.advance(); }
                "__float128" | "_Float128" | "_Float64" | "_Float64x" => { ty = Some(Type::F64); saw = true; self.advance(); }
                "_Float32" | "_Float32x" | "_Float16" | "__fp16" | "__bf16" => { ty = Some(Type::F32); saw = true; self.advance(); }
                "static" => { self.last_static = true; saw_storage = true; self.advance(); }
                "extern" => { self.last_extern = true; saw_storage = true; self.advance(); }
                "auto" => {
                    if ty.is_none() {
                        auto_seen = true;
                    }
                    saw_storage = true;
                    self.advance();
                }
                // C11 `_Atomic`: functional `_Atomic(T)` or pending qualifier.
                "_Atomic" => {
                    self.require_std(3, "_Atomic")?;
                    self.advance();
                    if self.is_punct("(") {
                        self.advance();
                        let inner = self.parse_type_name()?;
                        self.expect_punct(")")?;
                        ty = Some(Type::Atomic(Rc::new(inner)));
                    } else {
                        atomic_pending = true;
                    }
                    saw = true;
                }
                // C23 `constexpr`: constant-initialized, read-only objects.
                "constexpr" => {
                    self.require_std(5, "constexpr")?;
                    self.last_constexpr = true;
                    saw_storage = true;
                    self.advance();
                }
                "register" => { self.last_register = true; saw_storage = true; self.advance(); }
                "const" | "__const" | "__const__" => {
                    quals.is_const = true;
                    saw_storage = true;
                    self.advance();
                }
                "volatile" | "__volatile" | "__volatile__" => {
                    quals.is_volatile = true;
                    saw_storage = true;
                    self.advance();
                }
                "restrict" | "__restrict" | "__restrict__" | "__restrict_arr" => {
                    quals.is_restrict = true;
                    self.advance();
                }
                "inline" | "__inline" | "__inline__" => {
                    self.last_inline = true;
                    saw_storage = true;
                    self.advance();
                }
                "_Noreturn" | "noreturn" => {
                    if s == "_Noreturn" { self.require_std(3, "_Noreturn")?; }
                    self.advance();
                }
                "_Thread_local" | "thread_local" | "__thread" => {
                    if s == "_Thread_local" { self.require_std(3, "_Thread_local")?; }
                    if s == "thread_local" { self.require_std(5, "thread_local")?; }
                    self.last_tls = true;
                    saw_storage = true;
                    self.advance();
                }
                "__builtin_va_list" => { ty = Some(self.va_list_type()); saw = true; self.advance(); }
                "__attribute__" | "__attribute" | "__asm__" | "__asm" | "__extension__" => {
                    let attrs = self.parse_gnu_attrs()?;
                    if let Some(a) = attrs.aligned {
                        self.pending_align = Some(self.pending_align.map_or(a, |x| x.max(a)));
                    }
                    if attrs.packed { self.pending_packed = true; }
                    if attrs.gnu_inline { self.last_gnu_inline = true; }
                    if attrs.weak { self.last_weak = true; }
                    if let Some(al) = attrs.alias.clone() { self.last_alias = Some(al); }
                    if let Some(v) = attrs.vector_size { self.pending_vector = Some(v); }
                    if let Some(nm) = attrs.asm_name.clone() { self.last_asm_name = Some(nm); }
                    self.last_attrs.merge(attrs);
                }
                "__nonnull"
                | "__attribute_malloc__" | "__attribute_pure__" | "__attribute_const__"
                | "__attribute_used__" | "__attribute_noinline__" | "__attribute_deprecated__"
                | "__attribute_format__" | "__attribute_format_arg__" | "__wur"
                | "__THROW" | "__THROWNL" | "__LEAF" | "__nothrow" | "__nothrow__"
                | "__BEGIN_DECLS" | "__END_DECLS" | "__BEGIN_NAMESPACE_STD" | "__END_NAMESPACE_STD"
                | "__BEGIN_NAMESPACE_C99" | "__END_NAMESPACE_C99" => { self.advance(); }
                // C11 `_Alignas` / C23 `alignas`.
                "_Alignas" | "alignas" => {
                    if s == "_Alignas" { self.require_std(3, "_Alignas")?; }
                    self.advance();
                    self.expect_punct("(")?;
                    let save = self.pos;
                    let a = if let Ok(t) = self.parse_type_name() {
                        self.type_align(&t)
                    } else {
                        self.pos = save;
                        let e = self.parse_assign()?;
                        self.const_eval_ice(&e).map(|v| v.max(0) as usize).unwrap_or(0)
                    };
                    self.expect_punct(")")?;
                    if a.is_power_of_two() && a > 0 {
                        self.pending_align = Some(self.pending_align.map_or(a, |x| x.max(a)));
                    }
                }
                _ => break,
            }
        }
        if !saw {
            // Old-style implicit `int`: `static x;`, `extern y;`.
            if saw_storage && matches!(self.cur(), Some(Tok::Ident(_))) {
                if auto_seen {
                    self.require_std(5, "'auto' type deduction")?;
                }
                self.last_auto = auto_seen;
                return Ok((Type::I32, QNode::from_quals(quals)));
            }
        if std::env::var_os("CRUSTY_DEBUG").is_some() {
            let lo = self.pos.saturating_sub(30);
            let hi = (self.pos + 40).min(self.toks.len());
            eprintln!("context:", );
            eprintln!("{:?}", &self.toks[lo..hi]);
        }
            return Err(format!("no type specifier (found {:?})", self.cur()));
        }
        if complex_pending {
            ty = Some(match ty {
                Some(t) if matches!(t, Type::F32 | Type::F64 | Type::F80) => Type::Complex(Rc::new(t)),
                _ => Type::Complex(Rc::new(Type::F64)),
            });
        }
        if atomic_pending {
            ty = Some(match ty {
                Some(t) => Type::Atomic(Rc::new(t)),
                None => Type::Atomic(Rc::new(Type::I32)),
            });
        }
        if is_unsigned {
            ty = Some(match ty {
                Some(Type::I8) => Type::U8,
                Some(Type::I16) => Type::U16,
                Some(Type::I32) | Some(Type::Bool) | None => Type::U32,
                Some(Type::I64) => Type::U64,
                Some(Type::I128) => Type::U128,
                other => other.unwrap_or(Type::U32),
            });
        }
        if auto_seen && ty.is_none() {
            self.require_std(5, "'auto' type deduction")?;
        }
        self.last_auto = auto_seen && ty.is_none();
        let final_ty = ty.unwrap_or(Type::Void);
        let base_q = if let Some(mut q) = typedef_q {
            q.quals.merge(quals);
            propagate_array_quals(&final_ty, &mut q, quals);
            q
        } else {
            QNode::from_quals(quals)
        };
        Ok((final_ty, base_q))
    }

    fn parse_struct_spec(&mut self, is_union: bool, is_class: bool) -> Result<Type, String> {
        let saved_extern = self.last_extern;
        let saved_static = self.last_static;
        let saved_align = self.pending_align;
        let saved_inline = self.last_inline;
        let saved_gnu_inline = self.last_gnu_inline;
        let saved_asm = self.last_asm_name.clone();
        let saved_packed = self.pending_packed;
        self.expect_ident()?; // the keyword
        // GNU attributes may sit between keyword, tag and body:
        // `struct __attribute__((packed)) S { ... }`.
        let head_attrs = self.parse_gnu_attrs()?;
        let mut struct_align: Option<usize> = head_attrs.aligned;
        let mut struct_packed = head_attrs.packed;
        while matches!(self.cur(), Some(Tok::Ident(s)) if s == "_Alignas" || s == "alignas") {
            let is_c11 = matches!(self.cur(), Some(Tok::Ident(s)) if s == "_Alignas");
            if is_c11 { self.require_std(3, "_Alignas")?; }
            self.advance();
            self.expect_punct("(")?;
            let save = self.pos;
            let a = if let Ok(t) = self.parse_type_name() {
                self.type_align(&t)
            } else {
                self.pos = save;
                let e = self.parse_assign()?;
                self.const_eval_ice(&e).map(|v| v.max(0) as usize).unwrap_or(0)
            };
            self.expect_punct(")")?;
            if a.is_power_of_two() && a > 0 {
                struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
            }
        }
        let mut name = if matches!(self.cur(), Some(Tok::Ident(_))) {
            Some(self.expect_ident()?)
        } else { None };
        let mid_attrs = self.parse_gnu_attrs()?;
        if mid_attrs.packed { struct_packed = true; }
        if let Some(a) = mid_attrs.aligned {
            struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
        }
        let mut fields: Option<Vec<StructField>> = None;
        if self.is_punct("{") {
            self.expect_punct("{")?;
            let mut fl = vec![];
            while !self.is_punct("}") && !self.at_end() {
            self.consume_pragmas();
            while self.is_punct(";") { self.advance(); }
            if self.is_punct("}") || self.at_end() { break; }
                // C11 `_Static_assert` is a member declaration too.
                if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
                    if self.is_kw("_Static_assert") { self.require_std(3, "_Static_assert")?; }
                    self.parse_static_assert()?;
                    continue;
                }
                // C++ access specifiers inside class/struct.
                if self.is_kw("public") || self.is_kw("private") || self.is_kw("protected") {
                    self.advance();
                    let _ = self.expect_punct(":");
                    continue;
                }
                let (base, base_q) = self.parse_type_spec_q()?;
                if self.last_auto {
                    return Err("'auto' is not allowed in a struct/union member declaration".into());
                }
                if self.last_constexpr {
                    return Err("'constexpr' is not allowed in a struct/union member declaration".into());
                }
                let falign_spec = self.pending_align;
                let fpacked_spec = self.pending_packed;
                loop {
                    let (fname, fty, fq, f_attrs) = self.parse_declarator_q(base.clone(), base_q.clone())?;
                    let mut bit_width = None;
                    if self.is_punct(":") {
                        self.advance();
                        let w = self.parse_cond()?;
                        bit_width = self.const_eval_ice(&w).map(|v| v.max(0) as usize);
                    }
                    let mut falign = match (falign_spec, f_attrs.aligned) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if falign.is_none() {
                        if let Some(p) = self.pack_current {
                            let na = self.type_align(&fty);
                            if na > p {
                                falign = Some(p);
                            }
                        }
                    }
                    let fpacked = fpacked_spec || f_attrs.packed;
                    if let Some(n) = fname {
                        fl.push(StructField {
                            name: n,
                            ty: fty,
                            align: falign,
                            bit_width,
                            bit_offset: 0,
                            quals: fq.quals,
                            qnode: fq,
                            packed: fpacked,
                        });
                    } else if bit_width.is_some() {
                        fl.push(StructField {
                            name: String::new(),
                            ty: fty,
                            align: falign,
                            bit_width,
                            bit_offset: 0,
                            quals: fq.quals,
                            qnode: fq,
                            packed: fpacked,
                        });
                    } else if bit_width.is_none() && matches!(fty, Type::Struct { fields: Some(_), .. }) {
                        // C11 anonymous struct/union member: keep it in the
                        // layout, its fields are looked up through it.
                        fl.push(StructField {
                            name: String::new(),
                            ty: fty,
                            align: falign,
                            bit_width: None,
                            bit_offset: 0,
                            quals: fq.quals,
                            qnode: fq,
                            packed: fpacked,
                        });
                    }
                    if self.is_punct(",") { self.advance(); continue; }
                    break;
                }
                self.expect_punct(";")?;
            }
            self.expect_punct("}")?;
            let tail_attrs = self.parse_gnu_attrs()?;
            if tail_attrs.packed { struct_packed = true; }
            if let Some(a) = tail_attrs.aligned {
                struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
            }
            if is_union && (tail_attrs.transparent_union || head_attrs.transparent_union || mid_attrs.transparent_union) {
                if name.is_none() {
                    self.static_counter += 1;
                    name = Some(format!("__anon_tu_{}", self.static_counter));
                }
                if let Some(n) = &name {
                    self.transparent_unions.insert(n.clone());
                }
            }
            fields = Some(fl);
        }
        let restore = |p: &mut Self| {
            p.last_extern = saved_extern;
            p.last_static = saved_static;
            p.pending_align = saved_align;
            p.last_inline = saved_inline;
            p.last_gnu_inline = saved_gnu_inline;
            p.last_asm_name = saved_asm;
            p.pending_packed = saved_packed;
        };
        let effective_align = struct_align;
        let fields_rc = fields.map(Rc::new);
        if let (Some(n), Some(f)) = (&name, &fields_rc) {
            let (prior_align, prior_packed) = self.struct_scopes.iter().rev().find_map(|m| m.get(n))
                .map(|&tid| match self.ty(tid) {
                    Type::Struct { align, packed, .. } => (*align, *packed),
                    _ => (None, false),
                })
                .unwrap_or((None, false));
            let ty_align = match (effective_align, prior_align) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let ty = Type::Struct {
                name: Some(n.clone()),
                fields: Some(f.clone()),
                is_union,
                align: ty_align,
                packed: struct_packed || prior_packed,
            };
            self.define_struct(n, ty.clone(), is_class);
            restore(self);
            Ok(ty)
        } else if fields_rc.is_none() {
            if let Some(n) = &name {
                if let Some(&tid) = self.struct_scopes.iter().rev().find_map(|m| m.get(n)) {
                    let ty = self.ty(tid).clone();
                    restore(self);
                    return Ok(ty);
                }
            }
            restore(self);
            Ok(Type::Struct { name, fields: fields_rc, is_union, align: effective_align, packed: struct_packed })
        } else {
            restore(self);
            Ok(Type::Struct { name, fields: fields_rc, is_union, align: effective_align, packed: struct_packed })
        }
    }

    fn parse_enum_spec(&mut self) -> Result<Type, String> {
        let saved_extern = self.last_extern;
        let saved_packed = self.pending_packed;
        let saved_align = self.pending_align;
        self.expect_ident()?; // "enum"
        let head_attrs = self.parse_gnu_attrs()?;
        let tag = if matches!(self.cur(), Some(Tok::Ident(_))) && !self.is_punct("{") && !self.is_punct(":") {
            Some(self.expect_ident()?)
        } else { None };
        // C23 fixed underlying type: `enum E : unsigned char { ... }`.
        let mut fixed: Option<Type> = None;
        if self.is_punct(":") {
            self.advance();
            self.require_std(5, "fixed underlying type of enum")?;
            fixed = Some(self.parse_type_spec()?);
        }
        let mut repr = fixed.clone().unwrap_or_else(|| {
            tag.as_ref().and_then(|t| self.enum_scopes.get(t)).map(|&id| self.ty(id).clone()).unwrap_or(Type::I32)
        });
        if self.is_punct("{") {
            self.expect_punct("{")?;
            let mut val: i64 = 0;
            let mut min_val: i64 = 0;
            let mut max_val: i64 = 0;
            let mut saw_any = false;
            let mut sym_ids = Vec::new();
            while !self.is_punct("}") && !self.at_end() {
                self.consume_pragmas();
                if self.is_punct("}") || self.at_end() { break; }
                let id = self.expect_ident()?;
                if self.is_punct("=") {
                    self.advance();
                    // constant expression, no comma operator
                    let e = self.parse_assign()?;
                    if let Some(v) = self.const_eval_ice(&e) { val = v; }
                }
                if !saw_any {
                    min_val = val;
                    max_val = val;
                    saw_any = true;
                } else {
                    if val < min_val { min_val = val; }
                    if val > max_val { max_val = val; }
                }
                let id2 = self.define(&id, repr.clone(), false);
                if fixed.is_none() && !self.std_mode.is_gnu() && (val < i32::MIN as i64 || val > i32::MAX as i64) {
                    return Err(format!("overflow in enumeration value '{}'", id));
                }
                self.syms[id2].const_value = Some(val);
                sym_ids.push(id2);
                if self.is_punct(",") {
                    val = val.checked_add(1).ok_or_else(|| format!("overflow in enumeration value after '{}'", id))?;
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct("}")?;
            let tail_attrs = self.parse_gnu_attrs()?;
            let is_packed = head_attrs.packed || tail_attrs.packed;
            if fixed.is_none() && is_packed {
                repr = if min_val >= 0 {
                    if max_val <= u8::MAX as i64 { Type::U8 }
                    else if max_val <= u16::MAX as i64 { Type::U16 }
                    else if max_val <= u32::MAX as i64 { Type::U32 }
                    else { Type::U64 }
                } else if min_val >= i8::MIN as i64 && max_val <= i8::MAX as i64 {
                    Type::I8
                } else if min_val >= i16::MIN as i64 && max_val <= i16::MAX as i64 {
                    Type::I16
                } else if min_val >= i32::MIN as i64 && max_val <= i32::MAX as i64 {
                    Type::I32
                } else {
                    Type::I64
                };
            }
            if let Some(t) = &tag {
                let tid = self.intern_ty(repr.clone());
                self.enum_scopes.insert(t.clone(), tid);
            }
        }
        self.last_extern = saved_extern;
        self.pending_packed = saved_packed;
        self.pending_align = saved_align;
        Ok(repr)
    }

    /// Skip GNU declaration attributes/asm labels that may sit between the
    /// type specifier and the declarator, e.g.
    /// `struct S { ... } __attribute__((packed)) var;`.
    /// Parse an inline-asm body: `__asm__ [volatile] ("template"
    /// [: outputs] [: inputs] [: clobbers])`. Returns
    /// (template, outputs, inputs, clobbers).
    /// Assumes the current token is `__asm__`/`__asm`/`asm`.
    fn parse_asm_body_full(&mut self) -> Result<(String, Vec<AsmOperand>, Vec<AsmOperand>, Vec<String>, Vec<String>), String> {
        self.advance(); // __asm__/__asm/asm
        let mut is_goto = false;
        while self.is_kw("volatile") || self.is_kw("__volatile") || self.is_kw("__volatile__") || self.is_kw("goto") || self.is_kw("inline") || self.is_kw("__inline") || self.is_kw("__inline__") {
            if self.is_kw("goto") { is_goto = true; }
            self.advance();
        }
        self.expect_punct("(")?;
        let template = match self.advance() {
            Some(Tok::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
            other => return Err(format!("inline asm: expected string literal template, found {:?}", other)),
        };
        let mut outputs: Vec<AsmOperand> = vec![];
        let mut inputs: Vec<AsmOperand> = vec![];
        let mut clobbers: Vec<String> = vec![];
        let mut labels: Vec<String> = vec![];
        let mut section = 0usize;
        while self.is_punct(":") {
            self.advance();
            section += 1;
            let max_sec = if is_goto { 4 } else { 3 };
            if section > max_sec {
                return Err("inline asm: too many ':' sections".into());
            }
            if section == 4 {
                if !self.is_punct(")") {
                    loop {
                        let raw = self.expect_ident()?;
                        labels.push(self.resolve_label(&raw));
                        if self.is_punct(",") { self.advance(); continue; }
                        break;
                    }
                }
            } else if section == 3 {
                // clobber list: string literals separated by commas
                loop {
                    match self.cur() {
                        Some(Tok::Str(_)) => {
                            if let Some(Tok::Str(s)) = self.advance() {
                                clobbers.push(String::from_utf8_lossy(&s).into_owned());
                            }
                        }
                        _ => break,
                    }
                    if self.is_punct(",") { self.advance(); continue; }
                    break;
                }
            } else {
                let list = if section == 1 { &mut outputs } else { &mut inputs };
                if self.is_punct(":") || self.is_punct(")") {
                    continue;
                }
                loop {
                    let name = if self.is_punct("[") {
                        self.advance();
                        let n = self.expect_ident()?;
                        self.expect_punct("]")?;
                        Some(n)
                    } else {
                        None
                    };
                    let constraint = match self.advance() {
                        Some(Tok::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
                        other => return Err(format!("inline asm: expected constraint string, found {:?}", other)),
                    };
                    self.expect_punct("(")?;
                    let e = self.parse_assign()?;
                    self.expect_punct(")")?;
                    list.push(AsmOperand { constraint, name, expr: Box::new(e) });
                    if self.is_punct(",") { self.advance(); continue; }
                    break;
                }
            }
        }
        self.expect_punct(")")?;
        Ok((template, outputs, inputs, clobbers, labels))
    }

    fn parse_asm_body(&mut self) -> Result<String, String> {
        let (template, outputs, inputs, clobbers, labels) = self.parse_asm_body_full()?;
        if !outputs.is_empty() || !inputs.is_empty() || !clobbers.is_empty() || !labels.is_empty() {
            return Err("inline asm with operands is only allowed inside function bodies".into());
        }
        Ok(template)
    }

    fn at_asm_keyword(&self) -> bool {
        if self.is_kw("__asm__") || self.is_kw("__asm") {
            return true;
        }
        if !self.is_kw("asm") {
            return false;
        }
        let mut i = self.pos + 1;
        while let Some(Tok::Ident(q)) = self.toks.get(i) {
            if matches!(
                q.as_str(),
                "volatile" | "__volatile" | "__volatile__" | "inline" | "__inline" | "__inline__" | "goto"
            ) {
                i += 1;
            } else {
                return false;
            }
        }
        matches!(self.toks.get(i), Some(Tok::Punct(p)) if p == "(")
    }

    fn parse_attr_str_arg(&mut self) -> Option<String> {
        if !self.is_punct("(") { return None; }
        self.advance();
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(Tok::Str(b)) = self.cur().cloned() {
            bytes.extend_from_slice(&b);
            self.advance();
        }
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") { d2 += 1; }
            if self.is_punct(")") { d2 -= 1; }
            self.advance();
        }
        let s = String::from_utf8_lossy(&bytes).into_owned();
        if s.is_empty() { None } else { Some(s) }
    }

    fn parse_attr_int_arg(&mut self) -> Option<i64> {
        if !self.is_punct("(") { return None; }
        self.advance();
        let val = if !self.is_punct(")") {
            self.parse_assign().ok().and_then(|e| self.const_eval_ice(&e))
        } else {
            None
        };
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") { d2 += 1; }
            if self.is_punct(")") { d2 -= 1; }
            self.advance();
        }
        val
    }

    fn skip_attr_parens(&mut self) {
        if !self.is_punct("(") { return; }
        self.advance();
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") { d2 += 1; }
            if self.is_punct(")") { d2 -= 1; }
            self.advance();
        }
    }

    fn parse_single_attr_item(&mut self, cname: &str, out: &mut GnuAttrs) -> bool {
        match cname {
            "packed" => { out.packed = true; self.advance(); true }
            "gnu_inline" => { out.gnu_inline = true; self.advance(); true }
            "weak" => { out.weak = true; self.advance(); true }
            "always_inline" => { out.always_inline = true; self.advance(); true }
            "noinline" => { out.noinline = true; self.advance(); true }
            "noreturn" | "Noreturn" => { out.noreturn = true; self.advance(); true }
            "used" => { out.used = true; self.advance(); true }
            "unused" | "maybe_unused" => { out.unused = true; self.advance(); true }
            "deprecated" => { out.deprecated = true; self.advance(); self.skip_attr_parens(); true }
            "warn_unused_result" | "nodiscard" => { out.warn_unused_result = true; self.advance(); self.skip_attr_parens(); true }
            "transparent_union" => { out.transparent_union = true; self.advance(); true }
            "may_alias" => { out.may_alias = true; self.advance(); true }
            "fallthrough" => { self.advance(); true }
            "alias" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() { out.alias = Some(s); }
                true
            }
            "visibility" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() { out.visibility = Some(s); }
                true
            }
            "section" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() { out.section = Some(s); }
                true
            }
            "constructor" => {
                self.advance();
                let prio = if self.is_punct("(") {
                    self.parse_attr_int_arg().map(|v| v.max(0) as u32)
                } else { None };
                out.constructor = Some(prio);
                true
            }
            "destructor" => {
                self.advance();
                let prio = if self.is_punct("(") {
                    self.parse_attr_int_arg().map(|v| v.max(0) as u32)
                } else { None };
                out.destructor = Some(prio);
                true
            }
            "mode" => {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    if let Some(Tok::Ident(m)) = self.cur().cloned() {
                        out.mode = Some(m.trim_matches('_').to_string());
                    }
                    let mut d2 = 1i32;
                    while !self.at_end() && d2 > 0 {
                        if self.is_punct("(") { d2 += 1; }
                        if self.is_punct(")") { d2 -= 1; }
                        self.advance();
                    }
                }
                true
            }
            "cleanup" => {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    if let Some(Tok::Ident(f)) = self.cur().cloned() {
                        out.cleanup = Some(f);
                    }
                    let mut d2 = 1i32;
                    while !self.at_end() && d2 > 0 {
                        if self.is_punct("(") { d2 += 1; }
                        if self.is_punct(")") { d2 -= 1; }
                        self.advance();
                    }
                }
                true
            }
            "aligned" => {
                self.advance();
                if self.is_punct("(") {
                    if let Some(v) = self.parse_attr_int_arg() {
                        let a = v.max(0) as usize;
                        if a.is_power_of_two() && a > 0 {
                            out.aligned = Some(out.aligned.map_or(a, |x| x.max(a)));
                        }
                    }
                } else {
                    out.aligned = Some(out.aligned.map_or(16, |x| x.max(16)));
                }
                true
            }
            "vector_size" => {
                self.advance();
                if let Some(v) = self.parse_attr_int_arg() {
                    out.vector_size = Some(v.max(0) as usize);
                    self.pending_vector = out.vector_size;
                }
                true
            }
            "format" | "nonnull" | "malloc" | "pure" | "const" | "cold" | "hot"
            | "returns_twice" | "nothrow" | "leaf" | "artificial" | "format_arg"
            | "alloc_size" | "sentinel" | "flatten" => {
                self.advance();
                self.skip_attr_parens();
                true
            }
            _ => false,
        }
    }

    fn parse_gnu_attrs(&mut self) -> Result<GnuAttrs, String> {
        let mut out = GnuAttrs::default();
        loop {
            if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                self.advance();
                if self.is_punct("(") {
                    let mut depth = 0i32;
                    while !self.at_end() {
                        if depth == 2 {
                            if let Some(Tok::Ident(id)) = self.cur().cloned() {
                                let cname = id.trim_matches('_');
                                if self.parse_single_attr_item(cname, &mut out) {
                                    continue;
                                }
                            }
                        }
                        if self.is_punct("(") { depth += 1; }
                        if self.is_punct(")") {
                            depth -= 1;
                            self.advance();
                            if depth == 0 { break; }
                            continue;
                        }
                        self.advance();
                    }
                } else {
                    self.skip_parens()?;
                }
            } else if self.parse_c23_attr_into(&mut out)? {
                continue;
            } else if self.is_kw("__asm__") || self.is_kw("__asm") || self.is_kw("asm") {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    let mut bytes: Vec<u8> = Vec::new();
                    let mut saw_str = false;
                    while let Some(Tok::Str(b)) = self.cur().cloned() {
                        saw_str = true;
                        bytes.extend_from_slice(&b);
                        self.advance();
                    }
                    let mut d = 1i32;
                    while !self.at_end() && d > 0 {
                        if self.is_punct("(") { d += 1; }
                        if self.is_punct(")") { d -= 1; }
                        self.advance();
                    }
                    if saw_str {
                        let s = String::from_utf8_lossy(&bytes).into_owned();
                        if !s.is_empty() {
                            out.asm_name = Some(s);
                        }
                    }
                }
            } else if self.is_kw("__extension__") {
                self.advance();
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn wrap_vector(&mut self, ty: Type) -> Result<Type, String> {
        if let Some(bytes) = self.pending_vector.take() {
            let esz = self.type_size(&ty);
            if esz == 0 || bytes == 0 || bytes % esz != 0 {
                return Err(format!("vector_size({}) is not a multiple of the element size", bytes));
            }
            return Ok(Type::Vector(Rc::new(ty), bytes / esz));
        }
        Ok(ty)
    }

    fn parse_declarator_q(
        &mut self,
        base: Type,
        base_q: QNode,
    ) -> Result<(Option<String>, Type, QNode, GnuAttrs), String> {
        let mut attrs = self.parse_gnu_attrs()?;
        let mut ty = base;
        let mut q = base_q;
        while self.is_punct("*") {
            self.advance();
            let mut pq = Quals::default();
            loop {
                if self.is_kw("const") || self.is_kw("__const") || self.is_kw("__const__") {
                    pq.is_const = true; self.advance();
                } else if self.is_kw("volatile") || self.is_kw("__volatile") || self.is_kw("__volatile__") {
                    pq.is_volatile = true; self.advance();
                } else if self.is_kw("restrict") || self.is_kw("__restrict")
                    || self.is_kw("__restrict__") || self.is_kw("__restrict_arr") {
                    pq.is_restrict = true; self.advance();
                } else if self.is_kw("_Atomic") {
                    self.advance();
                    if self.is_punct("(") { self.skip_parens()?; }
                } else if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                    let a = self.parse_gnu_attrs()?;
                    attrs.merge(a);
                } else {
                    break;
                }
            }
            ty = Type::Ptr(Rc::new(ty));
            q = QNode::wrap(pq, q);
        }
        if self.is_punct("(") {
            self.advance();
            self.static_counter += 1;
            let marker = format!("\u{1}decl{}", self.static_counter);
            let placeholder = Type::Struct {
                name: Some(marker.clone()),
                fields: None,
                is_union: false,
                align: None,
                packed: false,
            };
            let (name, inner_ty, inner_q, inner_attrs) = self.parse_declarator_q(placeholder, QNode::default())?;
            attrs.merge(inner_attrs);
            self.expect_punct(")")?;
            let (outer_ty, outer_q) = self.parse_suffixes_q(ty, q)?;
            let tail_attrs = self.parse_gnu_attrs()?;
            attrs.merge(tail_attrs);
            let q = subst_decl_marker_q(&inner_ty, inner_q, &marker, outer_q);
            let ty = subst_decl_marker(inner_ty, &marker, outer_ty);
            let ty = self.wrap_vector(ty)?;
            return Ok((name, ty, q, attrs));
        }
        let name = if matches!(self.cur(), Some(Tok::Ident(_))) {
            Some(self.expect_ident()?)
        } else { None };
        let (ty, q) = self.parse_suffixes_q(ty, q)?;
        let tail_attrs = self.parse_gnu_attrs()?;
        attrs.merge(tail_attrs);
        let ty = self.wrap_vector(ty)?;
        let mode_str = attrs.mode.as_deref().or(self.last_attrs.mode.as_deref());
        let ty = self.apply_mode_attr(ty, mode_str);
        Ok((name, ty, q, attrs))
    }

    fn apply_mode_attr(&self, ty: Type, mode: Option<&str>) -> Type {
        let Some(m) = mode else { return ty; };
        let unsigned = matches!(ty, Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128 | Type::Bool);
        match m {
            "QI" | "byte" => if unsigned { Type::U8 } else { Type::I8 },
            "HI" => if unsigned { Type::U16 } else { Type::I16 },
            "SI" => if unsigned { Type::U32 } else { Type::I32 },
            "DI" => if unsigned { Type::U64 } else { Type::I64 },
            "TI" => if unsigned { Type::U128 } else { Type::I128 },
            "word" | "pointer" => {
                if self.long_size == 4 {
                    if unsigned { Type::U32 } else { Type::I32 }
                } else {
                    if unsigned { Type::U64 } else { Type::I64 }
                }
            }
            "SF" => Type::F32,
            "DF" => Type::F64,
            "XF" => Type::F80,
            _ => ty,
        }
    }

    fn parse_suffixes_q(&mut self, ty: Type, q: QNode) -> Result<(Type, QNode), String> {
        let mut dims: Vec<(Option<usize>, Option<SymId>, Quals)> = Vec::new();
        while self.is_punct("[") {
            self.advance();
            let mut aq = Quals::default();
            loop {
                if self.is_kw("const") || self.is_kw("__const") || self.is_kw("__const__") {
                    aq.is_const = true; self.advance();
                } else if self.is_kw("volatile") || self.is_kw("__volatile") || self.is_kw("__volatile__") {
                    aq.is_volatile = true; self.advance();
                } else if self.is_kw("restrict") || self.is_kw("__restrict")
                    || self.is_kw("__restrict__") || self.is_kw("__restrict_arr")
                    || self.is_kw("_Restrict") {
                    aq.is_restrict = true; self.advance();
                } else if self.is_kw("static") {
                    self.advance();
                } else {
                    break;
                }
            }
            let mut size: Option<usize> = None;
            let mut vla_dim: Option<SymId> = None;
            if self.is_punct("*") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "]") {
                self.advance();
            } else if !self.is_punct("]") {
                let e = self.parse_expr()?;
                size = match self.const_eval_ice(&e) {
                    Some(v) if v >= 0 => Some(v as usize),
                    _ if self.in_func => {
                        let dsym = self.alloc_local("", Type::I64);
                        self.pending_vla.push((dsym, e));
                        vla_dim = Some(dsym);
                        None
                    }
                    _ => None,
                };
            }
            self.expect_punct("]")?;
            dims.push((size, vla_dim, aq));
        }
        let mut ty = ty;
        let mut q = q;
        for (size, vla_dim, aq) in dims.into_iter().rev() {
            ty = match vla_dim {
                Some(dsym) => Type::Vla(Rc::new(ty), dsym),
                None => Type::Array(Rc::new(ty), size),
            };
            q = QNode::wrap(aq, q);
        }
        while self.is_punct("(") {
            let pl = self.parse_func_params()?;
            ty = Type::Func { ret: Rc::new(ty), params: pl.types, varargs: pl.varargs };
            q = QNode { quals: Quals::default(), inner: Some(Box::new(q)), params: pl.quals };
        }
        Ok((ty, q))
    }

    fn parse_type_name(&mut self) -> Result<Type, String> {
        Ok(self.parse_type_name_q()?.0)
    }

    fn parse_type_name_q(&mut self) -> Result<(Type, QNode, GnuAttrs), String> {
        let saved = (
            self.last_static,
            self.last_tls,
            self.pending_align,
            self.last_extern,
            self.last_auto,
            self.last_constexpr,
            self.last_inline,
            self.last_gnu_inline,
            self.last_register,
            self.last_weak,
            self.last_alias.clone(),
            self.last_asm_name.clone(),
            self.pending_packed,
            self.last_attrs.clone(),
        );
        let res = (|| {
            let (base, base_q) = self.parse_type_spec_q()?;
            let (_name, ty, q, attrs) = self.parse_declarator_q(base, base_q)?;
            Ok((ty, q, attrs))
        })();
        self.last_static = saved.0;
        self.last_tls = saved.1;
        self.pending_align = saved.2;
        self.last_extern = saved.3;
        self.last_auto = saved.4;
        self.last_constexpr = saved.5;
        self.last_inline = saved.6;
        self.last_gnu_inline = saved.7;
        self.last_register = saved.8;
        self.last_weak = saved.9;
        self.last_alias = saved.10;
        self.last_asm_name = saved.11;
        self.pending_packed = saved.12;
        self.last_attrs = saved.13;
        res
    }

    fn parse_func_params(&mut self) -> Result<ParamList, String> {
        let open_pos = self.pos;
        self.expect_punct("(")?;
        let mut types: Vec<TRef> = vec![];
        let mut pquals: Vec<QNode> = vec![];
        let mut varargs = false;
        loop {
            if self.is_punct(")") { break; }
            if self.is_punct("...") { self.advance(); varargs = true; break; }
            if self.is_punct(",") { self.advance(); continue; }
            let (ty, base_q) = self.parse_type_spec_q()?;
            let spec_align = self.pending_align;
            let (pname, pty, pq, d_attrs) = self.parse_declarator_q(ty, base_q)?;
            if self.collect_params_at == Some(open_pos) {
                let (adj, adj_q) = match pty.clone() {
                    Type::Array(e, _) | Type::Vla(e, _) => (Type::Ptr(e), QNode::wrap(pq.quals, pq.child())),
                    Type::Func { .. } => (Type::Ptr(Rc::new(pty.clone())), QNode::wrap(Quals::default(), pq.clone())),
                    other => (other, pq.clone()),
                };
                let palign = match (spec_align, d_attrs.aligned) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                let sym = self.alloc_local_aligned(pname.as_deref().unwrap_or(""), adj, palign);
                self.syms[sym].qnode = adj_q;
                self.def_params.push(sym);
            }
            types.push(Rc::new(pty));
            pquals.push(pq);
            if self.is_punct(",") { self.advance(); continue; }
            break;
        }
        self.expect_punct(")")?;
        if types.len() == 1 && matches!(*types[0], Type::Void) && !varargs {
            types.clear();
            pquals.clear();
        }
        self.param_spans.push((open_pos, types.clone()));
        Ok(ParamList { types, quals: pquals, varargs })
    }

    // ---------- statements ----------
    fn emit_cleanup_calls(&self, pairs: &[(SymId, SymId)]) -> Vec<Stmt> {
        pairs.iter().rev().map(|&(var_sym, fn_sym)| {
            Stmt::Expr(Expr::Call {
                callee: Box::new(Expr::Ident(fn_sym)),
                args: vec![Expr::UnaryOp(UnOp::Addr, Box::new(Expr::Ident(var_sym)))],
                ret_buf: None,
            })
        }).collect()
    }

    fn resolve_label(&self, name: &str) -> String {
        for m in self.local_label_scopes.iter().rev() {
            if let Some(mangled) = m.get(name) {
                return mangled.clone();
            }
        }
        name.to_string()
    }

    fn parse_block(&mut self) -> Result<Stmt, String> {
        let (mut stmts, cleanups) = self.parse_block_raw()?;
        if !cleanups.is_empty()
            && !matches!(stmts.last(), Some(Stmt::Return(_) | Stmt::Break | Stmt::Continue | Stmt::Goto { .. }))
        {
            stmts.extend(self.emit_cleanup_calls(&cleanups));
        }
        if stmts.iter().any(|s| matches!(s, Stmt::Vla { .. })) {
            let sp_save = self.alloc_local("", Type::I64);
            Ok(Stmt::VlaScope { sp_save, stmts })
        } else {
            Ok(Stmt::Block(stmts))
        }
    }

    fn parse_block_raw(&mut self) -> Result<(Vec<Stmt>, Vec<(SymId, SymId)>), String> {
        self.expect_punct("{")?;
        let mut stmts = vec![];
        self.scopes.push(HashMap::new());
        self.cleanup_scopes.push(Vec::new());
        self.local_label_scopes.push(HashMap::new());
        while self.is_kw("__label__") {
            self.advance();
            loop {
                let lname = self.expect_ident()?;
                self.static_counter += 1;
                let mangled = format!("__ll_{}_{}", self.static_counter, lname);
                if let Some(top) = self.local_label_scopes.last_mut() {
                    top.insert(lname, mangled);
                }
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(";")?;
        }
        while !self.is_punct("}") && !self.at_end() {
            self.consume_pragmas();
            if self.is_punct("}") || self.at_end() { break; }
            match self.parse_stmt()? {
                Stmt::Seq(v) => stmts.extend(v),
                s => stmts.push(s),
            }
        }
        self.expect_punct("}")?;
        self.scopes.pop();
        self.local_label_scopes.pop();
        let cleanups = self.cleanup_scopes.pop().unwrap_or_default();
        Ok((stmts, cleanups))
    }

    // C23 `[[...]]` attribute: parse standard and `gnu::...` attributes.
    fn skip_c23_attr(&mut self) -> Result<bool, String> {
        let mut dummy = GnuAttrs::default();
        self.parse_c23_attr_into(&mut dummy)
    }

    fn parse_c23_attr_into(&mut self, out: &mut GnuAttrs) -> Result<bool, String> {
        if self.is_punct("[") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "[") {
            self.require_std(5, "[[...]] attributes")?;
            self.advance();
            self.advance();
            while !self.at_end() {
                if self.is_punct("]") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "]") {
                    self.advance();
                    self.advance();
                    break;
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                if let Some(Tok::Ident(id)) = self.cur().cloned() {
                    if self.toks.get(self.pos + 1) == Some(&Tok::Punct("::".into())) {
                        let ns = id.trim_matches('_');
                        self.advance(); // ns
                        self.advance(); // ::
                        if let Some(Tok::Ident(attr)) = self.cur().cloned() {
                            if ns == "gnu" {
                                let cname = attr.trim_matches('_');
                                if !self.parse_single_attr_item(cname, out) {
                                    self.advance();
                                    self.skip_attr_parens();
                                }
                            } else {
                                self.advance();
                                self.skip_attr_parens();
                            }
                        }
                        continue;
                    }
                    let cname = id.trim_matches('_');
                    if !self.parse_single_attr_item(cname, out) {
                        self.advance();
                        self.skip_attr_parens();
                    }
                    continue;
                }
                if self.is_punct("[") {
                    self.advance();
                    continue;
                }
                self.advance();
            }
            Ok(true)
        } else { Ok(false) }
    }

    /// C integer constant-expression evaluator. `None` if not constant.
    /// Truncate `v` to the width of `ty` and sign/zero-extend it back to
    /// the canonical i64 form (the C value of the literal as that type).
    fn canon_const(v: i64, ty: &Type) -> i64 {
        let (bits, signed): (u32, bool) = match ty {
            Type::I8 => (8, true),
            Type::U8 => (8, false),
            Type::I16 => (16, true),
            Type::U16 => (16, false),
            Type::I32 => (32, true),
            Type::U32 => (32, false),
            Type::I64 => (64, true),
            Type::U64 => (64, false),
            Type::Bool => return (v != 0) as i64,
            Type::BitInt(b, s) => (*b as u32, *s),
            _ => return v,
        };
        if bits >= 64 {
            return v;
        }
        if bits == 0 {
            return 0;
        }
        let u = (v as u64) & ((1u64 << bits) - 1);
        if signed && (u >> (bits - 1)) & 1 == 1 {
            (u as i64) | (-1i64 << bits)
        } else {
            u as i64
        }
    }

    fn promoted_const_ty(t: &Type) -> Type {
        match t {
            Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
            other => other.clone(),
        }
    }

    fn common_const_ty(a: &Type, b: &Type) -> Type {
        let a = Self::promoted_const_ty(a);
        let b = Self::promoted_const_ty(b);
        if matches!(a, Type::U64) || matches!(b, Type::U64) {
            Type::U64
        } else if matches!(a, Type::I64) || matches!(b, Type::I64) {
            Type::I64
        } else if matches!(a, Type::U32) || matches!(b, Type::U32) {
            Type::U32
        } else {
            Type::I32
        }
    }

    fn const_is_signed_ty(ty: &Type) -> bool {
        matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128) || matches!(ty, Type::BitInt(_, true))
    }

    /// Integer types whose values do not fit the i64 of `const_eval`:
    /// `__int128`/`unsigned __int128` and `_BitInt(N)` with N > 64.
    fn is_wide_const_ty(ty: &Type) -> bool {
        matches!(ty, Type::I128 | Type::U128)
            || matches!(ty, Type::BitInt(bits, _) if *bits > 64)
            || matches!(ty, Type::Atomic(e) if Self::is_wide_const_ty(e))
    }

    /// `canon_const` at 128-bit width (wide types keep all their bits).
    fn canon_const128(v: i128, ty: &Type) -> i128 {
        let (bits, signed): (u32, bool) = match ty {
            Type::I8 => (8, true),
            Type::U8 => (8, false),
            Type::I16 => (16, true),
            Type::U16 => (16, false),
            Type::I32 => (32, true),
            Type::U32 => (32, false),
            Type::I64 => (64, true),
            Type::U64 => (64, false),
            Type::I128 => (128, true),
            Type::U128 => (128, false),
            Type::Bool => return (v != 0) as i128,
            Type::BitInt(b, s) => (*b as u32, *s),
            _ => return v,
        };
        if bits >= 128 {
            return v;
        }
        if bits == 0 {
            return 0;
        }
        let u = (v as u128) & ((1u128 << bits) - 1);
        if signed && (u >> (bits - 1)) & 1 == 1 {
            (u as i128) | (-1i128 << bits)
        } else {
            u as i128
        }
    }

    /// Usual-conversion common type when at least one operand is wide:
    /// the wider type wins, unsigned wins ties. (Only used on the wide
    /// path; narrow operands follow `common_const_ty` in `const_eval`.)
    fn wide_common_ty(a: &Type, b: &Type) -> Type {
        let a = Self::promoted_const_ty(a);
        let b = Self::promoted_const_ty(b);
        let bits = |t: &Type| -> u32 {
            match t {
                Type::I128 | Type::U128 => 128,
                Type::BitInt(n, _) => *n as u32,
                Type::I64 | Type::U64 => 64,
                _ => 32,
            }
        };
        let (ba, bb) = (bits(&a), bits(&b));
        if ba > bb {
            a
        } else if bb > ba {
            b
        } else if !Self::const_is_signed_ty(&a) {
            a
        } else if !Self::const_is_signed_ty(&b) {
            b
        } else {
            a
        }
    }

    pub fn const_truthy(&self, e: &Expr) -> Option<bool> {
        if Self::is_wide_const_ty(&self.expr_type(e)) {
            if let Some(v) = self.const_eval_i128(e) {
                return Some(v != 0);
            }
        }
        if let Some(v) = self.const_eval(e) {
            return Some(v != 0);
        }
        self.const_eval_f64(e).map(|f| f != 0.0)
    }

    /// i128 constant evaluation for wide-integer (`__int128`, `_BitInt>64`)
    /// expressions, whose values i64 `const_eval` can only hold truncated.
    /// Narrow subtrees delegate to `const_eval`.
    pub fn const_eval_i128(&self, e: &Expr) -> Option<i128> {
        match e {
            Expr::Int(v) | Expr::Char(v) => Some(*v as i128),
            Expr::UInt(v) => Some(*v as i128),
            Expr::Ident(sym) => self.syms.get(*sym).and_then(|s| s.const_value).map(|v| v as i128),
            Expr::Cast(to, inner) => {
                let to_ty = self.ty(*to);
                if matches!(to_ty, Type::F32 | Type::F64 | Type::F80 | Type::Ptr(_) | Type::Struct { .. } | Type::Array(..) | Type::Func { .. }) {
                    return None;
                }
                let v = match self.const_eval_i128(inner) {
                    Some(v) => v,
                    None => {
                        let f = self.const_eval_f64(inner)?;
                        if !f.is_finite() {
                            return None;
                        }
                        f as i128
                    }
                };
                Some(Self::canon_const128(v, to_ty))
            }
            Expr::Qual(_, inner) => self.const_eval_i128(inner),
            Expr::Sizeof { ty, e } => {
                if let Some(t) = ty {
                    let rt = self.resolve_ty(self.ty(*t));
                    Some(if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) } as i128)
                }
                else if let Some(Expr::Str(s)) = e.as_deref() { Some((s.len() + 1) as i128) }
                else if let Some(inner) = e {
                    let rt = self.resolve_ty(&self.expr_type(inner));
                    Some(if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) } as i128)
                }
                else { None }
            }
            Expr::UnaryOp(op, a) => {
                if !Self::is_wide_const_ty(&self.expr_type(a)) {
                    return self.const_eval(e).map(|v| v as i128);
                }
                let v = self.const_eval_i128(a)?;
                let pt = Self::promoted_const_ty(&self.expr_type(a));
                match op {
                    UnOp::Neg => Some(Self::canon_const128(v.wrapping_neg(), &pt)),
                    UnOp::Plus => Some(Self::canon_const128(v, &pt)),
                    UnOp::Not => Some((v == 0) as i128),
                    UnOp::BitNot => Some(Self::canon_const128(!v, &pt)),
                    UnOp::Deref | UnOp::Addr => None,
                }
            }
            Expr::BinOp(op, a, b) => {
                let la = self.resolve_ty(&self.expr_type(a));
                let lb = self.resolve_ty(&self.expr_type(b));
                if !Self::is_wide_const_ty(&la) && !Self::is_wide_const_ty(&lb) {
                    return self.const_eval(e).map(|v| v as i128);
                }
                match op {
                    BinOp::LogAnd => {
                        return Some((self.const_truthy(a)? && self.const_truthy(b)?) as i128);
                    }
                    BinOp::LogOr => {
                        return Some((self.const_truthy(a)? || self.const_truthy(b)?) as i128);
                    }
                    _ => {}
                }
                let x = self.const_eval_i128(a)?;
                let y = self.const_eval_i128(b)?;
                if matches!(op, BinOp::Shl | BinOp::Shr) {
                    let lc = Self::promoted_const_ty(&la);
                    let cx = Self::canon_const128(x, &lc);
                    let cnt = y as u32;
                    let r: i128 = if matches!(op, BinOp::Shl) {
                        (cx as u128).wrapping_shl(cnt) as i128
                    } else if Self::const_is_signed_ty(&lc) {
                        cx.wrapping_shr(cnt)
                    } else {
                        ((cx as u128).wrapping_shr(cnt)) as i128
                    };
                    return Some(Self::canon_const128(r, &lc));
                }
                let c = Self::wide_common_ty(&la, &lb);
                let cx = Self::canon_const128(x, &c);
                let cy = Self::canon_const128(y, &c);
                let unsigned = !Self::const_is_signed_ty(&c);
                let res: i128 = match op {
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let r = if unsigned {
                            let (ux, uy) = (cx as u128, cy as u128);
                            match op {
                                BinOp::Eq => ux == uy,
                                BinOp::Ne => ux != uy,
                                BinOp::Lt => ux < uy,
                                BinOp::Le => ux <= uy,
                                BinOp::Gt => ux > uy,
                                _ => ux >= uy,
                            }
                        } else {
                            match op {
                                BinOp::Eq => cx == cy,
                                BinOp::Ne => cx != cy,
                                BinOp::Lt => cx < cy,
                                BinOp::Le => cx <= cy,
                                BinOp::Gt => cx > cy,
                                _ => cx >= cy,
                            }
                        };
                        return Some(r as i128);
                    }
                    BinOp::Add => cx.wrapping_add(cy),
                    BinOp::Sub => cx.wrapping_sub(cy),
                    BinOp::Mul => cx.wrapping_mul(cy),
                    BinOp::Div => {
                        if unsigned {
                            if (cy as u128) == 0 { return None; }
                            ((cx as u128) / (cy as u128)) as i128
                        } else {
                            if cy == 0 { return None; }
                            cx.wrapping_div(cy)
                        }
                    }
                    BinOp::Mod => {
                        if unsigned {
                            if (cy as u128) == 0 { return None; }
                            ((cx as u128) % (cy as u128)) as i128
                        } else {
                            if cy == 0 { return None; }
                            cx.wrapping_rem(cy)
                        }
                    }
                    BinOp::BitAnd => (cx as u128 & cy as u128) as i128,
                    BinOp::BitOr => (cx as u128 | cy as u128) as i128,
                    BinOp::BitXor => (cx as u128 ^ cy as u128) as i128,
                    BinOp::LogAnd | BinOp::LogOr | BinOp::Shl | BinOp::Shr => unreachable!(),
                };
                Some(Self::canon_const128(res, &c))
            }
            Expr::Cond(c, a, b) => {
                if self.const_truthy(c)? { self.const_eval_i128(a) } else { self.const_eval_i128(b) }
            }
            _ => None,
        }
    }

    /// Floating constant evaluation (double domain), for ICE contexts
    /// reached through a cast to an integer type, e.g. `(int)3.7` or
    /// `(int)(1.5 + 1.5)` as an array bound. Integer-typed operations
    /// delegate to `const_eval` so integer division stays integer.
    pub fn const_eval_f64(&self, e: &Expr) -> Option<f64> {
        match e {
            Expr::Float(f) => Some(*f),
            Expr::F80Lit(b) => Some(crate::ast::f80_to_f64(b)),
            Expr::Int(v) | Expr::Char(v) => Some(*v as f64),
            Expr::UInt(v) => Some(*v as f64),
            Expr::Ident(sym) => self.syms.get(*sym).and_then(|s| s.const_value).map(|v| v as f64),
            Expr::Cast(to, inner) => match self.ty(*to) {
                Type::F32 => self.const_eval_f64(inner).map(|f| (f as f32) as f64),
                Type::F64 | Type::F80 => self.const_eval_f64(inner),
                t if is_int_ty(t) => {
                    let f = self.const_eval_f64(inner)?;
                    if !f.is_finite() {
                        return None;
                    }
                    if Self::is_wide_const_ty(t) {
                        Some(Self::canon_const128(f as i128, t) as f64)
                    } else {
                        Some(Self::canon_const(f as i64, t) as f64)
                    }
                }
                _ => None,
            },
            Expr::Qual(_, inner) => self.const_eval_f64(inner),
            Expr::Sizeof { .. } => self.const_eval(e).map(|v| v as f64),
            Expr::UnaryOp(op, a) => match op {
                UnOp::Neg => Some(-self.const_eval_f64(a)?),
                UnOp::Plus => self.const_eval_f64(a),
                UnOp::Not => self.const_truthy(a).map(|b| if b { 0.0 } else { 1.0 }),
                UnOp::BitNot | UnOp::Deref | UnOp::Addr => None,
            },
            Expr::BinOp(op, a, b) => {
                match op {
                    BinOp::LogAnd => {
                        return Some(if self.const_truthy(a)? && self.const_truthy(b)? { 1.0 } else { 0.0 });
                    }
                    BinOp::LogOr => {
                        return Some(if self.const_truthy(a)? || self.const_truthy(b)? { 1.0 } else { 0.0 });
                    }
                    _ => {}
                }
                // Integer semantics first (exact division/modulus);
                // float evaluation only when no integer value exists and
                // a float is involved somewhere in the operands (a cast
                // to int of a float subexpression is int-typed outside).
                if let Some(v) = self.const_eval(e) {
                    return Some(v as f64);
                }
                let (la, lb) = (self.expr_type(a), self.expr_type(b));
                fn has_float(e: &Expr) -> bool {
                    match e {
                        Expr::Float(_) => true,
                        Expr::Cast(_, inner) | Expr::Qual(_, inner) => has_float(inner),
                        Expr::UnaryOp(_, a) => has_float(a),
                        Expr::BinOp(_, a, b) => has_float(a) || has_float(b),
                        Expr::Cond(c, a, b) => has_float(c) || has_float(a) || has_float(b),
                        _ => false,
                    }
                }
                if !is_double_ty(&la) && !is_double_ty(&lb) && !has_float(a) && !has_float(b) {
                    return None;
                }
                let x = self.const_eval_f64(a)?;
                let y = self.const_eval_f64(b)?;
                match op {
                    BinOp::Add => Some(x + y),
                    BinOp::Sub => Some(x - y),
                    BinOp::Mul => Some(x * y),
                    BinOp::Div => Some(x / y),
                    BinOp::Eq => Some((x == y) as i64 as f64),
                    BinOp::Ne => Some((x != y) as i64 as f64),
                    BinOp::Lt => Some((x < y) as i64 as f64),
                    BinOp::Le => Some((x <= y) as i64 as f64),
                    BinOp::Gt => Some((x > y) as i64 as f64),
                    BinOp::Ge => Some((x >= y) as i64 as f64),
                    _ => None,
                }
            }
            Expr::Cond(c, a, b) => {
                if self.const_truthy(c)? { self.const_eval_f64(a) } else { self.const_eval_f64(b) }
            }
            _ => None,
        }
    }

    /// Integer-constant-expression evaluation for contexts that require
    /// an ICE (array bounds, enumerators, `_Alignas`, bit-field widths,
    /// `_Static_assert`, cases, designators): like `const_eval`, but a
    /// floating constant expression of *integer type* (i.e. reached
    /// through a cast, as C requires) converts by truncation. A bare
    /// floating expression is not an ICE and yields None, so truthiness
    /// contexts keep using plain `const_eval`.
    fn eval_const_bit_builtin(&self, callee: &Expr, args: &[Expr]) -> Option<i64> {
        let Expr::Ident(fsym) = callee else { return None; };
        if args.len() != 1 { return None; }
        let name = self.syms[*fsym].name.as_str();
        let wide = match name {
            "__crusty_clz64" | "__crusty_ctz64" | "__crusty_popcnt64" => true,
            "__crusty_clz32" | "__crusty_ctz32" | "__crusty_popcnt32" => false,
            _ => return None,
        };
        let v = self.const_eval_ice(&args[0])?;
        let ans = if name.contains("popcnt") {
            if wide { (v as u64).count_ones() } else { (v as u32).count_ones() }
        } else if name.contains("ctz") {
            if wide { (v as u64).trailing_zeros() } else { (v as u32).trailing_zeros() }
        } else {
            if wide { (v as u64).leading_zeros() } else { (v as u32).leading_zeros() }
        };
        Some(ans as i64)
    }

    pub fn const_eval_ice(&self, e: &Expr) -> Option<i64> {
        if let Some(v) = self.const_eval(e) {
            return Some(v);
        }
        if !is_int_ty(&self.expr_type(e)) {
            return None;
        }
        let f = self.const_eval_f64(e)?;
        if !f.is_finite() {
            return None;
        }
        Some(f as i64)
    }

    pub fn const_eval(&self, e: &Expr) -> Option<i64> {
        match e {
            Expr::Int(v) | Expr::Char(v) => Some(*v),
            Expr::UInt(v) => Some(*v as i64),
            Expr::Ident(sym) => self.syms.get(*sym).and_then(|s| s.const_value),
            Expr::Cast(to, inner) => {
                let rto = self.resolve_ty(self.ty(*to));
                if Self::is_wide_const_ty(&rto) {
                    return self.const_eval_i128(e).map(|v| v as i64);
                }
                let v = self.const_eval(inner)?;
                match &rto {
                    Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32
                    | Type::I64 | Type::U64 | Type::Bool | Type::BitInt(..) => {
                        Some(Self::canon_const(v, &rto))
                    }
                    _ => Some(v),
                }
            }
            Expr::Qual(_, inner) => self.const_eval(inner),
            Expr::StmtExpr { stmts, value } if stmts.iter().all(stmt_is_noop) => self.const_eval(value),
            Expr::Call { callee, args, ret_buf } if ret_buf.is_none() => {
                self.eval_const_bit_builtin(callee, args)
            }
            Expr::BuiltinConstP(a) => {
                if self.eval_builtin_const_p {
                    Some(if self.const_eval_ice(a).is_some() || self.const_eval_f64(a).is_some() { 1 } else { 0 })
                } else {
                    None
                }
            }
            Expr::Sizeof { ty, e } => {
                if let Some(t) = ty {
                    let rt = self.resolve_ty(self.ty(*t));
                    if crate::ast::type_has_vla(&rt) { None }
                    else { Some(if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) } as i64) }
                }
                else if let Some(Expr::Str(s)) = e.as_deref() { Some((s.len() + 1) as i64) }
                else if let Some(inner) = e {
                    let rt = self.resolve_ty(&self.expr_type(inner));
                    if crate::ast::type_has_vla(&rt) { None }
                    else { Some(if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) } as i64) }
                }
                else { None }
            }
            Expr::UnaryOp(op, a) => {
                if Self::is_wide_const_ty(&self.expr_type(a)) {
                    return self.const_eval_i128(e).map(|v| v as i64);
                }
                let v = self.const_eval(a)?;
                let pt = Self::promoted_const_ty(&self.resolve_ty(&self.expr_type(a)));
                match op {
                    UnOp::Neg => Some(Self::canon_const((v as u64).wrapping_neg() as i64, &pt)),
                    UnOp::Plus => Some(Self::canon_const(v, &pt)),
                    UnOp::Not => Some(if v == 0 { 1 } else { 0 }),
                    UnOp::BitNot => Some(Self::canon_const(!(v as u64) as i64, &pt)),
                    UnOp::Deref | UnOp::Addr => None,
                }
            }
            Expr::BinOp(op, a, b) => {
                // short-circuit forms first
                match op {
                    BinOp::LogAnd => {
                        return Some(if self.const_eval(a)? != 0 && self.const_eval(b)? != 0 { 1 } else { 0 });
                    }
                    BinOp::LogOr => {
                        return Some(if self.const_eval(a)? != 0 || self.const_eval(b)? != 0 { 1 } else { 0 });
                    }
                    _ => {}
                }
                // Wide operands (__int128, _BitInt>64): values do not fit
                // i64, so evaluate in i128 and keep the low 64 bits (exact
                // for comparisons and for casts to narrower types).
                if Self::is_wide_const_ty(&self.expr_type(a)) || Self::is_wide_const_ty(&self.expr_type(b)) {
                    return self.const_eval_i128(e).map(|v| v as i64);
                }
                let x = self.const_eval(a)?;
                let y = self.const_eval(b)?;
                // Integer operands: evaluate in the usual-conversion
                // common type (or the promoted left type for shifts) so
                // mixed signedness/width constants fold exactly like
                // runtime code (e.g. `-1 < 1u` is false).
                let la = self.resolve_ty(&self.expr_type(a));
                let lb = self.resolve_ty(&self.expr_type(b));
                let int_ok = |t: &Type| {
                    matches!(
                        t,
                        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::U8 | Type::U16
                            | Type::U32 | Type::U64 | Type::Bool
                    )
                };
                if int_ok(&la) && int_ok(&lb) {
                    match op {
                        BinOp::Shl | BinOp::Shr => {
                            let lc = Self::promoted_const_ty(&la);
                            let cx = Self::canon_const(x, &lc);
                            let cnt = y as u32;
                            let r: i64 = match op {
                                BinOp::Shl => (cx as u64).wrapping_shl(cnt) as i64,
                                _ => {
                                    if Self::const_is_signed_ty(&lc) {
                                        cx.wrapping_shr(cnt)
                                    } else {
                                        ((cx as u64).wrapping_shr(cnt)) as i64
                                    }
                                }
                            };
                            return Some(Self::canon_const(r, &lc));
                        }
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                            let c = Self::common_const_ty(&la, &lb);
                            let cx = Self::canon_const(x, &c);
                            let cy = Self::canon_const(y, &c);
                            let res = if Self::const_is_signed_ty(&c) {
                                match op {
                                    BinOp::Eq => cx == cy,
                                    BinOp::Ne => cx != cy,
                                    BinOp::Lt => cx < cy,
                                    BinOp::Le => cx <= cy,
                                    BinOp::Gt => cx > cy,
                                    _ => cx >= cy,
                                }
                            } else {
                                let (ux, uy) = (cx as u64, cy as u64);
                                match op {
                                    BinOp::Eq => ux == uy,
                                    BinOp::Ne => ux != uy,
                                    BinOp::Lt => ux < uy,
                                    BinOp::Le => ux <= uy,
                                    BinOp::Gt => ux > uy,
                                    _ => ux >= uy,
                                }
                            };
                            return Some(res as i64);
                        }
                        _ => {
                            let c = Self::common_const_ty(&la, &lb);
                            let cx = Self::canon_const(x, &c);
                            let cy = Self::canon_const(y, &c);
                            let r: i64 = match op {
                                BinOp::Add => (cx as u64).wrapping_add(cy as u64) as i64,
                                BinOp::Sub => (cx as u64).wrapping_sub(cy as u64) as i64,
                                BinOp::Mul => (cx as u64).wrapping_mul(cy as u64) as i64,
                                BinOp::Div => {
                                    if Self::const_is_signed_ty(&c) {
                                        if cy == 0 {
                                            return None;
                                        }
                                        cx.wrapping_div(cy)
                                    } else {
                                        if (cy as u64) == 0 {
                                            return None;
                                        }
                                        ((cx as u64) / (cy as u64)) as i64
                                    }
                                }
                                BinOp::Mod => {
                                    if Self::const_is_signed_ty(&c) {
                                        if cy == 0 {
                                            return None;
                                        }
                                        cx.wrapping_rem(cy)
                                    } else {
                                        if (cy as u64) == 0 {
                                            return None;
                                        }
                                        ((cx as u64) % (cy as u64)) as i64
                                    }
                                }
                                BinOp::BitAnd => ((cx as u64) & (cy as u64)) as i64,
                                BinOp::BitOr => ((cx as u64) | (cy as u64)) as i64,
                                BinOp::BitXor => ((cx as u64) ^ (cy as u64)) as i64,
                                _ => unreachable!(),
                            };
                            return Some(Self::canon_const(r, &c));
                        }
                    }
                }
                let v = match op {
                    BinOp::Add => x.wrapping_add(y),
                    BinOp::Sub => x.wrapping_sub(y),
                    BinOp::Mul => x.wrapping_mul(y),
                    BinOp::Div => { if y == 0 { return None; } x.wrapping_div(y) }
                    BinOp::Mod => { if y == 0 { return None; } x.wrapping_rem(y) }
                    BinOp::BitAnd => x & y,
                    BinOp::BitOr => x | y,
                    BinOp::BitXor => x ^ y,
                    BinOp::Shl => x.wrapping_shl(y as u32),
                    BinOp::Shr => x.wrapping_shr(y as u32),
                    BinOp::Eq => (x == y) as i64,
                    BinOp::Ne => (x != y) as i64,
                    BinOp::Lt => (x < y) as i64,
                    BinOp::Le => (x <= y) as i64,
                    BinOp::Gt => (x > y) as i64,
                    BinOp::Ge => (x >= y) as i64,
                    BinOp::LogAnd | BinOp::LogOr => unreachable!(),
                };
                Some(v)
            }
            Expr::Cond(c, a, b) => {
                if self.const_truthy(c)? { self.const_eval(a) } else { self.const_eval(b) }
            }
            _ => None,
        }
    }

    /// Is `e` a constant expression usable to initialize a C23 `constexpr`
    /// object (integer/float literals, constexpr objects, sizeof,
    /// addresses of static-storage objects, arithmetic over constants)?
    fn is_constant_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) | Expr::Float(_) | Expr::Str(_) => true,
            Expr::Ident(sym) => {
                self.constexpr_syms.contains(sym) || self.syms.get(*sym).map(|s| s.const_value.is_some()).unwrap_or(false)
            }
            Expr::Cast(_, a) | Expr::Qual(_, a) => self.is_constant_expr(a),
            Expr::BuiltinConstP(_) => true,
            Expr::Sizeof { ty, e } => {
                if let Some(t) = ty { !crate::ast::type_has_vla(self.ty(*t)) }
                else if let Some(x) = e { !crate::ast::type_has_vla(&self.expr_type(x)) }
                else { true }
            }
            Expr::UnaryOp(op, a) => match op {
                UnOp::Neg | UnOp::Plus | UnOp::Not | UnOp::BitNot => self.is_constant_expr(a),
                UnOp::Addr => self.is_address_constant(a),
                UnOp::Deref => false,
            },
            Expr::BinOp(_, a, b) => self.is_constant_expr(a) && self.is_constant_expr(b),
            Expr::Cond(c, a, b) => {
                self.is_constant_expr(c) && self.is_constant_expr(a) && self.is_constant_expr(b)
            }
            Expr::InitList(entries) => entries.iter().all(|en| self.is_constant_expr(&en.value)),
            _ => false,
        }
    }

    fn is_address_constant(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => self.syms.get(*sym).map(|s| s.is_global).unwrap_or(false),
            Expr::Str(_) => true,
            _ => false,
        }
    }

    fn is_null_const(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(0) | Expr::UInt(0) | Expr::Char(0) => true,
            Expr::Cast(_, a) | Expr::Qual(_, a) => self.is_null_const(a),
            Expr::Ident(sym) => self.syms.get(*sym).and_then(|s| s.const_value) == Some(0),
            _ => false,
        }
    }

    /// Validate a C23 `constexpr` initializer against the declared type:
    /// must be a constant expression; pointer objects (and pointer
    /// elements of aggregates) must be initialized with a null constant.
    fn check_constexpr_init(&self, ty: &Type, e: &Expr) -> Result<(), String> {
        if !self.is_constant_expr(e) {
            return Err("constexpr initializer is not a constant expression".into());
        }
        match ty {
            Type::Ptr(_) => {
                if !self.is_null_const(e) {
                    return Err("'constexpr' pointer initializer is not null".into());
                }
            }
            Type::Array(elem, _) => {
                if let Expr::InitList(entries) = e {
                    for en in entries {
                        self.check_constexpr_init(elem, &en.value)?;
                    }
                }
            }
            Type::Struct { fields: Some(fields), .. } => {
                if let Expr::InitList(entries) = e {
                    let mut idx = 0usize;
                    for en in entries {
                        let fty = match en.designator.first() {
                            Some(DesignatorStep::Field(n)) => fields
                                .iter()
                                .find(|f| &f.name == n)
                                .map(|f| f.ty.clone()),
                            Some(DesignatorStep::Index(j)) => fields.get(*j).map(|f| f.ty.clone()),
                            None => {
                                let t = fields.get(idx).map(|f| f.ty.clone());
                                idx += 1;
                                t
                            }
                        };
                        if let Some(ft) = fty {
                            self.check_constexpr_init(&ft, &en.value)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn check_constexpr_target(&self, e: &Expr, what: &str) -> Result<(), String> {
        if let Expr::Ident(sym) = e {
            if self.constexpr_syms.contains(sym) {
                return Err(format!(
                    "{} of read-only variable '{}'",
                    what,
                    self.syms[*sym].name
                ));
            }
        }
        let q = self.expr_qnode(e);
        if q.quals.is_const {
            if let Expr::Ident(sym) = e {
                return Err(format!(
                    "{} of read-only variable '{}'",
                    what,
                    self.syms[*sym].name
                ));
            }
            return Err(format!("{} of read-only location", what));
        }
        let ty = self.resolve_ty(&self.expr_type(e));
        if crate::ast::has_const_member(&ty) {
            return Err(format!("{} of read-only member in struct", what));
        }
        Ok(())
    }

    /// C23 `auto` deduction: type of the initializer with array/function
    /// decay (top-level qualifiers are not represented in our Type, so
    /// they are dropped naturally, as the standard requires).
    fn deduce_auto_ty(&self, init: &Expr) -> Type {
        match self.expr_type(init) {
            Type::Array(elem, _) | Type::Vla(elem, _) => Type::Ptr(elem),
            t @ Type::Func { .. } => Type::Ptr(std::rc::Rc::new(t)),
            other => other,
        }
    }

    fn skip_parens(&mut self) -> Result<(), String> {
        self.expect_punct("(")?;
        let mut depth = 1;
        while depth > 0 {
            if self.at_end() { return Err("unbalanced parens".into()); }
            if self.is_punct("(") { depth += 1; }
            if self.is_punct(")") { depth -= 1; }
            self.advance();
        }
        Ok(())
    }

    fn parse_static_assert(&mut self) -> Result<(), String> {
        self.advance(); // _Static_assert / static_assert
        self.expect_punct("(")?;
        let cond = self.parse_assign()?;
        // optional message (C99 string; C23 allows omitting); skip to `)`
        while !self.is_punct(")") && !self.at_end() { self.advance(); }
        self.expect_punct(")")?;
        self.expect_punct(";")?;
        match self.const_eval_ice(&cond) {
            Some(v) if v != 0 => Ok(()),
            Some(_) => Err("_Static_assert failed".into()),
            None => Err("_Static_assert expression is not an integer constant".into()),
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.depth -= 1; return Err("statement nesting too deep".into()); }
        let sp = self.tok_spans.get(self.pos).cloned();
        let r = self.parse_stmt_inner();
        self.depth -= 1;
        match (r, sp) {
            (Ok(s), Some(sp)) if sp.line > 0 && !matches!(s, Stmt::Empty | Stmt::Block(_) | Stmt::Loc { .. }) => {
                Ok(Stmt::Seq(vec![
                    Stmt::Loc { line: sp.line as u32, col: sp.col as u32 },
                    s,
                ]))
            }
            (other, _) => other,
        }
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, String> {
        self.consume_pragmas();
        // GNU attributes may prefix a statement (notably the null
        // statement `__attribute__((fallthrough));`), as may C23
        // attribute specifiers (`[[fallthrough]];` before a case label).
        let mut saw_fallthrough = false;
        loop {
            if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                self.advance();
                // scan the parenthesized group, noting `fallthrough`
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("(") { depth += 1; }
                    if self.is_punct(")") {
                        depth -= 1;
                        self.advance();
                        if depth == 0 { break; }
                        continue;
                    }
                    if matches!(self.cur(), Some(Tok::Ident(s)) if s == "fallthrough") {
                        saw_fallthrough = true;
                    }
                    self.advance();
                }
                continue;
            }
            if self.is_punct("[") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "[") {
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("[") { depth += 1; }
                    if self.is_punct("]") {
                        depth -= 1;
                        self.advance();
                        if depth == 0 { break; }
                        continue;
                    }
                    if matches!(self.cur(), Some(Tok::Ident(s)) if s == "fallthrough") {
                        saw_fallthrough = true;
                    }
                    self.advance();
                }
                continue;
            }
            break;
        }
        if saw_fallthrough {
            // GCC: a fallthrough attribute must be on a null statement
            // immediately before a case/default label.
            let ok = if self.is_punct(";") {
                matches!(self.toks.get(self.pos + 1), Some(Tok::Ident(s)) if s == "case" || s == "default")
                    || matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "}")
            } else {
                self.is_kw("case") || self.is_kw("default") || self.is_punct("}")
            };
            if !ok {
                return Err("fallthrough statement out of place".into());
            }
        }
        if self.is_punct("{") { return self.parse_block(); }
        if self.is_punct(";") { self.advance(); return Ok(Stmt::Empty); }
        if self.is_kw("__extension__") { self.advance(); return self.parse_stmt(); }
        if self.at_asm_keyword() {
            let (template, outputs, inputs, clobbers, labels) = self.parse_asm_body_full()?;
            self.expect_punct(";")?;
            if outputs.is_empty() && inputs.is_empty() && clobbers.is_empty() && labels.is_empty() {
                return Ok(Stmt::InlineAsm(template));
            }
            return Ok(Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels });
        }
        // C11 `_Static_assert` / C23 `static_assert` (verified).
        if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
            if self.is_kw("_Static_assert") { self.require_std(3, "_Static_assert")?; }
            self.parse_static_assert()?;
            return Ok(Stmt::Empty);
        }
        if self.is_kw("if") {
            self.advance();
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            let then = Box::new(self.parse_stmt()?);
            let els = if self.is_kw("else") { self.advance(); Some(Box::new(self.parse_stmt()?)) } else { None };
            return Ok(Stmt::If { cond, then, els });
        }
        if self.is_kw("while") {
            self.advance();
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            self.continue_depths.push(d);
            let body = Box::new(self.parse_stmt()?);
            self.break_depths.pop();
            self.continue_depths.pop();
            return Ok(Stmt::While { cond, body });
        }
        if self.is_kw("do") {
            self.advance();
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            self.continue_depths.push(d);
            let body = Box::new(self.parse_stmt()?);
            self.break_depths.pop();
            self.continue_depths.pop();
            self.expect_kw("while")?;
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            self.expect_punct(";")?;
            return Ok(Stmt::DoWhile { body, cond });
        }
        if self.is_kw("for") {
            self.advance();
            self.expect_punct("(")?;
            // C99: declarations in the for-init are scoped to the loop.
            self.scopes.push(HashMap::new());
            self.struct_scopes.push(HashMap::new());
            self.cleanup_scopes.push(Vec::new());
            let init = if self.is_punct(";") {
                self.advance();
                None
            } else {
                Some(Box::new(self.parse_for_init()?))
            };
            let cond = if self.is_punct(";") { None } else { Some(self.parse_expr()?) };
            self.expect_punct(";")?;
            let step = if self.is_punct(")") { None } else { Some(self.parse_expr()?) };
            self.expect_punct(")")?;
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            self.continue_depths.push(d);
            let body = Box::new(self.parse_stmt()?);
            self.break_depths.pop();
            self.continue_depths.pop();
            let for_cleanups = self.cleanup_scopes.pop().unwrap_or_default();
            self.scopes.pop();
            self.struct_scopes.pop();
            if for_cleanups.is_empty() {
                return Ok(Stmt::For { init, cond, step, body });
            }
            let mut seq = vec![Stmt::For { init, cond, step, body }];
            seq.extend(self.emit_cleanup_calls(&for_cleanups));
            return Ok(Stmt::Block(seq));
        }
        if self.is_kw("switch") {
            self.advance();
            self.expect_punct("(")?;
            let tag = self.parse_expr()?;
            self.expect_punct(")")?;
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            let cases = self.parse_switch_body()?;
            self.break_depths.pop();
            return Ok(Stmt::Switch { tag, cases });
        }
        if self.is_kw("case") {
            self.advance();
            let e = self.parse_expr()?;
            if self.is_punct("...") {
                self.advance();
                let hi_e = self.parse_expr()?;
                self.expect_punct(":")?;
                let lo = self.const_eval_ice(&e).ok_or("case range lower bound must be constant")?;
                let hi = self.const_eval_ice(&hi_e).ok_or("case range upper bound must be constant")?;
                if lo > hi { return Ok(Stmt::Empty); }
                if hi - lo > 8192 { return Err("case range too large".into()); }
                let seq = (lo..=hi).map(|v| Stmt::CaseLabel(Some(Expr::Int(v)))).collect();
                return Ok(Stmt::Seq(seq));
            }
            self.expect_punct(":")?;
            return Ok(Stmt::CaseLabel(Some(e)));
        }
        if self.is_kw("default") {
            self.advance();
            self.expect_punct(":")?;
            return Ok(Stmt::CaseLabel(None));
        }
        if self.is_kw("goto") {
            self.advance();
            let raw = self.expect_ident()?;
            let label = self.resolve_label(&raw);
            self.expect_punct(";")?;
            return Ok(Stmt::Goto { label });
        }
        // C label: IDENT ':' stmt
        if matches!(self.cur(), Some(Tok::Ident(_)))
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == ":")
        {
            let raw = self.expect_ident()?;
            let name = self.resolve_label(&raw);
            self.advance(); // ':'
            let body = self.parse_stmt()?;
            return Ok(Stmt::Label { name, body: Box::new(body) });
        }
        if self.is_kw("break") {
            self.advance();
            self.expect_punct(";")?;
            let depth = self.break_depths.last().copied().unwrap_or(self.cleanup_scopes.len());
            let mut cs = Vec::new();
            for scope in self.cleanup_scopes[depth..].iter().rev() {
                cs.extend(self.emit_cleanup_calls(scope));
            }
            if cs.is_empty() { return Ok(Stmt::Break); }
            cs.push(Stmt::Break);
            return Ok(Stmt::Seq(cs));
        }
        if self.is_kw("continue") {
            self.advance();
            self.expect_punct(";")?;
            let depth = self.continue_depths.last().copied().unwrap_or(self.cleanup_scopes.len());
            let mut cs = Vec::new();
            for scope in self.cleanup_scopes[depth..].iter().rev() {
                cs.extend(self.emit_cleanup_calls(scope));
            }
            if cs.is_empty() { return Ok(Stmt::Continue); }
            cs.push(Stmt::Continue);
            return Ok(Stmt::Seq(cs));
        }
        if self.is_kw("return") {
            self.advance();
            let e = if self.is_punct(";") || self.at_end() { None } else { Some(self.parse_expr()?) };
            self.expect_punct(";")?;
            let mut cs = Vec::new();
            for scope in self.cleanup_scopes.iter().rev() {
                cs.extend(self.emit_cleanup_calls(scope));
            }
            if cs.is_empty() {
                return Ok(Stmt::Return(e));
            }
            let mut seq = Vec::new();
            let ret_expr = if let Some(val) = e {
                let rty = self.expr_type(&val);
                if matches!(rty, Type::Void) {
                    seq.push(Stmt::Expr(val));
                    None
                } else {
                    let tmp = self.alloc_local("", rty);
                    seq.push(Stmt::Decl(vec![VarDef { sym: tmp, init: Some(val) }]));
                    Some(Expr::Ident(tmp))
                }
            } else {
                None
            };
            seq.extend(cs);
            seq.push(Stmt::Return(ret_expr));
            return Ok(Stmt::Seq(seq));
        }
        // local declaration?
        if self.peek_decl() {
            return Ok(self.parse_local_decl()?);
        }
        Ok(self.parse_expr_stmt()?)
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.is_kw(kw) { self.advance(); Ok(()) }
        else { Err(format!("expected '{}', found {:?}", kw, self.cur())) }
    }

    fn parse_for_init(&mut self) -> Result<Stmt, String> {
        if self.peek_decl() {
            self.parse_local_decl()
        } else {
            self.parse_expr_stmt()
        }
    }

    fn peek_decl(&mut self) -> bool {
        if self.is_kw("typedef") { return true; }
        let save = self.pos;
        let ok = self.parse_type_spec().is_ok();
        self.pos = save;
        ok
    }

    /// Parse an initializer: either `{...}` or a single assignment-expression.
    fn parse_initializer(&mut self) -> Result<Expr, String> {
        if !self.is_punct("{") {
            return self.parse_assign();
        }
        self.advance();
        let mut entries: Vec<InitEntry> = vec![];
        loop {
            if self.is_punct("}") {
                self.advance();
                break;
            }
            let mut designator: Vec<DesignatorStep> = vec![];
            let mut range_bounds: Option<(usize, usize)> = None;
            loop {
                if self.is_punct(".") {
                    self.advance();
                    let name = self.expect_ident()?;
                    designator.push(DesignatorStep::Field(name));
                } else if self.is_punct("[") {
                    self.advance();
                    let e = self.parse_cond()?;
                    if self.is_punct("...") {
                        self.advance();
                        let hi_e = self.parse_cond()?;
                        self.expect_punct("]")?;
                        let lo = self.const_eval_ice(&e)
                            .ok_or_else(|| "array designator must be constant".to_string())?;
                        let hi = self.const_eval_ice(&hi_e)
                            .ok_or_else(|| "array designator must be constant".to_string())?;
                        range_bounds = Some((lo.max(0) as usize, hi.max(0) as usize));
                        designator.push(DesignatorStep::Index(lo.max(0) as usize));
                    } else {
                        self.expect_punct("]")?;
                        let idx = self.const_eval_ice(&e)
                            .ok_or_else(|| "array designator must be constant".to_string())?;
                        designator.push(DesignatorStep::Index(idx.max(0) as usize));
                    }
                } else {
                    break;
                }
            }
            if !designator.is_empty() {
                self.expect_punct("=")?;
            }
            let value = self.parse_initializer()?;
            if let Some((lo, hi)) = range_bounds {
                if lo <= hi && hi - lo <= 8192 {
                    for idx in lo..=hi {
                        let mut d = designator.clone();
                        if let Some(DesignatorStep::Index(slot)) = d.last_mut() {
                            *slot = idx;
                        }
                        entries.push(InitEntry { designator: d, value: value.clone() });
                    }
                }
            } else {
                entries.push(InitEntry { designator, value });
            }
            if self.is_punct(",") {
                self.advance();
                continue;
            }
            self.expect_punct("}")?;
            break;
        }
        Ok(Expr::InitList(entries))
    }

    fn parse_local_decl(&mut self) -> Result<Stmt, String> {
        if self.is_kw("typedef") {
            self.advance();
            let (base, base_q) = self.parse_type_spec_q()?;
            let spec_align = self.pending_align;
            if self.last_auto {
                return Err("'auto' cannot be used in a typedef".into());
            }
            if self.last_constexpr {
                return Err("'constexpr' cannot be used in a typedef".into());
            }
            let mut td_vla = vec![];
            loop {
                let (name, ty, q, d_attrs) = self.parse_declarator_q(base.clone(), base_q.clone())?;
                for (dsym, expr) in self.pending_vla.drain(..) {
                    td_vla.push(VarDef { sym: dsym, init: Some(expr) });
                }
                let name = name.ok_or("typedef without name")?;
                let id = self.define(&name, ty, false);
            self.syms[id].is_typedef = true;
            self.syms[id].qnode = q;
            self.syms[id].align = match (spec_align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if d_attrs.transparent_union || self.last_attrs.transparent_union {
                if let Type::Struct { name: un, fields, is_union: true, align, packed } = self.ty(self.syms[id].ty).clone() {
                    let eff_name = if un.is_none() {
                        self.static_counter += 1;
                        let n = format!("__anon_tu_{}", self.static_counter);
                        let new_tid = self.intern_ty(Type::Struct { name: Some(n.clone()), fields, is_union: true, align, packed });
                        self.syms[id].ty = new_tid;
                        n
                    } else {
                        un.unwrap()
                    };
                    self.transparent_unions.insert(eff_name);
                }
            }
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(";")?;
            if td_vla.is_empty() { return Ok(Stmt::Empty); }
            return Ok(Stmt::Decl(td_vla));
        }
        let (base, base_q) = self.parse_type_spec_q()?;
        let is_extern = self.last_extern;
        let is_static = self.last_static;
        let is_tls = self.last_tls;
        if is_tls && !is_static && !is_extern {
            // C11: a block-scope _Thread_local object needs static/extern.
            return Err("function-scope variable implicitly auto and declared '_Thread_local'".into());
        }
        let is_constexpr = self.last_constexpr;
        let is_auto = self.last_auto;
        let align = self.pending_align;
        let spec_asm_name = self.last_asm_name.clone();
        let spec_cleanup = self.last_attrs.cleanup.clone();
        let mut vars = vec![];
        let mut extra_stmts = vec![];
        loop {
            let decl_start = self.pos;
            let (name, ty, mut q, d_attrs) = if is_auto {
                // C23: `auto` requires a plain identifier declarator.
                let _ = self.parse_gnu_attrs()?;
                if self.is_punct("*") || self.is_punct("(") || self.is_punct("[") {
                    return Err("'auto' requires a plain identifier as declarator".into());
                }
                if !matches!(self.cur(), Some(Tok::Ident(_))) {
                    return Err("'auto' requires a plain identifier as declarator".into());
                }
                let name = self.expect_ident()?;
                let d_attrs = self.parse_gnu_attrs()?;
                (Some(name), Type::Void, QNode::from_quals(base_q.quals), d_attrs)
            } else {
                self.parse_declarator_q(base.clone(), base_q.clone())?
            };
            if is_auto && !self.is_punct("=") {
                return Err("'auto' requires an initialized declaration".into());
            }
            let eff_align = match (align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let asm_name = d_attrs.asm_name.or_else(|| spec_asm_name.clone());
            let vla_dims = std::mem::take(&mut self.pending_vla);
            let is_vla_arr = crate::ast::type_has_vla(&ty);
            let is_func_decl = matches!(ty, Type::Func { .. });
            if is_extern || is_func_decl {
                if is_extern && self.is_punct("=") {
                    return Err("extern block-scope declaration cannot have an initializer".into());
                }
                if is_func_decl && self.is_punct("{") {
                    if let (Some(fname), Type::Func { ret, .. }) = (&name, &ty) {
                        self.static_counter += 1;
                        let mangled = format!("__nested_{}_{}", self.static_counter, fname);
                        let nsym = self.define(fname, ty.clone(), true);
                        self.syms[nsym].is_func = true;
                        self.syms[nsym].defined = true;
                        self.syms[nsym].asm_name = Some(mangled.clone());
                        let saved_frame = self.frame_size;
                        let saved_cur = std::mem::replace(&mut self.cur_func, mangled.clone());
                        let saved_cs = std::mem::take(&mut self.cleanup_scopes);
                        let saved_bd = std::mem::take(&mut self.break_depths);
                        let saved_cd = std::mem::take(&mut self.continue_depths);
                        let saved_ll = std::mem::take(&mut self.local_label_scopes);
                        let body_pos = self.pos;
                        let mut p_open = decl_start;
                        while p_open < body_pos && !matches!(self.toks.get(p_open), Some(Tok::Punct(p)) if p == "(") {
                            p_open += 1;
                        }
                        self.frame_size = 0;
                        self.scopes.push(HashMap::new());
                        self.def_params.clear();
                        self.pos = decl_start;
                        self.collect_params_at = Some(p_open);
                        let _ = self.parse_declarator_q(base.clone(), base_q.clone())?;
                        self.collect_params_at = None;
                        self.pos = body_pos;
                        let nparams: Vec<SymId> = self.def_params.iter().cloned()
                            .filter(|p| !matches!(self.sym_ty(*p), Type::Void))
                            .collect();
                        let sret = if self.struct_return_mem(ret) {
                            Some(self.alloc_local("", Type::Ptr(ret.clone())))
                        } else { None };
                        let nbody = match self.parse_block()? {
                            Stmt::Block(v) => v,
                            other => vec![other],
                        };
                        let ret_id = self.intern_ty((**ret).clone());
                        self.funcs.push(FuncDef {
                            name: mangled,
                            sym: nsym,
                            ret: ret_id,
                            params: nparams,
                            body: nbody,
                            frame_size: self.frame_size,
                            sret,
                            va_area: None,
                            is_static: true,
                            constructor: None,
                            destructor: None,
                            always_inline: d_attrs.always_inline,
                            is_inline: false,
                            noinline: d_attrs.noinline,
                            line: self.tok_spans.get(self.pos).map(|s| s.line as u32).unwrap_or(1),
                        });
                        self.scopes.pop();
                        self.frame_size = saved_frame;
                        self.cur_func = saved_cur;
                        self.cleanup_scopes = saved_cs;
                        self.break_depths = saved_bd;
                        self.continue_depths = saved_cd;
                        self.local_label_scopes = saved_ll;
                        return Ok(Stmt::Empty);
                    }
                }
                if let Some(n) = &name {
                    let prior = self.scopes.first().and_then(|m| m.get(n)).copied();
                    let final_ty = match (&ty, prior) {
                        (Type::Array(_, None), Some(pid)) if matches!(self.sym_ty(pid), Type::Array(_, Some(_))) => {
                            self.sym_ty(pid).clone()
                        }
                        _ => ty.clone(),
                    };
                    let sym = self.define(n, final_ty, true);
                    self.syms[sym].is_func = is_func_decl || prior.map_or(false, |pid| self.syms[pid].is_func);
                    self.syms[sym].tls = is_tls || prior.map_or(false, |pid| self.syms[pid].tls);
                    self.syms[sym].align = eff_align;
                    self.syms[sym].qnode = q;
                    self.syms[sym].asm_name = asm_name.or_else(|| prior.and_then(|pid| self.syms[pid].asm_name.clone()));
                }
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            if name.is_none() && vla_dims.is_empty() {
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            let mut init = None;
            let mut ty = ty;
            // Make the name visible inside its own initializer (C scope rule).
            let pre_sym = if !is_vla_arr {
                name.as_ref().map(|n| {
                    let sym = self.define(n, ty.clone(), is_static);
                    if is_static {
                        self.static_counter += 1;
                        self.syms[sym].name = format!(
                            "__crusty_static_{}_{}", self.static_counter, sanitize(&self.cur_func)
                        );
                        self.syms[sym].defined = true;
                        self.syms[sym].tls = is_tls;
                        self.syms[sym].align = eff_align;
                    }
                    sym
                })
            } else {
                None
            };
            if self.is_punct("=") {
                self.advance();
                let i = self.parse_initializer()?;
                if is_auto {
                    if matches!(i, Expr::InitList(_)) {
                        return Err("'auto' cannot deduce a type from a braced initializer list".into());
                    }
                    ty = self.deduce_auto_ty(&i);
                    if self.is_punct(",") {
                        return Err("'auto' may only be used with a single declarator".into());
                    }
                } else {
                    ty = self.complete_array(ty, &i);
                }
                init = Some(i);
            }
            let cexpr_val = if is_constexpr {
                if matches!(ty, Type::Func { .. }) {
                    return Err("'constexpr' cannot be used on a function declaration".into());
                }
                let Some(init_ref) = &init else {
                    return Err("'constexpr' requires an initialized declaration".into());
                };
                self.check_constexpr_init(&ty, init_ref)?;
                self.const_eval_ice(init_ref)
            } else {
                None
            };
            for (dsym, dexpr) in vla_dims {
                vars.push(VarDef { sym: dsym, init: Some(dexpr) });
            }
            if is_vla_arr {
                let sym = self.alloc_local(name.as_deref().unwrap_or(""), ty.clone());
                self.syms[sym].is_vla = true;
                self.syms[sym].qnode = q;
                self.syms[sym].align = eff_align;
                let size_expr = self.type_size_expr(&ty);
                if !vars.is_empty() {
                    extra_stmts.push(Stmt::Decl(std::mem::take(&mut vars)));
                }
                extra_stmts.push(Stmt::Vla { sym, size: size_expr, elem_size: 1 });
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            if is_static {
                // Static locals live in `.data`, not in the stack frame.
                let sym = pre_sym.unwrap_or_else(|| {
                    let s = self.define(name.as_deref().unwrap_or(""), ty.clone(), true);
                    self.static_counter += 1;
                    self.syms[s].name = format!(
                        "__crusty_static_{}_{}", self.static_counter, sanitize(&self.cur_func)
                    );
                    s
                });
                self.syms[sym].ty = self.intern_ty(ty.clone());
                if is_constexpr {
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = cexpr_val { self.syms[sym].const_value = Some(v); }
                    q.quals.is_const = true;
                }
                self.syms[sym].defined = true;
                self.syms[sym].tls = is_tls;
                self.syms[sym].align = eff_align;
                self.syms[sym].qnode = q;
                self.globals.push(GlobalVar { sym, init, is_static: true, tls: is_tls });
            } else {
                let sym = match pre_sym {
                    Some(sym) => { self.place_local(sym, ty, eff_align); sym }
                    None => self.alloc_local_aligned(name.as_deref().unwrap_or(""), ty, eff_align),
                };
                self.syms[sym].asm_name = asm_name;
                if is_constexpr {
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = cexpr_val { self.syms[sym].const_value = Some(v); }
                    q.quals.is_const = true;
                }
                self.syms[sym].qnode = q;
                if let Some(cfn) = d_attrs.cleanup.or_else(|| spec_cleanup.clone()) {
                    let fsym = self.lookup(&cfn)
                        .ok_or_else(|| format!("cleanup function '{}' not declared", cfn))?;
                    if let Some(top) = self.cleanup_scopes.last_mut() {
                        top.push((sym, fsym));
                    }
                }
                vars.push(VarDef { sym, init });
            }
            if self.is_punct(",") { self.advance(); continue; }
            break;
        }
        self.expect_punct(";")?;
        if extra_stmts.is_empty() {
            Ok(Stmt::Decl(vars))
        } else {
            if !vars.is_empty() {
                extra_stmts.push(Stmt::Decl(vars));
            }
            Ok(Stmt::Seq(extra_stmts))
        }
    }

    fn parse_expr_stmt(&mut self) -> Result<Stmt, String> {
        let e = self.parse_expr()?;
        self.expect_punct(";")?;
        Ok(Stmt::Expr(e))
    }

    fn parse_switch_body(&mut self) -> Result<Vec<CaseDef>, String> {
        self.expect_punct("{")?;
        let mut cases = vec![];
        let mut cur_exprs: Option<Vec<Expr>> = None;
        let mut cur_stmts: Vec<Stmt> = vec![];
        fn stmt_has_case_label(s: &Stmt) -> bool {
            match s {
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_case_label),
                Stmt::If { then, els, .. } => {
                    stmt_has_case_label(then) || els.as_ref().map_or(false, |e| stmt_has_case_label(e))
                }
                Stmt::CaseLabel(_) => true,
                _ => false,
            }
        }
        fn flatten_block_labels(p: &mut Parser, s: Stmt, out: &mut Vec<Stmt>) {
            match s {
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    for x in v { flatten_block_labels(p, x, out); }
                }
                Stmt::If { cond, then, els } if stmt_has_case_label(&then) || els.as_ref().map_or(false, |e| stmt_has_case_label(e)) => {
                    p.static_counter += 1;
                    let skip_lbl = format!("__sw_if_skip_{}", p.static_counter);
                    out.push(Stmt::If {
                        cond: Expr::UnaryOp(UnOp::Not, Box::new(cond)),
                        then: Box::new(Stmt::Goto { label: skip_lbl.clone() }),
                        els: None,
                    });
                    flatten_block_labels(p, *then, out);
                    if let Some(e) = els {
                        p.static_counter += 1;
                        let end_lbl = format!("__sw_if_end_{}", p.static_counter);
                        out.push(Stmt::Goto { label: end_lbl.clone() });
                        out.push(Stmt::Label { name: skip_lbl, body: Box::new(Stmt::Block(vec![])) });
                        flatten_block_labels(p, *e, out);
                        out.push(Stmt::Label { name: end_lbl, body: Box::new(Stmt::Block(vec![])) });
                    } else {
                        out.push(Stmt::Label { name: skip_lbl, body: Box::new(Stmt::Block(vec![])) });
                    }
                }
                other => out.push(other),
            }
        }
        loop {
            if self.is_punct("}") || self.at_end() { break; }
            if self.is_kw("case") {
                self.advance();
                let e = self.parse_expr()?;
                let range_hi = if self.is_punct("...") {
                    self.advance();
                    Some(self.parse_expr()?)
                } else { None };
                self.expect_punct(":")?;
                if !cur_stmts.is_empty() {
                    let is_def = matches!(&cur_exprs, Some(v) if v.is_empty()); cases.push(CaseDef { exprs: cur_exprs.take().unwrap_or_default(), is_default: is_def, body: Stmt::Block(std::mem::take(&mut cur_stmts)) });
                }
                if let Some(hi_e) = range_hi {
                    let lo = self.const_eval_ice(&e).ok_or("case range lower bound must be constant")?;
                    let hi = self.const_eval_ice(&hi_e).ok_or("case range upper bound must be constant")?;
                    let v = cur_exprs.get_or_insert_with(Vec::new);
                    if lo <= hi && hi - lo <= 8192 {
                        for val in lo..=hi { v.push(Expr::Int(val)); }
                    }
                } else {
                    match &mut cur_exprs {
                        Some(v) => v.push(e),
                        None => cur_exprs = Some(vec![e]),
                    }
                }
            } else if self.is_kw("default") {
                self.advance();
                self.expect_punct(":")?;
                if !cur_stmts.is_empty() {
                    let is_def = matches!(&cur_exprs, Some(v) if v.is_empty()); cases.push(CaseDef { exprs: cur_exprs.take().unwrap_or_default(), is_default: is_def, body: Stmt::Block(std::mem::take(&mut cur_stmts)) });
                }
                cur_exprs = Some(vec![]);
            } else {
                let stmt = self.parse_stmt()?;
                if stmt_has_case_label(&stmt) {
                    let mut flat = vec![];
                    flatten_block_labels(self, stmt, &mut flat);
                    for s in flat {
                        match s {
                            Stmt::CaseLabel(Some(e)) => {
                                if !cur_stmts.is_empty() {
                                    let is_def = matches!(&cur_exprs, Some(v) if v.is_empty());
                                    cases.push(CaseDef { exprs: cur_exprs.take().unwrap_or_default(), is_default: is_def, body: Stmt::Block(std::mem::take(&mut cur_stmts)) });
                                }
                                match &mut cur_exprs {
                                    Some(v) => v.push(e),
                                    None => cur_exprs = Some(vec![e]),
                                }
                            }
                            Stmt::CaseLabel(None) => {
                                if !cur_stmts.is_empty() {
                                    let is_def = matches!(&cur_exprs, Some(v) if v.is_empty());
                                    cases.push(CaseDef { exprs: cur_exprs.take().unwrap_or_default(), is_default: is_def, body: Stmt::Block(std::mem::take(&mut cur_stmts)) });
                                }
                                cur_exprs = Some(vec![]);
                            }
                            other => cur_stmts.push(other),
                        }
                    }
                } else {
                    cur_stmts.push(stmt);
                }
            }
        }
        self.expect_punct("}")?;
        if cur_exprs.is_some() || !cur_stmts.is_empty() {
            let is_def = matches!(&cur_exprs, Some(v) if v.is_empty()); cases.push(CaseDef { exprs: cur_exprs.unwrap_or_default(), is_default: is_def, body: Stmt::Block(cur_stmts) });
        }
        Ok(cases)
    }

    // ---------- expressions ----------
    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.depth -= 1; return Err("expression nesting too deep".into()); }
        let r = self.parse_expr_inner();
        self.depth -= 1;
        r
    }

    fn parse_expr_inner(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_assign()?;
        while self.is_punct(",") {
            self.advance();
            let rhs = self.parse_assign()?;
            e = match e {
                Expr::Comma(mut v) => { v.push(rhs); Expr::Comma(v) }
                other => Expr::Comma(vec![other, rhs]),
            };
        }
        Ok(e)
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.depth -= 1; return Err("expression nesting too deep".into()); }
        let r = self.parse_assign_inner();
        self.depth -= 1;
        r
    }

    fn parse_assign_inner(&mut self) -> Result<Expr, String> {
        let l = self.parse_cond()?;
        let ops = ["=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>="];
        if let Some(op) = ops.iter().find(|op| self.is_punct(op)) {
            self.advance();
            self.check_constexpr_target(&l, "assignment")?;
            let r = self.parse_assign()?;
            // Vector compound assignment: `v += w` -> `v = v + w`.
            if *op != "=" && matches!(self.expr_type(&l), Type::Vector(..)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => return Err(format!("operator {} is not defined for vector operands", op)),
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.vec_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Wide integer compound assignment (`__int128`, `_BitInt>64`):
            // `w -= 7` -> `w = w - 7` so codegen sees a plain wide binop.
            if *op != "=" && crate::codegen::is_wide_type(&self.expr_type(&l)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    "%=" => BinOp::Mod,
                    "&=" => BinOp::BitAnd,
                    "|=" => BinOp::BitOr,
                    "^=" => BinOp::BitXor,
                    "<<=" => BinOp::Shl,
                    ">>=" => BinOp::Shr,
                    _ => return Err(format!("operator {} is not defined for wide integer operands", op)),
                };
                return Ok(Expr::Assign(
                    AssignOp::Set,
                    Box::new(l.clone()),
                    Box::new(Expr::BinOp(bop, Box::new(l), Box::new(r))),
                ));
            }
            // Decimal compound assignment: `d += w` -> `d = d + w`.
            if *op != "=" && crate::ast::decimal_width(&self.expr_type(&l)).is_some() {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => return Err(format!("operator {} is not defined for decimal operands", op)),
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.dec_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Complex compound assignment: rewrite `z += w` as
            // `z = z + w` through the complex binop desugaring.
            if *op != "=" && matches!(self.expr_type(&l), Type::Complex(_)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => return Err(format!("operator {} is not defined for _Complex operands", op)),
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.cx_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Atomic compound assignment via an atomic fetch-op:
            // the fetch itself performs the update atomically.
            if *op != "=" {
                if let Type::Atomic(inner) = self.expr_type(&l) {
                    let (kind, bop) = match *op {
                        "+=" => (AtomicKind::FetchAdd, BinOp::Add),
                        "-=" => (AtomicKind::FetchSub, BinOp::Sub),
                        "&=" => (AtomicKind::FetchAnd, BinOp::BitAnd),
                        "|=" => (AtomicKind::FetchOr, BinOp::BitOr),
                        "^=" => (AtomicKind::FetchXor, BinOp::BitXor),
                        _ => (AtomicKind::Load, BinOp::Add),
                    };
                    if !matches!(kind, AtomicKind::Load) {
                        let tr = self.alloc_local("", self.expr_type(&r));
                        let told = self.alloc_local("", inner.as_ref().clone());
                        let stmts = vec![
                            Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tr)), Box::new(r))),
                            Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(told)),
                                Box::new(Expr::AtomicOp {
                                    kind,
                                    ptr: Box::new(Expr::UnaryOp(UnOp::Addr, Box::new(l.clone()))),
                                    val: Some(Box::new(Expr::Ident(tr))),
                                    expected: None,
                                }))),
                        ];
                        return Ok(Expr::StmtExpr {
                            stmts,
                            value: Box::new(Expr::BinOp(bop, Box::new(Expr::Ident(told)), Box::new(Expr::Ident(tr)))),
                        });
                    }
                }
            }
            let aop = match *op {
                "=" => AssignOp::Set,
                "+=" => AssignOp::Add,
                "-=" => AssignOp::Sub,
                "*=" => AssignOp::Mul,
                "/=" => AssignOp::Div,
                "%=" => AssignOp::Mod,
                "&=" => AssignOp::BitAnd,
                "|=" => AssignOp::BitOr,
                "^=" => AssignOp::BitXor,
                "<<=" => AssignOp::Shl,
                _ => AssignOp::Shr,
            };
            return Ok(Expr::Assign(aop, Box::new(l), Box::new(r)));
        }
        Ok(l)
    }

    fn parse_cond(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.depth -= 1; return Err("expression nesting too deep".into()); }
        let r = self.parse_cond_inner();
        self.depth -= 1;
        r
    }

    fn parse_cond_inner(&mut self) -> Result<Expr, String> {
        let cond = self.parse_binary(0)?;
        if self.is_punct("?") {
            self.advance();
            if self.is_punct(":") {
                self.advance();
                let els = self.parse_cond()?;
                let cty = self.expr_type(&cond);
                let tmp = self.alloc_local("", cty);
                return Ok(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef { sym: tmp, init: Some(cond) }])],
                    value: Box::new(Expr::Cond(
                        Box::new(Expr::Ident(tmp)),
                        Box::new(Expr::Ident(tmp)),
                        Box::new(els),
                    )),
                });
            }
            let then = self.parse_expr()?;
            self.expect_punct(":")?;
            let els = self.parse_cond()?;
            return Ok(Expr::Cond(Box::new(cond), Box::new(then), Box::new(els)));
        }
        Ok(cond)
    }

    fn cur_binary_op(&self) -> Option<(BinOp, u8)> {
        let s = match self.cur() { Some(Tok::Punct(p)) => p.clone(), _ => return None };
        Some(match s.as_str() {
            "||" => (BinOp::LogOr, 2),
            "&&" => (BinOp::LogAnd, 3),
            "|" => (BinOp::BitOr, 4),
            "^" => (BinOp::BitXor, 5),
            "&" => (BinOp::BitAnd, 6),
            "==" => (BinOp::Eq, 7),
            "!=" => (BinOp::Ne, 7),
            "<" => (BinOp::Lt, 8),
            "<=" => (BinOp::Le, 8),
            ">" => (BinOp::Gt, 8),
            ">=" => (BinOp::Ge, 8),
            "<<" => (BinOp::Shl, 9),
            ">>" => (BinOp::Shr, 9),
            "+" => (BinOp::Add, 10),
            "-" => (BinOp::Sub, 10),
            "*" => (BinOp::Mul, 11),
            "/" => (BinOp::Div, 11),
            "%" => (BinOp::Mod, 11),
            _ => return None,
        })
    }

    /// Materialize a complex operand into a fresh temp variable;
    /// returns the temp sym and the assignment statement.
    fn cx_materialize(&mut self, e: Expr, elem: &Type) -> (SymId, Stmt) {
        self.cx_materialize_ty(e, Type::Complex(Rc::new(elem.clone())))
    }

    /// Does evaluating `e` leave stack temps behind (complex/wide/F80
    /// subexpressions)? Such call arguments are materialized into named
    /// temps so outgoing argument slots stay contiguous.
    fn expr_contains_leaky(&self, e: &Expr) -> bool {
        let t = self.expr_type(e);
        if matches!(t, Type::Complex(_) | Type::F80) || crate::codegen::is_wide_type(&t) {
            return true;
        }
        match e {
            Expr::BinOp(_, l, r) => self.expr_contains_leaky(l) || self.expr_contains_leaky(r),
            Expr::UnaryOp(_, a) | Expr::Cast(_, a) => self.expr_contains_leaky(a),
            Expr::IncDec { e: a, .. } => self.expr_contains_leaky(a),
            Expr::Cond(a, b, c) => self.expr_contains_leaky(a) || self.expr_contains_leaky(b) || self.expr_contains_leaky(c),
            Expr::Comma(v) => v.iter().any(|x| self.expr_contains_leaky(x)),
            Expr::Assign(_, l, r) => self.expr_contains_leaky(l) || self.expr_contains_leaky(r),
            Expr::Index(a, b) => self.expr_contains_leaky(a) || self.expr_contains_leaky(b),
            Expr::Field(a, _) | Expr::PtrField(a, _) => self.expr_contains_leaky(a),
            Expr::Call { callee, args, .. } => {
                self.expr_contains_leaky(callee) || args.iter().any(|a| self.expr_contains_leaky(a))
            }
            Expr::StmtExpr { value, .. } => self.expr_contains_leaky(value),
            Expr::ComplexPart { e: a, .. } => self.expr_contains_leaky(a),
            _ => false,
        }
    }

    fn cx_materialize_ty(&mut self, e: Expr, ty: Type) -> (SymId, Stmt) {
        let t = self.alloc_local("", ty);
        let stmt = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)), Box::new(e)));
        (t, stmt)
    }

    fn cx_part_ident(sym: SymId, imag: bool) -> Expr {
        Expr::ComplexPart { imag, e: Box::new(Expr::Ident(sym)) }
    }

    /// `__real__ e` / `__imag__ e`, materializing non-variable operands
    /// once (their parts are then pure loads).
    fn cx_part_expr(&mut self, imag: bool, e: Expr) -> Expr {
        if matches!(e, Expr::Ident(_)) {
            return Expr::ComplexPart { imag, e: Box::new(e) };
        }
        let elem = match self.expr_type(&e) {
            Type::Complex(el) => el.as_ref().clone(),
            _ => Type::F64,
        };
        let (t, stmt) = self.cx_materialize(e, &elem);
        Expr::StmtExpr {
            stmts: vec![stmt],
            value: Box::new(Self::cx_part_ident(t, imag)),
        }
    }

    fn cx_desugar_neg(&mut self, e: Expr) -> Result<Expr, String> {
        self.cx_desugar_sign(e, true, true)
    }

    /// Materialize a complex operand and rebuild it with optional part
    /// negations: `-z` = (-re, -im), `~z` = (re, -im) (GCC's complex
    /// `~` is the conjugate).
    fn cx_desugar_sign(&mut self, e: Expr, neg_re: bool, neg_im: bool) -> Result<Expr, String> {
        let elem = match self.expr_type(&e) {
            Type::Complex(el) => el.as_ref().clone(),
            _ => Type::F64,
        };
        let (t, stmt) = self.cx_materialize(e, &elem);
        let part = |imag: bool, neg: bool| {
            let p = Self::cx_part_ident(t, imag);
            if neg { Expr::UnaryOp(UnOp::Neg, Box::new(p)) } else { p }
        };
        let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
        Ok(Expr::StmtExpr {
            stmts: vec![stmt],
            value: Box::new(Expr::ComplexLit {
                ty: cx_tid,
                re: Box::new(part(false, neg_re)),
                im: Box::new(part(true, neg_im)),
            }),
        })
    }

    /// Declare (or reuse) a BID helper function symbol for `_Decimal*`.
    fn dec_libcall(&mut self, name: &str, ret: Type, params: Vec<Type>) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        self.define(name, Type::Func {
            ret: Rc::new(ret),
            params: params.into_iter().map(Rc::new).collect(),
            varargs: false,
        }, false)
    }

    /// Desugar decimal arithmetic/comparison into a self-contained BID call
    /// over materialized operands converted to the result width.
    fn dec_desugar_binop(&mut self, op: BinOp, l: Expr, r: Expr, lt: &Type, rt: &Type) -> Result<Expr, String> {
        self.uses_decimal = true;
        let width = crate::ast::decimal_width(lt).unwrap_or(0)
            .max(crate::ast::decimal_width(rt).unwrap_or(0));
        let (res_ty, code) = match width {
            128 => (Type::Decimal128, "td"),
            64 => (Type::Decimal64, "dd"),
            _ => (Type::Decimal32, "sd"),
        };
        let (tl, sl) = self.cx_materialize_ty(l, res_ty.clone());
        let (tr, sr) = self.cx_materialize_ty(r, res_ty.clone());
        let mut stmts = vec![sl, sr];
        let call = |p: &mut Self, name: String, ret: Type| Expr::Call {
            callee: Box::new(Expr::Ident(p.dec_libcall(&name, ret, vec![res_ty.clone(), res_ty.clone()]))),
            args: vec![Expr::Ident(tl), Expr::Ident(tr)],
            ret_buf: None,
        };
        let value = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let opn = match op {
                    BinOp::Add => "add",
                    BinOp::Sub => "sub",
                    BinOp::Mul => "mul",
                    _ => "div",
                };
                let tres = self.alloc_local("", res_ty.clone());
                let c = call(self, format!("__crusty_bid_{}{}3", opn, code), res_ty.clone());
                stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tres)), Box::new(c))));
                Expr::Ident(tres)
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // BID compare helpers return -1/0/1 (three-way),
                // not a boolean: map through a comparison with 0.
                let opn = match op {
                    BinOp::Eq => "eq",
                    BinOp::Ne => "ne",
                    BinOp::Lt => "lt",
                    BinOp::Le => "le",
                    BinOp::Gt => "gt",
                    _ => "ge",
                };
                let c = call(self, format!("__crusty_bid_{}{}2", opn, code), Type::I32);
                Expr::BinOp(op, Box::new(c), Box::new(Expr::Int(0)))
            }
            _ => return Err(format!("invalid operands to binary {:?} (decimal float)", op)),
        };
        Ok(Expr::StmtExpr { stmts, value: Box::new(value) })
    }

    /// Desugar a vector binary operation elementwise over materialized
    /// operands (scalar operands broadcast). Float comparisons go
    /// through the SSE compare intrinsics.
    fn vec_desugar_binop(&mut self, op: BinOp, l: Expr, r: Expr, lt: &Type, rt: &Type) -> Result<Expr, String> {
        let vec_parts = |t: &Type| -> Option<(Type, usize)> {
            match t {
                Type::Vector(e, n) => Some(((**e).clone(), *n)),
                Type::Atomic(inner) => match inner.as_ref() {
                    Type::Vector(e, n) => Some(((**e).clone(), *n)),
                    _ => None,
                },
                _ => None,
            }
        };
        let (le, _ln) = vec_parts(lt).unwrap_or((Type::Void, 0));
        let (re_, _rn) = vec_parts(rt).unwrap_or((Type::Void, 0));
        let lvec = vec_parts(lt);
        let rvec = vec_parts(rt);
        // Result element type via a fake scalar binop (usual conversions).
        let res_elem = if matches!(op, BinOp::Shl | BinOp::Shr) {
            if lvec.is_none() {
                return Err("vector shift requires a vector left operand".into());
            }
            le.clone()
        } else {
            let le2 = self.intern_ty(if lvec.is_some() { le.clone() } else { lt.clone() });
            let re2 = self.intern_ty(if rvec.is_some() { re_.clone() } else { rt.clone() });
            let fake = Expr::BinOp(
                BinOp::Add,
                Box::new(Expr::Cast(le2, Box::new(Expr::Int(0)))),
                Box::new(Expr::Cast(re2, Box::new(Expr::Int(0)))),
            );
            self.expr_type(&fake)
        };
        let is_cmp = matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        if is_cmp && matches!(res_elem, Type::F32 | Type::F64) && type_size(lt) == 16 && type_size(rt) == 16 {
            // Route through the SSE compare intrinsics (correct masks).
            let (nm, vt) = if matches!(res_elem, Type::F32) {
                let m = match op {
                    BinOp::Eq => "_mm_cmpeq_ps",
                    BinOp::Ne => "_mm_cmpneq_ps",
                    BinOp::Lt => "_mm_cmplt_ps",
                    BinOp::Le => "_mm_cmple_ps",
                    BinOp::Gt => "_mm_cmpgt_ps",
                    _ => "_mm_cmpge_ps",
                };
                (m, Type::Vector(Rc::new(Type::F32), 4))
            } else {
                let m = match op {
                    BinOp::Eq => "_mm_cmpeq_pd",
                    BinOp::Ne => "_mm_cmpneq_pd",
                    BinOp::Lt => "_mm_cmplt_pd",
                    BinOp::Le => "_mm_cmple_pd",
                    BinOp::Gt => "_mm_cmpgt_pd",
                    _ => "_mm_cmpge_pd",
                };
                (m, Type::Vector(Rc::new(Type::F64), 2))
            };
            let (tl, sl) = self.vec_materialize(l, lt, &vt);
            let (tr, sr) = self.vec_materialize(r, rt, &vt);
            let f = self.vec_libcall(nm, vt.clone(), vec![vt.clone(), vt]);
            return Ok(Expr::StmtExpr {
                stmts: vec![sl, sr],
                value: Box::new(Expr::Call {
                    callee: Box::new(Expr::Ident(f)),
                    args: vec![Expr::Ident(tl), Expr::Ident(tr)],
                    ret_buf: None,
                }),
            });
        }
        let count = match (&lvec, &rvec) {
            (Some((_, n)), _) => *n,
            (_, Some((_, n))) => *n,
            _ => 0,
        };
        if lvec.is_some() && rvec.is_some() && type_size(lt) != type_size(rt) {
            return Err("vector operands must have the same size".into());
        }
        let res_ty = Type::Vector(Rc::new(res_elem.clone()), count);
        let (tl, sl) = self.vec_materialize(l, lt, &res_ty);
        let (tr, sr) = self.vec_materialize(r, rt, &res_ty);
        let mut stmts = vec![sl, sr];
        let elem_at = |t: SymId, i: usize, is_vec: bool, elem: &Type| -> Expr {
            if is_vec {
                Expr::Index(Box::new(Expr::Ident(t)), Box::new(Expr::Int(i as i64)))
            } else {
                let _ = elem;
                Expr::Ident(t)
            }
        };
        let res_elem_tid = self.intern_ty(res_elem.clone());
        let entries: Vec<InitEntry> = (0..count)
            .map(|i| {
                let lv = Expr::Cast(res_elem_tid, Box::new(elem_at(tl, i, vec_parts(lt).is_some(), &res_elem)));
                let value = if is_cmp {
                    let rv = Expr::Cast(res_elem_tid, Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)));
                    Expr::Cond(
                        Box::new(Expr::BinOp(op, Box::new(lv), Box::new(rv))),
                        Box::new(Expr::Cast(res_elem_tid, Box::new(Expr::Int(-1)))),
                        Box::new(Expr::Cast(res_elem_tid, Box::new(Expr::Int(0)))),
                    )
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    let rv = Expr::Cast(TID_I32, Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)));
                    Expr::BinOp(op, Box::new(lv), Box::new(rv))
                } else {
                    let rv = Expr::Cast(res_elem_tid, Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)));
                    Expr::BinOp(op, Box::new(lv), Box::new(rv))
                };
                InitEntry { designator: vec![], value }
            })
            .collect();
        let tres = self.alloc_local("", res_ty.clone());
        stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tres)), Box::new(Expr::CompoundLit {
            sym: tres,
            entries,
        }))));
        Ok(Expr::StmtExpr { stmts, value: Box::new(Expr::Ident(tres)) })
    }

    /// Materialize a vector/scalar operand into a named temp of type
    /// `want_ty` (scalars broadcast into every lane).
    fn vec_materialize(&mut self, e: Expr, ety: &Type, want_ty: &Type) -> (SymId, Stmt) {
        let is_vec = matches!(want_ty, Type::Vector(..)) && matches!(ety, Type::Vector(..));
        if !is_vec && !matches!(ety, Type::Vector(..)) {
            // Keep a scalar operand as a scalar temp: callers broadcast it
            // lane-by-lane through the scalar expression path.
            let st = self.alloc_local("", ety.clone());
            let etid = self.intern_ty(ety.clone());
            let stmt = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(st)), Box::new(Expr::Cast(etid, Box::new(e)))));
            return (st, stmt);
        }
        let t = self.alloc_local("", want_ty.clone());
        let stmt = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)), Box::new(e)));
        (t, stmt)
    }

    fn vec_libcall(&mut self, name: &str, ret: Type, params: Vec<Type>) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        self.define(name, Type::Func {
            ret: Rc::new(ret),
            params: params.into_iter().map(Rc::new).collect(),
            varargs: false,
        }, false)
    }

    fn vec_desugar_neg(&mut self, e: Expr) -> Result<Expr, String> {
        let et = self.expr_type(&e);
        let (tl, sl) = self.vec_materialize(e, &et.clone(), &et);
        let (elem, count) = match &et {
            Type::Vector(el, n) => ((**el).clone(), *n),
            _ => (Type::F64, 0),
        };
        let tres = self.alloc_local("", et.clone());
        let entries: Vec<InitEntry> = (0..count)
            .map(|i| InitEntry {
                designator: vec![],
                value: Expr::UnaryOp(UnOp::Neg, Box::new(Expr::Index(Box::new(Expr::Ident(tl)), Box::new(Expr::Int(i as i64))))),
            })
            .collect();
        let _ = elem;
        Ok(Expr::StmtExpr {
            stmts: vec![
                sl,
                Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tres)), Box::new(Expr::CompoundLit { sym: tres, entries }))),
            ],
            value: Box::new(Expr::Ident(tres)),
        })
    }

    /// Desugar complex binary arithmetic/equality into scalar ops on
    /// __real__/__imag__ parts over materialized temps (GNU statement
    /// expression form). `lt`/`rt` are the operand types.
    fn cx_desugar_binop(&mut self, op: BinOp, l: Expr, r: Expr, lt: &Type, rt: &Type) -> Result<Expr, String> {
        let elem = match (lt, rt) {
            (Type::Complex(el), _) => el.as_ref().clone(),
            (_, Type::Complex(el)) => el.as_ref().clone(),
            _ => unreachable!(),
        };
        let (tl, sl) = self.cx_materialize(l, &elem);
        let (tr, sr) = self.cx_materialize(r, &elem);
        let mut stmts = vec![sl, sr];
        let lr = Self::cx_part_ident(tl, false);
        let li = Self::cx_part_ident(tl, true);
        let rr = Self::cx_part_ident(tr, false);
        let ri = Self::cx_part_ident(tr, true);
        let bop = |o: BinOp, a: Expr, b: Expr| Expr::BinOp(o, Box::new(a), Box::new(b));
        let value = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let tres = self.alloc_local("", Type::Complex(Rc::new(elem.clone())));
                if matches!(op, BinOp::Div) {
                    // Self-contained complex division (no libgcc __div*c3 dependency):
                    // (a + bi) / (c + di) = ((ac + bd) / d, (bc - ad) / d), d = c*c + d*d.
                    let tden = self.alloc_local("", elem.clone());
                    let den = bop(
                        BinOp::Add,
                        bop(BinOp::Mul, rr.clone(), rr.clone()),
                        bop(BinOp::Mul, ri.clone(), ri.clone()),
                    );
                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tden)), Box::new(den))));
                    let re = bop(
                        BinOp::Div,
                        bop(BinOp::Add, bop(BinOp::Mul, lr.clone(), rr.clone()), bop(BinOp::Mul, li.clone(), ri.clone())),
                        Expr::Ident(tden),
                    );
                    let im = bop(
                        BinOp::Div,
                        bop(BinOp::Sub, bop(BinOp::Mul, li.clone(), rr.clone()), bop(BinOp::Mul, lr.clone(), ri.clone())),
                        Expr::Ident(tden),
                    );
                    let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tres)), Box::new(Expr::ComplexLit {
                        ty: cx_tid,
                        re: Box::new(re),
                        im: Box::new(im),
                    }))));
                    Expr::Ident(tres)
                } else {
                    let (re, im) = match op {
                        BinOp::Add => (bop(BinOp::Add, lr.clone(), rr.clone()), bop(BinOp::Add, li.clone(), ri.clone())),
                        BinOp::Sub => (bop(BinOp::Sub, lr.clone(), rr.clone()), bop(BinOp::Sub, li.clone(), ri.clone())),
                        _ => (
                            bop(BinOp::Sub, bop(BinOp::Mul, lr.clone(), rr.clone()), bop(BinOp::Mul, li.clone(), ri.clone())),
                            bop(BinOp::Add, bop(BinOp::Mul, lr.clone(), ri.clone()), bop(BinOp::Mul, li.clone(), rr.clone())),
                        ),
                    };
                    let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tres)), Box::new(Expr::ComplexLit {
                        ty: cx_tid,
                        re: Box::new(re),
                        im: Box::new(im),
                    }))));
                    Expr::Ident(tres)
                }
            }
            BinOp::Eq => bop(BinOp::LogAnd, bop(BinOp::Eq, lr, rr), bop(BinOp::Eq, li, ri)),
            BinOp::Ne => bop(BinOp::LogOr, bop(BinOp::Ne, lr, rr), bop(BinOp::Ne, li, ri)),
            _ => return Err(format!("operator {:?} is not defined for _Complex operands", op)),
        };
        Ok(Expr::StmtExpr { stmts, value: Box::new(value) })
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let (op, prec) = match self.cur_binary_op() { Some(x) => x, None => break };
            if prec < min_prec { break; }
            self.advance();
            let rhs = self.parse_binary(prec + 1)?;
            let lt = self.expr_type(&lhs);
            let rt = self.expr_type(&rhs);
            // `&&`/`||` are ordinary boolean operators on any scalar
            // (complex/decimal/vector included): no operand desugaring.
            if matches!(op, BinOp::LogAnd | BinOp::LogOr) {
                lhs = Expr::BinOp(op, Box::new(lhs), Box::new(rhs));
            } else if crate::ast::is_decimal_ty(&lt) || crate::ast::is_decimal_ty(&rt) {
                lhs = self.dec_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else if matches!(lt, Type::Vector(..)) || matches!(rt, Type::Vector(..)) {
                lhs = self.vec_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else if matches!(lt, Type::Complex(_)) || matches!(rt, Type::Complex(_)) {
                lhs = self.cx_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else {
                lhs = Expr::BinOp(op, Box::new(lhs), Box::new(rhs));
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.depth -= 1; return Err("expression nesting too deep".into()); }
        let r = self.parse_unary_inner();
        self.depth -= 1;
        r
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, String> {
        // GNU `__extension__` prefix: accepted and ignored.
        if self.is_kw("__extension__") {
            self.advance();
            return self.parse_unary();
        }
        // GNU statement expression `({ stmts; expr; })`.
        if self.is_punct("(") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "{") {
            self.advance();
            let (mut stmts, cleanups) = self.parse_block_raw()?;
            self.expect_punct(")")?;
            let mut value = if matches!(stmts.last(), Some(Stmt::Expr(_))) {
                match stmts.pop().unwrap() { Stmt::Expr(e) => e, _ => unreachable!() }
            } else { Expr::Int(0) };
            if !cleanups.is_empty()
                && !matches!(stmts.last(), Some(Stmt::Return(_) | Stmt::Break | Stmt::Continue | Stmt::Goto { .. }))
            {
                let vty = self.expr_type(&value);
                if !matches!(vty, Type::Void) {
                    let tmp = self.alloc_local("", vty);
                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tmp)), Box::new(value))));
                    stmts.extend(self.emit_cleanup_calls(&cleanups));
                    value = Expr::Ident(tmp);
                } else {
                    stmts.push(Stmt::Expr(value));
                    stmts.extend(self.emit_cleanup_calls(&cleanups));
                    value = Expr::Int(0);
                }
            }
            return self.parse_postfix_from(Expr::StmtExpr { stmts, value: Box::new(value) });
        }
        if self.is_punct("(") {
            let save = self.pos;
            self.advance();
            if let Ok((ty, q, _)) = self.parse_type_name_q() {
                if self.is_punct(")") {
                    self.advance();
                    if self.is_punct("{") {
                        let init = self.parse_initializer()?;
                        let entries = match init {
                            Expr::InitList(v) => v,
                            other => vec![InitEntry { designator: vec![], value: other }],
                        };
                        let ty = self.complete_array(ty, &Expr::InitList(entries.clone()));
                        let sym = if !self.in_func {
                            self.alloc_static_compound(ty.clone(), entries.clone())
                        } else {
                            self.alloc_local("", ty.clone())
                        };
                        self.syms[sym].qnode = q.clone();
                        let lit = Expr::CompoundLit { sym, entries };
                        let wrapped = if q.has_any() { Expr::Qual(q, Box::new(lit)) } else { lit };
                        return self.parse_postfix_from(wrapped);
                    }
                    let e = self.parse_unary()?;
                    let tid = self.intern_ty(ty);
                    let c = Expr::Cast(tid, Box::new(e));
                    return Ok(if q.has_any() { Expr::Qual(q, Box::new(c)) } else { c });
                }
            }
            self.pos = save;
        }
        if self.is_punct("++") {
            self.advance();
            let e = self.parse_unary()?;
            self.check_constexpr_target(&e, "increment")?;
            return Ok(Expr::IncDec { inc: true, pre: true, e: Box::new(e) });
        }
        if self.is_punct("--") {
            self.advance();
            let e = self.parse_unary()?;
            self.check_constexpr_target(&e, "decrement")?;
            return Ok(Expr::IncDec { inc: false, pre: true, e: Box::new(e) });
        }
        // GNU `__real__` / `__imag__` operators.
        if self.is_kw("__real__") || self.is_kw("__imag__") {
            let imag = self.is_kw("__imag__");
            self.advance();
            let e = self.parse_unary()?;
            return Ok(self.cx_part_expr(imag, e));
        }
        let op = match self.cur() {
            Some(Tok::Punct(p)) => match p.as_str() {
                "-" => Some(UnOp::Neg),
                "+" => Some(UnOp::Plus),
                "!" => Some(UnOp::Not),
                "~" => Some(UnOp::BitNot),
                "*" => Some(UnOp::Deref),
                "&" => Some(UnOp::Addr),
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let e = self.parse_unary()?;
            if op == UnOp::Neg && matches!(self.expr_type(&e), Type::Complex(_)) {
                return self.cx_desugar_neg(e);
            }
            if op == UnOp::BitNot && matches!(self.expr_type(&e), Type::Complex(_)) {
                // GCC's `~` on a complex value conjugates it.
                return self.cx_desugar_sign(e, false, true);
            }
            if op == UnOp::Neg && matches!(self.expr_type(&e), Type::Vector(..)) {
                return self.vec_desugar_neg(e);
            }
            if op == UnOp::Neg && crate::ast::decimal_width(&self.expr_type(&e)).is_some() {
                let dt = match crate::ast::decimal_width(&self.expr_type(&e)).unwrap() {
                    128 => Type::Decimal128,
                    64 => Type::Decimal64,
                    _ => Type::Decimal32,
                };
                let dt_tid = self.intern_ty(dt.clone());
                let zero = Expr::Cast(dt_tid, Box::new(Expr::Int(0)));
                let et = self.expr_type(&e);
                return self.dec_desugar_binop(BinOp::Sub, zero, e, &dt, &et);
            }
            return Ok(Expr::UnaryOp(op, Box::new(e)));
        }
        if self.is_kw("sizeof") {
            self.advance();
            if self.is_punct("(") {
                let save = self.pos;
                let pv_len = self.pending_vla.len();
                self.advance();
                if let Ok(ty) = self.parse_type_name() {
                    if self.is_punct(")") {
                        self.advance();
                        let vla_dims: Vec<(SymId, Expr)> = self.pending_vla.drain(pv_len..).collect();
                        let tid = self.intern_ty(ty);
                        if !vla_dims.is_empty() {
                            let defs = vla_dims.into_iter().map(|(sym, e)| VarDef { sym, init: Some(e) }).collect();
                            return Ok(Expr::StmtExpr {
                                stmts: vec![Stmt::Decl(defs)],
                                value: Box::new(Expr::Sizeof { ty: Some(tid), e: None }),
                            });
                        }
                        return Ok(Expr::Sizeof { ty: Some(tid), e: None });
                    }
                }
                self.pending_vla.truncate(pv_len);
                self.pos = save;
            }
            let e = self.parse_unary()?;
            return Ok(Expr::Sizeof { ty: None, e: Some(Box::new(e)) });
        }
        // C11 `_Alignof` / C23 `alignof`.
        if self.is_kw("_Alignof") || self.is_kw("alignof") || self.is_kw("__alignof__") || self.is_kw("__alignof") {
            if self.is_kw("alignof") { self.require_std(5, "alignof")?; }
            else if self.is_kw("_Alignof") { self.require_std(3, "_Alignof")?; }
            self.advance();
            self.expect_punct("(")?;
            let save = self.pos;
            let align = if let Ok(ty) = self.parse_type_name() {
                if self.is_punct(")") {
                    // C11: _Alignof applied to an incomplete type is a
                    // constraint violation.
                    let incomplete = matches!(ty,
                        Type::Struct { fields: None, .. }
                        | Type::Array(_, None)
                        | Type::Func { .. }
                        | Type::Void);
                    if incomplete {
                        return Err("_Alignof applied to an incomplete type".into());
                    }
                    self.type_align(&ty)
                } else { self.pos = save; 0 }
            } else { self.pos = save; 0 };
            let align = if align == 0 {
                // fall back to expression form
                let e = self.parse_unary()?;
                let mut al = self.type_align(&self.expr_type(&e));
                // _Alignof(x) reflects an _Alignas on x's declaration.
                if let Expr::Ident(sym) = &e {
                    if let Some(a) = self.syms[*sym].align {
                        al = al.max(a);
                    }
                }
                al
            } else { align };
            self.expect_punct(")")?;
            return Ok(Expr::Int(align as i64));
        }
        // C11 `_Generic` (exact-type match preserving pointee qualifiers; controlling expr strips top-level).
        if self.is_kw("_Generic") {
            self.require_std(3, "_Generic")?;
            self.advance();
            self.expect_punct("(")?;
            let controlling = self.parse_assign()?;
            let ctrl_ty = self.expr_type(&controlling);
            let ctrl_q = self.expr_qnode(&controlling);
            let ctrl_key = match_q_ctrl(&ctrl_ty, &ctrl_q);
            self.expect_punct(",")?;
            let mut chosen: Option<Expr> = None;
            let mut default: Option<Expr> = None;
            loop {
                if self.is_kw("default") {
                    self.advance();
                    self.expect_punct(":")?;
                    let e = self.parse_assign()?;
                    if default.is_none() { default = Some(e); }
                } else {
                    let (ty, q, _) = self.parse_type_name_q()?;
                    self.expect_punct(":")?;
                    let e = self.parse_assign()?;
                    if chosen.is_none() && match_q_assoc(&ty, &q) == ctrl_key { chosen = Some(e); }
                }
                if self.is_punct(",") { self.advance(); continue; }
                break;
            }
            self.expect_punct(")")?;
            return self.parse_postfix_from(chosen.or(default).unwrap_or(Expr::Int(0)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let e = self.parse_primary()?;
        self.parse_postfix_from(e)
    }

    fn parse_postfix_from(&mut self, mut e: Expr) -> Result<Expr, String> {
        loop {
            if self.is_punct("[") {
                self.advance();
                let idx = self.parse_expr()?;
                self.expect_punct("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else if self.is_punct("(") {
                self.advance();
                let mut args = vec![];
                while !self.is_punct(")") && !self.at_end() {
                    if !args.is_empty() { self.expect_punct(",")?; }
                    if self.is_punct(")") { break; }
                    args.push(self.parse_assign()?);
                }
                self.expect_punct(")")?;
                // Reject calls with the wrong number of arguments when the
                // callee's prototype is known. An empty parameter list is
                // left unchecked: it may be an old-style `int f()` declaration
                // with unspecified parameters rather than `(void)`.
                {
                    let fty = match &e {
                        Expr::Ident(sym) => match self.sym_ty(*sym) {
                            Type::Func { params, varargs, .. } => Some((params.len(), *varargs)),
                            Type::Ptr(inner) => match inner.as_ref() {
                                Type::Func { params, varargs, .. } => Some((params.len(), *varargs)),
                                _ => None,
                            },
                            _ => None,
                        },
                        other => match self.expr_type(other) {
                            Type::Ptr(inner) => match inner.as_ref() {
                                Type::Func { params, varargs, .. } => Some((params.len(), *varargs)),
                                _ => None,
                            },
                            _ => None,
                        },
                    };
                    if let Some((nparams, varargs)) = fty {
                        if nparams > 0 && args.len() < nparams {
                            return Err(format!("too few arguments to function call: expected {}, got {}", nparams, args.len()));
                        }
                        if nparams > 0 && !varargs && args.len() > nparams {
                            return Err(format!("too many arguments to function call: expected {}, got {}", nparams, args.len()));
                        }
                    }
                }
                // Materialize complex arguments into temp variables so
                // the caller can load their halves from a stable slot
                // (no stack temps interleaved with outgoing arg slots).
                for arg in args.iter_mut() {
                    let aty = self.expr_type(arg);
                    if (matches!(aty, Type::Complex(_))
                        || crate::codegen::is_wide_type(&aty)
                        || self.expr_contains_leaky(arg))
                        && !matches!(aty, Type::Struct { .. } | Type::Array(..))
                    {
                        let (t, stmt) = self.cx_materialize_ty(std::mem::replace(arg, Expr::Int(0)), aty);
                        *arg = Expr::StmtExpr { stmts: vec![stmt], value: Box::new(Expr::Ident(t)) };
                    }
                }
                let ret = match &e {
                    Expr::Ident(sym) => match self.sym_ty(*sym) {
                        Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                        Type::Ptr(inner) => match inner.as_ref() {
                            Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                            _ => None,
                        },
                        _ => None,
                    },
                    other => match self.expr_type(other) {
                        Type::Ptr(inner) => match inner.as_ref() {
                            Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                            _ => None,
                        },
                        _ => None,
                    },
                };
                let ret_buf = match ret {
                    Some(t) if self.struct_return_mem(&t) => Some(self.alloc_local("", t)),
                    _ => None,
                };
                e = Expr::Call { callee: Box::new(e), args, ret_buf };
            } else if self.is_punct(".") {
                self.advance();
                let name = self.expect_ident()?;
                e = Expr::Field(Box::new(e), name);
            } else if self.is_punct("->") {
                self.advance();
                let name = self.expect_ident()?;
                e = Expr::PtrField(Box::new(e), name);
            } else if self.is_punct("++") || self.is_punct("--") {
                let inc = self.is_punct("++");
                self.advance();
                self.check_constexpr_target(&e, if inc { "increment" } else { "decrement" })?;
                e = Expr::IncDec { inc, pre: false, e: Box::new(e) };
            } else {
                break;
            }
        }
        Ok(e)
    }

    /// Parse `(expr, expr, ...)` call arguments (all must be expressions).
    fn parse_call_args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect_punct("(")?;
        let mut args = vec![];
        if !self.is_punct(")") {
            loop {
                args.push(self.parse_assign()?);
                if !self.is_punct(",") { break; }
                self.advance();
            }
        }
        self.expect_punct(")")?;
        Ok(args)
    }

    fn ensure_synthetic_fn(&mut self, name: &str, ret: Type, params: Vec<Type>) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        let id = self.define(name, Type::Func {
            ret: Rc::new(ret),
            params: params.into_iter().map(Rc::new).collect(),
            varargs: false,
        }, true);
        self.syms[id].is_func = true;
        id
    }

    /// Handle the handful of `__builtin_*` calls that real code relies on.
    /// Returns `None` for unknown builtins so normal lookup can report them.

    // ---------------- Extended SIMD intrinsic expansion ----------------
    // AVX/AVX2/AVX-512 (and a few missing 128-bit) intrinsics are lowered to
    // scalar lane operations over the compiler's native vector AST. This
    // keeps code generation portable across backends while preserving the
    // usual C/GNU vector semantics.

    fn ix_vty(elem: Type, n: usize) -> Type {
        Type::Vector(Rc::new(elem), n)
    }

    fn ix_lane_ty(name: &str) -> Option<Type> {
        let suffixes: &[(&str, Type)] = &[
            ("_epu8", Type::U8), ("_epi8", Type::I8),
            ("_epu16", Type::U16), ("_epi16", Type::I16),
            ("_epu32", Type::U32), ("_epi32", Type::I32),
            ("_epu64", Type::U64), ("_epi64x", Type::I64), ("_epi64", Type::I64),
            ("_ps", Type::F32), ("_pd", Type::F64),
            ("_ss", Type::F32), ("_sd", Type::F64),
        ];
        for (suf, ty) in suffixes {
            if name.ends_with(suf) { return Some(ty.clone()); }
        }
        None
    }

    fn ix_bytes_to_lanes(ty: &Type, bytes: usize) -> usize {
        let esz = crate::ast::type_size(ty).max(1);
        (bytes / esz).max(1)
    }

    fn ix_mat(&mut self, e: Expr, want: Option<Type>) -> (SymId, Type, Stmt) {
        let actual = self.expr_type(&e);
        let ty = want.unwrap_or_else(|| actual.clone());
        let t = self.alloc_local("", ty.clone());
        let tid = self.intern_ty(ty.clone());
        let val = if actual == ty { e } else { Expr::Cast(tid, Box::new(e)) };
        let st = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)), Box::new(val)));
        (t, ty, st)
    }

    fn ix_mat_lane_vec(&mut self, args: &[Expr], lane: &Type, n: usize) -> (Vec<SymId>, Vec<bool>, Vec<Stmt>) {
        let want = Self::ix_vty(lane.clone(), n);
        let mut syms = Vec::new();
        let mut is_vec = Vec::new();
        let mut stmts = Vec::new();
        for a in args {
            let at = self.expr_type(a);
            let av = matches!(at, Type::Vector(..)) || matches!(&at, Type::Atomic(i) if matches!(**i, Type::Vector(..)));
            if av {
                let (t, _, st) = self.ix_mat(a.clone(), Some(want.clone()));
                syms.push(t); is_vec.push(true); stmts.push(st);
            } else {
                let (t, _, st) = self.ix_mat(a.clone(), Some(at));
                syms.push(t); is_vec.push(false); stmts.push(st);
            }
        }
        (syms, is_vec, stmts)
    }

    fn ix_lane_vals(syms: &[SymId], is_vec: &[bool], i: usize) -> Vec<Expr> {
        syms.iter().zip(is_vec.iter()).map(|(s, v)| {
            if *v { Expr::Index(Box::new(Expr::Ident(*s)), Box::new(Expr::Int(i as i64))) }
            else { Expr::Ident(*s) }
        }).collect()
    }

    fn ix_map_vec<F>(&mut self, ret_ty: Type, lane: Type, n: usize, args: &[Expr], mut f: F) -> Result<Expr, String>
    where F: FnMut(&mut Self, usize, &[Expr]) -> Result<Expr, String> {
        let (syms, is_vec, stmts) = self.ix_mat_lane_vec(args, &lane, n);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let res = self.alloc_local("", lane_vec.clone());
        let mut entries = Vec::with_capacity(n);
        let lane_tid = self.intern_ty(lane.clone());
        for i in 0..n {
            let vals = Self::ix_lane_vals(&syms, &is_vec, i);
            let v = f(self, i, &vals)?;
            let v = Expr::Cast(lane_tid, Box::new(v));
            entries.push(InitEntry { designator: vec![], value: v });
        }
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res)),
            Box::new(Expr::CompoundLit { sym: res, entries }))));
        let result = Expr::Ident(res);
        let result = if ret_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, Box::new(result))
        };
        Ok(Expr::StmtExpr { stmts: all, value: Box::new(result) })
    }

    fn ix_sqrt(&mut self, x: Expr, lane: &Type) -> Expr {
        let name = if matches!(lane, Type::F32) { "__crusty_sqrt_f32" } else { "__crusty_sqrt_f64" };
        let id = match self.lookup(name) {
            Some(id) => id,
            None => self.define(name, Type::Func {
                ret: Rc::new(lane.clone()),
                params: vec![Rc::new(lane.clone())],
                varargs: false,
            }, false),
        };
        Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![x], ret_buf: None }
    }


    fn ix_mat_ptr(&mut self, ptr: Expr, elem: &Type) -> (SymId, Stmt) {
        let pty = Type::Ptr(Rc::new(elem.clone()));
        let ptid = self.intern_ty(pty.clone());
        let cast = Expr::Cast(ptid, Box::new(ptr));
        let (t, _, st) = self.ix_mat(cast, Some(pty));
        (t, st)
    }

    fn ix_load_vec(&mut self, ret_c_ty: Type, lane: Type, n: usize, ptr: Expr) -> Expr {
        let (pt, st) = self.ix_mat_ptr(ptr, &lane);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let res = self.alloc_local("", lane_vec.clone());
        let p = Expr::Ident(pt);
        let entries: Vec<InitEntry> = (0..n).map(|i| InitEntry {
            designator: vec![],
            value: Expr::Index(Box::new(p.clone()), Box::new(Expr::Int(i as i64))),
        }).collect();
        let assign = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res)),
            Box::new(Expr::CompoundLit { sym: res, entries })));
        let result = Expr::Ident(res);
        let result = if ret_c_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_c_ty);
            Expr::Cast(ret_tid, Box::new(result))
        };
        Expr::StmtExpr { stmts: vec![st, assign], value: Box::new(result) }
    }

    fn ix_store_vec(&mut self, lane: Type, n: usize, ptr: Expr, val: Expr) -> Expr {
        // Materialize ptr and value, then store each lane through ptr.
        let (pt, st1) = self.ix_mat_ptr(ptr, &lane);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let vty_actual = self.expr_type(&val);
        let (vt, _, st2) = self.ix_mat(val, Some(vty_actual));
        let vtid = self.intern_ty(lane_vec);
        let vcast = Expr::Cast(vtid, Box::new(Expr::Ident(vt)));
        let p = Expr::Ident(pt);
        let mut stmts = vec![st1, st2];
        for i in 0..n {
            let lhs = Expr::Index(Box::new(p.clone()), Box::new(Expr::Int(i as i64)));
            let rhs = Expr::Index(Box::new(vcast.clone()), Box::new(Expr::Int(i as i64)));
            stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs))));
        }
        Expr::StmtExpr { stmts, value: Box::new(Expr::Int(0)) }
    }

    fn ix_extract_vec(&mut self, ret_ty: Type, lane: Type, n_out: usize, base: Expr, src_n: usize, offset: usize) -> Expr {
        let (t, _, st) = self.ix_mat(base, None);
        let src_ty = Self::ix_vty(lane.clone(), src_n);
        let src_tid = self.intern_ty(src_ty);
        let cast = Expr::Cast(src_tid, Box::new(Expr::Ident(t)));
        let res_ty = Self::ix_vty(lane.clone(), n_out);
        let res = self.alloc_local("", res_ty.clone());
        let entries: Vec<InitEntry> = (0..n_out).map(|i| InitEntry {
            designator: vec![],
            value: Expr::Index(Box::new(cast.clone()), Box::new(Expr::Int((i + offset) as i64))),
        }).collect();
        let assign = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res)),
            Box::new(Expr::CompoundLit { sym: res, entries })));
        let result = Expr::Ident(res);
        let result = if ret_ty == res_ty {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, Box::new(result))
        };
        Expr::StmtExpr { stmts: vec![st, assign], value: Box::new(result) }
    }

    fn ix_build_vec_from_entries(&mut self, ret_c_ty: Type, lane: Type, entries: Vec<Expr>, stmts: Vec<Stmt>) -> Expr {
        let lane_vec = Self::ix_vty(lane.clone(), entries.len());
        let res = self.alloc_local("", lane_vec.clone());
        let lane_tid = self.intern_ty(lane);
        let ientries: Vec<InitEntry> = entries.into_iter().map(|v| InitEntry {
            designator: vec![],
            value: Expr::Cast(lane_tid, Box::new(v)),
        }).collect();
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res)),
            Box::new(Expr::CompoundLit { sym: res, entries: ientries }))));
        let result = Expr::Ident(res);
        let result = if ret_c_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_c_ty);
            Expr::Cast(ret_tid, Box::new(result))
        };
        Expr::StmtExpr { stmts: all, value: Box::new(result) }
    }



    fn ix_lane_vec_ret(lane_ty: &Type, bytes: usize) -> Type {
        Type::Vector(Rc::new(lane_ty.clone()), Self::ix_bytes_to_lanes(lane_ty, bytes))
    }

    fn ix_suffix_split<'a>(canon: &'a str) -> (&'a str, Option<&'a str>) {
        const SUF: &[&str] = &[
            "_epu8", "_epi8", "_epu16", "_epi16", "_epu32", "_epi32",
            "_epu64", "_epi64x", "_epi64", "_ps", "_pd", "_ss", "_sd",
        ];
        for s in SUF {
            if let Some(stem) = canon.strip_suffix(s) {
                return (stem, Some(s));
            }
        }
        (canon, None)
    }

    fn ix_scalar_suffix(canon: &str) -> bool {
        canon.ends_with("_ss") || canon.ends_with("_sd")
    }

    fn ix_sat(a: Expr, b: Expr, ty: &Type, sub: bool) -> Expr {
        let signed = matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64);
        let bits = crate::ast::type_size(ty) * 8;
        let (minv, maxv) = if signed {
            if bits >= 64 {
                (i64::MIN, i64::MAX)
            } else {
                (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
            }
        } else if bits >= 64 {
            (0, i64::MAX)
        } else {
            (0, (1i64 << bits) - 1)
        };
        let op = if sub { BinOp::Sub } else { BinOp::Add };
        if signed && bits < 64 {
            let wide = Expr::Cast(TID_I64, Box::new(a));
            let wideb = Expr::Cast(TID_I64, Box::new(b));
            let r = Expr::BinOp(op, Box::new(wide), Box::new(wideb));
            let lo = Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(r.clone()), Box::new(Expr::Int(minv)))),
                Box::new(Expr::Int(minv)), Box::new(r.clone()));
            let hi = Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(r), Box::new(Expr::Int(maxv)))),
                Box::new(Expr::Int(maxv)), Box::new(lo));
            Expr::Cast(TypeInterner::prim_id(ty).unwrap(), Box::new(hi))
        } else if !signed && bits < 64 {
            let wide = Expr::Cast(TID_I64, Box::new(a));
            let wideb = Expr::Cast(TID_I64, Box::new(b));
            let r = Expr::BinOp(op, Box::new(wide), Box::new(wideb));
            let lo = Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(r.clone()), Box::new(Expr::Int(0)))),
                Box::new(Expr::Int(0)), Box::new(r.clone()));
            let hi = Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(r), Box::new(Expr::Int(maxv)))),
                Box::new(Expr::Int(maxv)), Box::new(lo));
            Expr::Cast(TypeInterner::prim_id(ty).unwrap(), Box::new(hi))
        } else {
            // 64-bit saturating: use comparisons that avoid overflow.
            let min_e = Expr::Int(minv);
            let max_e = Expr::Int(maxv);
            if signed {
                // Overflow add: b>0 && a>max-b, or b<0 && a<min-b.
                let (ov_hi, ov_lo) = if sub {
                    // a-b: b<0 && a>max+b; b>0 && a<min+b
                    (
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(b.clone()), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(a.clone()),
                                Box::new(Expr::BinOp(BinOp::Add, Box::new(max_e.clone()), Box::new(b.clone()))))),
                                Box::new(Expr::Int(1)), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Int(0))),
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(b.clone()), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()),
                                Box::new(Expr::BinOp(BinOp::Add, Box::new(min_e.clone()), Box::new(b.clone()))))),
                                Box::new(Expr::Int(1)), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Int(0))),
                    )
                } else {
                    (
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(b.clone()), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(a.clone()),
                                Box::new(Expr::BinOp(BinOp::Sub, Box::new(max_e.clone()), Box::new(b.clone()))))),
                                Box::new(Expr::Int(1)), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Int(0))),
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(b.clone()), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()),
                                Box::new(Expr::BinOp(BinOp::Sub, Box::new(min_e.clone()), Box::new(b.clone()))))),
                                Box::new(Expr::Int(1)), Box::new(Expr::Int(0)))),
                            Box::new(Expr::Int(0))),
                    )
                };
                let normal = Expr::BinOp(op, Box::new(a), Box::new(b));
                Expr::Cond(Box::new(Expr::BinOp(BinOp::Eq, Box::new(ov_hi), Box::new(Expr::Int(1)))),
                    Box::new(max_e),
                    Box::new(Expr::Cond(Box::new(Expr::BinOp(BinOp::Eq, Box::new(ov_lo), Box::new(Expr::Int(1)))),
                        Box::new(min_e), Box::new(normal))))
            } else {
                // Unsigned 64 saturating add/sub.
                let a64 = Expr::Cast(TID_U64, Box::new(a));
                let b64 = Expr::Cast(TID_U64, Box::new(b));
                let max_u = Expr::UInt(u64::MAX);
                if sub {
                    Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a64.clone()), Box::new(b64.clone()))),
                        Box::new(Expr::Int(0)),
                        Box::new(Expr::BinOp(BinOp::Sub, Box::new(a64), Box::new(b64))))
                } else {
                    let sum = Expr::BinOp(BinOp::Add, Box::new(a64.clone()), Box::new(b64.clone()));
                    Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(sum.clone()), Box::new(a64))),
                        Box::new(Expr::Cast(TypeInterner::prim_id(ty).unwrap(), Box::new(max_u))), Box::new(sum))
                }
            }
        }
    }

    fn ix_expand_x86(&mut self, orig: &str, bytes: usize, canon: &str, args: Vec<Expr>) -> Result<Expr, String> {
        let lane = Self::ix_lane_ty(canon).unwrap_or(Type::I64);
        let n = Self::ix_bytes_to_lanes(&lane, bytes);
        let ret_int = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
        let ret_lane = Self::ix_lane_vec_ret(&lane, bytes);
        let scalar_op = Self::ix_scalar_suffix(canon);
        let (stem, _suf) = Self::ix_suffix_split(canon);
        let bsize = crate::ast::type_size(&lane).max(1);

        // Zero / undefined
        if canon.starts_with("setzero") || canon.starts_with("undefined") || canon == "zeroall" {
            let lt = if canon.contains("_ps") { Type::F32 } else if canon.contains("_pd") { Type::F64 } else { Type::I64 };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ret = if matches!(lt, Type::F32 | Type::F64) { Self::ix_vty(lt.clone(), nn) } else { ret_int };
            let lt_id = self.intern_ty(lt.clone());
            let entries = (0..nn).map(|_| Expr::Cast(lt_id, Box::new(Expr::Int(0)))).collect::<Vec<_>>();
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![]));
        }
        // Broadcast a scalar to all lanes.
        if canon.starts_with("set1") {
            if args.len() != 1 { return Err(format!("{} expects 1 argument", orig)); }
            return self.ix_map_vec(ret_lane, lane, n, &args, |_, _, v| Ok(v[0].clone()));
        }
        // Full set / setr constructors.
        if canon.starts_with("set_") || canon.starts_with("setr_") {
            let mut stmts = Vec::new();
            let mut vals = Vec::new();
            for a in args.into_iter() {
                let (t, _, st) = self.ix_mat(a, None);
                stmts.push(st);
                vals.push(Expr::Ident(t));
            }
            if !canon.starts_with("setr_") { vals.reverse(); }
            while vals.len() < n { vals.push(Expr::Int(0)); }
            vals.truncate(n);
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, vals, stmts));
        }
        // Load/store
        if canon.starts_with("load") || canon.starts_with("lddqu") || canon.starts_with("stream_load") {
            if args.is_empty() { return Err(format!("{} expects a pointer", orig)); }
            let lt = if canon.contains("si") { Type::I64 } else { lane.clone() };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let rt = if matches!(lt, Type::F32 | Type::F64) { Self::ix_vty(lt.clone(), nn) } else { Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1)) };
            return Ok(self.ix_load_vec(rt, lt, nn, args.into_iter().next().unwrap()));
        }
        if canon.starts_with("store") || canon.starts_with("stream_store") {
            if args.len() < 2 { return Err(format!("{} expects pointer and value", orig)); }
            let mut it = args.into_iter();
            let ptr = it.next().unwrap();
            let val = it.next().unwrap();
            let lt = if canon.contains("si") { Type::I64 } else { lane.clone() };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            return Ok(self.ix_store_vec(lt, nn, ptr, val));
        }
        // Reinterpret casts.
        if canon.starts_with("cast") {
            if args.len() != 1 { return Err(format!("{} expects 1 argument", orig)); }
            let rt = if canon.ends_with("_ps") {
                Self::ix_vty(Type::F32, Self::ix_bytes_to_lanes(&Type::F32, bytes))
            } else if canon.ends_with("_pd") {
                Self::ix_vty(Type::F64, Self::ix_bytes_to_lanes(&Type::F64, bytes))
            } else if canon.contains("epi8") {
                Self::ix_vty(Type::I8, Self::ix_bytes_to_lanes(&Type::I8, bytes))
            } else if canon.contains("epi16") {
                Self::ix_vty(Type::I16, Self::ix_bytes_to_lanes(&Type::I16, bytes))
            } else if canon.contains("epi32") {
                Self::ix_vty(Type::I32, Self::ix_bytes_to_lanes(&Type::I32, bytes))
            } else {
                Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1))
            };
            let rt_id = self.intern_ty(rt);
            return Ok(Expr::Cast(rt_id, Box::new(args.into_iter().next().unwrap())));
        }
        // Broadcast memory/register forms.
        if canon.starts_with("broadcast_ss") || canon.starts_with("broadcast_sd") {
            let lt = if canon.starts_with("broadcast_ss") { Type::F32 } else { Type::F64 };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args.into_iter().next().ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let ld = Expr::Index(Box::new(Expr::Ident(pt)), Box::new(Expr::Int(0)));
            let entries = (0..nn).map(|_| ld.clone()).collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        if canon.starts_with("broadcast_ps") || canon.starts_with("broadcast_f32x4") {
            let lt = Type::F32;
            let srcn = 4usize;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args.into_iter().next().ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let p = Expr::Ident(pt);
            let entries = (0..nn).map(|i| Expr::Index(Box::new(p.clone()), Box::new(Expr::Int((i % srcn) as i64)))).collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        if canon.starts_with("broadcast_pd") || canon.starts_with("broadcast_f64x2") {
            let lt = Type::F64;
            let srcn = 2usize;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args.into_iter().next().ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let p = Expr::Ident(pt);
            let entries = (0..nn).map(|i| Expr::Index(Box::new(p.clone()), Box::new(Expr::Int((i % srcn) as i64)))).collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        // 128-bit half insert/extract and permute2x128.
        if canon.starts_with("extractf128") || canon.starts_with("extracti128") {
            let lt = if canon.contains("pd") { Type::F64 } else if canon.contains("ps") { Type::F32 } else { Type::I64 };
            let srcn = Self::ix_bytes_to_lanes(&lt, bytes);
            let out_bytes = 16;
            let outn = Self::ix_bytes_to_lanes(&lt, out_bytes);
            let imm = args.get(1).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as usize;
            let off = if imm & 1 != 0 { outn } else { 0 };
            let rt = Self::ix_vty(lt.clone(), outn);
            return Ok(self.ix_extract_vec(rt, lt, outn, args.into_iter().next().unwrap(), srcn, off));
        }
        if canon.starts_with("insertf128") || canon.starts_with("inserti128") {
            let lt = if canon.contains("pd") { Type::F64 } else if canon.contains("ps") { Type::F32 } else { Type::I64 };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let half = nn / 2;
            let imm = args.get(2).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as usize;
            let off = if imm & 1 != 0 { half } else { 0 };
            let a = args[0].clone();
            let b = args[1].clone();
            let (ta, _, sa) = self.ix_mat(a, Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(b, Some(Self::ix_vty(lt.clone(), half)));
            let ca_tid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let cb_tid = self.intern_ty(Self::ix_vty(lt.clone(), half));
            let ca = Expr::Cast(ca_tid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(cb_tid, Box::new(Expr::Ident(tb)));
            let entries: Vec<Expr> = (0..nn).map(|i| {
                if i >= off && i < off + half {
                    Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int((i - off) as i64)))
                } else {
                    Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)))
                }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(ret_lane, lt, entries, vec![sa, sb]));
        }
        if canon.starts_with("permute2f128") || canon.starts_with("permute2x128") {
            let lt = if canon.contains("pd") { Type::F64 } else if canon.contains("ps") { Type::F32 } else { Type::I64 };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let half = nn / 2;
            let imm = args.get(2).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as i64;
            let a = args[0].clone(); let b = args[1].clone();
            let (ta, _, sa) = self.ix_mat(a, Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(b, Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for lane_i in 0..nn {
                let sel = if lane_i < half { imm & 0xf } else { (imm >> 4) & 0xf };
                let val = if sel & 0x8 != 0 {
                    Expr::Int(0)
                } else {
                    let src = if sel & 0x2 != 0 { cb.clone() } else { ca.clone() };
                    let off = if sel & 0x1 != 0 { half } else { 0 };
                    Expr::Index(Box::new(src), Box::new(Expr::Int((off + (lane_i % half)) as i64)))
                };
                entries.push(val);
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lt, entries, vec![sa, sb]));
        }
        // Extract lane (scalar result).
        if canon.starts_with("extract_epi") || (canon.starts_with("extract_") && canon.ends_with("_pd")) {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let imm = self.const_eval_ice(&args[1]).unwrap_or(0) as usize;
            let lt = if canon.ends_with("_pd") { Type::F64 } else { lane.clone() };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let val = Expr::Index(Box::new(cv), Box::new(Expr::Int((imm % nn) as i64)));
            let ret = if matches!(lt, Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32) { Type::I32 }
                else if lt == Type::U32 { Type::U32 } else if matches!(lt, Type::I64 | Type::U64) { lt.clone() } else { lt.clone() };
            let ret_tid = self.intern_ty(ret);
            return Ok(Expr::StmtExpr { stmts: vec![st], value: Box::new(Expr::Cast(ret_tid, Box::new(val))) });
        }
        // Insert scalar into lane.
        if canon.starts_with("insert_epi") {
            if args.len() < 3 { return Err(format!("{} expects 3 arguments", orig)); }
            let imm = self.const_eval_ice(&args[2]).unwrap_or(0) as usize % n;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tx, _, sx) = self.ix_mat(args[1].clone(), None);
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let lane_tid = self.intern_ty(lane.clone());
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let entries: Vec<Expr> = (0..n).map(|i| {
                if i == imm { Expr::Cast(lane_tid, Box::new(Expr::Ident(tx))) }
                else { Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64))) }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sx]));
        }
        // movemask (scalar)
        if canon.starts_with("movemask") {
            if args.len() != 1 { return Err(format!("{} expects 1 argument", orig)); }
            let src_ty = if canon.contains("epi8") { Type::I8 } else if canon.contains("epi32") { Type::I32 }
                else if canon.contains("epi64") { Type::I64 } else if canon.contains("_pd") { Type::F64 } else { Type::F32 };
            let sn = Self::ix_bytes_to_lanes(&src_ty, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(src_ty.clone(), sn)));
            let sv_tid = self.intern_ty(Self::ix_vty(src_ty.clone(), sn));
            let cv = Expr::Cast(sv_tid, Box::new(Expr::Ident(t)));
            let mut acc: Option<Expr> = None;
            for i in 0..sn.min(64) {
                let lane_v = Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)));
                let sign_cond = if matches!(src_ty, Type::F32 | Type::F64) {
                    let bits_t = if matches!(src_ty, Type::F32) { Type::I32 } else { Type::I64 };
                    let bn = Self::ix_bytes_to_lanes(&bits_t, bytes);
                    let bt_tid = self.intern_ty(Self::ix_vty(bits_t, bn));
                    let bt = Expr::Cast(bt_tid, Box::new(Expr::Ident(t)));
                    let bv = Expr::Index(Box::new(bt), Box::new(Expr::Int(i as i64)));
                    Expr::BinOp(BinOp::Lt, Box::new(bv), Box::new(Expr::Int(0)))
                } else {
                    Expr::BinOp(BinOp::Lt, Box::new(lane_v), Box::new(Expr::Int(0)))
                };
                let bit = Expr::Cond(Box::new(sign_cond), Box::new(Expr::Int(1i64 << i)), Box::new(Expr::Int(0)));
                acc = Some(match acc { Some(a) => Expr::BinOp(BinOp::BitOr, Box::new(a), Box::new(bit)), None => bit });
            }
            let v = acc.unwrap_or(Expr::Int(0));
            return Ok(Expr::StmtExpr { stmts: vec![st], value: Box::new(v) });
        }
        // testz / testc / test_*
        if canon.starts_with("testz") || canon.starts_with("testc") || canon.starts_with("test_") || canon.starts_with("testn") {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let nn = (bytes / 8).max(1);
            let it = Type::I64;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(it.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(it.clone(), nn)));
            let it_tid = self.intern_ty(Self::ix_vty(it, nn));
            let ca = Expr::Cast(it_tid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(it_tid, Box::new(Expr::Ident(tb)));
            let complement = canon.starts_with("testc") || canon.starts_with("testn");
            let mut any: Option<Expr> = None;
            for i in 0..nn {
                let av = Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)));
                let bv = Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)));
                let aa = if complement { Expr::UnaryOp(UnOp::BitNot, Box::new(av)) } else { av };
                let part = Expr::BinOp(BinOp::BitAnd, Box::new(aa), Box::new(bv));
                let nz = Expr::Cond(Box::new(Expr::BinOp(BinOp::Ne, Box::new(part), Box::new(Expr::Int(0)))),
                    Box::new(Expr::Int(1)), Box::new(Expr::Int(0)));
                any = Some(match any { Some(a) => Expr::BinOp(BinOp::BitOr, Box::new(a), Box::new(nz)), None => nz });
            }
            let nzv = any.unwrap_or(Expr::Int(0));
            let res = Expr::BinOp(BinOp::Eq, Box::new(nzv), Box::new(Expr::Int(0)));
            let v = Expr::Cond(Box::new(res), Box::new(Expr::Int(1)), Box::new(Expr::Int(0)));
            return Ok(Expr::StmtExpr { stmts: vec![sa, sb], value: Box::new(v) });
        }
        // Float compare mask intrinsics (produce all-ones bit mask lanes).
        if matches!(stem, "cmpeq" | "cmplt" | "cmple" | "cmpgt" | "cmpge" | "cmpneq" | "cmpnlt" | "cmpnle") && matches!(lane, Type::F32 | Type::F64) {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let (syms, is_vec, stmts) = self.ix_mat_lane_vec(&args, &lane, n);
            let mask_lane = if matches!(lane, Type::F32) { Type::I32 } else { Type::I64 };
            let mut entries = Vec::new();
            for i in 0..n {
                let v = Self::ix_lane_vals(&syms, &is_vec, i);
                let cond = if stem == "cmpeq" { BinOp::Eq } else if stem == "cmplt" || stem == "cmpnlt" { BinOp::Lt }
                    else if stem == "cmple" || stem == "cmpnle" { BinOp::Le } else if stem == "cmpgt" { BinOp::Gt }
                    else if stem == "cmpge" { BinOp::Ge } else { BinOp::Ne };
                let mut c = Expr::BinOp(cond, Box::new(v[0].clone()), Box::new(v[1].clone()));
                if stem == "cmpnlt" { c = Expr::BinOp(BinOp::Ge, Box::new(v[0].clone()), Box::new(v[1].clone())); }
                if stem == "cmpnle" { c = Expr::BinOp(BinOp::Gt, Box::new(v[0].clone()), Box::new(v[1].clone())); }
                entries.push(Expr::Cond(Box::new(c), Box::new(Expr::Int(-1)), Box::new(Expr::Int(0))));
            }
            let ret = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let res = self.ix_build_vec_from_entries(Self::ix_vty(mask_lane.clone(), n), mask_lane, entries, stmts);
            return Ok(Expr::Cast(ret, Box::new(res)));
        }
        // cmp_ps/pd with predicate immediate.
        if stem == "cmp" && matches!(lane, Type::F32 | Type::F64) {
            if args.len() < 3 { return Err(format!("{} expects 3 arguments", orig)); }
            let pred = self.const_eval_ice(&args[2]).unwrap_or(0);
            let (syms, is_vec, stmts) = self.ix_mat_lane_vec(&args[..2], &lane, n);
            let mask_lane = if matches!(lane, Type::F32) { Type::I32 } else { Type::I64 };
            let mut entries = Vec::new();
            for i in 0..n {
                let v = Self::ix_lane_vals(&syms, &is_vec, i);
                let (op, inv) = match pred & 0xf {
                    0 => (BinOp::Eq, false), 1 => (BinOp::Lt, false), 2 => (BinOp::Le, false),
                    4 => (BinOp::Ne, false), 5 => (BinOp::Lt, true), 6 => (BinOp::Le, true),
                    8 => (BinOp::Eq, true), 9 => (BinOp::Lt, true), 10 => (BinOp::Le, true),
                    12 => (BinOp::Ne, false), 13 => (BinOp::Ge, false), 14 => (BinOp::Gt, false),
                    3 | 7 => (BinOp::Eq, false), _ => (BinOp::Eq, true),
                };
                let mut c = Expr::BinOp(op, Box::new(v[0].clone()), Box::new(v[1].clone()));
                if pred & 0xf == 9 { c = Expr::BinOp(BinOp::Ge, Box::new(v[0].clone()), Box::new(v[1].clone())); }
                if pred & 0xf == 10 { c = Expr::BinOp(BinOp::Gt, Box::new(v[0].clone()), Box::new(v[1].clone())); }
                if matches!(pred & 0xf, 11) { c = Expr::BinOp(BinOp::Eq, Box::new(Expr::Int(0)), Box::new(Expr::Int(1))); }
                if matches!(pred & 0xf, 15) { c = Expr::BinOp(BinOp::Eq, Box::new(Expr::Int(0)), Box::new(Expr::Int(0))); }
                let val = if matches!(pred & 0xf, 11) { Expr::Int(0) }
                    else if matches!(pred & 0xf, 15) { Expr::Int(-1) }
                    else if inv { Expr::Cond(Box::new(c), Box::new(Expr::Int(0)), Box::new(Expr::Int(-1))) }
                    else { Expr::Cond(Box::new(c), Box::new(Expr::Int(-1)), Box::new(Expr::Int(0))) };
                entries.push(val);
            }
            let ret = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let res = self.ix_build_vec_from_entries(Self::ix_vty(mask_lane.clone(), n), mask_lane, entries, stmts);
            return Ok(Expr::Cast(ret, Box::new(res)));
        }
        // Integer comparisons.
        if matches!(stem, "cmpeq" | "cmpgt") && !matches!(lane, Type::F32 | Type::F64) {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                let (a, b) = (v[0].clone(), v[1].clone());
                let cond = if stem == "cmpeq" {
                    Expr::BinOp(BinOp::Eq, Box::new(a), Box::new(b))
                } else if unsigned {
                    let ut = if matches!(lane, Type::U8) { Type::U32 } else if matches!(lane, Type::U16) { Type::U32 } else { Type::U64 };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap();
                    let shift = if matches!(lane, Type::U8) { 24 } else if matches!(lane, Type::U16) { 16 } else { 0 };
                    let to_unsigned = |e: Expr| -> Expr {
                        let c = Expr::Cast(ut_tid, Box::new(e));
                        if shift > 0 {
                            let s = Expr::Cast(ut_tid, Box::new(c));
                            // convert signed narrow to unsigned by masking
                            let mask = if matches!(lane, Type::U8) { 0xffi64 } else { 0xffffi64 };
                            Expr::BinOp(BinOp::BitAnd, Box::new(s), Box::new(Expr::Int(mask)))
                        } else { c }
                    };
                    Expr::BinOp(BinOp::Gt, Box::new(to_unsigned(a)), Box::new(to_unsigned(b)))
                } else {
                    Expr::BinOp(BinOp::Gt, Box::new(a), Box::new(b))
                };
                Ok(Expr::Cond(Box::new(cond), Box::new(Expr::Int(-1)), Box::new(Expr::Int(0))))
            });
        }
        // Basic elementwise binary arithmetic.
        let binop = match stem {
            "add" => Some(BinOp::Add), "sub" => Some(BinOp::Sub), "mul" | "mullo" => Some(BinOp::Mul),
            "div" => if matches!(lane, Type::F32 | Type::F64) { Some(BinOp::Div) } else { None },
            "and" => Some(BinOp::BitAnd), "or" => Some(BinOp::BitOr), "xor" => Some(BinOp::BitXor),
            _ => None,
        };
        if let Some(op) = binop {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                Ok(Expr::BinOp(op, Box::new(v[0].clone()), Box::new(v[1].clone())))
            });
        }
        if stem == "andnot" {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, |_, _, v| {
                Ok(Expr::BinOp(BinOp::BitAnd,
                    Box::new(Expr::UnaryOp(UnOp::BitNot, Box::new(v[0].clone()))),
                    Box::new(v[1].clone())))
            });
        }
        if stem == "min" || stem == "max" {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                let (mut a, mut b) = (v[0].clone(), v[1].clone());
                if unsigned && matches!(lane, Type::U8 | Type::U16 | Type::U32) {
                    let ut = if matches!(lane, Type::U8) { Type::U32 } else if matches!(lane, Type::U16) { Type::U32 } else { Type::U32 };
                    let mask = if matches!(lane, Type::U8) { 0xffi64 } else if matches!(lane, Type::U16) { 0xffffi64 } else { 0xffff_ffffi64 };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap();
                    a = Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Cast(ut_tid, Box::new(a))), Box::new(Expr::Int(mask)));
                    b = Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Cast(ut_tid, Box::new(b))), Box::new(Expr::Int(mask)));
                }
                let cmp = if stem == "min" { BinOp::Lt } else { BinOp::Gt };
                Ok(Expr::Cond(Box::new(Expr::BinOp(cmp, Box::new(a.clone()), Box::new(b.clone()))),
                    Box::new(a), Box::new(b)))
            });
        }
        if stem == "sqrt" {
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, |p, _, v| Ok(p.ix_sqrt(v[0].clone(), &lane)));
        }
        if stem == "rcp" || stem == "rsqrt" {
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, _, v| {
                let one = Expr::Cast(TypeInterner::prim_id(&lane).unwrap(), Box::new(Expr::Int(1)));
                let x = if stem == "rsqrt" { p.ix_sqrt(v[0].clone(), &lane) } else { v[0].clone() };
                Ok(Expr::BinOp(BinOp::Div, Box::new(one), Box::new(x)))
            });
        }
        if stem == "abs" || stem == "neg" {
            if args.len() < 1 { return Err(format!("{} expects 1 argument", orig)); }
            let is_float_abs = stem == "abs" && matches!(lane, Type::F32 | Type::F64);
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                let x = v[0].clone();
                if stem == "neg" {
                    return Ok(Expr::UnaryOp(UnOp::Neg, Box::new(x)));
                }
                if unsigned { return Ok(x); }
                let _ = is_float_abs;
                Ok(Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(x.clone()), Box::new(Expr::Cast(TypeInterner::prim_id(&lane).unwrap(), Box::new(Expr::Int(0)))))),
                    Box::new(Expr::UnaryOp(UnOp::Neg, Box::new(x.clone()))), Box::new(x)))
            });
        }
        if stem == "adds" || stem == "subs" {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let sub = stem == "subs";
            let ty = lane.clone();
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                Ok(Self::ix_sat(v[0].clone(), v[1].clone(), &ty, sub))
            });
        }
        if stem == "avg" {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let ty = lane.clone();
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                let wide = if matches!(ty, Type::U8) { Type::U32 } else { Type::U32 };
                let wide_tid = TypeInterner::prim_id(&wide).unwrap();
                let a = Expr::Cast(wide_tid, Box::new(v[0].clone()));
                let b = Expr::Cast(wide_tid, Box::new(v[1].clone()));
                let s = Expr::BinOp(BinOp::Add, Box::new(Expr::BinOp(BinOp::Add, Box::new(a), Box::new(b))), Box::new(Expr::Int(1)));
                Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap(), Box::new(Expr::BinOp(BinOp::Shr, Box::new(s), Box::new(Expr::Int(1))))))
            });
        }
        if stem == "mulhi" {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let ty = lane.clone();
            let bits = bsize * 8;
            let wide = if bits <= 16 { Type::I32 } else if bits == 32 { Type::I64 } else { Type::I64 };
            let unsigned = matches!(ty, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                let (a, b) = if unsigned {
                    let ut = if bits <= 16 { Type::U32 } else { Type::U64 };
                    let mask = if bits <= 16 { 0xffffi64 } else { 0xffff_ffffi64 };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap();
                    let ca = Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Cast(ut_tid, Box::new(v[0].clone()))), Box::new(Expr::Int(mask)));
                    let cb = Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Cast(ut_tid, Box::new(v[1].clone()))), Box::new(Expr::Int(mask)));
                    (ca, cb)
                } else {
                    let w_tid = TypeInterner::prim_id(&wide).unwrap();
                    (Expr::Cast(w_tid, Box::new(v[0].clone())), Expr::Cast(w_tid, Box::new(v[1].clone())))
                };
                let wt = if unsigned { if bits <= 16 { Type::U32 } else { Type::U64 } } else { wide.clone() };
                let wt_tid = TypeInterner::prim_id(&wt).unwrap();
                let prod = Expr::BinOp(BinOp::Mul, Box::new(Expr::Cast(wt_tid, Box::new(a))), Box::new(Expr::Cast(wt_tid, Box::new(b))));
                let sh = if bits == 16 { 16 } else if bits == 32 { 32 } else { 0 };
                Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap(), Box::new(Expr::BinOp(BinOp::Shr, Box::new(prod), Box::new(Expr::Int(sh))))))
            });
        }
        // Constant / variable shifts.
        if matches!(stem, "slli" | "srli" | "srai" | "sllv" | "srlv" | "srav") {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let ty = lane.clone();
            let bits = bsize * 8;
            let wide_u = if bits <= 8 { Type::U32 } else if bits <= 16 { Type::U32 } else if bits == 32 { Type::U32 } else { Type::U64 };
            let wide_s = if bits <= 32 { Type::I32 } else { Type::I64 };
            let is_left = stem == "slli" || stem == "sllv";
            let is_arith = stem == "srai" || stem == "srav";
            let is_var = stem.ends_with('v');
            if !is_var {
                let sh = self.const_eval_ice(&args[1]).unwrap_or(0) as i64;
                return self.ix_map_vec(ret_lane, lane.clone(), n, &args[..1], move |_, _, v| {
                    let x = if is_left || !is_arith {
                        Expr::Cast(TypeInterner::prim_id(&wide_u).unwrap(), Box::new(v[0].clone()))
                    } else {
                        Expr::Cast(TypeInterner::prim_id(&wide_s).unwrap(), Box::new(v[0].clone()))
                    };
                    let op = if is_left { BinOp::Shl } else { BinOp::Shr };
                    Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap(), Box::new(Expr::BinOp(op, Box::new(x), Box::new(Expr::Int(sh))))))
                });
            } else {
                // variable shift: second arg is vector of counts
                return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, _, v| {
                    let mask = if bits == 64 { 63 } else if bits == 32 { 31 } else if bits == 16 { 15 } else { 7 };
                    let cnt = Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Cast(TypeInterner::prim_id(&wide_s).unwrap(), Box::new(v[1].clone()))), Box::new(Expr::Int(mask)));
                    let x = if is_left || !is_arith {
                        Expr::Cast(TypeInterner::prim_id(&wide_u).unwrap(), Box::new(v[0].clone()))
                    } else {
                        Expr::Cast(TypeInterner::prim_id(&wide_s).unwrap(), Box::new(v[0].clone()))
                    };
                    let op = if is_left { BinOp::Shl } else { BinOp::Shr };
                    Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap(), Box::new(Expr::BinOp(op, Box::new(x), Box::new(cnt)))))
                });
            }
        }
        // Shuffle / permute / blend family.
        if stem.starts_with("shuffle_epi32") || stem == "permute_ps" || stem == "permute_pd" || stem.starts_with("shuffle_ps") || stem.starts_with("shuffle_pd") {
            // stem is already suffix-stripped; handle canonical names below
        }
        if canon.starts_with("shuffle_epi32") {
            let imm = args.get(1).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as i64;
            let l = 4usize;
            let per = 16 / bsize;
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let sel = ((imm >> (2 * j)) & 3) as usize;
                entries.push(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int((block * per + sel) as i64))));
            }
            let _ = l;
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![st]));
        }
        if canon.starts_with("shuffle_ps") || canon.starts_with("shuffle_pd") {
            let imm = args.get(2).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as i64;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let per = 16 / bsize;
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let (src, li) = if matches!(lane, Type::F32) {
                    let sel = ((imm >> (2 * j)) & 3) as usize;
                    (if sel >= 2 { cb.clone() } else { ca.clone() }, if sel >= 2 { sel - 2 } else { sel })
                } else {
                    let sel = ((imm >> j) & 1) as usize;
                    (if sel == 1 { cb.clone() } else { ca.clone() }, j)
                };
                entries.push(Expr::Index(Box::new(src), Box::new(Expr::Int((block * per + li) as i64))));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        if canon.starts_with("permute_ps") || canon.starts_with("permute_pd") {
            let imm = args.get(1).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as i64;
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let per = 16 / bsize;
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let (base, sel) = if matches!(lane, Type::F32) {
                    (block * per, ((imm >> (2 * j)) & 3) as usize)
                } else {
                    // pd: one selector bit per lane inside each 128 pair
                    let bit_shift = if bytes == 16 { j } else { i };
                    (block * per, ((imm >> bit_shift) & 1) as usize)
                };
                entries.push(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int((base + sel).min(n as usize - 1) as i64))));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![st]));
        }
        if canon.starts_with("shuffle_epi8") || canon.starts_with("pshufb") {
            let lt = Type::I8;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..nn {
                let block = (i / 16) * 16;
                let idx = Expr::Cast(TID_I32, Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))));
                let valid = Expr::BinOp(BinOp::Ge, Box::new(idx.clone()), Box::new(Expr::Int(0)));
                let li = Expr::BinOp(BinOp::BitAnd, Box::new(idx), Box::new(Expr::Int(15)));
                let lv = Expr::Index(Box::new(ca.clone()), Box::new(Expr::BinOp(BinOp::Add, Box::new(Expr::Int(block as i64)), Box::new(li))));
                entries.push(Expr::Cond(Box::new(valid), Box::new(Expr::Cast(TID_I8, Box::new(lv))), Box::new(Expr::Int(0))));
            }
            let rt = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(rt, lt, entries, vec![sa, sb]));
        }
        if canon.starts_with("blend_ps") || canon.starts_with("blend_pd") {
            let imm = args.get(2).and_then(|e| self.const_eval_ice(e)).unwrap_or(0) as i64;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let sel = (imm >> (i % 8)) & 1;
                let src = if sel != 0 { cb.clone() } else { ca.clone() };
                entries.push(Expr::Index(Box::new(src), Box::new(Expr::Int(i as i64))));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        if canon.starts_with("blendv_ps") || canon.starts_with("blendv_pd") || canon.starts_with("blendv_epi8") {
            if args.len() < 3 { return Err(format!("{} expects 3 arguments", orig)); }
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let mt = if canon.contains("epi8") { Type::I8 } else { lane.clone() };
            let (tm, _, sm) = self.ix_mat(args[2].clone(), Some(Self::ix_vty(mt.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let mt_tid = self.intern_ty(Self::ix_vty(mt.clone(), n));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let cm = Expr::Cast(mt_tid, Box::new(Expr::Ident(tm)));
            let mut entries = Vec::new();
            for i in 0..n {
                let m = Expr::Index(Box::new(cm.clone()), Box::new(Expr::Int(i as i64)));
                let cond = Expr::BinOp(BinOp::Lt, Box::new(Expr::Cast(TID_I64, Box::new(m))), Box::new(Expr::Int(0)));
                entries.push(Expr::Cond(Box::new(cond),
                    Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))),
                    Box::new(Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64))))));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb, sm]));
        }
        // Conversions.
        if canon.starts_with("cvtps_pd") {
            let out_lane = Type::F64;
            let in_n = 4usize;
            if args.is_empty() { return Err(format!("{} expects 1 argument", orig)); }
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::F32, in_n)));
            let vtid = self.intern_ty(Self::ix_vty(Type::F32, in_n));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let out_tid = self.intern_ty(out_lane.clone());
            let entries: Vec<Expr> = (0..in_n).map(|i| Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Self::ix_vty(out_lane.clone(), in_n);
            return Ok(self.ix_build_vec_from_entries(ret, out_lane, entries, vec![st]));
        }
        if canon.starts_with("cvtpd_ps") {
            let out_lane = Type::F32;
            let in_n = Self::ix_bytes_to_lanes(&Type::F64, bytes);
            if args.is_empty() { return Err(format!("{} expects 1 argument", orig)); }
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::F64, in_n)));
            let vtid = self.intern_ty(Self::ix_vty(Type::F64, in_n));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let out_tid = self.intern_ty(out_lane.clone());
            let entries: Vec<Expr> = (0..in_n).map(|i| Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Self::ix_vty(out_lane.clone(), in_n);
            return Ok(self.ix_build_vec_from_entries(ret, out_lane, entries, vec![st]));
        }
        if canon.starts_with("cvtepi32_ps") || canon.starts_with("cvtdq2ps") {
            let in_lane = Type::I32;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn).map(|i| Expr::Cast(TID_F32, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Self::ix_vty(Type::F32, nn);
            return Ok(self.ix_build_vec_from_entries(ret, Type::F32, entries, vec![st]));
        }
        if canon.starts_with("cvttps_epi32") || canon.starts_with("cvtps_epi32") {
            let in_lane = Type::F32;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn).map(|i| Expr::Cast(TID_I32, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(ret, Type::I32, entries, vec![st]));
        }
        if canon.starts_with("cvttpd_epi32") || canon.starts_with("cvtpd_epi32") {
            let in_lane = Type::F64;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn).map(|i| Expr::Cast(TID_I32, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(ret, Type::I32, entries, vec![st]));
        }
        if canon.starts_with("cvtdq2pd") {
            let nn = Self::ix_bytes_to_lanes(&Type::I32, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::I32, nn)));
            let vtid = self.intern_ty(Self::ix_vty(Type::I32, nn));
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn).map(|i| Expr::Cast(TID_F64, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
            let ret = Self::ix_vty(Type::F64, nn);
            return Ok(self.ix_build_vec_from_entries(ret, Type::F64, entries, vec![st]));
        }
        // Sign/zero extension conversions: cvtepi8_epi32 etc.
        if canon.starts_with("cvtepi") || canon.starts_with("cvtepu") || canon.starts_with("cvtsepi") || canon.starts_with("cvtusepi") {
            let parts: Vec<&str> = canon.split('_').collect();
            if parts.len() >= 2 {
                let src_name = parts[0].trim_start_matches("cvt").trim_start_matches("s").trim_start_matches("us").trim_start_matches("e").trim_start_matches("p");
                // More robust: parse source/dest from known name patterns left in original canon.
                let unsigned_src = parts[0].starts_with("cvtepu") || parts[0].starts_with("cvtusepi");
                let (src_bits, dst_bits) = if let Some(pos) = canon.find("epi") {
                    let rest = &canon[pos + 3..];
                    let mut it = rest.split("_epi");
                    let a = it.next().unwrap_or("32");
                    let b = it.next().unwrap_or("");
                    (a.trim_matches(|c: char| !c.is_ascii_digit()).parse::<usize>().unwrap_or(32),
                     b.trim_matches(|c: char| !c.is_ascii_digit()).parse::<usize>().unwrap_or(32))
                } else { (32, 32) };
                let _ = (src_name, dst_bits);
                let src_lane = match (src_bits, unsigned_src) {
                    (8, false) => Type::I8, (8, true) => Type::U8,
                    (16, false) => Type::I16, (16, true) => Type::U16,
                    (32, false) => Type::I32, (32, true) => Type::U32,
                    _ => Type::I64,
                };
                let dst_lane = match dst_bits { 8 => Type::I8, 16 => Type::I16, 32 => Type::I32, _ => Type::I64 };
                let out_n = dst_bits / 8;
                let out_n = out_n.min(bytes / (dst_bits / 8)).max(1);
                let src_n = src_bits / 8;
                let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(src_lane.clone(), src_n)));
                let vtid = self.intern_ty(Self::ix_vty(src_lane.clone(), src_n));
                let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
                let dst_tid = self.intern_ty(dst_lane.clone());
                let entries: Vec<Expr> = (0..out_n).map(|i| Expr::Cast(dst_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))).collect();
                let ret = Self::ix_vty(dst_lane.clone(), out_n);
                return Ok(self.ix_build_vec_from_entries(ret, dst_lane, entries, vec![st]));
            }
        }
        // FMA family.
        if matches!(stem, "fmadd" | "fmsub" | "fnmadd" | "fnmsub" | "fmaddsub" | "fmsubadd") {
            if args.len() < 3 { return Err(format!("{} expects 3 arguments", orig)); }
            let scalar = scalar_op;
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |_, i, v| {
                if scalar && i > 0 { return Ok(v[0].clone()); }
                let ab = Expr::BinOp(BinOp::Mul, Box::new(v[0].clone()), Box::new(v[1].clone()));
                let expr = match stem {
                    "fmadd" => Expr::BinOp(BinOp::Add, Box::new(ab), Box::new(v[2].clone())),
                    "fmsub" => Expr::BinOp(BinOp::Sub, Box::new(ab), Box::new(v[2].clone())),
                    "fnmadd" => Expr::BinOp(BinOp::Sub, Box::new(v[2].clone()), Box::new(ab)),
                    "fnmsub" => Expr::UnaryOp(UnOp::Neg, Box::new(Expr::BinOp(BinOp::Add, Box::new(ab), Box::new(v[2].clone())))),
                    "fmaddsub" => if i % 2 == 0 { Expr::BinOp(BinOp::Add, Box::new(ab), Box::new(v[2].clone())) }
                                  else { Expr::BinOp(BinOp::Sub, Box::new(ab), Box::new(v[2].clone())) },
                    _ => if i % 2 == 0 { Expr::BinOp(BinOp::Sub, Box::new(ab), Box::new(v[2].clone())) }
                         else { Expr::BinOp(BinOp::Add, Box::new(ab), Box::new(v[2].clone())) },
                };
                Ok(expr)
            });
        }
        // Unpack (per 128-bit lane).
        if stem == "unpacklo" || stem == "unpackhi" {
            let per = 16 / bsize;
            let half = per / 2;
            let hi = stem == "unpackhi";
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let within = i % per;
                let src_idx = block * per + if hi { half } else { 0 } + within / 2;
                let src = if within % 2 == 0 { ca.clone() } else { cb.clone() };
                entries.push(Expr::Index(Box::new(src), Box::new(Expr::Int(src_idx as i64))));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        // Variable integer permute / broadcast lane.
        if canon.starts_with("permutevar") {
            if args.len() < 2 { return Err(format!("{} expects 2 arguments", orig)); }
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let idx_lane = if canon.contains("8x32") || canon.contains("epi32") { Type::I32 } else if canon.contains("epi64") { Type::I64 } else { lane.clone() };
            let (ti, _, si) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(idx_lane.clone(), n)));
            let ca_tid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ci_tid = self.intern_ty(Self::ix_vty(idx_lane.clone(), n));
            let ca = Expr::Cast(ca_tid, Box::new(Expr::Ident(ta)));
            let ci = Expr::Cast(ci_tid, Box::new(Expr::Ident(ti)));
            let mut entries = Vec::new();
            for i in 0..n {
                let idx = Expr::Cast(TID_I64, Box::new(Expr::Index(Box::new(ci.clone()), Box::new(Expr::Int(i as i64)))));
                let mask = if n.is_power_of_two() { (n - 1) as i64 } else { 7 };
                let li = Expr::BinOp(BinOp::BitAnd, Box::new(idx), Box::new(Expr::Int(mask)));
                entries.push(Expr::Index(Box::new(ca.clone()), Box::new(li)));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, si]));
        }
        let _ = (orig, ret_int, ret_lane, n, bsize, stem, args);
        Err(format!("unsupported intrinsic {}", orig))
    }

    // ---------------- NEON intrinsic expansion ----------------

    fn ix_neon_lane(code: &str) -> Option<Type> {
        match code {
            "s8" => Some(Type::I8), "u8" | "p8" => Some(Type::U8),
            "s16" => Some(Type::I16), "u16" | "p16" => Some(Type::U16),
            "s32" => Some(Type::I32), "u32" => Some(Type::U32),
            "s64" => Some(Type::I64), "u64" => Some(Type::U64),
            "f32" => Some(Type::F32), "f64" => Some(Type::F64),
            _ => None,
        }
    }

    fn ix_neon_is128(stem: &str) -> bool {
        stem.ends_with('q') || stem.contains("q_n") || stem.contains("q_lane")
    }

    fn ix_unsigned_like(lane: &Type) -> Type {
        match lane {
            Type::I8 => Type::U8, Type::I16 => Type::U16,
            Type::I32 | Type::F32 => Type::U32,
            Type::I64 | Type::F64 => Type::U64,
            other => other.clone(),
        }
    }

    fn ix_signed_like(lane: &Type) -> Type {
        match lane {
            Type::U8 => Type::I8, Type::U16 => Type::I16,
            Type::U32 | Type::F32 => Type::I32,
            Type::U64 | Type::F64 => Type::I64,
            other => other.clone(),
        }
    }

    fn ix_wider_lane(lane: &Type) -> Option<Type> {
        match lane {
            Type::I8 => Some(Type::I16), Type::U8 => Some(Type::U16),
            Type::I16 => Some(Type::I32), Type::U16 => Some(Type::U32),
            Type::I32 => Some(Type::I64), Type::U32 => Some(Type::U64),
            _ => None,
        }
    }

    fn ix_narrow_lane(lane: &Type) -> Option<Type> {
        match lane {
            Type::I16 => Some(Type::I8), Type::U16 => Some(Type::U8),
            Type::I32 => Some(Type::I16), Type::U32 => Some(Type::U16),
            Type::I64 => Some(Type::I32), Type::U64 => Some(Type::U32),
            _ => None,
        }
    }

    fn ix_map_vec_out<F>(&mut self, ret_ty: Type, out_lane: Type, in_lane: Type, n: usize, args: &[Expr], mut f: F) -> Result<Expr, String>
    where F: FnMut(&mut Self, usize, &[Expr]) -> Result<Expr, String> {
        let (syms, is_vec, stmts) = self.ix_mat_lane_vec(args, &in_lane, n);
        let out_vec = Self::ix_vty(out_lane.clone(), n);
        let res = self.alloc_local("", out_vec.clone());
        let mut entries = Vec::with_capacity(n);
        let out_tid = self.intern_ty(out_lane.clone());
        for i in 0..n {
            let vals = Self::ix_lane_vals(&syms, &is_vec, i);
            let v = f(self, i, &vals)?;
            entries.push(InitEntry { designator: vec![], value: Expr::Cast(out_tid, Box::new(v)) });
        }
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(res)),
            Box::new(Expr::CompoundLit { sym: res, entries }))));
        let result = Expr::Ident(res);
        let result = if ret_ty == out_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, Box::new(result))
        };
        Ok(Expr::StmtExpr { stmts: all, value: Box::new(result) })
    }

    fn ix_fold_scalar(&self, stmts: Vec<Stmt>, value: Expr, ty: &Type) -> Expr {
        Expr::StmtExpr { stmts, value: Box::new(Expr::Cast(TypeInterner::prim_id(ty).unwrap(), Box::new(value))) }
    }

    fn ix_clamp_narrow(x: Expr, in_lane: &Type, out_lane: &Type, unsigned_out: bool) -> Expr {
        let signed_in = matches!(in_lane, Type::I8 | Type::I16 | Type::I32 | Type::I64);
        let out_bits = crate::ast::type_size(out_lane) * 8;
        let (minv, maxv): (i64, i64) = if unsigned_out {
            (0, if out_bits >= 64 { i64::MAX } else { (1i64 << out_bits) - 1 })
        } else {
            (-(1i64 << (out_bits - 1)), (1i64 << (out_bits - 1)) - 1)
        };
        let xw = Expr::Cast(TID_I64, Box::new(x));
        let clamped = Expr::Cond(
            Box::new(Expr::BinOp(BinOp::Lt, Box::new(xw.clone()), Box::new(Expr::Int(minv)))),
            Box::new(Expr::Int(minv)),
            Box::new(Expr::Cond(
                Box::new(Expr::BinOp(BinOp::Gt, Box::new(xw.clone()), Box::new(Expr::Int(maxv)))),
                Box::new(Expr::Int(maxv)),
                Box::new(xw),
            )),
        );
        let _ = signed_in;
        Expr::Cast(TypeInterner::prim_id(out_lane).unwrap(), Box::new(clamped))
    }

    fn ix_expand_neon(&mut self, intr: &str, args: Vec<Expr>) -> Result<Expr, String> {
        // Conversions with two type suffixes: vcvt[q]_<out>_<in>.
        if intr.starts_with("vcvt") {
            let toks: Vec<&str> = intr[4..].split('_').collect();
            let codes: Vec<usize> = toks.iter().enumerate()
                .filter(|(_, t)| Self::ix_neon_lane(t).is_some()).map(|(i, _)| i).collect();
            if codes.len() >= 2 {
                let oi = codes[codes.len() - 2];
                let ii = codes[codes.len() - 1];
                let out_lane = Self::ix_neon_lane(toks[oi]).unwrap();
                let in_lane = Self::ix_neon_lane(toks[ii]).unwrap();
                let is128 = toks[..oi].iter().any(|t| t.contains('q'));
                let bytes = if is128 { 16 } else { 8 };
                let in_n = (bytes / crate::ast::type_size(&in_lane)).max(1);
                let out_n = (bytes / crate::ast::type_size(&out_lane)).max(1);
                if args.len() != 1 { return Err(format!("__builtin_neon_{} expects 1 argument", intr)); }
                let in_vty = Self::ix_vty(in_lane.clone(), in_n);
                let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), Some(in_vty.clone()));
                let in_vtid = self.intern_ty(in_vty);
                let out_tid = self.intern_ty(out_lane.clone());
                let cv = Expr::Cast(in_vtid, Box::new(Expr::Ident(t)));
                let entries: Vec<Expr> = (0..out_n).map(|i| {
                    if i < in_n {
                        Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))))
                    } else {
                        Expr::Cast(out_tid, Box::new(Expr::Int(0)))
                    }
                }).collect();
                let rt = Self::ix_vty(out_lane.clone(), out_n);
                return Ok(self.ix_build_vec_from_entries(rt, out_lane, entries, vec![st]));
            }
        }
        let (stem, code) = intr.rsplit_once('_').ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
        let lane = Self::ix_neon_lane(code).ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
        let elem_size = crate::ast::type_size(&lane).max(1);
        let is128 = Self::ix_neon_is128(stem);
        let bytes = if is128 { 16 } else { 8 };
        let n = (bytes / elem_size).max(1);
        let vty = Self::ix_vty(lane.clone(), n);

        // Loads / stores.
        if stem == "vld1" || stem == "vld1q" {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects a pointer", intr)); }
            return Ok(self.ix_load_vec(vty, lane, n, args.into_iter().next().unwrap()));
        }
        if stem == "vst1" || stem == "vst1q" {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects pointer and value", intr)); }
            let mut it = args.into_iter();
            let ptr = it.next().unwrap();
            let val = it.next().unwrap();
            return Ok(self.ix_store_vec(lane, n, ptr, val));
        }
        // Broadcasts.
        if matches!(stem, "vdup_n" | "vdupq_n" | "vmov_n" | "vmovq_n") {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects an argument", intr)); }
            let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), None);
            let entries: Vec<Expr> = (0..n).map(|_| Expr::Ident(t)).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        // Combine two half vectors / extract halves.
        if stem == "vcombine" {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let n_in = (8 / elem_size).max(1);
            let n_out = n_in * 2;
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            let out_vty = Self::ix_vty(lane.clone(), n_out);
            let mut it = args.into_iter();
            let (t0, _, s0) = self.ix_mat(it.next().unwrap(), Some(in_vty.clone()));
            let (t1, _, s1) = self.ix_mat(it.next().unwrap(), Some(in_vty.clone()));
            let in_vtid = self.intern_ty(in_vty);
            let c0 = Expr::Cast(in_vtid, Box::new(Expr::Ident(t0)));
            let c1 = Expr::Cast(in_vtid, Box::new(Expr::Ident(t1)));
            let mut entries = Vec::new();
            for i in 0..n_in { entries.push(Expr::Index(Box::new(c0.clone()), Box::new(Expr::Int(i as i64)))); }
            for i in 0..n_in { entries.push(Expr::Index(Box::new(c1.clone()), Box::new(Expr::Int(i as i64)))); }
            return Ok(self.ix_build_vec_from_entries(out_vty, lane, entries, vec![s0, s1]));
        }
        if stem == "vget_low" || stem == "vget_high" {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects an argument", intr)); }
            let n_in = (16 / elem_size).max(1);
            let n_out = (n_in / 2).max(1);
            let off = if stem == "vget_high" { n_out } else { 0 };
            let out_ty = Self::ix_vty(lane.clone(), n_out);
            return Ok(self.ix_extract_vec(out_ty, lane, n_out, args.into_iter().next().unwrap(), n_in, off));
        }
        if stem == "vext" || stem == "vextq" {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let imm = (args.get(2).and_then(|e| self.const_eval_ice(e)).unwrap_or(0).max(0) as usize) % n;
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(it.next().unwrap(), Some(vty.clone()));
            let (tb, _, sb) = self.ix_mat(it.next().unwrap(), Some(vty.clone()));
            let vtid = self.intern_ty(vty.clone());
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let j = i + imm;
                let src = if j < n { ca.clone() } else { cb.clone() };
                let idx = if j < n { j } else { j - n };
                entries.push(Expr::Index(Box::new(src), Box::new(Expr::Int(idx as i64))));
            }
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sa, sb]));
        }
        // Lane get/set and load/store lane.
        if stem == "vget_lane" || stem == "vgetq_lane" {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let ln = if stem == "vgetq_lane" { (16 / elem_size).max(1) } else { (8 / elem_size).max(1) };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[1]).unwrap_or(0).max(0) as usize) % ln;
            let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), Some(lvty.clone()));
            let lvtid = self.intern_ty(lvty);
            let lane_tid = self.intern_ty(lane);
            let cv = Expr::Cast(lvtid, Box::new(Expr::Ident(t)));
            let idx = Expr::Index(Box::new(cv), Box::new(Expr::Int(imm as i64)));
            return Ok(Expr::StmtExpr { stmts: vec![st], value: Box::new(Expr::Cast(lane_tid, Box::new(idx))) });
        }
        if stem == "vset_lane" || stem == "vsetq_lane" {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let ln = if stem == "vsetq_lane" { (16 / elem_size).max(1) } else { (8 / elem_size).max(1) };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let (ts, _, ss) = self.ix_mat(it.next().unwrap(), None);
            let (tv, _, sv) = self.ix_mat(it.next().unwrap(), Some(lvty.clone()));
            let lvtid = self.intern_ty(lvty.clone());
            let cv = Expr::Cast(lvtid, Box::new(Expr::Ident(tv)));
            let entries: Vec<Expr> = (0..ln).map(|i| {
                if i == imm { Expr::Ident(ts) } else { Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64))) }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(lvty, lane, entries, vec![ss, sv]));
        }
        if stem == "vld1_lane" || stem == "vld1q_lane" {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let ln = if stem == "vld1q_lane" { (16 / elem_size).max(1) } else { (8 / elem_size).max(1) };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let ptr = it.next().unwrap();
            let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
            let (tv, _, sv) = self.ix_mat(it.next().unwrap(), Some(lvty.clone()));
            let lvtid = self.intern_ty(lvty.clone());
            let cv = Expr::Cast(lvtid, Box::new(Expr::Ident(tv)));
            let p = Expr::Ident(pt);
            let mut entries = Vec::new();
            for i in 0..ln {
                if i == imm { entries.push(Expr::Index(Box::new(p.clone()), Box::new(Expr::Int(0)))); }
                else { entries.push(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))); }
            }
            return Ok(self.ix_build_vec_from_entries(lvty, lane, entries, vec![sp, sv]));
        }
        if stem == "vst1_lane" || stem == "vst1q_lane" {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let ln = if stem == "vst1q_lane" { (16 / elem_size).max(1) } else { (8 / elem_size).max(1) };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let ptr = it.next().unwrap();
            let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
            let (tv, _, sv) = self.ix_mat(it.next().unwrap(), Some(lvty.clone()));
            let lvtid = self.intern_ty(lvty);
            let cv = Expr::Cast(lvtid, Box::new(Expr::Ident(tv)));
            let lhs = Expr::Index(Box::new(Expr::Ident(pt)), Box::new(Expr::Int(0)));
            let rhs = Expr::Index(Box::new(cv), Box::new(Expr::Int(imm as i64)));
            let st = Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs)));
            return Ok(Expr::StmtExpr { stmts: vec![sp, sv, st], value: Box::new(Expr::Int(0)) });
        }
        // Horizontal reductions.
        let rbase = stem.strip_suffix('q').unwrap_or(stem);
        if matches!(rbase, "vaddv" | "vaddlv" | "vmaxv" | "vminv") {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects an argument", intr)); }
            let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), Some(vty.clone()));
            let vtid = self.intern_ty(vty);
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let out_lane = if rbase == "vaddlv" {
                Self::ix_wider_lane(&lane).unwrap_or_else(|| lane.clone())
            } else { lane.clone() };
            let out_tid = self.intern_ty(out_lane.clone());
            let mut acc: Option<Expr> = None;
            for i in 0..n {
                let x = Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))));
                acc = Some(match acc {
                    None => x,
                    Some(a) => match rbase {
                        "vmaxv" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(a.clone()), Box::new(x.clone()))), Box::new(a), Box::new(x)),
                        "vminv" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()), Box::new(x.clone()))), Box::new(a), Box::new(x)),
                        _ => Expr::BinOp(BinOp::Add, Box::new(a), Box::new(x)),
                    },
                });
            }
            let res = acc.unwrap_or(Expr::Int(0));
            return Ok(self.ix_fold_scalar(vec![st], res, &out_lane));
        }
        // Shifts by immediate.
        if let Some(base_q) = stem.strip_suffix("_n") {
            let opn = base_q.strip_suffix('q').unwrap_or(base_q);
            if matches!(opn, "vshl" | "vshr" | "vqshl" | "vqrshl") {
                if args.is_empty() { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
                let imm = (args.get(1).and_then(|e| self.const_eval_ice(e)).unwrap_or(0).max(0) as usize) % 64;
                let left = opn == "vshl" || opn == "vqshl" || opn == "vqrshl";
                let op = if left { BinOp::Shl } else { BinOp::Shr };
                let arg0 = vec![args.into_iter().next().unwrap()];
                return self.ix_map_vec(vty, lane, n, &arg0, move |_, _, v| {
                    Ok(Expr::BinOp(op, Box::new(v[0].clone()), Box::new(Expr::Int(imm as i64))))
                });
            }
        }
        // Widening / narrowing moves and arithmetic.
        if stem == "vmovl" {
            let out_lane = Self::ix_wider_lane(&lane).ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let in_n = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), in_n);
            let in_vty = Self::ix_vty(lane.clone(), in_n);
            let (t, _, st) = self.ix_mat(args.into_iter().next().ok_or_else(|| format!("__builtin_neon_{} expects 1 argument", intr))?, Some(in_vty.clone()));
            let in_vtid = self.intern_ty(in_vty);
            let cv = Expr::Cast(in_vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..in_n).map(|i| Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))).collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![st]));
        }
        if matches!(stem, "vmovn" | "vqmovn" | "vqmovun") {
            let out_lane = Self::ix_narrow_lane(&lane).ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let in_n = (16 / elem_size).max(1);
            let in_vty = Self::ix_vty(lane.clone(), in_n);
            let out_vty = Self::ix_vty(out_lane.clone(), in_n);
            let (t, _, st) = self.ix_mat(args.into_iter().next().ok_or_else(|| format!("__builtin_neon_{} expects 1 argument", intr))?, Some(in_vty.clone()));
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let cv = Expr::Cast(in_vtid, Box::new(Expr::Ident(t)));
            let unsigned_out = matches!(out_lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            let entries: Vec<Expr> = (0..in_n).map(|i| {
                let x = Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)));
                if stem == "vmovn" {
                    Expr::Cast(out_tid, Box::new(x))
                } else {
                    Self::ix_clamp_narrow(x, &lane, &out_lane, unsigned_out)
                }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![st]));
        }
        if stem == "vaddl" || stem == "vsubl" {
            let out_lane = Self::ix_wider_lane(&lane).ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let n_in = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), n_in);
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(it.next().unwrap(), Some(in_vty.clone()));
            let (tb, _, sb) = self.ix_mat(it.next().unwrap(), Some(in_vty.clone()));
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let ca = Expr::Cast(in_vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(in_vtid, Box::new(Expr::Ident(tb)));
            let op = if stem == "vaddl" { BinOp::Add } else { BinOp::Sub };
            let entries: Vec<Expr> = (0..n_in).map(|i| {
                let a = Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)))));
                let b = Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))));
                Expr::BinOp(op, Box::new(a), Box::new(b))
            }).collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![sa, sb]));
        }
        if stem == "vaddw" || stem == "vsubw" {
            let out_lane = Self::ix_wider_lane(&lane).ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let n_in = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), n_in);
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(it.next().unwrap(), Some(out_vty.clone()));
            let (tb, _, sb) = self.ix_mat(it.next().unwrap(), Some(in_vty.clone()));
            let out_vtid = self.intern_ty(out_vty.clone());
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let ca = Expr::Cast(out_vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(in_vtid, Box::new(Expr::Ident(tb)));
            let op = if stem == "vaddw" { BinOp::Add } else { BinOp::Sub };
            let entries: Vec<Expr> = (0..n_in).map(|i| {
                let a = Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)));
                let b = Expr::Cast(out_tid, Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))));
                Expr::BinOp(op, Box::new(a), Box::new(b))
            }).collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![sa, sb]));
        }
        // Normalise `vaddq_*` -> `vadd`, `vmulq_n_*` -> `vmul`.
        let opname_owned: String;
        let opname: &str = if let Some(base_q) = stem.strip_suffix("_n") {
            opname_owned = base_q.strip_suffix('q').unwrap_or(base_q).to_string();
            &opname_owned
        } else {
            opname_owned = stem.strip_suffix('q').unwrap_or(stem).to_string();
            &opname_owned
        };

        // Bit-select with possibly different mask type.
        if opname == "vbsl" {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let mask_lane = Self::ix_unsigned_like(&lane);
            let mask_vty = Self::ix_vty(mask_lane.clone(), n);
            let mut it = args.into_iter();
            let (tm, _, sm) = self.ix_mat(it.next().unwrap(), Some(mask_vty.clone()));
            let (ta, _, sa) = self.ix_mat(it.next().unwrap(), Some(vty.clone()));
            let (tb, _, sb) = self.ix_mat(it.next().unwrap(), Some(vty.clone()));
            let mask_vtid = self.intern_ty(mask_vty);
            let vtid = self.intern_ty(vty.clone());
            let cm = Expr::Cast(mask_vtid, Box::new(Expr::Ident(tm)));
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, Box::new(Expr::Ident(tb)));
            let entries: Vec<Expr> = (0..n).map(|i| {
                let c = Expr::BinOp(BinOp::Ne,
                    Box::new(Expr::Index(Box::new(cm.clone()), Box::new(Expr::Int(i as i64)))),
                    Box::new(Expr::Int(0)));
                Expr::Cond(Box::new(c),
                    Box::new(Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)))),
                    Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))))
            }).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sm, sa, sb]));
        }
        // Comparisons producing all-ones / zero masks.
        if matches!(opname, "vceq" | "vcge" | "vcgt" | "vcle" | "vclt" | "vtst") {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let ret_lane = Self::ix_unsigned_like(&lane);
            let ret_lane = match ret_lane {
                Type::U8 | Type::U16 | Type::U32 | Type::U64 => ret_lane,
                _ => Type::U32,
            };
            let ret_vty = Self::ix_vty(ret_lane.clone(), n);
            let ret_tid = self.intern_ty(ret_lane.clone());
            let ones = Expr::Cast(ret_tid, Box::new(Expr::UInt(u64::MAX)));
            let zero = Expr::Cast(ret_tid, Box::new(Expr::Int(0)));
            let opn = opname.to_string();
            return self.ix_map_vec_out(ret_vty, ret_lane, lane, n, &args[..2], move |_, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                let cond = match opn.as_str() {
                    "vceq" => Expr::BinOp(BinOp::Eq, Box::new(a), Box::new(b)),
                    "vcge" => Expr::BinOp(BinOp::Ge, Box::new(a), Box::new(b)),
                    "vcgt" => Expr::BinOp(BinOp::Gt, Box::new(a), Box::new(b)),
                    "vcle" => Expr::BinOp(BinOp::Le, Box::new(a), Box::new(b)),
                    "vclt" => Expr::BinOp(BinOp::Lt, Box::new(a), Box::new(b)),
                    _ => Expr::BinOp(BinOp::Ne,
                        Box::new(Expr::BinOp(BinOp::BitAnd, Box::new(a), Box::new(b))),
                        Box::new(Expr::Int(0))),
                };
                Ok(Expr::Cond(Box::new(cond), Box::new(ones.clone()), Box::new(zero.clone())))
            });
        }
        // Select / min / max / absolute difference.
        if matches!(opname, "vmax" | "vmin" | "vabd") {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let opn = opname.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |_, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                Ok(match opn.as_str() {
                    "vmax" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(a.clone()), Box::new(b.clone()))), Box::new(a), Box::new(b)),
                    "vmin" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()), Box::new(b.clone()))), Box::new(a), Box::new(b)),
                    _ => Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(a.clone()), Box::new(b.clone()))),
                        Box::new(Expr::BinOp(BinOp::Sub, Box::new(a.clone()), Box::new(b.clone()))),
                        Box::new(Expr::BinOp(BinOp::Sub, Box::new(b), Box::new(a)))),
                })
            });
        }
        if matches!(opname, "vmla" | "vmls" | "vfma" | "vfms") {
            if args.len() < 3 { return Err(format!("__builtin_neon_{} expects 3 arguments", intr)); }
            let sub = opname == "vmls" || opname == "vfms";
            return self.ix_map_vec(vty, lane, n, &args[..3], move |_, _, v| {
                let prod = Expr::BinOp(BinOp::Mul, Box::new(v[1].clone()), Box::new(v[2].clone()));
                let op = if sub { BinOp::Sub } else { BinOp::Add };
                Ok(Expr::BinOp(op, Box::new(v[0].clone()), Box::new(prod)))
            });
        }
        if opname == "vqadd" || opname == "vqsub" {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let sub = opname == "vqsub";
            let l = lane.clone();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |_, _, v| {
                Ok(Self::ix_sat(v[0].clone(), v[1].clone(), &l, sub))
            });
        }
        // Vector shifts by lane-wise signed counts.
        if matches!(opname, "vshl" | "vshr" | "vashr") {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let scl = Self::ix_signed_like(&lane);
            let sc_vty = Self::ix_vty(scl.clone(), n);
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(it.next().unwrap(), Some(vty.clone()));
            let (tb, _, sb) = self.ix_mat(it.next().unwrap(), Some(sc_vty.clone()));
            let vtid = self.intern_ty(vty.clone());
            let sc_vtid = self.intern_ty(sc_vty);
            let ca = Expr::Cast(vtid, Box::new(Expr::Ident(ta)));
            let cb = Expr::Cast(sc_vtid, Box::new(Expr::Ident(tb)));
            let is_left = opname == "vshl";
            let entries: Vec<Expr> = (0..n).map(|i| {
                let a = Expr::Index(Box::new(ca.clone()), Box::new(Expr::Int(i as i64)));
                let c = Expr::Cast(TID_I64, Box::new(Expr::Index(Box::new(cb.clone()), Box::new(Expr::Int(i as i64)))));
                let negc = Expr::UnaryOp(UnOp::Neg, Box::new(c.clone()));
                let cond = Expr::BinOp(BinOp::Ge, Box::new(c.clone()), Box::new(Expr::Int(0)));
                let left = Expr::BinOp(BinOp::Shl, Box::new(a.clone()), Box::new(c));
                let right = Expr::BinOp(BinOp::Shr, Box::new(a), Box::new(negc));
                if is_left {
                    Expr::Cond(Box::new(cond), Box::new(left), Box::new(right))
                } else {
                    Expr::Cond(Box::new(cond), Box::new(right), Box::new(left))
                }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sa, sb]));
        }
        if opname == "vbit" || opname == "vbif" || opname == "vbsl" {
            return Err(format!("unsupported NEON intrinsic {}", intr));
        }
        // Reversal within 64/32/16-bit blocks.
        if matches!(opname, "vrev64" | "vrev32" | "vrev16") {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects an argument", intr)); }
            let unit_bytes = match opname { "vrev64" => 8, "vrev32" => 4, _ => 2 };
            let bl = (unit_bytes / elem_size).max(1);
            let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), Some(vty.clone()));
            let vtid = self.intern_ty(vty.clone());
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..n).map(|i| {
                let block = i / bl;
                let within = i % bl;
                let idx = block * bl + (bl - 1 - within);
                Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(idx as i64)))
            }).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        // Unary vector operations.
        if matches!(opname, "vabs" | "vneg" | "vnot" | "vmvn" | "vsqrt" | "vrecpe" | "vrsqrte") {
            if args.is_empty() { return Err(format!("__builtin_neon_{} expects an argument", intr)); }
            let opn = opname.to_string();
            let l = lane.clone();
            let arg0 = vec![args.into_iter().next().unwrap()];
            return self.ix_map_vec(vty, lane, n, &arg0, move |s, _, v| {
                let a = v[0].clone();
                Ok(match opn.as_str() {
                    "vabs" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()), Box::new(Expr::Int(0)))),
                        Box::new(Expr::UnaryOp(UnOp::Neg, Box::new(a.clone()))), Box::new(a)),
                    "vneg" => Expr::UnaryOp(UnOp::Neg, Box::new(a)),
                    "vnot" | "vmvn" => Expr::UnaryOp(UnOp::BitNot, Box::new(a)),
                    "vsqrt" => s.ix_sqrt(a, &l),
                    "vrecpe" => Expr::BinOp(BinOp::Div, Box::new(Expr::Float(1.0)), Box::new(a)),
                    _ => Expr::BinOp(BinOp::Div, Box::new(Expr::Float(1.0)), Box::new(s.ix_sqrt(a, &l))),
                })
            });
        }
        // Two-input bitwise helpers.
        if matches!(opname, "vand" | "vorr" | "veor" | "vbic" | "vorn") {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            let opn = opname.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |_, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                Ok(match opn.as_str() {
                    "vand" => Expr::BinOp(BinOp::BitAnd, Box::new(a), Box::new(b)),
                    "vorr" => Expr::BinOp(BinOp::BitOr, Box::new(a), Box::new(b)),
                    "veor" => Expr::BinOp(BinOp::BitXor, Box::new(a), Box::new(b)),
                    "vbic" => Expr::BinOp(BinOp::BitAnd, Box::new(a), Box::new(Expr::UnaryOp(UnOp::BitNot, Box::new(b)))),
                    _ => Expr::BinOp(BinOp::BitOr, Box::new(a), Box::new(Expr::UnaryOp(UnOp::BitNot, Box::new(b)))),
                })
            });
        }
        // Simple binary arithmetic.
        let binop = match opname {
            "vadd" => Some(BinOp::Add),
            "vsub" => Some(BinOp::Sub),
            "vmul" => Some(BinOp::Mul),
            _ => None,
        };
        if let Some(op) = binop {
            if args.len() < 2 { return Err(format!("__builtin_neon_{} expects 2 arguments", intr)); }
            return self.ix_map_vec(vty, lane, n, &args[..2], move |_, _, v| {
                Ok(Expr::BinOp(op, Box::new(v[0].clone()), Box::new(v[1].clone())))
            });
        }
        Err(format!("unsupported NEON intrinsic {}", intr))
    }

    // ---------------- RISC-V Vector (RVV) intrinsic expansion ----------------

    fn ix_rvv_lane_lmul(code: &str) -> Option<(Type, usize)> {
        let lmuls = ["mf8", "mf4", "mf2", "m1", "m2", "m4", "m8"];
        let lm = lmuls.iter().find(|l| code.ends_with(*l))?;
        let base = &code[..code.len() - lm.len()];
        let lane = match base {
            "i8" => Type::I8, "u8" => Type::U8,
            "i16" => Type::I16, "u16" => Type::U16,
            "i32" => Type::I32, "u32" => Type::U32,
            "i64" => Type::I64, "u64" => Type::U64,
            "f32" => Type::F32, "f64" => Type::F64,
            _ => return None,
        };
        let bytes = match *lm {
            "mf8" => 2, "mf4" => 4, "mf2" => 8, "m1" => 16,
            "m2" => 32, "m4" => 64, _ => 128,
        };
        let esz = crate::ast::type_size(&lane);
        if bytes < esz { return None; }
        Some((lane, bytes / esz))
    }

    fn ix_rvv_e_lmul(code: &str) -> Option<usize> {
        if !code.starts_with('e') { return None; }
        let end = code[1..].find(|c: char| !c.is_ascii_digit())? + 1;
        let bits: usize = code[1..end].parse().ok()?;
        let lm = &code[end..];
        let bytes = match lm {
            "mf8" => 2, "mf4" => 4, "mf2" => 8, "m1" => 16,
            "m2" => 32, "m4" => 64, "m8" => 128, _ => return None,
        };
        let esz = bits / 8;
        if esz == 0 || bytes < esz { return None; }
        Some(bytes / esz)
    }

    fn ix_expand_rvv(&mut self, intr: &str, args: Vec<Expr>) -> Result<Expr, String> {
        if let Some(rest) = intr.strip_prefix("vsetvlmax_") {
            let n = Self::ix_rvv_e_lmul(rest).ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            return Ok(Expr::Cast(TID_U64, Box::new(Expr::Int(n as i64))));
        }
        if let Some(rest) = intr.strip_prefix("vsetvl_") {
            let n = Self::ix_rvv_e_lmul(rest).ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            let avl = args.into_iter().next().ok_or_else(|| format!("RVV intrinsic {} expects an argument", intr))?;
            let (t, _, st) = self.ix_mat(avl, Some(Type::U64));
            let cmp = Expr::BinOp(BinOp::Lt, Box::new(Expr::Ident(t)), Box::new(Expr::UInt(n as u64)));
            let val = Expr::Cond(Box::new(cmp), Box::new(Expr::Ident(t)),
                Box::new(Expr::Cast(TID_U64, Box::new(Expr::Int(n as i64)))));
            return Ok(Expr::StmtExpr { stmts: vec![st], value: Box::new(val) });
        }
        // Scalar moves out of lane 0.
        if intr.starts_with("vmv_x_s_") || intr.starts_with("vfmv_f_s_") {
            let parts: Vec<&str> = intr.split('_').collect();
            let tytok = parts.iter().skip(1).find_map(|p| Self::ix_rvv_lane_lmul(p).map(|x| (*p, x)))
                .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            let (lane, n) = tytok.1;
            let vty = Self::ix_vty(lane.clone(), n);
            let arg = args.into_iter().next().ok_or_else(|| format!("RVV intrinsic {} expects an argument", intr))?;
            let (t, _, st) = self.ix_mat(arg, Some(vty.clone()));
            let vtid = self.intern_ty(vty);
            let lane_tid = self.intern_ty(lane);
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(t)));
            let val = Expr::Cast(lane_tid, Box::new(Expr::Index(Box::new(cv), Box::new(Expr::Int(0)))));
            return Ok(Expr::StmtExpr { stmts: vec![st], value: Box::new(val) });
        }
        let parts: Vec<&str> = intr.split('_').collect();
        if parts.is_empty() { return Err(format!("unsupported RVV intrinsic {}", intr)); }
        let op = parts[0];
        let last = *parts.last().unwrap();
        let (lane, n) = Self::ix_rvv_lane_lmul(last)
            .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
        let vty = Self::ix_vty(lane.clone(), n);
        let form = if parts.len() > 2 { parts[1..parts.len() - 1].join("_") } else { String::new() };

        // Vector loads and stores.
        if op.starts_with("vle") || op.starts_with("vse") {
            if op.starts_with("vle") {
                if args.is_empty() { return Err(format!("RVV intrinsic {} expects a pointer", intr)); }
                let mut it = args.into_iter();
                let ptr = it.next().unwrap();
                let vl = it.next();
                let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
                let mut stmts = vec![sp];
                let vl_expr = if let Some(v) = vl {
                    let (tv, _, sv) = self.ix_mat(v, Some(Type::U64));
                    stmts.push(sv);
                    Expr::Ident(tv)
                } else {
                    Expr::UInt(n as u64)
                };
                let p = Expr::Ident(pt);
                let lane_tid = self.intern_ty(lane.clone());
                let entries: Vec<Expr> = (0..n).map(|i| {
                    let cond = Expr::BinOp(BinOp::Lt, Box::new(Expr::UInt(i as u64)), Box::new(vl_expr.clone()));
                    Expr::Cond(Box::new(cond),
                        Box::new(Expr::Index(Box::new(p.clone()), Box::new(Expr::Int(i as i64)))),
                        Box::new(Expr::Cast(lane_tid, Box::new(Expr::Int(0)))))
                }).collect();
                return Ok(self.ix_build_vec_from_entries(vty, lane, entries, stmts));
            } else {
                if args.len() < 2 { return Err(format!("RVV intrinsic {} expects pointer and value", intr)); }
                let mut it = args.into_iter();
                let ptr = it.next().unwrap();
                let val = it.next().unwrap();
                let vl = it.next();
                let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
                let (tv, _, sv) = self.ix_mat(val, Some(vty.clone()));
                let vtid = self.intern_ty(vty);
                let lane_tid = self.intern_ty(lane);
                let cv = Expr::Cast(vtid, Box::new(Expr::Ident(tv)));
                let mut stmts = vec![sp, sv];
                let vl_expr = if let Some(v) = vl {
                    let (tv2, _, sv2) = self.ix_mat(v, Some(Type::U64));
                    stmts.push(sv2);
                    Expr::Ident(tv2)
                } else {
                    Expr::UInt(n as u64)
                };
                let p = Expr::Ident(pt);
                for i in 0..n {
                    let cond = Expr::BinOp(BinOp::Lt, Box::new(Expr::UInt(i as u64)), Box::new(vl_expr.clone()));
                    let lhs = Expr::Index(Box::new(p.clone()), Box::new(Expr::Int(i as i64)));
                    let rhs = Expr::Cast(lane_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))));
                    stmts.push(Stmt::If { cond, then: Box::new(Stmt::Expr(
                        Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs)))), els: None });
                }
                return Ok(Expr::StmtExpr { stmts, value: Box::new(Expr::Int(0)) });
            }
        }
        // Reductions: return a vector with the scalar result in lane 0.
        if op.starts_with("vred") || op.starts_with("vfred") {
            if args.len() < 2 { return Err(format!("RVV intrinsic {} expects a vector and scalar", intr)); }
            let mut it = args.into_iter();
            let vec_arg = it.next().unwrap();
            let init_arg = it.next().unwrap();
            let (tv, _, sv) = self.ix_mat(vec_arg, Some(vty.clone()));
            let vtid = self.intern_ty(vty.clone());
            let lane_tid = self.intern_ty(lane.clone());
            let cv = Expr::Cast(vtid, Box::new(Expr::Ident(tv)));
            let init_ty = self.expr_type(&init_arg);
            let (ti, si) = if matches!(init_ty, Type::Vector(..)) {
                let (t, _, st) = self.ix_mat(init_arg, Some(vty.clone()));
                let lane0 = Expr::Index(Box::new(Expr::Cast(vtid, Box::new(Expr::Ident(t)))), Box::new(Expr::Int(0)));
                (lane0, st)
            } else {
                let (t, _, st) = self.ix_mat(init_arg, None);
                (Expr::Ident(t), st)
            };
            let mut acc = Expr::Cast(lane_tid, Box::new(ti));
            let is_max = op.starts_with("vredmax") || op.starts_with("vfredmax");
            let is_min = op.starts_with("vredmin") || op.starts_with("vfredmin");
            let is_and = op.starts_with("vredand");
            let is_or = op.starts_with("vredor");
            let is_xor = op.starts_with("vredxor");
            for i in 0..n {
                let x = Expr::Cast(lane_tid, Box::new(Expr::Index(Box::new(cv.clone()), Box::new(Expr::Int(i as i64)))));
                acc = if is_max {
                    Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(acc.clone()), Box::new(x.clone()))), Box::new(acc), Box::new(x))
                } else if is_min {
                    Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(acc.clone()), Box::new(x.clone()))), Box::new(acc), Box::new(x))
                } else if is_and {
                    Expr::BinOp(BinOp::BitAnd, Box::new(acc), Box::new(x))
                } else if is_or {
                    Expr::BinOp(BinOp::BitOr, Box::new(acc), Box::new(x))
                } else if is_xor {
                    Expr::BinOp(BinOp::BitXor, Box::new(acc), Box::new(x))
                } else {
                    Expr::BinOp(BinOp::Add, Box::new(acc), Box::new(x))
                };
            }
            let entries: Vec<Expr> = (0..n).map(|i| {
                if i == 0 { acc.clone() } else { Expr::Cast(lane_tid, Box::new(Expr::Int(0))) }
            }).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sv, si]));
        }
        // Broadcast scalar to a vector.
        if (op == "vmv" || op == "vfmv") && (form == "v_x" || form == "v_i" || form == "v_f") {
            if args.is_empty() { return Err(format!("RVV intrinsic {} expects a scalar", intr)); }
            let (t, _, st) = self.ix_mat(args.into_iter().next().unwrap(), None);
            let entries: Vec<Expr> = (0..n).map(|_| Expr::Ident(t)).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        if op == "vid" && form == "v" {
            let lane_tid = self.intern_ty(lane.clone());
            let entries: Vec<Expr> = (0..n).map(|i| Expr::Cast(lane_tid, Box::new(Expr::Int(i as i64)))).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![]));
        }
        // Fused multiply-accumulate forms.
        if matches!(op, "vfmacc" | "vfnmacc" | "vfmsac" | "vfnmsac" | "vmacc" | "vnmsac" | "vmsac") {
            if args.len() < 3 { return Err(format!("RVV intrinsic {} expects 3 arguments", intr)); }
            let opn = op.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..3], move |_, _, v| {
                let prod = Expr::BinOp(BinOp::Mul, Box::new(v[1].clone()), Box::new(v[2].clone()));
                Ok(match opn.as_str() {
                    "vfmacc" | "vmacc" => Expr::BinOp(BinOp::Add, Box::new(v[0].clone()), Box::new(prod)),
                    "vfnmacc" | "vnmsac" => Expr::BinOp(BinOp::Sub, Box::new(v[0].clone()), Box::new(prod)),
                    "vfmsac" | "vmsac" => Expr::BinOp(BinOp::Sub, Box::new(prod), Box::new(v[0].clone())),
                    _ => Expr::BinOp(BinOp::Sub, Box::new(Expr::UnaryOp(UnOp::Neg, Box::new(prod))), Box::new(v[0].clone())),
                })
            });
        }
        // Unary vector operations.
        if form == "v" {
            if args.is_empty() { return Err(format!("RVV intrinsic {} expects an argument", intr)); }
            let opn = op.to_string();
            let l = lane.clone();
            let arg0 = vec![args.into_iter().next().unwrap()];
            return self.ix_map_vec(vty, lane, n, &arg0, move |s, _, v| {
                let a = v[0].clone();
                Ok(match opn.as_str() {
                    "vfsqrt" => s.ix_sqrt(a, &l),
                    "vfsgnj" => a,
                    "vfabs" | "vabs" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(a.clone()), Box::new(Expr::Int(0)))),
                        Box::new(Expr::UnaryOp(UnOp::Neg, Box::new(a.clone()))), Box::new(a)),
                    "vfneg" | "vneg" => Expr::UnaryOp(UnOp::Neg, Box::new(a)),
                    "vnot" => Expr::UnaryOp(UnOp::BitNot, Box::new(a)),
                    "vfrec7" => Expr::BinOp(BinOp::Div, Box::new(Expr::Float(1.0)), Box::new(a)),
                    "vfrsqrt7" => Expr::BinOp(BinOp::Div, Box::new(Expr::Float(1.0)), Box::new(s.ix_sqrt(a, &l))),
                    _ => return Err(format!("unsupported RVV intrinsic {}", opn)),
                })
            });
        }
        // Binary vector-vector / vector-scalar forms.
        if form == "vv" || form == "vx" || form == "vi" || form == "vf" || form == "vs" {
            if args.len() < 2 { return Err(format!("RVV intrinsic {} expects 2 arguments", intr)); }
            let opn = op.to_string();
            let l = lane.clone();
            let reverse = matches!(op, "vrsub" | "vfrsub" | "vfrdiv");
            return self.ix_map_vec(vty, lane, n, &args[..2], move |_, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                let (x, y) = if reverse { (b, a) } else { (a, b) };
                let is_int = matches!(l, Type::I8 | Type::I16 | Type::I32 | Type::I64 |
                    Type::U8 | Type::U16 | Type::U32 | Type::U64);
                Ok(match opn.as_str() {
                    "vadd" | "vfadd" => Expr::BinOp(BinOp::Add, Box::new(x), Box::new(y)),
                    "vsub" | "vfsub" | "vrsub" | "vfrsub" => Expr::BinOp(BinOp::Sub, Box::new(x), Box::new(y)),
                    "vmul" | "vfmul" => Expr::BinOp(BinOp::Mul, Box::new(x), Box::new(y)),
                    "vdiv" | "vfdiv" | "vfrdiv" => Expr::BinOp(BinOp::Div, Box::new(x), Box::new(y)),
                    "vrem" => Expr::BinOp(BinOp::Mod, Box::new(x), Box::new(y)),
                    "vand" => Expr::BinOp(BinOp::BitAnd, Box::new(x), Box::new(y)),
                    "vor" => Expr::BinOp(BinOp::BitOr, Box::new(x), Box::new(y)),
                    "vxor" => Expr::BinOp(BinOp::BitXor, Box::new(x), Box::new(y)),
                    "vsll" => Expr::BinOp(BinOp::Shl, Box::new(x), Box::new(y)),
                    "vsrl" | "vsra" => Expr::BinOp(BinOp::Shr, Box::new(x), Box::new(y)),
                    "vmin" | "vfmin" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(x.clone()), Box::new(y.clone()))), Box::new(x), Box::new(y)),
                    "vmax" | "vfmax" => Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(x.clone()), Box::new(y.clone()))), Box::new(x), Box::new(y)),
                    "vsadd" if is_int => Self::ix_sat(x, y, &l, false),
                    "vssub" if is_int => Self::ix_sat(x, y, &l, true),
                    "vmseq" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap();
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Eq, Box::new(x), Box::new(y))),
                            Box::new(Expr::Cast(l_tid, Box::new(Expr::UInt(u64::MAX)))), Box::new(Expr::Cast(l_tid, Box::new(Expr::Int(0)))))
                    }
                    "vmsne" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap();
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Ne, Box::new(x), Box::new(y))),
                            Box::new(Expr::Cast(l_tid, Box::new(Expr::UInt(u64::MAX)))), Box::new(Expr::Cast(l_tid, Box::new(Expr::Int(0)))))
                    }
                    "vmslt" | "vmsltu" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap();
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Lt, Box::new(x), Box::new(y))),
                            Box::new(Expr::Cast(l_tid, Box::new(Expr::UInt(u64::MAX)))), Box::new(Expr::Cast(l_tid, Box::new(Expr::Int(0)))))
                    }
                    "vmsgt" | "vmsgtu" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap();
                        Expr::Cond(Box::new(Expr::BinOp(BinOp::Gt, Box::new(x), Box::new(y))),
                            Box::new(Expr::Cast(l_tid, Box::new(Expr::UInt(u64::MAX)))), Box::new(Expr::Cast(l_tid, Box::new(Expr::Int(0)))))
                    }
                    _ => return Err(format!("unsupported RVV intrinsic {}", opn)),
                })
            });
        }
        Err(format!("unsupported RVV intrinsic {}", intr))
    }

    fn parse_builtin(&mut self, name: &str) -> Result<Option<Expr>, String> {
        if let Some(rest) = name.strip_prefix("__builtin_neon_") {
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(self.ix_expand_neon(rest, args)?));
        }
        if let Some(rest) = name.strip_prefix("__riscv_") {
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(self.ix_expand_rvv(rest, args)?));
        }
        // x86 intrinsics: _mm_* and __builtin_ia32_* become synthetic
        // calls intercepted in codegen.
        if name.starts_with("_mm_") || name.starts_with("_mm256_") || name.starts_with("_mm512_") || name.starts_with("__builtin_ia32_") {
            // Header-provided software intrinsics (AES/SHA/BMI) are ordinary
            // static inline functions, so let normal lookup resolve them.
            if matches!(name,
                "_mm_aesenc_si128" | "_mm_aesenclast_si128" | "_mm_aesdec_si128" | "_mm_aesdeclast_si128"
                | "_mm_aesimc_si128" | "_mm_aeskeygenassist_si128"
                | "_mm_sha1rnds4_epu32" | "_mm_sha1nexte_epu32" | "_mm_sha1msg1_epu32" | "_mm_sha1msg2_epu32"
                | "_mm_sha256rnds2_epu32" | "_mm_sha256msg1_epu32" | "_mm_sha256msg2_epu32"
                | "_mm_crc32_u8" | "_mm_crc32_u16" | "_mm_crc32_u32" | "_mm_crc32_u64"
            ) {
                return Ok(None);
            }
            if let Some(rest) = name.strip_prefix("_mm256_") {
                self.advance();
                let args = self.parse_call_args()?;
                return Ok(Some(self.ix_expand_x86(name, 32, rest, args)?));
            }
            if let Some(rest) = name.strip_prefix("_mm512_") {
                self.advance();
                let args = self.parse_call_args()?;
                return Ok(Some(self.ix_expand_x86(name, 64, rest, args)?));
            }
            let canon: String = if let Some(rest) = name.strip_prefix("__builtin_ia32_") {
                match rest {
                    "paddd128" => "add_epi32".to_string(),
                    "paddq128" => "add_epi64".to_string(),
                    "psubb128" => "sub_epi8".to_string(),
                    "psubw128" => "sub_epi16".to_string(),
                    "psubd128" => "sub_epi32".to_string(),
                    "psubq128" => "sub_epi64".to_string(),
                    "pmulld128" => "mullo_epi32".to_string(),
                    "movaps" => "load_ps".to_string(),
                    "movups" => "loadu_ps".to_string(),
                    "movapd" => "load_pd".to_string(),
                    "movupd" => "loadu_pd".to_string(),
                    "movdqa" => "load_si128".to_string(),
                    "movdqu" => "loadu_si128".to_string(),
                    "movhlps" => "movhl_ps".to_string(),
                    "movlhps" => "movlh_ps".to_string(),
                    "punpcklbw128" => "unpacklo_epi8".to_string(),
                    "punpckhbw128" => "unpackhi_epi8".to_string(),
                    "punpcklwd128" => "unpacklo_epi16".to_string(),
                    "punpckhwd128" => "unpackhi_epi16".to_string(),
                    "punpckldq128" => "unpacklo_epi32".to_string(),
                    "punpckhdq128" => "unpackhi_epi32".to_string(),
                    "punpcklqdq128" => "unpacklo_epi64".to_string(),
                    "punpckhqdq128" => "unpackhi_epi64".to_string(),
                    "pcmpeqb128" => "cmpeq_epi8".to_string(),
                    "pcmpeqw128" => "cmpeq_epi16".to_string(),
                    "pcmpeqd128" => "cmpeq_epi32".to_string(),
                    "pcmpgtb128" => "cmpgt_epi8".to_string(),
                    "pcmpgtw128" => "cmpgt_epi16".to_string(),
                    "pcmpgtd128" => "cmpgt_epi32".to_string(),
                    "pmovmskb128" => "movemask_epi8".to_string(),
                    "pshufd" => "shuffle_epi32".to_string(),
                    other => other.trim_end_matches("128").to_string(),
                }
            } else {
                name.strip_prefix("_mm_").unwrap_or(name).to_string()
            };
            let entry = crate::ast::IA32_TABLE.iter().find(|(n, _, _)| *n == canon);
            let Some((_, ret_code, param_codes)) = entry else {
                if name.starts_with("_mm_") {
                    self.advance();
                    let args = self.parse_call_args()?;
                    return Ok(Some(self.ix_expand_x86(name, 16, &canon, args)?));
                }
                return Err(format!("unsupported intrinsic {}", name));
            };
            let ret_ty = crate::ast::ia32_code_ty(ret_code);
            let param_tys: Vec<Type> = param_codes.iter().map(|c| crate::ast::ia32_code_ty(c)).collect();
            let sym_name = format!("__crusty_ia32_{}", canon);
            let id = match self.lookup(&sym_name) {
                Some(id) => id,
                None => self.define(&sym_name, Type::Func {
                    ret: Rc::new(ret_ty),
                    params: param_tys.into_iter().map(Rc::new).collect(),
                    varargs: false,
                }, false),
            };
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(Expr::Call {
                callee: Box::new(Expr::Ident(id)),
                args,
                ret_buf: None,
            }));
        }
        match name {
            "__builtin_expect" | "__builtin_expect_with_probability"
            | "__builtin_assume_aligned" => {
                self.advance();
                self.expect_punct("(")?;
                let e = self.parse_assign()?;
                while self.is_punct(",") {
                    self.advance();
                    let _ = self.parse_assign()?;
                }
                self.expect_punct(")")?;
                Ok(Some(e))
            }
            "__builtin_constant_p" => {
                self.advance();
                self.expect_punct("(")?;
                let e = self.parse_assign()?;
                self.expect_punct(")")?;
                if self.const_eval_ice(&e).is_some() || self.const_eval_f64(&e).is_some() {
                    Ok(Some(Expr::Int(1)))
                } else if !self.in_func {
                    Ok(Some(Expr::Int(0)))
                } else {
                    Ok(Some(Expr::BuiltinConstP(Box::new(e))))
                }
            }
            "__builtin_unreachable" | "__builtin_trap" | "__builtin_debugtrap" => {
                self.advance();
                self.skip_parens()?;
                // Synthetic callee intercepted in codegen (emits a trap
                // instruction; never returns).
                let sname = if name == "__builtin_trap" { "__crusty_trap" } else { "__crusty_unreachable" };
                let id = match self.lookup(sname) {
                    Some(id) => id,
                    None => self.define(sname, Type::Func {
                        ret: Rc::new(Type::Void),
                        params: vec![],
                        varargs: false,
                    }, false),
                };
                Ok(Some(Expr::Call {
                    callee: Box::new(Expr::Ident(id)),
                    args: vec![],
                    ret_buf: None,
                }))
            }
            "__builtin_types_compatible_p" => {
                self.advance();
                self.expect_punct("(")?;
                let a = self.parse_type_name()?;
                self.expect_punct(",")?;
                let b = self.parse_type_name()?;
                self.expect_punct(")")?;
                fn compat(x: &Type, y: &Type) -> bool {
                    match (x, y) {
                        (Type::Atomic(ex), _) => compat(ex, y),
                        (_, Type::Atomic(ey)) => compat(x, ey),
                        (Type::Array(ex, sx), Type::Array(ey, sy)) => {
                            compat(ex, ey) && (sx == sy || sx.is_none() || sy.is_none())
                        }
                        (Type::Ptr(px), Type::Ptr(py)) => compat(px, py),
                        _ => x == y,
                    }
                }
                Ok(Some(Expr::Int(if compat(&a, &b) { 1 } else { 0 })))
            }
            "__builtin_offsetof" => {
                self.advance();
                self.expect_punct("(")?;
                let mut ty = self.parse_type_name()?;
                self.expect_punct(",")?;
                let mut off = 0usize;
                loop {
                    if matches!(self.cur(), Some(Tok::Ident(_))) {
                        let m = self.expect_ident()?;
                        if let Some((o, l)) = self.find_field(&ty, &m) {
                            off += o;
                            ty = l.ty.clone();
                        }
                    } else if self.is_punct("[") {
                        self.advance();
                        let idx = self.parse_assign()?;
                        let n = self.const_eval_ice(&idx).unwrap_or(0) as usize;
                        let elem = match &ty {
                            Type::Array(e, _) | Type::Ptr(e) => e.as_ref().clone(),
                            _ => ty.clone(),
                        };
                        off += n * type_size(&elem);
                        ty = elem;
                        self.expect_punct("]")?;
                    } else {
                        break;
                    }
                    if self.is_punct(".") {
                        self.advance();
                        continue;
                    }
                    if self.is_punct("[") {
                        continue;
                    }
                    break;
                }
                self.expect_punct(")")?;
                Ok(Some(Expr::Int(off as i64)))
            }
            "__builtin_inf" | "__builtin_inff" | "__builtin_infl"
            | "__builtin_huge_val" | "__builtin_huge_valf" | "__builtin_huge_vall" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::Float(f64::INFINITY)))
            }
            "__builtin_nan" | "__builtin_nanf" | "__builtin_nanl"
            | "__builtin_nans" | "__builtin_nansf" | "__builtin_nansl" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::Float(f64::NAN)))
            }
            "__builtin_va_start" | "__builtin_c23_va_start" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                if self.is_punct(",") {
                    self.advance();
                    let _last = self.parse_assign()?;
                }
                self.expect_punct(")")?;
                Ok(Some(Expr::VaStart { ap: Box::new(ap), state: 0 }))
            }
            "__builtin_va_arg" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                self.expect_punct(",")?;
                let ty = self.parse_type_name()?;
                self.expect_punct(")")?;
                let ty_id = self.intern_ty(ty);
                Ok(Some(Expr::VaArg(Box::new(ap), ty_id)))
            }
            "__builtin_va_end" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                self.expect_punct(")")?;
                Ok(Some(Expr::VaEnd(Box::new(ap))))
            }
            "__builtin_va_copy" => {
                self.advance();
                self.expect_punct("(")?;
                let dst = self.parse_assign()?;
                self.expect_punct(",")?;
                let src = self.parse_assign()?;
                self.expect_punct(")")?;
                Ok(Some(Expr::VaCopy { dst: Box::new(dst), src: Box::new(src), state: 0 }))
            }
            "__builtin_tgmath" => {
                // `__builtin_tgmath(f, d, l, cf, c, cl, arg)`: dispatch to
                // the function matching arg's (complex) floating type.
                self.advance();
                let args = self.parse_call_args()?;
                // Two GCC forms: (f, d, l, cf, c, cl, arg) and the
                // real-only (f, d, l, arg) used for creal/cimag.
                let complex_form = match args.len() { 7 => true, 4 => false, _ => return Ok(None) };
                let mut it = args.into_iter();
                let nfunc = if complex_form { 6 } else { 3 };
                let names: Vec<Expr> = (0..nfunc).map(|_| it.next().unwrap()).collect();
                let arg = it.next().unwrap();
                let idx = match self.expr_type(&arg) {
                    Type::Complex(el) => match el.as_ref() {
                        Type::F32 => if complex_form { 3 } else { 0 },
                        Type::F80 => if complex_form { 5 } else { 2 },
                        _ => if complex_form { 4 } else { 1 },
                    },
                    Type::F32 => 0,
                    Type::F80 => 2,
                    _ => 1,
                };
                let callee = names.into_iter().nth(idx).unwrap();
                let arg = if let Type::Complex(el) = self.expr_type(&arg) {
                    let (t, stmt) = self.cx_materialize(arg, &el);
                    Expr::StmtExpr { stmts: vec![stmt], value: Box::new(Expr::Ident(t)) }
                } else { arg };
                Ok(Some(Expr::Call { callee: Box::new(callee), args: vec![arg], ret_buf: None }))
            }
            "__builtin_bswap16" | "__builtin_bswap32" | "__builtin_bswap64" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() { Some(a) => a, None => return Ok(None) };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let res = match name {
                        "__builtin_bswap16" => (v as u16).swap_bytes() as u64,
                        "__builtin_bswap32" => (v as u32).swap_bytes() as u64,
                        _ => (v as u64).swap_bytes(),
                    };
                    return Ok(Some(match name {
                        "__builtin_bswap16" => Expr::Cast(TID_U16, Box::new(Expr::UInt(res))),
                        "__builtin_bswap32" => Expr::Cast(TID_U32, Box::new(Expr::UInt(res))),
                        _ => Expr::UInt(res),
                    }));
                }
                if self.target == Target::X86_64 && name != "__builtin_bswap16" {
                    let (sname, rty) = if name == "__builtin_bswap32" {
                        ("__crusty_bswap32", Type::U32)
                    } else {
                        ("__crusty_bswap64", Type::U64)
                    };
                    let id = self.ensure_synthetic_fn(sname, rty.clone(), vec![rty]);
                    return Ok(Some(Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![arg], ret_buf: None }));
                }
                let (nbytes, work_ty, result_ty): (usize, Type, Type) = match name {
                    "__builtin_bswap16" => (2, Type::U32, Type::U16),
                    "__builtin_bswap32" => (4, Type::U32, Type::U32),
                    _ => (8, Type::U64, Type::U64),
                };
                let t = self.alloc_local("", work_ty.clone());
                let work_tid = self.intern_ty(work_ty.clone());
                let cast_id = || Expr::Cast(work_tid, Box::new(Expr::Ident(t)));
                let mut acc: Option<Expr> = None;
                for i in 0..nbytes {
                    let src_shift = (i * 8) as i64;
                    let dst_shift = ((nbytes - 1 - i) * 8) as i64;
                    let byte = Expr::BinOp(BinOp::BitAnd,
                        Box::new(Expr::BinOp(BinOp::Shr, Box::new(cast_id()), Box::new(Expr::Int(src_shift)))),
                        Box::new(Expr::Int(0xff)));
                    let term = if dst_shift > 0 {
                        Expr::BinOp(BinOp::Shl, Box::new(byte), Box::new(Expr::Int(dst_shift)))
                    } else { byte };
                    acc = Some(match acc {
                        None => term,
                        Some(a) => Expr::BinOp(BinOp::BitOr, Box::new(a), Box::new(term)),
                    });
                }
                let value = match acc {
                    Some(v) if result_ty != work_ty => {
                        let rtid = self.intern_ty(result_ty);
                        Expr::Cast(rtid, Box::new(v))
                    }
                    Some(v) => v,
                    None => Expr::Int(0),
                };
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)), Box::new(arg)))],
                    value: Box::new(value),
                }))
            }
            "__builtin_choose_expr" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let (c, x, y) = (it.next(), it.next(), it.next());
                match (c, x, y) {
                    (Some(c), Some(x), Some(y)) => {
                        Ok(Some(match self.const_eval(&c) {
                            Some(v) if v != 0 => x,
                            Some(_) => y,
                            None => Expr::Cond(Box::new(c), Box::new(x), Box::new(y)),
                        }))
                    }
                    _ => Ok(None),
                }
            }
            "__atomic_is_lock_free" | "__atomic_always_lock_free" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = match it.next() { Some(x) => x, None => return Ok(None) };
                let elem = match self.expr_type(&a0) {
                    Type::Ptr(el) => el.as_ref().clone(),
                    t => t,
                };
                let elem = if let Type::Atomic(inner) = &elem { (**inner).clone() } else { elem };
                Ok(Some(Expr::Int((type_size(&elem) <= 8) as i64)))
            }
            "__atomic_load_n" | "__atomic_load" | "__atomic_store_n" | "__atomic_store"
            | "__atomic_exchange_n" | "__atomic_exchange"
            | "__atomic_fetch_add" | "__atomic_fetch_add_n"
            | "__atomic_fetch_sub" | "__atomic_fetch_sub_n"
            | "__atomic_fetch_and" | "__atomic_fetch_and_n"
            | "__atomic_fetch_or" | "__atomic_fetch_or_n"
            | "__atomic_fetch_xor" | "__atomic_fetch_xor_n"
            | "__atomic_test_and_set" | "__atomic_clear"
            | "__atomic_compare_exchange_n" | "__atomic_compare_exchange" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = it.next();
                let a1 = it.next();
                let a2 = it.next();
                let a3 = it.next();
                let (a0, a1) = match (a0, a1) { (Some(x), Some(y)) => (x, y), _ => return Ok(None) };
                let deref = |e: Expr| Expr::UnaryOp(UnOp::Deref, Box::new(e));
                let aop = |kind: AtomicKind, ptr: Expr, val: Option<Expr>| {
                    Expr::AtomicOp { kind, ptr: Box::new(ptr), val: val.map(Box::new), expected: None }
                };
                let out = match name {
                    "__atomic_load_n" => aop(AtomicKind::Load, a0, None),
                    "__atomic_load" => {
                        let load = aop(AtomicKind::Load, a0, None);
                        Expr::Assign(AssignOp::Set, Box::new(deref(a1)), Box::new(load))
                    }
                    "__atomic_store_n" => aop(AtomicKind::Store, a0, Some(a1)),
                    "__atomic_store" => aop(AtomicKind::Store, a0, Some(deref(a1))),
                    "__atomic_test_and_set" => aop(AtomicKind::Exchange, a0, Some(Expr::Int(1))),
                    "__atomic_clear" => aop(AtomicKind::Store, a0, Some(Expr::Int(0))),
                    "__atomic_exchange_n" => aop(AtomicKind::Exchange, a0, Some(a1)),
                    "__atomic_exchange" => {
                        let a2 = match a2 { Some(x) => x, None => return Ok(None) };
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            _ => Type::I64,
                        };
                        let tmp = self.alloc_local("", elem);
                        Expr::Comma(vec![
                            Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tmp)), Box::new(aop(AtomicKind::Exchange, a0, Some(deref(a1))))),
                            Expr::Assign(AssignOp::Set, Box::new(deref(a2)), Box::new(Expr::Ident(tmp))),
                            Expr::Ident(tmp),
                        ])
                    }
                    "__atomic_compare_exchange_n" => {
                        let a2 = match a2 { Some(x) => x, None => return Ok(None) };
                        Expr::AtomicOp { kind: AtomicKind::Cas, ptr: Box::new(a0), val: Some(Box::new(a2)), expected: Some(Box::new(a1)) }
                    }
                    "__atomic_compare_exchange" => {
                        let a2 = match a2 { Some(x) => x, None => return Ok(None) };
                        let _ = a3;
                        Expr::AtomicOp { kind: AtomicKind::Cas, ptr: Box::new(a0), val: Some(Box::new(deref(a2))), expected: Some(Box::new(a1)) }
                    }
                    _ => {
                        let kind = match name {
                            "__atomic_fetch_add" | "__atomic_fetch_add_n" => AtomicKind::FetchAdd,
                            "__atomic_fetch_sub" | "__atomic_fetch_sub_n" => AtomicKind::FetchSub,
                            "__atomic_fetch_and" | "__atomic_fetch_and_n" => AtomicKind::FetchAnd,
                            "__atomic_fetch_or" | "__atomic_fetch_or_n" => AtomicKind::FetchOr,
                            _ => AtomicKind::FetchXor,
                        };
                        // GCC rejects fetch-ops on floating-point types.
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            t => t,
                        };
                        let elem = if let Type::Atomic(inner) = &elem { (**inner).clone() } else { elem };
                        if matches!(elem, Type::F32 | Type::F64 | Type::F80 | Type::Complex(_)) {
                            return Err(format!("{} is not supported for floating-point types", name));
                        }
                        aop(kind, a0, Some(a1))
                    }
                };
                Ok(Some(out))
            }
            "__atomic_thread_fence" | "__atomic_signal_fence" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::AtomicOp {
                    kind: AtomicKind::Fence,
                    ptr: Box::new(Expr::Int(0)),
                    val: None,
                    expected: None,
                }))
            }
            "__sync_synchronize" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::AtomicOp {
                    kind: AtomicKind::Fence,
                    ptr: Box::new(Expr::Int(0)),
                    val: None,
                    expected: None,
                }))
            }
            "__builtin_clz" | "__builtin_clzl" | "__builtin_clzll" | "__builtin_ctz"
            | "__builtin_ctzl" | "__builtin_ctzll" | "__builtin_popcount"
            | "__builtin_popcountl" | "__builtin_popcountll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let wide = if name.ends_with("ll") {
                    true
                } else if name.ends_with('l') {
                    self.long_size == 8
                } else {
                    false
                };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if name.contains("popcount") {
                        if wide { (v as u64).count_ones() } else { (v as u32).count_ones() }
                    } else if name.contains("ctz") {
                        if wide { (v as u64).trailing_zeros() } else { (v as u32).trailing_zeros() }
                    } else {
                        if wide { (v as u64).leading_zeros() } else { (v as u32).leading_zeros() }
                    };
                    return Ok(Some(Expr::Int(ans as i64)));
                }
                let (tt, width): (Type, i64) = if wide {
                    (Type::U64, 64)
                } else {
                    (Type::U32, 32)
                };
                if self.target == Target::X86_64 {
                    let sname = if name.contains("popcount") {
                        if wide { "__crusty_popcnt64" } else { "__crusty_popcnt32" }
                    } else if name.contains("ctz") {
                        if wide { "__crusty_ctz64" } else { "__crusty_ctz32" }
                    } else {
                        if wide { "__crusty_clz64" } else { "__crusty_clz32" }
                    };
                    let id = self.ensure_synthetic_fn(sname, Type::I32, vec![tt]);
                    return Ok(Some(Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![arg], ret_buf: None }));
                }
                let t = self.alloc_local("", tt.clone());
                let n = self.alloc_local("", Type::I32);
                let id = |s: SymId| Expr::Ident(s);
                let shift1 = Expr::Assign(
                    AssignOp::Set,
                    Box::new(id(t)),
                    Box::new(Expr::BinOp(BinOp::Shr, Box::new(id(t)), Box::new(Expr::Int(1)))),
                );
                let incn = Expr::IncDec { inc: true, pre: false, e: Box::new(id(n)) };
                let (cond, body, value): (Expr, Vec<Stmt>, Expr) = if name.contains("popcount") {
                    (
                        Expr::BinOp(BinOp::Ne, Box::new(id(t)), Box::new(Expr::Int(0))),
                        vec![
                            Stmt::Expr(Expr::Assign(
                                AssignOp::Add,
                                Box::new(id(n)),
                                Box::new(Expr::BinOp(BinOp::BitAnd, Box::new(id(t)), Box::new(Expr::Int(1)))),
                            )),
                            Stmt::Expr(shift1),
                        ],
                        id(n),
                    )
                } else if name.contains("ctz") {
                    (
                        Expr::BinOp(
                            BinOp::LogAnd,
                            Box::new(Expr::BinOp(BinOp::Ne, Box::new(id(t)), Box::new(Expr::Int(0)))),
                            Box::new(Expr::BinOp(
                                BinOp::Eq,
                                Box::new(Expr::BinOp(BinOp::BitAnd, Box::new(id(t)), Box::new(Expr::Int(1)))),
                                Box::new(Expr::Int(0)),
                            )),
                        ),
                        vec![Stmt::Expr(shift1), Stmt::Expr(incn)],
                        id(n),
                    )
                } else {
                    // clz: count shifts to zero, answer is width - count.
                    (
                        Expr::BinOp(BinOp::Ne, Box::new(id(t)), Box::new(Expr::Int(0))),
                        vec![Stmt::Expr(shift1), Stmt::Expr(incn)],
                        Expr::BinOp(BinOp::Sub, Box::new(Expr::Int(width)), Box::new(id(n))),
                    )
                };
                let tt_id = self.intern_ty(tt);
                let stmts = vec![
                    Stmt::Decl(vec![VarDef {
                        sym: t,
                        init: Some(Expr::Cast(tt_id, Box::new(arg))),
                    }]),
                    Stmt::Decl(vec![VarDef { sym: n, init: Some(Expr::Int(0)) }]),
                    Stmt::While { cond, body: Box::new(Stmt::Block(body)) },
                ];
                Ok(Some(Expr::StmtExpr { stmts, value: Box::new(value) }))
            }
            "__builtin_add_overflow" | "__builtin_sub_overflow" | "__builtin_mul_overflow"
            | "__builtin_uadd_overflow" | "__builtin_usub_overflow" | "__builtin_umul_overflow" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let (a, b, res) = match (it.next(), it.next(), it.next()) {
                    (Some(x), Some(y), Some(z)) => (x, y, z),
                    _ => return Ok(None),
                };
                let elem = match self.expr_type(&res) {
                    Type::Ptr(el) => (*el).clone(),
                    _ => return Ok(None),
                };
                let op = if name.contains("add") {
                    BinOp::Add
                } else if name.contains("sub") {
                    BinOp::Sub
                } else {
                    BinOp::Mul
                };
                let is_wide_128 = matches!(elem, Type::I128 | Type::U128)
                    || matches!(elem, Type::BitInt(b, _) if b > 64);
                if is_wide_128 {
                    let signed = matches!(elem, Type::I128 | Type::BitInt(_, true));
                    let wty = if signed { Type::I128 } else { Type::U128 };
                    let va = self.alloc_local("", wty.clone());
                    let vb = self.alloc_local("", wty.clone());
                    let vr = self.alloc_local("", wty.clone());
                    let id = |s: SymId| Expr::Ident(s);
                    let sum_e = Expr::BinOp(op.clone(), Box::new(id(va)), Box::new(id(vb)));
                    let wty_id = self.intern_ty(wty.clone());
                    let cond = match (&op, signed) {
                        (BinOp::Add, false) => Expr::BinOp(BinOp::Lt, Box::new(id(vr)), Box::new(id(va))),
                        (BinOp::Sub, false) => Expr::BinOp(BinOp::Lt, Box::new(id(va)), Box::new(id(vb))),
                        (BinOp::Add, true) => {
                            let x1 = Expr::BinOp(BinOp::BitXor, Box::new(id(va)), Box::new(id(vr)));
                            let x2 = Expr::BinOp(BinOp::BitXor, Box::new(id(vb)), Box::new(id(vr)));
                            let both = Expr::BinOp(BinOp::BitAnd, Box::new(x1), Box::new(x2));
                            Expr::BinOp(BinOp::Lt, Box::new(both), Box::new(Expr::Cast(wty_id, Box::new(Expr::Int(0)))))
                        }
                        (BinOp::Sub, true) => {
                            let x1 = Expr::BinOp(BinOp::BitXor, Box::new(id(va)), Box::new(id(vb)));
                            let x2 = Expr::BinOp(BinOp::BitXor, Box::new(id(va)), Box::new(id(vr)));
                            let both = Expr::BinOp(BinOp::BitAnd, Box::new(x1), Box::new(x2));
                            Expr::BinOp(BinOp::Lt, Box::new(both), Box::new(Expr::Cast(wty_id, Box::new(Expr::Int(0)))))
                        }
                        _ => {
                            // mul: b != 0 && (res / b != a)
                            let nz = Expr::BinOp(BinOp::Ne, Box::new(id(vb)), Box::new(Expr::Cast(wty_id, Box::new(Expr::Int(0)))));
                            let div = Expr::BinOp(BinOp::Div, Box::new(id(vr)), Box::new(id(vb)));
                            let neq = Expr::BinOp(BinOp::Ne, Box::new(div), Box::new(id(va)));
                            Expr::BinOp(BinOp::LogAnd, Box::new(nz), Box::new(neq))
                        }
                    };
                    let elem_id = self.intern_ty(elem.clone());
                    return Ok(Some(Expr::Comma(vec![
                        Expr::Assign(AssignOp::Set, Box::new(id(va)), Box::new(Expr::Cast(wty_id, Box::new(a)))),
                        Expr::Assign(AssignOp::Set, Box::new(id(vb)), Box::new(Expr::Cast(wty_id, Box::new(b)))),
                        Expr::Assign(AssignOp::Set, Box::new(id(vr)), Box::new(sum_e)),
                        Expr::Assign(AssignOp::Set, Box::new(Expr::UnaryOp(UnOp::Deref, Box::new(res))), Box::new(Expr::Cast(elem_id, Box::new(id(vr))))),
                        cond,
                    ])));
                }
                let wide = self.alloc_local("", Type::I128);
                let tmp = self.alloc_local("", elem.clone());
                let wide_expr = Expr::BinOp(
                    op,
                    Box::new(Expr::Cast(TID_I128, Box::new(a))),
                    Box::new(Expr::Cast(TID_I128, Box::new(b))),
                );
                let (bits, signed) = match &elem {
                    Type::BitInt(b, s) => ((*b as u32).min(64).max(1), *s),
                    _ => ((type_size(&elem) * 8).min(64) as u32, matches!(elem, Type::I8 | Type::I16 | Type::I32 | Type::I64)),
                };
                let cond = if signed {
                    let maxv = ((1i128 << (bits - 1)) - 1) as i64;
                    let minv = (-(1i128 << (bits - 1))) as i64;
                    Expr::BinOp(
                        BinOp::LogOr,
                        Box::new(Expr::BinOp(BinOp::Gt, Box::new(Expr::Ident(wide)), Box::new(Expr::Int(maxv)))),
                        Box::new(Expr::BinOp(BinOp::Lt, Box::new(Expr::Ident(wide)), Box::new(Expr::Int(minv)))),
                    )
                } else if bits >= 64 {
                    Expr::BinOp(
                        BinOp::LogOr,
                        Box::new(Expr::BinOp(BinOp::Lt, Box::new(Expr::Ident(wide)), Box::new(Expr::Int(0)))),
                        Box::new(Expr::BinOp(
                            BinOp::Gt,
                            Box::new(Expr::Cast(TID_U128, Box::new(Expr::Ident(wide)))),
                            Box::new(Expr::Cast(TID_U128, Box::new(Expr::UInt(u64::MAX)))),
                        )),
                    )
                } else {
                    let maxv = (((1u128 << bits) - 1) as u64) as i64;
                    Expr::BinOp(
                        BinOp::LogOr,
                        Box::new(Expr::BinOp(BinOp::Lt, Box::new(Expr::Ident(wide)), Box::new(Expr::Int(0)))),
                        Box::new(Expr::BinOp(BinOp::Gt, Box::new(Expr::Ident(wide)), Box::new(Expr::Int(maxv)))),
                    )
                };
                let elem_id = self.intern_ty(elem);
                Ok(Some(Expr::Comma(vec![
                    Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(wide)), Box::new(wide_expr)),
                    Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(tmp)),
                        Box::new(Expr::Cast(elem_id, Box::new(Expr::Ident(wide)))),
                    ),
                    Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::UnaryOp(UnOp::Deref, Box::new(res))),
                        Box::new(Expr::Ident(tmp)),
                    ),
                    cond,
                ])))
            }
            "__sync_val_compare_and_swap" | "__sync_bool_compare_and_swap"
            | "__sync_lock_test_and_set" | "__sync_fetch_and_add" | "__sync_fetch_and_sub"
            | "__sync_fetch_and_and" | "__sync_fetch_and_or" | "__sync_fetch_and_xor" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = it.next();
                let a1 = it.next();
                let a2 = it.next();
                let (a0, a1) = match (a0, a1) { (Some(x), Some(y)) => (x, y), _ => return Ok(None) };
                let aop = |kind: AtomicKind, ptr: Expr, val: Option<Expr>| {
                    Expr::AtomicOp { kind, ptr: Box::new(ptr), val: val.map(Box::new), expected: None }
                };
                let out = match name {
                    "__sync_lock_test_and_set" => aop(AtomicKind::Exchange, a0, Some(a1)),
                    "__sync_fetch_and_add" => aop(AtomicKind::FetchAdd, a0, Some(a1)),
                    "__sync_fetch_and_sub" => aop(AtomicKind::FetchSub, a0, Some(a1)),
                    "__sync_fetch_and_and" => aop(AtomicKind::FetchAnd, a0, Some(a1)),
                    "__sync_fetch_and_or" => aop(AtomicKind::FetchOr, a0, Some(a1)),
                    "__sync_fetch_and_xor" => aop(AtomicKind::FetchXor, a0, Some(a1)),
                    _ => {
                        // val/bool compare-and-swap via a temporary expected slot.
                        let a2 = match a2 { Some(x) => x, None => return Ok(None) };
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            _ => Type::I64,
                        };
                        let tmp = self.alloc_local("", elem);
                        let cas = Expr::AtomicOp {
                            kind: AtomicKind::Cas,
                            ptr: Box::new(a0),
                            val: Some(Box::new(a2)),
                            expected: Some(Box::new(Expr::UnaryOp(
                                UnOp::Addr,
                                Box::new(Expr::Ident(tmp)),
                            ))),
                        };
                        let mut seq = vec![
                            Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(tmp)), Box::new(a1)),
                            cas,
                        ];
                        if name == "__sync_val_compare_and_swap" {
                            seq.push(Expr::Ident(tmp));
                        }
                        Expr::Comma(seq)
                    }
                };
                Ok(Some(out))
            }
            "__builtin_ffs" | "__builtin_ffsl" | "__builtin_ffsll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() { Some(x) => x, None => return Ok(None) };
                let wide = if name.ends_with("ll") { true } else if name.ends_with('l') { self.long_size == 8 } else { false };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if wide {
                        if v == 0 { 0 } else { (v as u64).trailing_zeros() as i64 + 1 }
                    } else {
                        let v32 = v as u32;
                        if v32 == 0 { 0 } else { v32.trailing_zeros() as i64 + 1 }
                    };
                    return Ok(Some(Expr::Int(ans)));
                }
                let tt = if wide { Type::U64 } else { Type::U32 };
                let t = self.alloc_local("", tt.clone());
                let ctz_fn = if wide { "__crusty_ctz64" } else { "__crusty_ctz32" };
                let ctz_expr = if self.target == Target::X86_64 {
                    let id = self.ensure_synthetic_fn(ctz_fn, Type::I32, vec![tt.clone()]);
                    Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![Expr::Ident(t)], ret_buf: None }
                } else {
                    let n = self.alloc_local("", Type::I32);
                    let shift1 = Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)),
                        Box::new(Expr::BinOp(BinOp::Shr, Box::new(Expr::Ident(t)), Box::new(Expr::Int(1)))));
                    let incn = Expr::IncDec { inc: true, pre: false, e: Box::new(Expr::Ident(n)) };
                    let cond = Expr::BinOp(BinOp::Eq,
                        Box::new(Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Ident(t)), Box::new(Expr::Int(1)))),
                        Box::new(Expr::Int(0)));
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef { sym: n, init: Some(Expr::Int(0)) }]),
                            Stmt::While { cond, body: Box::new(Stmt::Block(vec![Stmt::Expr(shift1), Stmt::Expr(incn)])) },
                        ],
                        value: Box::new(Expr::Ident(n)),
                    }
                };
                let cond_zero = Expr::BinOp(BinOp::Eq, Box::new(Expr::Ident(t)), Box::new(Expr::Int(0)));
                let plus1 = Expr::BinOp(BinOp::Add, Box::new(ctz_expr), Box::new(Expr::Int(1)));
                let tt_id = self.intern_ty(tt.clone());
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef { sym: t, init: Some(Expr::Cast(tt_id, Box::new(arg))) }])],
                    value: Box::new(Expr::Cond(Box::new(cond_zero), Box::new(Expr::Int(0)), Box::new(plus1))),
                }))
            }
            "__builtin_parity" | "__builtin_parityl" | "__builtin_parityll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() { Some(x) => x, None => return Ok(None) };
                let wide = if name.ends_with("ll") { true } else if name.ends_with('l') { self.long_size == 8 } else { false };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ones = if wide { (v as u64).count_ones() } else { (v as u32).count_ones() };
                    return Ok(Some(Expr::Int((ones & 1) as i64)));
                }
                let tt = if wide { Type::U64 } else { Type::U32 };
                let tt_id = self.intern_ty(tt.clone());
                let pop_expr = if self.target == Target::X86_64 {
                    let sname = if wide { "__crusty_popcnt64" } else { "__crusty_popcnt32" };
                    let id = self.ensure_synthetic_fn(sname, Type::I32, vec![tt]);
                    Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![Expr::Cast(tt_id, Box::new(arg))], ret_buf: None }
                } else {
                    let t = self.alloc_local("", tt);
                    let n = self.alloc_local("", Type::I32);
                    let shift1 = Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)),
                        Box::new(Expr::BinOp(BinOp::Shr, Box::new(Expr::Ident(t)), Box::new(Expr::Int(1)))));
                    let cond = Expr::BinOp(BinOp::Ne, Box::new(Expr::Ident(t)), Box::new(Expr::Int(0)));
                    let body = vec![
                        Stmt::Expr(Expr::Assign(AssignOp::Add, Box::new(Expr::Ident(n)),
                            Box::new(Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Ident(t)), Box::new(Expr::Int(1)))))),
                        Stmt::Expr(shift1),
                    ];
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef { sym: t, init: Some(Expr::Cast(tt_id, Box::new(arg))) }]),
                            Stmt::Decl(vec![VarDef { sym: n, init: Some(Expr::Int(0)) }]),
                            Stmt::While { cond, body: Box::new(Stmt::Block(body)) },
                        ],
                        value: Box::new(Expr::Ident(n)),
                    }
                };
                Ok(Some(Expr::BinOp(BinOp::BitAnd, Box::new(pop_expr), Box::new(Expr::Int(1)))))
            }
            "__builtin_clrsb" | "__builtin_clrsbl" | "__builtin_clrsbll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() { Some(x) => x, None => return Ok(None) };
                let wide = if name.ends_with("ll") { true } else if name.ends_with('l') { self.long_size == 8 } else { false };
                let width = if wide { 64i64 } else { 32i64 };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if wide {
                        let u = if v < 0 { !(v as u64) } else { v as u64 };
                        if u == 0 { 63 } else { u.leading_zeros() as i64 - 1 }
                    } else {
                        let v32 = v as i32;
                        let u = if v32 < 0 { !(v32 as u32) } else { v32 as u32 };
                        if u == 0 { 31 } else { u.leading_zeros() as i64 - 1 }
                    };
                    return Ok(Some(Expr::Int(ans)));
                }
                let stype = if wide { Type::I64 } else { Type::I32 };
                let utype = if wide { Type::U64 } else { Type::U32 };
                let s = self.alloc_local("", stype.clone());
                let u = self.alloc_local("", utype.clone());
                let cond_neg = Expr::BinOp(BinOp::Lt, Box::new(Expr::Ident(s)), Box::new(Expr::Int(0)));
                let inv = Expr::UnaryOp(UnOp::BitNot, Box::new(Expr::Ident(s)));
                let utype_id = self.intern_ty(utype.clone());
                let abs_u = Expr::Cast(utype_id, Box::new(Expr::Cond(Box::new(cond_neg), Box::new(inv), Box::new(Expr::Ident(s)))));
                let clz_e = if self.target == Target::X86_64 {
                    let id = self.ensure_synthetic_fn(if wide { "__crusty_clz64" } else { "__crusty_clz32" }, Type::I32, vec![utype.clone()]);
                    Expr::Call { callee: Box::new(Expr::Ident(id)), args: vec![Expr::Ident(u)], ret_buf: None }
                } else {
                    let n = self.alloc_local("", Type::I32);
                    let t = self.alloc_local("", utype.clone());
                    let shift1 = Expr::Assign(AssignOp::Set, Box::new(Expr::Ident(t)),
                        Box::new(Expr::BinOp(BinOp::Shr, Box::new(Expr::Ident(t)), Box::new(Expr::Int(1)))));
                    let incn = Expr::IncDec { inc: true, pre: false, e: Box::new(Expr::Ident(n)) };
                    let cond = Expr::BinOp(BinOp::Ne, Box::new(Expr::Ident(t)), Box::new(Expr::Int(0)));
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef { sym: t, init: Some(Expr::Ident(u)) }]),
                            Stmt::Decl(vec![VarDef { sym: n, init: Some(Expr::Int(0)) }]),
                            Stmt::While { cond, body: Box::new(Stmt::Block(vec![Stmt::Expr(shift1), Stmt::Expr(incn)])) },
                        ],
                        value: Box::new(Expr::BinOp(BinOp::Sub, Box::new(Expr::Int(width)), Box::new(Expr::Ident(n)))),
                    }
                };
                let is_z = Expr::BinOp(BinOp::Eq, Box::new(Expr::Ident(u)), Box::new(Expr::Int(0)));
                let res = Expr::Cond(
                    Box::new(is_z),
                    Box::new(Expr::Int(width - 1)),
                    Box::new(Expr::BinOp(BinOp::Sub, Box::new(clz_e), Box::new(Expr::Int(1)))),
                );
                let stype_id = self.intern_ty(stype);
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![
                        Stmt::Decl(vec![VarDef { sym: s, init: Some(Expr::Cast(stype_id, Box::new(arg))) }]),
                        Stmt::Decl(vec![VarDef { sym: u, init: Some(abs_u) }]),
                    ],
                    value: Box::new(res),
                }))
            }
            "__builtin_object_size" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let ptr = it.next();
                let kind = it.next().and_then(|e| self.const_eval_ice(&e)).unwrap_or(0);
                let sz_ty = if self.long_size == 4 { Type::U32 } else { Type::U64 };
                let known = ptr.and_then(|p| match &p {
                    Expr::Ident(s) => {
                        let t = self.resolve_ty(self.sym_ty(*s));
                        if matches!(t, Type::Array(_, Some(_))) { Some(self.type_size(&t)) } else { None }
                    }
                    Expr::UnaryOp(UnOp::Addr, inner) => match inner.as_ref() {
                        Expr::Ident(s) => {
                            let t = self.resolve_ty(self.sym_ty(*s));
                            if !crate::ast::type_has_vla(&t) { Some(self.type_size(&t)) } else { None }
                        }
                        _ => None,
                    },
                    _ => None,
                });
                let val = if let Some(sz) = known {
                    sz as u64
                } else if (kind & 2) != 0 {
                    0
                } else if self.long_size == 4 {
                    u32::MAX as u64
                } else {
                    u64::MAX
                };
                let sz_tid = self.intern_ty(sz_ty);
                Ok(Some(Expr::Cast(sz_tid, Box::new(Expr::UInt(val)))))
            }
            "__builtin___memcpy_chk" | "__builtin___memmove_chk" | "__builtin___memset_chk"
            | "__builtin___strcpy_chk" | "__builtin___strncpy_chk"
            | "__builtin___strcat_chk" | "__builtin___strncat_chk" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                if args.len() >= 2 { args.pop(); } // drop object_size arg
                let real = name.trim_start_matches("__builtin___").trim_end_matches("_chk");
                let vp = Type::Ptr(Rc::new(Type::Void));
                let cp = Type::Ptr(Rc::new(Type::I8));
                let sz = if self.long_size == 4 { Type::U32 } else { Type::U64 };
                if (name == "__builtin_strlen" && args.len() == 1)
                    || (name == "__builtin_strcmp" && args.len() == 2)
                    || (name == "__builtin_strncmp" && args.len() == 3)
                {
                    fn str_lit_bytes(e: &Expr) -> Option<&[u8]> {
                        match e {
                            Expr::Str(b) => Some(b),
                            Expr::Cast(_, inner) | Expr::Qual(_, inner) => str_lit_bytes(inner),
                            _ => None,
                        }
                    }
                    if name == "__builtin_strlen" {
                        if let Some(bytes) = str_lit_bytes(&args[0]) {
                            let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()) as u64;
                            let sz_id = self.intern_ty(sz);
                            return Ok(Some(Expr::Cast(sz_id, Box::new(Expr::UInt(len)))));
                        }
                    } else if let (Some(b1), Some(b2)) = (str_lit_bytes(&args[0]), str_lit_bytes(&args[1])) {
                        let s1 = &b1[..b1.iter().position(|&b| b == 0).unwrap_or(b1.len())];
                        let s2 = &b2[..b2.iter().position(|&b| b == 0).unwrap_or(b2.len())];
                        let limit = if name == "__builtin_strncmp" {
                            self.const_eval_ice(&args[2]).map(|v| v.max(0) as usize)
                        } else {
                            Some(usize::MAX)
                        };
                        if let Some(lim) = limit {
                            let a = &s1[..s1.len().min(lim)];
                            let b = &s2[..s2.len().min(lim)];
                            let cmp = match a.cmp(b) {
                                std::cmp::Ordering::Less => -1i64,
                                std::cmp::Ordering::Equal => 0i64,
                                std::cmp::Ordering::Greater => 1i64,
                            };
                            return Ok(Some(Expr::Int(cmp)));
                        }
                    }
                }
                if name == "__builtin_memcpy" && args.len() == 3 && self.in_func {
                    if let Some(n) = self.const_eval_ice(&args[2]) {
                        if matches!(n, 0 | 1 | 2 | 4 | 8 | 16) {
                            let d_sym = self.define(&format!("__mc_d_{}", self.syms.len()), vp.clone(), false);
                            self.frame_size = (self.frame_size + 7) & !7;
                            self.frame_size += 8;
                            self.syms[d_sym].slot = Some(self.frame_size);
                            let s_sym = self.define(&format!("__mc_s_{}", self.syms.len()), vp.clone(), false);
                            self.frame_size += 8;
                            self.syms[s_sym].slot = Some(self.frame_size);
                            let mut args = args;
                            let src_e = args.remove(1);
                            let dst_e = args.remove(0);
                            let mut stmts = vec![
                                Stmt::Decl(vec![
                                    VarDef { sym: d_sym, init: Some(dst_e) },
                                    VarDef { sym: s_sym, init: Some(src_e) },
                                ]),
                            ];
                            if n == 16 {
                                let u64p = self.intern_ty(Type::Ptr(Rc::new(Type::U64)));
                                for idx in 0..2i64 {
                                    let lhs = Expr::Index(
                                        Box::new(Expr::Cast(u64p, Box::new(Expr::Ident(d_sym)))),
                                        Box::new(Expr::Int(idx)),
                                    );
                                    let rhs = Expr::Index(
                                        Box::new(Expr::Cast(u64p, Box::new(Expr::Ident(s_sym)))),
                                        Box::new(Expr::Int(idx)),
                                    );
                                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs))));
                                }
                            } else if n > 0 {
                                let elem = match n {
                                    1 => Type::U8,
                                    2 => Type::U16,
                                    4 => Type::U32,
                                    _ => Type::U64,
                                };
                                let ep = self.intern_ty(Type::Ptr(Rc::new(elem)));
                                let lhs = Expr::UnaryOp(UnOp::Deref, Box::new(Expr::Cast(ep, Box::new(Expr::Ident(d_sym)))));
                                let rhs = Expr::UnaryOp(UnOp::Deref, Box::new(Expr::Cast(ep, Box::new(Expr::Ident(s_sym)))));
                                stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs))));
                            }
                            return Ok(Some(Expr::StmtExpr { stmts, value: Box::new(Expr::Ident(d_sym)) }));
                        }
                    }
                }
                let (ret, params) = match real {
                    "memcpy" | "memmove" => (vp.clone(), vec![vp.clone(), vp, sz]),
                    "memset" => (vp.clone(), vec![vp, Type::I32, sz]),
                    "strcpy" | "strcat" => (cp.clone(), vec![cp.clone(), cp]),
                    _ => (cp.clone(), vec![cp.clone(), cp, sz]),
                };
                let id = self.ensure_synthetic_fn(real, ret, params);
                Ok(Some(Expr::Call { callee: Box::new(Expr::Ident(id)), args, ret_buf: None }))
            }
            "__builtin_memcpy" | "__builtin_memmove" | "__builtin_memset" | "__builtin_memcmp"
            | "__builtin_strlen" | "__builtin_strcmp" | "__builtin_strcpy" | "__builtin_strncpy"
            | "__builtin_strcat" | "__builtin_strncat" | "__builtin_strchr" | "__builtin_strrchr"
            | "__builtin_strstr" | "__builtin_abort" | "__builtin_exit"
            | "__builtin_malloc" | "__builtin_calloc" | "__builtin_realloc" | "__builtin_free"
            | "__builtin_alloca" => {
                self.advance();
                let args = self.parse_call_args()?;
                let real = if name == "__builtin_alloca" { "alloca" } else { name.trim_start_matches("__builtin_") };
                let vp = Type::Ptr(Rc::new(Type::Void));
                let cp = Type::Ptr(Rc::new(Type::I8));
                let sz = if self.long_size == 4 { Type::U32 } else { Type::U64 };
                if (name == "__builtin_strlen" && args.len() == 1)
                    || (name == "__builtin_strcmp" && args.len() == 2)
                    || (name == "__builtin_strncmp" && args.len() == 3)
                {
                    fn str_lit_bytes(e: &Expr) -> Option<&[u8]> {
                        match e {
                            Expr::Str(b) => Some(b),
                            Expr::Cast(_, inner) | Expr::Qual(_, inner) => str_lit_bytes(inner),
                            _ => None,
                        }
                    }
                    if name == "__builtin_strlen" {
                        if let Some(bytes) = str_lit_bytes(&args[0]) {
                            let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()) as u64;
                            let sz_id = self.intern_ty(sz);
                            return Ok(Some(Expr::Cast(sz_id, Box::new(Expr::UInt(len)))));
                        }
                    } else if let (Some(b1), Some(b2)) = (str_lit_bytes(&args[0]), str_lit_bytes(&args[1])) {
                        let s1 = &b1[..b1.iter().position(|&b| b == 0).unwrap_or(b1.len())];
                        let s2 = &b2[..b2.iter().position(|&b| b == 0).unwrap_or(b2.len())];
                        let limit = if name == "__builtin_strncmp" {
                            self.const_eval_ice(&args[2]).map(|v| v.max(0) as usize)
                        } else {
                            Some(usize::MAX)
                        };
                        if let Some(lim) = limit {
                            let a = &s1[..s1.len().min(lim)];
                            let b = &s2[..s2.len().min(lim)];
                            let cmp = match a.cmp(b) {
                                std::cmp::Ordering::Less => -1i64,
                                std::cmp::Ordering::Equal => 0i64,
                                std::cmp::Ordering::Greater => 1i64,
                            };
                            return Ok(Some(Expr::Int(cmp)));
                        }
                    }
                }
                if name == "__builtin_memcpy" && args.len() == 3 && self.in_func {
                    if let Some(n) = self.const_eval_ice(&args[2]) {
                        if matches!(n, 0 | 1 | 2 | 4 | 8 | 16) {
                            let d_sym = self.define(&format!("__mc_d_{}", self.syms.len()), vp.clone(), false);
                            self.frame_size = (self.frame_size + 7) & !7;
                            self.frame_size += 8;
                            self.syms[d_sym].slot = Some(self.frame_size);
                            let s_sym = self.define(&format!("__mc_s_{}", self.syms.len()), vp.clone(), false);
                            self.frame_size += 8;
                            self.syms[s_sym].slot = Some(self.frame_size);
                            let mut args = args;
                            let src_e = args.remove(1);
                            let dst_e = args.remove(0);
                            let mut stmts = vec![
                                Stmt::Decl(vec![
                                    VarDef { sym: d_sym, init: Some(dst_e) },
                                    VarDef { sym: s_sym, init: Some(src_e) },
                                ]),
                            ];
                            if n == 16 {
                                let u64p = self.intern_ty(Type::Ptr(Rc::new(Type::U64)));
                                for idx in 0..2i64 {
                                    let lhs = Expr::Index(
                                        Box::new(Expr::Cast(u64p, Box::new(Expr::Ident(d_sym)))),
                                        Box::new(Expr::Int(idx)),
                                    );
                                    let rhs = Expr::Index(
                                        Box::new(Expr::Cast(u64p, Box::new(Expr::Ident(s_sym)))),
                                        Box::new(Expr::Int(idx)),
                                    );
                                    stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs))));
                                }
                            } else if n > 0 {
                                let elem = match n {
                                    1 => Type::U8,
                                    2 => Type::U16,
                                    4 => Type::U32,
                                    _ => Type::U64,
                                };
                                let ep = self.intern_ty(Type::Ptr(Rc::new(elem)));
                                let lhs = Expr::UnaryOp(UnOp::Deref, Box::new(Expr::Cast(ep, Box::new(Expr::Ident(d_sym)))));
                                let rhs = Expr::UnaryOp(UnOp::Deref, Box::new(Expr::Cast(ep, Box::new(Expr::Ident(s_sym)))));
                                stmts.push(Stmt::Expr(Expr::Assign(AssignOp::Set, Box::new(lhs), Box::new(rhs))));
                            }
                            return Ok(Some(Expr::StmtExpr { stmts, value: Box::new(Expr::Ident(d_sym)) }));
                        }
                    }
                }
                let (ret, params) = match real {
                    "memcpy" | "memmove" => (vp.clone(), vec![vp.clone(), vp, sz]),
                    "memset" => (vp.clone(), vec![vp, Type::I32, sz]),
                    "memcmp" => (Type::I32, vec![vp.clone(), vp, sz]),
                    "strlen" => (sz, vec![cp]),
                    "strcmp" => (Type::I32, vec![cp.clone(), cp]),
                    "strcpy" | "strcat" | "strstr" => (cp.clone(), vec![cp.clone(), cp]),
                    "strncpy" | "strncat" => (cp.clone(), vec![cp.clone(), cp, sz]),
                    "strchr" | "strrchr" => (cp.clone(), vec![cp, Type::I32]),
                    "abort" => (Type::Void, vec![]),
                    "exit" => (Type::Void, vec![Type::I32]),
                    "malloc" | "alloca" => (vp, vec![sz]),
                    "calloc" => (vp, vec![sz.clone(), sz]),
                    "realloc" => (vp.clone(), vec![vp, sz]),
                    "free" => (Type::Void, vec![vp]),
                    _ => (Type::I32, vec![]),
                };
                let id = self.ensure_synthetic_fn(real, ret, params);
                Ok(Some(Expr::Call { callee: Box::new(Expr::Ident(id)), args, ret_buf: None }))
            }
            "__builtin_extract_return_addr" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                let vp = Type::Ptr(Rc::new(Type::Void));
                if let Some(a) = args.drain(..).next() {
                    return Ok(Some(a));
                }
                let vp_id = self.intern_ty(vp);
                Ok(Some(Expr::Cast(vp_id, Box::new(Expr::Int(0)))))
            }
            "__builtin_return_address" | "__builtin_frame_address" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let lvl = it.next().and_then(|e| self.const_eval_ice(&e)).unwrap_or(0);
                let vp = Type::Ptr(Rc::new(Type::Void));
                let vp_id = self.intern_ty(vp.clone());
                if lvl != 0 {
                    return Ok(Some(Expr::Cast(vp_id, Box::new(Expr::Int(0)))));
                }
                let out = self.alloc_local("", vp.clone());
                let asm_tmpl = match (name, self.target) {
                    ("__builtin_frame_address", Target::X86_64) => "movq %%rbp, %0",
                    ("__builtin_return_address", Target::X86_64) => "movq 8(%%rbp), %0",
                    ("__builtin_frame_address", Target::Aarch64) => "mov %0, x29",
                    ("__builtin_return_address", Target::Aarch64) => "ldr %0, [x29, #8]",
                    ("__builtin_frame_address", Target::RiscV64) => "mv %0, s0",
                    ("__builtin_return_address", Target::RiscV64) => "ld %0, -8(s0)",
                    ("__builtin_frame_address", Target::LoongArch64) => "move %0, $fp",
                    ("__builtin_return_address", Target::LoongArch64) => "ld.d %0, $fp, -8",
                    ("__builtin_frame_address", Target::Ppc64) => "mr %0, 31",
                    ("__builtin_return_address", Target::Ppc64) => "ld %0, 32(31)",
                    _ => return Ok(Some(Expr::Cast(vp_id, Box::new(Expr::Int(0))))),
                };
                let asm_stmt = Stmt::InlineAsmExt {
                    template: asm_tmpl.into(),
                    outputs: vec![AsmOperand { constraint: "=r".into(), name: None, expr: Box::new(Expr::Ident(out)) }],
                    inputs: vec![],
                    clobbers: vec![],
                    labels: vec![],
                };
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![asm_stmt],
                    value: Box::new(Expr::Ident(out)),
                }))
            }
            "__builtin_prefetch" | "__builtin_assume" => {
                self.advance();
                let args = self.parse_call_args()?;
                let mut seq: Vec<Expr> = args;
                seq.push(Expr::Cast(TID_VOID, Box::new(Expr::Int(0))));
                Ok(Some(Expr::Comma(seq)))
            }
            "__builtin_convertvector" => {
                self.advance();
                self.expect_punct("(")?;
                let src = self.parse_assign()?;
                self.expect_punct(",")?;
                let dst_ty = self.parse_type_name()?;
                self.expect_punct(")")?;
                let (dst_elem, dst_len) = match self.resolve_ty(&dst_ty) {
                    Type::Vector(el, n) => ((*el).clone(), n),
                    _ => return Err("__builtin_convertvector requires a vector target type".into()),
                };
                let src_ty = self.resolve_ty(&self.expr_type(&src));
                let tmp = self.alloc_local("", src_ty);
                let mut entries = Vec::with_capacity(dst_len);
                let dst_elem_id = self.intern_ty(dst_elem);
                for i in 0..dst_len {
                    let elem_e = Expr::Index(Box::new(Expr::Ident(tmp)), Box::new(Expr::Int(i as i64)));
                    entries.push(InitEntry {
                        designator: vec![],
                        value: Expr::Cast(dst_elem_id, Box::new(elem_e)),
                    });
                }
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef { sym: tmp, init: Some(src) }])],
                    value: Box::new({ let csym = self.alloc_local("", dst_ty); Expr::CompoundLit { sym: csym, entries } }),
                }))
            }
            "__builtin_shufflevector" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                if args.len() < 3 {
                    return Err("__builtin_shufflevector requires at least 3 arguments".into());
                }
                let v1 = args.remove(0);
                let v2 = args.remove(0);
                let v1_ty = self.resolve_ty(&self.expr_type(&v1));
                let v2_ty = self.resolve_ty(&self.expr_type(&v2));
                let (elem_ty, n1) = match &v1_ty {
                    Type::Vector(el, n) => ((**el).clone(), *n),
                    _ => return Err("__builtin_shufflevector requires vector operands".into()),
                };
                let t1 = self.alloc_local("", v1_ty);
                let t2 = self.alloc_local("", v2_ty);
                let elem_id = self.intern_ty(elem_ty.clone());
                let mut entries = Vec::with_capacity(args.len());
                for idx_e in &args {
                    let idx = self.const_eval_ice(idx_e).unwrap_or(0);
                    let val = if idx < 0 {
                        Expr::Cast(elem_id, Box::new(Expr::Int(0)))
                    } else if (idx as usize) < n1 {
                        Expr::Index(Box::new(Expr::Ident(t1)), Box::new(Expr::Int(idx)))
                    } else {
                        Expr::Index(Box::new(Expr::Ident(t2)), Box::new(Expr::Int(idx - n1 as i64)))
                    };
                    entries.push(InitEntry { designator: vec![], value: val });
                }
                let res_ty = Type::Vector(Rc::new(elem_ty), entries.len());
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![
                        VarDef { sym: t1, init: Some(v1) },
                        VarDef { sym: t2, init: Some(v2) },
                    ])],
                    value: Box::new({ let csym = self.alloc_local("", res_ty); Expr::CompoundLit { sym: csym, entries } }),
                }))
            }
            _ => Ok(None),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        // `__has_*` feature-test macros are also accepted in expressions
        // by GCC (extension); mirror the preprocessor's answers.
        if let Some(Tok::Ident(name)) = self.cur().cloned() {
            if matches!(name.as_str(),
                "__has_c_attribute" | "__has_attribute" | "__has_builtin"
                | "__has_feature" | "__has_extension" | "__has_warning")
            {
                self.advance();
                self.expect_punct("(")?;
                let mut inner = String::new();
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("(") { depth += 1; }
                    if self.is_punct(")") {
                        if depth == 0 { break; }
                        depth -= 1;
                    }
                    match self.advance() {
                        Some(Tok::Ident(s)) | Some(Tok::Punct(s)) => inner.push_str(&s),
                        Some(Tok::Int(v)) => inner.push_str(&v.to_string()),
                        _ => {}
                    }
                }
                self.expect_punct(")")?;
                let v = match name.as_str() {
                    "__has_c_attribute" | "__has_attribute" => return Ok(Expr::Int(crate::cpp::attr_value(&inner))),
                    "__has_builtin" => crate::cpp::is_known_builtin(inner.trim()),
                    "__has_feature" => false,
                    "__has_extension" => self.std_mode.is_gnu(),
                    _ => true, // __has_warning
                };
                return Ok(Expr::Int(v as i64));
            }
        }
        if let Some(Tok::Ident(name)) = self.cur().cloned() {
            if name.starts_with("__builtin_") || name.starts_with("__atomic_") || name.starts_with("__sync_") || name.starts_with("_mm_") || name.starts_with("_mm256_") || name.starts_with("_mm512_") || name.starts_with("__riscv_") {
                if let Some(e) = self.parse_builtin(&name)? {
                    return Ok(e);
                }
            }
        }
        if self.is_kw("true") { self.advance(); return Ok(Expr::Int(1)); }
        if self.is_kw("false") { self.advance(); return Ok(Expr::Int(0)); }
        if self.is_kw("nullptr") {
            self.require_std(5, "nullptr")?;
            self.advance();
            // C23: nullptr has type void* (sizeof(nullptr) == sizeof(void*)).
            let vp = self.intern_ty(Type::Ptr(Rc::new(Type::Void)));
            return Ok(Expr::Cast(vp, Box::new(Expr::Int(0))));
        }
        let t = self.cur().cloned();
        match t {
            Some(Tok::Int(v)) => { self.advance(); Ok(Expr::Int(v)) }
            Some(Tok::UInt(v)) => { self.advance(); Ok(Expr::UInt(v)) }
            Some(Tok::Long(v)) => {
                self.advance();
                if self.long_size == 8 || v > i32::MAX as i64 || v < i32::MIN as i64 {
                    Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v))))
                } else {
                    Ok(Expr::Cast(TID_I32, Box::new(Expr::Int(v))))
                }
            }
            Some(Tok::ULong(v)) => {
                self.advance();
                if self.long_size == 8 || v > u32::MAX as u64 {
                    Ok(Expr::Cast(TID_U64, Box::new(Expr::UInt(v))))
                } else {
                    Ok(Expr::Cast(TID_U32, Box::new(Expr::UInt(v))))
                }
            }
            Some(Tok::HexLong(v)) => {
                self.advance();
                if self.long_size == 8 {
                    Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v as i64))))
                } else {
                    Ok(Expr::Cast(TID_U32, Box::new(Expr::UInt(v))))
                }
            }
            Some(Tok::LLong(v)) => {
                self.advance();
                Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v))))
            }
            Some(Tok::ULLong(v)) => {
                self.advance();
                Ok(Expr::Cast(TID_U64, Box::new(Expr::UInt(v))))
            }
            Some(Tok::BitInt(v, signed, bits)) => {
                self.advance();
                self.require_std(5, "_BitInt literal suffix")?;
                let ty = Type::BitInt(bits, signed);
                let val_expr = if v <= u64::MAX as u128 {
                    if signed && v <= i64::MAX as u128 {
                        Expr::Int(v as i64)
                    } else {
                        Expr::UInt(v as u64)
                    }
                } else {
                    let hi = (v >> 64) as u64;
                    let lo = v as u64;
                    let t128 = self.intern_ty(Type::BitInt(128, signed));
                    Expr::BinOp(
                        BinOp::BitOr,
                        Box::new(Expr::BinOp(
                            BinOp::Shl,
                            Box::new(Expr::Cast(t128, Box::new(Expr::UInt(hi)))),
                            Box::new(Expr::Int(64)),
                        )),
                        Box::new(Expr::Cast(t128, Box::new(Expr::UInt(lo)))),
                    )
                };
                let tid = self.intern_ty(ty);
                Ok(Expr::Cast(tid, Box::new(val_expr)))
            }
            Some(Tok::Float(v, kind)) => {
                self.advance();
                Ok(match kind {
                    1 => Expr::Cast(TID_F32, Box::new(Expr::Float(v))),
                    2 => Expr::Cast(TID_F80, Box::new(Expr::Float(v))),
                    _ => Expr::Float(v),
                })
            }
            Some(Tok::Decimal(bits, width)) => {
                self.uses_decimal = true;
                self.advance();
                Ok(Expr::DecimalLit { bits, width })
            }
            Some(Tok::WChar(v, kind)) => {
                self.advance();
                if kind == 4 {
                    // u8'x' is a C23 addition.
                    self.require_std(5, "u8 character literal")?;
                    Ok(Expr::Cast(TID_U8, Box::new(Expr::Char(v))))
                } else {
                    let wt = self.intern_ty(crate::ast::wide_elem(kind));
                    Ok(Expr::Cast(wt, Box::new(Expr::Char(v))))
                }
            }
            Some(Tok::WStr(s, kind)) => {
                self.advance();
                Ok(Expr::WStr(s, kind))
            }
            Some(Tok::F80(bytes)) => {
                self.advance();
                Ok(Expr::F80Lit(bytes))
            }
            Some(Tok::ImagF80(bytes)) => {
                self.advance();
                let cx_tid = self.intern_ty(Type::Complex(Rc::new(Type::F80)));
                Ok(Expr::ComplexLit {
                    ty: cx_tid,
                    re: Box::new(Expr::F80Lit([0u8; 16])),
                    im: Box::new(Expr::F80Lit(bytes)),
                })
            }
            Some(Tok::Imag(v, kind)) => {
                self.advance();
                let elem = match kind { 1 => Type::F32, 2 => Type::F80, _ => Type::F64 };
                let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                Ok(Expr::ComplexLit {
                    ty: cx_tid,
                    re: Box::new(Expr::Float(0.0)),
                    im: Box::new(Expr::Float(v)),
                })
            }
            Some(Tok::Char(v)) => { self.advance(); Ok(Expr::Char(v)) }
            Some(Tok::Str(s)) => { self.advance(); Ok(Expr::Str(s)) }
            Some(Tok::Ident(name)) => {
                if self.in_func && (name == "__func__" || name == "__FUNCTION__" || name == "__PRETTY_FUNCTION__") {
                    self.advance();
                    return Ok(Expr::Str(self.cur_func.as_bytes().to_vec()));
                }
                let id = match self.lookup(&name) {
                    Some(id) => id,
                    None => {
                        if std::env::var_os("CRUSTY_DEBUG").is_some() {
                            let lo = self.pos.saturating_sub(30);
                            let hi = (self.pos + 25).min(self.toks.len());
                            eprintln!("undefined {} at {}: {:?}", name, self.pos, &self.toks[lo..hi]);
                            for sc in self.scopes.iter().rev() {
                                let keys: Vec<&String> = sc.keys().collect();
                                eprintln!("scope({}): {:?}", sc.len(), keys);
                            }
                        }
                        return Err(format!("undefined identifier: {}", name));
                    }
                };
                self.advance();
                Ok(Expr::Ident(id))
            }
            Some(Tok::Punct(_)) if self.is_punct("(") => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            other => Err(format!("unexpected token in expression: {:?}", other)),
        }
    }

    // ---------- types of expressions (for codegen) ----------
    pub fn expr_type(&self, e: &Expr) -> Type {
        match e {
            Expr::Int(v) => {
                if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 { Type::I32 }
                else { Type::I64 }
            }
            Expr::UInt(v) => {
                if *v <= u32::MAX as u64 { Type::U32 } else { Type::U64 }
            }
            Expr::Float(_) => Type::F64,
            Expr::F80Lit(_) => Type::F80,
            Expr::DecimalLit { width, .. } => match width {
                32 => Type::Decimal32,
                128 => Type::Decimal128,
                _ => Type::Decimal64,
            },
            Expr::WStr(s, kind) => Type::Array(
                std::rc::Rc::new(crate::ast::wide_elem(*kind)),
                Some(crate::ast::wstr_units(s, *kind).len() + 1),
            ),
            Expr::Char(_) => Type::I32,
            Expr::Str(s) => Type::Array(Rc::new(Type::I8), Some(s.len() + 1)),
            Expr::Qual(_, inner) => self.expr_type(inner),
            Expr::Ident(sym) => self.sym_ty(*sym).clone(),
            Expr::Call { callee, .. } => {
                match &self.expr_type(callee) {
                    Type::Func { ret, .. } => ret.as_ref().clone(),
                    Type::Ptr(inner) => match inner.as_ref() {
                        Type::Func { ret, .. } => ret.as_ref().clone(),
                        _ => Type::I64,
                    },
                    _ => Type::I64,
                }
            }
            Expr::BinOp(op, l, r) => {
                let a = self.expr_type(l);
                let b = self.expr_type(r);
                // Pointer arithmetic preserves the pointer type.
                if matches!(op, BinOp::Add | BinOp::Sub) {
                    if matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..)) && is_int_ty(&b) {
                        return match a { Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e), t => t };
                    }
                    if matches!(op, BinOp::Add)
                        && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..)) && is_int_ty(&a)
                    {
                        return match b { Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e), t => t };
                    }
                    if matches!(op, BinOp::Sub)
                        && matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
                        && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
                    {
                        return if crate::ast::target_ptr_size(self.target) == 4 { Type::I32 } else { Type::I64 };
                    }
                }
                // Comparisons/logical operators yield `int`, never the operand type.
                if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::LogAnd | BinOp::LogOr) {
                    Type::I32
                } else if crate::ast::decimal_width(&a).is_some() || crate::ast::decimal_width(&b).is_some() {
                    // Decimal wins over binary float and integer types.
                    match crate::ast::decimal_width(&a).unwrap_or(0).max(crate::ast::decimal_width(&b).unwrap_or(0)) {
                        128 => Type::Decimal128,
                        64 => Type::Decimal64,
                        _ => Type::Decimal32,
                    }
                } else if matches!(a, Type::F80) || matches!(b, Type::F80) { Type::F80 }
                else if matches!(a, Type::F64) || matches!(b, Type::F64) { Type::F64 }
                else if matches!(a, Type::F32) || matches!(b, Type::F32) { Type::F32 }
                else if let (Type::BitInt(ab, asg), Type::BitInt(bb, bsg)) = (&a, &b) {
                    let bits = (*ab).max(*bb);
                    let sg = if ab == bb { *asg && *bsg } else if ab > bb { *asg } else { *bsg };
                    Type::BitInt(bits, sg)
                } else if matches!(a, Type::I128 | Type::U128) || matches!(b, Type::I128 | Type::U128) {
                    if matches!(op, BinOp::Shl | BinOp::Shr) {
                        if matches!(a, Type::I128 | Type::U128) { a.clone() } else { b.clone() }
                    } else if matches!(a, Type::U128) || matches!(b, Type::U128) {
                        Type::U128
                    } else {
                        Type::I128
                    }
                } else if matches!(a, Type::BitInt(..)) || matches!(b, Type::BitInt(..)) {
                    fn promoted(t: &Type) -> Type {
                        match t {
                            Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
                            other => other.clone(),
                        }
                    }
                    fn std_width(t: &Type) -> Option<u16> {
                        match t {
                            Type::I32 | Type::U32 => Some(32),
                            Type::I64 | Type::U64 => Some(64),
                            _ => None,
                        }
                    }
                    let (bi_bits, bi_sg, other) = if let Type::BitInt(bits, sg) = &a {
                        (*bits, *sg, promoted(&b))
                    } else if let Type::BitInt(bits, sg) = &b {
                        (*bits, *sg, promoted(&a))
                    } else {
                        unreachable!()
                    };
                    if let Some(ow) = std_width(&other) {
                        if bi_bits > ow { Type::BitInt(bi_bits, bi_sg) } else { other }
                    } else {
                        Type::BitInt(bi_bits, bi_sg)
                    }
                } else {
                    // Usual arithmetic conversions (integer promotions,
                    // then the common-type ladder) — losing unsignedness
                    // here miscompiles nested ops like `(uhash + i) % cap`.
                    fn promoted(t: &Type) -> Type {
                        match t {
                            Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
                            other => other.clone(),
                        }
                    }
                    let pa = promoted(&a);
                    let pb = promoted(&b);
                    if matches!(pa, Type::U64) || matches!(pb, Type::U64) {
                        Type::U64
                    } else if matches!(pa, Type::I64) || matches!(pb, Type::I64) {
                        Type::I64
                    } else if matches!(pa, Type::U32) || matches!(pb, Type::U32) {
                        Type::U32
                    } else if matches!(pa, Type::Ptr(_)) {
                        pa
                    } else if matches!(pb, Type::Ptr(_)) {
                        pb
                    } else {
                        Type::I32
                    }
                }
            }
            Expr::UnaryOp(op, e) => match op {
                UnOp::Deref => match self.expr_type(e) {
                    Type::Ptr(t) | Type::Array(t, _) | Type::Vla(t, _) => self.resolve_ty(&t),
                    other => other,
                },
                UnOp::Addr => Type::Ptr(Rc::new(self.expr_type(e))),
                UnOp::Not => Type::I32,
                _ => self.expr_type(e),
            },
            Expr::IncDec { e, .. } => self.expr_type(e),
            Expr::Assign(_, l, _) => self.expr_type(l),
            Expr::Cast(ty, _) => self.ty(*ty).clone(),
            Expr::Cond(_, a, b) => {
                let decay = |t: Type| match t { Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e), other => other };
                let x = decay(self.expr_type(a));
                let y = decay(self.expr_type(b));
                // Complex arms: result is complex with the wider element
                // type (a scalar arm contributes its own float type).
                let cx_elem = |t: &Type| -> Option<Type> {
                    match t {
                        Type::Complex(el) => Some(el.as_ref().clone()),
                        Type::F32 | Type::F64 | Type::F80 => Some(t.clone()),
                        _ => None,
                    }
                };
                let rank = |t: &Type| match t {
                    Type::F80 => 3,
                    Type::F64 => 2,
                    Type::F32 => 1,
                    _ => 0,
                };
                if crate::ast::decimal_width(&x).is_some() || crate::ast::decimal_width(&y).is_some() {
                    return match crate::ast::decimal_width(&x).unwrap_or(0).max(crate::ast::decimal_width(&y).unwrap_or(0)) {
                        128 => Type::Decimal128,
                        64 => Type::Decimal64,
                        _ => Type::Decimal32,
                    };
                }
                let is_cx = |t: &Type| matches!(t, Type::Complex(_));
                if is_cx(&x) || is_cx(&y) {
                    let ex = cx_elem(&x).unwrap_or(Type::F64);
                    let ey = cx_elem(&y).unwrap_or(Type::F64);
                    let el = if rank(&ex) >= rank(&ey) { ex } else { ey };
                    return Type::Complex(std::rc::Rc::new(el));
                }
                if crate::codegen::is_wide_type(&x) { x }
                else if crate::codegen::is_wide_type(&y) { y }
                else if matches!(x, Type::F80) || matches!(y, Type::F80) { Type::F80 }
                else if matches!(x, Type::F64) || matches!(y, Type::F64) { Type::F64 }
                else if matches!(x, Type::F32) || matches!(y, Type::F32) { Type::F32 }
                else if matches!(x, Type::Ptr(_)) { x }
                else if matches!(y, Type::Ptr(_)) { y }
                else {
                    let rx = self.resolve_ty(&x);
                    let ry = self.resolve_ty(&y);
                    if is_int_ty(&rx) && is_int_ty(&ry) {
                        Self::common_const_ty(&Self::promoted_const_ty(&rx), &Self::promoted_const_ty(&ry))
                    } else {
                        x
                    }
                }
            }
            Expr::BuiltinConstP(_) => Type::I32,
            Expr::Sizeof { .. } => if self.long_size == 4 { Type::U32 } else { Type::U64 },
            Expr::Index(base, _) => {
                let t = self.expr_type(base);
                match t {
                    Type::Array(elem, _) | Type::Vla(elem, _) => elem.as_ref().clone(),
                    Type::Vector(elem, _) => elem.as_ref().clone(),
                    Type::Ptr(elem) => elem.as_ref().clone(),
                    other => other,
                }
            }
            Expr::Field(base, name) => self.field_type(base, name),
            Expr::PtrField(base, name) => self.field_type(base, name),
            Expr::Comma(v) => v.last().map(|e| self.expr_type(e)).unwrap_or(Type::Void),
            Expr::InitList(_) => Type::Void,
            Expr::CompoundLit { sym, .. } => self.sym_ty(*sym).clone(),
            Expr::VaStart { .. } | Expr::VaEnd(_) | Expr::VaCopy { .. } => Type::Void,
            Expr::VaArg(_, ty) => self.ty(*ty).clone(),
            Expr::StmtExpr { value, .. } => self.expr_type(value),
            Expr::ComplexLit { ty, .. } => self.ty(*ty).clone(),
            Expr::ComplexPart { e, .. } => match self.expr_type(e) {
                Type::Complex(el) => el.as_ref().clone(),
                _ => Type::F64,
            },
            Expr::AtomicOp { kind, ptr, .. } => {
                let pointee = match self.expr_type(ptr) {
                    Type::Ptr(el) => el.as_ref().clone(),
                    _ => Type::I64,
                };
                match kind {
                    AtomicKind::Load | AtomicKind::Exchange | AtomicKind::FetchAdd
                    | AtomicKind::FetchSub | AtomicKind::FetchAnd | AtomicKind::FetchOr
                    | AtomicKind::FetchXor => pointee,
                    AtomicKind::Store | AtomicKind::Fence => Type::Void,
                    AtomicKind::Cas => Type::Bool,
                }
            }
        }
    }

    fn field_type(&self, base: &Expr, name: &str) -> Type {
        let bt = self.expr_type(base);
        let st = match bt {
            Type::Struct { .. } => bt,
            Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _) => match e.as_ref() {
                Type::Struct { .. } => (*e).clone(),
                _ => return Type::I8,
            },
            _ => return Type::I8,
        };
        if let Some((fty, _)) = self.find_field_meta(&st, name) {
            return fty;
        }
        Type::I8
    }

    pub fn resolve_struct(&self, ty: &Type) -> Option<Rc<Vec<StructField>>> {
        match ty {
            Type::Struct { fields: Some(f), .. } => Some(f.clone()),
            Type::Struct { name: Some(n), .. } => {
                self.struct_scopes.iter().rev().find_map(|m| m.get(n)).and_then(|&tid| match self.ty(tid) {
                    Type::Struct { fields: Some(f), .. } => Some(f.clone()),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    /// Fast field lookup returning only `(type, qnode)` without computing
    /// full struct byte layout (`type_size_for` / `type_align_for`).
    fn find_field_meta(&self, ty: &Type, name: &str) -> Option<(Type, QNode)> {
        let st = match ty { Type::Ptr(e) | Type::Array(e, _) => e.as_ref(), other => other };
        let st = self.resolve_ty(st);
        let fields = match &st {
            Type::Struct { fields: Some(f), .. } => f.clone(),
            _ => return None,
        };
        for sf in fields.iter() {
            if sf.name == name {
                return Some((sf.ty.clone(), sf.qnode.clone()));
            }
            if sf.name.is_empty() && matches!(&sf.ty, Type::Struct { fields: Some(_), .. }) {
                if let Some((sub_ty, mut sq)) = self.find_field_meta(&sf.ty, name) {
                    sq.quals.merge(sf.quals);
                    return Some((sub_ty, sq));
                }
            }
        }
        None
    }

    fn find_field_full(&self, ty: &Type, name: &str) -> Option<(usize, FieldLayout, QNode)> {
        let st = match ty { Type::Ptr(e) | Type::Array(e, _) => e.as_ref(), other => other };
        let st = self.resolve_ty(st);
        let (fields, is_union, packed) = match &st {
            Type::Struct { fields: Some(f), is_union, packed, .. } => (f.clone(), *is_union, *packed),
            _ => return None,
        };
        let layouts = self.compute_layout(&fields, is_union, packed);
        for (l, sf) in layouts.into_iter().zip(fields.iter()) {
            if l.name == name {
                return Some((l.byte_off, l, sf.qnode.clone()));
            }
            if l.name.is_empty() && matches!(&l.ty, Type::Struct { fields: Some(_), .. }) {
                if let Some((off, sub, mut sq)) = self.find_field_full(&l.ty, name) {
                    sq.quals.merge(sf.quals);
                    return Some((l.byte_off + off, sub, sq));
                }
            }
        }
        None
    }

    pub(crate) fn find_field(&self, ty: &Type, name: &str) -> Option<(usize, FieldLayout)> {
        self.find_field_full(ty, name).map(|(off, lay, _)| (off, lay))
    }

    fn expr_qnode(&self, e: &Expr) -> QNode {
        match e {
            Expr::Qual(q, _) => q.clone(),
            Expr::Ident(sym) => self.syms[*sym].qnode.clone(),
            Expr::CompoundLit { sym, .. } => self.syms[*sym].qnode.clone(),
            Expr::UnaryOp(UnOp::Deref, inner) => self.expr_qnode(inner).child(),
            Expr::UnaryOp(UnOp::Addr, inner) => QNode::wrap(Quals::default(), self.expr_qnode(inner)),
            Expr::Index(base, _) => self.expr_qnode(base).child(),
            Expr::Field(base, name) => {
                let bq = self.expr_qnode(base);
                let bt = self.expr_type(base);
                let mut fq = self.find_field_meta(&bt, name).map(|(_, q)| q).unwrap_or_default();
                fq.quals.merge(bq.quals);
                fq
            }
            Expr::PtrField(base, name) => {
                let pq = self.expr_qnode(base).child();
                let bt = self.expr_type(base);
                let mut fq = self.find_field_meta(&bt, name).map(|(_, q)| q).unwrap_or_default();
                fq.quals.merge(pq.quals);
                fq
            }
            Expr::Comma(v) => v.last().map(|x| self.expr_qnode(x)).unwrap_or_default(),
            Expr::StmtExpr { value, .. } => self.expr_qnode(value),
            Expr::Cond(_, a, b) => {
                let mut qa = self.expr_qnode(a);
                let qb = self.expr_qnode(b);
                qa.quals.merge(qb.quals);
                if let (Some(ia), Some(ib)) = (qa.inner.as_mut(), qb.inner.as_ref()) {
                    ia.quals.merge(ib.quals);
                }
                qa
            }
            _ => QNode::default(),
        }
    }

    fn elem_scalar_count(&self, ty: &Type) -> usize {
        let ty = self.resolve_ty(ty);
        match ty {
            Type::Array(e, Some(n)) => n * self.elem_scalar_count(&e),
            Type::Vector(e, n) => n * self.elem_scalar_count(&e),
            Type::Struct { fields: Some(f), is_union, .. } => {
                if is_union {
                    f.first().map(|x| self.elem_scalar_count(&x.ty)).unwrap_or(1)
                } else {
                    f.iter().map(|x| self.elem_scalar_count(&x.ty)).sum::<usize>().max(1)
                }
            }
            _ => 1,
        }
    }

    fn complete_array(&self, ty: Type, init: &Expr) -> Type {
        let Type::Array(elem, None) = ty else { return ty };
        let n = match init {
            Expr::Str(s) => s.len() + 1,
            Expr::WStr(s, kind) => crate::ast::wstr_units(s, *kind).len() + 1,
            Expr::InitList(entries) => {
                let elem_res = self.resolve_ty(&elem);
                let is_agg = matches!(elem_res, Type::Array(..) | Type::Struct { .. } | Type::Vector(..));
                if !is_agg {
                    let mut n = 0usize;
                    let mut cur = 0usize;
                    for ent in entries {
                        let idx = match ent.designator.first() {
                            Some(DesignatorStep::Index(j)) => *j + 1,
                            _ => cur + 1,
                        };
                        cur = idx;
                        n = n.max(idx);
                    }
                    n
                } else {
                    let unit = self.elem_scalar_count(&elem_res).max(1);
                    let elem_is_char_arr = matches!(&elem_res, Type::Array(inner, _) if matches!(**inner, Type::I8 | Type::U8 | Type::I32 | Type::U16 | Type::U32));
                    let mut cur = 0usize;
                    let mut sub = 0usize;
                    let mut max_n = 0usize;
                    for ent in entries {
                        if let Some(DesignatorStep::Index(j)) = ent.designator.first() {
                            cur = *j;
                            sub = 0;
                            max_n = max_n.max(cur + 1);
                            if ent.designator.len() == 1 {
                                cur += 1;
                            }
                            continue;
                        }
                        if sub == 0 {
                            match &ent.value {
                                Expr::InitList(_) => {
                                    cur += 1;
                                    max_n = max_n.max(cur);
                                }
                                Expr::Str(_) | Expr::WStr(..) if elem_is_char_arr => {
                                    cur += 1;
                                    max_n = max_n.max(cur);
                                }
                                _ if matches!(elem_res, Type::Struct { .. })
                                    && matches!(self.resolve_ty(&self.expr_type(&ent.value)), Type::Struct { .. }) =>
                                {
                                    cur += 1;
                                    max_n = max_n.max(cur);
                                }
                                _ => {
                                    sub += 1;
                                    max_n = max_n.max(cur + 1);
                                    if sub >= unit {
                                        cur += 1;
                                        sub = 0;
                                    }
                                }
                            }
                        } else {
                            match &ent.value {
                                Expr::InitList(inner) if inner.len() > 1 => {
                                    cur += 2;
                                    sub = 0;
                                    max_n = max_n.max(cur);
                                }
                                _ => {
                                    sub += 1;
                                    max_n = max_n.max(cur + 1);
                                    if sub >= unit {
                                        cur += 1;
                                        sub = 0;
                                    }
                                }
                            }
                        }
                    }
                    max_n
                }
            }
            _ => return Type::Array(elem, None),
        };
        Type::Array(elem, Some(n))
    }

    /// `Some((byte_off, bit_off, width, member_ty))` if `name` is a bitfield.
    pub fn field_bit(&self, ty: &Type, name: &str) -> Option<(usize, usize, usize, Type)> {
        let (off, l) = self.find_field(ty, name)?;
        let (bo, w) = l.bit?;
        Some((off, bo, w, l.ty.clone()))
    }

    pub fn field_offset(&self, ty: &Type, name: &str) -> usize {
        self.find_field(ty, name).map(|(off, _)| off).unwrap_or(0)
    }
}


fn unwrap_label_ret(s: &Stmt) -> Option<&Expr> {
    match s {
        Stmt::Return(Some(e)) => Some(e),
        Stmt::Seq(v) | Stmt::Block(v) => {
            let mut it = v.iter().filter(|x| !matches!(x, Stmt::Loc { .. } | Stmt::Empty));
            match (it.next(), it.next()) {
                (Some(Stmt::Return(Some(e))), None) => Some(e),
                _ => None,
            }
        }
        _ => None,
    }
}

fn qnode_normalize(mut q: QNode) -> QNode {
    if let Some(inner) = q.inner.take() {
        let ni = qnode_normalize(*inner);
        if !ni.quals.any() && ni.inner.is_none() && ni.params.is_empty() {
            q.inner = None;
        } else {
            q.inner = Some(Box::new(ni));
        }
    }
    q.params = q.params.into_iter().map(qnode_normalize).collect();
    q
}

fn match_q_ctrl(ty: &Type, q: &QNode) -> (Type, QNode) {
    match ty {
        Type::Atomic(e) => match_q_ctrl(e, &q.child()),
        Type::Array(e, _) => (Type::Ptr(e.clone()), qnode_normalize(QNode::wrap(Quals::default(), q.child()))),
        Type::Func { ret, params, varargs } => (
            Type::Ptr(Rc::new(Type::Func {
                ret: ret.clone(),
                params: params.clone(),
                varargs: *varargs,
            })),
            qnode_normalize(QNode::wrap(Quals::default(), q.clone())),
        ),
        t => (t.clone(), qnode_normalize(q.clone().strip_top(t))),
    }
}

fn match_q_assoc(ty: &Type, q: &QNode) -> (Type, QNode) {
    match ty {
        Type::Array(e, _) => (Type::Ptr(e.clone()), qnode_normalize(QNode::wrap(q.quals, q.child()))),
        Type::Func { ret, params, varargs } => (
            Type::Ptr(Rc::new(Type::Func {
                ret: ret.clone(),
                params: params.clone(),
                varargs: *varargs,
            })),
            qnode_normalize(QNode::wrap(Quals::default(), q.clone())),
        ),
        t => (t.clone(), qnode_normalize(q.clone())),
    }
}

fn propagate_array_quals(ty: &Type, q: &mut QNode, quals: Quals) {
    if !quals.any() { return; }
    if let Type::Array(elem, _) = ty {
        let mut inner = q.inner.take().unwrap_or_else(|| Box::new(QNode::default()));
        inner.quals.merge(quals);
        propagate_array_quals(elem, &mut inner, quals);
        q.inner = Some(inner);
    }
}

fn subst_decl_marker_q(ty: &Type, q: QNode, marker: &str, repl: QNode) -> QNode {
    match ty {
        Type::Struct { name, fields: None, .. } if name.as_deref() == Some(marker) => repl,
        Type::Ptr(inner) | Type::Array(inner, _) | Type::Complex(inner) => {
            let mut nq = q;
            let ci = nq.inner.take().map(|b| *b).unwrap_or_default();
            nq.inner = Some(Box::new(subst_decl_marker_q(inner, ci, marker, repl)));
            nq
        }
        Type::Func { ret, params, .. } => {
            let mut nq = q;
            let ci = nq.inner.take().map(|b| *b).unwrap_or_default();
            nq.inner = Some(Box::new(subst_decl_marker_q(ret, ci, marker, repl.clone())));
            let old_p = std::mem::take(&mut nq.params);
            nq.params = params.iter().enumerate()
                .map(|(i, p)| subst_decl_marker_q(p, old_p.get(i).cloned().unwrap_or_default(), marker, repl.clone()))
                .collect();
            nq
        }
        _ => q,
    }
}

/// Replace the placeholder type named `marker` (inserted by the
/// recursive declarator parser) with `repl` throughout `ty`.
fn subst_decl_marker(ty: Type, marker: &str, repl: Type) -> Type {
    match ty {
        Type::Struct { ref name, fields: None, .. } if name.as_deref() == Some(marker) => repl,
        Type::Ptr(inner) => Type::Ptr(Rc::new(subst_decl_marker((*inner).clone(), marker, repl))),
        Type::Array(elem, n) => {
            Type::Array(Rc::new(subst_decl_marker((*elem).clone(), marker, repl)), n)
        }
        Type::Func { ret, params, varargs } => Type::Func {
            ret: Rc::new(subst_decl_marker((*ret).clone(), marker, repl.clone())),
            params: params
                .iter()
                .map(|p| Rc::new(subst_decl_marker((**p).clone(), marker, repl.clone())))
                .collect(),
            varargs,
        },
        Type::Complex(el) => {
            Type::Complex(Rc::new(subst_decl_marker((*el).clone(), marker, repl)))
        }
        Type::Struct { name, fields: Some(fs), is_union, align, packed } => Type::Struct {
            name,
            is_union,
            align,
            packed,
            fields: Some(Rc::new(
                fs.iter()
                    .map(|f| StructField {
                        ty: subst_decl_marker(f.ty.clone(), marker, repl.clone()),
                        ..f.clone()
                    })
                    .collect(),
            )),
        },
        other => other,
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// Human-readable type name for diagnostics.
fn ty_label(ty: &Type) -> String {
    match ty {
        Type::Struct { name: Some(n), is_union: true, .. } => format!("union {}", n),
        Type::Struct { name: Some(n), .. } => format!("struct {}", n),
        Type::Struct { is_union: true, .. } => "union".to_string(),
        Type::Struct { .. } => "struct".to_string(),
        Type::Ptr(e) => format!("{} *", ty_label(e)),
        Type::Array(e, n) => match n {
            Some(n) => format!("{}[{}]", ty_label(e), n),
            None => format!("{}[]", ty_label(e)),
        },
        other => format!("{:?}", other).to_lowercase(),
    }
}
