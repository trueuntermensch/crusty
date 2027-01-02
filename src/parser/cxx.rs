// src/parser/cxx.rs - C++ namespaces, qualified lookup, ADL, references, scoped enums, constexpr/consteval
use super::*;

impl Parser {
    /// Qualifies `name` with the active namespace stack if non-empty.
    pub(super) fn cxx_qual_name(&self, name: &str) -> String {
        if self.ns_stack.is_empty() {
            name.to_string()
        } else {
            format!("{}::{}", self.ns_stack.join("::"), name)
        }
    }

    /// Linker symbol name for a top-level C++ entity (respects `extern "C"`).
    pub(super) fn cxx_link_name(&self, name: &str) -> String {
        if !self.cxx_mode || self.ns_stack.is_empty() || self.last_extern_c {
            name.to_string()
        } else {
            format!("__cxx_{}__{}", self.ns_stack.join("__"), name)
        }
    }

    /// Registers a `SymId` under its namespace-qualified name in `scopes[0]`
    /// so `A::B::name` and `using namespace A::B;` can resolve it.
    pub(super) fn cxx_register_ns_sym(&mut self, short_name: &str, id: SymId) {
        if !self.cxx_mode || self.ns_stack.is_empty() || short_name.is_empty() {
            return;
        }
        let qname = self.cxx_qual_name(short_name);
        if let Some(g) = self.scopes.first_mut() {
            g.insert(qname, id);
        }
    }

    /// Resolves namespace aliases on a namespace path string (e.g. `"X::Y"` -> `"A::B::Y"`).
    pub(super) fn cxx_resolve_ns_alias(&self, ns_path: &str) -> String {
        if let Some(target) = self.ns_aliases.get(ns_path) {
            return target.clone();
        }
        // Check prefix alias: e.g. `X::Sub` where `X = A::B` -> `A::B::Sub`.
        if let Some((head, tail)) = ns_path.split_once("::") {
            if let Some(target) = self.ns_aliases.get(head) {
                return format!("{}::{}", target, tail);
            }
        }
        ns_path.to_string()
    }

    /// Parses a `namespace` declaration:
    /// - `namespace A::B { ... }` / `inline namespace A { ... }` / `namespace { ... }`
    /// - `namespace X = A::B;`
    pub(super) fn parse_cxx_namespace(&mut self) -> Result<(), String> {
        self.advance(); // `namespace`
        let mut pushed;
        if self.is_punct("{") {
            // Anonymous namespace: unique internal prefix.
            self.static_counter += 1;
            let anon = format!("__anon_ns_{}", self.static_counter);
            self.ns_stack.push(anon);
            self.namespaces.insert(self.ns_stack.join("::"));
            pushed = 1;
        } else {
            let first = self.expect_ident()?;
            if self.is_punct("=") {
                // Namespace alias: `namespace X = A::B;`
                self.advance();
                let mut rhs = Vec::new();
                if self.is_scope_op() {
                    self.pos += 2;
                }
                rhs.push(self.expect_ident()?);
                while self.is_scope_op() {
                    self.pos += 2;
                    rhs.push(self.expect_ident()?);
                }
                self.expect_punct(";")?;
                let target = self.cxx_resolve_ns_alias(&rhs.join("::"));
                let alias_key = self.cxx_qual_name(&first);
                self.ns_aliases.insert(alias_key, target);
                return Ok(());
            }
            self.ns_stack.push(first);
            self.namespaces.insert(self.ns_stack.join("::"));
            pushed = 1;
            while self.is_scope_op() {
                self.pos += 2;
                let seg = self.expect_ident()?;
                self.ns_stack.push(seg);
                self.namespaces.insert(self.ns_stack.join("::"));
                pushed += 1;
            }
        }
        self.expect_punct("{")?;
        self.scopes.push(HashMap::new());
        self.using_namespaces.push(Vec::new());
        self.using_decls.push(HashMap::new());
        while !self.is_punct("}") && !self.at_end() {
            if let Err(e) = self.parse_item() {
                self.scopes.pop();
                self.using_namespaces.pop();
                self.using_decls.pop();
                for _ in 0..pushed {
                    self.ns_stack.pop();
                }
                return Err(e);
            }
        }
        self.expect_punct("}")?;
        self.scopes.pop();
        self.using_namespaces.pop();
        self.using_decls.pop();
        for _ in 0..pushed {
            self.ns_stack.pop();
        }
        Ok(())
    }

    /// Parses `using namespace A::B;`, `using A::x;`, or `using Alias = Type;`.
    pub(super) fn parse_cxx_using(&mut self) -> Result<(), String> {
        self.advance(); // `using`
        if self.is_kw("namespace") {
            self.advance();
            if self.is_scope_op() {
                self.pos += 2;
            }
            let mut segs = vec![self.expect_ident()?];
            while self.is_scope_op() {
                self.pos += 2;
                segs.push(self.expect_ident()?);
            }
            self.expect_punct(";")?;
            let resolved = self.cxx_resolve_ns_alias(&segs.join("::"));
            if let Some(u) = self.using_namespaces.last_mut() {
                if !u.contains(&resolved) {
                    u.push(resolved);
                }
            }
            return Ok(());
        }
        // `using Alias = Type;`
        if let Some(Tok::Ident(alias)) = self.cur().cloned() {
            if matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "=") {
                self.advance(); // alias
                self.advance(); // =
                let (ty, q, _attrs) = self.parse_type_name_q()?;
                self.expect_punct(";")?;
                let id = self.define(&alias, ty, self.scopes.len() == 1);
                self.syms[id].is_typedef = true;
                self.syms[id].qnode = q;
                self.cxx_register_ns_sym(&alias, id);
                return Ok(());
            }
        }
        // `using [::]A::B::sym;`
        let is_root = if self.is_scope_op() {
            self.pos += 2;
            true
        } else {
            false
        };
        let mut segs = vec![self.expect_ident()?];
        while self.is_scope_op() {
            self.pos += 2;
            segs.push(self.expect_ident()?);
        }
        self.expect_punct(";")?;
        if let Some(id) = self.cxx_lookup_qualified(is_root, &segs) {
            if let Some(last) = segs.last() {
                if let Some(ud) = self.using_decls.last_mut() {
                    ud.insert(last.clone(), id);
                }
                if let Some(sc) = self.scopes.last_mut() {
                    sc.insert(last.clone(), id);
                }
            }
        }
        Ok(())
    }

    /// Peeks a qualified identifier `[::] (ident ::)+ ident` without consuming tokens.
    /// Returns `Some((is_root, segs, end_pos))` when at least one `::` is present.
    pub(super) fn cxx_peek_qual_path(&self, start: usize) -> Option<(bool, Vec<String>, usize)> {
        if !self.cxx_mode {
            return None;
        }
        let mut p = start;
        let is_root = matches!(self.toks.get(p), Some(Tok::Punct(s)) if s == ":")
            && matches!(self.toks.get(p + 1), Some(Tok::Punct(s)) if s == ":");
        if is_root {
            p += 2;
        }
        let first = match self.toks.get(p) {
            Some(Tok::Ident(s)) => s.clone(),
            _ => return None,
        };
        p += 1;
        let mut segs = vec![first];
        while matches!(self.toks.get(p), Some(Tok::Punct(s)) if s == ":")
            && matches!(self.toks.get(p + 1), Some(Tok::Punct(s)) if s == ":")
        {
            p += 2;
            let seg = match self.toks.get(p) {
                Some(Tok::Ident(s)) => s.clone(),
                _ => return None,
            };
            p += 1;
            segs.push(seg);
        }
        if is_root || segs.len() > 1 {
            Some((is_root, segs, p))
        } else {
            None
        }
    }

    /// Resolves a qualified path `(is_root, segs)` to a `SymId` in `scopes[0]` / `scopes`.
    pub(super) fn cxx_lookup_qualified(&self, is_root: bool, segs: &[String]) -> Option<SymId> {
        if segs.is_empty() {
            return None;
        }
        if segs.len() == 1 && is_root {
            return self.scopes.first().and_then(|g| g.get(&segs[0]).copied());
        }
        let raw_ns = segs[..segs.len() - 1].join("::");
        let resolved_ns = self.cxx_resolve_ns_alias(&raw_ns);
        let item = &segs[segs.len() - 1];
        let full = if resolved_ns.is_empty() {
            item.clone()
        } else {
            format!("{}::{}", resolved_ns, item)
        };
        if let Some(id) = self.scopes.first().and_then(|g| g.get(&full).copied()) {
            return Some(id);
        }
        // If not root-qualified, also try relative to enclosing namespace prefixes.
        if !is_root && !self.ns_stack.is_empty() {
            for len in (1..=self.ns_stack.len()).rev() {
                let candidate = format!("{}::{}", self.ns_stack[..len].join("::"), full);
                if let Some(id) = self.scopes.first().and_then(|g| g.get(&candidate).copied()) {
                    return Some(id);
                }
            }
        }
        // Fallback: `std::...` mapped to global C library symbol.
        if resolved_ns == "std" {
            return self.scopes.first().and_then(|g| g.get(item).copied());
        }
        None
    }

    /// Resolves a scoped enum enumerator `Color::Red` or `A::Color::Red` -> `(value, TypeId)`.
    pub(super) fn cxx_lookup_scoped_enum_val(
        &self,
        is_root: bool,
        segs: &[String],
    ) -> Option<(i64, TypeId)> {
        if segs.len() < 2 {
            return None;
        }
        let enum_path = segs[..segs.len() - 1].join("::");
        let resolved = self.cxx_resolve_ns_alias(&enum_path);
        let member = &segs[segs.len() - 1];
        if let Some((tid, map)) = self.scoped_enums.get(&resolved) {
            if let Some(&v) = map.get(member) {
                return Some((v, *tid));
            }
        }
        if !is_root && !self.ns_stack.is_empty() {
            for len in (1..=self.ns_stack.len()).rev() {
                let cand = format!("{}::{}", self.ns_stack[..len].join("::"), resolved);
                if let Some((tid, map)) = self.scoped_enums.get(&cand) {
                    if let Some(&v) = map.get(member) {
                        return Some((v, *tid));
                    }
                }
            }
        }
        None
    }

    /// Unqualified C++ name lookup across lexical scopes, `using` declarations,
    /// enclosing namespaces, and active `using namespace` directives.
    pub(super) fn cxx_lookup_unqualified(&self, name: &str) -> Option<SymId> {
        // 1. Lexical scopes from innermost to outermost (plus per-scope `using`s).
        for idx in (0..self.scopes.len()).rev() {
            if let Some(&id) = self.scopes[idx].get(name) {
                return Some(id);
            }
            if let Some(ud) = self.using_decls.get(idx) {
                if let Some(&id) = ud.get(name) {
                    return Some(id);
                }
            }
            if idx > 0 {
                if let Some(uns) = self.using_namespaces.get(idx) {
                    for ns in uns.iter().rev() {
                        let q = format!("{}::{}", ns, name);
                        if let Some(&id) = self.scopes[0].get(&q) {
                            return Some(id);
                        }
                    }
                }
            }
        }
        // 2. Enclosing namespaces (`ns_stack`) from innermost to outermost.
        for len in (1..=self.ns_stack.len()).rev() {
            let q = format!("{}::{}", self.ns_stack[..len].join("::"), name);
            if let Some(&id) = self.scopes[0].get(&q) {
                return Some(id);
            }
        }
        // 3. Global/namespace-level `using namespace ...;` directives.
        if let Some(uns) = self.using_namespaces.first() {
            for ns in uns.iter().rev() {
                let q = format!("{}::{}", ns, name);
                if let Some(&id) = self.scopes[0].get(&q) {
                    return Some(id);
                }
                if ns == "std" {
                    if let Some(&id) = self.scopes[0].get(name) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    /// Argument-Dependent Lookup (ADL) for unqualified calls `fn_name(args...)`.
    /// Inspects struct/enum argument types; if a type was defined in namespace `N`,
    /// checks `N::fn_name`.
    pub(super) fn cxx_lookup_adl(&self, fn_name: &str, args: &[Expr]) -> Option<SymId> {
        if !self.cxx_mode {
            return None;
        }
        for arg in args {
            let mut ty = self.expr_type(arg);
            while let Type::Ptr(inner) | Type::Array(inner, _) = ty {
                ty = self.resolve_ty(&inner);
            }
            if let Type::Struct {
                name: Some(tag), ..
            } = ty
            {
                if let Some((ns, _)) = tag.rsplit_once("::") {
                    let q = format!("{}::{}", ns, fn_name);
                    if let Some(&id) = self.scopes[0].get(&q) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    /// Wraps an lvalue/rvalue reference identifier read in `Deref` so uses of `r`
    /// transparently access the referent.
    pub(super) fn cxx_wrap_ref_ident(&mut self, id: SymId) -> Expr {
        if self.cxx_mode && self.syms[id].ref_kind != RefKind::None {
            let __e1 = self.alloc_expr(Expr::Ident(id));
            Expr::UnaryOp(UnOp::Deref, __e1)
        } else {
            Expr::Ident(id)
        }
    }

    /// Binds a C++ reference variable or parameter (`ref_kind != None`) to `init`:
    /// - lvalue expression -> `&init`
    /// - rvalue / temporary -> materializes a local temporary and takes its address.
    pub(super) fn cxx_bind_ref_expr(&mut self, target_ty: &Type, init: Expr) -> Expr {
        if self.is_lvalue_expr(&init) {
            return Expr::UnaryOp(UnOp::Addr, self.alloc_expr(init));
        }
        let inner_ty = match target_ty {
            Type::Ptr(inner) => self.resolve_ty(inner),
            other => other.clone(),
        };
        let tmp = self.alloc_local("", inner_ty);
        let __e3 = self.alloc_expr(Expr::Ident(tmp));
        let value = self.alloc_expr(Expr::UnaryOp(UnOp::Addr, __e3));
        Expr::StmtExpr {
            stmts: vec![Stmt::Decl(vec![VarDef {
                sym: tmp,
                init: Some(init),
            }])],
            value,
        }
    }

    /// Evaluates a `constexpr`/`consteval` function at compile time for constant integer args.
    pub(super) fn cxx_eval_constexpr_fn(
        &self,
        fidx: usize,
        args: &[i64],
        depth: usize,
    ) -> Option<i64> {
        if depth > 64 {
            return None;
        }
        let f = self.funcs.get(fidx)?;
        if (!f.is_constexpr && !f.is_consteval) || f.params.len() != args.len() {
            return None;
        }
        let mut env: HashMap<SymId, i64> = HashMap::new();
        for (&psym, &val) in f.params.iter().zip(args.iter()) {
            env.insert(psym, val);
        }
        enum Flow {
            Next,
            Return(i64),
            Break,
            Continue,
        }
        fn eval_expr(
            p: &Parser,
            e: &Expr,
            env: &mut HashMap<SymId, i64>,
            depth: usize,
        ) -> Option<i64> {
            match e {
                Expr::Int(v) => Some(*v),
                Expr::Ident(id) => env.get(id).copied().or(p.syms[*id].const_value),
                Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                    eval_expr(p, p.expr_ref(*inner), env, depth)
                }
                Expr::UnaryOp(op, inner) => {
                    let v = eval_expr(p, p.expr_ref(*inner), env, depth)?;
                    Some(match op {
                        UnOp::Neg => v.wrapping_neg(),
                        UnOp::Plus => v,
                        UnOp::BitNot => !v,
                        UnOp::Not => i64::from(v == 0),
                        _ => return None,
                    })
                }
                Expr::BinOp(op, l, r) => {
                    if *op == BinOp::LogAnd {
                        let lv = eval_expr(p, p.expr_ref(*l), env, depth)?;
                        return Some(if lv == 0 {
                            0
                        } else {
                            i64::from(eval_expr(p, p.expr_ref(*r), env, depth)? != 0)
                        });
                    }
                    if *op == BinOp::LogOr {
                        let lv = eval_expr(p, p.expr_ref(*l), env, depth)?;
                        return Some(if lv != 0 {
                            1
                        } else {
                            i64::from(eval_expr(p, p.expr_ref(*r), env, depth)? != 0)
                        });
                    }
                    let lv = eval_expr(p, p.expr_ref(*l), env, depth)?;
                    let rv = eval_expr(p, p.expr_ref(*r), env, depth)?;
                    Some(match op {
                        BinOp::Add => lv.wrapping_add(rv),
                        BinOp::Sub => lv.wrapping_sub(rv),
                        BinOp::Mul => lv.wrapping_mul(rv),
                        BinOp::Div => lv.checked_div(rv)?,
                        BinOp::Mod => lv.checked_rem(rv)?,
                        BinOp::BitAnd => lv & rv,
                        BinOp::BitOr => lv | rv,
                        BinOp::BitXor => lv ^ rv,
                        BinOp::Shl => lv.wrapping_shl((rv & 63) as u32),
                        BinOp::Shr => lv.wrapping_shr((rv & 63) as u32),
                        BinOp::Eq => i64::from(lv == rv),
                        BinOp::Ne => i64::from(lv != rv),
                        BinOp::Lt => i64::from(lv < rv),
                        BinOp::Le => i64::from(lv <= rv),
                        BinOp::Gt => i64::from(lv > rv),
                        BinOp::Ge => i64::from(lv >= rv),
                        _ => return None,
                    })
                }
                Expr::Cond(c, t, f_e) => {
                    if eval_expr(p, p.expr_ref(*c), env, depth)? != 0 {
                        eval_expr(p, p.expr_ref(*t), env, depth)
                    } else {
                        eval_expr(p, p.expr_ref(*f_e), env, depth)
                    }
                }
                Expr::Assign(op, lhs, rhs) => {
                    let Expr::Ident(id) = p.expr_ref(*lhs) else {
                        return None;
                    };
                    let rv = eval_expr(p, p.expr_ref(*rhs), env, depth)?;
                    let cur = env.get(id).copied().unwrap_or(0);
                    let nv = match op {
                        AssignOp::Set => rv,
                        AssignOp::Add => cur.wrapping_add(rv),
                        AssignOp::Sub => cur.wrapping_sub(rv),
                        AssignOp::Mul => cur.wrapping_mul(rv),
                        AssignOp::Div => cur.checked_div(rv)?,
                        AssignOp::Mod => cur.checked_rem(rv)?,
                        AssignOp::BitAnd => cur & rv,
                        AssignOp::BitOr => cur | rv,
                        AssignOp::BitXor => cur ^ rv,
                        AssignOp::Shl => cur.wrapping_shl((rv & 63) as u32),
                        AssignOp::Shr => cur.wrapping_shr((rv & 63) as u32),
                    };
                    env.insert(*id, nv);
                    Some(nv)
                }
                Expr::IncDec { e, inc, pre } => {
                    let Expr::Ident(id) = p.expr_ref(*e) else {
                        return None;
                    };
                    let cur = env.get(id).copied()?;
                    let nv = if *inc {
                        cur.wrapping_add(1)
                    } else {
                        cur.wrapping_sub(1)
                    };
                    env.insert(*id, nv);
                    Some(if *pre { nv } else { cur })
                }
                Expr::Call { callee, args, .. } => {
                    let Expr::Ident(fsym) = p.expr_ref(*callee) else {
                        return None;
                    };
                    let &c_fidx = p.cxx_constexpr_fns.get(fsym)?;
                    let mut c_args = Vec::with_capacity(args.len());
                    for a in args {
                        c_args.push(eval_expr(p, a, env, depth)?);
                    }
                    p.cxx_eval_constexpr_fn(c_fidx, &c_args, depth + 1)
                }
                _ => None,
            }
        }
        fn eval_stmt(
            p: &Parser,
            s: &Stmt,
            env: &mut HashMap<SymId, i64>,
            depth: usize,
            steps: &mut usize,
        ) -> Option<Flow> {
            *steps += 1;
            if *steps > 10_000 {
                return None;
            }
            match s {
                Stmt::Empty | Stmt::Loc { .. } => Some(Flow::Next),
                Stmt::Return(Some(e)) => Some(Flow::Return(eval_expr(p, e, env, depth)?)),
                Stmt::Return(None) => Some(Flow::Return(0)),
                Stmt::Break => Some(Flow::Break),
                Stmt::Continue => Some(Flow::Continue),
                Stmt::Expr(e) => {
                    eval_expr(p, e, env, depth)?;
                    Some(Flow::Next)
                }
                Stmt::Decl(vars) => {
                    for vd in vars {
                        let v = if let Some(init) = &vd.init {
                            eval_expr(p, init, env, depth)?
                        } else {
                            0
                        };
                        env.insert(vd.sym, v);
                    }
                    Some(Flow::Next)
                }
                Stmt::Block(v) | Stmt::Seq(v) => {
                    for st in v {
                        match eval_stmt(p, st, env, depth, steps)? {
                            Flow::Next => {}
                            other => return Some(other),
                        }
                    }
                    Some(Flow::Next)
                }
                Stmt::If { cond, then, els } => {
                    if eval_expr(p, cond, env, depth)? != 0 {
                        eval_stmt(p, p.stmt_ref(*then), env, depth, steps)
                    } else if let Some(e) = els {
                        eval_stmt(p, p.stmt_ref(*e), env, depth, steps)
                    } else {
                        Some(Flow::Next)
                    }
                }
                Stmt::While { cond, body } => {
                    while eval_expr(p, cond, env, depth)? != 0 {
                        match eval_stmt(p, p.stmt_ref(*body), env, depth, steps)? {
                            Flow::Next | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Some(Flow::Return(v)),
                        }
                    }
                    Some(Flow::Next)
                }
                Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    if let Some(i) = init {
                        eval_stmt(p, p.stmt_ref(*i), env, depth, steps)?;
                    }
                    loop {
                        if let Some(c) = cond {
                            if eval_expr(p, c, env, depth)? == 0 {
                                break;
                            }
                        }
                        match eval_stmt(p, p.stmt_ref(*body), env, depth, steps)? {
                            Flow::Next | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Some(Flow::Return(v)),
                        }
                        if let Some(st) = step {
                            eval_expr(p, st, env, depth)?;
                        }
                    }
                    Some(Flow::Next)
                }
                _ => None,
            }
        }
        let mut steps = 0usize;
        for st in &f.body {
            match eval_stmt(self, st, &mut env, depth, &mut steps)? {
                Flow::Next => {}
                Flow::Return(v) => return Some(v),
                Flow::Break | Flow::Continue => return None,
            }
        }
        None
    }
}
