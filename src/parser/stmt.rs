use super::attr::GnuAttrs;
use super::*;

impl Parser {
    // ---------- statements ----------
    pub(super) fn emit_cleanup_calls(&mut self, pairs: &[(SymId, SymId)]) -> Vec<Stmt> {
        let mut out = Vec::new();
        for &(var_sym, fn_sym) in pairs.iter().rev() {
            let callee = self.alloc_expr(Expr::Ident(fn_sym));
            let var_id = self.alloc_expr(Expr::Ident(var_sym));
            out.push(Stmt::Expr(Expr::Call {
                callee,
                args: vec![Expr::UnaryOp(UnOp::Addr, var_id)],
                ret_buf: None,
            }));
        }
        out
    }

    pub(super) fn resolve_label(&self, name: &str) -> String {
        for m in self.local_label_scopes.iter().rev() {
            if let Some(mangled) = m.get(name) {
                return mangled.clone();
            }
        }
        name.to_string()
    }

    pub(super) fn parse_block(&mut self) -> Result<Stmt, String> {
        let (mut stmts, cleanups) = self.parse_block_raw()?;
        if !cleanups.is_empty()
            && !matches!(
                stmts.last(),
                Some(Stmt::Return(_) | Stmt::Break | Stmt::Continue | Stmt::Goto { .. })
            )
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

    pub(super) fn parse_block_raw(&mut self) -> Result<(Vec<Stmt>, Vec<(SymId, SymId)>), String> {
        self.expect_punct("{")?;
        let mut stmts = vec![];
        self.scopes.push(HashMap::new());
        self.using_namespaces.push(Vec::new());
        self.using_decls.push(HashMap::new());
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
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct(";")?;
        }
        while !self.is_punct("}") && !self.at_end() {
            self.consume_pragmas();
            if self.is_punct("}") || self.at_end() {
                break;
            }
            match self.parse_stmt()? {
                Stmt::Seq(v) => stmts.extend(v),
                s => stmts.push(s),
            }
        }
        self.expect_punct("}")?;
        self.scopes.pop();
        self.using_namespaces.pop();
        self.using_decls.pop();
        self.local_label_scopes.pop();
        let cleanups = self.cleanup_scopes.pop().unwrap_or_default();
        Ok((stmts, cleanups))
    }

    // C23 `[[...]]` attribute: parse standard and `gnu::...` attributes.
    pub(super) fn skip_c23_attr(&mut self) -> Result<bool, String> {
        let mut dummy = GnuAttrs::default();
        self.parse_c23_attr_into(&mut dummy)
    }

    pub(super) fn parse_static_assert(&mut self) -> Result<(), String> {
        self.advance(); // _Static_assert / static_assert
        self.expect_punct("(")?;
        let cond = self.parse_assign()?;
        // optional message (C99 string; C23 allows omitting); skip to `)`
        while !self.is_punct(")") && !self.at_end() {
            self.advance();
        }
        self.expect_punct(")")?;
        self.expect_punct(";")?;
        let mut val = self.const_eval_ice(&cond);
        if val.is_none() && !self.eval_builtin_const_p {
            let saved = self.eval_builtin_const_p;
            self.eval_builtin_const_p = true;
            val = self.const_eval_ice(&cond);
            self.eval_builtin_const_p = saved;
        }
        match val {
            Some(v) if v != 0 => Ok(()),
            Some(_) => Err("_Static_assert failed".into()),
            None => Err("_Static_assert expression is not an integer constant".into()),
        }
    }

    pub(super) fn parse_stmt(&mut self) -> Result<Stmt, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err("statement nesting too deep".into());
        }
        let sp = self.tok_spans.get(self.pos).cloned();
        let r = self.parse_stmt_inner();
        self.depth -= 1;
        match (r, sp) {
            (Ok(s), Some(sp))
                if sp.line > 0 && !matches!(s, Stmt::Empty | Stmt::Block(_) | Stmt::Loc { .. }) =>
            {
                Ok(Stmt::Seq(vec![
                    Stmt::Loc {
                        line: sp.line as u32,
                        col: sp.col as u32,
                    },
                    s,
                ]))
            }
            (other, _) => other,
        }
    }

    pub(super) fn parse_stmt_inner(&mut self) -> Result<Stmt, String> {
        self.consume_pragmas();
        // GNU attributes may prefix a statement (notably the null
        // statement `__attribute__((fallthrough));`), as may C23
        // attribute specifiers (`[[fallthrough]];` before a case label).
        let attr_save = self.pos;
        let mut saw_fallthrough = false;
        loop {
            if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                self.advance();
                // scan the parenthesized group, noting `fallthrough`
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("(") {
                        depth += 1;
                    }
                    if self.is_punct(")") {
                        depth -= 1;
                        self.advance();
                        if depth == 0 {
                            break;
                        }
                        continue;
                    }
                    if matches!(self.cur(), Some(Tok::Ident(s)) if s == "fallthrough") {
                        saw_fallthrough = true;
                    }
                    self.advance();
                }
                continue;
            }
            if self.is_punct("[")
                && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "[")
            {
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("[") {
                        depth += 1;
                    }
                    if self.is_punct("]") {
                        depth -= 1;
                        self.advance();
                        if depth == 0 {
                            break;
                        }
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
        if !saw_fallthrough && !self.is_punct(";") {
            let cur_pos = self.pos;
            self.pos = attr_save;
            if !self.peek_decl() {
                self.pos = cur_pos;
            }
        }
        if self.is_punct("{") {
            return self.parse_block();
        }
        if self.is_punct(";") {
            self.advance();
            return Ok(Stmt::Empty);
        }
        if self.is_kw("__extension__") {
            self.advance();
            return self.parse_stmt();
        }
        if self.at_asm_keyword() {
            let (template, outputs, inputs, clobbers, labels) = self.parse_asm_body_full()?;
            self.expect_punct(";")?;
            if outputs.is_empty() && inputs.is_empty() && clobbers.is_empty() && labels.is_empty() {
                return Ok(Stmt::InlineAsm(template));
            }
            return Ok(Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                clobbers,
                labels,
            });
        }
        // C11 `_Static_assert` / C23 `static_assert` (verified).
        if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
            if self.is_kw("_Static_assert") {
                self.require_std(3, "_Static_assert")?;
            }
            self.parse_static_assert()?;
            return Ok(Stmt::Empty);
        }
        if self.is_kw("if") {
            self.advance();
            self.expect_punct("(")?;
            let cond = self.parse_expr()?;
            self.expect_punct(")")?;
            let then = self.parse_stmt()?;
            let then = self.alloc_stmt(then);
            let els = if self.is_kw("else") {
                self.advance();
                let e = self.parse_stmt()?;
                Some(self.alloc_stmt(e))
            } else {
                None
            };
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
            let body = self.parse_stmt()?;
            let body = self.alloc_stmt(body);
            self.break_depths.pop();
            self.continue_depths.pop();
            return Ok(Stmt::While { cond, body });
        }
        if self.is_kw("do") {
            self.advance();
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            self.continue_depths.push(d);
            let body = self.parse_stmt()?;
            let body = self.alloc_stmt(body);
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
                let s = self.parse_for_init()?;
                Some(self.alloc_stmt(s))
            };
            let cond = if self.is_punct(";") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect_punct(";")?;
            let step = if self.is_punct(")") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect_punct(")")?;
            let d = self.cleanup_scopes.len();
            self.break_depths.push(d);
            self.continue_depths.push(d);
            let body = self.parse_stmt()?;
            let body = self.alloc_stmt(body);
            self.break_depths.pop();
            self.continue_depths.pop();
            let for_cleanups = self.cleanup_scopes.pop().unwrap_or_default();
            self.scopes.pop();
            self.struct_scopes.pop();
            if for_cleanups.is_empty() {
                return Ok(Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                });
            }
            let mut seq = vec![Stmt::For {
                init,
                cond,
                step,
                body,
            }];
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
                let lo = self
                    .const_eval_ice(&e)
                    .ok_or("case range lower bound must be constant")?;
                let hi = self
                    .const_eval_ice(&hi_e)
                    .ok_or("case range upper bound must be constant")?;
                if lo > hi {
                    return Ok(Stmt::Empty);
                }
                if hi - lo > 8192 {
                    return Err("case range too large".into());
                }
                let seq = (lo..=hi)
                    .map(|v| Stmt::CaseLabel(Some(Expr::Int(v))))
                    .collect();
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
            if self.is_punct("*") {
                self.advance();
                let e = self.parse_expr()?;
                self.expect_punct(";")?;
                return Ok(Stmt::GotoExpr(e));
            }
            let raw = self.expect_ident()?;
            let label = self.resolve_label(&raw);
            self.expect_punct(";")?;
            return Ok(Stmt::Goto { label });
        }
        // C label: IDENT ':' stmt (not `::`)
        if matches!(self.cur(), Some(Tok::Ident(_)))
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == ":")
            && !matches!(self.toks.get(self.pos + 2), Some(Tok::Punct(p)) if p == ":")
        {
            let raw = self.expect_ident()?;
            let name = self.resolve_label(&raw);
            self.advance(); // ':'
            let body = self.parse_stmt()?;
            let body = self.alloc_stmt(body);
            return Ok(Stmt::Label { name, body });
        }
        if self.is_kw("break") {
            self.advance();
            self.expect_punct(";")?;
            let depth = self
                .break_depths
                .last()
                .copied()
                .unwrap_or(self.cleanup_scopes.len());
            let mut cs = Vec::new();
            let scopes: Vec<Vec<(SymId, SymId)>> =
                self.cleanup_scopes[depth..].iter().rev().cloned().collect();
            for scope in &scopes {
                cs.extend(self.emit_cleanup_calls(scope));
            }
            if cs.is_empty() {
                return Ok(Stmt::Break);
            }
            cs.push(Stmt::Break);
            return Ok(Stmt::Seq(cs));
        }
        if self.is_kw("continue") {
            self.advance();
            self.expect_punct(";")?;
            let depth = self
                .continue_depths
                .last()
                .copied()
                .unwrap_or(self.cleanup_scopes.len());
            let mut cs = Vec::new();
            let scopes: Vec<Vec<(SymId, SymId)>> =
                self.cleanup_scopes[depth..].iter().rev().cloned().collect();
            for scope in &scopes {
                cs.extend(self.emit_cleanup_calls(scope));
            }
            if cs.is_empty() {
                return Ok(Stmt::Continue);
            }
            cs.push(Stmt::Continue);
            return Ok(Stmt::Seq(cs));
        }
        if self.is_kw("return") {
            self.advance();
            let e = if self.is_punct(";") || self.at_end() {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect_punct(";")?;
            let mut cs = Vec::new();
            let scopes: Vec<Vec<(SymId, SymId)>> =
                self.cleanup_scopes.iter().rev().cloned().collect();
            for scope in &scopes {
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
                    seq.push(Stmt::Decl(vec![VarDef {
                        sym: tmp,
                        init: Some(val),
                    }]));
                    Some(Expr::Ident(tmp))
                }
            } else {
                None
            };
            seq.extend(cs);
            seq.push(Stmt::Return(ret_expr));
            return Ok(Stmt::Seq(seq));
        }
        if self.cxx_mode && self.is_kw("using") {
            self.parse_cxx_using()?;
            return Ok(Stmt::Empty);
        }
        // local declaration?
        if self.peek_decl() {
            return self.parse_local_decl();
        }
        self.parse_expr_stmt()
    }

    pub(super) fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.is_kw(kw) {
            self.advance();
            Ok(())
        } else {
            Err(format!("expected '{}', found {:?}", kw, self.cur()))
        }
    }

    pub(super) fn parse_for_init(&mut self) -> Result<Stmt, String> {
        if self.peek_decl() {
            self.parse_local_decl()
        } else {
            self.parse_expr_stmt()
        }
    }

    pub(super) fn peek_decl(&mut self) -> bool {
        if self.is_kw("typedef") {
            return true;
        }
        let save = self.pos;
        let ok = self.parse_type_spec().is_ok();
        self.pos = save;
        ok
    }

    /// Parse an initializer: either `{...}` or a single assignment-expression.
    pub(super) fn parse_initializer(&mut self) -> Result<Expr, String> {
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
                        let lo = self
                            .const_eval_ice(&e)
                            .ok_or_else(|| "array designator must be constant".to_string())?;
                        let hi = self
                            .const_eval_ice(&hi_e)
                            .ok_or_else(|| "array designator must be constant".to_string())?;
                        range_bounds = Some((lo.max(0) as usize, hi.max(0) as usize));
                        designator.push(DesignatorStep::Index(lo.max(0) as usize));
                    } else {
                        self.expect_punct("]")?;
                        let idx = self
                            .const_eval_ice(&e)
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
                        entries.push(InitEntry {
                            designator: d,
                            value: value.clone(),
                        });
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

    pub(super) fn parse_local_decl(&mut self) -> Result<Stmt, String> {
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
                let (name, ty, q, d_attrs) =
                    self.parse_declarator_q(base.clone(), base_q.clone())?;
                for (dsym, expr) in self.pending_vla.drain(..) {
                    td_vla.push(VarDef {
                        sym: dsym,
                        init: Some(expr),
                    });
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
                    if let Type::Struct {
                        name: un,
                        fields,
                        is_union: true,
                        align,
                        packed,
                    } = self.ty(self.syms[id].ty).clone()
                    {
                        let eff_name = if un.is_none() {
                            self.static_counter += 1;
                            let n = format!("__anon_tu_{}", self.static_counter);
                            let new_tid = self.intern_ty(Type::Struct {
                                name: Some(n.clone()),
                                fields,
                                is_union: true,
                                align,
                                packed,
                            });
                            self.syms[id].ty = new_tid;
                            n
                        } else {
                            un.unwrap_or_default()
                        };
                        self.transparent_unions.insert(eff_name);
                    }
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct(";")?;
            if td_vla.is_empty() {
                return Ok(Stmt::Empty);
            }
            return Ok(Stmt::Decl(td_vla));
        }
        let (base, base_q) = self.parse_type_spec_q()?;
        let is_extern = self.last_extern;
        let is_static = self.last_static;
        let is_tls = self.last_tls;
        if is_tls && !is_static && !is_extern {
            // C11: a block-scope _Thread_local object needs static/extern.
            return Err(
                "function-scope variable implicitly auto and declared '_Thread_local'".into(),
            );
        }
        let is_constexpr = self.last_constexpr;
        let is_auto = self.last_auto;
        let align = self.pending_align;
        let spec_asm_name = self.last_asm_name.clone();
        let spec_cleanup = self.last_attrs.cleanup.clone();
        let spec_unused = self.last_attrs.unused;
        let spec_noreturn = self.last_attrs.noreturn;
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
                (
                    Some(name),
                    Type::Void,
                    QNode::from_quals(base_q.quals),
                    d_attrs,
                )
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
                        while p_open < body_pos
                            && !matches!(self.toks.get(p_open), Some(Tok::Punct(p)) if p == "(")
                        {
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
                        let nparams: Vec<SymId> = self
                            .def_params
                            .iter()
                            .cloned()
                            .filter(|p| !matches!(self.sym_ty(*p), Type::Void))
                            .collect();
                        let sret = if self.struct_return_mem(ret) {
                            Some(self.alloc_local("", Type::Ptr(ret.clone())))
                        } else {
                            None
                        };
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
                            line: self
                                .tok_spans
                                .get(self.pos)
                                .map(|s| s.line as u32)
                                .unwrap_or(1),
                            ret_ref_kind: RefKind::None,
                            is_constexpr: false,
                            is_consteval: false,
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
                        (Type::Array(_, None), Some(pid))
                            if matches!(self.sym_ty(pid), Type::Array(_, Some(_))) =>
                        {
                            self.sym_ty(pid).clone()
                        }
                        _ => ty.clone(),
                    };
                    let sym = self.define(n, final_ty, true);
                    self.syms[sym].is_func =
                        is_func_decl || prior.is_some_and(|pid| self.syms[pid].is_func);
                    self.syms[sym].is_noreturn = d_attrs.noreturn
                        || spec_noreturn
                        || prior.is_some_and(|pid| self.syms[pid].is_noreturn);
                    self.syms[sym].tls = is_tls || prior.is_some_and(|pid| self.syms[pid].tls);
                    self.syms[sym].align = eff_align;
                    self.syms[sym].qnode = q;
                    self.syms[sym].asm_name =
                        asm_name.or_else(|| prior.and_then(|pid| self.syms[pid].asm_name.clone()));
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            if name.is_none() && vla_dims.is_empty() {
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            let ref_kind = self.last_ref_kind;
            let mut init = None;
            let mut ty = ty;
            // Make the name visible inside its own initializer (C scope rule).
            let pre_sym = if !is_vla_arr {
                name.as_ref().map(|n| {
                    let sym = self.define(n, ty.clone(), is_static);
                    if is_static {
                        self.static_counter += 1;
                        self.syms[sym].name = format!(
                            "__crusty_static_{}_{}",
                            self.static_counter,
                            sanitize(&self.cur_func)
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
                        return Err(
                            "'auto' cannot deduce a type from a braced initializer list".into()
                        );
                    }
                    ty = self.deduce_auto_ty(&i);
                    if self.is_punct(",") {
                        return Err("'auto' may only be used with a single declarator".into());
                    }
                } else {
                    ty = self.complete_array(ty, &i);
                }
                init = Some(if ref_kind != RefKind::None {
                    self.cxx_bind_ref_expr(&ty, i)
                } else {
                    i
                });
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
                vars.push(VarDef {
                    sym: dsym,
                    init: Some(dexpr),
                });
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
                extra_stmts.push(Stmt::Vla {
                    sym,
                    size: size_expr,
                    elem_size: 1,
                });
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            if is_static {
                // Static locals live in `.data`, not in the stack frame.
                let sym = pre_sym.unwrap_or_else(|| {
                    let s = self.define(name.as_deref().unwrap_or(""), ty.clone(), true);
                    self.static_counter += 1;
                    self.syms[s].name = format!(
                        "__crusty_static_{}_{}",
                        self.static_counter,
                        sanitize(&self.cur_func)
                    );
                    s
                });
                self.syms[sym].ty = self.intern_ty(ty.clone());
                if is_constexpr {
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = cexpr_val {
                        self.syms[sym].const_value = Some(v);
                    }
                    q.quals.is_const = true;
                }
                self.syms[sym].defined = true;
                self.syms[sym].tls = is_tls;
                self.syms[sym].align = eff_align;
                self.syms[sym].qnode = q;
                self.globals.push(GlobalVar {
                    sym,
                    init,
                    is_static: true,
                    tls: is_tls,
                });
            } else {
                let sym = match pre_sym {
                    Some(sym) => {
                        self.place_local(sym, ty, eff_align);
                        sym
                    }
                    None => self.alloc_local_aligned(name.as_deref().unwrap_or(""), ty, eff_align),
                };
                self.syms[sym].asm_name = asm_name;
                self.syms[sym].ref_kind = ref_kind;
                if is_constexpr {
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = cexpr_val {
                        self.syms[sym].const_value = Some(v);
                    }
                    q.quals.is_const = true;
                }
                self.syms[sym].qnode = q;
                self.syms[sym].is_unused |= d_attrs.unused || spec_unused;
                if let Some(cfn) = d_attrs.cleanup.or_else(|| spec_cleanup.clone()) {
                    self.syms[sym].is_unused = true;
                    let fsym = self
                        .lookup(&cfn)
                        .ok_or_else(|| format!("cleanup function '{}' not declared", cfn))?;
                    if let Some(top) = self.cleanup_scopes.last_mut() {
                        top.push((sym, fsym));
                    }
                }
                vars.push(VarDef { sym, init });
            }
            if self.is_punct(",") {
                self.advance();
                continue;
            }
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

    pub(super) fn parse_expr_stmt(&mut self) -> Result<Stmt, String> {
        let e = self.parse_expr()?;
        self.expect_punct(";")?;
        Ok(Stmt::Expr(e))
    }

    pub(super) fn parse_switch_body(&mut self) -> Result<Vec<CaseDef>, String> {
        self.expect_punct("{")?;
        let mut cases = vec![];
        let mut cur_exprs: Option<Vec<Expr>> = None;
        let mut cur_is_default = false;
        let mut cur_stmts: Vec<Stmt> = vec![];
        fn stmt_has_case_label(p: &Parser, s: &Stmt) -> bool {
            match s {
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    v.iter().any(|x| stmt_has_case_label(p, x))
                }
                Stmt::If { then, els, .. } => {
                    stmt_has_case_label(p, p.stmt_ref(*then))
                        || els.is_some_and(|e| stmt_has_case_label(p, p.stmt_ref(e)))
                }
                Stmt::CaseLabel(_) => true,
                _ => false,
            }
        }
        fn flatten_block_labels(p: &mut Parser, s: Stmt, out: &mut Vec<Stmt>) {
            match s {
                Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                    for x in v {
                        flatten_block_labels(p, x, out);
                    }
                }
                Stmt::If { cond, then, els }
                    if stmt_has_case_label(p, p.stmt_ref(then))
                        || els.is_some_and(|e| stmt_has_case_label(p, p.stmt_ref(e))) =>
                {
                    p.static_counter += 1;
                    let skip_lbl = format!("__sw_if_skip_{}", p.static_counter);
                    let goto_s = p.alloc_stmt(Stmt::Goto {
                        label: skip_lbl.clone(),
                    });
                    out.push(Stmt::If {
                        cond: Expr::UnaryOp(UnOp::Not, p.alloc_expr(cond)),
                        then: goto_s,
                        els: None,
                    });
                    let then_s = p.stmt_ref(then).clone();
                    flatten_block_labels(p, then_s, out);
                    if let Some(e) = els {
                        p.static_counter += 1;
                        let end_lbl = format!("__sw_if_end_{}", p.static_counter);
                        out.push(Stmt::Goto {
                            label: end_lbl.clone(),
                        });
                        let empty1 = p.alloc_stmt(Stmt::Block(vec![]));
                        out.push(Stmt::Label {
                            name: skip_lbl,
                            body: empty1,
                        });
                        let els_s = p.stmt_ref(e).clone();
                        flatten_block_labels(p, els_s, out);
                        let empty2 = p.alloc_stmt(Stmt::Block(vec![]));
                        out.push(Stmt::Label {
                            name: end_lbl,
                            body: empty2,
                        });
                    } else {
                        let empty1 = p.alloc_stmt(Stmt::Block(vec![]));
                        out.push(Stmt::Label {
                            name: skip_lbl,
                            body: empty1,
                        });
                    }
                }
                other => out.push(other),
            }
        }
        loop {
            if self.is_punct("}") || self.at_end() {
                break;
            }
            if self.is_kw("case") {
                self.advance();
                let e = self.parse_expr()?;
                let range_hi = if self.is_punct("...") {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect_punct(":")?;
                if !cur_stmts.is_empty() {
                    let is_def = cur_is_default;
                    cur_is_default = false;
                    cases.push(CaseDef {
                        exprs: cur_exprs.take().unwrap_or_default(),
                        is_default: is_def,
                        body: Stmt::Block(std::mem::take(&mut cur_stmts)),
                    });
                }
                if let Some(hi_e) = range_hi {
                    let lo = self
                        .const_eval_ice(&e)
                        .ok_or("case range lower bound must be constant")?;
                    let hi = self
                        .const_eval_ice(&hi_e)
                        .ok_or("case range upper bound must be constant")?;
                    let v = cur_exprs.get_or_insert_with(Vec::new);
                    if lo <= hi && hi - lo <= 8192 {
                        for val in lo..=hi {
                            v.push(Expr::Int(val));
                        }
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
                    let is_def = cur_is_default;
                    cases.push(CaseDef {
                        exprs: cur_exprs.take().unwrap_or_default(),
                        is_default: is_def,
                        body: Stmt::Block(std::mem::take(&mut cur_stmts)),
                    });
                }
                cur_is_default = true;
                if cur_exprs.is_none() {
                    cur_exprs = Some(vec![]);
                }
            } else {
                let stmt = self.parse_stmt()?;
                if stmt_has_case_label(self, &stmt) {
                    let mut flat = vec![];
                    flatten_block_labels(self, stmt, &mut flat);
                    for s in flat {
                        match s {
                            Stmt::CaseLabel(Some(e)) => {
                                if !cur_stmts.is_empty() {
                                    let is_def = cur_is_default;
                                    cur_is_default = false;
                                    cases.push(CaseDef {
                                        exprs: cur_exprs.take().unwrap_or_default(),
                                        is_default: is_def,
                                        body: Stmt::Block(std::mem::take(&mut cur_stmts)),
                                    });
                                }
                                match &mut cur_exprs {
                                    Some(v) => v.push(e),
                                    None => cur_exprs = Some(vec![e]),
                                }
                            }
                            Stmt::CaseLabel(None) => {
                                if !cur_stmts.is_empty() {
                                    let is_def = cur_is_default;
                                    cases.push(CaseDef {
                                        exprs: cur_exprs.take().unwrap_or_default(),
                                        is_default: is_def,
                                        body: Stmt::Block(std::mem::take(&mut cur_stmts)),
                                    });
                                }
                                cur_is_default = true;
                                if cur_exprs.is_none() {
                                    cur_exprs = Some(vec![]);
                                }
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
        if cur_exprs.is_some() || cur_is_default || !cur_stmts.is_empty() {
            cases.push(CaseDef {
                exprs: cur_exprs.unwrap_or_default(),
                is_default: cur_is_default,
                body: Stmt::Block(cur_stmts),
            });
        }
        Ok(cases)
    }
}
