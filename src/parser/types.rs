use super::attr::GnuAttrs;
use super::*;

impl Parser {
    // ---------- types ----------
    pub(super) fn parse_type_spec(&mut self) -> Result<Type, String> {
        Ok(self.parse_type_spec_q()?.0)
    }

    pub(super) fn parse_type_spec_q(&mut self) -> Result<(Type, QNode), String> {
        self.last_static = false;
        self.last_tls = false;
        self.pending_align = None;
        self.last_extern = false;
        self.last_auto = false;
        self.last_constexpr = false;
        self.last_consteval = false;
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
        let mut is_signed_explicit = false;
        let mut saw_char = false;
        let mut complex_pending = false;
        let mut atomic_pending = false;
        let mut auto_seen = false;
        let mut long_count = 0u8;
        let mut saw_double = false;
        loop {
            if ty.is_none() {
                if let Some((is_root, segs, end_pos)) = self.cxx_peek_qual_path(self.pos) {
                    if let Some(id) = self.cxx_lookup_qualified(is_root, &segs) {
                        if self.syms[id].is_typedef {
                            self.pos = end_pos;
                            ty = Some(self.resolve_ty(self.ty(self.syms[id].ty)));
                            typedef_q = Some(self.syms[id].qnode.clone());
                            if let Some(a) = self.syms[id].align {
                                self.pending_align =
                                    Some(self.pending_align.map_or(a, |x| x.max(a)));
                            }
                            saw = true;
                            continue;
                        }
                    }
                    // Fallback for `std::` C types (e.g. `std::size_t`).
                    if !is_root && segs.len() == 2 && segs[0] == "std" {
                        self.pos += 3;
                    }
                }
            }
            self.skip_std_qualifier();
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
                "void" => {
                    ty = Some(Type::Void);
                    saw = true;
                    self.advance();
                }
                "char" => {
                    saw_char = true;
                    ty = Some(if self.char_unsigned {
                        Type::U8
                    } else {
                        Type::I8
                    });
                    saw = true;
                    self.advance();
                }
                "short" => {
                    ty = Some(Type::I16);
                    saw = true;
                    self.advance();
                }
                "int" => {
                    if ty.is_none() {
                        ty = Some(Type::I32);
                    }
                    saw = true;
                    self.advance();
                }
                "_Decimal32" | "__Decimal32" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal32);
                    saw = true;
                    self.advance();
                }
                "_Decimal64" | "__Decimal64" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal64);
                    saw = true;
                    self.advance();
                }
                "_Decimal128" | "__Decimal128" => {
                    self.uses_decimal = true;
                    ty = Some(Type::Decimal128);
                    saw = true;
                    self.advance();
                }
                // `_BitInt(N)`: map to the smallest storage that holds N bits.
                "_BitInt" => {
                    self.require_std(5, "_BitInt")?;
                    self.advance();
                    self.expect_punct("(")?;
                    let e = self.parse_assign()?;
                    self.expect_punct(")")?;
                    let n = self
                        .const_eval_ice(&e)
                        .map(|v| v.max(1) as usize)
                        .unwrap_or(32);
                    if n > 128 {
                        return Err(format!(
                            "_BitInt({}) is not supported (maximum 128 bits)",
                            n
                        ));
                    }
                    ty = Some(Type::BitInt(n as u16, !is_unsigned));
                    saw = true;
                }
                "long" => {
                    self.advance();
                    long_count += 1;
                    ty = Some(if saw_double {
                        if self.target.has_ieee_f128() {
                            self.uses_f128 = true;
                        }
                        Type::F80
                    } else if long_count >= 2 || self.long_size == 8 {
                        Type::I64
                    } else {
                        Type::I32
                    });
                    saw = true;
                }
                "float" => {
                    ty = Some(Type::F32);
                    saw = true;
                    self.advance();
                }
                "wchar_t" if self.cxx_mode => {
                    ty = Some(Type::I32);
                    saw = true;
                    self.advance();
                }
                "char8_t" if self.cxx_mode => {
                    ty = Some(Type::U8);
                    saw = true;
                    self.advance();
                }
                "char16_t" if self.cxx_mode => {
                    ty = Some(Type::U16);
                    saw = true;
                    self.advance();
                }
                "char32_t" if self.cxx_mode => {
                    ty = Some(Type::U32);
                    saw = true;
                    self.advance();
                }
                "double" => {
                    self.advance();
                    saw_double = true;
                    if long_count >= 1 && self.target.has_ieee_f128() {
                        self.uses_f128 = true;
                    }
                    ty = Some(if long_count >= 1 {
                        Type::F80
                    } else {
                        Type::F64
                    });
                    saw = true;
                }
                "signed" | "__signed" | "__signed__" => {
                    self.advance();
                    is_signed_explicit = true;
                    saw = true;
                }
                "unsigned" | "__unsigned" | "__unsigned__" => {
                    self.advance();
                    is_unsigned = true;
                    saw = true;
                }
                "struct" => {
                    if ty.is_some() {
                        break;
                    }
                    ty = Some(self.parse_struct_spec(false, false)?);
                    saw = true;
                }
                // C++-ish `class Name {...}` only when a tag follows; in C,
                // `class` is an ordinary identifier (`const T *class;`).
                "class" if matches!(self.toks.get(self.pos + 1), Some(Tok::Ident(_))) => {
                    if ty.is_some() {
                        break;
                    }
                    ty = Some(self.parse_struct_spec(false, true)?);
                    saw = true;
                }
                "union" => {
                    if ty.is_some() {
                        break;
                    }
                    ty = Some(self.parse_struct_spec(true, false)?);
                    saw = true;
                }
                "enum" => {
                    if ty.is_some() {
                        break;
                    }
                    ty = Some(self.parse_enum_spec()?);
                    saw = true;
                }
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
                            Tok::Punct(p) if p == "=" && depth == 0 => {
                                found_eq = Some(j);
                                break;
                            }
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
                    if s == "typeof" || is_unqual {
                        self.require_std(5, "typeof/typeof_unqual")?;
                    }
                    self.advance();
                    self.expect_punct("(")?;
                    let save = self.pos;
                    let (mut t, mut q) = if let Ok((inner, iq, _)) = self.parse_type_name_q() {
                        if self.is_punct(")") {
                            (inner, iq)
                        } else {
                            self.pos = save;
                            let e = self.parse_expr()?;
                            super::sema::collect_used_syms_expr(
                                &self.expr_arena,
                                &self.stmt_arena,
                                &e,
                                &mut self.pre_opt_used_syms,
                            );
                            (self.expr_type(&e), self.expr_qnode(&e))
                        }
                    } else {
                        self.pos = save;
                        let e = self.parse_expr()?;
                        super::sema::collect_used_syms_expr(
                            &self.expr_arena,
                            &self.stmt_arena,
                            &e,
                            &mut self.pre_opt_used_syms,
                        );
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
                        _ => {
                            complex_pending = true;
                        }
                    }
                    saw = true;
                }
                // `_Bool` (C99) / `bool` (C23); stored as 1-byte int.
                "_Bool" => {
                    ty = Some(Type::Bool);
                    saw = true;
                    self.advance();
                }
                "bool" if !saw && (self.std_mode.allows(5) || self.cxx_mode) => {
                    ty = Some(Type::Bool);
                    saw = true;
                    self.advance();
                }
                "__int128" | "__int128_t" => {
                    ty = Some(Type::I128);
                    saw = true;
                    self.advance();
                }
                "__uint128_t" | "__unsigned_int128" => {
                    ty = Some(Type::U128);
                    saw = true;
                    self.advance();
                }
                "__float128" => {
                    ty = Some(Type::F64);
                    saw = true;
                    self.advance();
                }
                "_Float128" | "_Float64" | "_Float64x" if !saw => {
                    ty = Some(Type::F64);
                    saw = true;
                    self.advance();
                }
                "_Float32" | "_Float32x" | "_Float16" | "__fp16" | "__bf16" if !saw => {
                    ty = Some(Type::F32);
                    saw = true;
                    self.advance();
                }
                "static" => {
                    self.last_static = true;
                    saw_storage = true;
                    self.advance();
                }
                "extern" => {
                    self.last_extern = true;
                    saw_storage = true;
                    self.advance();
                }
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
                "consteval" if self.cxx_mode => {
                    self.last_consteval = true;
                    self.last_constexpr = true;
                    saw_storage = true;
                    self.advance();
                }
                "decltype" if self.cxx_mode => {
                    self.advance();
                    self.expect_punct("(")?;
                    if self.is_kw("auto") {
                        self.advance();
                        self.expect_punct(")")?;
                        auto_seen = true;
                        saw = true;
                    } else {
                        let e = self.parse_expr()?;
                        self.expect_punct(")")?;
                        ty = Some(self.expr_type(&e));
                        saw = true;
                    }
                }
                "register" => {
                    self.last_register = true;
                    saw_storage = true;
                    self.advance();
                }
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
                    if s == "_Noreturn" {
                        self.require_std(3, "_Noreturn")?;
                    }
                    self.advance();
                }
                "_Thread_local" | "thread_local" | "__thread" => {
                    if s == "_Thread_local" {
                        self.require_std(3, "_Thread_local")?;
                    }
                    if s == "thread_local" {
                        self.require_std(5, "thread_local")?;
                    }
                    self.last_tls = true;
                    saw_storage = true;
                    self.advance();
                }
                "__builtin_va_list" => {
                    ty = Some(self.va_list_type());
                    saw = true;
                    self.advance();
                }
                "__attribute__" | "__attribute" | "__asm__" | "__asm" | "__extension__" => {
                    let attrs = self.parse_gnu_attrs()?;
                    if let Some(a) = attrs.aligned {
                        self.pending_align = Some(self.pending_align.map_or(a, |x| x.max(a)));
                    }
                    if attrs.packed {
                        self.pending_packed = true;
                    }
                    if attrs.gnu_inline {
                        self.last_gnu_inline = true;
                    }
                    if attrs.weak {
                        self.last_weak = true;
                    }
                    if let Some(al) = attrs.alias.clone() {
                        self.last_alias = Some(al);
                    }
                    if let Some(v) = attrs.vector_size {
                        self.pending_vector = Some(v);
                    }
                    if let Some(nm) = attrs.asm_name.clone() {
                        self.last_asm_name = Some(nm);
                    }
                    self.last_attrs.merge(attrs);
                }
                "__nonnull"
                | "__attribute_malloc__"
                | "__attribute_pure__"
                | "__attribute_const__"
                | "__attribute_used__"
                | "__attribute_noinline__"
                | "__attribute_deprecated__"
                | "__attribute_format__"
                | "__attribute_format_arg__"
                | "__wur"
                | "__THROW"
                | "__THROWNL"
                | "__LEAF"
                | "__nothrow"
                | "__nothrow__"
                | "__BEGIN_DECLS"
                | "__END_DECLS"
                | "__BEGIN_NAMESPACE_STD"
                | "__END_NAMESPACE_STD"
                | "__BEGIN_NAMESPACE_C99"
                | "__END_NAMESPACE_C99" => {
                    self.advance();
                }
                // C11 `_Alignas` / C23 `alignas`.
                "_Alignas" | "alignas" => {
                    if s == "_Alignas" {
                        self.require_std(3, "_Alignas")?;
                    }
                    self.advance();
                    self.expect_punct("(")?;
                    let save = self.pos;
                    let a = if let Ok(t) = self.parse_type_name() {
                        self.type_align(&t)
                    } else {
                        self.pos = save;
                        let e = self.parse_assign()?;
                        self.const_eval_ice(&e)
                            .map(|v| v.max(0) as usize)
                            .unwrap_or(0)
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
                eprintln!("context:",);
                eprintln!("{:?}", &self.toks[lo..hi]);
            }
            return Err(format!("no type specifier (found {:?})", self.cur()));
        }
        if complex_pending {
            ty = Some(match ty {
                Some(t) if matches!(t, Type::F32 | Type::F64 | Type::F80) => {
                    Type::Complex(Rc::new(t))
                }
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
                Some(Type::I8) | Some(Type::U8) => Type::U8,
                Some(Type::I16) => Type::U16,
                Some(Type::I32) | Some(Type::Bool) | None => Type::U32,
                Some(Type::I64) => Type::U64,
                Some(Type::I128) => Type::U128,
                other => other.unwrap_or(Type::U32),
            });
        } else if saw_char && is_signed_explicit {
            ty = Some(Type::I8);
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

    pub(super) fn parse_struct_spec(
        &mut self,
        is_union: bool,
        is_class: bool,
    ) -> Result<Type, String> {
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
            if is_c11 {
                self.require_std(3, "_Alignas")?;
            }
            self.advance();
            self.expect_punct("(")?;
            let save = self.pos;
            let a = if let Ok(t) = self.parse_type_name() {
                self.type_align(&t)
            } else {
                self.pos = save;
                let e = self.parse_assign()?;
                self.const_eval_ice(&e)
                    .map(|v| v.max(0) as usize)
                    .unwrap_or(0)
            };
            self.expect_punct(")")?;
            if a.is_power_of_two() && a > 0 {
                struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
            }
        }
        let mut name = if matches!(self.cur(), Some(Tok::Ident(_))) {
            Some(self.expect_ident()?)
        } else {
            None
        };
        let mid_attrs = self.parse_gnu_attrs()?;
        if mid_attrs.packed {
            struct_packed = true;
        }
        if let Some(a) = mid_attrs.aligned {
            struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
        }
        let mut fields: Option<Vec<StructField>> = None;
        let has_body = self.is_punct("{");
        if has_body {
            self.expect_punct("{")?;
            let mut fl = vec![];
            while !self.is_punct("}") && !self.at_end() {
                self.consume_pragmas();
                while self.is_punct(";") {
                    self.advance();
                }
                if self.is_punct("}") || self.at_end() {
                    break;
                }
                // C11 `_Static_assert` is a member declaration too.
                if self.is_kw("_Static_assert") || self.is_kw("static_assert") {
                    if self.is_kw("_Static_assert") {
                        self.require_std(3, "_Static_assert")?;
                    }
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
                    return Err(
                        "'constexpr' is not allowed in a struct/union member declaration".into(),
                    );
                }
                let falign_spec = self.pending_align;
                let fpacked_spec = self.pending_packed;
                loop {
                    let (fname, fty, fq, f_attrs) =
                        self.parse_declarator_q(base.clone(), base_q.clone())?;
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
                    } else if bit_width.is_none()
                        && (matches!(
                            fty,
                            Type::Struct {
                                fields: Some(_),
                                ..
                            }
                        ) || (self.ms_anonymous_structs
                            && matches!(fty, Type::Struct { .. })
                            && self.resolve_struct(&fty).is_some()))
                    {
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
                    if self.is_punct(",") {
                        self.advance();
                        continue;
                    }
                    break;
                }
                self.expect_punct(";")?;
            }
            self.expect_punct("}")?;
            let tail_attrs = self.parse_gnu_attrs()?;
            if tail_attrs.packed {
                struct_packed = true;
            }
            if let Some(a) = tail_attrs.aligned {
                struct_align = Some(struct_align.map_or(a, |x| x.max(a)));
            }
            if is_union
                && (tail_attrs.transparent_union
                    || head_attrs.transparent_union
                    || mid_attrs.transparent_union)
            {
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
            let (prior_align, prior_packed) = self
                .struct_scopes
                .iter()
                .rev()
                .find_map(|m| m.get(n))
                .map(|&tid| match self.ty(tid) {
                    Type::Struct { align, packed, .. } => (*align, *packed),
                    _ => (None, false),
                })
                .unwrap_or((None, false));
            let ty_align = match (effective_align, prior_align) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let full_tag = if self.cxx_mode {
                self.cxx_qual_name(n)
            } else {
                n.clone()
            };
            let ty = Type::Struct {
                name: Some(full_tag),
                fields: Some(f.clone()),
                is_union,
                align: ty_align,
                packed: struct_packed || prior_packed,
            };
            self.define_struct(n, ty.clone(), is_class);
            restore(self);
            Ok(ty)
        } else if fields_rc.is_none() {
            self.last_attrs.merge(mid_attrs);
            if let Some(n) = &name {
                if let Some(&tid) = self.struct_scopes.iter().rev().find_map(|m| m.get(n)) {
                    let ty = self.ty(tid).clone();
                    restore(self);
                    return Ok(ty);
                }
            }
            restore(self);
            Ok(Type::Struct {
                name,
                fields: fields_rc,
                is_union,
                align: effective_align,
                packed: struct_packed,
            })
        } else {
            restore(self);
            Ok(Type::Struct {
                name,
                fields: fields_rc,
                is_union,
                align: effective_align,
                packed: struct_packed,
            })
        }
    }

    pub(super) fn parse_enum_spec(&mut self) -> Result<Type, String> {
        let saved_extern = self.last_extern;
        let saved_packed = self.pending_packed;
        let saved_align = self.pending_align;
        self.expect_ident()?; // "enum"
        let is_scoped = self.cxx_mode && (self.is_kw("class") || self.is_kw("struct"));
        if is_scoped {
            self.advance();
        }
        let head_attrs = self.parse_gnu_attrs()?;
        let tag = if matches!(self.cur(), Some(Tok::Ident(_)))
            && !self.is_punct("{")
            && !self.is_punct(":")
        {
            Some(self.expect_ident()?)
        } else {
            None
        };
        // C23 fixed underlying type: `enum E : unsigned char { ... }`.
        let mut fixed: Option<Type> = None;
        if self.is_punct(":") {
            self.advance();
            if !self.cxx_mode {
                self.require_std(5, "fixed underlying type of enum")?;
            }
            fixed = Some(self.parse_type_spec()?);
        }
        let mut repr = fixed.clone().unwrap_or_else(|| {
            if let Some(t) = tag.as_ref() {
                if let Some(&id) = self.enum_scopes.get(t) {
                    return self.ty(id).clone();
                }
                if !self.is_punct("{") {
                    self.incomplete_enums.insert(t.clone());
                }
            }
            Type::I32
        });
        if self.is_punct("{") {
            self.expect_punct("{")?;
            let mut val: i64 = 0;
            let mut min_val: i64 = 0;
            let mut max_val: i64 = 0;
            let mut saw_any = false;
            let mut sym_ids = Vec::new();
            let mut scoped_members = HashMap::new();
            while !self.is_punct("}") && !self.at_end() {
                self.consume_pragmas();
                if self.is_punct("}") || self.at_end() {
                    break;
                }
                let id = self.expect_ident()?;
                if self.is_punct("=") {
                    self.advance();
                    // constant expression, no comma operator
                    let e = self.parse_assign()?;
                    if let Some(v) = self.const_eval_ice(&e) {
                        val = v;
                    }
                }
                if !saw_any {
                    min_val = val;
                    max_val = val;
                    saw_any = true;
                } else {
                    if val < min_val {
                        min_val = val;
                    }
                    if val > max_val {
                        max_val = val;
                    }
                }
                if is_scoped {
                    scoped_members.insert(id.clone(), val);
                } else {
                    let id2 = self.define(&id, repr.clone(), false);
                    if fixed.is_none()
                        && !self.std_mode.is_gnu()
                        && (val < i32::MIN as i64 || val > i32::MAX as i64)
                    {
                        return Err(format!("overflow in enumeration value '{}'", id));
                    }
                    self.syms[id2].const_value = Some(val);
                    sym_ids.push(id2);
                }
                if self.is_punct(",") {
                    val = val
                        .checked_add(1)
                        .ok_or_else(|| format!("overflow in enumeration value after '{}'", id))?;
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
                    if max_val <= u8::MAX as i64 {
                        Type::U8
                    } else if max_val <= u16::MAX as i64 {
                        Type::U16
                    } else if max_val <= u32::MAX as i64 {
                        Type::U32
                    } else {
                        Type::U64
                    }
                } else if min_val >= i8::MIN as i64 && max_val <= i8::MAX as i64 {
                    Type::I8
                } else if min_val >= i16::MIN as i64 && max_val <= i16::MAX as i64 {
                    Type::I16
                } else if min_val >= i32::MIN as i64 && max_val <= i32::MAX as i64 {
                    Type::I32
                } else {
                    Type::I64
                };
            } else if fixed.is_none() && saw_any {
                let was_incomplete = tag
                    .as_ref()
                    .is_some_and(|t| self.incomplete_enums.remove(t));
                repr = if min_val >= 0 {
                    if was_incomplete && max_val <= i32::MAX as i64 {
                        Type::I32
                    } else if max_val <= u32::MAX as i64 {
                        Type::U32
                    } else {
                        Type::U64
                    }
                } else if min_val >= i32::MIN as i64 && max_val <= i32::MAX as i64 {
                    Type::I32
                } else {
                    Type::I64
                };
            }
            if let Some(t) = &tag {
                let tid = self.intern_ty(repr.clone());
                self.enum_scopes.insert(t.clone(), tid);
                if is_scoped {
                    let qname = self.cxx_qual_name(t);
                    self.scoped_enums.insert(qname, (tid, scoped_members));
                    let td_id = self.define(t, repr.clone(), false);
                    self.syms[td_id].is_typedef = true;
                    self.cxx_register_ns_sym(t, td_id);
                }
            }
        }
        self.last_extern = saved_extern;
        self.pending_packed = saved_packed;
        self.pending_align = saved_align;
        Ok(repr)
    }

    // ---------- types of expressions (for codegen) ----------
    pub fn expr_type(&self, e: &Expr) -> Type {
        match e {
            Expr::Int(v) => {
                if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 {
                    Type::I32
                } else {
                    Type::I64
                }
            }
            Expr::UInt(v) => {
                if *v <= u32::MAX as u64 {
                    Type::U32
                } else {
                    Type::U64
                }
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
            Expr::LabelAddr { .. } => Type::Ptr(Rc::new(Type::Void)),
            Expr::Qual(_, inner) => self.expr_type(self.expr_ref(*inner)),
            Expr::Ident(sym) => self.sym_ty(*sym).clone(),
            Expr::Call { callee, .. } => match &self.expr_type(self.expr_ref(*callee)) {
                Type::Func { ret, .. } => ret.as_ref().clone(),
                Type::Ptr(inner) => match inner.as_ref() {
                    Type::Func { ret, .. } => ret.as_ref().clone(),
                    _ => Type::I64,
                },
                _ => Type::I64,
            },
            Expr::BinOp(op, l, r) => {
                let a = self.expr_type(self.expr_ref(*l));
                let b = self.expr_type(self.expr_ref(*r));
                // Pointer arithmetic preserves the pointer type.
                if matches!(op, BinOp::Add | BinOp::Sub) {
                    if matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..)) && is_int_ty(&b)
                    {
                        return match a {
                            Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e),
                            t => t,
                        };
                    }
                    if matches!(op, BinOp::Add)
                        && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
                        && is_int_ty(&a)
                    {
                        return match b {
                            Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e),
                            t => t,
                        };
                    }
                    if matches!(op, BinOp::Sub)
                        && matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
                        && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
                    {
                        return if crate::ast::target_ptr_size(self.target) == 4 {
                            Type::I32
                        } else {
                            Type::I64
                        };
                    }
                }
                // Comparisons/logical operators yield `int`, never the operand type.
                if matches!(
                    op,
                    BinOp::Eq
                        | BinOp::Ne
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                        | BinOp::LogAnd
                        | BinOp::LogOr
                ) {
                    Type::I32
                } else if crate::ast::decimal_width(&a).is_some()
                    || crate::ast::decimal_width(&b).is_some()
                {
                    // Decimal wins over binary float and integer types.
                    match crate::ast::decimal_width(&a)
                        .unwrap_or(0)
                        .max(crate::ast::decimal_width(&b).unwrap_or(0))
                    {
                        128 => Type::Decimal128,
                        64 => Type::Decimal64,
                        _ => Type::Decimal32,
                    }
                } else if matches!(a, Type::F80) || matches!(b, Type::F80) {
                    Type::F80
                } else if matches!(a, Type::F64) || matches!(b, Type::F64) {
                    Type::F64
                } else if matches!(a, Type::F32) || matches!(b, Type::F32) {
                    Type::F32
                } else if let (Type::BitInt(ab, asg), Type::BitInt(bb, bsg)) = (&a, &b) {
                    let bits = (*ab).max(*bb);
                    let sg = if ab == bb {
                        *asg && *bsg
                    } else if ab > bb {
                        *asg
                    } else {
                        *bsg
                    };
                    Type::BitInt(bits, sg)
                } else if matches!(a, Type::I128 | Type::U128)
                    || matches!(b, Type::I128 | Type::U128)
                {
                    if matches!(op, BinOp::Shl | BinOp::Shr) {
                        if matches!(a, Type::I128 | Type::U128) {
                            a.clone()
                        } else {
                            b.clone()
                        }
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
                        if bi_bits > ow {
                            Type::BitInt(bi_bits, bi_sg)
                        } else {
                            other
                        }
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
                UnOp::Deref => match self.expr_type(self.expr_ref(*e)) {
                    Type::Ptr(t) | Type::Array(t, _) | Type::Vla(t, _) => self.resolve_ty(&t),
                    other => other,
                },
                UnOp::Addr => Type::Ptr(Rc::new(self.expr_type(self.expr_ref(*e)))),
                UnOp::Not => Type::I32,
                _ => self.expr_type(self.expr_ref(*e)),
            },
            Expr::IncDec { e, .. } => self.expr_type(self.expr_ref(*e)),
            Expr::Assign(_, l, _) => self.expr_type(self.expr_ref(*l)),
            Expr::Cast(ty, _) => self.ty(*ty).clone(),
            Expr::Cond(_, a, b) => {
                let decay = |t: Type| match t {
                    Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e),
                    other => other,
                };
                let x = decay(self.expr_type(self.expr_ref(*a)));
                let y = decay(self.expr_type(self.expr_ref(*b)));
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
                if crate::ast::decimal_width(&x).is_some()
                    || crate::ast::decimal_width(&y).is_some()
                {
                    return match crate::ast::decimal_width(&x)
                        .unwrap_or(0)
                        .max(crate::ast::decimal_width(&y).unwrap_or(0))
                    {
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
                if crate::codegen::is_wide_type(&x) {
                    x
                } else if crate::codegen::is_wide_type(&y) {
                    y
                } else if matches!(x, Type::F80) || matches!(y, Type::F80) {
                    Type::F80
                } else if matches!(x, Type::F64) || matches!(y, Type::F64) {
                    Type::F64
                } else if matches!(x, Type::F32) || matches!(y, Type::F32) {
                    Type::F32
                } else if matches!(x, Type::Ptr(_)) || matches!(y, Type::Ptr(_)) {
                    let is_npc = |e: &Expr| -> bool {
                        let mut cur = e;
                        loop {
                            match cur {
                                Expr::Qual(_, inner) => cur = self.expr_ref(*inner),
                                Expr::Cast(tid, inner) if matches!(self.ty(*tid), Type::Ptr(el) if matches!(**el, Type::Void)) =>
                                {
                                    return self.const_eval_ice(self.expr_ref(*inner)) == Some(0);
                                }
                                _ => {
                                    let t = self.expr_type(cur);
                                    return crate::ast::is_int_ty(&t)
                                        && self.const_eval_ice(cur) == Some(0);
                                }
                            }
                        }
                    };
                    let rx = self.resolve_ty(&x);
                    let ry = self.resolve_ty(&y);
                    match (&rx, &ry) {
                        (Type::Ptr(_), _) if is_npc(self.expr_ref(*b)) => rx,
                        (_, Type::Ptr(_)) if is_npc(self.expr_ref(*a)) => ry,
                        (Type::Ptr(px), Type::Ptr(py)) => {
                            if matches!(**px, Type::Void) || matches!(**py, Type::Void) {
                                Type::Ptr(Rc::new(Type::Void))
                            } else {
                                rx
                            }
                        }
                        (Type::Ptr(_), _) => rx,
                        _ => ry,
                    }
                } else {
                    let rx = self.resolve_ty(&x);
                    let ry = self.resolve_ty(&y);
                    if is_int_ty(&rx) && is_int_ty(&ry) {
                        Self::common_const_ty(
                            &Self::promoted_const_ty(&rx),
                            &Self::promoted_const_ty(&ry),
                        )
                    } else {
                        x
                    }
                }
            }
            Expr::BuiltinConstP(_) => Type::I32,
            Expr::Sizeof { .. } => {
                if self.long_size == 4 {
                    Type::U32
                } else {
                    Type::U64
                }
            }
            Expr::Index(base, _) => {
                let t = self.expr_type(self.expr_ref(*base));
                match t {
                    Type::Array(elem, _) | Type::Vla(elem, _) => elem.as_ref().clone(),
                    Type::Vector(elem, _) => elem.as_ref().clone(),
                    Type::Ptr(elem) => elem.as_ref().clone(),
                    other => other,
                }
            }
            Expr::Field(base, name) => self.field_type(self.expr_ref(*base), name),
            Expr::PtrField(base, name) => self.field_type(self.expr_ref(*base), name),
            Expr::Comma(v) => v.last().map(|e| self.expr_type(e)).unwrap_or(Type::Void),
            Expr::InitList(_) => Type::Void,
            Expr::CompoundLit { sym, .. } => self.sym_ty(*sym).clone(),
            Expr::VaStart { .. } | Expr::VaEnd(_) | Expr::VaCopy { .. } => Type::Void,
            Expr::VaArg(_, ty) => self.ty(*ty).clone(),
            Expr::StmtExpr { value, .. } => self.expr_type(self.expr_ref(*value)),
            Expr::ComplexLit { ty, .. } => self.ty(*ty).clone(),
            Expr::ComplexPart { e, .. } => match self.expr_type(self.expr_ref(*e)) {
                Type::Complex(el) => el.as_ref().clone(),
                _ => Type::F64,
            },
            Expr::AtomicOp { kind, ptr, .. } => {
                let pointee = match self.expr_type(self.expr_ref(*ptr)) {
                    Type::Ptr(el) => el.as_ref().clone(),
                    _ => Type::I64,
                };
                match kind {
                    AtomicKind::Load
                    | AtomicKind::Exchange
                    | AtomicKind::FetchAdd
                    | AtomicKind::FetchSub
                    | AtomicKind::FetchAnd
                    | AtomicKind::FetchOr
                    | AtomicKind::FetchXor => pointee,
                    AtomicKind::Store | AtomicKind::Fence => Type::Void,
                    AtomicKind::Cas => Type::Bool,
                }
            }
        }
    }

    pub(super) fn field_type(&self, base: &Expr, name: &str) -> Type {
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
            Type::Struct {
                fields: Some(f), ..
            } => Some(f.clone()),
            Type::Struct { name: Some(n), .. } => self
                .struct_scopes
                .iter()
                .rev()
                .find_map(|m| m.get(n))
                .and_then(|&tid| match self.ty(tid) {
                    Type::Struct {
                        fields: Some(f), ..
                    } => Some(f.clone()),
                    _ => None,
                }),
            _ => None,
        }
    }

    /// Fast field lookup returning only `(type, qnode)` without computing
    /// full struct byte layout (`type_size_for` / `type_align_for`).
    pub(super) fn find_field_meta(&self, ty: &Type, name: &str) -> Option<(Type, QNode)> {
        let st = match ty {
            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
            other => other,
        };
        let st = self.resolve_ty(st);
        let fields = match &st {
            Type::Struct {
                fields: Some(f), ..
            } => f.clone(),
            _ => return None,
        };
        for sf in fields.iter() {
            if sf.name == name {
                return Some((sf.ty.clone(), sf.qnode.clone()));
            }
            if sf.name.is_empty()
                && matches!(
                    &sf.ty,
                    Type::Struct {
                        fields: Some(_),
                        ..
                    }
                )
            {
                if let Some((sub_ty, mut sq)) = self.find_field_meta(&sf.ty, name) {
                    sq.quals.merge(sf.quals);
                    return Some((sub_ty, sq));
                }
            }
        }
        None
    }

    pub(super) fn find_field_full(
        &self,
        ty: &Type,
        name: &str,
    ) -> Option<(usize, FieldLayout, QNode)> {
        let st = match ty {
            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
            other => other,
        };
        let st = self.resolve_ty(st);
        let (fields, is_union, packed) = match &st {
            Type::Struct {
                fields: Some(f),
                is_union,
                packed,
                ..
            } => (f.clone(), *is_union, *packed),
            _ => return None,
        };
        let layouts = self.compute_layout(&fields, is_union, packed);
        for (l, sf) in layouts.into_iter().zip(fields.iter()) {
            if l.name == name {
                return Some((l.byte_off, l, sf.qnode.clone()));
            }
            if l.name.is_empty()
                && matches!(
                    &l.ty,
                    Type::Struct {
                        fields: Some(_),
                        ..
                    }
                )
            {
                if let Some((off, sub, mut sq)) = self.find_field_full(&l.ty, name) {
                    sq.quals.merge(sf.quals);
                    return Some((l.byte_off + off, sub, sq));
                }
            }
        }
        None
    }

    pub(crate) fn find_field(&self, ty: &Type, name: &str) -> Option<(usize, FieldLayout)> {
        self.find_field_full(ty, name)
            .map(|(off, lay, _)| (off, lay))
    }

    pub(super) fn expr_qnode(&self, e: &Expr) -> QNode {
        match e {
            Expr::Qual(q, _) => q.clone(),
            Expr::Ident(sym) => self.syms[*sym].qnode.clone(),
            Expr::CompoundLit { sym, .. } => self.syms[*sym].qnode.clone(),
            Expr::UnaryOp(UnOp::Deref, inner) => self.expr_qnode(self.expr_ref(*inner)).child(),
            Expr::UnaryOp(UnOp::Addr, inner) => {
                QNode::wrap(Quals::default(), self.expr_qnode(self.expr_ref(*inner)))
            }
            Expr::Index(base, _) => self.expr_qnode(self.expr_ref(*base)).child(),
            Expr::Field(base, name) => {
                let bq = self.expr_qnode(self.expr_ref(*base));
                let bt = self.expr_type(self.expr_ref(*base));
                let mut fq = self
                    .find_field_meta(&bt, name)
                    .map(|(_, q)| q)
                    .unwrap_or_default();
                fq.quals.merge(bq.quals);
                fq
            }
            Expr::PtrField(base, name) => {
                let pq = self.expr_qnode(self.expr_ref(*base)).child();
                let bt = self.expr_type(self.expr_ref(*base));
                let mut fq = self
                    .find_field_meta(&bt, name)
                    .map(|(_, q)| q)
                    .unwrap_or_default();
                fq.quals.merge(pq.quals);
                fq
            }
            Expr::Comma(v) => v.last().map(|x| self.expr_qnode(x)).unwrap_or_default(),
            Expr::StmtExpr { value, .. } => self.expr_qnode(self.expr_ref(*value)),
            Expr::Cond(_, a, b) => {
                let mut qa = self.expr_qnode(self.expr_ref(*a));
                let qb = self.expr_qnode(self.expr_ref(*b));
                qa.quals.merge(qb.quals);
                if let (Some(ia), Some(ib)) = (qa.inner.as_mut(), qb.inner.as_ref()) {
                    ia.quals.merge(ib.quals);
                }
                qa
            }
            _ => QNode::default(),
        }
    }

    pub(super) fn elem_scalar_count(&self, ty: &Type) -> usize {
        let ty = self.resolve_ty(ty);
        match ty {
            Type::Array(e, Some(n)) => n * self.elem_scalar_count(&e),
            Type::Vector(e, n) => n * self.elem_scalar_count(&e),
            Type::Struct {
                fields: Some(f),
                is_union,
                ..
            } => {
                if is_union {
                    f.first()
                        .map(|x| self.elem_scalar_count(&x.ty))
                        .unwrap_or(1)
                } else {
                    f.iter()
                        .map(|x| self.elem_scalar_count(&x.ty))
                        .sum::<usize>()
                        .max(1)
                }
            }
            _ => 1,
        }
    }

    pub(super) fn complete_array(&self, ty: Type, init: &Expr) -> Type {
        let Type::Array(elem, None) = ty else {
            return ty;
        };
        let n = match init {
            Expr::Str(s) => s.len() + 1,
            Expr::WStr(s, kind) => crate::ast::wstr_units(s, *kind).len() + 1,
            Expr::InitList(entries) => {
                let elem_res = self.resolve_ty(&elem);
                let is_agg = matches!(
                    elem_res,
                    Type::Array(..) | Type::Struct { .. } | Type::Vector(..)
                );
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
                                    && matches!(
                                        self.resolve_ty(&self.expr_type(&ent.value)),
                                        Type::Struct { .. }
                                    ) =>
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

pub(super) fn unwrap_label_ret(s: &Stmt) -> Option<&Expr> {
    match s {
        Stmt::Return(Some(e)) => Some(e),
        Stmt::Seq(v) | Stmt::Block(v) => {
            let mut it = v
                .iter()
                .filter(|x| !matches!(x, Stmt::Loc { .. } | Stmt::Empty));
            match (it.next(), it.next()) {
                (Some(Stmt::Return(Some(e))), None) => Some(e),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn qnode_normalize(mut q: QNode) -> QNode {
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

pub(super) fn match_q_ctrl(ty: &Type, q: &QNode) -> (Type, QNode) {
    match ty {
        Type::Atomic(e) => match_q_ctrl(e, &q.child()),
        Type::Array(e, _) => (
            Type::Ptr(e.clone()),
            qnode_normalize(QNode::wrap(Quals::default(), q.child())),
        ),
        Type::Func {
            ret,
            params,
            varargs,
        } => (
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

pub(super) fn match_q_assoc(ty: &Type, q: &QNode) -> (Type, QNode) {
    match ty {
        Type::Array(e, _) => (
            Type::Ptr(e.clone()),
            qnode_normalize(QNode::wrap(q.quals, q.child())),
        ),
        Type::Func {
            ret,
            params,
            varargs,
        } => (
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
    if !quals.any() {
        return;
    }
    if let Type::Array(elem, _) = ty {
        let mut inner = q.inner.take().unwrap_or_else(|| Box::new(QNode::default()));
        inner.quals.merge(quals);
        propagate_array_quals(elem, &mut inner, quals);
        q.inner = Some(inner);
    }
}

pub(super) fn subst_decl_marker_q(ty: &Type, q: QNode, marker: &str, repl: QNode) -> QNode {
    match ty {
        Type::Struct {
            name, fields: None, ..
        } if name.as_deref() == Some(marker) => repl,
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
            nq.params = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    subst_decl_marker_q(
                        p,
                        old_p.get(i).cloned().unwrap_or_default(),
                        marker,
                        repl.clone(),
                    )
                })
                .collect();
            nq
        }
        _ => q,
    }
}

/// Replace the placeholder type named `marker` (inserted by the
/// recursive declarator parser) with `repl` throughout `ty`.
pub(super) fn subst_decl_marker(ty: Type, marker: &str, repl: Type) -> Type {
    match ty {
        Type::Struct {
            ref name,
            fields: None,
            ..
        } if name.as_deref() == Some(marker) => repl,
        Type::Ptr(inner) => Type::Ptr(Rc::new(subst_decl_marker((*inner).clone(), marker, repl))),
        Type::Array(elem, n) => {
            Type::Array(Rc::new(subst_decl_marker((*elem).clone(), marker, repl)), n)
        }
        Type::Func {
            ret,
            params,
            varargs,
        } => Type::Func {
            ret: Rc::new(subst_decl_marker((*ret).clone(), marker, repl.clone())),
            params: params
                .iter()
                .map(|p| Rc::new(subst_decl_marker((**p).clone(), marker, repl.clone())))
                .collect(),
            varargs,
        },
        Type::Complex(el) => Type::Complex(Rc::new(subst_decl_marker((*el).clone(), marker, repl))),
        Type::Struct {
            name,
            fields: Some(fs),
            is_union,
            align,
            packed,
        } => Type::Struct {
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

pub(super) fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Human-readable type name for diagnostics.
pub(super) fn ty_label(ty: &Type) -> String {
    match ty {
        Type::Struct {
            name: Some(n),
            is_union: true,
            ..
        } => format!("union {}", n),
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
