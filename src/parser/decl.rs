use super::attr::GnuAttrs;
use super::types::*;
use super::*;

impl Parser {
    pub(super) fn parse_item(&mut self) -> Result<(), String> {
        while self.skip_c23_attr()? {}
        while self.is_kw("__extension__") {
            self.advance();
        }
        if self.at_asm_keyword() {
            let template = self.parse_asm_body()?;
            if self.is_punct(";") {
                self.advance();
            }
            self.top_asm.push(template);
            return Ok(());
        }
        if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
            if self.is_kw("_Static_assert") {
                self.require_std(3, "_Static_assert")?;
            }
            self.parse_static_assert()?;
            return Ok(());
        }
        if self.cxx_mode
            && self.is_kw("extern")
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Str(_)))
        {
            self.advance(); // extern
            let is_c = matches!(self.advance(), Some(Tok::Str(s)) if s.as_slice() == b"C");
            if self.is_punct("{") {
                let prev_ec = self.last_extern_c;
                self.last_extern_c = is_c;
                self.advance();
                while !self.is_punct("}") && !self.at_end() {
                    if let Err(e) = self.parse_item() {
                        self.last_extern_c = prev_ec;
                        return Err(e);
                    }
                }
                self.last_extern_c = prev_ec;
                self.expect_punct("}")?;
                return Ok(());
            }
        }
        if self.cxx_mode
            && ((self.is_kw("inline")
                && matches!(self.toks.get(self.pos + 1), Some(Tok::Ident(k)) if k == "namespace"))
                || self.is_kw("namespace"))
        {
            if self.is_kw("inline") {
                self.advance();
            }
            return self.parse_cxx_namespace();
        }
        if self.cxx_mode && self.is_kw("using") {
            return self.parse_cxx_using();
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
                let (name, ty, q, d_attrs) =
                    self.parse_declarator_q(base.clone(), base_q.clone())?;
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
            return Ok(());
        }
        let save = self.pos;
        let (base, base_q) = match self.parse_type_spec_q() {
            Ok(t) => t,
            Err(_) => {
                if std::env::var_os("CRUSTY_DEBUG").is_some() {
                    let lo = self.pos.saturating_sub(10);
                    let hi = (self.pos + 10).min(self.toks.len());
                    eprintln!("decl start fail at {}: {:?}", self.pos, &self.toks[lo..hi]);
                }
                self.pos = save;
                return Err("expected a declaration or function definition".into());
            }
        };
        let is_extern = self.last_extern;
        let is_static_decl = self.last_static;
        let is_tls_decl = self.last_tls;
        let is_constexpr = self.last_constexpr;
        let _is_consteval = self.last_consteval;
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
            self.syms[sym].visibility =
                d_attrs.visibility.or_else(|| spec_attrs.visibility.clone());
            self.syms[sym].section = d_attrs.section.or_else(|| spec_attrs.section.clone());
            self.syms[sym].is_noreturn = d_attrs.noreturn || spec_attrs.noreturn;
            if is_constexpr {
                self.check_constexpr_init(&ty, &init)?;
                self.constexpr_syms.insert(sym);
                if let Some(v) = self.const_eval_ice(&init) {
                    self.syms[sym].const_value = Some(v);
                }
            }
            self.globals.push(GlobalVar {
                sym,
                init: Some(init),
                is_static: is_static_decl,
                tls: is_tls_decl,
            });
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
            if let Ok((
                Some(name),
                Type::Func {
                    ret,
                    params: ptypes,
                    varargs,
                },
                _,
                trial_attrs,
            )) = &trial
            {
                if self.is_punct("{") {
                    if let Some((span_pos, _)) = self
                        .param_spans
                        .iter()
                        .find(|(_, ts)| *ts == *ptypes)
                        .cloned()
                    {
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
                        let prior_asm = self.scopes[0]
                            .get(name)
                            .and_then(|&id| self.syms[id].asm_name.clone());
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
                        let param_types: Vec<TRef> = params
                            .iter()
                            .map(|p| self.tref(self.syms[*p].ty).clone())
                            .collect();
                        let fsym = self.define_outer(
                            name,
                            Type::Func {
                                ret: Rc::new(ret.clone()),
                                params: param_types,
                                varargs,
                            },
                        );
                        self.syms[fsym].is_func = true;
                        self.syms[fsym].defined = true;
                        self.syms[fsym].asm_name = asm_name;
                        let prior_weak = self.scopes[0]
                            .get(name)
                            .is_some_and(|&id| self.syms[id].is_weak);
                        self.syms[fsym].is_weak =
                            is_weak_decl || trial_attrs.weak || spec_attrs.weak || prior_weak;
                        self.syms[fsym].visibility = trial_attrs
                            .visibility
                            .clone()
                            .or_else(|| spec_attrs.visibility.clone());
                        self.syms[fsym].section = trial_attrs
                            .section
                            .clone()
                            .or_else(|| spec_attrs.section.clone());
                        self.syms[fsym].is_noreturn = trial_attrs.noreturn || spec_attrs.noreturn;
                        let sret = if self.struct_return_mem(&ret) {
                            Some(self.alloc_local("", Type::Ptr(Rc::new(ret.clone()))))
                        } else {
                            None
                        };
                        let va_area = if varargs {
                            Some(self.alloc_local(
                                "",
                                Type::Array(Rc::new(Type::U8), Some(self.va_area_bytes())),
                            ))
                        } else {
                            None
                        };
                        let body = self.parse_block()?;
                        let mut body = match body {
                            Stmt::Block(v) => v,
                            other => vec![other],
                        };
                        if !param_vla.is_empty() {
                            let pdefs = param_vla
                                .into_iter()
                                .map(|(sym, e)| VarDef { sym, init: Some(e) })
                                .collect();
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
                    pq.is_const = true;
                    self.advance();
                } else if self.is_kw("volatile")
                    || self.is_kw("__volatile")
                    || self.is_kw("__volatile__")
                {
                    pq.is_volatile = true;
                    self.advance();
                } else if self.is_kw("restrict")
                    || self.is_kw("__restrict")
                    || self.is_kw("__restrict__")
                    || self.is_kw("__restrict_arr")
                {
                    pq.is_restrict = true;
                    self.advance();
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
            if self
                .toks
                .get(self.pos + 1)
                .map(|t| t == &Tok::Punct("(".to_string()))
                .unwrap_or(false)
            {
                let fname = name.clone();
                let mut ret = base.clone();
                let mut ret_q = base_q.clone();
                for pq in ret_quals_list {
                    ret = Type::Ptr(Rc::new(ret));
                    ret_q = QNode::wrap(pq, ret_q);
                }
                self.advance(); // name
                if is_constexpr && !self.cxx_mode {
                    return Err("'constexpr' cannot be used on a function declaration".into());
                }
                self.parse_func_def_full(
                    ret,
                    fname,
                    is_static_decl,
                    is_extern,
                    is_inline_decl,
                    is_gnu_inline_decl,
                    ret_q,
                    spec_asm_name.clone(),
                    spec_attrs.clone(),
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
            let (name, ty, mut q, d_attrs) =
                self.parse_declarator_q(base.clone(), base_q.clone())?;
            let Some(name) = name else {
                break;
            }; // struct/enum definitions, etc.
            let prior = self.scopes[0].get(&name).copied();
            let eff_align = match (align, d_attrs.aligned) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let prior_asm = prior.and_then(|pid| self.syms[pid].asm_name.clone());
            let asm_name = d_attrs
                .asm_name
                .or_else(|| spec_asm_name.clone())
                .or(prior_asm);
            let eff_tls = is_tls_decl || prior.is_some_and(|pid| self.syms[pid].tls);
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
            self.syms[sym].asm_name = asm_name.or_else(|| {
                let ln = self.cxx_link_name(&name);
                if ln != name {
                    Some(ln)
                } else {
                    None
                }
            });
            self.syms[sym].ref_kind = self.last_ref_kind;
            self.cxx_register_ns_sym(&name, sym);
            self.syms[sym].is_weak = is_weak_decl
                || d_attrs.weak
                || spec_attrs.weak
                || prior.is_some_and(|pid| self.syms[pid].is_weak);
            self.syms[sym].visibility = d_attrs
                .visibility
                .or_else(|| spec_attrs.visibility.clone())
                .or_else(|| prior.and_then(|pid| self.syms[pid].visibility.clone()));
            self.syms[sym].section = d_attrs
                .section
                .or_else(|| spec_attrs.section.clone())
                .or_else(|| prior.and_then(|pid| self.syms[pid].section.clone()));
            self.syms[sym].is_noreturn = d_attrs.noreturn
                || spec_attrs.noreturn
                || prior.is_some_and(|pid| self.syms[pid].is_noreturn);
            if is_register_decl {
                self.syms[sym].is_register = true;
            }
            if matches!(ty, Type::Func { .. }) {
                self.syms[sym].is_func = true;
                if let Some(pid) = prior {
                    self.syms[sym].defined = self.syms[pid].defined;
                }
                if !is_static_decl && (!is_inline_decl || (is_extern && !is_gnu_inline_decl)) {
                    self.non_inline_decls
                        .insert(self.syms[sym].link_name().to_string());
                }
            }
            if self.is_punct("=") {
                self.advance();
                let mut init = self.parse_initializer()?;
                ty = self.complete_array(ty, &init);
                if self.syms[sym].ref_kind != RefKind::None {
                    init = self.cxx_bind_ref_expr(&ty, init);
                }
                if is_constexpr {
                    self.check_constexpr_init(&ty, &init)?;
                    self.constexpr_syms.insert(sym);
                    if let Some(v) = self.const_eval_ice(&init) {
                        self.syms[sym].const_value = Some(v);
                    }
                    q.quals.is_const = true;
                }
                self.syms[sym].ty = self.intern_ty(ty);
                self.syms[sym].qnode = q;
                self.globals.push(GlobalVar {
                    sym,
                    init: Some(init),
                    is_static: is_static_decl,
                    tls: eff_tls,
                });
            } else if is_constexpr {
                return Err("'constexpr' requires an initialized declaration".into());
            } else {
                self.syms[sym].qnode = q;
                let is_w = self.syms[sym].is_weak;
                if let Some(target) = d_attrs.alias.or_else(|| spec_alias.clone()) {
                    self.aliases
                        .push((self.syms[sym].link_name().to_string(), target, is_w));
                } else if is_w && (is_extern || matches!(self.sym_ty(sym), Type::Func { .. })) {
                    self.weak_externs
                        .push(self.syms[sym].link_name().to_string());
                } else if !is_extern
                    && !is_register_decl
                    && !matches!(self.sym_ty(sym), Type::Func { .. })
                {
                    self.globals.push(GlobalVar {
                        sym,
                        init: None,
                        is_static: is_static_decl,
                        tls: eff_tls,
                    });
                }
            }
            if self.is_punct(",") {
                self.advance();
                continue;
            }
            break;
        }
        self.expect_punct(";")?;
        Ok(())
    }

    pub(super) fn parse_func_def_full(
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
        let is_constexpr = self.last_constexpr;
        let is_consteval = self.last_consteval;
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
                if self.is_punct(")") {
                    break;
                }
                kr_names.push(self.expect_ident()?);
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct(")")?;
            let ta = self.parse_gnu_attrs()?;
            let mut kr_types: HashMap<String, (Type, QNode, Option<usize>)> = HashMap::new();
            while !self.is_punct("{")
                && !self.is_punct(";")
                && !self.is_punct(",")
                && !self.at_end()
            {
                let (kbase, kbase_q) = self.parse_type_spec_q()?;
                let kspec_align = self.pending_align;
                loop {
                    let (kname, kty, kq, kd_attrs) =
                        self.parse_declarator_q(kbase.clone(), kbase_q.clone())?;
                    let (kty, kq) = match kty {
                        Type::Array(e, _) => {
                            (Type::Ptr(e), QNode::wrap(Quals::default(), kq.child()))
                        }
                        Type::Func { .. } => {
                            (Type::Ptr(Rc::new(kty)), QNode::wrap(Quals::default(), kq))
                        }
                        other => (other, kq),
                    };
                    let kalign = match (kspec_align, kd_attrs.aligned) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(kn) = kname {
                        kr_types.insert(kn, (kty, kq, kalign));
                    }
                    if self.is_punct(",") {
                        self.advance();
                        continue;
                    }
                    break;
                }
                self.expect_punct(";")?;
            }
            for kn in kr_names {
                let (kty, kq, kalign) =
                    kr_types
                        .remove(&kn)
                        .unwrap_or((Type::I32, QNode::default(), None));
                let sym = self.alloc_local_aligned(&kn, kty, kalign);
                self.syms[sym].qnode = kq;
                params.push(sym);
            }
            ta
        } else {
            loop {
                if self.is_punct(")") {
                    break;
                }
                if self.is_punct("...") {
                    self.advance();
                    varargs = true;
                    break;
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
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
                    Type::Func { .. } => {
                        (Type::Ptr(Rc::new(ty)), QNode::wrap(Quals::default(), pq))
                    }
                    other => (other, pq),
                };
                let palign = match (spec_align, d_attrs.aligned) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                let sym = self.alloc_local_aligned(_n.as_deref().unwrap_or(""), ty, palign);
                self.syms[sym].qnode = pq;
                self.syms[sym].ref_kind = self.last_ref_kind;
                params.push(sym);
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct(")")?;
            self.skip_cxx_fn_qualifiers();
            let attrs = self.parse_gnu_attrs()?;
            self.skip_cxx_fn_qualifiers();
            attrs
        };
        let gnu_inline = gnu_inline || tail_attrs.gnu_inline;
        let is_weak = self.last_weak
            || tail_attrs.weak
            || spec_attrs.weak
            || self.scopes[0]
                .get(&name)
                .is_some_and(|&id| self.syms[id].is_weak);
        let prior_asm = self.scopes[0]
            .get(&name)
            .and_then(|&id| self.syms[id].asm_name.clone());
        let asm_name = tail_attrs.asm_name.or(spec_asm_name).or(prior_asm);
        let link_name = asm_name
            .clone()
            .unwrap_or_else(|| self.cxx_link_name(&name));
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
            let (fsym, already_defined) = if let Some(&prev_id) = self.scopes[0]
                .get(&name)
                .filter(|&&id| self.syms[id].defined)
            {
                (prev_id, true)
            } else {
                (
                    self.define_outer(
                        &name,
                        Type::Func {
                            ret: Rc::new(ret.clone()),
                            params: param_types.clone(),
                            varargs,
                        },
                    ),
                    false,
                )
            };
            self.record_file_decl(
                &name,
                is_static,
                is_extern,
                &Type::Func {
                    ret: Rc::new(ret.clone()),
                    params: param_types,
                    varargs,
                },
            )?;
            self.syms[fsym].is_func = true;
            self.syms[fsym].asm_name = asm_name;
            self.syms[fsym].is_weak = is_weak;
            self.syms[fsym].visibility = tail_attrs
                .visibility
                .clone()
                .or_else(|| spec_attrs.visibility.clone())
                .or_else(|| self.syms[fsym].visibility.clone());
            self.syms[fsym].section = tail_attrs
                .section
                .clone()
                .or_else(|| spec_attrs.section.clone())
                .or_else(|| self.syms[fsym].section.clone());
            self.syms[fsym].is_noreturn =
                self.syms[fsym].is_noreturn || tail_attrs.noreturn || spec_attrs.noreturn;
            if let Some(target) = tail_attrs
                .alias
                .clone()
                .or_else(|| spec_attrs.alias.clone())
            {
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
                    line: self
                        .tok_spans
                        .get(self.pos)
                        .map(|s| s.line as u32)
                        .unwrap_or(1),
                    ret_ref_kind: RefKind::None,
                    is_constexpr: false,
                    is_consteval: false,
                });
            }
            self.scopes.pop();
            self.in_func = false;
            return Ok(());
        }
        // definition: skip `void` params (no slots)
        let params: Vec<SymId> = visible;
        let fsym = self.define_outer(
            &name,
            Type::Func {
                ret: Rc::new(ret.clone()),
                params: param_types.clone(),
                varargs,
            },
        );
        self.record_file_decl(
            &name,
            is_static,
            is_extern,
            &Type::Func {
                ret: Rc::new(ret.clone()),
                params: param_types,
                varargs,
            },
        )?;
        self.syms[fsym].is_func = true;
        self.syms[fsym].defined = true;
        self.syms[fsym].asm_name = asm_name;
        self.syms[fsym].is_weak = is_weak;
        self.syms[fsym].visibility = tail_attrs
            .visibility
            .clone()
            .or_else(|| spec_attrs.visibility.clone());
        self.syms[fsym].section = tail_attrs
            .section
            .clone()
            .or_else(|| spec_attrs.section.clone());
        self.syms[fsym].is_noreturn = tail_attrs.noreturn || spec_attrs.noreturn;
        let sret = if self.struct_return_mem(&ret) {
            Some(self.alloc_local("", Type::Ptr(Rc::new(ret.clone()))))
        } else {
            None
        };
        let va_area = if varargs {
            Some(self.alloc_local(
                "",
                Type::Array(Rc::new(Type::U8), Some(self.va_area_bytes())),
            ))
        } else {
            None
        };
        let param_vla = std::mem::take(&mut self.pending_vla);
        let fn_line = self
            .tok_spans
            .get(self.pos)
            .map(|s| s.line as u32)
            .unwrap_or(1);
        let body = self.parse_block()?;
        let mut body = match body {
            Stmt::Block(v) => v,
            other => vec![other],
        };
        if !param_vla.is_empty() {
            let pdefs = param_vla
                .into_iter()
                .map(|(sym, e)| VarDef { sym, init: Some(e) })
                .collect();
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
        self.syms[fsym].param_ref_kinds = params.iter().map(|&p| self.syms[p].ref_kind).collect();
        self.cxx_register_ns_sym(&name, fsym);
        let ret_id = self.intern_ty(ret);
        let fidx = self.funcs.len();
        if is_constexpr || is_consteval {
            self.cxx_constexpr_fns.insert(fsym, fidx);
        }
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
            ret_ref_kind: RefKind::None,
            is_constexpr,
            is_consteval,
        });
        self.scopes.pop();
        self.in_func = false;
        Ok(())
    }

    pub(super) fn parse_declarator_q(
        &mut self,
        base: Type,
        base_q: QNode,
    ) -> Result<(Option<String>, Type, QNode, GnuAttrs), String> {
        let mut attrs = self.parse_gnu_attrs()?;
        let mut ty = base;
        let mut q = base_q;
        self.last_ref_kind = RefKind::None;
        while self.is_punct("*") {
            self.advance();
            let mut pq = Quals::default();
            loop {
                if self.is_kw("const") || self.is_kw("__const") || self.is_kw("__const__") {
                    pq.is_const = true;
                    self.advance();
                } else if self.is_kw("volatile")
                    || self.is_kw("__volatile")
                    || self.is_kw("__volatile__")
                {
                    pq.is_volatile = true;
                    self.advance();
                } else if self.is_kw("restrict")
                    || self.is_kw("__restrict")
                    || self.is_kw("__restrict__")
                    || self.is_kw("__restrict_arr")
                {
                    pq.is_restrict = true;
                    self.advance();
                } else if self.is_kw("_Atomic") {
                    self.advance();
                    if self.is_punct("(") {
                        self.skip_parens()?;
                    }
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
        if self.cxx_mode {
            if self.is_punct("&&") {
                self.advance();
                self.last_ref_kind = RefKind::RValue;
                ty = Type::Ptr(Rc::new(ty));
                q = QNode::wrap(Quals::default(), q);
            } else if self.is_punct("&") {
                self.advance();
                if self.is_punct("&") {
                    self.advance();
                    self.last_ref_kind = RefKind::RValue;
                } else {
                    self.last_ref_kind = RefKind::LValue;
                }
                ty = Type::Ptr(Rc::new(ty));
                q = QNode::wrap(Quals::default(), q);
            }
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
            let (name, inner_ty, inner_q, inner_attrs) =
                self.parse_declarator_q(placeholder, QNode::default())?;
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
        } else {
            None
        };
        let (ty, q) = self.parse_suffixes_q(ty, q)?;
        let tail_attrs = self.parse_gnu_attrs()?;
        attrs.merge(tail_attrs);
        let ty = self.wrap_vector(ty)?;
        let mode_str = attrs.mode.as_deref().or(self.last_attrs.mode.as_deref());
        let ty = self.apply_mode_attr(ty, mode_str);
        Ok((name, ty, q, attrs))
    }

    pub(super) fn apply_mode_attr(&self, ty: Type, mode: Option<&str>) -> Type {
        let Some(m) = mode else {
            return ty;
        };
        let unsigned = matches!(
            ty,
            Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128 | Type::Bool
        );
        match m {
            "QI" | "byte" => {
                if unsigned {
                    Type::U8
                } else {
                    Type::I8
                }
            }
            "HI" => {
                if unsigned {
                    Type::U16
                } else {
                    Type::I16
                }
            }
            "SI" => {
                if unsigned {
                    Type::U32
                } else {
                    Type::I32
                }
            }
            "DI" => {
                if unsigned {
                    Type::U64
                } else {
                    Type::I64
                }
            }
            "TI" => {
                if unsigned {
                    Type::U128
                } else {
                    Type::I128
                }
            }
            "word" | "pointer" => {
                if self.long_size == 4 {
                    if unsigned {
                        Type::U32
                    } else {
                        Type::I32
                    }
                } else {
                    if unsigned {
                        Type::U64
                    } else {
                        Type::I64
                    }
                }
            }
            "SF" => Type::F32,
            "DF" => Type::F64,
            "XF" => Type::F80,
            _ => ty,
        }
    }

    pub(super) fn parse_suffixes_q(&mut self, ty: Type, q: QNode) -> Result<(Type, QNode), String> {
        let mut dims: Vec<(Option<usize>, Option<SymId>, Quals)> = Vec::new();
        while self.is_punct("[") {
            self.advance();
            let mut aq = Quals::default();
            loop {
                if self.is_kw("const") || self.is_kw("__const") || self.is_kw("__const__") {
                    aq.is_const = true;
                    self.advance();
                } else if self.is_kw("volatile")
                    || self.is_kw("__volatile")
                    || self.is_kw("__volatile__")
                {
                    aq.is_volatile = true;
                    self.advance();
                } else if self.is_kw("restrict")
                    || self.is_kw("__restrict")
                    || self.is_kw("__restrict__")
                    || self.is_kw("__restrict_arr")
                    || self.is_kw("_Restrict")
                {
                    aq.is_restrict = true;
                    self.advance();
                } else if self.is_kw("static") {
                    self.advance();
                } else {
                    break;
                }
            }
            let mut size: Option<usize> = None;
            let mut vla_dim: Option<SymId> = None;
            if self.is_punct("*")
                && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "]")
            {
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
            self.skip_cxx_fn_qualifiers();
            ty = Type::Func {
                ret: Rc::new(ty),
                params: pl.types,
                varargs: pl.varargs,
            };
            q = QNode {
                quals: Quals::default(),
                inner: Some(Box::new(q)),
                params: pl.quals,
            };
        }
        Ok((ty, q))
    }

    pub(super) fn skip_cxx_fn_qualifiers(&mut self) {
        if !self.cxx_mode {
            return;
        }
        loop {
            if self.is_kw("const")
                || self.is_kw("volatile")
                || self.is_kw("override")
                || self.is_kw("final")
            {
                self.advance();
            } else if self.is_kw("noexcept") || self.is_kw("throw") {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    let mut depth = 1usize;
                    while depth > 0 && !self.at_end() {
                        if self.is_punct("(") {
                            depth += 1;
                        } else if self.is_punct(")") {
                            depth -= 1;
                        }
                        self.advance();
                    }
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn parse_type_name(&mut self) -> Result<Type, String> {
        Ok(self.parse_type_name_q()?.0)
    }

    pub(super) fn parse_type_name_q(&mut self) -> Result<(Type, QNode, GnuAttrs), String> {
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

    pub(super) fn parse_func_params(&mut self) -> Result<ParamList, String> {
        let open_pos = self.pos;
        self.expect_punct("(")?;
        let mut types: Vec<TRef> = vec![];
        let mut pquals: Vec<QNode> = vec![];
        let mut varargs = false;
        loop {
            if self.is_punct(")") {
                break;
            }
            if self.is_punct("...") {
                self.advance();
                varargs = true;
                break;
            }
            if self.is_punct(",") {
                self.advance();
                continue;
            }
            let (ty, base_q) = self.parse_type_spec_q()?;
            let spec_align = self.pending_align;
            let (pname, pty, pq, d_attrs) = self.parse_declarator_q(ty, base_q)?;
            if self.collect_params_at == Some(open_pos) {
                let (adj, adj_q) = match pty.clone() {
                    Type::Array(e, _) | Type::Vla(e, _) => {
                        (Type::Ptr(e), QNode::wrap(pq.quals, pq.child()))
                    }
                    Type::Func { .. } => (
                        Type::Ptr(Rc::new(pty.clone())),
                        QNode::wrap(Quals::default(), pq.clone()),
                    ),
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
            if self.is_punct(",") {
                self.advance();
                continue;
            }
            break;
        }
        self.expect_punct(")")?;
        if types.len() == 1 && matches!(*types[0], Type::Void) && !varargs {
            types.clear();
            pquals.clear();
        }
        self.param_spans.push((open_pos, types.clone()));
        Ok(ParamList {
            types,
            quals: pquals,
            varargs,
        })
    }
}
