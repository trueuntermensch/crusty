use super::*;

impl<'a> CodeGen<'a> {
    // ---------- globals ----------
    pub(super) fn gen_globals(&mut self, used_syms: &HashSet<SymId>) {
        if self.parser.globals.is_empty()
            && self.parser.aliases.is_empty()
            && self.parser.weak_externs.is_empty()
        {
            return;
        }
        let globals: Vec<(
            String,
            Type,
            Option<Expr>,
            Option<usize>,
            bool,
            bool,
            bool,
            Option<String>,
            Option<String>,
            bool,
        )> = self
            .parser
            .globals
            .iter()
            .filter(|g| {
                let sym = &self.parser.syms[g.sym];
                !g.is_static || sym.is_used || sym.section.is_some() || used_syms.contains(&g.sym)
            })
            .map(|g| {
                let sym = &self.parser.syms[g.sym];
                let is_ro = sym.qnode.quals.is_const
                    && !sym.qnode.quals.is_volatile
                    && (!self.pic || is_scalar_int_or_float_ty(self.parser.ty(sym.ty)));
                (
                    sym.link_name().to_string(),
                    self.parser.ty(sym.ty).clone(),
                    g.init.clone(),
                    sym.align,
                    g.is_static,
                    g.tls,
                    sym.is_weak,
                    sym.visibility.clone(),
                    sym.section.clone(),
                    is_ro,
                )
            })
            .collect();
        #[derive(PartialEq, Eq)]
        enum Sec {
            Data,
            Bss,
            Rodata,
            Tdata,
            Tbss,
            Custom(String),
            CustomBss(String),
            CustomRo(String),
        }
        let mut cur_sec = Sec::Data;
        for (name, ty, init, explicit_align, is_static, tls, is_weak, visibility, section, is_ro) in
            globals
        {
            #[cfg(feature = "dwarf")]
            if self.emit_dwarf_meta && !tls && !name.is_empty() {
                let decl_line = self
                    .parser
                    .globals
                    .iter()
                    .find(|g| self.parser.syms[g.sym].link_name() == name)
                    .map(|g| self.parser.syms[g.sym].decl_line)
                    .unwrap_or(1)
                    .max(1);
                let tdesc = dwarf_type_desc(self.target, &self.parser.resolve_ty(&ty));
                self.data_lines.push(format!(
                    ".crusty_dbg_global {} {} {} {}",
                    name, decl_line, tdesc, is_static as u8
                ));
            }
            let target_sec = if let Some(sec_name) = section {
                Sec::Custom(sec_name)
            } else if tls {
                if init.is_some() {
                    Sec::Tdata
                } else {
                    Sec::Tbss
                }
            } else if init.is_none() {
                if self.data_sections {
                    Sec::CustomBss(format!(".bss.{}", name))
                } else {
                    Sec::Bss
                }
            } else if is_ro {
                if self.data_sections {
                    Sec::CustomRo(format!(".rodata.{}", name))
                } else {
                    Sec::Rodata
                }
            } else if self.data_sections {
                Sec::Custom(format!(".data.{}", name))
            } else {
                Sec::Data
            };
            if target_sec != cur_sec {
                match &target_sec {
                    Sec::Data => self.data_lines.push(".section .data".into()),
                    Sec::Bss => self.data_lines.push(".section .bss".into()),
                    Sec::Rodata => self.data_lines.push(".section .rodata".into()),
                    Sec::Tdata => self.data_lines.push(format!(
                        ".section .tdata,\"awT\",{}progbits",
                        self.b.elf_type_prefix()
                    )),
                    Sec::Tbss => self.data_lines.push(format!(
                        ".section .tbss,\"awT\",{}nobits",
                        self.b.elf_type_prefix()
                    )),
                    Sec::Custom(sec_name) => self.data_lines.push(format!(
                        ".section {},\"aw\",{}progbits",
                        sec_name,
                        self.b.elf_type_prefix()
                    )),
                    Sec::CustomBss(sec_name) => self.data_lines.push(format!(
                        ".section {},\"aw\",{}nobits",
                        sec_name,
                        self.b.elf_type_prefix()
                    )),
                    Sec::CustomRo(sec_name) => self.data_lines.push(format!(
                        ".section {},\"a\",{}progbits",
                        sec_name,
                        self.b.elf_type_prefix()
                    )),
                }
                cur_sec = target_sec;
            }
            let align = explicit_align
                .unwrap_or_else(|| self.type_align(&ty))
                .max(1);
            self.data_lines.push(format!(".balign {}", align));
            if !is_static {
                let dir = if is_weak { ".weak" } else { ".globl" };
                self.data_lines.push(format!("{} {}", dir, name));
            }
            let eff_vis = visibility.as_deref().or({
                if !is_static {
                    self.default_visibility.as_deref()
                } else {
                    None
                }
            });
            if let Some(vis) = eff_vis {
                match vis {
                    "hidden" => self.data_lines.push(format!(".hidden {}", name)),
                    "protected" => self.data_lines.push(format!(".protected {}", name)),
                    "internal" => self.data_lines.push(format!(".internal {}", name)),
                    _ => {}
                }
            }
            self.data_lines.push(format!(
                ".type {}, {}object",
                name,
                self.b.elf_type_prefix()
            ));
            let obj_sz = self.type_size(&ty).max(1);
            match init {
                Some(init) => self.emit_global_init(&name, &ty, &init),
                None => {
                    let sz = if tls {
                        self.type_size(&ty)
                    } else {
                        self.type_size(&ty).max(8)
                    };
                    self.data_lines.push(format!("{}: .zero {}", name, sz));
                }
            }
            self.data_lines.push(format!(".size {}, {}", name, obj_sz));
        }
        for (alias_name, target_name, is_weak) in &self.parser.aliases {
            self.data_lines.push(format!(
                "{} {}",
                if *is_weak { ".weak" } else { ".globl" },
                alias_name
            ));
            self.data_lines
                .push(format!(".set {}, {}", alias_name, target_name));
        }
        for w in &self.parser.weak_externs {
            self.data_lines.push(format!(".weak {}", w));
        }
        if cur_sec != Sec::Data {
            self.data_lines.push(".section .data".into());
        }
    }

    /// Emit the static data for a global object with an initializer.
    pub(super) fn emit_global_init(&mut self, name: &str, ty: &Type, init: &Expr) {
        let size = self.type_size(ty);
        // Scalar `float`: stored as a rounded double in an 8-byte cell.
        if matches!(ty, Type::F32) {
            let v = self.float_const(init).unwrap_or(0.0);
            self.data_lines
                .push(format!("{}: .long {}", name, (v as f32).to_bits()));
            return;
        }
        // Wide string array: emit code units directly.
        if let (Type::Array(elem, Some(n)), Expr::WStr(s, kind)) = (ty, init) {
            let units = crate::ast::wstr_units(s, *kind);
            let esz = self.type_size(elem);
            let dir = if esz == 2 {
                ".word"
            } else if esz == 4 {
                ".long"
            } else {
                ".quad"
            };
            let mut vals: Vec<String> = Vec::new();
            for i in 0..*n {
                vals.push(
                    units
                        .get(i)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| "0".to_string()),
                );
            }
            self.data_lines
                .push(format!("{}: {} {}", name, dir, vals.join(", ")));
            return;
        }
        // `char s[] = "..."` / `char s[N] = "..."`: emit the bytes directly.
        if let (Type::Array(elem, Some(n)), Expr::Str(bytes)) = (ty, init) {
            if matches!(**elem, Type::I8 | Type::U8 | Type::Bool) {
                let mut vals: Vec<String> = Vec::new();
                for i in 0..*n {
                    let b = if i < bytes.len() { bytes[i] } else { 0 };
                    vals.push(b.to_string());
                }
                self.data_lines
                    .push(format!("{}: .byte {}", name, vals.join(", ")));
                return;
            }
        }
        let mut leaves: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        match init {
            Expr::InitList(entries) => {
                let mut i = 0;
                self.lower_init(ty, 0, entries, &mut i, &mut leaves);
            }
            other => leaves.push((0, ty.clone(), other.clone(), None)),
        }
        // Expand complex leaves into their real/imag scalar parts.
        let mut expanded: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        for (off, lty, val, bit) in leaves {
            if let Type::Complex(el) = &lty {
                let esz = self.type_size(el);
                let (re, im) = match self.cx_static_parts(&val, &std::collections::HashMap::new()) {
                    Some((r, i)) => (Expr::Float(r), Expr::Float(i)),
                    None => match &val {
                        Expr::ComplexLit { re, im, .. } => (
                            self.parser.expr_ref(*re).clone(),
                            self.parser.expr_ref(*im).clone(),
                        ),
                        Expr::InitList(entries) => {
                            let mut parts: Vec<Expr> =
                                entries.iter().map(|e| e.value.clone()).collect();
                            while parts.len() < 2 {
                                parts.push(Expr::Float(0.0));
                            }
                            (parts[0].clone(), parts[1].clone())
                        }
                        other => (other.clone(), Expr::Float(0.0)),
                    },
                };
                expanded.push((off, el.as_ref().clone(), re, bit));
                expanded.push((off + esz, el.as_ref().clone(), im, bit));
            } else {
                expanded.push((off, lty, val, bit));
            }
        }
        let leaves = expanded;
        // Same offset written twice (designated overlaps): last one wins.
        // Bitfield leaves are packed into bytes and OR-ed together, so several
        // fields sharing a storage unit survive.
        let mut scalars: BTreeMap<usize, (Type, Expr)> = BTreeMap::new();
        let mut bytes: BTreeMap<usize, u8> = BTreeMap::new();
        for (off, lty, val, bit) in leaves {
            match bit {
                None => {
                    scalars.insert(off, (lty, val));
                }
                Some((bit_off, width)) => {
                    let mask = if width >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << width) - 1
                    };
                    let v = ((self.int_const(&val) as u64 & mask) as u128) << bit_off;
                    let field_bits = if width >= 64 { u64::MAX } else { mask };
                    let field_mask = (field_bits as u128) << bit_off;
                    let nbytes = (bit_off + width).div_ceil(8);
                    for i in 0..nbytes {
                        let bm = ((field_mask >> (8 * i)) & 0xff) as u8;
                        let b = ((v >> (8 * i)) & 0xff) as u8;
                        let e = bytes.entry(off + i).or_insert(0);
                        *e = (*e & !bm) | b;
                    }
                }
            }
        }
        let mut items: Vec<(usize, Option<(Type, Expr)>, Option<u8>)> = vec![];
        for (o, se) in scalars {
            items.push((o, Some(se), None));
        }
        for (o, b) in bytes {
            items.push((o, None, Some(b)));
        }
        items.sort_by_key(|it| it.0);

        let mut out: Vec<String> = vec![];
        let mut cursor = 0usize;
        let mut pending_label = true;
        for (off, scalar, byte) in items {
            if off < cursor {
                continue;
            }
            if off > cursor {
                let z = off - cursor;
                if pending_label {
                    out.push(format!("{}: .zero {}", name, z));
                    pending_label = false;
                } else {
                    out.push(format!(".zero {}", z));
                }
                cursor = off;
            }
            if let Some(b) = byte {
                if pending_label {
                    out.push(format!("{}: .byte {}", name, b));
                    pending_label = false;
                } else {
                    out.push(format!(".byte {}", b));
                }
                cursor += 1;
                continue;
            }
            let Some((lty, val)) = scalar else { continue };
            let dir = self.directive_for(&lty, &val);
            match dir {
                Some((text, width)) => {
                    if pending_label {
                        out.push(format!("{}: {}", name, text));
                        pending_label = false;
                    } else {
                        out.push(text);
                    }
                    cursor += width;
                }
                None => {
                    let z = self.type_size(&lty);
                    if z > 0 {
                        if pending_label {
                            out.push(format!("{}: .zero {}", name, z));
                            pending_label = false;
                        } else {
                            out.push(format!(".zero {}", z));
                        }
                        cursor += z;
                    }
                }
            }
        }
        if pending_label {
            out.push(format!("{}: .zero {}", name, size.max(1)));
        } else if cursor < size {
            out.push(format!(".zero {}", size - cursor));
        }
        self.data_lines.extend(out);
    }

    /// One `.data` directive for a scalar leaf. Returns (text, bytes covered).
    pub(super) fn directive_for(&mut self, ty: &Type, val: &Expr) -> Option<(String, usize)> {
        match ty {
            Type::Bool | Type::I8 | Type::U8 => Some((format!(".byte {}", self.int_const(val)), 1)),
            Type::I16 | Type::U16 => Some((format!(".word {}", self.int_const(val)), 2)),
            Type::I32 | Type::U32 => Some((format!(".long {}", self.int_const(val)), 4)),
            Type::F32 => {
                let bits = self
                    .float_const(val)
                    .map(|f| (f as f32).to_bits())
                    .unwrap_or(0);
                Some((format!(".long {}", bits), 4))
            }
            Type::F64 => {
                let bits = self.float_const(val).map(f64::to_bits).unwrap_or(0);
                Some((format!(".quad {}", bits), 8))
            }
            Type::F80 => {
                if self.target == Target::X86_64 {
                    if let Expr::F80Lit(b) = val {
                        // Exact tbyte bytes (a float_const round-trip via
                        // f64 would lose long double precision).
                        let parts: Vec<String> = b.iter().map(|x| x.to_string()).collect();
                        return Some((format!(".byte {}", parts.join(", ")), 16));
                    }
                    let v = self.float_const(val).unwrap_or(0.0);
                    Some((format!(".tfloat {}", v), 10))
                } else if self.target.has_ieee_f128() {
                    let bits = if let Expr::F80Lit(b) = val {
                        crate::ast::f80_to_ieee128(b)
                    } else {
                        let f = self.float_const(val).unwrap_or(0.0);
                        f64_to_ieee128(f)
                    };
                    Some((
                        format!(
                            ".quad {}\n.quad {}",
                            bits as u64 as i64,
                            (bits >> 64) as u64 as i64
                        ),
                        16,
                    ))
                } else {
                    // ARM32: long double is 64-bit IEEE double.
                    let bits = self.float_const(val).map(f64::to_bits).unwrap_or(0);
                    Some((format!(".quad {}", bits), 8))
                }
            }
            Type::Decimal32 => Some((
                format!(".long {}", self.decimal_bits_const(val, 32) as u32),
                4,
            )),
            Type::Decimal64 => Some((
                format!(".quad {}", self.decimal_bits_const(val, 64) as u64 as i64),
                8,
            )),
            Type::Decimal128 => {
                let b = self.decimal_bits_const(val, 128);
                Some((
                    format!(
                        ".quad {}\n.quad {}",
                        b as u64 as i64,
                        (b >> 64) as u64 as i64
                    ),
                    16,
                ))
            }
            Type::I64 | Type::U64 => Some((format!(".quad {}", self.int_const(val)), 8)),
            Type::Ptr(_) | Type::Func { .. } => {
                let is_ptr32 = matches!(self.target, Target::Arm | Target::X86);
                let label = match val {
                    Expr::Str(s) => Some(self.gen_str(s)),
                    Expr::WStr(s, kind) => Some(self.gen_wstr(s, *kind)),
                    Expr::LabelAddr { func, label } => {
                        Some(format!(".Lgt{}_{}_{}", func.len(), func, label))
                    }
                    other => self.sym_addr(other).map(|(name, off)| {
                        if off == 0 {
                            name
                        } else {
                            format!("{}{:+}", name, off)
                        }
                    }),
                };
                match label {
                    Some(l) => {
                        if is_ptr32 {
                            Some((format!(".long {}", l), 4))
                        } else {
                            Some((format!(".quad {}", l), 8))
                        }
                    }
                    None => {
                        if is_ptr32 {
                            Some((format!(".long {}", self.int_const(val) as i32), 4))
                        } else {
                            Some((format!(".quad {}", self.int_const(val)), 8))
                        }
                    }
                }
            }
            _ => None,
        }
    }

    pub(super) fn emit_global_addr(&mut self, sym: SymId, name: &str) {
        if matches!(
            self.parser.syms[sym].visibility.as_deref(),
            Some("hidden" | "internal")
        ) {
            self.b.str_addr(name);
        } else {
            self.b.global_addr(name);
        }
    }

    /// Address of a compound literal object: static storage goes
    /// through its global symbol, block-scope through its stack slot.
    pub(super) fn compound_lit_addr(&mut self, sym: SymId) {
        if self.parser.syms[sym].is_global {
            let name = self.parser.syms[sym].link_name().to_string();
            self.emit_global_addr(sym, &name);
        } else {
            let slot = self.sym_slot(sym);
            self.b.local_addr(slot);
        }
    }

    /// Resolve a constant address expression to `(symbol, byte offset)`.
    pub(super) fn sym_addr(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::CompoundLit { sym, .. } => {
                Some((self.parser.syms[*sym].link_name().to_string(), 0))
            }
            Expr::Ident(sym) => {
                if self.parser.syms[*sym].const_value.is_some() {
                    None
                } else {
                    Some((self.parser.syms[*sym].link_name().to_string(), 0))
                }
            }
            Expr::Str(_) => None,
            Expr::UnaryOp(UnOp::Addr, inner) => self.sym_addr_lvalue(self.parser.expr_ref(*inner)),
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(self.parser.expr_ref(*inner)),
            Expr::Index(base, idx) => {
                let base = self.parser.expr_ref(*base);
                let idx = self.parser.expr_ref(*idx);
                let (name, off) = self.sym_addr_value(base)?;
                let i = self.parser.const_eval(idx)?;
                let elem = match self.parser.expr_type(base) {
                    Type::Array(t, _) | Type::Ptr(t) => self.type_size(&t),
                    _ => 1,
                };
                Some((name, off + i * elem as i64))
            }
            Expr::BinOp(BinOp::Add, a, b) => {
                let a = self.parser.expr_ref(*a);
                let b = self.parser.expr_ref(*b);
                if let Some((name, off)) = self.sym_addr(a) {
                    if let Some(v) = self.parser.const_eval(b) {
                        return Some((name, off + v));
                    }
                }
                let (name, off) = self.sym_addr(b)?;
                let v = self.parser.const_eval(a)?;
                Some((name, off + v))
            }
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.sym_addr(self.parser.expr_ref(*inner))
            }
            _ => None,
        }
    }

    pub(super) fn sym_addr_value(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::Ident(sym) => {
                if self.parser.syms[*sym].const_value.is_some() {
                    None
                } else {
                    Some((self.parser.syms[*sym].link_name().to_string(), 0))
                }
            }
            Expr::Field(..) if matches!(self.parser.expr_type(e), Type::Array(..)) => {
                self.sym_addr_lvalue(e)
            }
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(self.parser.expr_ref(*inner)),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.sym_addr_value(self.parser.expr_ref(*inner))
            }
            other => self.sym_addr(other),
        }
    }

    pub(super) fn sym_addr_lvalue(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::CompoundLit { sym, .. } => {
                Some((self.parser.syms[*sym].link_name().to_string(), 0))
            }
            Expr::Ident(sym) => {
                if self.parser.syms[*sym].const_value.is_some() {
                    None
                } else {
                    Some((self.parser.syms[*sym].link_name().to_string(), 0))
                }
            }
            Expr::Index(base, idx) => {
                let base = self.parser.expr_ref(*base);
                let idx = self.parser.expr_ref(*idx);
                let (name, off) = self.sym_addr_value(base)?;
                let i = self.parser.const_eval(idx)?;
                let elem = match self.parser.expr_type(base) {
                    Type::Array(t, _) | Type::Ptr(t) => self.type_size(&t),
                    _ => 1,
                };
                Some((name, off + i * elem as i64))
            }
            Expr::Field(base, name) => {
                let base = self.parser.expr_ref(*base);
                let (gname, off) = self.sym_addr_lvalue(base)?;
                let fo = self.parser.field_offset(&self.parser.expr_type(base), name);
                Some((gname, off + fo as i64))
            }
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(self.parser.expr_ref(*inner)),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.sym_addr_lvalue(self.parser.expr_ref(*inner))
            }
            other => self.sym_addr(other),
        }
    }

    pub(super) fn int_const(&self, val: &Expr) -> i64 {
        self.parser.const_eval(val).unwrap_or_else(|| match val {
            Expr::Float(f) => *f as i64,
            Expr::F80Lit(b) => crate::ast::f80_to_f64(b) as i64,
            _ => 0,
        })
    }

    /// Constant-evaluate a static-initializer complex expression,
    /// following parser desugaring (materialized temps in StmtExpr
    /// assigns, `__real__`/`__imag__` parts over those temps).
    pub(super) fn cx_static_parts(
        &self,
        e: &Expr,
        env: &std::collections::HashMap<SymId, (f64, f64)>,
    ) -> Option<(f64, f64)> {
        match e {
            Expr::ComplexLit { re, im, .. } => Some((
                self.scalar_static(self.parser.expr_ref(*re), env)?,
                self.scalar_static(self.parser.expr_ref(*im), env)?,
            )),
            Expr::StmtExpr { stmts, value } => {
                let mut env = env.clone();
                for stmt in stmts {
                    match stmt {
                        Stmt::Expr(Expr::Assign(AssignOp::Set, l, r)) => {
                            let l = self.parser.expr_ref(*l);
                            let r = self.parser.expr_ref(*r);
                            if let Expr::Ident(sym) = l {
                                let v = self
                                    .cx_static_parts(r, &env)
                                    .or_else(|| self.scalar_static(r, &env).map(|x| (x, 0.0)))?;
                                env.insert(*sym, v);
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
                self.cx_static_parts(self.parser.expr_ref(*value), &env)
            }
            Expr::Ident(sym) => env.get(sym).copied(),
            Expr::Cast(to, inner) => {
                if matches!(self.parser.ty(*to), Type::Complex(_)) {
                    self.cx_static_parts(self.parser.expr_ref(*inner), env)
                } else {
                    self.scalar_static(e, env).map(|v| (v, 0.0))
                }
            }
            Expr::Qual(_, inner) => self.cx_static_parts(self.parser.expr_ref(*inner), env),
            Expr::Cond(c, a, b) => {
                let cv = self.scalar_static(self.parser.expr_ref(*c), env)?;
                if cv != 0.0 {
                    self.cx_static_parts(self.parser.expr_ref(*a), env)
                } else {
                    self.cx_static_parts(self.parser.expr_ref(*b), env)
                }
            }
            other => self.scalar_static(other, env).map(|v| (v, 0.0)),
        }
    }

    pub(super) fn scalar_static(
        &self,
        e: &Expr,
        env: &std::collections::HashMap<SymId, (f64, f64)>,
    ) -> Option<f64> {
        // Pure constant subexpressions go through the parser evaluator
        // (exact integer semantics included).
        fn has_env_ref(ea: &crate::ast::AstArena<Expr>, e: &Expr) -> bool {
            match e {
                Expr::Ident(_) | Expr::ComplexPart { .. } => true,
                Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::UnaryOp(_, a) => {
                    has_env_ref(ea, ea.get(*a))
                }
                Expr::BinOp(_, a, b) => has_env_ref(ea, ea.get(*a)) || has_env_ref(ea, ea.get(*b)),
                Expr::Cond(c, a, b) => {
                    has_env_ref(ea, ea.get(*c))
                        || has_env_ref(ea, ea.get(*a))
                        || has_env_ref(ea, ea.get(*b))
                }
                Expr::ComplexLit { re, im, .. } => {
                    has_env_ref(ea, ea.get(*re)) || has_env_ref(ea, ea.get(*im))
                }
                _ => false,
            }
        }
        if !has_env_ref(&self.parser.expr_arena, e) {
            return self.parser.const_eval_f64(e);
        }
        match e {
            Expr::ComplexPart { imag, e: inner } => {
                let inner_e = self.parser.expr_ref(*inner);
                if let Expr::Ident(sym) = inner_e {
                    let p = env.get(sym)?;
                    Some(if *imag { p.1 } else { p.0 })
                } else {
                    let p = self.cx_static_parts(inner_e, env)?;
                    Some(if *imag { p.1 } else { p.0 })
                }
            }
            Expr::Ident(sym) => env.get(sym).map(|p| p.0),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.scalar_static(self.parser.expr_ref(*inner), env)
            }
            Expr::UnaryOp(op, a) => {
                let a = self.parser.expr_ref(*a);
                match op {
                    UnOp::Neg => Some(-self.scalar_static(a, env)?),
                    UnOp::Plus => self.scalar_static(a, env),
                    UnOp::Not => Some((self.scalar_static(a, env)? == 0.0) as i64 as f64),
                    _ => None,
                }
            }
            Expr::BinOp(op, a, b) => {
                let x = self.scalar_static(self.parser.expr_ref(*a), env)?;
                let y = self.scalar_static(self.parser.expr_ref(*b), env)?;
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
                    BinOp::LogAnd => Some((x != 0.0 && y != 0.0) as i64 as f64),
                    BinOp::LogOr => Some((x != 0.0 || y != 0.0) as i64 as f64),
                    _ => None,
                }
            }
            Expr::Cond(c, a, b) => {
                if self.scalar_static(self.parser.expr_ref(*c), env)? != 0.0 {
                    self.scalar_static(self.parser.expr_ref(*a), env)
                } else {
                    self.scalar_static(self.parser.expr_ref(*b), env)
                }
            }
            _ => None,
        }
    }

    pub(super) fn decimal_bits_const(&self, val: &Expr, width: u8) -> u128 {
        match val {
            Expr::DecimalLit { bits, .. } => *bits,
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.decimal_bits_const(self.parser.expr_ref(*inner), width)
            }
            Expr::UnaryOp(UnOp::Neg, inner) => {
                self.decimal_bits_const(self.parser.expr_ref(*inner), width)
                    ^ (1u128 << (width as u32 - 1))
            }
            Expr::UnaryOp(UnOp::Plus, inner) => {
                self.decimal_bits_const(self.parser.expr_ref(*inner), width)
            }
            Expr::Int(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![v.unsigned_abs()]));
                crate::ast::encode_bid_digits(*v < 0, &d, 0, width)
            }
            Expr::UInt(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![*v]));
                crate::ast::encode_bid_digits(false, &d, 0, width)
            }
            Expr::Char(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![v.unsigned_abs()]));
                crate::ast::encode_bid_digits(*v < 0, &d, 0, width)
            }
            Expr::F80Lit(b) => crate::ast::encode_bid_from_f64(crate::ast::f80_to_f64(b), width),
            _ => self
                .float_const(val)
                .map(|f| crate::ast::encode_bid_from_f64(f, width))
                .unwrap_or(0),
        }
    }

    pub(super) fn float_const(&self, val: &Expr) -> Option<f64> {
        match val {
            Expr::Float(f) => Some(*f),
            Expr::F80Lit(b) => Some(crate::ast::f80_to_f64(b)),
            Expr::Int(v) => Some(*v as f64),
            Expr::UInt(v) => Some(*v as f64),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                self.float_const(self.parser.expr_ref(*inner))
            }
            Expr::UnaryOp(UnOp::Neg, inner) => {
                self.float_const(self.parser.expr_ref(*inner)).map(|v| -v)
            }
            Expr::UnaryOp(UnOp::Plus, inner) => self.float_const(self.parser.expr_ref(*inner)),
            Expr::BinOp(op, a, b) => {
                // Integer arithmetic keeps C semantics (truncating division),
                // floating point is evaluated as f64.
                if !is_double_ty(&self.parser.expr_type(val)) {
                    return self.parser.const_eval(val).map(|v| v as f64);
                }
                let x = self.float_const(self.parser.expr_ref(*a))?;
                let y = self.float_const(self.parser.expr_ref(*b))?;
                match op {
                    BinOp::Add => Some(x + y),
                    BinOp::Sub => Some(x - y),
                    BinOp::Mul => Some(x * y),
                    BinOp::Div => Some(x / y),
                    _ => None,
                }
            }
            _ => self.parser.const_eval(val).map(|v| v as f64),
        }
    }

    /// Immediate subobjects of an aggregate: (offset, type, designator step,
    /// bitfield (bit offset in byte, width)). Bitfields must use the same
    /// layout as member access, otherwise an initializer would store the
    /// value at a byte boundary instead of packing the bits.
    pub(super) fn subobjects(
        &self,
        ty: &Type,
    ) -> Vec<(usize, Type, DesignatorStep, Option<(usize, usize)>)> {
        match ty {
            Type::Array(elem, Some(n)) => {
                let es = self.type_size(elem);
                (0..*n)
                    .map(|i| (i * es, (**elem).clone(), DesignatorStep::Index(i), None))
                    .collect()
            }
            Type::Vector(elem, n) => {
                let es = self.type_size(elem);
                (0..*n)
                    .map(|i| (i * es, (**elem).clone(), DesignatorStep::Index(i), None))
                    .collect()
            }
            Type::Struct { .. } => {
                let (is_union, packed) = match ty {
                    Type::Struct {
                        is_union, packed, ..
                    } => (*is_union, *packed),
                    _ => (false, false),
                };
                let Some(fields) = self.parser.resolve_struct(ty) else {
                    return vec![];
                };
                self.compute_layout(&fields, is_union, packed)
                    .into_iter()
                    .map(|l| (l.byte_off, l.ty, DesignatorStep::Field(l.name), l.bit))
                    .collect()
            }
            _ => vec![],
        }
    }

    /// Lower an initializer list into flat scalar assignments
    /// `(offset, type, expr, bitfield (bit_off, width))`.
    pub(super) fn lower_init(
        &self,
        ty: &Type,
        base_off: usize,
        entries: &[InitEntry],
        idx: &mut usize,
        out: &mut Vec<(usize, Type, Expr, Option<(usize, usize)>)>,
    ) {
        // A string literal initializing a character array subobject (e.g. a
        // struct member `char lang[32] = "en"`): expand to per-byte leaves.
        if let Type::Array(elem, Some(n)) = ty {
            if matches!(**elem, Type::I8 | Type::U8 | Type::Bool) {
                if let Some(ent) = entries.get(*idx) {
                    if ent.designator.is_empty() {
                        if let Expr::Str(bytes) = &ent.value {
                            for i in 0..*n {
                                let b = if i < bytes.len() { bytes[i] } else { 0 };
                                out.push((
                                    base_off + i,
                                    (**elem).clone(),
                                    Expr::Char(b as i64),
                                    None,
                                ));
                            }
                            *idx += 1;
                            return;
                        }
                    }
                }
            }
        }
        let subs = self.subobjects(ty);
        if subs.is_empty() {
            if *idx < entries.len() {
                if !matches!(entries[*idx].value, Expr::InitList(_)) {
                    out.push((base_off, ty.clone(), entries[*idx].value.clone(), None));
                }
                *idx += 1;
            }
            return;
        }
        let mut si = 0usize;
        while *idx < entries.len() {
            let ent = &entries[*idx];
            if !ent.designator.is_empty() {
                let step = ent.designator[0].clone();
                let Some(pos) = subs.iter().position(|s| s.2 == step) else {
                    *idx += 1;
                    continue;
                };
                let (off, sty, _, bit) = subs[pos].clone();
                let rest = &ent.designator[1..];
                if rest.is_empty() {
                    self.assign_one(&sty, base_off + off, bit, &ent.value, out);
                } else {
                    let e2 = InitEntry {
                        designator: rest.to_vec(),
                        value: ent.value.clone(),
                    };
                    let mut j = 0;
                    self.lower_init(&sty, base_off + off, &[e2], &mut j, out);
                }
                *idx += 1;
                si = pos + 1;
                continue;
            }
            if si >= subs.len() {
                break;
            }
            let (off, sty, _, bit) = subs[si].clone();
            match &ent.value {
                Expr::InitList(inner) => {
                    *idx += 1;
                    let mut j = 0;
                    self.lower_init(&sty, base_off + off, inner, &mut j, out);
                }
                _ if is_aggregate(&sty)
                    && (matches!(ent.value, Expr::Str(_))
                        || !is_aggregate(&self.parser.expr_type(&ent.value))) =>
                {
                    // Braces omitted: the following entries initialize this
                    // subobject's members.
                    self.lower_init(&sty, base_off + off, entries, idx, out);
                }
                _ if is_aggregate(&sty) => {
                    // A whole aggregate value (already braced or an lvalue).
                    out.push((base_off + off, sty.clone(), ent.value.clone(), bit));
                    *idx += 1;
                }
                _ => {
                    out.push((base_off + off, sty.clone(), ent.value.clone(), bit));
                    *idx += 1;
                }
            }
            si += 1;
        }
    }

    pub(super) fn assign_one(
        &self,
        ty: &Type,
        off: usize,
        bit: Option<(usize, usize)>,
        value: &Expr,
        out: &mut Vec<(usize, Type, Expr, Option<(usize, usize)>)>,
    ) {
        match value {
            Expr::InitList(inner) => {
                let mut j = 0;
                self.lower_init(ty, off, inner, &mut j, out);
            }
            _ if bit.is_none() && is_aggregate(ty) => {
                if matches!(value, Expr::Str(_)) {
                    // A string literal initializing a char array subobject is
                    // expanded to per-byte stores by lower_init.
                    let e = InitEntry {
                        designator: vec![],
                        value: value.clone(),
                    };
                    let mut j = 0;
                    self.lower_init(ty, off, &[e], &mut j, out);
                } else {
                    // Any other aggregate value is copied as a whole.
                    out.push((off, ty.clone(), value.clone(), None));
                }
            }
            _ => out.push((off, ty.clone(), value.clone(), bit)),
        }
    }

    pub(super) fn zero_local(&mut self, slot: usize, size: usize) {
        let mut off = 0usize;
        while off < size {
            let rem = size - off;
            let (ty, w) = if rem >= 8 {
                (Type::I64, 8)
            } else if rem >= 4 {
                (Type::I32, 4)
            } else if rem >= 2 {
                (Type::I16, 2)
            } else {
                (Type::I8, 1)
            };
            self.b.imm(0);
            self.b.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.b.pop_second();
            self.b.store_ind(&ty);
            off += w;
        }
    }

    pub(super) fn store_local_at(&mut self, slot: usize, off: usize, ty: &Type, val: &Expr) {
        let vty = self.parser.expr_type(val);
        // A whole aggregate subobject initialized from an lvalue or a compound
        // literal must be copied, not truncated to its first member.
        if is_aggregate(ty) {
            let by_addr = matches!(
                val,
                Expr::Ident(_)
                    | Expr::Index(..)
                    | Expr::Field(..)
                    | Expr::PtrField(..)
                    | Expr::UnaryOp(UnOp::Deref, _)
                    | Expr::Str(_)
                    | Expr::CompoundLit { .. }
                    | Expr::StmtExpr { .. }
            ) || matches!(val, Expr::Call { .. });
            if by_addr {
                self.eval_lvalue(val);
                self.b.push();
                self.b.local_addr(slot);
                self.b.add_const(off);
                self.b.pop_second();
                self.b.copy_ind(ty);
                return;
            }
        }
        if matches!(ty, Type::Complex(_)) {
            // Complex leaf: eval leaves a temp address in acc (converting
            // scalar/foreign-element values as needed); copy it out.
            let sp_before = self.sp_off;
            self.eval_cx_typed(val, ty);
            self.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.pop_second();
            self.b.copy_ind(ty);
            let leaked = self.sp_off - sp_before;
            if leaked > 0 {
                self.drop_slots(leaked / self.b.slot());
            }
            return;
        }
        if self.is_f80(ty) {
            self.eval(val);
            self.cast_conv(&vty, ty);
            self.b.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.b.f80_store_ind();
            self.drop_slots(2);
            return;
        }
        self.eval(val);
        if self.is_f80(&vty) {
            self.cast_conv(&vty, ty);
        } else if is_double_ty(ty) && !is_double_ty(&vty) {
            self.b.cast(&vty, &Type::F64);
        } else if matches!(ty, Type::Bool) {
            self.b.cast(&vty, &Type::Bool);
        } else if is_int_ty(ty) {
            self.b.cast(&vty, ty);
        }
        self.b.push();
        self.b.local_addr(slot);
        self.b.add_const(off);
        self.b.pop_second();
        let sty = if matches!(ty, Type::Bool) {
            Type::U8
        } else {
            ty.clone()
        };
        self.b.store_ind(&sty);
    }

    /// Emit zeroing + element stores for a local aggregate initializer.
    pub(super) fn emit_local_init(&mut self, sym: SymId, init: &Expr) {
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        let Some(slot) = self.parser.syms[sym].slot else {
            return;
        };
        let size = self.type_size(&ty);
        self.zero_local(slot, size);
        let entries: Vec<InitEntry> = match init {
            Expr::InitList(v) => v.clone(),
            Expr::Str(bytes) => {
                // `char s[N] = "..."` initializes byte by byte.
                bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| InitEntry {
                        designator: vec![DesignatorStep::Index(i)],
                        value: Expr::Char(*b as i64),
                    })
                    .collect()
            }
            Expr::WStr(s, kind) => crate::ast::wstr_units(s, *kind)
                .iter()
                .enumerate()
                .map(|(i, u)| InitEntry {
                    designator: vec![DesignatorStep::Index(i)],
                    value: Expr::Int(*u as i64),
                })
                .collect(),
            other => {
                let ety = self.parser.expr_type(other);
                self.eval(other);
                self.store_var(sym, &ety);
                return;
            }
        };
        let mut leaves: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        let mut i = 0;
        self.lower_init(&ty, 0, &entries, &mut i, &mut leaves);
        for (off, lty, val, bit) in leaves {
            match bit {
                Some((bit_off, width)) => {
                    self.bitfield_write(&Expr::Ident(sym), false, (off, bit_off, width, lty), &val);
                }
                None => self.store_local_at(slot, off, &lty, &val),
            }
        }
    }

    pub(super) fn gen_str(&mut self, s: &[u8]) -> String {
        self.str_n += 1;
        let label = format!(".Lstr{}", self.str_n);
        self.rodata.push((label.clone(), s.to_vec()));
        label
    }
}

fn f64_to_ieee128(d: f64) -> u128 {
    let u = d.to_bits();
    let sign = ((u >> 63) & 1) as u128;
    let e = ((u >> 52) & 0x7ff) as u32;
    let f = (u & ((1u64 << 52) - 1)) as u128;
    if e == 0 && f == 0 {
        return sign << 127;
    }
    if e == 0x7ff {
        return (sign << 127) | (0x7fffu128 << 112) | (f << 60);
    }
    if e == 0 {
        let mut exp = 16383 - 1022;
        let mut m = f;
        while (m & (1u128 << 52)) == 0 {
            m <<= 1;
            exp -= 1;
        }
        let frac = (m & ((1u128 << 52) - 1)) << 60;
        return (sign << 127) | ((exp as u128) << 112) | frac;
    }
    let exp = (e - 1023 + 16383) as u128;
    (sign << 127) | (exp << 112) | (f << 60)
}
