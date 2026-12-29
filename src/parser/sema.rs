use super::types::*;
use super::*;

fn collect_mutated_syms_expr(sa: &AstArena<Stmt>, e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Assign(_, l, r) => {
            if let Expr::Ident(s) = l.as_ref() {
                out.insert(*s);
            }
            collect_mutated_syms_expr(sa, l, out);
            collect_mutated_syms_expr(sa, r, out);
        }
        Expr::IncDec { e, .. } => {
            if let Expr::Ident(s) = e.as_ref() {
                out.insert(*s);
            }
            collect_mutated_syms_expr(sa, e, out);
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            if let Expr::Ident(s) = inner.as_ref() {
                out.insert(*s);
            }
            collect_mutated_syms_expr(sa, inner, out);
        }
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::Field(a, _)
        | Expr::PtrField(a, _)
        | Expr::ComplexPart { e: a, .. } => {
            collect_mutated_syms_expr(sa, a, out);
        }
        Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
            collect_mutated_syms_expr(sa, a, out);
            collect_mutated_syms_expr(sa, b, out);
        }
        Expr::Cond(c, a, b) => {
            collect_mutated_syms_expr(sa, c, out);
            collect_mutated_syms_expr(sa, a, out);
            collect_mutated_syms_expr(sa, b, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_mutated_syms_expr(sa, callee, out);
            for a in args {
                collect_mutated_syms_expr(sa, a, out);
            }
        }
        Expr::Comma(v) => {
            for x in v {
                collect_mutated_syms_expr(sa, x, out);
            }
        }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es {
                collect_mutated_syms_expr(sa, &en.value, out);
            }
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts {
                collect_mutated_syms_stmt(sa, s, out);
            }
            collect_mutated_syms_expr(sa, value, out);
        }
        _ => {}
    }
}

fn collect_mutated_syms_stmt(sa: &AstArena<Stmt>, s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::Decl(vars) => {
            for vd in vars {
                if let Some(i) = &vd.init {
                    collect_mutated_syms_expr(sa, i, out);
                }
            }
        }
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => {
            collect_mutated_syms_expr(sa, e, out)
        }
        Stmt::If { cond, then, els } => {
            collect_mutated_syms_expr(sa, cond, out);
            collect_mutated_syms_stmt(sa, sa.get(*then), out);
            if let Some(e) = els {
                collect_mutated_syms_stmt(sa, sa.get(*e), out);
            }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_mutated_syms_expr(sa, cond, out);
            collect_mutated_syms_stmt(sa, sa.get(*body), out);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                collect_mutated_syms_stmt(sa, sa.get(*i), out);
            }
            if let Some(c) = cond {
                collect_mutated_syms_expr(sa, c, out);
            }
            if let Some(st) = step {
                collect_mutated_syms_expr(sa, st, out);
            }
            collect_mutated_syms_stmt(sa, sa.get(*body), out);
        }
        Stmt::Switch { tag, cases } => {
            collect_mutated_syms_expr(sa, tag, out);
            for c in cases {
                collect_mutated_syms_stmt(sa, &c.body, out);
            }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v {
                collect_mutated_syms_stmt(sa, st, out);
            }
        }
        Stmt::Label { body, .. } => collect_mutated_syms_stmt(sa, sa.get(*body), out),
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            for o in outputs {
                if let Expr::Ident(sym) = o.expr.as_ref() {
                    out.insert(*sym);
                }
                collect_mutated_syms_expr(sa, &o.expr, out);
            }
            for i in inputs {
                collect_mutated_syms_expr(sa, &i.expr, out);
            }
        }
        _ => {}
    }
}

pub(super) fn collect_used_syms_expr(sa: &AstArena<Stmt>, e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Ident(s) => {
            out.insert(*s);
        }
        Expr::Assign(_, l, r) => {
            collect_used_syms_expr(sa, l, out);
            collect_used_syms_expr(sa, r, out);
        }
        Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
            collect_used_syms_expr(sa, a, out);
            collect_used_syms_expr(sa, b, out);
        }
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::Field(a, _)
        | Expr::PtrField(a, _)
        | Expr::IncDec { e: a, .. }
        | Expr::ComplexPart { e: a, .. } => collect_used_syms_expr(sa, a, out),
        Expr::Cond(c, a, b) => {
            collect_used_syms_expr(sa, c, out);
            collect_used_syms_expr(sa, a, out);
            collect_used_syms_expr(sa, b, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_used_syms_expr(sa, callee, out);
            for a in args {
                collect_used_syms_expr(sa, a, out);
            }
        }
        Expr::Comma(v) => {
            for x in v {
                collect_used_syms_expr(sa, x, out);
            }
        }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es {
                collect_used_syms_expr(sa, &en.value, out);
            }
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts {
                collect_used_syms_stmt(sa, s, out);
            }
            collect_used_syms_expr(sa, value, out);
        }
        Expr::Sizeof { e: Some(e), .. }
        | Expr::BuiltinConstP(e)
        | Expr::VaStart { ap: e, .. }
        | Expr::VaArg(e, _)
        | Expr::VaEnd(e) => collect_used_syms_expr(sa, e, out),
        Expr::VaCopy { dst, src, .. } => {
            collect_used_syms_expr(sa, dst, out);
            collect_used_syms_expr(sa, src, out);
        }
        _ => {}
    }
}

fn collect_used_syms_stmt(sa: &AstArena<Stmt>, s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::Decl(vars) => {
            for vd in vars {
                if let Some(i) = &vd.init {
                    collect_used_syms_expr(sa, i, out);
                }
            }
        }
        Stmt::Expr(e)
        | Stmt::Return(Some(e))
        | Stmt::CaseLabel(Some(e))
        | Stmt::GotoExpr(e)
        | Stmt::Vla { size: e, .. } => collect_used_syms_expr(sa, e, out),
        Stmt::If { cond, then, els } => {
            collect_used_syms_expr(sa, cond, out);
            collect_used_syms_stmt(sa, sa.get(*then), out);
            if let Some(e) = els {
                collect_used_syms_stmt(sa, sa.get(*e), out);
            }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_used_syms_expr(sa, cond, out);
            collect_used_syms_stmt(sa, sa.get(*body), out);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                collect_used_syms_stmt(sa, sa.get(*i), out);
            }
            if let Some(c) = cond {
                collect_used_syms_expr(sa, c, out);
            }
            if let Some(st) = step {
                collect_used_syms_expr(sa, st, out);
            }
            collect_used_syms_stmt(sa, sa.get(*body), out);
        }
        Stmt::Switch { tag, cases } => {
            collect_used_syms_expr(sa, tag, out);
            for c in cases {
                collect_used_syms_stmt(sa, &c.body, out);
            }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v {
                collect_used_syms_stmt(sa, st, out);
            }
        }
        Stmt::Label { body, .. } => collect_used_syms_stmt(sa, sa.get(*body), out),
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            for o in outputs {
                collect_used_syms_expr(sa, &o.expr, out);
            }
            for i in inputs {
                collect_used_syms_expr(sa, &i.expr, out);
            }
        }
        _ => {}
    }
}

fn collect_local_decls_stmt(sa: &AstArena<Stmt>, s: &Stmt, out: &mut Vec<(SymId, u32)>) {
    let mut line = 1u32;
    fn rec(sa: &AstArena<Stmt>, s: &Stmt, line: &mut u32, out: &mut Vec<(SymId, u32)>) {
        match s {
            Stmt::Loc { line: l, .. } => *line = *l,
            Stmt::Decl(vars) => {
                for vd in vars {
                    out.push((vd.sym, *line));
                }
            }
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                for st in v {
                    rec(sa, st, line, out);
                }
            }
            Stmt::If { then, els, .. } => {
                rec(sa, sa.get(*then), line, out);
                if let Some(e) = els {
                    rec(sa, sa.get(*e), line, out);
                }
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Label { body, .. } => {
                rec(sa, sa.get(*body), line, out)
            }
            Stmt::For { init, body, .. } => {
                if let Some(i) = init {
                    rec(sa, sa.get(*i), line, out);
                }
                rec(sa, sa.get(*body), line, out);
            }
            Stmt::Switch { cases, .. } => {
                for c in cases {
                    rec(sa, &c.body, line, out);
                }
            }
            _ => {}
        }
    }
    rec(sa, s, &mut line, out);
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

fn subst_sym_const_in_calls_expr(
    sa: &mut AstArena<Stmt>,
    e: Expr,
    map: &HashMap<SymId, Expr>,
) -> Expr {
    match e {
        Expr::Call {
            callee,
            args,
            ret_buf,
        } => Expr::Call {
            callee: Box::new(subst_sym_const_in_calls_expr(sa, *callee, map)),
            args: args
                .into_iter()
                .map(|a| {
                    let a = subst_sym_const_in_calls_expr(sa, a, map);
                    subst_sym_const_expr(a, map)
                })
                .collect(),
            ret_buf,
        },
        Expr::BinOp(op, l, r) => Expr::BinOp(
            op,
            Box::new(subst_sym_const_in_calls_expr(sa, *l, map)),
            Box::new(subst_sym_const_in_calls_expr(sa, *r, map)),
        ),
        Expr::UnaryOp(op, a) => {
            Expr::UnaryOp(op, Box::new(subst_sym_const_in_calls_expr(sa, *a, map)))
        }
        Expr::Cast(to, a) => Expr::Cast(to, Box::new(subst_sym_const_in_calls_expr(sa, *a, map))),
        Expr::Qual(q, a) => Expr::Qual(q, Box::new(subst_sym_const_in_calls_expr(sa, *a, map))),
        Expr::Cond(c, a, b) => Expr::Cond(
            Box::new(subst_sym_const_in_calls_expr(sa, *c, map)),
            Box::new(subst_sym_const_in_calls_expr(sa, *a, map)),
            Box::new(subst_sym_const_in_calls_expr(sa, *b, map)),
        ),
        Expr::Assign(op, l, r) => Expr::Assign(
            op,
            Box::new(subst_sym_const_in_calls_expr(sa, *l, map)),
            Box::new(subst_sym_const_in_calls_expr(sa, *r, map)),
        ),
        Expr::IncDec { inc, pre, e } => Expr::IncDec {
            inc,
            pre,
            e: Box::new(subst_sym_const_in_calls_expr(sa, *e, map)),
        },
        Expr::Index(a, b) => Expr::Index(
            Box::new(subst_sym_const_in_calls_expr(sa, *a, map)),
            Box::new(subst_sym_const_in_calls_expr(sa, *b, map)),
        ),
        Expr::Field(a, n) => Expr::Field(Box::new(subst_sym_const_in_calls_expr(sa, *a, map)), n),
        Expr::PtrField(a, n) => {
            Expr::PtrField(Box::new(subst_sym_const_in_calls_expr(sa, *a, map)), n)
        }
        Expr::Comma(v) => Expr::Comma(
            v.into_iter()
                .map(|x| subst_sym_const_in_calls_expr(sa, x, map))
                .collect(),
        ),
        Expr::InitList(es) => Expr::InitList(
            es.into_iter()
                .map(|en| InitEntry {
                    designator: en.designator,
                    value: subst_sym_const_in_calls_expr(sa, en.value, map),
                })
                .collect(),
        ),
        Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
            sym,
            entries: entries
                .into_iter()
                .map(|en| InitEntry {
                    designator: en.designator,
                    value: subst_sym_const_in_calls_expr(sa, en.value, map),
                })
                .collect(),
        },
        Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
            stmts: stmts
                .into_iter()
                .map(|s| subst_sym_const_in_calls_stmt(sa, s, map))
                .collect(),
            value: Box::new(subst_sym_const_in_calls_expr(sa, *value, map)),
        },
        Expr::BuiltinConstP(a) => {
            Expr::BuiltinConstP(Box::new(subst_sym_const_in_calls_expr(sa, *a, map)))
        }
        other => other,
    }
}

fn subst_sym_const_in_calls_stmt(
    sa: &mut AstArena<Stmt>,
    s: Stmt,
    map: &HashMap<SymId, Expr>,
) -> Stmt {
    match s {
        Stmt::Decl(vars) => Stmt::Decl(
            vars.into_iter()
                .map(|mut vd| {
                    vd.init = vd.init.map(|i| subst_sym_const_in_calls_expr(sa, i, map));
                    vd
                })
                .collect(),
        ),
        Stmt::Expr(e) => Stmt::Expr(subst_sym_const_in_calls_expr(sa, e, map)),
        Stmt::Return(e) => Stmt::Return(e.map(|x| subst_sym_const_in_calls_expr(sa, x, map))),
        Stmt::If { cond, then, els } => Stmt::If {
            cond: subst_sym_const_in_calls_expr(sa, cond, map),
            then: {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(then), map);
                sa.alloc(__s)
            },
            els: els.map(|x| {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(x), map);
                sa.alloc(__s)
            }),
        },
        Stmt::While { cond, body } => Stmt::While {
            cond: subst_sym_const_in_calls_expr(sa, cond, map),
            body: {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        Stmt::DoWhile { body, cond } => Stmt::DoWhile {
            body: {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
            cond: subst_sym_const_in_calls_expr(sa, cond, map),
        },
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => Stmt::For {
            init: init.map(|i| {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(i), map);
                sa.alloc(__s)
            }),
            cond: cond.map(|c| subst_sym_const_in_calls_expr(sa, c, map)),
            step: step.map(|st| subst_sym_const_in_calls_expr(sa, st, map)),
            body: {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        Stmt::Switch { tag, cases } => Stmt::Switch {
            tag: subst_sym_const_in_calls_expr(sa, tag, map),
            cases: cases
                .into_iter()
                .map(|c| CaseDef {
                    exprs: c.exprs,
                    is_default: c.is_default,
                    body: subst_sym_const_in_calls_stmt(sa, c.body, map),
                })
                .collect(),
        },
        Stmt::Block(v) => Stmt::Block(
            v.into_iter()
                .map(|st| subst_sym_const_in_calls_stmt(sa, st, map))
                .collect(),
        ),
        Stmt::Seq(v) => Stmt::Seq(
            v.into_iter()
                .map(|st| subst_sym_const_in_calls_stmt(sa, st, map))
                .collect(),
        ),
        Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
            sp_save,
            stmts: stmts
                .into_iter()
                .map(|st| subst_sym_const_in_calls_stmt(sa, st, map))
                .collect(),
        },
        Stmt::Label { name, body } => Stmt::Label {
            name,
            body: {
                let __s = subst_sym_const_in_calls_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        other => other,
    }
}

fn subst_rvalue_consts_expr(sa: &mut AstArena<Stmt>, e: Expr, map: &HashMap<SymId, Expr>) -> Expr {
    match e {
        Expr::Ident(s) => map.get(&s).cloned().unwrap_or(Expr::Ident(s)),
        Expr::Call {
            callee,
            args,
            ret_buf,
        } => Expr::Call {
            callee: Box::new(subst_rvalue_consts_expr(sa, *callee, map)),
            args: args
                .into_iter()
                .map(|a| subst_rvalue_consts_expr(sa, a, map))
                .collect(),
            ret_buf,
        },
        Expr::BinOp(op, l, r) => Expr::BinOp(
            op,
            Box::new(subst_rvalue_consts_expr(sa, *l, map)),
            Box::new(subst_rvalue_consts_expr(sa, *r, map)),
        ),
        Expr::UnaryOp(UnOp::Addr, a) => match *a {
            Expr::Ident(s) => Expr::UnaryOp(UnOp::Addr, Box::new(Expr::Ident(s))),
            other => Expr::UnaryOp(
                UnOp::Addr,
                Box::new(subst_rvalue_consts_expr(sa, other, map)),
            ),
        },
        Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(subst_rvalue_consts_expr(sa, *a, map))),
        Expr::Cast(to, a) => Expr::Cast(to, Box::new(subst_rvalue_consts_expr(sa, *a, map))),
        Expr::Qual(q, a) => Expr::Qual(q, Box::new(subst_rvalue_consts_expr(sa, *a, map))),
        Expr::Cond(c, a, b) => Expr::Cond(
            Box::new(subst_rvalue_consts_expr(sa, *c, map)),
            Box::new(subst_rvalue_consts_expr(sa, *a, map)),
            Box::new(subst_rvalue_consts_expr(sa, *b, map)),
        ),
        Expr::Assign(op, l, r) => {
            let nl = match *l {
                Expr::Ident(s) => Expr::Ident(s),
                other => subst_rvalue_consts_expr(sa, other, map),
            };
            Expr::Assign(
                op,
                Box::new(nl),
                Box::new(subst_rvalue_consts_expr(sa, *r, map)),
            )
        }
        Expr::IncDec { inc, pre, e } => {
            let ne = match *e {
                Expr::Ident(s) => Expr::Ident(s),
                other => subst_rvalue_consts_expr(sa, other, map),
            };
            Expr::IncDec {
                inc,
                pre,
                e: Box::new(ne),
            }
        }
        Expr::Index(a, b) => Expr::Index(
            Box::new(subst_rvalue_consts_expr(sa, *a, map)),
            Box::new(subst_rvalue_consts_expr(sa, *b, map)),
        ),
        Expr::Field(a, n) => Expr::Field(Box::new(subst_rvalue_consts_expr(sa, *a, map)), n),
        Expr::PtrField(a, n) => Expr::PtrField(Box::new(subst_rvalue_consts_expr(sa, *a, map)), n),
        Expr::Comma(v) => Expr::Comma(
            v.into_iter()
                .map(|x| subst_rvalue_consts_expr(sa, x, map))
                .collect(),
        ),
        Expr::InitList(es) => Expr::InitList(
            es.into_iter()
                .map(|en| InitEntry {
                    designator: en.designator,
                    value: subst_rvalue_consts_expr(sa, en.value, map),
                })
                .collect(),
        ),
        Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
            sym,
            entries: entries
                .into_iter()
                .map(|en| InitEntry {
                    designator: en.designator,
                    value: subst_rvalue_consts_expr(sa, en.value, map),
                })
                .collect(),
        },
        Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
            stmts: stmts
                .into_iter()
                .map(|s| subst_rvalue_consts_stmt(sa, s, map))
                .collect(),
            value: Box::new(subst_rvalue_consts_expr(sa, *value, map)),
        },
        Expr::BuiltinConstP(a) => {
            Expr::BuiltinConstP(Box::new(subst_rvalue_consts_expr(sa, *a, map)))
        }
        other => other,
    }
}

fn subst_rvalue_consts_stmt(sa: &mut AstArena<Stmt>, s: Stmt, map: &HashMap<SymId, Expr>) -> Stmt {
    match s {
        Stmt::Decl(vars) => Stmt::Decl(
            vars.into_iter()
                .map(|mut vd| {
                    vd.init = vd.init.map(|i| subst_rvalue_consts_expr(sa, i, map));
                    vd
                })
                .collect(),
        ),
        Stmt::Expr(e) => Stmt::Expr(subst_rvalue_consts_expr(sa, e, map)),
        Stmt::Return(e) => Stmt::Return(e.map(|x| subst_rvalue_consts_expr(sa, x, map))),
        Stmt::If { cond, then, els } => Stmt::If {
            cond: subst_rvalue_consts_expr(sa, cond, map),
            then: {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(then), map);
                sa.alloc(__s)
            },
            els: els.map(|x| {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(x), map);
                sa.alloc(__s)
            }),
        },
        Stmt::While { cond, body } => Stmt::While {
            cond: subst_rvalue_consts_expr(sa, cond, map),
            body: {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        Stmt::DoWhile { body, cond } => Stmt::DoWhile {
            body: {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
            cond: subst_rvalue_consts_expr(sa, cond, map),
        },
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => Stmt::For {
            init: init.map(|i| {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(i), map);
                sa.alloc(__s)
            }),
            cond: cond.map(|c| subst_rvalue_consts_expr(sa, c, map)),
            step: step.map(|st| subst_rvalue_consts_expr(sa, st, map)),
            body: {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        Stmt::Switch { tag, cases } => Stmt::Switch {
            tag: subst_rvalue_consts_expr(sa, tag, map),
            cases: cases
                .into_iter()
                .map(|c| CaseDef {
                    exprs: c.exprs,
                    is_default: c.is_default,
                    body: subst_rvalue_consts_stmt(sa, c.body, map),
                })
                .collect(),
        },
        Stmt::Block(v) => Stmt::Block(
            v.into_iter()
                .map(|st| subst_rvalue_consts_stmt(sa, st, map))
                .collect(),
        ),
        Stmt::Seq(v) => Stmt::Seq(
            v.into_iter()
                .map(|st| subst_rvalue_consts_stmt(sa, st, map))
                .collect(),
        ),
        Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
            sp_save,
            stmts: stmts
                .into_iter()
                .map(|st| subst_rvalue_consts_stmt(sa, st, map))
                .collect(),
        },
        Stmt::Label { name, body } => Stmt::Label {
            name,
            body: {
                let __s = subst_rvalue_consts_stmt(sa, sa.get_cloned(body), map);
                sa.alloc(__s)
            },
        },
        Stmt::InlineAsmExt {
            template,
            outputs,
            inputs,
            clobbers,
            labels,
        } => Stmt::InlineAsmExt {
            template,
            outputs,
            inputs: inputs
                .into_iter()
                .map(|mut op| {
                    op.expr = Box::new(subst_rvalue_consts_expr(sa, *op.expr, map));
                    op
                })
                .collect(),
            clobbers,
            labels,
        },
        other => other,
    }
}

#[allow(clippy::only_used_in_recursion)]
fn stmt_ends_with_break_or_ret(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
    match s {
        Stmt::Break | Stmt::Return(_) | Stmt::Continue => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v
            .iter()
            .rev()
            .find(|x| !matches!(x, Stmt::Empty | Stmt::Loc { .. }))
            .is_some_and(|x| stmt_ends_with_break_or_ret(sa, x)),
        _ => false,
    }
}

fn expr_has_label(sa: &AstArena<Stmt>, e: &Expr) -> bool {
    fn stmt_has_non_inl_label(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
        match s {
            Stmt::Label { name, body } => {
                (!name.starts_with("__inl_ret_") && !name.contains("___inl_ret_"))
                    || stmt_has_non_inl_label(sa, sa.get(*body))
            }
            Stmt::CaseLabel(_) => true,
            Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::GotoExpr(e) => expr_has_label(sa, e),
            Stmt::Decl(vars) => vars
                .iter()
                .any(|vd| vd.init.as_ref().is_some_and(|x| expr_has_label(sa, x))),
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                v.iter().any(|x| stmt_has_non_inl_label(sa, x))
            }
            Stmt::If { cond, then, els } => {
                expr_has_label(sa, cond)
                    || stmt_has_non_inl_label(sa, sa.get(*then))
                    || els.is_some_and(|e| stmt_has_non_inl_label(sa, sa.get(e)))
            }
            Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                expr_has_label(sa, cond) || stmt_has_non_inl_label(sa, sa.get(*body))
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                init.is_some_and(|i| stmt_has_non_inl_label(sa, sa.get(i)))
                    || cond.as_ref().is_some_and(|x| expr_has_label(sa, x))
                    || step.as_ref().is_some_and(|x| expr_has_label(sa, x))
                    || stmt_has_non_inl_label(sa, sa.get(*body))
            }
            Stmt::Switch { tag, cases } => {
                expr_has_label(sa, tag) || cases.iter().any(|c| stmt_has_non_inl_label(sa, &c.body))
            }
            _ => false,
        }
    }
    match e {
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|x| stmt_has_non_inl_label(sa, x)) || expr_has_label(sa, value)
        }
        Expr::Cond(c, t, f) => {
            expr_has_label(sa, c) || expr_has_label(sa, t) || expr_has_label(sa, f)
        }
        Expr::BinOp(_, l, r) | Expr::Assign(_, l, r) | Expr::Index(l, r) => {
            expr_has_label(sa, l) || expr_has_label(sa, r)
        }
        Expr::UnaryOp(_, x)
        | Expr::Cast(_, x)
        | Expr::Qual(_, x)
        | Expr::Field(x, _)
        | Expr::PtrField(x, _) => expr_has_label(sa, x),
        Expr::IncDec { e, .. } => expr_has_label(sa, e),
        Expr::Call { callee, args, .. } => {
            expr_has_label(sa, callee) || args.iter().any(|x| expr_has_label(sa, x))
        }
        Expr::Comma(v) => v.iter().any(|x| expr_has_label(sa, x)),
        Expr::InitList(items) | Expr::CompoundLit { entries: items, .. } => {
            items.iter().any(|en| expr_has_label(sa, &en.value))
        }
        _ => false,
    }
}

fn stmt_has_label(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
    match s {
        Stmt::Label { .. } | Stmt::CaseLabel(_) => true,
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::GotoExpr(e) => expr_has_label(sa, e),
        Stmt::Decl(vars) => vars
            .iter()
            .any(|vd| vd.init.as_ref().is_some_and(|x| expr_has_label(sa, x))),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_has_label(sa, x))
        }
        Stmt::If { cond, then, els } => {
            expr_has_label(sa, cond)
                || stmt_has_label(sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_label(sa, sa.get(e)))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            expr_has_label(sa, cond) || stmt_has_label(sa, sa.get(*body))
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_has_label(sa, sa.get(i)))
                || cond.as_ref().is_some_and(|x| expr_has_label(sa, x))
                || step.as_ref().is_some_and(|x| expr_has_label(sa, x))
                || stmt_has_label(sa, sa.get(*body))
        }
        Stmt::Switch { tag, cases } => {
            expr_has_label(sa, tag) || cases.iter().any(|c| stmt_has_label(sa, &c.body))
        }
        _ => false,
    }
}

fn stmt_has_break_or_continue(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
    match s {
        Stmt::Break | Stmt::Continue => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_has_break_or_continue(sa, x))
        }
        Stmt::If { then, els, .. } => {
            stmt_has_break_or_continue(sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_break_or_continue(sa, sa.get(e)))
        }
        Stmt::Label { body, .. } => stmt_has_break_or_continue(sa, sa.get(*body)),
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
#[allow(clippy::only_used_in_recursion)]
fn unwrap_single_stmt<'a>(sa: &'a AstArena<Stmt>, s: &'a Stmt) -> &'a Stmt {
    match s {
        Stmt::Block(v) if v.len() == 1 => unwrap_single_stmt(sa, &v[0]),
        other => other,
    }
}

fn extract_inline_ret_chain(sa: &AstArena<Stmt>, stmts: &[Stmt]) -> Option<Expr> {
    let clean: Vec<&Stmt> = stmts
        .iter()
        .filter(|s| !matches!(s, Stmt::Empty | Stmt::Loc { .. }))
        .collect();
    if clean.is_empty() {
        return None;
    }
    match unwrap_single_stmt(sa, clean[0]) {
        Stmt::Return(Some(e)) if clean.len() == 1 => Some(e.clone()),
        Stmt::If {
            cond,
            then,
            els: Some(el),
        } if clean.len() == 1 => {
            if let (Stmt::Return(Some(te)), Stmt::Return(Some(ee))) = (
                unwrap_single_stmt(sa, sa.get(*then)),
                unwrap_single_stmt(sa, sa.get(*el)),
            ) {
                Some(Expr::Cond(
                    Box::new(cond.clone()),
                    Box::new(te.clone()),
                    Box::new(ee.clone()),
                ))
            } else {
                None
            }
        }
        Stmt::If {
            cond,
            then,
            els: None,
        } if clean.len() >= 2 => {
            if let Stmt::Return(Some(te)) = unwrap_single_stmt(sa, sa.get(*then)) {
                let tail: Vec<Stmt> = clean[1..].iter().map(|s| (*s).clone()).collect();
                let rest = extract_inline_ret_chain(sa, &tail)?;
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
fn extract_inline_body<'a>(sa: &AstArena<Stmt>, body: &'a [Stmt]) -> Option<(&'a [Stmt], Expr)> {
    extract_inline_body_for(sa, body, false)
}

fn extract_inline_body_for<'a>(
    sa: &AstArena<Stmt>,
    body: &'a [Stmt],
    is_void: bool,
) -> Option<(&'a [Stmt], Expr)> {
    let mut split = 0usize;
    while split < body.len()
        && matches!(body[split], Stmt::Decl(_) | Stmt::Empty | Stmt::Loc { .. })
    {
        split += 1;
    }
    if let Some(ret) = extract_inline_ret_chain(sa, &body[split..]) {
        return Some((&body[..split], ret));
    }
    if is_void
        && body[split..]
            .iter()
            .all(|s| matches!(s, Stmt::Empty | Stmt::Loc { .. } | Stmt::Return(None)))
    {
        return Some((&body[..split], Expr::Cast(TID_VOID, Box::new(Expr::Int(0)))));
    }
    None
}

fn expr_uses_sym(sa: &AstArena<Stmt>, e: &Expr, target: SymId) -> bool {
    match e {
        Expr::Ident(s) => *s == target,
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::IncDec { e: a, .. }
        | Expr::Field(a, _)
        | Expr::PtrField(a, _)
        | Expr::ComplexPart { e: a, .. }
        | Expr::VaStart { ap: a, .. }
        | Expr::VaArg(a, _)
        | Expr::VaEnd(a) => expr_uses_sym(sa, a, target),
        Expr::BinOp(_, a, b)
        | Expr::Assign(_, a, b)
        | Expr::Index(a, b)
        | Expr::VaCopy { dst: a, src: b, .. } => {
            expr_uses_sym(sa, a, target) || expr_uses_sym(sa, b, target)
        }
        Expr::Comma(v) => v.iter().any(|x| expr_uses_sym(sa, x, target)),
        Expr::Cond(c, a, b) => {
            expr_uses_sym(sa, c, target)
                || expr_uses_sym(sa, a, target)
                || expr_uses_sym(sa, b, target)
        }
        Expr::Call { callee, args, .. } => {
            expr_uses_sym(sa, callee, target) || args.iter().any(|a| expr_uses_sym(sa, a, target))
        }
        Expr::Sizeof { e: Some(a), .. } | Expr::BuiltinConstP(a) => expr_uses_sym(sa, a, target),
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            es.iter().any(|en| expr_uses_sym(sa, &en.value, target))
        }
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|s| stmt_uses_sym(sa, s, target)) || expr_uses_sym(sa, value, target)
        }
        _ => false,
    }
}

fn stmt_uses_sym(sa: &AstArena<Stmt>, s: &Stmt, target: SymId) -> bool {
    match s {
        Stmt::Decl(vars) => vars.iter().any(|v| {
            v.init
                .as_ref()
                .is_some_and(|e| expr_uses_sym(sa, e, target))
        }),
        Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => {
            expr_uses_sym(sa, e, target)
        }
        Stmt::If { cond, then, els } => {
            expr_uses_sym(sa, cond, target)
                || stmt_uses_sym(sa, sa.get(*then), target)
                || els.is_some_and(|e| stmt_uses_sym(sa, sa.get(e), target))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            expr_uses_sym(sa, cond, target) || stmt_uses_sym(sa, sa.get(*body), target)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.as_ref()
                .is_some_and(|x| stmt_uses_sym(sa, sa.get(*x), target))
                || cond.as_ref().is_some_and(|x| expr_uses_sym(sa, x, target))
                || step.as_ref().is_some_and(|x| expr_uses_sym(sa, x, target))
                || stmt_uses_sym(sa, sa.get(*body), target)
        }
        Stmt::Switch { tag, cases } => {
            expr_uses_sym(sa, tag, target)
                || cases.iter().any(|c| stmt_uses_sym(sa, &c.body, target))
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_uses_sym(sa, x, target))
        }
        Stmt::Label { body, .. } => stmt_uses_sym(sa, sa.get(*body), target),
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            outputs.iter().any(|o| expr_uses_sym(sa, &o.expr, target))
                || inputs.iter().any(|i| expr_uses_sym(sa, &i.expr, target))
        }
        _ => false,
    }
}

fn scan_stmt_inline(
    sa: &AstArena<Stmt>,
    s: &Stmt,
    self_sym: SymId,
    count: &mut usize,
    allow_stmt_expr: bool,
) -> bool {
    *count += 1;
    if *count > 16384 {
        return true;
    }
    match s {
        Stmt::Block(v) | Stmt::Seq(v) => v
            .iter()
            .any(|x| scan_stmt_inline(sa, x, self_sym, count, allow_stmt_expr)),
        Stmt::VlaScope { .. } | Stmt::Vla { .. } => true,
        Stmt::Decl(vars) => vars.iter().any(|v| {
            v.init
                .as_ref()
                .is_some_and(|e| scan_expr_inline(sa, e, self_sym, count, allow_stmt_expr))
        }),
        Stmt::Expr(e) => scan_expr_inline(sa, e, self_sym, count, allow_stmt_expr),
        Stmt::If { cond, then, els } => {
            scan_expr_inline(sa, cond, self_sym, count, allow_stmt_expr)
                || scan_stmt_inline(sa, sa.get(*then), self_sym, count, allow_stmt_expr)
                || els.is_some_and(|e| {
                    scan_stmt_inline(sa, sa.get(e), self_sym, count, allow_stmt_expr)
                })
        }
        Stmt::While { cond, body } => {
            scan_expr_inline(sa, cond, self_sym, count, allow_stmt_expr)
                || scan_stmt_inline(sa, sa.get(*body), self_sym, count, allow_stmt_expr)
        }
        Stmt::DoWhile { body, cond } => {
            scan_stmt_inline(sa, sa.get(*body), self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, cond, self_sym, count, allow_stmt_expr)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| scan_stmt_inline(sa, sa.get(i), self_sym, count, allow_stmt_expr))
                || cond
                    .as_ref()
                    .is_some_and(|c| scan_expr_inline(sa, c, self_sym, count, allow_stmt_expr))
                || step
                    .as_ref()
                    .is_some_and(|s| scan_expr_inline(sa, s, self_sym, count, allow_stmt_expr))
                || scan_stmt_inline(sa, sa.get(*body), self_sym, count, allow_stmt_expr)
        }
        Stmt::Switch { tag, cases } => {
            scan_expr_inline(sa, tag, self_sym, count, allow_stmt_expr)
                || cases.iter().any(|c| {
                    c.exprs
                        .iter()
                        .any(|e| scan_expr_inline(sa, e, self_sym, count, allow_stmt_expr))
                        || scan_stmt_inline(sa, &c.body, self_sym, count, allow_stmt_expr)
                })
        }
        Stmt::Return(e) => e
            .as_ref()
            .is_some_and(|x| scan_expr_inline(sa, x, self_sym, count, allow_stmt_expr)),
        Stmt::Label { body, .. } => {
            scan_stmt_inline(sa, sa.get(*body), self_sym, count, allow_stmt_expr)
        }
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            outputs
                .iter()
                .any(|o| scan_expr_inline(sa, &o.expr, self_sym, count, allow_stmt_expr))
                || inputs
                    .iter()
                    .any(|i| scan_expr_inline(sa, &i.expr, self_sym, count, allow_stmt_expr))
        }
        _ => false,
    }
}

fn scan_expr_inline(
    sa: &AstArena<Stmt>,
    e: &Expr,
    self_sym: SymId,
    count: &mut usize,
    allow_stmt_expr: bool,
) -> bool {
    *count += 1;
    if *count > 16384 {
        return true;
    }
    match e {
        Expr::CompoundLit { entries, .. } => {
            !allow_stmt_expr
                || entries
                    .iter()
                    .any(|en| scan_expr_inline(sa, &en.value, self_sym, count, allow_stmt_expr))
        }
        Expr::StmtExpr { stmts, value } => {
            !allow_stmt_expr
                || stmts
                    .iter()
                    .any(|s| scan_stmt_inline(sa, s, self_sym, count, allow_stmt_expr))
                || scan_expr_inline(sa, value, self_sym, count, allow_stmt_expr)
        }
        Expr::Call {
            callee,
            args,
            ret_buf,
        } => {
            if ret_buf.is_some() {
                return true;
            }
            if matches!(callee.as_ref(), Expr::Ident(s) if *s == self_sym) {
                return true;
            }
            scan_expr_inline(sa, callee, self_sym, count, allow_stmt_expr)
                || args
                    .iter()
                    .any(|a| scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr))
        }
        Expr::BinOp(_, a, b) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, b, self_sym, count, allow_stmt_expr)
        }
        Expr::UnaryOp(_, a) => scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr),
        Expr::Cast(_, a) | Expr::Qual(_, a) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
        }
        Expr::Cond(a, b, c) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, b, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, c, self_sym, count, allow_stmt_expr)
        }
        Expr::Assign(_, a, b) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, b, self_sym, count, allow_stmt_expr)
        }
        Expr::IncDec { e, .. } => scan_expr_inline(sa, e, self_sym, count, allow_stmt_expr),
        Expr::Index(a, b) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, b, self_sym, count, allow_stmt_expr)
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => {
            scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr)
        }
        Expr::Comma(v) => v
            .iter()
            .any(|x| scan_expr_inline(sa, x, self_sym, count, allow_stmt_expr)),
        Expr::InitList(es) => es
            .iter()
            .any(|en| scan_expr_inline(sa, &en.value, self_sym, count, allow_stmt_expr)),
        Expr::Sizeof { e, .. } => e
            .as_ref()
            .is_some_and(|x| scan_expr_inline(sa, x, self_sym, count, allow_stmt_expr)),
        Expr::BuiltinConstP(a) => scan_expr_inline(sa, a, self_sym, count, allow_stmt_expr),
        Expr::ComplexLit { re, im, .. } => {
            scan_expr_inline(sa, re, self_sym, count, allow_stmt_expr)
                || scan_expr_inline(sa, im, self_sym, count, allow_stmt_expr)
        }
        Expr::ComplexPart { e, .. } => scan_expr_inline(sa, e, self_sym, count, allow_stmt_expr),
        Expr::AtomicOp {
            ptr, val, expected, ..
        } => {
            scan_expr_inline(sa, ptr, self_sym, count, allow_stmt_expr)
                || val
                    .as_ref()
                    .is_some_and(|x| scan_expr_inline(sa, x, self_sym, count, allow_stmt_expr))
                || expected
                    .as_ref()
                    .is_some_and(|x| scan_expr_inline(sa, x, self_sym, count, allow_stmt_expr))
        }
        Expr::VaArg(ap, _) => scan_expr_inline(sa, ap, self_sym, count, allow_stmt_expr),
        _ => false,
    }
}

fn remap_labels_expr(sa: &mut AstArena<Stmt>, e: Expr, tag: usize) -> Expr {
    match e {
        Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
            stmts: stmts
                .into_iter()
                .map(|s| remap_labels_stmt(sa, s, tag))
                .collect(),
            value: Box::new(remap_labels_expr(sa, *value, tag)),
        },
        Expr::BinOp(op, a, b) => Expr::BinOp(
            op,
            Box::new(remap_labels_expr(sa, *a, tag)),
            Box::new(remap_labels_expr(sa, *b, tag)),
        ),
        Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(remap_labels_expr(sa, *a, tag))),
        Expr::Cast(to, a) => Expr::Cast(to, Box::new(remap_labels_expr(sa, *a, tag))),
        Expr::Qual(q, a) => Expr::Qual(q, Box::new(remap_labels_expr(sa, *a, tag))),
        Expr::Cond(a, b, c) => Expr::Cond(
            Box::new(remap_labels_expr(sa, *a, tag)),
            Box::new(remap_labels_expr(sa, *b, tag)),
            Box::new(remap_labels_expr(sa, *c, tag)),
        ),
        Expr::Assign(op, a, b) => Expr::Assign(
            op,
            Box::new(remap_labels_expr(sa, *a, tag)),
            Box::new(remap_labels_expr(sa, *b, tag)),
        ),
        Expr::IncDec { inc, pre, e } => Expr::IncDec {
            inc,
            pre,
            e: Box::new(remap_labels_expr(sa, *e, tag)),
        },
        Expr::Index(a, b) => Expr::Index(
            Box::new(remap_labels_expr(sa, *a, tag)),
            Box::new(remap_labels_expr(sa, *b, tag)),
        ),
        Expr::Field(a, n) => Expr::Field(Box::new(remap_labels_expr(sa, *a, tag)), n),
        Expr::PtrField(a, n) => Expr::PtrField(Box::new(remap_labels_expr(sa, *a, tag)), n),
        Expr::Comma(v) => Expr::Comma(
            v.into_iter()
                .map(|x| remap_labels_expr(sa, x, tag))
                .collect(),
        ),
        Expr::Call {
            callee,
            args,
            ret_buf,
        } => Expr::Call {
            callee: Box::new(remap_labels_expr(sa, *callee, tag)),
            args: args
                .into_iter()
                .map(|x| remap_labels_expr(sa, x, tag))
                .collect(),
            ret_buf,
        },
        Expr::LabelAddr { func, label } => Expr::LabelAddr {
            func,
            label: format!("__inl_g_{}_{}", tag, label),
        },
        Expr::InitList(es) => Expr::InitList(
            es.into_iter()
                .map(|mut en| {
                    en.value = remap_labels_expr(sa, en.value, tag);
                    en
                })
                .collect(),
        ),
        Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
            sym,
            entries: entries
                .into_iter()
                .map(|mut en| {
                    en.value = remap_labels_expr(sa, en.value, tag);
                    en
                })
                .collect(),
        },
        other => other,
    }
}

fn remap_labels_stmt(sa: &mut AstArena<Stmt>, s: Stmt, tag: usize) -> Stmt {
    match s {
        Stmt::Label { name, body } => Stmt::Label {
            name: format!("__inl_g_{}_{}", tag, name),
            body: {
                let __s = remap_labels_stmt(sa, sa.get_cloned(body), tag);
                sa.alloc(__s)
            },
        },
        Stmt::Goto { label } => Stmt::Goto {
            label: format!("__inl_g_{}_{}", tag, label),
        },
        Stmt::Expr(e) => Stmt::Expr(remap_labels_expr(sa, e, tag)),
        Stmt::Return(opt) => Stmt::Return(opt.map(|e| remap_labels_expr(sa, e, tag))),
        Stmt::Decl(vars) => Stmt::Decl(
            vars.into_iter()
                .map(|mut vd| {
                    vd.init = vd.init.map(|i| remap_labels_expr(sa, i, tag));
                    vd
                })
                .collect(),
        ),
        Stmt::Block(v) => Stmt::Block(
            v.into_iter()
                .map(|x| remap_labels_stmt(sa, x, tag))
                .collect(),
        ),
        Stmt::Seq(v) => Stmt::Seq(
            v.into_iter()
                .map(|x| remap_labels_stmt(sa, x, tag))
                .collect(),
        ),
        Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
            sp_save,
            stmts: stmts
                .into_iter()
                .map(|x| remap_labels_stmt(sa, x, tag))
                .collect(),
        },
        Stmt::If { cond, then, els } => Stmt::If {
            cond: remap_labels_expr(sa, cond, tag),
            then: {
                let __s = remap_labels_stmt(sa, sa.get_cloned(then), tag);
                sa.alloc(__s)
            },
            els: els.map(|e| {
                let __s = remap_labels_stmt(sa, sa.get_cloned(e), tag);
                sa.alloc(__s)
            }),
        },
        Stmt::While { cond, body } => Stmt::While {
            cond: remap_labels_expr(sa, cond, tag),
            body: {
                let __s = remap_labels_stmt(sa, sa.get_cloned(body), tag);
                sa.alloc(__s)
            },
        },
        Stmt::DoWhile { body, cond } => Stmt::DoWhile {
            body: {
                let __s = remap_labels_stmt(sa, sa.get_cloned(body), tag);
                sa.alloc(__s)
            },
            cond: remap_labels_expr(sa, cond, tag),
        },
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => Stmt::For {
            init: init.map(|i| {
                let __s = remap_labels_stmt(sa, sa.get_cloned(i), tag);
                sa.alloc(__s)
            }),
            cond: cond.map(|c| remap_labels_expr(sa, c, tag)),
            step: step.map(|st| remap_labels_expr(sa, st, tag)),
            body: {
                let __s = remap_labels_stmt(sa, sa.get_cloned(body), tag);
                sa.alloc(__s)
            },
        },
        Stmt::Switch { tag: t, cases } => Stmt::Switch {
            tag: remap_labels_expr(sa, t, tag),
            cases: cases
                .into_iter()
                .map(|c| CaseDef {
                    exprs: c.exprs,
                    is_default: c.is_default,
                    body: remap_labels_stmt(sa, c.body, tag),
                })
                .collect(),
        },
        Stmt::InlineAsmExt {
            mut template,
            outputs,
            inputs,
            clobbers,
            labels,
        } => {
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
                outputs: outputs
                    .into_iter()
                    .map(|mut o| {
                        *o.expr = remap_labels_expr(sa, *o.expr, tag);
                        o
                    })
                    .collect(),
                inputs: inputs
                    .into_iter()
                    .map(|mut i| {
                        *i.expr = remap_labels_expr(sa, *i.expr, tag);
                        i
                    })
                    .collect(),
                clobbers,
                labels: new_labels,
            }
        }
        other => other,
    }
}

impl Parser {
    fn stmt_exits_before_label(&self, s: &Stmt) -> bool {
        match s {
            Stmt::Block(stmts) | Stmt::Seq(stmts) | Stmt::VlaScope { stmts, .. } => {
                for st in stmts {
                    if self.stmt_always_exits(st) {
                        return true;
                    }
                    if stmt_has_label(&self.stmt_arena, st) {
                        return false;
                    }
                }
                false
            }
            _ => self.stmt_always_exits(s),
        }
    }

    fn stmt_slice_always_exits(&self, stmts: &[Stmt]) -> bool {
        for st in stmts.iter().rev() {
            if matches!(st, Stmt::Empty | Stmt::Loc { .. }) {
                continue;
            }
            if self.stmt_always_exits(st) {
                return true;
            }
            if !matches!(st, Stmt::Expr(Expr::StmtExpr { .. }))
                && stmt_has_label(&self.stmt_arena, st)
            {
                return false;
            }
        }
        false
    }

    fn stmt_always_exits(&self, s: &Stmt) -> bool {
        match s {
            Stmt::Return(_) | Stmt::Goto { .. } | Stmt::GotoExpr(_) => true,
            Stmt::Block(stmts) | Stmt::Seq(stmts) | Stmt::VlaScope { stmts, .. } => {
                self.stmt_slice_always_exits(stmts)
            }
            Stmt::If { cond, then, els } => {
                if self.const_eval_ice(cond) == Some(0) {
                    return els.is_some_and(|e| self.stmt_always_exits(self.stmt_ref(e)));
                }
                if self.expr_always_nonzero(cond) {
                    return self.stmt_always_exits(self.stmt_ref(*then));
                }
                els.is_some_and(|e| {
                    self.stmt_always_exits(self.stmt_ref(*then))
                        && self.stmt_always_exits(self.stmt_ref(e))
                })
            }
            Stmt::Label { body, .. } => self.stmt_always_exits(self.stmt_ref(*body)),
            Stmt::Expr(e) => self.expr_always_exits(e),
            Stmt::Switch { tag, cases } => {
                if cases.is_empty() {
                    return false;
                }
                if let Some(tv) = self.const_eval_ice(tag) {
                    if cases
                        .iter()
                        .all(|c| c.exprs.iter().all(|e| self.const_eval_ice(e).is_some()))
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
                        let Some(start) = matched.or(default_idx) else {
                            return false;
                        };
                        for c in &cases[start..] {
                            let body = &c.body;
                            let is_empty = match body {
                                Stmt::Empty | Stmt::Loc { .. } => true,
                                Stmt::Block(v) | Stmt::Seq(v) => v
                                    .iter()
                                    .all(|st| matches!(st, Stmt::Empty | Stmt::Loc { .. })),
                                _ => false,
                            };
                            if is_empty {
                                continue;
                            }
                            if self.stmt_contains_break(body) {
                                return false;
                            }
                            return self.stmt_always_exits(body);
                        }
                        return false;
                    }
                }
                let has_default = cases.iter().any(|c| c.is_default);
                if !has_default {
                    return false;
                }
                let mut i = cases.len();
                let mut next_exits = false;
                while i > 0 {
                    i -= 1;
                    let body = &cases[i].body;
                    let exits = if self.stmt_contains_break(body) {
                        false
                    } else {
                        self.stmt_always_exits(body) || next_exits
                    };
                    if !exits {
                        return false;
                    }
                    next_exits = exits;
                }
                next_exits
            }
            Stmt::For {
                cond: None, body, ..
            } => {
                self.stmt_always_exits(self.stmt_ref(*body))
                    || !self.stmt_contains_break(self.stmt_ref(*body))
            }
            Stmt::For {
                cond: Some(c),
                body,
                ..
            } => {
                if self.expr_always_nonzero(c) {
                    if self.stmt_always_exits(self.stmt_ref(*body))
                        || !self.stmt_contains_break(self.stmt_ref(*body))
                    {
                        return true;
                    }
                    // Handle `scoped_cond_guard`: `for (...; true; ({ goto _label; })) if (...) { _fail; _label: break; } else { ... return; }`
                    let mut inner_body = self.stmt_ref(*body);
                    while let Stmt::Block(v) | Stmt::Seq(v) = inner_body {
                        let mut real = v
                            .iter()
                            .filter(|st| !matches!(st, Stmt::Empty | Stmt::Loc { .. }));
                        if let (Some(first), None) = (real.next(), real.next()) {
                            inner_body = first;
                        } else {
                            break;
                        }
                    }
                    if let Stmt::If {
                        then,
                        els: Some(els),
                        ..
                    } = inner_body
                    {
                        if self.stmt_always_exits(self.stmt_ref(*els))
                            && !self.stmt_contains_break(self.stmt_ref(*els))
                            && self.stmt_exits_before_label(self.stmt_ref(*then))
                        {
                            return true;
                        }
                    }
                }
                false
            }
            Stmt::While { cond: c, body } => {
                self.expr_always_nonzero(c)
                    && (self.stmt_always_exits(self.stmt_ref(*body))
                        || !self.stmt_contains_break(self.stmt_ref(*body)))
            }
            Stmt::DoWhile { body, cond } => {
                (self.stmt_always_exits(self.stmt_ref(*body)) || self.expr_always_nonzero(cond))
                    && !self.stmt_contains_break(self.stmt_ref(*body))
            }
            _ => false,
        }
    }

    fn stmt_contains_break(&self, s: &Stmt) -> bool {
        match s {
            Stmt::Break => true,
            Stmt::Block(stmts) | Stmt::Seq(stmts) | Stmt::VlaScope { stmts, .. } => {
                for (i, st) in stmts.iter().enumerate() {
                    if self.stmt_contains_break(st) {
                        return true;
                    }
                    if self.stmt_always_exits(st)
                        && !stmts[i + 1..]
                            .iter()
                            .any(|x| stmt_has_label(&self.stmt_arena, x))
                    {
                        return false;
                    }
                }
                false
            }
            Stmt::If { then, els, .. } => {
                self.stmt_contains_break(self.stmt_ref(*then))
                    || els
                        .map(|id| self.stmt_ref(id))
                        .is_some_and(|e| self.stmt_contains_break(e))
            }
            Stmt::Label { body, .. } => self.stmt_contains_break(self.stmt_ref(*body)),
            _ => false,
        }
    }

    fn expr_always_exits(&self, e: &Expr) -> bool {
        match e {
            Expr::Call { callee, .. } => {
                if let Expr::Ident(sid) = callee.as_ref() {
                    let sym = &self.syms[*sid];
                    return sym.is_noreturn
                        || matches!(
                            sym.name.as_str(),
                            "__builtin_unreachable" | "__crusty_unreachable" | "__crusty_trap"
                        );
                }
                false
            }
            Expr::StmtExpr { stmts, value } => {
                self.stmt_slice_always_exits(stmts) || self.expr_always_exits(value)
            }
            Expr::Cast(_, inner) => self.expr_always_exits(inner),
            Expr::Comma(es) => es.iter().any(|x| self.expr_always_exits(x)),
            _ => false,
        }
    }

    pub(super) fn record_pre_opt_used_syms(&mut self) {
        for f in &self.funcs {
            for st in &f.body {
                collect_used_syms_stmt(&self.stmt_arena, st, &mut self.pre_opt_used_syms);
            }
        }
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
            if !fs.defined || f.body.is_empty() {
                continue;
            }
            if opts.return_type
                && !matches!(self.ty(f.ret), Type::Void)
                && !fs.is_noreturn
                && f.name != "main"
            {
                let ends_ret = self.stmt_slice_always_exits(&f.body);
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
                    collect_used_syms_stmt(&self.stmt_arena, st, &mut used);
                }
                if opts.unused_param {
                    for &p in &f.params {
                        let ps = &self.syms[p];
                        if !ps.name.is_empty()
                            && !ps.is_unused
                            && !used.contains(&p)
                            && !self.pre_opt_used_syms.contains(&p)
                        {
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
                        collect_local_decls_stmt(&self.stmt_arena, st, &mut locals);
                    }
                    for (sym, line) in locals {
                        let ls = &self.syms[sym];
                        if !ls.name.is_empty()
                            && !ls.is_global
                            && !ls.is_unused
                            && !used.contains(&sym)
                            && !self.pre_opt_used_syms.contains(&sym)
                        {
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

    pub(super) fn check_uninit_stmt(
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
                collect_mutated_syms_stmt(&self.stmt_arena, self.stmt_ref(*then), &mut mutated);
                if let Some(el) = els {
                    collect_mutated_syms_stmt(&self.stmt_arena, self.stmt_ref(*el), &mut mutated);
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
                collect_mutated_syms_stmt(&self.stmt_arena, s, &mut mutated);
                for m in &mutated {
                    uninit.remove(m);
                }
            }
            Stmt::InlineAsmExt {
                outputs, inputs, ..
            } => {
                for i in inputs {
                    self.check_uninit_expr(&i.expr, uninit, *loc, out);
                }
                let mut mutated = HashSet::new();
                for o in outputs {
                    if let Expr::Ident(sym) = o.expr.as_ref() {
                        mutated.insert(*sym);
                    }
                    collect_mutated_syms_expr(&self.stmt_arena, &o.expr, &mut mutated);
                }
                for m in &mutated {
                    uninit.remove(m);
                }
            }
            _ => {}
        }
    }

    pub(super) fn check_uninit_expr(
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
            Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                for en in es {
                    self.check_uninit_expr(&en.value, uninit, loc, out);
                }
            }
            Expr::StmtExpr { stmts, value } => {
                let mut cur_loc = loc;
                for st in stmts {
                    self.check_uninit_stmt(st, uninit, &mut cur_loc, out);
                }
                self.check_uninit_expr(value, uninit, cur_loc, out);
            }
            _ => {}
        }
    }

    pub(super) fn check_expr_warnings_stmt(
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
                self.check_expr_warnings_stmt(self.stmt_ref(*then), fn_ret, opts, loc, out);
                if let Some(el) = els {
                    self.check_expr_warnings_stmt(self.stmt_ref(*el), fn_ret, opts, loc, out);
                }
            }
            Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                self.check_expr_warnings_expr(cond, opts, *loc, out);
                self.check_expr_warnings_stmt(self.stmt_ref(*body), fn_ret, opts, loc, out);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.check_expr_warnings_stmt(self.stmt_ref(*i), fn_ret, opts, loc, out);
                }
                if let Some(c) = cond {
                    self.check_expr_warnings_expr(c, opts, *loc, out);
                }
                if let Some(st) = step {
                    self.check_expr_warnings_expr(st, opts, *loc, out);
                }
                self.check_expr_warnings_stmt(self.stmt_ref(*body), fn_ret, opts, loc, out);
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
            Stmt::Label { body, .. } => {
                self.check_expr_warnings_stmt(self.stmt_ref(*body), fn_ret, opts, loc, out)
            }
            _ => {}
        }
    }

    pub(super) fn check_expr_warnings_expr(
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

    pub(super) fn ty_spelling(ty: &Type) -> String {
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

    pub(super) fn check_narrowing(
        &self,
        dst: &Type,
        rhs: &Expr,
        loc: (u32, u32),
        out: &mut Vec<String>,
    ) {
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

    pub(super) fn check_format_args(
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
            while i < fmt_bytes.len()
                && matches!(fmt_bytes[i], b'h' | b'l' | b'j' | b'z' | b't' | b'L')
            {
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
                self.file_name,
                loc.0,
                loc.1,
                fname,
                specs.len(),
                vargs.len()
            ));
        } else if vargs.len() > specs.len() {
            out.push(format!(
                "{}:{}:{}: too many arguments for format '{}' (expected {}, got {}) [-Wformat]",
                self.file_name,
                loc.0,
                loc.1,
                fname,
                specs.len(),
                vargs.len()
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
                            self.file_name,
                            loc.0,
                            loc.1,
                            Self::ty_spelling(&aty)
                        ));
                    }
                }
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'c' => {
                    if !is_int_ty(&aty) {
                        out.push(format!(
                            "{}:{}:{}: format '%{}' expects integer argument, got '{}' [-Wformat]",
                            self.file_name,
                            loc.0,
                            loc.1,
                            *sp as char,
                            Self::ty_spelling(&aty)
                        ));
                    }
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A'
                    if !matches!(aty, Type::F32 | Type::F64 | Type::F80) =>
                {
                    out.push(format!(
                            "{}:{}:{}: format '%{}' expects floating-point argument, got '{}' [-Wformat]",
                            self.file_name, loc.0, loc.1, *sp as char, Self::ty_spelling(&aty)
                        ));
                }
                _ => {}
            }
        }
    }

    // ---------- constant folding / algebraic simplification ----------
    pub(super) fn fold_program(&mut self) {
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
                folded = {
                    let __v: Vec<_> = folded
                        .into_iter()
                        .map(|s| subst_rvalue_consts_stmt(&mut self.stmt_arena, s, &map))
                        .collect();
                    self.fold_stmt_list(__v)
                };
            }
            self.funcs[i].body = folded;
        }
    }

    pub(super) fn collect_invariant_local_consts(&self, body: &[Stmt]) -> HashMap<SymId, Expr> {
        let mut init_vals: HashMap<SymId, i64> = HashMap::new();
        let mut init_ptrs: HashMap<SymId, Expr> = HashMap::new();
        let mut bad: HashSet<SymId> = HashSet::new();
        fn is_const_lvalue(p: &Parser, e: &Expr) -> bool {
            match e {
                Expr::Ident(g) => {
                    let s = &p.syms[*g];
                    s.is_global || s.is_func
                }
                Expr::Field(base, _) => is_const_lvalue(p, base),
                Expr::PtrField(base, _) => is_const_addr_expr(p, base),
                Expr::Index(arr, idx) => {
                    p.const_eval_ice(idx).is_some()
                        && (is_const_lvalue(p, arr) || is_const_addr_expr(p, arr))
                }
                Expr::UnaryOp(UnOp::Deref, inner) => is_const_addr_expr(p, inner),
                Expr::Qual(_, inner) | Expr::Cast(_, inner) => is_const_lvalue(p, inner),
                _ => false,
            }
        }
        fn is_const_addr_expr(p: &Parser, mut e: &Expr) -> bool {
            loop {
                match e {
                    Expr::Cast(_, inner) | Expr::Qual(_, inner) => e = inner,
                    Expr::UnaryOp(UnOp::Addr, inner) => return is_const_lvalue(p, inner),
                    Expr::BinOp(BinOp::Add | BinOp::Sub, l, r) => {
                        return is_const_addr_expr(p, l) && p.const_eval_ice(r).is_some();
                    }
                    Expr::Ident(g) => {
                        let s = &p.syms[*g];
                        return (s.is_global || s.is_func)
                            && matches!(p.ty(s.ty), Type::Array(..) | Type::Func { .. });
                    }
                    _ => return false,
                }
            }
        }
        fn scan_decl_stmt(
            p: &Parser,
            s: &Stmt,
            init_vals: &mut HashMap<SymId, i64>,
            init_ptrs: &mut HashMap<SymId, Expr>,
            bad: &mut HashSet<SymId>,
        ) {
            match s {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        let ty = p.sym_ty(vd.sym);
                        if p.syms[vd.sym].is_global || p.syms[vd.sym].qnode.quals.is_volatile {
                            bad.insert(vd.sym);
                            continue;
                        }
                        if is_int_ty(ty) {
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
                        } else if matches!(ty, Type::Ptr(_)) {
                            if let Some(ref init) = vd.init {
                                if is_const_addr_expr(p, init) {
                                    if init_ptrs.insert(vd.sym, init.clone()).is_some() {
                                        bad.insert(vd.sym);
                                    }
                                } else {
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
                    for x in v {
                        scan_decl_stmt(p, x, init_vals, init_ptrs, bad);
                    }
                }
                Stmt::If { then, els, .. } => {
                    scan_decl_stmt(p, p.stmt_ref(*then), init_vals, init_ptrs, bad);
                    if let Some(e) = els {
                        scan_decl_stmt(p, p.stmt_ref(*e), init_vals, init_ptrs, bad);
                    }
                }
                Stmt::While { body, .. }
                | Stmt::DoWhile { body, .. }
                | Stmt::Label { body, .. } => {
                    scan_decl_stmt(p, p.stmt_ref(*body), init_vals, init_ptrs, bad);
                }
                Stmt::For { init, body, .. } => {
                    if let Some(i) = init {
                        scan_decl_stmt(p, p.stmt_ref(*i), init_vals, init_ptrs, bad);
                    }
                    scan_decl_stmt(p, p.stmt_ref(*body), init_vals, init_ptrs, bad);
                }
                Stmt::Switch { cases, .. } => {
                    for c in cases {
                        scan_decl_stmt(p, &c.body, init_vals, init_ptrs, bad);
                    }
                }
                _ => {}
            }
        }
        fn check_expr(
            p: &Parser,
            e: &Expr,
            init_vals: &HashMap<SymId, i64>,
            bad: &mut HashSet<SymId>,
        ) {
            match e {
                Expr::Assign(op, l, r) => {
                    if let Expr::Ident(sym) = l.as_ref() {
                        let same_init = init_vals
                            .get(sym)
                            .copied()
                            .is_some_and(|v| p.const_eval_ice(r) == Some(v));
                        if *op != AssignOp::Set || !same_init {
                            bad.insert(*sym);
                        }
                    } else {
                        check_expr(p, l, init_vals, bad);
                    }
                    check_expr(p, r, init_vals, bad);
                }
                Expr::IncDec { e, .. } => {
                    if let Expr::Ident(sym) = e.as_ref() {
                        bad.insert(*sym);
                    }
                    check_expr(p, e, init_vals, bad);
                }
                Expr::UnaryOp(UnOp::Addr, inner) => {
                    if let Expr::Ident(sym) = inner.as_ref() {
                        bad.insert(*sym);
                    }
                    check_expr(p, inner, init_vals, bad);
                }
                Expr::UnaryOp(_, a)
                | Expr::Cast(_, a)
                | Expr::Qual(_, a)
                | Expr::Field(a, _)
                | Expr::PtrField(a, _)
                | Expr::ComplexPart { e: a, .. } => {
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
                    for a in args {
                        check_expr(p, a, init_vals, bad);
                    }
                }
                Expr::Comma(v) => {
                    for x in v {
                        check_expr(p, x, init_vals, bad);
                    }
                }
                Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                    for en in es {
                        check_expr(p, &en.value, init_vals, bad);
                    }
                }
                Expr::StmtExpr { stmts, value } => {
                    for s in stmts {
                        check_stmt(p, s, init_vals, bad);
                    }
                    check_expr(p, value, init_vals, bad);
                }
                _ => {}
            }
        }
        fn check_stmt(
            p: &Parser,
            s: &Stmt,
            init_vals: &HashMap<SymId, i64>,
            bad: &mut HashSet<SymId>,
        ) {
            match s {
                Stmt::Decl(vars) => {
                    for vd in vars {
                        if let Some(ref i) = vd.init {
                            check_expr(p, i, init_vals, bad);
                        }
                    }
                }
                Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::CaseLabel(Some(e)) => {
                    check_expr(p, e, init_vals, bad)
                }
                Stmt::If { cond, then, els } => {
                    check_expr(p, cond, init_vals, bad);
                    check_stmt(p, p.stmt_ref(*then), init_vals, bad);
                    if let Some(e) = els {
                        check_stmt(p, p.stmt_ref(*e), init_vals, bad);
                    }
                }
                Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                    check_expr(p, cond, init_vals, bad);
                    check_stmt(p, p.stmt_ref(*body), init_vals, bad);
                }
                Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    if let Some(i) = init {
                        check_stmt(p, p.stmt_ref(*i), init_vals, bad);
                    }
                    if let Some(c) = cond {
                        check_expr(p, c, init_vals, bad);
                    }
                    if let Some(st) = step {
                        check_expr(p, st, init_vals, bad);
                    }
                    check_stmt(p, p.stmt_ref(*body), init_vals, bad);
                }
                Stmt::Switch { tag, cases } => {
                    check_expr(p, tag, init_vals, bad);
                    for c in cases {
                        check_stmt(p, &c.body, init_vals, bad);
                    }
                }
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    for x in v {
                        check_stmt(p, x, init_vals, bad);
                    }
                }
                Stmt::Label { body, .. } => check_stmt(p, p.stmt_ref(*body), init_vals, bad),
                Stmt::InlineAsmExt {
                    outputs, inputs, ..
                } => {
                    for o in outputs {
                        if let Expr::Ident(sym) = o.expr.as_ref() {
                            bad.insert(*sym);
                        }
                        check_expr(p, &o.expr, init_vals, bad);
                    }
                    for i in inputs {
                        check_expr(p, &i.expr, init_vals, bad);
                    }
                }
                _ => {}
            }
        }
        for s in body {
            scan_decl_stmt(self, s, &mut init_vals, &mut init_ptrs, &mut bad);
        }
        for s in body {
            check_stmt(self, s, &init_vals, &mut bad);
        }
        let mut out = HashMap::new();
        for (sym, v) in init_vals {
            if !bad.contains(&sym) {
                let ty = self.syms[sym].ty;
                out.insert(sym, Expr::Cast(ty, Box::new(Expr::Int(v))));
            }
        }
        for (sym, e) in init_ptrs {
            if !bad.contains(&sym) {
                out.insert(sym, e);
            }
        }
        out
    }

    pub(super) fn expr_u64_bounds_with(
        &self,
        e: &Expr,
        bounds: &HashMap<SymId, (u64, u64)>,
    ) -> Option<(u64, u64)> {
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
                    Type::Bool => Some((
                        if hi == 0 {
                            0
                        } else if lo > 0 {
                            1
                        } else {
                            0
                        },
                        if hi == 0 { 0 } else { 1 },
                    )),
                    Type::U8 => {
                        if hi <= u8::MAX as u64 {
                            Some((lo, hi))
                        } else {
                            Some((0, u8::MAX as u64))
                        }
                    }
                    Type::U16 => {
                        if hi <= u16::MAX as u64 {
                            Some((lo, hi))
                        } else {
                            Some((0, u16::MAX as u64))
                        }
                    }
                    Type::U32 => {
                        if hi <= u32::MAX as u64 {
                            Some((lo, hi))
                        } else {
                            Some((0, u32::MAX as u64))
                        }
                    }
                    Type::U64 => Some((lo, hi)),
                    Type::I8 | Type::I16 | Type::I32 | Type::I64 => {
                        let max_pos = match rto {
                            Type::I8 => i8::MAX as u64,
                            Type::I16 => i16::MAX as u64,
                            Type::I32 => i32::MAX as u64,
                            _ => i64::MAX as u64,
                        };
                        if hi <= max_pos {
                            Some((lo, hi))
                        } else {
                            None
                        }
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
                let mask = |v: u64| {
                    if v == 0 {
                        0
                    } else {
                        u64::MAX >> v.leading_zeros()
                    }
                };
                Some((la | lb, mask(ha) | mask(hb)))
            }
            Expr::BinOp(BinOp::Add, a, b) => {
                let (la, ha) = self.expr_u64_bounds_with(a, bounds)?;
                let (lb, hb) = self.expr_u64_bounds_with(b, bounds)?;
                Some((la.checked_add(lb)?, ha.checked_add(hb)?))
            }
            Expr::BinOp(BinOp::Sub, a, b) => {
                let (la, ha) = self.expr_u64_bounds_with(a, bounds)?;
                let (lb, hb) = self.expr_u64_bounds_with(b, bounds)?;
                if la >= hb {
                    Some((la - hb, ha - lb))
                } else {
                    None
                }
            }
            Expr::BinOp(BinOp::BitAnd, a, b) => {
                let mask = |v: u64| {
                    if v == 0 {
                        0
                    } else {
                        u64::MAX >> v.leading_zeros()
                    }
                };
                if let (Some((_la, ha)), Some(cb)) =
                    (self.expr_u64_bounds_with(a, bounds), self.const_eval_ice(b))
                {
                    if (mask(ha) & (cb as u64)) == 0 {
                        return Some((0, 0));
                    }
                }
                if let (Some(ca), Some((_lb, hb))) =
                    (self.const_eval_ice(a), self.expr_u64_bounds_with(b, bounds))
                {
                    if ((ca as u64) & mask(hb)) == 0 {
                        return Some((0, 0));
                    }
                }
                if let Some((_la, ha)) = self.expr_u64_bounds_with(a, bounds) {
                    if let Some((_lb, hb)) = self.expr_u64_bounds_with(b, bounds) {
                        if (mask(ha) & mask(hb)) == 0 {
                            return Some((0, 0));
                        }
                        return Some((0, ha.min(hb)));
                    }
                    return Some((0, ha));
                }
                if let Some((_, hb)) = self.expr_u64_bounds_with(b, bounds) {
                    return Some((0, hb));
                }
                None
            }
            _ => match self.resolve_ty(&self.expr_type(e)) {
                Type::Bool => Some((0, 1)),
                Type::U8 => Some((0, u8::MAX as u64)),
                Type::U16 => Some((0, u16::MAX as u64)),
                Type::U32 => Some((0, u32::MAX as u64)),
                _ => None,
            },
        }
    }

    pub(super) fn fold_bounds_expr(
        &mut self,
        e: Expr,
        bounds: &HashMap<SymId, (u64, u64)>,
    ) -> Expr {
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
            Expr::Assign(op, l, r) => Expr::Assign(
                op,
                Box::new(*l),
                Box::new(self.fold_bounds_expr(*r, bounds)),
            ),
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => Expr::Call {
                callee,
                args: args
                    .into_iter()
                    .map(|a| self.fold_bounds_expr(a, bounds))
                    .collect(),
                ret_buf,
            },
            Expr::StmtExpr { stmts, value } => {
                let mut local_bounds = bounds.clone();
                let mut new_stmts = Vec::with_capacity(stmts.len());
                for mut s in stmts {
                    let top_label = matches!(s, Stmt::Label { .. } | Stmt::CaseLabel(_));
                    if top_label {
                        local_bounds = bounds.clone();
                    }
                    let mut mutated = HashSet::new();
                    collect_mutated_syms_stmt(&self.stmt_arena, &s, &mut mutated);
                    s = self.fold_bounds_stmt(s, &local_bounds);
                    if !top_label {
                        for m in &mutated {
                            local_bounds.remove(m);
                        }
                        if let Stmt::Decl(vars) = &s {
                            for vd in vars {
                                if !self.syms[vd.sym].is_global && !self.syms[vd.sym].is_volatile()
                                {
                                    if let Some(init) = &vd.init {
                                        if let Some(b) =
                                            self.expr_u64_bounds_with(init, &local_bounds)
                                        {
                                            local_bounds.insert(vd.sym, b);
                                        }
                                    }
                                }
                            }
                        } else if let Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) = &s {
                            if let Expr::Ident(sym) = lhs.as_ref() {
                                if !self.syms[*sym].is_global && !self.syms[*sym].is_volatile() {
                                    if let Some(b) = self.expr_u64_bounds_with(rhs, &local_bounds) {
                                        local_bounds.insert(*sym, b);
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
            Expr::BuiltinConstP(a) => {
                let inner = self.fold_bounds_expr(*a, bounds);
                if self.const_eval_ice(&inner).is_some() {
                    Expr::Int(1)
                } else {
                    Expr::BuiltinConstP(Box::new(inner))
                }
            }
            other => other,
        };
        if let Expr::BinOp(BinOp::BitAnd, ..) = &e {
            let ty = self.resolve_ty(&self.expr_type(&e));
            if is_int_ty(&ty) && self.expr_no_side_effect(&e) {
                if let Some((0, 0)) = self.expr_u64_bounds_with(&e, bounds) {
                    if let Some(c) = self.make_int_const(0, &ty) {
                        return c;
                    }
                }
            }
        }
        if let Expr::BinOp(op, ref l, ref r) = e {
            if matches!(
                op,
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
            ) {
                let lty = self.resolve_ty(&self.expr_type(l));
                let rty = self.resolve_ty(&self.expr_type(r));
                fn expr_bounds_pure(p: &Parser, e: &Expr) -> bool {
                    if p.expr_no_side_effect(e) {
                        return true;
                    }
                    match e {
                        Expr::BinOp(_, a, b) => expr_bounds_pure(p, a) && expr_bounds_pure(p, b),
                        Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) => {
                            expr_bounds_pure(p, a)
                        }
                        Expr::Cond(c, a, b) => {
                            fn cond_safe(p: &Parser, e: &Expr) -> bool {
                                match e {
                                    Expr::StmtExpr { stmts, value } => {
                                        stmts.iter().all(|s| match s {
                                            Stmt::Empty
                                            | Stmt::Loc { .. }
                                            | Stmt::Label { .. }
                                            | Stmt::Goto { .. } => true,
                                            Stmt::InlineAsmExt {
                                                outputs, clobbers, ..
                                            } => {
                                                outputs.is_empty()
                                                    && !clobbers.iter().any(|cl| cl == "memory")
                                            }
                                            Stmt::Decl(vars) => {
                                                vars.iter().all(|vd| !p.syms[vd.sym].is_global)
                                            }
                                            Stmt::Expr(ex) => cond_safe(p, ex),
                                            Stmt::If { cond, then, els } => {
                                                cond_safe(p, cond)
                                                    && matches!(
                                                        p.stmt_ref(*then),
                                                        Stmt::Block(_)
                                                            | Stmt::Seq(_)
                                                            | Stmt::Expr(_)
                                                            | Stmt::Goto { .. }
                                                    )
                                                    && els.is_none()
                                            }
                                            _ => false,
                                        }) && cond_safe(p, value)
                                    }
                                    Expr::BinOp(_, x, y) => cond_safe(p, x) && cond_safe(p, y),
                                    Expr::UnaryOp(UnOp::Deref, _) => false,
                                    Expr::UnaryOp(_, x) | Expr::Cast(_, x) | Expr::Qual(_, x) => {
                                        cond_safe(p, x)
                                    }
                                    Expr::Cond(cc, ca, cb) => {
                                        cond_safe(p, cc) && cond_safe(p, ca) && cond_safe(p, cb)
                                    }
                                    Expr::BuiltinConstP(_) => true,
                                    _ => p.expr_no_side_effect(e),
                                }
                            }
                            cond_safe(p, c) && expr_bounds_pure(p, a) && expr_bounds_pure(p, b)
                        }
                        _ => false,
                    }
                }
                if is_int_ty(&lty)
                    && is_int_ty(&rty)
                    && expr_bounds_pure(self, l)
                    && expr_bounds_pure(self, r)
                {
                    if let (Some((la, ha)), Some((lb, hb))) = (
                        self.expr_u64_bounds_with(l, bounds),
                        self.expr_u64_bounds_with(r, bounds),
                    ) {
                        let res = match op {
                            BinOp::Lt => {
                                if ha < lb {
                                    Some(1)
                                } else if la >= hb {
                                    Some(0)
                                } else {
                                    None
                                }
                            }
                            BinOp::Le => {
                                if ha <= lb {
                                    Some(1)
                                } else if la > hb {
                                    Some(0)
                                } else {
                                    None
                                }
                            }
                            BinOp::Gt => {
                                if la > hb {
                                    Some(1)
                                } else if ha <= lb {
                                    Some(0)
                                } else {
                                    None
                                }
                            }
                            BinOp::Ge => {
                                if la >= hb {
                                    Some(1)
                                } else if ha < lb {
                                    Some(0)
                                } else {
                                    None
                                }
                            }
                            BinOp::Eq => {
                                if ha < lb || hb < la {
                                    Some(0)
                                } else if la == ha && lb == hb && la == lb {
                                    Some(1)
                                } else {
                                    None
                                }
                            }
                            BinOp::Ne => {
                                if ha < lb || hb < la {
                                    Some(1)
                                } else if la == ha && lb == hb && la == lb {
                                    Some(0)
                                } else {
                                    None
                                }
                            }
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

    pub(super) fn fold_bounds_stmt(
        &mut self,
        s: Stmt,
        bounds: &HashMap<SymId, (u64, u64)>,
    ) -> Stmt {
        match s {
            Stmt::Expr(e) => Stmt::Expr(self.fold_bounds_expr(e, bounds)),
            Stmt::Return(Some(e)) => Stmt::Return(Some(self.fold_bounds_expr(e, bounds))),
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.fold_bounds_expr(cond, bounds),
                then: {
                    let __s = self.fold_bounds_stmt(self.stmt_ref(then).clone(), bounds);
                    self.alloc_stmt(__s)
                },
                els: els.map(|e| {
                    let __s = self.fold_bounds_stmt(self.stmt_ref(e).clone(), bounds);
                    self.alloc_stmt(__s)
                }),
            },
            Stmt::Block(v) => {
                let mut local_bounds = bounds.clone();
                let mut out = Vec::with_capacity(v.len());
                for mut s in v {
                    let top_label = matches!(s, Stmt::Label { .. } | Stmt::CaseLabel(_));
                    if top_label {
                        local_bounds = bounds.clone();
                    }
                    let mut mutated = HashSet::new();
                    collect_mutated_syms_stmt(&self.stmt_arena, &s, &mut mutated);
                    s = self.fold_bounds_stmt(s, &local_bounds);
                    if !top_label {
                        let prev_bitor =
                            if let Stmt::Expr(Expr::Assign(AssignOp::BitOr, lhs, _)) = &s {
                                if let Expr::Ident(sym) = lhs.as_ref() {
                                    local_bounds.get(sym).copied()
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                        for m in &mutated {
                            local_bounds.remove(m);
                        }
                        match &s {
                            Stmt::Decl(vars) => {
                                for vd in vars {
                                    if !self.syms[vd.sym].is_global
                                        && !self.syms[vd.sym].is_volatile()
                                    {
                                        if let Some(init) = &vd.init {
                                            if let Some(b) =
                                                self.expr_u64_bounds_with(init, &local_bounds)
                                            {
                                                local_bounds.insert(vd.sym, b);
                                            }
                                        }
                                    }
                                }
                            }
                            Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) => {
                                if let Expr::Ident(sym) = lhs.as_ref() {
                                    if !self.syms[*sym].is_global && !self.syms[*sym].is_volatile()
                                    {
                                        if let Some(b) =
                                            self.expr_u64_bounds_with(rhs, &local_bounds)
                                        {
                                            local_bounds.insert(*sym, b);
                                        }
                                    }
                                }
                            }
                            Stmt::Expr(Expr::Assign(AssignOp::BitOr, lhs, rhs)) => {
                                if let Expr::Ident(sym) = lhs.as_ref() {
                                    if !self.syms[*sym].is_global && !self.syms[*sym].is_volatile()
                                    {
                                        if let (Some((lo1, hi1)), Some((_, hi2))) = (
                                            prev_bitor,
                                            self.expr_u64_bounds_with(rhs, &local_bounds),
                                        ) {
                                            let mask = |v: u64| {
                                                if v == 0 {
                                                    0
                                                } else {
                                                    u64::MAX >> v.leading_zeros()
                                                }
                                            };
                                            local_bounds.insert(*sym, (lo1, mask(hi1) | mask(hi2)));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    out.push(s);
                }
                Stmt::Block(out)
            }
            Stmt::Seq(v) => Stmt::Seq(
                v.into_iter()
                    .map(|x| self.fold_bounds_stmt(x, bounds))
                    .collect(),
            ),
            Stmt::Decl(vars) => Stmt::Decl(
                vars.into_iter()
                    .map(|mut vd| {
                        vd.init = vd.init.map(|e| self.fold_bounds_expr(e, bounds));
                        vd
                    })
                    .collect(),
            ),
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: {
                    let __s = self.fold_bounds_stmt(self.stmt_ref(body).clone(), bounds);
                    self.alloc_stmt(__s)
                },
                cond: self.fold_bounds_expr(cond, bounds),
            },
            other => other,
        }
    }

    pub(super) fn cond_implies_nonneg(&self, c: &Expr) -> Option<SymId> {
        let unwrap_sym = |e: &Expr| -> Option<SymId> {
            match e {
                Expr::Ident(s) if !self.syms[*s].is_global && !self.syms[*s].is_volatile() => {
                    Some(*s)
                }
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => match inner.as_ref() {
                    Expr::Ident(s) if !self.syms[*s].is_global && !self.syms[*s].is_volatile() => {
                        Some(*s)
                    }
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

    pub(super) fn apply_nonneg_to_expr(&self, e: Expr, sym: SymId) -> Expr {
        let is_nonneg_cmp = |cmp: &Expr| -> bool {
            if let Expr::BinOp(BinOp::Ge, l, r) = cmp {
                let lhs_is_sym = match l.as_ref() {
                    Expr::Ident(s) => *s == sym,
                    Expr::Cast(to, inner) => {
                        is_signed_ty(&self.resolve_ty(self.ty(*to)))
                            && matches!(inner.as_ref(), Expr::Ident(s) if *s == sym)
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
            Expr::Assign(op, l, r) => Expr::Assign(
                op,
                Box::new(*l),
                Box::new(self.apply_nonneg_to_expr(*r, sym)),
            ),
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => Expr::Call {
                callee,
                args: args
                    .into_iter()
                    .map(|a| self.apply_nonneg_to_expr(a, sym))
                    .collect(),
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

    pub(super) fn apply_nonneg_to_stmt_list(&self, v: Vec<Stmt>, sym: SymId) -> Vec<Stmt> {
        let mut active = true;
        let mut out = Vec::with_capacity(v.len());
        for s in v {
            if !active || stmt_has_label(&self.stmt_arena, &s) {
                active = false;
                out.push(s);
                continue;
            }
            let mut mutated = HashSet::new();
            collect_mutated_syms_stmt(&self.stmt_arena, &s, &mut mutated);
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

    pub(super) fn apply_nonneg_to_stmt(&self, s: Stmt, sym: SymId) -> Stmt {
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
                then,
                els,
            },
            Stmt::Return(Some(e)) => Stmt::Return(Some(self.apply_nonneg_to_expr(e, sym))),
            other => other,
        }
    }

    pub(super) fn fold_stmt_list(&mut self, v: Vec<Stmt>) -> Vec<Stmt> {
        let empty = HashSet::new();
        self.fold_stmt_list_with(v, &empty)
    }

    pub(super) fn fold_stmt_list_with(
        &mut self,
        v: Vec<Stmt>,
        outer_gotos: &HashSet<String>,
    ) -> Vec<Stmt> {
        self.fold_stmt_list_with_consts(v, outer_gotos).0
    }

    fn fold_stmt_list_with_consts(
        &mut self,
        v: Vec<Stmt>,
        outer_gotos: &HashSet<String>,
    ) -> (Vec<Stmt>, HashMap<SymId, Expr>) {
        fn ends_uncond(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
            match s {
                Stmt::Return(..)
                | Stmt::Goto { .. }
                | Stmt::GotoExpr(_)
                | Stmt::Break
                | Stmt::Continue => true,
                Stmt::Block(b) | Stmt::Seq(b) => b
                    .iter()
                    .rev()
                    .find(|x| !matches!(x, Stmt::Empty | Stmt::Loc { .. }))
                    .is_some_and(|x| ends_uncond(sa, x)),
                Stmt::If {
                    then,
                    els: Some(els),
                    ..
                } => ends_uncond(sa, sa.get(*then)) && ends_uncond(sa, sa.get(*els)),
                _ => false,
            }
        }
        let mut reachable_gotos: HashSet<String> = HashSet::new();
        fn collect_gotos_expr(sa: &AstArena<Stmt>, e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::StmtExpr { stmts, value } => {
                    for s in stmts {
                        collect_gotos_stmt(sa, s, out);
                    }
                    collect_gotos_expr(sa, value, out);
                }
                Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                    collect_gotos_expr(sa, a, out);
                    collect_gotos_expr(sa, b, out);
                }
                Expr::UnaryOp(_, a)
                | Expr::Cast(_, a)
                | Expr::Qual(_, a)
                | Expr::Field(a, _)
                | Expr::PtrField(a, _) => {
                    collect_gotos_expr(sa, a, out);
                }
                Expr::Cond(a, b, c) => {
                    collect_gotos_expr(sa, a, out);
                    collect_gotos_expr(sa, b, out);
                    collect_gotos_expr(sa, c, out);
                }
                Expr::Call { callee, args, .. } => {
                    collect_gotos_expr(sa, callee, out);
                    for a in args {
                        collect_gotos_expr(sa, a, out);
                    }
                }
                Expr::LabelAddr { label, .. } => {
                    out.insert(label.clone());
                }
                _ => {}
            }
        }
        fn collect_gotos_stmt(sa: &AstArena<Stmt>, s: &Stmt, out: &mut HashSet<String>) {
            match s {
                Stmt::Goto { label } => {
                    out.insert(label.clone());
                }
                Stmt::GotoExpr(e) => collect_gotos_expr(sa, e, out),
                Stmt::Expr(e) | Stmt::Return(Some(e)) => collect_gotos_expr(sa, e, out),
                Stmt::Decl(vars) => {
                    for vd in vars {
                        if let Some(init) = &vd.init {
                            collect_gotos_expr(sa, init, out);
                        }
                    }
                }
                Stmt::Block(v) | Stmt::Seq(v) => {
                    for x in v {
                        collect_gotos_stmt(sa, x, out);
                    }
                }
                Stmt::If { cond, then, els } => {
                    collect_gotos_expr(sa, cond, out);
                    collect_gotos_stmt(sa, sa.get(*then), out);
                    if let Some(e) = els {
                        collect_gotos_stmt(sa, sa.get(*e), out);
                    }
                }
                Stmt::While { cond, body } => {
                    collect_gotos_expr(sa, cond, out);
                    collect_gotos_stmt(sa, sa.get(*body), out);
                }
                Stmt::DoWhile { body, cond } => {
                    collect_gotos_stmt(sa, sa.get(*body), out);
                    collect_gotos_expr(sa, cond, out);
                }
                Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    if let Some(i) = init {
                        collect_gotos_stmt(sa, sa.get(*i), out);
                    }
                    if let Some(c) = cond {
                        collect_gotos_expr(sa, c, out);
                    }
                    if let Some(st) = step {
                        collect_gotos_expr(sa, st, out);
                    }
                    collect_gotos_stmt(sa, sa.get(*body), out);
                }
                Stmt::Switch { tag, cases } => {
                    collect_gotos_expr(sa, tag, out);
                    for c in cases {
                        collect_gotos_stmt(sa, &c.body, out);
                    }
                }
                Stmt::Label { body, .. } => collect_gotos_stmt(sa, sa.get(*body), out),
                Stmt::InlineAsmExt { labels, .. } => {
                    for l in labels {
                        out.insert(l.clone());
                    }
                }
                _ => {}
            }
        }
        fn expr_has_target_label(
            sa: &AstArena<Stmt>,
            e: &Expr,
            targets: &HashSet<String>,
            outer: &HashSet<String>,
        ) -> bool {
            match e {
                Expr::StmtExpr { stmts, value } => {
                    stmts
                        .iter()
                        .any(|s| stmt_has_target_label(sa, s, targets, outer))
                        || expr_has_target_label(sa, value, targets, outer)
                }
                Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                    expr_has_target_label(sa, a, targets, outer)
                        || expr_has_target_label(sa, b, targets, outer)
                }
                Expr::UnaryOp(_, a)
                | Expr::Cast(_, a)
                | Expr::Qual(_, a)
                | Expr::Field(a, _)
                | Expr::PtrField(a, _)
                | Expr::IncDec { e: a, .. } => expr_has_target_label(sa, a, targets, outer),
                Expr::Cond(c, a, b) => {
                    expr_has_target_label(sa, c, targets, outer)
                        || expr_has_target_label(sa, a, targets, outer)
                        || expr_has_target_label(sa, b, targets, outer)
                }
                Expr::Call { callee, args, .. } => {
                    expr_has_target_label(sa, callee, targets, outer)
                        || args
                            .iter()
                            .any(|a| expr_has_target_label(sa, a, targets, outer))
                }
                Expr::Comma(v) => v
                    .iter()
                    .any(|x| expr_has_target_label(sa, x, targets, outer)),
                _ => false,
            }
        }
        fn stmt_has_target_label(
            sa: &AstArena<Stmt>,
            s: &Stmt,
            targets: &HashSet<String>,
            outer: &HashSet<String>,
        ) -> bool {
            match s {
                Stmt::Label { name, body } => {
                    targets.contains(name)
                        || outer.contains(name)
                        || stmt_has_target_label(sa, sa.get(*body), targets, outer)
                }
                Stmt::Expr(e) | Stmt::Return(Some(e)) | Stmt::GotoExpr(e) => {
                    expr_has_target_label(sa, e, targets, outer)
                }
                Stmt::Decl(vars) => vars.iter().any(|vd| {
                    vd.init
                        .as_ref()
                        .is_some_and(|i| expr_has_target_label(sa, i, targets, outer))
                }),
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v
                    .iter()
                    .any(|x| stmt_has_target_label(sa, x, targets, outer)),
                Stmt::If { then, els, .. } => {
                    stmt_has_target_label(sa, sa.get(*then), targets, outer)
                        || els.is_some_and(|e| stmt_has_target_label(sa, sa.get(e), targets, outer))
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
                    stmt_has_target_label(sa, sa.get(*body), targets, outer)
                }
                Stmt::For { init, body, .. } => {
                    init.is_some_and(|i| stmt_has_target_label(sa, sa.get(i), targets, outer))
                        || stmt_has_target_label(sa, sa.get(*body), targets, outer)
                }
                Stmt::Switch { cases, .. } => cases
                    .iter()
                    .any(|c| stmt_has_target_label(sa, &c.body, targets, outer)),
                _ => false,
            }
        }
        let mut all_gotos: HashSet<String> = outer_gotos.clone();
        for s in &v {
            collect_gotos_stmt(&self.stmt_arena, s, &mut all_gotos);
        }
        let mut work: std::collections::VecDeque<Stmt> = v.into_iter().collect();
        let mut out = Vec::with_capacity(work.len());
        let mut terminated = false;
        let mut active_consts: HashMap<SymId, Expr> = HashMap::new();
        let mut active_bounds: HashMap<SymId, (u64, u64)> = HashMap::new();
        while let Some(mut x) = work.pop_front() {
            if terminated && !stmt_has_target_label(&self.stmt_arena, &x, &all_gotos, outer_gotos) {
                continue;
            }
            if stmt_has_label(&self.stmt_arena, &x) {
                if stmt_has_target_label(&self.stmt_arena, &x, &all_gotos, outer_gotos) {
                    active_consts.clear();
                    active_bounds.clear();
                } else {
                    let mut mutated_later = HashSet::new();
                    collect_mutated_syms_stmt(&self.stmt_arena, &x, &mut mutated_later);
                    for later in &work {
                        collect_mutated_syms_stmt(&self.stmt_arena, later, &mut mutated_later);
                    }
                    active_consts.retain(|sym, _| !mutated_later.contains(sym));
                    active_bounds.retain(|sym, _| !mutated_later.contains(sym));
                }
            }
            if !active_consts.is_empty() || !active_bounds.is_empty() {
                let mut mutated_in_x = HashSet::new();
                collect_mutated_syms_stmt(&self.stmt_arena, &x, &mut mutated_in_x);
                if !active_bounds.is_empty() {
                    let mut if_joined: Vec<(SymId, (u64, u64))> = Vec::new();
                    if let Stmt::If {
                        then, els: None, ..
                    } = &x
                    {
                        if mutated_in_x.len() == 1 {
                            let m = *mutated_in_x.iter().next().unwrap();
                            if let Some(&(lo0, hi0)) = active_bounds.get(&m) {
                                fn single_assign_bounds(
                                    p: &Parser,
                                    s: &Stmt,
                                    sym: SymId,
                                    b: &HashMap<SymId, (u64, u64)>,
                                ) -> Option<(u64, u64)> {
                                    match s {
                                        Stmt::Block(v) | Stmt::Seq(v) => {
                                            let non_empty: Vec<&Stmt> = v
                                                .iter()
                                                .filter(|st| {
                                                    !matches!(st, Stmt::Empty | Stmt::Loc { .. })
                                                })
                                                .collect();
                                            if non_empty.len() == 1 {
                                                single_assign_bounds(p, non_empty[0], sym, b)
                                            } else {
                                                None
                                            }
                                        }
                                        Stmt::Expr(Expr::Assign(AssignOp::Set, l, r)) if matches!(l.as_ref(), Expr::Ident(s) if *s == sym) => {
                                            p.expr_u64_bounds_with(r, b)
                                        }
                                        Stmt::Expr(Expr::Assign(AssignOp::BitOr, l, r)) if matches!(l.as_ref(), Expr::Ident(s) if *s == sym) =>
                                        {
                                            let (lo1, hi1) = b.get(&sym).copied()?;
                                            let (_, hi2) = p.expr_u64_bounds_with(r, b)?;
                                            let mask = |v: u64| {
                                                if v == 0 {
                                                    0
                                                } else {
                                                    u64::MAX >> v.leading_zeros()
                                                }
                                            };
                                            Some((lo1, mask(hi1) | mask(hi2)))
                                        }
                                        _ => None,
                                    }
                                }
                                if let Some((lo1, hi1)) = single_assign_bounds(
                                    self,
                                    self.stmt_ref(*then),
                                    m,
                                    &active_bounds,
                                ) {
                                    if_joined.push((m, (lo0.min(lo1), hi0.max(hi1))));
                                }
                            }
                        }
                    }
                    if matches!(
                        x,
                        Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. }
                    ) {
                        for m in &mutated_in_x {
                            active_bounds.remove(m);
                        }
                    }
                    if !active_bounds.is_empty() {
                        x = self.fold_bounds_stmt(x, &active_bounds);
                    }
                    for m in &mutated_in_x {
                        active_bounds.remove(m);
                    }
                    for (m, b) in if_joined {
                        active_bounds.insert(m, b);
                    }
                }
                if !active_consts.is_empty() {
                    if let Stmt::Expr(Expr::Assign(op, ref lhs, ref rhs)) = x {
                        if op != AssignOp::Set {
                            if let Expr::Ident(sym) = lhs.as_ref() {
                                if let Some(cur_c) = active_consts.get(sym).cloned() {
                                    let bop = match op {
                                        AssignOp::Add => Some(BinOp::Add),
                                        AssignOp::Sub => Some(BinOp::Sub),
                                        AssignOp::Mul => Some(BinOp::Mul),
                                        AssignOp::Div => Some(BinOp::Div),
                                        AssignOp::Mod => Some(BinOp::Mod),
                                        AssignOp::Shl => Some(BinOp::Shl),
                                        AssignOp::Shr => Some(BinOp::Shr),
                                        AssignOp::BitAnd => Some(BinOp::BitAnd),
                                        AssignOp::BitOr => Some(BinOp::BitOr),
                                        AssignOp::BitXor => Some(BinOp::BitXor),
                                        AssignOp::Set => None,
                                    };
                                    if let Some(bop) = bop {
                                        x = Stmt::Expr(Expr::Assign(
                                            AssignOp::Set,
                                            lhs.clone(),
                                            Box::new(Expr::BinOp(
                                                bop,
                                                Box::new(cur_c),
                                                rhs.clone(),
                                            )),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    let preserved_loop_consts: HashSet<SymId> = if let Stmt::DoWhile {
                        body,
                        cond,
                    }
                    | Stmt::While { cond, body } = &x
                    {
                        fn writes_preserve_const(p: &Parser, s: &Stmt, sym: SymId, c: i64) -> bool {
                            let mut mutated = HashSet::new();
                            collect_mutated_syms_stmt(&p.stmt_arena, s, &mut mutated);
                            if !mutated.contains(&sym) {
                                return true;
                            }
                            match s {
                                Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) if matches!(lhs.as_ref(), Expr::Ident(id) if *id == sym) =>
                                {
                                    let mut rm = HashSet::new();
                                    collect_mutated_syms_expr(&p.stmt_arena, rhs, &mut rm);
                                    !rm.contains(&sym) && p.const_eval_ice(rhs) == Some(c)
                                }
                                Stmt::Block(v) | Stmt::Seq(v) => {
                                    v.iter().all(|st| writes_preserve_const(p, st, sym, c))
                                }
                                Stmt::If { cond, then, els } => {
                                    let mut cm = HashSet::new();
                                    collect_mutated_syms_expr(&p.stmt_arena, cond, &mut cm);
                                    !cm.contains(&sym)
                                        && writes_preserve_const(p, p.stmt_ref(*then), sym, c)
                                        && els.is_none_or(|e| {
                                            writes_preserve_const(p, p.stmt_ref(e), sym, c)
                                        })
                                }
                                Stmt::Label { body, .. } => {
                                    writes_preserve_const(p, p.stmt_ref(*body), sym, c)
                                }
                                _ => false,
                            }
                        }
                        mutated_in_x
                            .iter()
                            .copied()
                            .filter(|sym| {
                                active_consts
                                    .get(sym)
                                    .and_then(|v| self.const_eval_ice(v))
                                    .is_some_and(|c| {
                                        let mut cm = HashSet::new();
                                        collect_mutated_syms_expr(&self.stmt_arena, cond, &mut cm);
                                        !cm.contains(sym)
                                            && writes_preserve_const(
                                                self,
                                                self.stmt_ref(*body),
                                                *sym,
                                                c,
                                            )
                                    })
                            })
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    active_consts.retain(|sym, rhs| {
                        preserved_loop_consts.contains(sym)
                            || (!mutated_in_x.contains(sym)
                                && !mutated_in_x
                                    .iter()
                                    .any(|m| expr_uses_sym(&self.stmt_arena, rhs, *m)))
                    });
                    if !active_consts.is_empty() {
                        x = subst_rvalue_consts_stmt(&mut self.stmt_arena, x, &active_consts);
                    }
                }
            }
            let fx = self.fold_stmt_with(x, &all_gotos);
            if terminated && !stmt_has_target_label(&self.stmt_arena, &fx, &all_gotos, outer_gotos)
            {
                continue;
            }
            if let Stmt::Seq(inner) = fx {
                for s in inner.into_iter().rev() {
                    work.push_front(s);
                }
                continue;
            }
            if let Stmt::Block(ref inner) = fx {
                if !inner
                    .iter()
                    .any(|s| matches!(s, Stmt::Decl(_) | Stmt::Vla { .. } | Stmt::VlaScope { .. }))
                {
                    if let Stmt::Block(inner) = fx {
                        for s in inner.into_iter().rev() {
                            work.push_front(s);
                        }
                        continue;
                    }
                }
            }
            collect_gotos_stmt(&self.stmt_arena, &fx, &mut reachable_gotos);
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
                                let mask = |v: u64| {
                                    if v == 0 {
                                        0
                                    } else {
                                        u64::MAX >> v.leading_zeros()
                                    }
                                };
                                active_bounds.insert(*sym, (lo1 | lo2, mask(hi1) | mask(hi2)));
                            }
                        }
                    }
                }
                _ => {}
            }
            if !matches!(fx, Stmt::Empty | Stmt::Loc { .. }) {
                terminated = ends_uncond(&self.stmt_arena, &fx);
            }
            out.push(fx);
        }
        (out, active_consts)
    }

    pub(super) fn fold_stmt(&mut self, s: Stmt) -> Stmt {
        let empty = HashSet::new();
        self.fold_stmt_with(s, &empty)
    }

    pub(super) fn fold_stmt_with(&mut self, s: Stmt, outer_gotos: &HashSet<String>) -> Stmt {
        match s {
            Stmt::Block(v) => Stmt::Block(self.fold_stmt_list_with(v, outer_gotos)),
            Stmt::Seq(v) => Stmt::Seq(self.fold_stmt_list_with(v, outer_gotos)),
            Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
                sp_save,
                stmts: stmts
                    .into_iter()
                    .map(|x| self.fold_stmt_with(x, outer_gotos))
                    .collect(),
            },
            Stmt::Decl(vars) => {
                let mut kept: Vec<VarDef> = Vec::with_capacity(vars.len());
                for mut vd in vars {
                    if vd.init.is_none() && matches!(self.sym_ty(vd.sym), Type::Func { .. }) {
                        continue;
                    }
                    if let Some(i) = vd.init.take() {
                        vd.init = Some(self.fold_expr(i));
                    }
                    kept.push(vd);
                }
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
                let t = self.fold_stmt_with(self.stmt_ref(then).clone(), outer_gotos);
                let e = els.map(|x| self.fold_stmt_with(self.stmt_ref(x).clone(), outer_gotos));
                if !stmt_has_label(&self.stmt_arena, &t)
                    && !e
                        .as_ref()
                        .is_some_and(|x| stmt_has_label(&self.stmt_arena, x))
                    && !matches!(
                        self.expr_type(&c),
                        Type::I128 | Type::U128 | Type::BitInt(..)
                    )
                {
                    if let Some(v) = self.const_eval_ice(&c) {
                        return if v != 0 { t } else { e.unwrap_or(Stmt::Empty) };
                    }
                    if self.expr_always_zero(&c) {
                        let branch = e.unwrap_or(Stmt::Empty);
                        return if self.is_pure_expr(&c) {
                            branch
                        } else {
                            Stmt::Block(vec![Stmt::Expr(c), branch])
                        };
                    }
                    if self.expr_always_nonzero(&c) {
                        return if self.is_pure_expr(&c) {
                            t
                        } else {
                            Stmt::Block(vec![Stmt::Expr(c), t])
                        };
                    }
                    if let Expr::StmtExpr { stmts, value } = &c {
                        if let Some(v) = self.const_eval_ice(value) {
                            let branch = if v != 0 { t } else { e.unwrap_or(Stmt::Empty) };
                            let mut combined = stmts.clone();
                            combined.push(branch);
                            return Stmt::Block(combined);
                        }
                    }
                }
                Stmt::If {
                    cond: c,
                    then: self.alloc_stmt(t),
                    els: e.map(|x| self.alloc_stmt(x)),
                }
            }
            Stmt::While { cond, body } => {
                let c = self.fold_expr(cond);
                let mut b_in = self.stmt_ref(body).clone();
                if let Some(nn_sym) = self.cond_implies_nonneg(&c) {
                    b_in = self.apply_nonneg_to_stmt(b_in, nn_sym);
                }
                let b = self.fold_stmt_with(b_in, outer_gotos);
                if !stmt_has_label(&self.stmt_arena, &b)
                    && !matches!(
                        self.expr_type(&c),
                        Type::I128 | Type::U128 | Type::BitInt(..)
                    )
                {
                    if let Some(0) = self.const_eval_ice(&c) {
                        return Stmt::Empty;
                    }
                }
                Stmt::While {
                    cond: c,
                    body: self.alloc_stmt(b),
                }
            }
            Stmt::DoWhile { body, cond } => {
                let b = self.fold_stmt_with(self.stmt_ref(body).clone(), outer_gotos);
                let c = self.fold_expr(cond);
                if !stmt_has_break_or_continue(&self.stmt_arena, &b)
                    && !matches!(
                        self.expr_type(&c),
                        Type::I128 | Type::U128 | Type::BitInt(..)
                    )
                {
                    if let Some(0) = self.const_eval_ice(&c) {
                        return b;
                    }
                }
                Stmt::DoWhile {
                    body: self.alloc_stmt(b),
                    cond: c,
                }
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                let init = init.map(|i| {
                    let __s = self.fold_stmt_with(self.stmt_ref(i).clone(), outer_gotos);
                    self.alloc_stmt(__s)
                });
                let cond = cond.map(|c| self.fold_expr(c));
                let mut step = step.map(|s| self.fold_expr(s));
                let mut body_gotos = outer_gotos.clone();
                if let Some(ref st) = step {
                    fn collect_expr_gotos(
                        sa: &AstArena<Stmt>,
                        e: &Expr,
                        out: &mut HashSet<String>,
                    ) {
                        match e {
                            Expr::StmtExpr { stmts, value } => {
                                for s in stmts {
                                    collect_stmt_gotos(sa, s, out);
                                }
                                collect_expr_gotos(sa, value, out);
                            }
                            Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                                collect_expr_gotos(sa, a, out);
                                collect_expr_gotos(sa, b, out);
                            }
                            Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) => {
                                collect_expr_gotos(sa, a, out)
                            }
                            Expr::Cond(a, b, c) => {
                                collect_expr_gotos(sa, a, out);
                                collect_expr_gotos(sa, b, out);
                                collect_expr_gotos(sa, c, out);
                            }
                            _ => {}
                        }
                    }
                    fn collect_stmt_gotos(
                        sa: &AstArena<Stmt>,
                        s: &Stmt,
                        out: &mut HashSet<String>,
                    ) {
                        match s {
                            Stmt::Goto { label } => {
                                out.insert(label.clone());
                            }
                            Stmt::Block(v) | Stmt::Seq(v) => {
                                for x in v {
                                    collect_stmt_gotos(sa, x, out);
                                }
                            }
                            Stmt::If { then, els, .. } => {
                                collect_stmt_gotos(sa, sa.get(*then), out);
                                if let Some(e) = els {
                                    collect_stmt_gotos(sa, sa.get(*e), out);
                                }
                            }
                            Stmt::Expr(e) => collect_expr_gotos(sa, e, out),
                            _ => {}
                        }
                    }
                    collect_expr_gotos(&self.stmt_arena, st, &mut body_gotos);
                }
                let body = self.fold_stmt_with(self.stmt_ref(body).clone(), &body_gotos);
                // If `cond` is `s.field != C` and `body` doesn't mutate `s` or take `&s`,
                // then `s.field != C` holds on entry to `step`; prune `case C:` from switches on `s.field` in `step`.
                if let (Some(Expr::BinOp(BinOp::Ne, l, r)), Some(st)) = (&cond, step.as_mut()) {
                    if let (Expr::Field(base, fname), Some(cval)) =
                        (l.as_ref(), self.const_eval_ice(r))
                    {
                        if let Expr::Ident(s_sym) = base.as_ref() {
                            if !self.syms[*s_sym].is_global
                                && !self.syms[*s_sym].is_volatile()
                                && !stmt_uses_sym(&self.stmt_arena, &body, *s_sym)
                            {
                                let taken = std::mem::replace(st, Expr::Int(0));
                                *st = self.prune_switch_case_in_expr(taken, *s_sym, fname, cval);
                            }
                        }
                    }
                }
                if let (Some(fi), Some(ref fc), Some(ref fs)) = (init, &cond, &step) {
                    let fi_ref = self.stmt_ref(fi);
                    if !stmt_has_label(&self.stmt_arena, &body)
                        && !stmt_has_break_or_continue(&self.stmt_arena, &body)
                    {
                        let init_pair = match fi_ref {
                            Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) => {
                                if let (Expr::Ident(s), Some(v)) =
                                    (lhs.as_ref(), self.const_eval_ice(rhs))
                                {
                                    Some((*s, v))
                                } else {
                                    None
                                }
                            }
                            Stmt::Decl(vars) if vars.len() == 1 => vars[0]
                                .init
                                .as_ref()
                                .and_then(|rhs| self.const_eval_ice(rhs).map(|v| (vars[0].sym, v))),
                            _ => None,
                        };
                        if let Some((ivar, start)) = init_pair {
                            let step_ok = matches!(
                                fs,
                                Expr::IncDec { inc: true, e, .. }
                                if matches!(e.as_ref(), Expr::Ident(s) if *s == ivar)
                            );
                            if step_ok
                                && !self.syms[ivar].is_global
                                && !self.syms[ivar].is_volatile()
                            {
                                let mut mutated = HashSet::new();
                                collect_mutated_syms_stmt(&self.stmt_arena, &body, &mut mutated);
                                if !mutated.contains(&ivar) {
                                    let end_opt = match fc {
                                        Expr::BinOp(BinOp::Lt, l, r) if matches!(l.as_ref(), Expr::Ident(s) if *s == ivar) => {
                                            self.const_eval_ice(r)
                                        }
                                        Expr::BinOp(BinOp::Le, l, r) if matches!(l.as_ref(), Expr::Ident(s) if *s == ivar) => {
                                            self.const_eval_ice(r).and_then(|v| v.checked_add(1))
                                        }
                                        _ => None,
                                    };
                                    if let Some(end) = end_opt {
                                        if end >= start && (end - start) <= 16 {
                                            let mut unrolled = Vec::new();
                                            for k in start..end {
                                                let mut cm = HashMap::new();
                                                cm.insert(ivar, Expr::Int(k));
                                                unrolled.push(subst_rvalue_consts_stmt(
                                                    &mut self.stmt_arena,
                                                    body.clone(),
                                                    &cm,
                                                ));
                                            }
                                            unrolled.push(Stmt::Expr(Expr::Assign(
                                                AssignOp::Set,
                                                Box::new(Expr::Ident(ivar)),
                                                Box::new(Expr::Int(end)),
                                            )));
                                            return Stmt::Seq(
                                                self.fold_stmt_list_with(unrolled, outer_gotos),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Stmt::For {
                    init,
                    cond,
                    step,
                    body: self.alloc_stmt(body),
                }
            }
            Stmt::Switch { tag, cases } => {
                let tag = self.fold_expr(tag);
                let cases: Vec<CaseDef> = cases
                    .into_iter()
                    .map(|c| CaseDef {
                        exprs: c.exprs.into_iter().map(|e| self.fold_expr(e)).collect(),
                        is_default: c.is_default,
                        body: self.fold_stmt_with(c.body, outer_gotos),
                    })
                    .collect();
                if let Some(tv) = self.const_eval_ice(&tag) {
                    if !cases
                        .iter()
                        .any(|c| stmt_has_label(&self.stmt_arena, &c.body))
                        && cases
                            .iter()
                            .all(|c| c.exprs.iter().all(|e| self.const_eval_ice(e).is_some()))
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
                                let kept = if stmt_ends_with_break_or_ret(
                                    &self.stmt_arena,
                                    &cases[mi].body,
                                ) {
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
            }
            Stmt::Return(e) => Stmt::Return(e.map(|x| self.fold_expr(x))),
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: {
                    let __s = self.fold_stmt(self.stmt_ref(body).clone());
                    self.alloc_stmt(__s)
                },
            },
            Stmt::Vla {
                sym,
                size,
                elem_size,
            } => Stmt::Vla {
                sym,
                size: self.fold_expr(size),
                elem_size,
            },
            Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                clobbers,
                labels,
            } => Stmt::InlineAsmExt {
                template,
                outputs: outputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.fold_expr(*o.expr));
                        o
                    })
                    .collect(),
                inputs: inputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.fold_expr(*o.expr));
                        o
                    })
                    .collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    pub(super) fn expr_no_side_effect(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::Char(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::LabelAddr { .. } => true,
            Expr::Ident(sym) => !self.syms[*sym].is_volatile(),
            Expr::BinOp(_, a, b) => self.expr_no_side_effect(a) && self.expr_no_side_effect(b),
            Expr::UnaryOp(_, a) => {
                !self.expr_qnode(e).quals.is_volatile && self.expr_no_side_effect(a)
            }
            Expr::Cast(_, a) => self.expr_no_side_effect(a),
            Expr::Qual(q, a) => !q.quals.is_volatile && self.expr_no_side_effect(a),
            Expr::Cond(a, b, c) => {
                self.expr_no_side_effect(a)
                    && self.expr_no_side_effect(b)
                    && self.expr_no_side_effect(c)
            }
            Expr::Sizeof { e, .. } => e.as_ref().is_none_or(|x| self.expr_no_side_effect(x)),
            Expr::BuiltinConstP(_) => true,
            Expr::Field(a, _) | Expr::PtrField(a, _) => {
                !self.expr_qnode(e).quals.is_volatile && self.expr_no_side_effect(a)
            }
            Expr::Index(a, b) => {
                !self.expr_qnode(e).quals.is_volatile
                    && self.expr_no_side_effect(a)
                    && self.expr_no_side_effect(b)
            }
            Expr::Comma(v) => v.iter().all(|x| self.expr_no_side_effect(x)),
            Expr::StmtExpr { stmts, value } => {
                let mut locals: HashSet<SymId> = HashSet::new();
                fn stmt_ok(p: &Parser, s: &Stmt, locals: &mut HashSet<SymId>) -> bool {
                    match s {
                        Stmt::Empty
                        | Stmt::Loc { .. }
                        | Stmt::Break
                        | Stmt::Continue
                        | Stmt::Goto { .. } => true,
                        Stmt::Decl(vars) => vars.iter().all(|vd| {
                            if p.syms[vd.sym].is_global || p.syms[vd.sym].is_volatile() {
                                return false;
                            }
                            locals.insert(vd.sym);
                            vd.init.as_ref().is_none_or(|i| p.expr_no_side_effect(i))
                        }),
                        Stmt::Expr(Expr::Assign(_, lhs, rhs)) => {
                            matches!(lhs.as_ref(), Expr::Ident(s) if locals.contains(s))
                                && p.expr_no_side_effect(rhs)
                        }
                        Stmt::Expr(e) => p.expr_no_side_effect(e),
                        Stmt::Block(v) | Stmt::Seq(v) => v.iter().all(|x| stmt_ok(p, x, locals)),
                        Stmt::If { cond, then, els } => {
                            p.expr_no_side_effect(cond)
                                && stmt_ok(p, p.stmt_ref(*then), locals)
                                && els.is_none_or(|e| stmt_ok(p, p.stmt_ref(e), locals))
                        }
                        Stmt::Label { body, .. } => stmt_ok(p, p.stmt_ref(*body), locals),
                        _ => false,
                    }
                }
                stmts.iter().all(|s| stmt_ok(self, s, &mut locals))
                    && self.expr_no_side_effect(value)
            }
            _ => false,
        }
    }

    pub(super) fn is_pure_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::Char(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::LabelAddr { .. } => true,
            Expr::Ident(sym) => !self.syms[*sym].is_volatile(),
            Expr::BinOp(_, a, b) => self.is_pure_expr(a) && self.is_pure_expr(b),
            Expr::UnaryOp(UnOp::Deref, _) => false,
            Expr::UnaryOp(UnOp::Addr, a) => match a.as_ref() {
                Expr::Ident(_) => true,
                Expr::Field(base, _)
                | Expr::PtrField(base, _)
                | Expr::UnaryOp(UnOp::Deref, base) => self.is_pure_expr(base),
                Expr::Index(base, idx) => self.is_pure_expr(base) && self.is_pure_expr(idx),
                _ => self.is_pure_expr(a),
            },
            Expr::UnaryOp(_, a) => self.is_pure_expr(a),
            Expr::Cast(_, a) => self.is_pure_expr(a),
            Expr::Qual(q, a) => !q.quals.is_volatile && self.is_pure_expr(a),
            Expr::Cond(a, b, c) => {
                self.is_pure_expr(a) && self.is_pure_expr(b) && self.is_pure_expr(c)
            }
            Expr::Sizeof { e, .. } => e.as_ref().is_none_or(|x| self.is_pure_expr(x)),
            Expr::BuiltinConstP(_) => true,
            Expr::Index(_, _) | Expr::PtrField(_, _) => false,
            Expr::Field(a, _) => !self.expr_qnode(e).quals.is_volatile && self.is_pure_expr(a),
            Expr::Comma(v) => v.iter().all(|x| self.is_pure_expr(x)),
            Expr::InitList(es) => es.iter().all(|en| self.is_pure_expr(&en.value)),
            Expr::CompoundLit { entries, .. } => {
                entries.iter().all(|en| self.is_pure_expr(&en.value))
            }
            _ => false,
        }
    }

    pub(super) fn make_int_const(&self, v: i64, ty: &Type) -> Option<Expr> {
        let repl = Expr::Int(v);
        if self.expr_type(&repl) == *ty {
            return Some(repl);
        }
        if let Some(tid) = TypeInterner::prim_id(ty) {
            if !matches!(
                ty,
                Type::Void | Type::I128 | Type::U128 | Type::F32 | Type::F64 | Type::F80
            ) {
                return Some(Expr::Cast(tid, Box::new(repl)));
            }
        }
        None
    }

    pub(super) fn expr_always_zero(&self, e: &Expr) -> bool {
        if self.const_eval_ice(e) == Some(0) {
            return true;
        }
        match e {
            Expr::UnaryOp(UnOp::Not, inner) => self.expr_always_nonzero(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.expr_always_zero(inner),
            Expr::StmtExpr { value, .. } => self.expr_always_zero(value),
            Expr::BinOp(BinOp::LogAnd, l, r) => {
                self.expr_always_zero(l) || self.expr_always_zero(r)
            }
            _ => false,
        }
    }

    pub(super) fn expr_always_nonzero(&self, e: &Expr) -> bool {
        if self.const_eval_ice(e).is_some_and(|v| v != 0) {
            return true;
        }
        match e {
            Expr::UnaryOp(UnOp::Not, inner) => self.expr_always_zero(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.expr_always_nonzero(inner),
            Expr::StmtExpr { value, .. } => self.expr_always_nonzero(value),
            Expr::BinOp(BinOp::LogOr, l, r) => {
                self.expr_always_nonzero(l) || self.expr_always_nonzero(r)
            }
            _ => false,
        }
    }

    pub(super) fn prune_switch_case_in_expr(
        &self,
        e: Expr,
        sym: SymId,
        fname: &str,
        cval: i64,
    ) -> Expr {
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
                Expr::Field(b, f) if f == fname => {
                    matches!(b.as_ref(), Expr::Ident(s) if *s == sym)
                }
                Expr::PtrField(b, f) if f == fname => match b.as_ref() {
                    Expr::Ident(p) => ptr_syms.contains(p),
                    other => unwrap_addr_sym(other) == Some(sym),
                },
                _ => false,
            }
        }
        fn prune_stmt(
            p: &Parser,
            s: Stmt,
            sym: SymId,
            ptr_syms: &mut HashSet<SymId>,
            fname: &str,
            cval: i64,
        ) -> Stmt {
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
                Stmt::Block(v) => Stmt::Block(
                    v.into_iter()
                        .map(|x| prune_stmt(p, x, sym, ptr_syms, fname, cval))
                        .collect(),
                ),
                Stmt::Seq(v) => Stmt::Seq(
                    v.into_iter()
                        .map(|x| prune_stmt(p, x, sym, ptr_syms, fname, cval))
                        .collect(),
                ),
                Stmt::Switch { tag, cases } if is_sym_field(&tag, sym, ptr_syms, fname) => {
                    let cases: Vec<CaseDef> = cases
                        .into_iter()
                        .filter_map(|mut c| {
                            if c.is_default {
                                return Some(c);
                            }
                            c.exprs.retain(|ce| p.const_eval_ice(ce) != Some(cval));
                            if c.exprs.is_empty() {
                                None
                            } else {
                                Some(c)
                            }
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
                let stmts = stmts
                    .into_iter()
                    .map(|s| prune_stmt(self, s, sym, &mut ptr_syms, fname, cval))
                    .collect();
                Expr::StmtExpr {
                    stmts,
                    value: Box::new(self.prune_switch_case_in_expr(*value, sym, fname, cval)),
                }
            }
            other => other,
        }
    }

    fn is_nonnull_static_addr(&self, mut e: &Expr) -> bool {
        loop {
            match e {
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => e = inner,
                Expr::Ident(sym) => {
                    let s = &self.syms[*sym];
                    return !s.is_weak
                        && (s.is_func
                            || matches!(self.ty(s.ty), Type::Array(..) | Type::Func { .. }));
                }
                Expr::UnaryOp(UnOp::Addr, inner) => {
                    let mut cur = inner.as_ref();
                    loop {
                        match cur {
                            Expr::Field(b, _) | Expr::Index(b, _) | Expr::Qual(_, b) => cur = b,
                            Expr::Ident(sym) => {
                                let s = &self.syms[*sym];
                                return !s.is_weak && (s.is_global || s.is_func);
                            }
                            _ => return false,
                        }
                    }
                }
                Expr::Str(_) | Expr::WStr(..) | Expr::LabelAddr { .. } => return true,
                _ => return false,
            }
        }
    }

    pub(super) fn fold_binop(&self, op: BinOp, e: &Expr) -> Option<Expr> {
        let (l, r) = match e {
            Expr::BinOp(_, l, r) => (l, r),
            _ => return None,
        };
        let ty = self.resolve_ty(&self.expr_type(e));
        if matches!(op, BinOp::Eq | BinOp::Ne)
            && ((self.is_nonnull_static_addr(l) && self.const_eval_ice(r) == Some(0))
                || (self.is_nonnull_static_addr(r) && self.const_eval_ice(l) == Some(0)))
        {
            return Some(Expr::Int(if op == BinOp::Ne { 1 } else { 0 }));
        }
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
                            return Some(Expr::BinOp(
                                BinOp::Shl,
                                Box::new((**l).clone()),
                                Box::new(Expr::Int(shift)),
                            ));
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
                            return Some(Expr::BinOp(
                                BinOp::Shr,
                                Box::new((**l).clone()),
                                Box::new(Expr::Int(shift)),
                            ));
                        }
                    }
                }
            }
            BinOp::Mod => {
                if !is_signed_ty(&ty) && is_int_ty(&ty) {
                    if let Expr::Int(k) = **r {
                        if k > 0 && (k as u64).is_power_of_two() {
                            return Some(Expr::BinOp(
                                BinOp::BitAnd,
                                Box::new((**l).clone()),
                                Box::new(Expr::Int(k - 1)),
                            ));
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
                if matches!(op, BinOp::BitXor)
                    && is_int_ty(&ty)
                    && same_ident
                    && self.is_pure_expr(l)
                {
                    return int0();
                }
            }
            BinOp::BitAnd => {
                if is_int_ty(&ty)
                    && (zero_int || self.const_eval_ice(r) == Some(0))
                    && self.expr_no_side_effect(l)
                {
                    let repl = Expr::Int(0);
                    return Some(if self.expr_type(&repl) == ty {
                        repl
                    } else {
                        let tid = TypeInterner::prim_id(&ty)?;
                        Expr::Cast(tid, Box::new(repl))
                    });
                }
                if is_int_ty(&ty) && self.expr_no_side_effect(l) && self.expr_no_side_effect(r) {
                    fn and_mask(p: &Parser, mut e: &Expr) -> Option<u64> {
                        loop {
                            match e {
                                Expr::Cast(_, inner) | Expr::Qual(_, inner) => e = inner,
                                Expr::BinOp(BinOp::BitAnd, a, b) => {
                                    if let Some(v) = p.const_eval_ice(b) {
                                        return Some(v as u64);
                                    }
                                    if let Some(v) = p.const_eval_ice(a) {
                                        return Some(v as u64);
                                    }
                                    return and_mask(p, a).or_else(|| and_mask(p, b));
                                }
                                _ => return p.const_eval_ice(e).map(|v| v as u64),
                            }
                        }
                    }
                    if let (Some(m1), Some(m2)) = (and_mask(self, l), and_mask(self, r)) {
                        if (m1 & m2) == 0 {
                            return self.make_int_const(0, &ty);
                        }
                    }
                }
                if is_int_ty(&ty)
                    && (zero_int_l || self.const_eval_ice(l) == Some(0))
                    && self.expr_no_side_effect(r)
                {
                    let repl = Expr::Int(0);
                    return Some(if self.expr_type(&repl) == ty {
                        repl
                    } else {
                        let tid = TypeInterner::prim_id(&ty)?;
                        Expr::Cast(tid, Box::new(repl))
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
                if is_int_ty(&ty)
                    && (zero_int || self.const_eval_ice(r) == Some(0))
                    && self.expr_no_side_effect(l)
                {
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
                    && self.const_eval_ice(r).is_some_and(|v| v != 0)
                    && self.expr_no_side_effect(l)
                {
                    if let Some(c) = self.make_int_const(1, &ty) {
                        return Some(c);
                    }
                }
                if is_int_ty(&ty) && self.const_eval_ice(l).is_some_and(|v| v != 0) {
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
            BinOp::Shl | BinOp::Shr if is_int_ty(&ty) && zero_int => {
                return Some((**l).clone());
            }
            _ => {}
        }
        None
    }

    pub(super) fn fold_expr(&mut self, e: Expr) -> Expr {
        match e {
            Expr::BinOp(op, l, r) => {
                let l = self.fold_expr(*l);
                let r = self.fold_expr(*r);
                let joined = Expr::BinOp(op, Box::new(l), Box::new(r));
                if let Some(folded) = self.fold_binop(op, &joined) {
                    return folded;
                }
                if matches!(
                    op,
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
                ) {
                    let empty_b = HashMap::new();
                    let fb = self.fold_bounds_expr(joined, &empty_b);
                    return fb;
                }
                joined
            }
            Expr::UnaryOp(UnOp::Addr, a) => {
                fn fold_lvalue(p: &mut Parser, e: Expr) -> Expr {
                    match e {
                        Expr::Ident(s) => Expr::Ident(s),
                        Expr::Index(b, i) => {
                            Expr::Index(Box::new(fold_lvalue(p, *b)), Box::new(p.fold_expr(*i)))
                        }
                        Expr::Field(b, n) => Expr::Field(Box::new(fold_lvalue(p, *b)), n),
                        Expr::PtrField(b, n) => Expr::PtrField(Box::new(p.fold_expr(*b)), n),
                        Expr::Qual(q, b) => Expr::Qual(q, Box::new(fold_lvalue(p, *b))),
                        Expr::UnaryOp(UnOp::Deref, b) => {
                            Expr::UnaryOp(UnOp::Deref, Box::new(p.fold_expr(*b)))
                        }
                        other => p.fold_expr(other),
                    }
                }
                Expr::UnaryOp(UnOp::Addr, Box::new(fold_lvalue(self, *a)))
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
                    if va == vb && self.is_pure_expr(&c) && self.expr_type(&a) == self.expr_type(&b)
                    {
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
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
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
                if op == AssignOp::BitAnd
                    && self.const_eval_ice(&r) == Some(0)
                    && self.is_pure_expr(&l)
                {
                    let ty = self.resolve_ty(&self.expr_type(&l));
                    if let Some(z) = self.make_int_const(0, &ty) {
                        return Expr::Assign(AssignOp::Set, Box::new(l), Box::new(z));
                    }
                }
                Expr::Assign(op, Box::new(l), Box::new(r))
            }
            Expr::IncDec { inc, pre, e } => Expr::IncDec {
                inc,
                pre,
                e: Box::new(self.fold_expr(*e)),
            },
            Expr::Index(a, b) => {
                let a = self.fold_expr(*a);
                let b = self.fold_expr(*b);
                let joined = Expr::Index(Box::new(a), Box::new(b));
                if !self.expr_qnode(&joined).quals.is_volatile {
                    if let Some(v) = self.const_eval(&joined) {
                        let jty = self.resolve_ty(&self.expr_type(&joined));
                        if let Some(c) = self.make_int_const(v, &jty) {
                            return c;
                        }
                    }
                }
                joined
            }
            Expr::Field(a, n) => Expr::Field(Box::new(self.fold_expr(*a)), n),
            Expr::PtrField(a, n) => Expr::PtrField(Box::new(self.fold_expr(*a)), n),
            Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| self.fold_expr(x)).collect()),
            Expr::InitList(es) => Expr::InitList(
                es.into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.fold_expr(en.value),
                    })
                    .collect(),
            ),
            Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
                sym,
                entries: entries
                    .into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.fold_expr(en.value),
                    })
                    .collect(),
            },
            Expr::Sizeof { ty, e } => Expr::Sizeof {
                ty,
                e: e.map(|x| Box::new(self.fold_expr(*x))),
            },
            Expr::BuiltinConstP(a) => {
                let a = self.fold_expr(*a);
                if self.eval_builtin_const_p {
                    let v =
                        if self.const_eval_ice(&a).is_some() || self.const_eval_f64(&a).is_some() {
                            1
                        } else {
                            0
                        };
                    Expr::Int(v)
                } else {
                    Expr::BuiltinConstP(Box::new(a))
                }
            }
            Expr::StmtExpr { stmts, value } => {
                let empty_g = HashSet::new();
                let (mut stmts, end_consts) = self.fold_stmt_list_with_consts(stmts, &empty_g);
                let mut value = self.fold_expr(*value);
                if !end_consts.is_empty() {
                    let __v = subst_rvalue_consts_expr(&mut self.stmt_arena, value, &end_consts);
                    value = self.fold_expr(__v);
                }
                let map = self.collect_invariant_local_consts(&stmts);
                if !map.is_empty() {
                    stmts = {
                        let __v: Vec<_> = stmts
                            .into_iter()
                            .map(|s| subst_rvalue_consts_stmt(&mut self.stmt_arena, s, &map))
                            .collect();
                        self.fold_stmt_list(__v)
                    };
                    let __v = subst_rvalue_consts_expr(&mut self.stmt_arena, value, &map);
                    value = self.fold_expr(__v);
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
                                || vd.init.as_ref().is_some_and(|e| !self.is_pure_expr(e))
                            {
                                keep.push(true);
                                continue;
                            }
                            let sym = vd.sym;
                            if vd.init.is_none() && matches!(self.sym_ty(sym), Type::Func { .. }) {
                                keep.push(false);
                                continue;
                            }
                            let used_elsewhere = expr_uses_sym(&self.stmt_arena, &value, sym)
                                || stmts.iter().enumerate().any(|(j, s)| {
                                    j != i && stmt_uses_sym(&self.stmt_arena, s, sym)
                                });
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
                fn is_read_only_expr(p: &Parser, e: &Expr) -> bool {
                    if p.is_pure_expr(e) {
                        return true;
                    }
                    match e {
                        Expr::PtrField(a, _) | Expr::Field(a, _) => is_read_only_expr(p, a),
                        Expr::UnaryOp(UnOp::Deref, a) => {
                            !p.expr_qnode(e).quals.is_volatile && is_read_only_expr(p, a)
                        }
                        Expr::UnaryOp(_, a) | Expr::Cast(_, a) => is_read_only_expr(p, a),
                        Expr::Qual(q, a) => !q.quals.is_volatile && is_read_only_expr(p, a),
                        Expr::BinOp(_, a, b) | Expr::Index(a, b) => {
                            is_read_only_expr(p, a) && is_read_only_expr(p, b)
                        }
                        Expr::Cond(a, b, c) => {
                            is_read_only_expr(p, a)
                                && is_read_only_expr(p, b)
                                && is_read_only_expr(p, c)
                        }
                        _ => false,
                    }
                }
                if self.const_eval_ice(&value).is_some() {
                    fn stmt_is_pure_local(p: &Parser, s: &Stmt) -> bool {
                        match s {
                            Stmt::Empty | Stmt::Loc { .. } | Stmt::Goto { .. } => true,
                            Stmt::Label { body, .. } => stmt_is_pure_local(p, p.stmt_ref(*body)),
                            Stmt::Decl(vars) => vars.iter().all(|vd| {
                                !p.syms[vd.sym].is_global
                                    && !p.syms[vd.sym].is_volatile()
                                    && vd.init.as_ref().is_none_or(|i| {
                                        p.is_pure_expr(i)
                                            || (p.opt_level >= 2 && is_read_only_expr(p, i))
                                    })
                            }),
                            Stmt::Expr(Expr::Assign(_, lhs, rhs)) => {
                                matches!(lhs.as_ref(), Expr::Ident(sym) if !p.syms[*sym].is_global && !p.syms[*sym].is_volatile())
                                    && p.is_pure_expr(rhs)
                            }
                            Stmt::Expr(e) => p.is_pure_expr(e),
                            Stmt::Block(v) | Stmt::Seq(v) => {
                                v.iter().all(|x| stmt_is_pure_local(p, x))
                            }
                            Stmt::If { cond, then, els } => {
                                p.is_pure_expr(cond)
                                    && stmt_is_pure_local(p, p.stmt_ref(*then))
                                    && els.is_none_or(|e| stmt_is_pure_local(p, p.stmt_ref(e)))
                            }
                            _ => false,
                        }
                    }
                    if stmts.iter().all(|s| stmt_is_pure_local(self, s)) {
                        return value;
                    }
                }
                if let Expr::Ident(rs) = &value {
                    fn flatten_noops<'a>(s: &'a Stmt, out: &mut Vec<&'a Stmt>) {
                        match s {
                            Stmt::Empty | Stmt::Loc { .. } => {}
                            Stmt::Block(v) | Stmt::Seq(v) => {
                                for x in v {
                                    flatten_noops(x, out);
                                }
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
                        Some(Stmt::Label { name, body }) if stmt_is_noop(self.stmt_ref(*body)) => {
                            let without_lbl = &flat[..flat.len() - 1];
                            match without_lbl.last() {
                                Some(Stmt::Goto { label }) if label == name => {
                                    &without_lbl[..without_lbl.len() - 1]
                                }
                                _ => without_lbl,
                            }
                        }
                        _ => &flat[..],
                    };
                    if let Some(Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs))) = core.last() {
                        if matches!(lhs.as_ref(), Expr::Ident(s) if *s == *rs)
                            && !expr_uses_sym(&self.stmt_arena, rhs, *rs)
                            && core[..core.len() - 1].iter().all(|s| match s {
                                Stmt::Decl(vars) => vars.iter().all(|vd| {
                                    (vd.sym == *rs && vd.init.is_none())
                                        || (!expr_uses_sym(&self.stmt_arena, rhs, vd.sym)
                                            && vd.init.as_ref().is_none_or(|e| {
                                                self.is_pure_expr(e)
                                                    || (self.opt_level >= 2
                                                        && self.const_eval_ice(rhs).is_some()
                                                        && is_read_only_expr(self, e))
                                            }))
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
            Expr::ComplexPart { imag, e } => Expr::ComplexPart {
                imag,
                e: Box::new(self.fold_expr(*e)),
            },
            Expr::AtomicOp {
                kind,
                ptr,
                val,
                expected,
            } => Expr::AtomicOp {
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
    pub(super) fn inline_program(&mut self) {
        self.propagate_local_sym_consts();
        let passes = match self.opt_level {
            0 => 1,
            1 => 1,
            2 | 4 => 6,
            _ => 4,
        };
        for _ in 0..passes {
            let mut def_idx: HashMap<SymId, usize> = HashMap::new();
            for (idx, f) in self.funcs.iter().enumerate() {
                if self.syms[f.sym].defined && (!f.body.is_empty() || !def_idx.contains_key(&f.sym))
                {
                    def_idx.insert(f.sym, idx);
                }
            }
            let mut targets: HashMap<SymId, usize> = HashMap::new();
            for (idx, f) in self.funcs.iter().enumerate() {
                if def_idx.get(&f.sym) != Some(&idx) || self.syms[f.sym].is_weak {
                    continue;
                }
                if self.func_inlinable(f)
                    || self.func_asm_goto_inlinable(f)
                    || self.func_general_inlinable(f)
                {
                    targets.insert(f.sym, idx);
                }
            }
            if targets.is_empty() {
                break;
            }
            let mut updated: Vec<(Vec<Stmt>, usize)> = Vec::with_capacity(self.funcs.len());
            for ci in 0..self.funcs.len() {
                let caller_sym = self.funcs[ci].sym;
                let mut frame_next = self.funcs[ci].frame_size;
                let body = self.funcs[ci].body.clone();
                let body: Vec<Stmt> = body
                    .into_iter()
                    .map(|s| self.inline_stmt(s, caller_sym, &targets, &mut frame_next))
                    .collect();
                updated.push((body, frame_next));
            }
            for (ci, (body, frame_next)) in updated.into_iter().enumerate() {
                let body = if self.opt_level >= 1 {
                    let mut folded = self.fold_stmt_list(body);
                    let map = self.collect_invariant_local_consts(&folded);
                    if !map.is_empty() {
                        folded = {
                            let __v: Vec<_> = folded
                                .into_iter()
                                .map(|s| subst_rvalue_consts_stmt(&mut self.stmt_arena, s, &map))
                                .collect();
                            self.fold_stmt_list(__v)
                        };
                    }
                    folded
                } else {
                    body
                };
                self.funcs[ci].body = body;
                self.funcs[ci].frame_size = frame_next;
            }
            if self.opt_level >= 1 {
                self.fold_program();
            }
        }
    }

    pub(super) fn propagate_local_sym_consts(&mut self) {
        for ci in 0..self.funcs.len() {
            let mut mutated = HashSet::new();
            for s in &self.funcs[ci].body {
                collect_mutated_syms_stmt(&self.stmt_arena, s, &mut mutated);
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
                self.funcs[ci].body = body
                    .into_iter()
                    .map(|s| subst_sym_const_in_calls_stmt(&mut self.stmt_arena, s, &map))
                    .collect();
            }
        }
    }

    pub(super) fn func_inlinable(&self, f: &FuncDef) -> bool {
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
        let (decl_slice, ret_expr) =
            match extract_inline_body_for(&self.stmt_arena, &f.body, is_void) {
                Some(x) => x,
                None => return false,
            };
        if f.params.iter().any(|p| {
            let ty = self.sym_ty(*p);
            let bad_ty = matches!(
                ty,
                Type::Struct { .. }
                    | Type::Array(..)
                    | Type::Func { .. }
                    | Type::F80
                    | Type::Complex(_)
            ) || crate::codegen::is_wide_type(ty);
            bad_ty
                && (decl_slice
                    .iter()
                    .any(|st| stmt_uses_sym(&self.stmt_arena, st, *p))
                    || expr_uses_sym(&self.stmt_arena, &ret_expr, *p))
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
                    if scan_stmt_inline(&self.stmt_arena, stmt, f.sym, &mut count, false) {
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
                2 => 200,
                3 => 200,
                4 => 16,
                _ => 0,
            }
        };
        !scan_expr_inline(&self.stmt_arena, &ret_expr, f.sym, &mut count, false)
            && count <= max_nodes
    }

    pub(super) fn clone_sym_in_frame(&mut self, old: SymId, frame_next: &mut usize) -> SymId {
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
    pub(super) fn func_asm_goto_inlinable(&self, f: &FuncDef) -> bool {
        if !f.always_inline || f.noinline || !self.syms[f.sym].defined {
            return false;
        }
        if f.params.is_empty() || f.params.len() > 4 || f.sret.is_some() || f.va_area.is_some() {
            return false;
        }
        let Some(asm_idx) = f
            .body
            .iter()
            .position(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty))
        else {
            return false;
        };
        let has_labels = match &f.body[asm_idx] {
            Stmt::InlineAsmExt { labels, .. } => !labels.is_empty(),
            _ => return false,
        };
        if has_labels {
            f.body[asm_idx + 1..].iter().all(|s| {
                matches!(s, Stmt::Loc { .. } | Stmt::Empty)
                    || matches!(s, Stmt::Label { body, .. } if unwrap_label_ret(self.stmt_ref(*body)).is_some())
            })
        } else {
            let non_loc: Vec<&Stmt> = f.body[asm_idx..]
                .iter()
                .filter(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty))
                .collect();
            non_loc.len() == 1 || (non_loc.len() == 2 && unwrap_label_ret(non_loc[1]).is_some())
        }
    }

    pub(super) fn is_sym_const_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.is_sym_const_expr(inner),
            Expr::UnaryOp(UnOp::Addr, inner) => self.is_sym_lvalue(inner),
            Expr::Ident(sym) => {
                let s = &self.syms[*sym];
                (s.is_global || s.is_func)
                    && matches!(self.ty(s.ty), Type::Array(..) | Type::Func { .. })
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

    pub(super) fn is_sym_lvalue(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => {
                let s = &self.syms[*sym];
                s.is_global || s.is_func
            }
            Expr::Field(base, _) => self.is_sym_lvalue(base),
            Expr::Index(arr, idx) => self.is_sym_lvalue(arr) && self.const_eval_ice(idx).is_some(),
            Expr::UnaryOp(UnOp::Deref, inner) => self.is_sym_const_expr(inner),
            Expr::Qual(_, inner) => self.is_sym_lvalue(inner),
            Expr::Cast(to, inner) if matches!(self.ty(*to), Type::Ptr(_)) => {
                self.is_sym_lvalue(inner)
            }
            _ => false,
        }
    }

    pub(super) fn subst_const_expr(&mut self, e: Expr, cmap: &HashMap<SymId, Expr>) -> Expr {
        let e = subst_rvalue_consts_expr(&mut self.stmt_arena, e, cmap);
        self.fold_expr(e)
    }

    pub(super) fn try_inline_asm_goto(
        &mut self,
        tidx: usize,
        args: &[Expr],
        frame_next: &mut usize,
    ) -> Option<Expr> {
        let (params, ret_ty, template, outputs, inputs, clobbers, labels, tail) = {
            let f = &self.funcs[tidx];
            if !self.func_asm_goto_inlinable(f) || args.len() != f.params.len() {
                return None;
            }
            let asm_idx = f
                .body
                .iter()
                .position(|s| !matches!(s, Stmt::Loc { .. } | Stmt::Empty))?;
            let (template, outputs, inputs, clobbers, labels) = match &f.body[asm_idx] {
                Stmt::InlineAsmExt {
                    template,
                    outputs,
                    inputs,
                    clobbers,
                    labels,
                } => (
                    template.clone(),
                    outputs.clone(),
                    inputs.clone(),
                    clobbers.clone(),
                    labels.clone(),
                ),
                _ => return None,
            };
            (
                f.params.clone(),
                f.ret,
                template,
                outputs,
                inputs,
                clobbers,
                labels,
                f.body[asm_idx + 1..].to_vec(),
            )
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
                pre_stmts.push(Stmt::Decl(vec![VarDef {
                    sym: tmp,
                    init: Some(arg.clone()),
                }]));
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
                        let out_sym = out_map
                            .entry(*psym)
                            .or_insert_with(|| {
                                let pty = self.sym_ty(*psym).clone();
                                let tmp = self.alloc_sym_in_frame(pty, frame_next);
                                pre_stmts.push(Stmt::Decl(vec![VarDef {
                                    sym: tmp,
                                    init: None,
                                }]));
                                Expr::Ident(tmp)
                            })
                            .clone();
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
            .map(|mut o| {
                o.expr = Box::new(self.subst_const_expr(*o.expr, &cmap));
                o
            })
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
            return Some(Expr::StmtExpr {
                stmts,
                value: Box::new(value),
            });
        }
        let rest: Vec<(String, Expr)> = tail
            .iter()
            .filter_map(|s| match s {
                Stmt::Label { name, body } => {
                    unwrap_label_ret(self.stmt_ref(*body)).map(|e| (name.clone(), e.clone()))
                }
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
        stmts.push(Stmt::Decl(vec![VarDef {
            sym: res_sym,
            init: None,
        }]));
        stmts.push(Stmt::InlineAsmExt {
            template: new_template,
            outputs: new_outputs,
            inputs: new_inputs,
            clobbers,
            labels: new_labels,
        });
        for (lname, rexpr) in rest {
            let nl = lmap
                .get(&lname)
                .cloned()
                .unwrap_or_else(|| format!("__inl_{}_{}", tag, lname));
            let val = self.subst_const_expr(rexpr, &cmap);
            stmts.push(Stmt::Label {
                name: nl,
                body: self.alloc_stmt(Stmt::Seq(vec![
                    Stmt::Expr(Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(res_sym)),
                        Box::new(val),
                    )),
                    Stmt::Goto {
                        label: end_label.clone(),
                    },
                ])),
            });
        }
        stmts.push(Stmt::Label {
            name: end_label,
            body: self.alloc_stmt(Stmt::Empty),
        });
        Some(Expr::StmtExpr {
            stmts,
            value: Box::new(Expr::Ident(res_sym)),
        })
    }

    pub(super) fn alloc_sym_in_frame(&mut self, ty: Type, frame_next: &mut usize) -> SymId {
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
            is_unused: false,
            is_used: false,
            is_register: false,
            visibility: None,
            section: None,
            decl_line: 0,
            ref_kind: RefKind::None,
            param_ref_kinds: Vec::new(),
            ret_ref_kind: RefKind::None,
        };
        self.syms.push(ns);
        self.syms.len() - 1
    }

    pub(super) fn func_general_inlinable(&self, f: &FuncDef) -> bool {
        let max_nodes = if f.always_inline { 16384 } else { 1536 };
        self.func_general_inlinable_with(f, max_nodes)
    }

    fn func_general_inlinable_with(&self, f: &FuncDef, max_nodes: usize) -> bool {
        let s = &self.syms[f.sym];
        if f.noinline
            || !(f.always_inline
                || (f.is_static
                    && (f.is_inline
                        || (self.opt_level >= 2
                            && s.section.is_none()
                            && f.constructor.is_none()
                            && f.destructor.is_none()))))
        {
            return false;
        }
        if self.opt_level == 0 && !f.always_inline {
            return false;
        }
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
            matches!(
                ty,
                Type::Array(..) | Type::Func { .. } | Type::F80 | Type::Complex(_)
            ) || crate::codegen::is_wide_type(ty)
        }) {
            return false;
        }
        let mut count = 0usize;
        fn scan_general(
            p: &Parser,
            s: &Stmt,
            self_sym: SymId,
            count: &mut usize,
            max_nodes: usize,
        ) -> bool {
            *count += 1;
            if *count > max_nodes {
                return true;
            }
            match s {
                Stmt::Empty | Stmt::Loc { .. } => false,
                Stmt::Decl(vars) => vars.iter().any(|v| {
                    (p.syms[v.sym].is_global && v.init.is_some())
                        || p.syms[v.sym].is_vla
                        || v.init.as_ref().is_some_and(|e| {
                            scan_expr_inline(&p.stmt_arena, e, self_sym, count, true)
                        })
                }),
                Stmt::Expr(e) => scan_expr_inline(&p.stmt_arena, e, self_sym, count, true),
                Stmt::Return(opt) => opt
                    .as_ref()
                    .is_some_and(|e| scan_expr_inline(&p.stmt_arena, e, self_sym, count, true)),
                Stmt::If { cond, then, els } => {
                    scan_expr_inline(&p.stmt_arena, cond, self_sym, count, true)
                        || scan_general(p, p.stmt_ref(*then), self_sym, count, max_nodes)
                        || els.is_some_and(|e| {
                            scan_general(p, p.stmt_ref(e), self_sym, count, max_nodes)
                        })
                }
                Stmt::Block(v) | Stmt::Seq(v) => v
                    .iter()
                    .any(|x| scan_general(p, x, self_sym, count, max_nodes)),
                Stmt::Switch { tag, cases } => {
                    scan_expr_inline(&p.stmt_arena, tag, self_sym, count, true)
                        || cases.iter().any(|c| {
                            c.exprs
                                .iter()
                                .any(|e| scan_expr_inline(&p.stmt_arena, e, self_sym, count, true))
                                || scan_general(p, &c.body, self_sym, count, max_nodes)
                        })
                }
                Stmt::While { cond, body } => {
                    scan_expr_inline(&p.stmt_arena, cond, self_sym, count, true)
                        || scan_general(p, p.stmt_ref(*body), self_sym, count, max_nodes)
                }
                Stmt::DoWhile { body, cond } => {
                    scan_general(p, p.stmt_ref(*body), self_sym, count, max_nodes)
                        || scan_expr_inline(&p.stmt_arena, cond, self_sym, count, true)
                }
                Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    init.is_some_and(|i| scan_general(p, p.stmt_ref(i), self_sym, count, max_nodes))
                        || cond.as_ref().is_some_and(|c| {
                            scan_expr_inline(&p.stmt_arena, c, self_sym, count, true)
                        })
                        || step.as_ref().is_some_and(|s| {
                            scan_expr_inline(&p.stmt_arena, s, self_sym, count, true)
                        })
                        || scan_general(p, p.stmt_ref(*body), self_sym, count, max_nodes)
                }
                Stmt::Break | Stmt::Continue | Stmt::Goto { .. } | Stmt::InlineAsm(_) => false,
                Stmt::InlineAsmExt {
                    outputs, inputs, ..
                } => {
                    outputs
                        .iter()
                        .any(|o| scan_expr_inline(&p.stmt_arena, &o.expr, self_sym, count, true))
                        || inputs.iter().any(|i| {
                            scan_expr_inline(&p.stmt_arena, &i.expr, self_sym, count, true)
                        })
                }
                Stmt::Label { body, .. } => {
                    scan_general(p, p.stmt_ref(*body), self_sym, count, max_nodes)
                }
                _ => true,
            }
        }
        !f.body
            .iter()
            .any(|st| scan_general(self, st, f.sym, &mut count, max_nodes))
            && count <= max_nodes
    }

    fn collect_decl_syms_expr(sa: &AstArena<Stmt>, e: &Expr, out: &mut Vec<SymId>) {
        match e {
            Expr::StmtExpr { stmts, value } => {
                for s in stmts {
                    Self::collect_decl_syms_rec(sa, s, out);
                }
                Self::collect_decl_syms_expr(sa, value, out);
            }
            Expr::BinOp(_, a, b) | Expr::Index(a, b) | Expr::Assign(_, a, b) => {
                Self::collect_decl_syms_expr(sa, a, out);
                Self::collect_decl_syms_expr(sa, b, out);
            }
            Expr::UnaryOp(_, a)
            | Expr::Cast(_, a)
            | Expr::Qual(_, a)
            | Expr::Field(a, _)
            | Expr::PtrField(a, _) => {
                Self::collect_decl_syms_expr(sa, a, out);
            }
            Expr::Cond(a, b, c) => {
                Self::collect_decl_syms_expr(sa, a, out);
                Self::collect_decl_syms_expr(sa, b, out);
                Self::collect_decl_syms_expr(sa, c, out);
            }
            Expr::Call { callee, args, .. } => {
                Self::collect_decl_syms_expr(sa, callee, out);
                for a in args {
                    Self::collect_decl_syms_expr(sa, a, out);
                }
            }
            Expr::Comma(es) => {
                for x in es {
                    Self::collect_decl_syms_expr(sa, x, out);
                }
            }
            Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                for en in es {
                    Self::collect_decl_syms_expr(sa, &en.value, out);
                }
            }
            _ => {}
        }
    }

    fn collect_decl_syms_rec(sa: &AstArena<Stmt>, s: &Stmt, out: &mut Vec<SymId>) {
        match s {
            Stmt::Decl(vars) => {
                for vd in vars {
                    out.push(vd.sym);
                    if let Some(init) = &vd.init {
                        Self::collect_decl_syms_expr(sa, init, out);
                    }
                }
            }
            Stmt::Expr(e) => Self::collect_decl_syms_expr(sa, e, out),
            Stmt::Return(Some(e)) => Self::collect_decl_syms_expr(sa, e, out),
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                for x in v {
                    Self::collect_decl_syms_rec(sa, x, out);
                }
            }
            Stmt::If { cond, then, els } => {
                Self::collect_decl_syms_expr(sa, cond, out);
                Self::collect_decl_syms_rec(sa, sa.get(*then), out);
                if let Some(e) = els {
                    Self::collect_decl_syms_rec(sa, sa.get(*e), out);
                }
            }
            Stmt::Switch { tag, cases } => {
                Self::collect_decl_syms_expr(sa, tag, out);
                for c in cases {
                    Self::collect_decl_syms_rec(sa, &c.body, out);
                }
            }
            Stmt::While { cond, body } => {
                Self::collect_decl_syms_expr(sa, cond, out);
                Self::collect_decl_syms_rec(sa, sa.get(*body), out);
            }
            Stmt::DoWhile { body, cond } => {
                Self::collect_decl_syms_rec(sa, sa.get(*body), out);
                Self::collect_decl_syms_expr(sa, cond, out);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    Self::collect_decl_syms_rec(sa, sa.get(*i), out);
                }
                if let Some(c) = cond {
                    Self::collect_decl_syms_expr(sa, c, out);
                }
                if let Some(s) = step {
                    Self::collect_decl_syms_expr(sa, s, out);
                }
                Self::collect_decl_syms_rec(sa, sa.get(*body), out);
            }
            Stmt::Label { body, .. } => Self::collect_decl_syms_rec(sa, sa.get(*body), out),
            Stmt::InlineAsmExt {
                outputs, inputs, ..
            } => {
                for o in outputs {
                    Self::collect_decl_syms_expr(sa, &o.expr, out);
                }
                for i in inputs {
                    Self::collect_decl_syms_expr(sa, &i.expr, out);
                }
            }
            _ => {}
        }
    }

    pub(super) fn try_inline_general(
        &mut self,
        tidx: usize,
        args: Vec<Expr>,
        frame_next: &mut usize,
    ) -> Option<Expr> {
        if !self.func_general_inlinable_with(&self.funcs[tidx], 16384) {
            return None;
        }
        if !self.funcs[tidx].always_inline && !self.funcs[tidx].is_inline && *frame_next > 1024 {
            return None;
        }
        let (params, body, ret_ty) = {
            let f = &self.funcs[tidx];
            (f.params.clone(), f.body.clone(), f.ret)
        };
        if args.len() != params.len() {
            return None;
        }
        let mut mutated = HashSet::new();
        for st in &body {
            collect_mutated_syms_stmt(&self.stmt_arena, st, &mut mutated);
        }
        let mut map: HashMap<SymId, SymId> = HashMap::new();
        let mut const_map: HashMap<SymId, Expr> = HashMap::new();
        let mut stmts: Vec<Stmt> = Vec::new();
        for (psym, arg) in params.iter().zip(args) {
            let used = body
                .iter()
                .any(|st| stmt_uses_sym(&self.stmt_arena, st, *psym));
            if !used {
                if !self.is_pure_expr(&arg) {
                    stmts.push(Stmt::Expr(arg));
                }
                continue;
            }
            if !mutated.contains(psym)
                && (self.is_sym_const_expr(&arg) || self.const_eval_ice(&arg).is_some())
            {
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
            stmts.push(Stmt::Decl(vec![VarDef {
                sym: temp,
                init: Some(arg),
            }]));
        }
        let mut locals = Vec::new();
        for st in &body {
            Self::collect_decl_syms_rec(&self.stmt_arena, st, &mut locals);
        }
        for lsym in locals {
            if !self.syms[lsym].is_global {
                let ns = self.clone_sym_in_frame(lsym, frame_next);
                map.insert(lsym, ns);
            }
        }
        self.static_counter += 1;
        let inl_tag = self.static_counter;
        let remapped_body: Vec<Stmt> = body
            .into_iter()
            .map(|st| {
                let st = if const_map.is_empty() {
                    st
                } else {
                    subst_rvalue_consts_stmt(&mut self.stmt_arena, st, &const_map)
                };
                let st = self.remap_stmt(st, &map);
                remap_labels_stmt(&mut self.stmt_arena, st, inl_tag)
            })
            .collect();
        let mut folded_body = self.fold_stmt_list(remapped_body);
        fn stmt_has_return(sa: &AstArena<Stmt>, s: &Stmt) -> bool {
            match s {
                Stmt::Return(_) => true,
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    v.iter().any(|x| stmt_has_return(sa, x))
                }
                Stmt::If { then, els, .. } => {
                    stmt_has_return(sa, sa.get(*then))
                        || els.is_some_and(|e| stmt_has_return(sa, sa.get(e)))
                }
                Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_return(sa, &c.body)),
                Stmt::While { body, .. }
                | Stmt::DoWhile { body, .. }
                | Stmt::For { body, .. }
                | Stmt::Label { body, .. } => stmt_has_return(sa, sa.get(*body)),
                _ => false,
            }
        }
        let is_void = matches!(self.ty(ret_ty), Type::Void);
        let last_non_noop = folded_body.iter().rposition(|s| !stmt_is_noop(s));
        if let Some(last_i) = last_non_noop {
            if matches!(folded_body[last_i], Stmt::Return(_))
                && !folded_body[..last_i]
                    .iter()
                    .any(|x| stmt_has_return(&self.stmt_arena, x))
            {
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
                return Some(Expr::StmtExpr {
                    stmts,
                    value: Box::new(value),
                });
            }
        }
        if is_void
            && !folded_body
                .iter()
                .any(|x| stmt_has_return(&self.stmt_arena, x))
        {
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
        let res_sym = if is_void {
            None
        } else {
            let rs = self.alloc_sym_in_frame(self.ty(ret_ty).clone(), frame_next);
            stmts.push(Stmt::Decl(vec![VarDef {
                sym: rs,
                init: None,
            }]));
            Some(rs)
        };
        let end_label = format!("__inl_ret_{}", inl_tag);
        fn rewrite_returns(
            sa: &mut AstArena<Stmt>,
            s: Stmt,
            res_sym: Option<SymId>,
            end_label: &str,
        ) -> Stmt {
            match s {
                Stmt::Return(opt_e) => {
                    let mut seq = Vec::new();
                    if let Some(e) = opt_e {
                        if let Some(rs) = res_sym {
                            seq.push(Stmt::Expr(Expr::Assign(
                                AssignOp::Set,
                                Box::new(Expr::Ident(rs)),
                                Box::new(e),
                            )));
                        } else {
                            seq.push(Stmt::Expr(e));
                        }
                    }
                    seq.push(Stmt::Goto {
                        label: end_label.to_string(),
                    });
                    Stmt::Seq(seq)
                }
                Stmt::Block(v) => Stmt::Block(
                    v.into_iter()
                        .map(|x| rewrite_returns(sa, x, res_sym, end_label))
                        .collect(),
                ),
                Stmt::Seq(v) => Stmt::Seq(
                    v.into_iter()
                        .map(|x| rewrite_returns(sa, x, res_sym, end_label))
                        .collect(),
                ),
                Stmt::If { cond, then, els } => Stmt::If {
                    cond,
                    then: {
                        let s = rewrite_returns(sa, sa.get_cloned(then), res_sym, end_label);
                        sa.alloc(s)
                    },
                    els: els.map(|e| {
                        let s = rewrite_returns(sa, sa.get_cloned(e), res_sym, end_label);
                        sa.alloc(s)
                    }),
                },
                Stmt::While { cond, body } => Stmt::While {
                    cond,
                    body: {
                        let s = rewrite_returns(sa, sa.get_cloned(body), res_sym, end_label);
                        sa.alloc(s)
                    },
                },
                Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                    body: {
                        let s = rewrite_returns(sa, sa.get_cloned(body), res_sym, end_label);
                        sa.alloc(s)
                    },
                    cond,
                },
                Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                } => Stmt::For {
                    init: init.map(|i| {
                        let s = rewrite_returns(sa, sa.get_cloned(i), res_sym, end_label);
                        sa.alloc(s)
                    }),
                    cond,
                    step,
                    body: {
                        let s = rewrite_returns(sa, sa.get_cloned(body), res_sym, end_label);
                        sa.alloc(s)
                    },
                },
                Stmt::Label { name, body } => Stmt::Label {
                    name,
                    body: {
                        let s = rewrite_returns(sa, sa.get_cloned(body), res_sym, end_label);
                        sa.alloc(s)
                    },
                },
                Stmt::Switch { tag, cases } => Stmt::Switch {
                    tag,
                    cases: cases
                        .into_iter()
                        .map(|c| CaseDef {
                            exprs: c.exprs,
                            is_default: c.is_default,
                            body: rewrite_returns(sa, c.body, res_sym, end_label),
                        })
                        .collect(),
                },
                other => other,
            }
        }
        for st in folded_body {
            stmts.push(rewrite_returns(
                &mut self.stmt_arena,
                st,
                res_sym,
                &end_label,
            ));
        }
        stmts.push(Stmt::Label {
            name: end_label,
            body: self.alloc_stmt(Stmt::Empty),
        });
        let value = match res_sym {
            Some(rs) => Expr::Ident(rs),
            None => Expr::Cast(TID_VOID, Box::new(Expr::Int(0))),
        };
        Some(Expr::StmtExpr {
            stmts,
            value: Box::new(value),
        })
    }

    pub(super) fn try_inline_call(
        &mut self,
        tidx: usize,
        args: Vec<Expr>,
        frame_next: &mut usize,
    ) -> Option<Expr> {
        let (params, decl_groups, ret_expr) = {
            let f = &self.funcs[tidx];
            let is_void = matches!(self.ty(f.ret), Type::Void);
            let (decl_slice, ret) = extract_inline_body_for(&self.stmt_arena, &f.body, is_void)?;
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
            let used = decl_groups.iter().any(|g| {
                g.iter().any(|vd| {
                    vd.init
                        .as_ref()
                        .is_some_and(|e| expr_uses_sym(&self.stmt_arena, e, *psym))
                })
            }) || expr_uses_sym(&self.stmt_arena, &ret_expr, *psym);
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
            stmts.push(Stmt::Decl(vec![VarDef {
                sym: temp,
                init: Some(arg),
            }]));
        }
        let mut nested_locals = Vec::new();
        for vd_list in &decl_groups {
            for vd in vd_list {
                if let Some(init) = &vd.init {
                    Self::collect_decl_syms_expr(&self.stmt_arena, init, &mut nested_locals);
                }
            }
        }
        Self::collect_decl_syms_expr(&self.stmt_arena, &ret_expr, &mut nested_locals);
        for lsym in nested_locals {
            if !self.syms[lsym].is_global && !map.contains_key(&lsym) {
                let ns = self.clone_sym_in_frame(lsym, frame_next);
                map.insert(lsym, ns);
            }
        }
        self.static_counter += 1;
        let inl_tag = self.static_counter;
        for vd_list in decl_groups {
            let mut new_vars = Vec::new();
            for vd in vd_list {
                let ns = self.clone_sym_in_frame(vd.sym, frame_next);
                map.insert(vd.sym, ns);
                let init = vd.init.map(|e| {
                    let e = self.remap_expr(e, &map);
                    let e = remap_labels_expr(&mut self.stmt_arena, e, inl_tag);
                    if cmap.is_empty() {
                        e
                    } else {
                        self.subst_const_expr(e, &cmap)
                    }
                });
                new_vars.push(VarDef { sym: ns, init });
            }
            stmts.push(Stmt::Decl(new_vars));
        }
        let value = {
            let v = self.remap_expr(ret_expr, &map);
            let v = remap_labels_expr(&mut self.stmt_arena, v, inl_tag);
            if cmap.is_empty() {
                v
            } else {
                self.subst_const_expr(v, &cmap)
            }
        };
        if stmts.iter().all(stmt_is_noop) {
            Some(value)
        } else {
            Some(Expr::StmtExpr {
                stmts,
                value: Box::new(value),
            })
        }
    }

    pub(super) fn remap_expr(&mut self, e: Expr, map: &HashMap<SymId, SymId>) -> Expr {
        match e {
            Expr::Ident(s) => Expr::Ident(map.get(&s).copied().unwrap_or(s)),
            Expr::BinOp(op, l, r) => Expr::BinOp(
                op,
                Box::new(self.remap_expr(*l, map)),
                Box::new(self.remap_expr(*r, map)),
            ),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(op, Box::new(self.remap_expr(*a, map))),
            Expr::Cast(to, a) => Expr::Cast(to, Box::new(self.remap_expr(*a, map))),
            Expr::Qual(q, a) => Expr::Qual(q, Box::new(self.remap_expr(*a, map))),
            Expr::Cond(a, b, c) => Expr::Cond(
                Box::new(self.remap_expr(*a, map)),
                Box::new(self.remap_expr(*b, map)),
                Box::new(self.remap_expr(*c, map)),
            ),
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => Expr::Call {
                callee: Box::new(self.remap_expr(*callee, map)),
                args: args.into_iter().map(|a| self.remap_expr(a, map)).collect(),
                ret_buf,
            },
            Expr::Assign(op, l, r) => Expr::Assign(
                op,
                Box::new(self.remap_expr(*l, map)),
                Box::new(self.remap_expr(*r, map)),
            ),
            Expr::IncDec { inc, pre, e } => Expr::IncDec {
                inc,
                pre,
                e: Box::new(self.remap_expr(*e, map)),
            },
            Expr::Index(a, b) => Expr::Index(
                Box::new(self.remap_expr(*a, map)),
                Box::new(self.remap_expr(*b, map)),
            ),
            Expr::Field(a, n) => Expr::Field(Box::new(self.remap_expr(*a, map)), n),
            Expr::PtrField(a, n) => Expr::PtrField(Box::new(self.remap_expr(*a, map)), n),
            Expr::Comma(v) => Expr::Comma(v.into_iter().map(|x| self.remap_expr(x, map)).collect()),
            Expr::InitList(es) => Expr::InitList(
                es.into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.remap_expr(en.value, map),
                    })
                    .collect(),
            ),
            Expr::CompoundLit { sym, entries } => Expr::CompoundLit {
                sym,
                entries: entries
                    .into_iter()
                    .map(|en| InitEntry {
                        designator: en.designator,
                        value: self.remap_expr(en.value, map),
                    })
                    .collect(),
            },
            Expr::Sizeof { ty, e } => Expr::Sizeof {
                ty,
                e: e.map(|x| Box::new(self.remap_expr(*x, map))),
            },
            Expr::BuiltinConstP(a) => Expr::BuiltinConstP(Box::new(self.remap_expr(*a, map))),
            Expr::StmtExpr { stmts, value } => Expr::StmtExpr {
                stmts: stmts.into_iter().map(|s| self.remap_stmt(s, map)).collect(),
                value: Box::new(self.remap_expr(*value, map)),
            },
            Expr::ComplexLit { ty, re, im } => Expr::ComplexLit {
                ty,
                re: Box::new(self.remap_expr(*re, map)),
                im: Box::new(self.remap_expr(*im, map)),
            },
            Expr::ComplexPart { imag, e } => Expr::ComplexPart {
                imag,
                e: Box::new(self.remap_expr(*e, map)),
            },
            Expr::AtomicOp {
                kind,
                ptr,
                val,
                expected,
            } => Expr::AtomicOp {
                kind,
                ptr: Box::new(self.remap_expr(*ptr, map)),
                val: val.map(|x| Box::new(self.remap_expr(*x, map))),
                expected: expected.map(|x| Box::new(self.remap_expr(*x, map))),
            },
            Expr::VaArg(ap, ty) => Expr::VaArg(Box::new(self.remap_expr(*ap, map)), ty),
            other => other,
        }
    }

    pub(super) fn remap_stmt(&mut self, s: Stmt, map: &HashMap<SymId, SymId>) -> Stmt {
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
                then: {
                    let __s = self.remap_stmt(self.stmt_ref(then).clone(), map);
                    self.alloc_stmt(__s)
                },
                els: els.map(|e| {
                    let __s = self.remap_stmt(self.stmt_ref(e).clone(), map);
                    self.alloc_stmt(__s)
                }),
            },
            Stmt::While { cond, body } => Stmt::While {
                cond: self.remap_expr(cond, map),
                body: {
                    let __s = self.remap_stmt(self.stmt_ref(body).clone(), map);
                    self.alloc_stmt(__s)
                },
            },
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: {
                    let __s = self.remap_stmt(self.stmt_ref(body).clone(), map);
                    self.alloc_stmt(__s)
                },
                cond: self.remap_expr(cond, map),
            },
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => Stmt::For {
                init: init.map(|i| {
                    let __s = self.remap_stmt(self.stmt_ref(i).clone(), map);
                    self.alloc_stmt(__s)
                }),
                cond: cond.map(|c| self.remap_expr(c, map)),
                step: step.map(|s| self.remap_expr(s, map)),
                body: {
                    let __s = self.remap_stmt(self.stmt_ref(body).clone(), map);
                    self.alloc_stmt(__s)
                },
            },
            Stmt::Switch { tag, cases } => Stmt::Switch {
                tag: self.remap_expr(tag, map),
                cases: cases
                    .into_iter()
                    .map(|c| CaseDef {
                        exprs: c
                            .exprs
                            .into_iter()
                            .map(|e| self.remap_expr(e, map))
                            .collect(),
                        is_default: c.is_default,
                        body: self.remap_stmt(c.body, map),
                    })
                    .collect(),
            },
            Stmt::Return(e) => Stmt::Return(e.map(|x| self.remap_expr(x, map))),
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: {
                    let __s = self.remap_stmt(self.stmt_ref(body).clone(), map);
                    self.alloc_stmt(__s)
                },
            },
            Stmt::Vla {
                sym,
                size,
                elem_size,
            } => Stmt::Vla {
                sym: map.get(&sym).copied().unwrap_or(sym),
                size: self.remap_expr(size, map),
                elem_size,
            },
            Stmt::VlaScope { sp_save, stmts } => Stmt::VlaScope {
                sp_save: map.get(&sp_save).copied().unwrap_or(sp_save),
                stmts: stmts.into_iter().map(|x| self.remap_stmt(x, map)).collect(),
            },
            Stmt::Seq(v) => Stmt::Seq(v.into_iter().map(|x| self.remap_stmt(x, map)).collect()),
            Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                clobbers,
                labels,
            } => Stmt::InlineAsmExt {
                template,
                outputs: outputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.remap_expr(*o.expr, map));
                        o
                    })
                    .collect(),
                inputs: inputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.remap_expr(*o.expr, map));
                        o
                    })
                    .collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    pub(super) fn inline_stmt(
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
                stmts: stmts
                    .into_iter()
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
                then: {
                    let __s =
                        self.inline_stmt(self.stmt_ref(then).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                },
                els: els.map(|e| {
                    let __s =
                        self.inline_stmt(self.stmt_ref(e).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                }),
            },
            Stmt::While { cond, body } => Stmt::While {
                cond: self.inline_expr(cond, caller, targets, frame_next),
                body: {
                    let __s =
                        self.inline_stmt(self.stmt_ref(body).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                },
            },
            Stmt::DoWhile { body, cond } => Stmt::DoWhile {
                body: {
                    let __s =
                        self.inline_stmt(self.stmt_ref(body).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                },
                cond: self.inline_expr(cond, caller, targets, frame_next),
            },
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => Stmt::For {
                init: init.map(|i| {
                    let __s =
                        self.inline_stmt(self.stmt_ref(i).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                }),
                cond: cond.map(|c| self.inline_expr(c, caller, targets, frame_next)),
                step: step.map(|s| self.inline_expr(s, caller, targets, frame_next)),
                body: {
                    let __s =
                        self.inline_stmt(self.stmt_ref(body).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                },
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
                        is_default: c.is_default,
                        body: self.inline_stmt(c.body, caller, targets, frame_next),
                    })
                    .collect(),
            },
            Stmt::Return(e) => {
                Stmt::Return(e.map(|x| self.inline_expr(x, caller, targets, frame_next)))
            }
            Stmt::Label { name, body } => Stmt::Label {
                name,
                body: {
                    let __s =
                        self.inline_stmt(self.stmt_ref(body).clone(), caller, targets, frame_next);
                    self.alloc_stmt(__s)
                },
            },
            Stmt::Vla {
                sym,
                size,
                elem_size,
            } => Stmt::Vla {
                sym,
                size: self.inline_expr(size, caller, targets, frame_next),
                elem_size,
            },
            Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                clobbers,
                labels,
            } => Stmt::InlineAsmExt {
                template,
                outputs: outputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.inline_expr(*o.expr, caller, targets, frame_next));
                        o
                    })
                    .collect(),
                inputs: inputs
                    .into_iter()
                    .map(|mut o| {
                        o.expr = Box::new(self.inline_expr(*o.expr, caller, targets, frame_next));
                        o
                    })
                    .collect(),
                clobbers,
                labels,
            },
            other => other,
        }
    }

    pub(super) fn inline_expr(
        &mut self,
        e: Expr,
        caller: SymId,
        targets: &HashMap<SymId, usize>,
        frame_next: &mut usize,
    ) -> Expr {
        match e {
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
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
                                    let ret_tid = self.funcs[tidx].ret;
                                    let wrap_ret = |p: &Self, e: Expr| {
                                        if matches!(p.ty(ret_tid), Type::Void) {
                                            e
                                        } else {
                                            Expr::Cast(ret_tid, Box::new(e))
                                        }
                                    };
                                    if let Some(done) =
                                        self.try_inline_call(tidx, args.clone(), frame_next)
                                    {
                                        return wrap_ret(self, done);
                                    }
                                    if let Some(done) =
                                        self.try_inline_asm_goto(tidx, &args, frame_next)
                                    {
                                        return wrap_ret(self, done);
                                    }
                                    if let Some(done) =
                                        self.try_inline_general(tidx, args.clone(), frame_next)
                                    {
                                        return wrap_ret(self, done);
                                    }
                                }
                            }
                        }
                    }
                }
                Expr::Call {
                    callee,
                    args,
                    ret_buf,
                }
            }
            Expr::BinOp(op, l, r) => Expr::BinOp(
                op,
                Box::new(self.inline_expr(*l, caller, targets, frame_next)),
                Box::new(self.inline_expr(*r, caller, targets, frame_next)),
            ),
            Expr::UnaryOp(op, a) => Expr::UnaryOp(
                op,
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
            ),
            Expr::Cast(to, a) => Expr::Cast(
                to,
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
            ),
            Expr::Qual(q, a) => Expr::Qual(
                q,
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
            ),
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
            Expr::Field(a, n) => Expr::Field(
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
                n,
            ),
            Expr::PtrField(a, n) => Expr::PtrField(
                Box::new(self.inline_expr(*a, caller, targets, frame_next)),
                n,
            ),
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
            Expr::BuiltinConstP(a) => {
                Expr::BuiltinConstP(Box::new(self.inline_expr(*a, caller, targets, frame_next)))
            }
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
            Expr::AtomicOp {
                kind,
                ptr,
                val,
                expected,
            } => Expr::AtomicOp {
                kind,
                ptr: Box::new(self.inline_expr(*ptr, caller, targets, frame_next)),
                val: val.map(|x| Box::new(self.inline_expr(*x, caller, targets, frame_next))),
                expected: expected
                    .map(|x| Box::new(self.inline_expr(*x, caller, targets, frame_next))),
            },
            Expr::VaArg(ap, ty) => Expr::VaArg(
                Box::new(self.inline_expr(*ap, caller, targets, frame_next)),
                ty,
            ),
            other => other,
        }
    }

    /// Reject member accesses on a fully-known struct/union that name a
    /// nonexistent field. Without this the compiler silently used offset 0.
    pub(super) fn record_file_decl(
        &mut self,
        name: &str,
        is_static: bool,
        is_extern: bool,
        ty: &Type,
    ) -> Result<(), String> {
        if let Some((prev_static, _prev_extern, prev_ty)) = self.file_linkage.get(name).cloned() {
            if is_static && !prev_static {
                return Err(format!(
                    "static declaration of '{}' follows non-static declaration",
                    name
                ));
            }
            if !is_static
                && !is_extern
                && prev_static
                && !(self.std_mode.is_gnu() && matches!(ty, Type::Func { .. }))
            {
                return Err(format!(
                    "non-static declaration of '{}' follows static declaration",
                    name
                ));
            }
            if !self.decls_compatible(self.ty(prev_ty), ty) {
                return Err(format!("conflicting types for '{}'", name));
            }
        } else {
            let tid = self.intern_ty(ty.clone());
            self.file_linkage
                .insert(name.to_string(), (is_static, is_extern, tid));
        }
        Ok(())
    }

    pub(super) fn decls_compatible(&self, a: &Type, b: &Type) -> bool {
        let a = self.resolve_ty(a);
        let b = self.resolve_ty(b);
        match (&a, &b) {
            (
                Type::Func {
                    ret: r1,
                    params: p1,
                    varargs: v1,
                },
                Type::Func {
                    ret: r2,
                    params: p2,
                    varargs: v2,
                },
            ) => {
                if !self.decls_compatible(r1, r2) {
                    return false;
                }
                if (p1.is_empty() && !*v1) || (p2.is_empty() && !*v2) {
                    return true;
                }
                *v1 == *v2
                    && p1.len() == p2.len()
                    && p1
                        .iter()
                        .zip(p2.iter())
                        .all(|(x, y)| self.decls_compatible(x, y))
            }
            (Type::Array(e1, n1), Type::Array(e2, n2)) => {
                self.decls_compatible(e1, e2) && (n1.is_none() || n2.is_none() || n1 == n2)
            }
            (Type::Ptr(x), Type::Ptr(y)) => self.decls_compatible(x, y),
            (
                Type::Struct {
                    name: n1,
                    is_union: u1,
                    ..
                },
                Type::Struct {
                    name: n2,
                    is_union: u2,
                    ..
                },
            ) => u1 == u2 && (n1 == n2 || n1.is_none() || n2.is_none()),
            (Type::Atomic(x), Type::Atomic(y)) => self.decls_compatible(x, y),
            _ => a == b,
        }
    }

    pub(super) fn check_program(&self) -> Result<(), String> {
        for f in &self.funcs {
            if !self.syms[f.sym].defined {
                continue;
            }
            let ret_ty = self.resolve_ty(self.ty(f.ret));
            for s in &f.body {
                self.check_stmt(s, &ret_ty)
                    .map_err(|e| format!("in '{}': {}", f.name, e))?;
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

    pub(super) fn check_vla_gotos(&self, body: &[Stmt]) -> Result<(), String> {
        let mut labels: HashMap<String, Vec<usize>> = HashMap::new();
        let mut gotos: Vec<(String, Vec<usize>)> = Vec::new();
        let mut next_vla = 1usize;
        fn walk(
            sa: &AstArena<Stmt>,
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
                        walk(sa, x, path, next_vla, labels, gotos);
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
                    walk(sa, sa.get(*body), path, next_vla, labels, gotos);
                }
                Stmt::Goto { label } => {
                    gotos.push((label.clone(), path.clone()));
                }
                Stmt::If { then, els, .. } => {
                    walk(sa, sa.get(*then), path, next_vla, labels, gotos);
                    if let Some(e) = els {
                        walk(sa, sa.get(*e), path, next_vla, labels, gotos);
                    }
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
                    walk(sa, sa.get(*body), path, next_vla, labels, gotos);
                }
                Stmt::For { init, body, .. } => {
                    let saved = path.len();
                    if let Some(i) = init {
                        walk(sa, sa.get(*i), path, next_vla, labels, gotos);
                    }
                    walk(sa, sa.get(*body), path, next_vla, labels, gotos);
                    path.truncate(saved);
                }
                Stmt::Switch { cases, .. } => {
                    for c in cases {
                        walk(sa, &c.body, path, next_vla, labels, gotos);
                    }
                }
                _ => {}
            }
        }
        let mut path = Vec::new();
        for s in body {
            walk(
                &self.stmt_arena,
                s,
                &mut path,
                &mut next_vla,
                &mut labels,
                &mut gotos,
            );
        }
        for (target, gpath) in gotos {
            if let Some(lpath) = labels.get(&target) {
                if lpath.iter().any(|id| !gpath.contains(id)) {
                    return Err(format!(
                        "cannot jump into scope of variably modified type at label '{}'",
                        target
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_stmt(&self, s: &Stmt, ret_ty: &Type) -> Result<(), String> {
        match s {
            Stmt::Empty
            | Stmt::Loc { .. }
            | Stmt::Break
            | Stmt::Continue
            | Stmt::Goto { .. }
            | Stmt::InlineAsm(_) => Ok(()),
            Stmt::GotoExpr(e) => self.check_expr(e),
            Stmt::InlineAsmExt {
                outputs, inputs, ..
            } => {
                for op in outputs.iter().chain(inputs.iter()) {
                    self.check_expr(&op.expr)?;
                }
                Ok(())
            }
            Stmt::CaseLabel(Some(e)) => self.check_expr(e),
            Stmt::CaseLabel(None) => Ok(()),
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                for s in v {
                    self.check_stmt(s, ret_ty)?;
                }
                Ok(())
            }
            Stmt::Expr(e) => self.check_expr_in(e, ret_ty),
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
                self.check_stmt(self.stmt_ref(*then), ret_ty)?;
                if let Some(e) = els {
                    self.check_stmt(self.stmt_ref(*e), ret_ty)?;
                }
                Ok(())
            }
            Stmt::While { cond, body } => {
                self.check_expr(cond)?;
                self.check_stmt(self.stmt_ref(*body), ret_ty)
            }
            Stmt::DoWhile { body, cond } => {
                self.check_stmt(self.stmt_ref(*body), ret_ty)?;
                self.check_expr(cond)
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.check_stmt(self.stmt_ref(*i), ret_ty)?;
                }
                if let Some(c) = cond {
                    self.check_expr(c)?;
                }
                if let Some(st) = step {
                    self.check_expr(st)?;
                }
                self.check_stmt(self.stmt_ref(*body), ret_ty)
            }
            Stmt::Switch { tag, cases } => {
                self.check_expr(tag)?;
                let tt = self.resolve_ty(&self.expr_type(tag));
                if !crate::ast::is_int_ty(&tt) {
                    return Err(format!(
                        "statement requires expression of integer type ('{}' invalid)",
                        ty_label(&tt)
                    ));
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
            Stmt::Label { body, .. } => self.check_stmt(self.stmt_ref(*body), ret_ty),
            Stmt::Vla { size, .. } => self.check_expr(size),
        }
    }

    pub(super) fn is_lvalue_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => !matches!(self.resolve_ty(self.sym_ty(*sym)), Type::Func { .. }),
            Expr::UnaryOp(UnOp::Deref, _) | Expr::Index(..) | Expr::PtrField(..) => true,
            Expr::Field(base, _) | Expr::ComplexPart { e: base, .. } => self.is_lvalue_expr(base),
            Expr::Qual(_, inner) => self.is_lvalue_expr(inner),
            Expr::CompoundLit { .. } => true,
            _ => false,
        }
    }

    pub(super) fn is_bitfield_expr(&self, e: &Expr) -> bool {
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

    pub(super) fn check_assign_types(
        &self,
        dst: &Type,
        src: &Type,
        _rhs: &Expr,
    ) -> Result<(), String> {
        let d = self.resolve_ty(dst);
        let s = self.resolve_ty(src);
        if matches!(d, Type::Void) || matches!(s, Type::Void) {
            return Err(format!(
                "incompatible types assigning '{}' to '{}'",
                ty_label(&s),
                ty_label(&d)
            ));
        }
        if let Type::Struct {
            name: dn,
            is_union: du,
            fields: df,
            ..
        } = &d
        {
            match &s {
                Type::Struct {
                    name: sn,
                    is_union: su,
                    ..
                } if du == su && (dn == sn || dn.is_none() || sn.is_none()) => return Ok(()),
                _ => {
                    if *du {
                        if let (Some(un), Some(fl)) = (dn, df) {
                            if self.transparent_unions.contains(un)
                                && fl
                                    .iter()
                                    .any(|f| self.check_assign_types(&f.ty, &s, _rhs).is_ok())
                            {
                                return Ok(());
                            }
                        }
                    }
                    return Err(format!(
                        "assigning to '{}' from incompatible type '{}'",
                        ty_label(&d),
                        ty_label(&s)
                    ));
                }
            }
        }
        if matches!(s, Type::Struct { .. }) {
            return Err(format!(
                "assigning to '{}' from incompatible type '{}'",
                ty_label(&d),
                ty_label(&s)
            ));
        }
        Ok(())
    }

    pub(super) fn check_expr(&self, e: &Expr) -> Result<(), String> {
        self.check_expr_in(e, &Type::Void)
    }

    fn check_expr_in(&self, e: &Expr, ret_ty: &Type) -> Result<(), String> {
        match e {
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::Float(_)
            | Expr::Char(_)
            | Expr::DecimalLit { .. }
            | Expr::F80Lit(_)
            | Expr::Str(_)
            | Expr::LabelAddr { .. }
            | Expr::WStr(..)
            | Expr::Ident(_)
            | Expr::VaEnd(_) => Ok(()),
            Expr::Call { callee, args, .. } => {
                self.check_expr(callee)?;
                for a in args {
                    self.check_expr(a)?;
                }
                let ct = self.resolve_ty(&self.expr_type(callee));
                let fty = match &ct {
                    Type::Func { .. } => Some(&ct),
                    Type::Ptr(inner) if matches!(inner.as_ref(), Type::Func { .. }) => {
                        Some(inner.as_ref())
                    }
                    _ => None,
                };
                if let Some(Type::Func { params, .. }) = fty {
                    for (a, p) in args.iter().zip(params.iter()) {
                        let at = self.resolve_ty(&self.expr_type(a));
                        let rp = self.resolve_ty(p);
                        if let Type::Struct {
                            name: Some(un),
                            is_union: true,
                            fields: Some(fl),
                            ..
                        } = &rp
                        {
                            if self.transparent_unions.contains(un)
                                && fl
                                    .iter()
                                    .any(|f| self.check_assign_types(&f.ty, &at, a).is_ok())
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
                    BinOp::Mul
                    | BinOp::Div
                    | BinOp::Mod
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr => {
                        if is_ptr(&lt) || is_ptr(&rt) {
                            return Err(format!(
                                "invalid operands to binary expression ('{}' and '{}')",
                                ty_label(&lt),
                                ty_label(&rt)
                            ));
                        }
                    }
                    BinOp::Add => {
                        if is_ptr(&lt) && is_ptr(&rt) {
                            return Err("invalid operands to binary '+' (have two pointers)".into());
                        }
                        if (is_ptr(&lt) && !crate::ast::is_int_ty(&rt))
                            || (is_ptr(&rt) && !crate::ast::is_int_ty(&lt))
                        {
                            return Err(format!(
                                "invalid operands to binary '+' ('{}' and '{}')",
                                ty_label(&lt),
                                ty_label(&rt)
                            ));
                        }
                    }
                    BinOp::Sub => {
                        if is_ptr(&rt) && !is_ptr(&lt) {
                            return Err(
                                "invalid operands to binary '-' (integer minus pointer)".into()
                            );
                        }
                        if is_ptr(&lt) && !is_ptr(&rt) && !crate::ast::is_int_ty(&rt) {
                            return Err(format!(
                                "invalid operands to binary '-' ('{}' and '{}')",
                                ty_label(&lt),
                                ty_label(&rt)
                            ));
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
                        if !matches!(
                            at,
                            Type::Ptr(_) | Type::Array(..) | Type::Vla(..) | Type::Func { .. }
                        ) {
                            return Err(format!(
                                "indirection requires pointer operand ('{}' invalid)",
                                ty_label(&at)
                            ));
                        }
                    }
                    UnOp::Addr => {
                        if !self.is_lvalue_expr(a)
                            && !matches!(at, Type::Func { .. } | Type::Array(..))
                        {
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
                    return Err(format!(
                        "cannot increment/decrement value of type '{}'",
                        ty_label(&et)
                    ));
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
                    return Err(format!(
                        "array or function type '{}' is not assignable",
                        ty_label(&lt)
                    ));
                }
                let rt = self.resolve_ty(&self.expr_type(r));
                self.check_assign_types(&lt, &rt, r)?;
                Ok(())
            }
            Expr::Cast(_, a) | Expr::Qual(_, a) => self.check_expr(a),
            Expr::Cond(a, b, c) => {
                self.check_expr(a)?;
                self.check_expr(b)?;
                self.check_expr(c)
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
                    if self.resolve_struct(&target_ty).is_none_or(|fs| {
                        fs.is_empty() && matches!(target_ty, Type::Struct { fields: None, .. })
                    }) {
                        return Err(format!(
                            "invalid application of 'sizeof' to an incomplete type '{}'",
                            ty_label(&target_ty)
                        ));
                    }
                }
                if matches!(target_ty, Type::Array(_, None)) {
                    return Err(format!(
                        "invalid application of 'sizeof' to an incomplete type '{}'",
                        ty_label(&target_ty)
                    ));
                }
                Ok(())
            }
            Expr::Index(a, b) => {
                self.check_expr(a)?;
                self.check_expr(b)
            }
            Expr::Field(base, name) | Expr::PtrField(base, name) => {
                self.check_expr(base)?;
                let bt = self.expr_type(base);
                let st = match &bt {
                    Type::Struct { .. } => Some(bt.clone()),
                    Type::Ptr(inner) if matches!(inner.as_ref(), Type::Struct { .. }) => {
                        Some((**inner).clone())
                    }
                    _ => None,
                };
                if let Some(st) = st {
                    if self.resolve_struct(&st).is_some()
                        && self.find_field_meta(&st, name).is_none()
                    {
                        return Err(format!("no member named '{}' in '{}'", name, ty_label(&st)));
                    }
                }
                Ok(())
            }
            Expr::Comma(v) => {
                for e in v {
                    self.check_expr(e)?;
                }
                Ok(())
            }
            Expr::InitList(entries) | Expr::CompoundLit { entries, .. } => {
                for ent in entries {
                    self.check_expr(&ent.value)?;
                }
                Ok(())
            }
            Expr::VaStart { ap, .. } => self.check_expr(ap),
            Expr::VaArg(a, _) => self.check_expr(a),
            Expr::VaCopy { dst, src, .. } => {
                self.check_expr(dst)?;
                self.check_expr(src)
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts {
                    self.check_stmt(s, ret_ty)?;
                }
                self.check_expr_in(value, ret_ty)
            }
            Expr::ComplexLit { re, im, .. } => {
                self.check_expr(re)?;
                self.check_expr(im)
            }
            Expr::ComplexPart { e, .. } => self.check_expr(e),
            Expr::AtomicOp {
                ptr, val, expected, ..
            } => {
                self.check_expr(ptr)?;
                if let Some(v) = val {
                    self.check_expr(v)?;
                }
                if let Some(x) = expected {
                    self.check_expr(x)?;
                }
                Ok(())
            }
            Expr::BuiltinConstP(a) => self.check_expr(a),
        }
    }

    pub(super) fn canon_const(v: i64, ty: &Type) -> i64 {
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

    pub(super) fn promoted_const_ty(t: &Type) -> Type {
        match t {
            Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
            other => other.clone(),
        }
    }

    pub(super) fn common_const_ty(a: &Type, b: &Type) -> Type {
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

    pub(super) fn const_is_signed_ty(ty: &Type) -> bool {
        matches!(
            ty,
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
        ) || matches!(ty, Type::BitInt(_, true))
    }

    /// Integer types whose values do not fit the i64 of `const_eval`:
    /// `__int128`/`unsigned __int128` and `_BitInt(N)` with N > 64.
    pub(super) fn is_wide_const_ty(ty: &Type) -> bool {
        matches!(ty, Type::I128 | Type::U128)
            || matches!(ty, Type::BitInt(bits, _) if *bits > 64)
            || matches!(ty, Type::Atomic(e) if Self::is_wide_const_ty(e))
    }

    /// `canon_const` at 128-bit width (wide types keep all their bits).
    pub(super) fn canon_const128(v: i128, ty: &Type) -> i128 {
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
    pub(super) fn wide_common_ty(a: &Type, b: &Type) -> Type {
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
            Expr::Ident(sym) => self
                .syms
                .get(*sym)
                .and_then(|s| s.const_value)
                .map(|v| v as i128),
            Expr::Cast(to, inner) => {
                let to_ty = self.ty(*to);
                if matches!(
                    to_ty,
                    Type::F32
                        | Type::F64
                        | Type::F80
                        | Type::Ptr(_)
                        | Type::Struct { .. }
                        | Type::Array(..)
                        | Type::Func { .. }
                ) {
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
                    Some(if matches!(rt, Type::Void) {
                        1
                    } else {
                        self.type_size(&rt)
                    } as i128)
                } else if let Some(Expr::Str(s)) = e.as_deref() {
                    Some((s.len() + 1) as i128)
                } else if let Some(inner) = e {
                    let rt = self.resolve_ty(&self.expr_type(inner));
                    Some(if matches!(rt, Type::Void) {
                        1
                    } else {
                        self.type_size(&rt)
                    } as i128)
                } else {
                    None
                }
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
                            if (cy as u128) == 0 {
                                return None;
                            }
                            ((cx as u128) / (cy as u128)) as i128
                        } else {
                            if cy == 0 {
                                return None;
                            }
                            cx.wrapping_div(cy)
                        }
                    }
                    BinOp::Mod => {
                        if unsigned {
                            if (cy as u128) == 0 {
                                return None;
                            }
                            ((cx as u128) % (cy as u128)) as i128
                        } else {
                            if cy == 0 {
                                return None;
                            }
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
                if self.const_truthy(c)? {
                    self.const_eval_i128(a)
                } else {
                    self.const_eval_i128(b)
                }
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
            Expr::Ident(sym) => self
                .syms
                .get(*sym)
                .and_then(|s| s.const_value)
                .map(|v| v as f64),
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
                        return Some(if self.const_truthy(a)? && self.const_truthy(b)? {
                            1.0
                        } else {
                            0.0
                        });
                    }
                    BinOp::LogOr => {
                        return Some(if self.const_truthy(a)? || self.const_truthy(b)? {
                            1.0
                        } else {
                            0.0
                        });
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
                if self.const_truthy(c)? {
                    self.const_eval_f64(a)
                } else {
                    self.const_eval_f64(b)
                }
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
    pub(super) fn eval_const_bit_builtin(&self, callee: &Expr, args: &[Expr]) -> Option<i64> {
        let Expr::Ident(fsym) = callee else {
            return None;
        };
        if args.len() != 1 {
            return None;
        }
        let name = self.syms[*fsym].name.as_str();
        let wide = match name {
            "__crusty_clz64" | "__crusty_ctz64" | "__crusty_popcnt64" => true,
            "__crusty_clz32" | "__crusty_ctz32" | "__crusty_popcnt32" => false,
            _ => return None,
        };
        let v = self.const_eval_ice(&args[0])?;
        let ans = if name.contains("popcnt") {
            if wide {
                (v as u64).count_ones()
            } else {
                (v as u32).count_ones()
            }
        } else if name.contains("ctz") {
            if wide {
                (v as u64).trailing_zeros()
            } else {
                (v as u32).trailing_zeros()
            }
        } else {
            if wide {
                (v as u64).leading_zeros()
            } else {
                (v as u32).leading_zeros()
            }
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
            Expr::Index(base, idx) => {
                let i = self.const_eval(idx)?;
                if i < 0 {
                    return None;
                }
                let iu = i as usize;
                let mut b = base.as_ref();
                while let Expr::Qual(_, inner) = b {
                    b = inner.as_ref();
                }
                let Expr::Ident(sym) = b else {
                    return None;
                };
                let sty = self.resolve_ty(self.ty(self.syms[*sym].ty));
                let Type::Array(_, _) = sty else {
                    return None;
                };
                fn qnode_is_const_array(q: &crate::ast::QNode) -> bool {
                    q.quals.is_const || q.inner.as_deref().is_some_and(qnode_is_const_array)
                }
                if !qnode_is_const_array(&self.syms[*sym].qnode)
                    && !self.constexpr_syms.contains(sym)
                {
                    return None;
                }
                let g = self
                    .globals
                    .iter()
                    .rev()
                    .find(|g| g.sym == *sym && g.init.is_some())?;
                let Some(Expr::InitList(entries)) = &g.init else {
                    return None;
                };
                let mut cur_idx = 0usize;
                let mut found: Option<&Expr> = None;
                for ent in entries {
                    if ent.designator.is_empty() {
                        if cur_idx == iu {
                            found = Some(&ent.value);
                        }
                        cur_idx += 1;
                    } else if ent.designator.len() == 1 {
                        if let crate::ast::DesignatorStep::Index(di) = ent.designator[0] {
                            if di == iu {
                                found = Some(&ent.value);
                            }
                            cur_idx = di + 1;
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                match found {
                    Some(v) => self.const_eval(v),
                    None => Some(0),
                }
            }
            Expr::PtrField(ptr, fname) => {
                let mut p = ptr.as_ref();
                loop {
                    match p {
                        Expr::Cast(_, inner) | Expr::Qual(_, inner) => p = inner.as_ref(),
                        Expr::UnaryOp(UnOp::Addr, inner) => {
                            let tmp = Expr::Field(inner.clone(), fname.clone());
                            return self.const_eval(&tmp);
                        }
                        _ => return None,
                    }
                }
            }
            Expr::Field(base, fname) => {
                let mut b = base.as_ref();
                while let Expr::Qual(_, inner) = b {
                    b = inner.as_ref();
                }
                let Expr::Index(arr, idx) = b else {
                    return None;
                };
                let i = self.const_eval(idx)?;
                if i < 0 {
                    return None;
                }
                let iu = i as usize;
                let mut ab = arr.as_ref();
                while let Expr::Qual(_, inner) = ab {
                    ab = inner.as_ref();
                }
                let Expr::Ident(sym) = ab else {
                    return None;
                };
                fn qnode_is_const_deep(q: &crate::ast::QNode) -> bool {
                    q.quals.is_const || q.inner.as_deref().is_some_and(qnode_is_const_deep)
                }
                if !qnode_is_const_deep(&self.syms[*sym].qnode)
                    && !self.constexpr_syms.contains(sym)
                {
                    return None;
                }
                let g = self
                    .globals
                    .iter()
                    .rev()
                    .find(|g| g.sym == *sym && g.init.is_some())?;
                let Some(Expr::InitList(entries)) = &g.init else {
                    return None;
                };
                let mut cur_idx = 0usize;
                let mut elem_expr: Option<&Expr> = None;
                for ent in entries {
                    if ent.designator.is_empty() {
                        if cur_idx == iu {
                            elem_expr = Some(&ent.value);
                        }
                        cur_idx += 1;
                    } else if ent.designator.len() == 1 {
                        if let crate::ast::DesignatorStep::Index(di) = ent.designator[0] {
                            if di == iu {
                                elem_expr = Some(&ent.value);
                            }
                            cur_idx = di + 1;
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                let Some(Expr::InitList(sentries)) = elem_expr else {
                    return if elem_expr.is_none() { Some(0) } else { None };
                };
                let st_ty = self.resolve_ty(&self.expr_type(b));
                let target_fidx = if let Type::Struct {
                    fields: Some(fields),
                    is_union: false,
                    ..
                } = &st_ty
                {
                    fields.iter().position(|f| f.name == *fname)
                } else {
                    None
                };
                let mut fpos = 0usize;
                let mut fval: Option<&Expr> = None;
                for se in sentries {
                    if se.designator.is_empty() {
                        if target_fidx == Some(fpos) {
                            fval = Some(&se.value);
                        }
                        fpos += 1;
                    } else if se.designator.len() == 1 {
                        if let crate::ast::DesignatorStep::Field(ref fnm) = se.designator[0] {
                            if fnm == fname {
                                fval = Some(&se.value);
                            }
                            if let Type::Struct {
                                fields: Some(fields),
                                is_union: false,
                                ..
                            } = &st_ty
                            {
                                if let Some(p) = fields.iter().position(|f| f.name == *fnm) {
                                    fpos = p + 1;
                                }
                            }
                        }
                    }
                }
                match fval {
                    Some(v) => self.const_eval(v),
                    None => Some(0),
                }
            }
            Expr::Cast(to, inner) => {
                let rto = self.resolve_ty(self.ty(*to));
                if Self::is_wide_const_ty(&rto) {
                    return self.const_eval_i128(e).map(|v| v as i64);
                }
                let v = self.const_eval(inner)?;
                match &rto {
                    Type::I8
                    | Type::U8
                    | Type::I16
                    | Type::U16
                    | Type::I32
                    | Type::U32
                    | Type::I64
                    | Type::U64
                    | Type::Bool
                    | Type::BitInt(..) => Some(Self::canon_const(v, &rto)),
                    _ => Some(v),
                }
            }
            Expr::Qual(_, inner) => self.const_eval(inner),
            Expr::StmtExpr { stmts, value } if stmts.iter().all(stmt_is_noop) => {
                self.const_eval(value)
            }
            Expr::Call {
                callee,
                args,
                ret_buf,
            } if ret_buf.is_none() => {
                if let Some(v) = self.eval_const_bit_builtin(callee, args) {
                    return Some(v);
                }
                if self.cxx_mode {
                    if let Expr::Ident(fsym) = callee.as_ref() {
                        if let Some(&fidx) = self.cxx_constexpr_fns.get(fsym) {
                            let mut cargs = Vec::with_capacity(args.len());
                            for a in args {
                                cargs.push(self.const_eval(a)?);
                            }
                            return self.cxx_eval_constexpr_fn(fidx, &cargs, 0);
                        }
                    }
                }
                None
            }
            Expr::BuiltinConstP(a) => {
                if self.eval_builtin_const_p {
                    Some(
                        if self.const_eval_ice(a).is_some() || self.const_eval_f64(a).is_some() {
                            1
                        } else {
                            0
                        },
                    )
                } else {
                    None
                }
            }
            Expr::Sizeof { ty, e } => {
                if let Some(t) = ty {
                    let rt = self.resolve_ty(self.ty(*t));
                    if crate::ast::type_has_vla(&rt) {
                        None
                    } else {
                        Some(if matches!(rt, Type::Void) {
                            1
                        } else {
                            self.type_size(&rt)
                        } as i64)
                    }
                } else if let Some(Expr::Str(s)) = e.as_deref() {
                    Some((s.len() + 1) as i64)
                } else if let Some(inner) = e {
                    let rt = self.resolve_ty(&self.expr_type(inner));
                    if crate::ast::type_has_vla(&rt) {
                        None
                    } else {
                        Some(if matches!(rt, Type::Void) {
                            1
                        } else {
                            self.type_size(&rt)
                        } as i64)
                    }
                } else {
                    None
                }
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
                        return Some(if self.const_eval(a)? != 0 && self.const_eval(b)? != 0 {
                            1
                        } else {
                            0
                        });
                    }
                    BinOp::LogOr => {
                        return Some(if self.const_eval(a)? != 0 || self.const_eval(b)? != 0 {
                            1
                        } else {
                            0
                        });
                    }
                    _ => {}
                }
                if matches!(op, BinOp::Eq | BinOp::Ne)
                    && ((self.is_nonnull_static_addr(a) && self.const_eval(b) == Some(0))
                        || (self.is_nonnull_static_addr(b) && self.const_eval(a) == Some(0)))
                {
                    return Some(if *op == BinOp::Ne { 1 } else { 0 });
                }
                // Wide operands (__int128, _BitInt>64): values do not fit
                // i64, so evaluate in i128 and keep the low 64 bits (exact
                // for comparisons and for casts to narrower types).
                if Self::is_wide_const_ty(&self.expr_type(a))
                    || Self::is_wide_const_ty(&self.expr_type(b))
                {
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
                        Type::I8
                            | Type::I16
                            | Type::I32
                            | Type::I64
                            | Type::U8
                            | Type::U16
                            | Type::U32
                            | Type::U64
                            | Type::Bool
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
                    BinOp::Div => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_div(y)
                    }
                    BinOp::Mod => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_rem(y)
                    }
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
                if self.const_truthy(c)? {
                    self.const_eval(a)
                } else {
                    self.const_eval(b)
                }
            }
            _ => None,
        }
    }

    /// Is `e` a constant expression usable to initialize a C23 `constexpr`
    /// object (integer/float literals, constexpr objects, sizeof,
    /// addresses of static-storage objects, arithmetic over constants)?
    pub(super) fn is_constant_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::Char(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::LabelAddr { .. } => true,
            Expr::Ident(sym) => {
                self.constexpr_syms.contains(sym)
                    || self
                        .syms
                        .get(*sym)
                        .map(|s| s.const_value.is_some())
                        .unwrap_or(false)
            }
            Expr::Cast(_, a) | Expr::Qual(_, a) => self.is_constant_expr(a),
            Expr::BuiltinConstP(_) => true,
            Expr::Sizeof { ty, e } => {
                if let Some(t) = ty {
                    !crate::ast::type_has_vla(self.ty(*t))
                } else if let Some(x) = e {
                    !crate::ast::type_has_vla(&self.expr_type(x))
                } else {
                    true
                }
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

    pub(super) fn is_address_constant(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(sym) => self.syms.get(*sym).map(|s| s.is_global).unwrap_or(false),
            Expr::Str(_) => true,
            _ => false,
        }
    }

    pub(super) fn is_null_const(&self, e: &Expr) -> bool {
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
    pub(super) fn check_constexpr_init(&self, ty: &Type, e: &Expr) -> Result<(), String> {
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
            Type::Struct {
                fields: Some(fields),
                ..
            } => {
                if let Expr::InitList(entries) = e {
                    let mut idx = 0usize;
                    for en in entries {
                        let fty = match en.designator.first() {
                            Some(DesignatorStep::Field(n)) => {
                                fields.iter().find(|f| &f.name == n).map(|f| f.ty.clone())
                            }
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

    pub(super) fn check_constexpr_target(&self, e: &Expr, what: &str) -> Result<(), String> {
        if let Expr::Ident(sym) = e {
            if self.constexpr_syms.contains(sym) {
                return Err(format!(
                    "{} of read-only variable '{}'",
                    what, self.syms[*sym].name
                ));
            }
        }
        let q = self.expr_qnode(e);
        if q.quals.is_const {
            if let Expr::Ident(sym) = e {
                return Err(format!(
                    "{} of read-only variable '{}'",
                    what, self.syms[*sym].name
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
    pub(super) fn deduce_auto_ty(&self, init: &Expr) -> Type {
        match self.expr_type(init) {
            Type::Array(elem, _) | Type::Vla(elem, _) => Type::Ptr(elem),
            t @ Type::Func { .. } => Type::Ptr(std::rc::Rc::new(t)),
            other => other,
        }
    }

    pub(super) fn skip_parens(&mut self) -> Result<(), String> {
        self.expect_punct("(")?;
        let mut depth = 1;
        while depth > 0 {
            if self.at_end() {
                return Err("unbalanced parens".into());
            }
            if self.is_punct("(") {
                depth += 1;
            }
            if self.is_punct(")") {
                depth -= 1;
            }
            self.advance();
        }
        Ok(())
    }
}
