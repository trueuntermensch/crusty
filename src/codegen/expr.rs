use super::*;

impl<'a> CodeGen<'a> {
    // ---------- expressions: value lands in the accumulator ----------
    pub(super) fn lgt_name(&self, raw: &str) -> String {
        for m in self.lgt_scopes.iter().rev() {
            if let Some(mapped) = m.get(raw) {
                return format!(".Lgt{}_{}_{}", self.cur_name.len(), self.cur_name, mapped);
            }
        }
        format!(".Lgt{}_{}_{}", self.cur_name.len(), self.cur_name, raw)
    }

    pub(super) fn eval(&mut self, e: &Expr) {
        // Array and function designators decay to pointers outside `sizeof`
        // and `&` (both handled without this path).
        if matches!(
            self.parser.expr_type(e),
            Type::Array(..) | Type::Vla(..) | Type::Func { .. }
        ) && !matches!(
            e,
            Expr::Str(_) | Expr::WStr(..) | Expr::Cast(..) | Expr::Qual(..) | Expr::Cond(..)
        ) {
            self.eval_lvalue(e);
            return;
        }
        // Wide vectors (>16 bytes) use the aggregate convention: acc is the
        // address of the value, and statements copy them via copy_ind.
        if is_big_vec(&self.parser.expr_type(e)) && !matches!(e, Expr::Assign(..)) {
            self.eval_lvalue(e);
            return;
        }
        // Complex values live in a stack temp (acc = its address), like F80.
        if matches!(self.parser.expr_type(e), Type::Complex(_)) && !matches!(e, Expr::Assign(..)) {
            self.eval_cx(e);
            return;
        }
        if is_wide_type(&self.parser.expr_type(e))
            && !matches!(e, Expr::Assign(..) | Expr::DecimalLit { .. })
        {
            self.eval_wide_m(e);
            return;
        }
        match e {
            Expr::Int(v) => self.b.imm(*v),
            Expr::UInt(v) => self.b.imm(*v as i64),
            Expr::DecimalLit { bits, width } => match width {
                32 => self.b.imm(*bits as i64),
                128 => {
                    let mark = self.cx_new_temp(&Type::I64);
                    self.b.imm(*bits as i64);
                    self.cx_store_part(mark, 0, &Type::I64);
                    self.b.imm((*bits >> 64) as i64);
                    self.cx_store_part(mark, 8, &Type::I64);
                    self.cx_temp_addr(mark);
                }
                _ => self.b.imm_bits(*bits as u64),
            },
            Expr::Float(f) => self.b.imm_bits(f64::to_bits(*f)),
            Expr::F80Lit(bytes) => {
                if self.b.f80_supported() {
                    // acc = address of a writable copy temp (F80 convention).
                    let label = self.f80_const_label(*bytes);
                    self.b.str_addr(&label);
                    self.b.f80_copy_to_temp();
                    self.sp_off += 16;
                } else if self.target.has_ieee_f128() {
                    let bits = crate::ast::f80_to_ieee128(bytes);
                    let mark = self.cx_new_temp(&Type::I64);
                    self.b.imm_bits(bits as u64);
                    self.cx_store_part(mark, 0, &Type::I64);
                    self.b.imm_bits((bits >> 64) as u64);
                    self.cx_store_part(mark, 8, &Type::I64);
                    self.cx_temp_addr(mark);
                } else {
                    self.b.imm_bits(f64::to_bits(crate::ast::f80_to_f64(bytes)));
                }
            }
            Expr::Char(v) => self.b.imm(*v),
            Expr::Str(s) => {
                let label = self.gen_str(s);
                self.b.str_addr(&label);
            }
            Expr::LabelAddr { func, label } => {
                let lbl = if func == &self.cur_name {
                    self.lgt_name(label)
                } else {
                    format!(".Lgt{}_{}_{}", func.len(), func, label)
                };
                self.b.str_addr(&lbl);
            }
            Expr::WStr(s, kind) => {
                let label = self.gen_wstr(s, *kind);
                self.b.str_addr(&label);
            }
            Expr::Ident(sym) => self.load_var(*sym),
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
                let parser = self.parser;
                self.gen_call(parser.expr_ref(*callee), args, *ret_buf)
            }
            Expr::BinOp(op, l, r) => {
                let parser = self.parser;
                self.eval_binop(*op, parser.expr_ref(*l), parser.expr_ref(*r))
            }
            Expr::UnaryOp(op, e) => {
                let parser = self.parser;
                self.eval_unary(*op, parser.expr_ref(*e))
            }
            Expr::IncDec { inc, pre, e } => {
                let parser = self.parser;
                let e = parser.expr_ref(*e);
                let ty = self.parser.expr_type(e);
                if self.is_f80(&ty) {
                    self.gen_f80_incdec(*inc, *pre, e, &ty);
                    return;
                }
                if matches!(ty, Type::BitInt(..)) {
                    self.gen_bitint_incdec(*inc, *pre, e, &ty);
                    return;
                }
                if let Type::Atomic(inner) = &ty {
                    let inner = inner.as_ref().clone();
                    let step = self.pointed_size(&inner) as i64;
                    let bop = if *inc { BinOp::Add } else { BinOp::Sub };
                    self.b.imm(step);
                    self.push();
                    self.eval_lvalue(e);
                    self.pop_second();
                    self.b.atomic_fetch_op(bop, &inner);
                    self.truncate_bitint(&inner);
                    if *pre {
                        self.push();
                        self.b.imm(step);
                        self.pop_second();
                        self.b.binop(bop, false, &inner);
                    }
                    return;
                }
                if let Expr::Ident(sym) = e {
                    if let Some(fr) = self.freg_of.get(*sym).copied().flatten() {
                        // FP incdec goes through memory; spill the XMM reg.
                        let slot = self.parser.syms[*sym].slot.unwrap();
                        self.b.freg_save(fr, slot);
                        self.eval_lvalue(e);
                        self.b.incdec(*inc, *pre, &ty);
                        self.b.freg_restore(fr, slot);
                        return;
                    }
                    if let Some(r) = self.reg_of.get(*sym).copied().flatten() {
                        let step = self.pointed_size(&ty) as i64;
                        let delta = if *inc { step } else { -step };
                        if *pre {
                            self.b.reg_add_const(r, delta);
                            self.b.reg_load(r);
                        } else {
                            self.b.reg_load(r);
                            self.b.reg_add_const(r, delta);
                        }
                        return;
                    }
                }
                self.eval_lvalue(e);
                let eff_ty = if matches!(ty, Type::F80) && !self.b.f80_supported() {
                    Type::F64
                } else {
                    ty.clone()
                };
                self.b.incdec(*inc, *pre, &eff_ty);
            }
            Expr::Assign(op, l, r) => {
                let parser = self.parser;
                self.eval_assign(*op, parser.expr_ref(*l), parser.expr_ref(*r))
            }
            Expr::Cast(ty, e) => {
                let parser = self.parser;
                let e = parser.expr_ref(*e);
                self.eval(e);
                let from = self.parser.expr_type(e);
                self.cast_conv(&from, self.parser.ty(*ty));
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.eval(parser.expr_ref(*inner))
            }
            Expr::StmtExpr { stmts, value } => {
                let mut map: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();
                for s in stmts {
                    if let Stmt::Label { name, .. } = s {
                        if name.starts_with("__inl_") {
                            self.lgt_seq += 1;
                            map.insert(name.clone(), format!("{}_u{}", name, self.lgt_seq));
                        }
                    }
                }
                let pushed = !map.is_empty();
                if pushed {
                    self.lgt_scopes.push(map);
                }
                for s in stmts {
                    self.gen_stmt(s);
                }
                self.eval(self.parser.expr_ref(*value));
                if pushed {
                    self.lgt_scopes.pop();
                }
            }
            Expr::ComplexLit { .. } => {
                self.eval_cx(e);
            }
            Expr::ComplexPart { imag, e: inner } => {
                let inner = self.parser.expr_ref(*inner);
                let ty = self.parser.expr_type(inner);
                let elem = self.cx_elem(&ty);
                if !matches!(ty, Type::Complex(_)) {
                    if *imag {
                        self.b.imm(0);
                    } else {
                        self.eval(inner);
                    }
                } else {
                    let off = if *imag { self.type_size(&elem) } else { 0 };
                    let is_lval = matches!(
                        inner,
                        Expr::Ident(_)
                            | Expr::Index(..)
                            | Expr::Field(..)
                            | Expr::PtrField(..)
                            | Expr::UnaryOp(UnOp::Deref, _)
                    );
                    if is_lval {
                        self.eval_lvalue(inner);
                    } else {
                        self.eval_cx(inner);
                    }
                    if off > 0 {
                        self.b.add_const(off);
                    }
                    self.cx_load_from_acc(&elem);
                }
            }
            Expr::AtomicOp { .. } => self.eval_atomic_op(e),
            Expr::Cond(c, a, b) => {
                let parser = self.parser;
                let c = parser.expr_ref(*c);
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
                // The result type is the usual arithmetic conversion of both
                // arms; convert each arm, otherwise e.g. `c ? 1.0 : -1` keeps
                // the raw integer bits in a double slot.
                let res = self.parser.expr_type(e);
                let scalar = !matches!(
                    res,
                    Type::Struct { .. } | Type::Array(..) | Type::Func { .. } | Type::Void
                );
                let els = self.new_label("else");
                let end = self.new_label("condend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                self.eval(a);
                if scalar {
                    let at = self.parser.expr_type(a);
                    self.cast_conv(&at, &res);
                }
                self.b.jmp(&end);
                self.b.label(&els);
                self.eval(b);
                if scalar {
                    let bt = self.parser.expr_type(b);
                    self.cast_conv(&bt, &res);
                }
                self.b.label(&end);
            }
            Expr::BuiltinConstP(inner) => {
                let inner = self.parser.expr_ref(*inner);
                let v = if self.parser.const_eval_ice(inner).is_some()
                    || self.parser.const_eval_f64(inner).is_some()
                {
                    1
                } else {
                    0
                };
                self.b.imm(v);
            }
            Expr::Sizeof { ty, e } => {
                if let Some(ty) = ty {
                    let rt = self.parser.resolve_ty(self.parser.ty(*ty));
                    if crate::ast::type_has_vla(&rt) {
                        self.emit_type_size(&rt);
                    } else {
                        let sz = if matches!(rt, Type::Void) {
                            1
                        } else {
                            self.type_size(&rt)
                        };
                        self.b.imm(sz as i64);
                    }
                } else if let Some(Expr::Str(s)) = e.map(|id| self.parser.expr_ref(id)) {
                    self.b.imm((s.len() + 1) as i64);
                } else if let Some(e) = e {
                    let rt = self
                        .parser
                        .resolve_ty(&self.parser.expr_type(self.parser.expr_ref(*e)));
                    if crate::ast::type_has_vla(&rt) {
                        self.emit_type_size(&rt);
                    } else {
                        let sz = if matches!(rt, Type::Void) {
                            1
                        } else {
                            self.type_size(&rt)
                        };
                        self.b.imm(sz as i64);
                    }
                } else {
                    self.b.imm(0);
                }
            }
            Expr::Index(base, idx) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let idx = parser.expr_ref(*idx);
                self.eval_index_base(base);
                self.push();
                self.eval(idx);
                let idx_ty = self.parser.resolve_ty(&self.parser.expr_type(idx));
                if matches!(idx_ty, Type::I8 | Type::I16 | Type::I32) {
                    self.cast_conv(&idx_ty, &Type::I64);
                }
                let elem = match self.parser.expr_type(base) {
                    Type::Array(e, _) | Type::Vla(e, _) => e.as_ref().clone(),
                    Type::Vector(e, _) => e.as_ref().clone(),
                    Type::Ptr(e) => e.as_ref().clone(),
                    other => other,
                };
                if crate::ast::type_has_vla(&elem) {
                    self.push();
                    self.emit_type_size(&elem);
                    self.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                    self.pop_second();
                    self.b.add_scaled(1);
                } else {
                    self.pop_second();
                    self.b.add_scaled(self.type_size(&elem));
                }
                self.load_value(&elem);
            }
            Expr::Field(base, name) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let st = self.parser.expr_type(base);
                if let Some(bit) = self.parser.field_bit(&st, name) {
                    self.bitfield_read(base, false, bit);
                    return;
                }
                self.eval_lvalue(base);
                let off = self.parser.field_offset(&st, name);
                self.b.add_const(off);
                let ty = self.parser.expr_type(e);
                self.load_value(&ty);
            }
            Expr::PtrField(base, name) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let st = self.parser.expr_type(base);
                if let Some(bit) = self.parser.field_bit(&st, name) {
                    self.bitfield_read(base, true, bit);
                    return;
                }
                self.eval(base);
                let off = self.parser.field_offset(&st, name);
                self.b.add_const(off);
                let ty = self.parser.expr_type(e);
                self.load_value(&ty);
            }
            Expr::Comma(exprs) => {
                for e in exprs {
                    self.eval(e);
                }
            }
            Expr::InitList(_) => {}
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.load_var(*sym);
            }
            Expr::VaStart { ap, state } => {
                let ap = self.parser.expr_ref(*ap);
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(ap);
                } else {
                    self.eval_lvalue(ap);
                }
                if let Some((area, gp, fp)) = self.va_info {
                    self.b.va_start_state(self.sym_slot(*state), gp, fp, area);
                }
            }
            Expr::VaArg(ap, ty) => {
                let ap = self.parser.expr_ref(*ap);
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(ap);
                } else {
                    self.eval_lvalue(ap);
                }
                self.b.va_arg_fetch(self.parser.ty(*ty));
            }
            Expr::VaEnd(ap) => {
                self.eval(self.parser.expr_ref(*ap));
            }
            Expr::VaCopy { dst, src, state } => {
                self.eval(self.parser.expr_ref(*src));
                self.push();
                let dst = self.parser.expr_ref(*dst);
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(dst);
                } else {
                    self.eval_lvalue(dst);
                }
                self.pop_second();
                self.b.va_copy_state(self.sym_slot(*state));
            }
        }
    }

    /// Evaluate an operand, converting it to double when the operation is double.
    pub(super) fn eval_num(&mut self, e: &Expr, want_double: bool) {
        self.eval(e);
        if want_double {
            let ty = self.parser.expr_type(e);
            if !is_double_ty(&ty) {
                self.b.cast(&ty, &Type::F64);
            }
        }
    }

    pub(super) fn eval_binop(&mut self, op: BinOp, l: &Expr, r: &Expr) {
        {
            let lty0 = self.parser.expr_type(l);
            let rty0 = self.parser.expr_type(r);
            if self.is_f128(&lty0) || self.is_f128(&rty0) {
                self.eval_f128_binop(op, l, &lty0, r, &rty0);
                return;
            }
            if is_wide_type(&lty0) || is_wide_type(&rty0) {
                let target = if is_wide_type(&lty0) {
                    lty0.clone()
                } else {
                    rty0.clone()
                };
                let ml = self.eval_wide_typed_m(l, &target);
                let mr = self.eval_wide_typed_m(r, &target);
                self.wide_cmp(op, ml, mr, is_signed_ty(&target));
                return;
            }
        }
        match op {
            BinOp::LogAnd => {
                let false_label = self.new_label("andfalse");
                let end_label = self.new_label("andend");
                self.eval_cond(l);
                self.b.jump_if_zero(&false_label);
                self.eval_cond(r);
                self.b.jump_if_zero(&false_label);
                self.b.imm(1);
                self.b.jmp(&end_label);
                self.b.label(&false_label);
                self.b.imm(0);
                self.b.label(&end_label);
            }
            BinOp::LogOr => {
                let true_label = self.new_label("ortrue");
                let end_label = self.new_label("orend");
                self.eval_cond(l);
                self.b.jump_if_nonzero(&true_label);
                self.eval_cond(r);
                self.b.jump_if_nonzero(&true_label);
                self.b.imm(0);
                self.b.jmp(&end_label);
                self.b.label(&true_label);
                self.b.imm(1);
                self.b.label(&end_label);
            }
            _ => {
                let is_cmp = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                let lty = self.parser.expr_type(l);
                let rty = self.parser.expr_type(r);
                if self.is_f80(&lty) || self.is_f80(&rty) {
                    let base = self.sp_off;
                    if is_cmp {
                        self.eval_f80(l);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_cmp(op);
                        self.sp_off = base;
                    } else {
                        self.eval_f80(l);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_binop(op);
                        self.sp_off = base + 16;
                    }
                    return;
                }
                let (ptr_scale_l, ptr_scale) = match op {
                    BinOp::Add => match (&lty, &rty) {
                        (Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _), _)
                            if is_int_ty(&rty) =>
                        {
                            (None, Some(self.type_size(e).max(1)))
                        }
                        (_, Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _))
                            if is_int_ty(&lty) =>
                        {
                            (Some(self.type_size(e).max(1)), None)
                        }
                        _ => (None, None),
                    },
                    BinOp::Sub => match &lty {
                        Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _) if is_int_ty(&rty) => {
                            (None, Some(self.type_size(e).max(1)))
                        }
                        _ => (None, None),
                    },
                    _ => (None, None),
                };
                // Pointer minus pointer yields a element count, not a byte count.
                let ptr_diff = match op {
                    BinOp::Sub => match (&lty, &rty) {
                        (Type::Ptr(e), Type::Ptr(_))
                        | (Type::Array(e, _), Type::Ptr(_))
                        | (Type::Ptr(e), Type::Array(_, _))
                        | (Type::Array(e, _), Type::Array(_, _))
                        | (Type::Vla(e, _), _)
                        | (_, Type::Vla(e, _)) => Some(self.type_size(e).max(1)),
                        _ => None,
                    },
                    _ => None,
                };
                let dbl = is_double_ty(&lty) || is_double_ty(&rty);
                let want = if is_cmp {
                    dbl
                } else {
                    is_double_ty(&binop_ty(self.parser, op, &lty, &rty))
                };
                // x86-64 direct FP path: evaluate operands straight into
                // xmm registers, avoiding accumulator push/pop + shuffles.
                if !is_cmp
                    && want
                    && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
                    && self.target == Target::X86_64
                {
                    let res_ty = binop_ty(self.parser, op, &lty, &rty);
                    if matches!(res_ty, Type::F64)
                        && self.fp_can_eval(r, "%xmm1", "%xmm0", 2)
                        && self.fp_can_eval(l, "%xmm0", "%xmm2", 1)
                    {
                        self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                        self.fp_eval_to(l, "%xmm0", "%xmm2", 1);
                        let ins = fp_arith_ins(op).unwrap();
                        self.b.emit(format!("{} %xmm1, %xmm0", ins));
                        self.b.emit("movq %xmm0, %rax".into());
                        return;
                    }
                }
                // Usual arithmetic conversions for integer operands: convert
                // both sides to the common type before the op so mixed
                // signedness/width compares and divisions are exact
                // (e.g. `(uint32_t)x != -1` compares against 0xFFFFFFFF,
                // `(int)-8 / (uint32_t)2` is an unsigned division).
                let conv_ty: Option<Type> = if !want
                    && !matches!(op, BinOp::Shl | BinOp::Shr)
                    && ptr_scale_l.is_none()
                    && ptr_scale.is_none()
                    && ptr_diff.is_none()
                    && (is_int_ty(&lty) || matches!(lty, Type::Bool))
                    && (is_int_ty(&rty) || matches!(rty, Type::Bool))
                    && !matches!(lty, Type::BitInt(..))
                    && !matches!(rty, Type::BitInt(..))
                {
                    Some(usual_common_ty(&lty, &rty))
                } else {
                    None
                };
                self.eval_num(l, want);
                if let Some(sz) = ptr_scale_l {
                    if matches!(lty, Type::I8 | Type::I16 | Type::I32) {
                        self.cast_conv(&lty, &Type::I64);
                    }
                    if sz != 1 {
                        self.push();
                        self.b.imm(sz as i64);
                        self.pop_second();
                        self.b.binop(BinOp::Mul, false, &Type::I64);
                    }
                } else if let Some(ct) = &conv_ty {
                    if &lty != ct {
                        self.cast_conv(&lty, ct);
                    }
                }
                self.push();
                self.eval_num(r, want);
                if let Some(ct) = &conv_ty {
                    if &rty != ct {
                        self.cast_conv(&rty, ct);
                    }
                }
                if let Some(sz) = ptr_scale {
                    if matches!(rty, Type::I8 | Type::I16 | Type::I32) {
                        self.cast_conv(&rty, &Type::I64);
                    }
                    if sz != 1 {
                        self.push();
                        self.b.imm(sz as i64);
                        self.pop_second();
                        self.b.binop(BinOp::Mul, false, &Type::I64);
                    }
                }
                if self.sanitize_ub && !want && !self.cur_name.starts_with("__crusty_") {
                    if matches!(op, BinOp::Div | BinOp::Mod) {
                        self.emit_ubsan_nonzero_check();
                    } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                        let bits = (self.type_size(&lty).max(4) * 8) as i64;
                        self.emit_ubsan_shift_check(bits);
                    }
                }
                self.pop_second();
                if is_cmp {
                    self.b.compare(op, want, conv_ty.as_ref().unwrap_or(&lty));
                } else {
                    let res = binop_ty(self.parser, op, &lty, &rty);
                    let ty = if let Some(ct) = &conv_ty {
                        ct.clone()
                    } else if is_double_ty(&lty) {
                        lty.clone()
                    } else if ptr_scale_l.is_some() {
                        rty.clone()
                    } else {
                        bitint_storage(&lty)
                    };
                    self.b.binop(op, want, &ty);
                    if let Some(sz) = ptr_diff {
                        if sz > 1 {
                            self.push();
                            self.b.imm(sz as i64);
                            self.pop_second();
                            self.b.binop(BinOp::Div, false, &Type::I64);
                        }
                    }
                    if !want {
                        self.truncate_bitint(&res);
                    } else if matches!(res, Type::F32) {
                        // Keep single-precision arithmetic at single precision.
                        self.b.f32_round();
                    }
                }
            }
        }
    }

    pub(super) fn eval_unary(&mut self, op: UnOp, e: &Expr) {
        match op {
            UnOp::Deref => {
                self.eval(e);
                if self.sanitize_ub && !self.cur_name.starts_with("__crusty_") {
                    self.emit_ubsan_nonnull_check();
                }
                let ty = match self.parser.expr_type(e) {
                    Type::Ptr(t) | Type::Array(t, _) | Type::Vla(t, _) => t.as_ref().clone(),
                    other => other,
                };
                self.load_value(&ty);
            }
            UnOp::Neg => {
                let ty = self.parser.expr_type(e);
                if self.is_f80(&ty) {
                    self.eval_f80(e);
                    self.b.f80_neg();
                    return;
                }
                if matches!(ty, Type::F80) && !self.b.f80_supported() {
                    self.eval(e);
                    self.b.neg(&Type::F64);
                    return;
                }
                self.eval(e);
                self.b.neg(&bitint_storage(&ty));
                self.truncate_bitint(&ty);
            }
            UnOp::Plus => self.eval(e),
            UnOp::Not => {
                self.eval_cond(e);
                self.b.logical_not();
            }
            UnOp::BitNot => {
                self.eval(e);
                self.b.bit_not();
            }
            UnOp::Addr => self.eval_lvalue(e),
        }
    }

    pub(super) fn emit_member_addr(&mut self, base: &Expr, is_ptr: bool, byte_off: usize) {
        if is_ptr {
            self.eval(base);
        } else {
            self.eval_lvalue(base);
        }
        self.b.add_const(byte_off);
    }

    /// Read a bitfield member; address computation is emitted by `emit_member_addr`.
    pub(super) fn bitfield_read(
        &mut self,
        base: &Expr,
        is_ptr: bool,
        bit: (usize, usize, usize, Type),
    ) {
        let (byte_off, bit_off, width, mty) = bit;
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.load_ind(&mty);
        if bit_off > 0 {
            self.b.push();
            self.b.imm(bit_off as i64);
            self.b.pop_second();
            self.b.binop(BinOp::Shr, false, &Type::I64);
        }
        let mask = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        self.b.push();
        self.b.imm(mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        // signed bitfields: sign-extend, (v ^ signbit) - signbit
        if is_signed_ty(&mty) && width < 64 {
            let signbit = (1u64 << (width - 1)) as i64;
            self.b.push();
            self.b.imm(signbit);
            self.b.pop_second();
            self.b.binop(BinOp::BitXor, false, &Type::I64);
            self.b.push();
            self.b.imm(signbit);
            self.b.pop_second();
            self.b.binop(BinOp::Sub, false, &Type::I64);
        }
    }

    /// Read-modify-write store into a bitfield member.
    pub(super) fn bitfield_write(
        &mut self,
        base: &Expr,
        is_ptr: bool,
        bit: (usize, usize, usize, Type),
        value: &Expr,
    ) {
        let (byte_off, bit_off, width, mty) = bit;
        let mask = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let shifted_mask = mask << bit_off;
        // 1. Evaluate address once -> push [addr], load cur, push [addr, cleared]
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.push(); // stack: [addr]
        self.b.load_ind(&mty);
        self.b.push();
        self.b.imm(!shifted_mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        self.b.push(); // stack: [addr, cleared]
                       // 2. (val & mask) << bit_off
        self.eval(value);
        self.b.push();
        self.b.imm(mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        if bit_off > 0 {
            self.b.push();
            self.b.imm(bit_off as i64);
            self.b.pop_second();
            self.b.binop(BinOp::Shl, false, &Type::I64);
        }
        // 3. combine & store back using [addr]
        self.b.pop_second(); // second=cleared, stack: [addr]
        self.b.binop(BinOp::BitOr, false, &Type::I64);
        self.b.store_ind_addr_top(&mty);
    }

    /// Read-modify-write compound assignment (`op=`) into a bitfield member.
    pub(super) fn bitfield_assign_op(
        &mut self,
        base: &Expr,
        is_ptr: bool,
        bit: (usize, usize, usize, Type),
        bop: BinOp,
        value: &Expr,
    ) {
        let (byte_off, bit_off, width, mty) = bit.clone();
        let mask = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let shifted_mask = mask << bit_off;
        // 1. cur & ~mask -> push cleared
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.load_ind(&mty);
        self.b.push();
        self.b.imm(!shifted_mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        self.b.push(); // stack: [cleared]
                       // 2. old_val op rhs
        self.bitfield_read(base, is_ptr, bit);
        self.b.push(); // stack: [cleared, old_val]
        self.eval(value);
        self.b.pop_second(); // second = old_val, acc = rhs, stack: [cleared]
        let op_ty = if is_signed_ty(&mty) {
            Type::I64
        } else {
            Type::U64
        };
        self.b.binop(bop, false, &op_ty);
        // 3. (new_val & mask) << bit_off
        self.b.push();
        self.b.imm(mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        if bit_off > 0 {
            self.b.push();
            self.b.imm(bit_off as i64);
            self.b.pop_second();
            self.b.binop(BinOp::Shl, false, &Type::I64);
        }
        // 4. combine & store back
        self.b.pop_second(); // second = cleared, stack: []
        self.b.binop(BinOp::BitOr, false, &Type::I64);
        self.b.push();
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.pop_second();
        self.b.store_ind(&mty);
    }

    pub(super) fn gen_call(&mut self, callee: &Expr, args: &[Expr], ret_buf: Option<SymId>) {
        // Synthetic trap callees (__builtin_trap/__builtin_unreachable):
        // emit a trapping instruction; execution never returns here.
        if let Expr::Ident(sym) = callee {
            let nm = &self.parser.syms[*sym].name;
            if nm == "__crusty_trap" || nm == "__crusty_unreachable" {
                self.b.trap();
                self.b.imm(0);
                return;
            }
            if (nm == "__crusty_sqrt_f64" || nm == "__crusty_sqrt_f32") && args.len() == 1 {
                let f32 = nm.ends_with("f32");
                self.eval(&args[0]);
                match self.target {
                    Target::X86_64 => {
                        self.b.emit("movq %rax, %xmm0".into());
                        if f32 {
                            self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                            self.b.emit("sqrtss %xmm0, %xmm0".into());
                            self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                        } else {
                            self.b.emit("sqrtsd %xmm0, %xmm0".into());
                        }
                        self.b.emit("movq %xmm0, %rax".into());
                    }
                    Target::Aarch64 => {
                        self.b.emit("fmov d0, x0".into());
                        if f32 {
                            self.b.emit("fcvt s0, d0".into());
                            self.b.emit("fsqrt s0, s0".into());
                            self.b.emit("fcvt d0, s0".into());
                        } else {
                            self.b.emit("fsqrt d0, d0".into());
                        }
                        self.b.emit("fmov x0, d0".into());
                    }
                    Target::Arm => {
                        if f32 {
                            self.b.emit("vmov s0, r0".into());
                            self.b.emit("vsqrt.f32 s0, s0".into());
                            self.b.emit("vmov r0, s0".into());
                            self.b.emit("mov r1, #0".into());
                        } else {
                            self.b.emit("vmov d0, r0, r1".into());
                            self.b.emit("vsqrt.f64 d0, d0".into());
                            self.b.emit("vmov r0, r1, d0".into());
                        }
                    }
                    Target::RiscV64 => {
                        self.b.emit("fmv.d.x fa0, a0".into());
                        if f32 {
                            self.b.emit("fcvt.s.d fa0, fa0".into());
                            self.b.emit("fsqrt.s fa0, fa0".into());
                            self.b.emit("fcvt.d.s fa0, fa0".into());
                        } else {
                            self.b.emit("fsqrt.d fa0, fa0".into());
                        }
                        self.b.emit("fmv.x.d a0, fa0".into());
                    }
                    _ => {
                        // Fallback: leave value unchanged rather than crash on
                        // targets without a scalar sqrt path yet.
                    }
                }
                return;
            }
            if self.target == Target::X86_64 && !args.is_empty() {
                match nm.as_str() {
                    "__crusty_bswap32" => {
                        self.eval(&args[0]);
                        self.b.emit("bswapl %eax".into());
                        return;
                    }
                    "__crusty_bswap64" => {
                        self.eval(&args[0]);
                        self.b.emit("bswapq %rax".into());
                        return;
                    }
                    "__crusty_ctz32" => {
                        self.eval(&args[0]);
                        self.b.emit("bsfl %eax, %eax".into());
                        return;
                    }
                    "__crusty_ctz64" => {
                        self.eval(&args[0]);
                        self.b.emit("bsfq %rax, %rax".into());
                        return;
                    }
                    "__crusty_clz32" => {
                        self.eval(&args[0]);
                        self.b.emit("bsrl %eax, %eax".into());
                        self.b.emit("xorl $31, %eax".into());
                        return;
                    }
                    "__crusty_clz64" => {
                        self.eval(&args[0]);
                        self.b.emit("bsrq %rax, %rax".into());
                        self.b.emit("xorq $63, %rax".into());
                        return;
                    }
                    "__crusty_popcnt32" => {
                        self.eval(&args[0]);
                        self.b.emit("popcntl %eax, %eax".into());
                        return;
                    }
                    "__crusty_popcnt64" => {
                        self.eval(&args[0]);
                        self.b.emit("popcntq %rax, %rax".into());
                        return;
                    }
                    _ => {}
                }
            }
            if let Some(canon) = nm.strip_prefix("__crusty_ia32_") {
                let canon = canon.to_string();
                self.gen_ia32_call(&canon, args);
                return;
            }
        }
        let (ret, varargs, ptypes) = self.call_sig(callee);
        let mut types: Vec<Type> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                // Default promotions strip atomic (C11 6.5.2.2p7).
                let at = match self.parser.expr_type(a) {
                    Type::Atomic(inner) => (*inner).clone(),
                    t => t,
                };
                ptypes.get(i).cloned().unwrap_or({
                    // Variadic argument: default argument promotions. Floats are
                    // represented as doubles internally, but must be *classified*
                    // as SSE for the ABI, so promote F32 to F64 here;
                    // _Decimal32 promotes to _Decimal64.
                    if matches!(at, Type::F32) {
                        Type::F64
                    } else if matches!(at, Type::Decimal32) {
                        Type::Decimal64
                    } else {
                        at
                    }
                })
            })
            .collect();
        // Declared parameter types are used for conversions, and -- for fixed
        // parameters -- kept as-is so caller and callee agree on the register
        // class / width (the compiler passes F32 in an integer register).
        let targets: Vec<Type> = types.clone();
        let sret = ret_buf.filter(|_| self.struct_return_mem(&ret));
        if sret.is_some() {
            types.insert(0, Type::Ptr(std::rc::Rc::new(ret.clone())));
        }
        // Arguments are passed one eightbyte per slot; a struct larger than a
        // slot occupies several consecutive slots (lower address = first).
        let mut lane_types: Vec<Arg> = Vec::new();
        let mut gid: u32 = 0;
        let sret_off = if sret.is_some() { 1 } else { 0 };
        for (ti, t) in types.iter().enumerate() {
            let n = self.arg_lanes(t);
            let mem = self.arg_is_mem(t);
            if n > 1 {
                gid += 1;
            }
            // RISC-V (LP64D): variadic FP arguments are passed by gp
            // position (bits in a-regs / stack), not in fa regs; only
            // fixed parameters use fa. Classify "..." FP lanes as int.
            let rv_vararg = varargs
                && matches!(self.target, Target::RiscV64 | Target::LoongArch64)
                && ti >= sret_off + ptypes.len();
            for k in 0..n {
                let lt = if self.is_f80(t) {
                    Type::I64
                } else if n == 1
                    && matches!(t, Type::Complex(el) if matches!(el.as_ref(), Type::F32))
                    && self.target == Target::X86_64
                {
                    Type::F64
                } else if n > 1 {
                    self.lane_class(t, k)
                } else {
                    Self::single_lane_ty(t)
                };
                lane_types.push(Arg {
                    ty: if rv_vararg && matches!(lt, Type::F32 | Type::F64) {
                        Type::I64
                    } else {
                        lt
                    },
                    mem,
                    group: if n > 1 { gid } else { 0 },
                });
            }
        }
        let direct = if let Expr::Ident(sym) = callee {
            if matches!(self.parser.sym_ty(*sym), Type::Func { .. }) {
                Some(self.parser.syms[*sym].link_name().to_string())
            } else {
                None
            }
        } else {
            None
        };
        let direct_ok_name: Option<String> = if self.direct_call_ok(&direct, &sret, args, &targets)
        {
            direct.clone()
        } else {
            None
        };
        let fp_spills: Vec<(usize, usize)> = self.fp_syms.clone();
        let mut did_direct = false;
        if let Some(name) = &direct_ok_name {
            did_direct = true;
            // Pad computed here (not via backend call_pre, whose
            // reserved-stack entry the direct path would never pop).
            // All args are register args, so the stack share is zero.
            let r = (self.sp_off + self.align_base + 16) % 16;
            if r > 0 {
                self.b.emit(format!("subq ${}, %rsp", r));
            }
            self.sp_off += r;
            for i in [0usize, 1, 4, 5, 2, 3] {
                if i >= args.len() {
                    continue;
                }
                let arg = &args[i];
                let from = self.parser.expr_type(arg);
                self.eval(arg);
                let to = &targets[i];
                let numeric = |t: &Type| {
                    is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some()
                };
                if from != *to && numeric(&from) && numeric(to) {
                    self.cast_conv(&from, to);
                }
                self.b.emit(format!(
                    "movq %rax, %{}",
                    ["rdi", "rsi", "rdx", "rcx", "r8", "r9"][i]
                ));
            }
            for (i, slot) in &fp_spills {
                self.b.freg_save(*i, *slot);
            }
            if varargs {
                self.b.emit("movb $0, %al".into());
            }
            self.b.emit(format!("call {}", name));
            if r > 0 {
                self.b.emit(format!("addq ${}, %rsp", r));
            }
            self.sp_off -= r;
        }
        if !did_direct {
            if direct.is_none() {
                self.eval(callee);
                self.push();
            }
            let r = self
                .b
                .call_pre(&lane_types, self.sp_off, varargs, direct.is_none());
            self.sp_off += r;
            if let Some(buf) = sret {
                if let Some(slot) = self.parser.syms[buf].slot {
                    self.b.local_addr(slot);
                    self.push();
                }
            }
            for (i, arg) in args.iter().enumerate() {
                let _sp_before_arg = self.sp_off;
                let from = self.parser.expr_type(arg);
                if self.is_f80(&targets[i]) {
                    if let Expr::StmtExpr { stmts, value } = arg {
                        self.gen_materialized_stmts(stmts);
                        self.eval(self.parser.expr_ref(*value));
                    } else {
                        self.eval(arg);
                    }
                    if !matches!(from, Type::F80) {
                        self.cast_conv(&from, &targets[i]);
                    }
                    self.b.f80_arg_push();
                    continue;
                }
                if matches!(targets[i], Type::Vector(..))
                    && self.type_size(&targets[i]) == 16
                    && self.target == Target::X86_64
                {
                    if let Expr::StmtExpr { stmts, value } = arg {
                        self.gen_materialized_stmts(stmts);
                        self.eval(self.parser.expr_ref(*value));
                    } else {
                        self.eval(arg);
                    }
                    self.b.emit("subq $16, %rsp".into());
                    self.b.emit("movups %xmm0, (%rsp)".into());
                    self.sp_off += 16;
                    continue;
                }
                if matches!(targets[i], Type::Vector(..))
                    && self.type_size(&targets[i]) == 16
                    && self.target == Target::Aarch64
                {
                    if let Expr::StmtExpr { stmts, value } = arg {
                        self.gen_materialized_stmts(stmts);
                        self.eval(self.parser.expr_ref(*value));
                    } else {
                        self.eval(arg);
                    }
                    self.b.emit("str q0, [sp, #-16]!".into());
                    self.sp_off += 16;
                    continue;
                }
                if matches!(targets[i], Type::Decimal128) && self.target == Target::Aarch64 {
                    // One 16-byte NEON slot: load the temp, store as one slot.
                    if let Expr::StmtExpr { stmts, value } = arg {
                        self.gen_materialized_stmts(stmts);
                        self.eval(self.parser.expr_ref(*value));
                    } else {
                        self.eval_wide_typed_m(arg, &targets[i]);
                    }
                    self.b.emit("ldr q0, [x0]".into());
                    self.b.emit("str q0, [sp, #-16]!".into());
                    self.sp_off += 16;
                    continue;
                }
                let cx_elem_opt = match &targets[i] {
                    Type::Complex(el) => Some(el.as_ref().clone()),
                    t if is_wide_type(t) => Some(Type::I64),
                    _ => None,
                };
                if let Some(elem) = cx_elem_opt {
                    // Materialized temp variable (parser): load halves
                    // straight from its slot — no stack temp interleaved
                    // with the outgoing argument slots.
                    if let Expr::StmtExpr { stmts, value } = arg {
                        if let Expr::Ident(sym) = self.parser.expr_ref(*value) {
                            if *self.parser.sym_ty(*sym) != targets[i] {
                                // Temp element type differs from the parameter
                                // type: fall through to the converting path.
                            } else {
                                self.gen_materialized_stmts(stmts);
                                let slot = self.sym_slot(*sym);
                                if self.is_f80(&elem) {
                                    // Each x87 part is pushed as a 16-byte stack
                                    // slot (SysV memory class for long double).
                                    let esz = self.type_size(&elem);
                                    for off in [0usize, esz] {
                                        self.b.local_addr(slot);
                                        if off > 0 {
                                            self.b.add_const(off);
                                        }
                                        self.b.f80_copy_to_temp();
                                        self.sp_off += 16;
                                        self.b.f80_arg_push();
                                    }
                                } else if matches!(elem, Type::F32) && self.target == Target::X86_64
                                {
                                    self.b.local_addr(slot);
                                    self.b.load_ind(&Type::F32);
                                    self.b.emit("movq %rax, %xmm1".into());
                                    self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                                    self.b.local_addr(slot);
                                    self.b.add_const(4);
                                    self.b.load_ind(&Type::F32);
                                    self.b.emit("movq %rax, %xmm2".into());
                                    self.b.emit("cvtsd2ss %xmm2, %xmm2".into());
                                    self.b.emit("unpcklps %xmm2, %xmm1".into());
                                    self.b.emit("movq %xmm1, %rax".into());
                                    self.push();
                                } else {
                                    let esz = self.type_size(&elem);
                                    // _Decimal128 on x86_64 is one 16-byte SSE lane:
                                    // push hi first so movups reads [lo][hi].
                                    let offs: [usize; 2] = if matches!(targets[i], Type::Decimal128)
                                        && self.target == Target::X86_64
                                    {
                                        [esz, 0]
                                    } else {
                                        [0, esz]
                                    };
                                    for off in offs {
                                        self.b.local_addr(slot);
                                        if off > 0 {
                                            self.b.add_const(off);
                                        }
                                        self.b.load_ind(&elem);
                                        self.push();
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    if matches!(elem, Type::F32) && self.target == Target::X86_64 {
                        // SysV packs float complex into one %xmm register.
                        let sp_before = self.sp_off;
                        self.eval_cx_typed(arg, &targets[i]);
                        self.push();
                        self.b.peek();
                        self.b.load_ind(&Type::F32);
                        self.b.emit("movq %rax, %xmm1".into());
                        self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                        self.b.peek();
                        self.b.add_const(4);
                        self.b.load_ind(&Type::F32);
                        self.b.emit("movq %rax, %xmm2".into());
                        self.b.emit("cvtsd2ss %xmm2, %xmm2".into());
                        self.b.emit("unpcklps %xmm2, %xmm1".into());
                        self.b.emit("movq %xmm1, %rax".into());
                        self.pop_second();
                        self.push();
                        let dist = self.sp_off - sp_before - self.b.slot();
                        self.cx_slide_down(self.b.slot(), dist);
                    } else if is_wide_type(&targets[i]) {
                        let sp_before = self.sp_off;
                        let mark = self.eval_wide_typed_m(arg, &targets[i]);
                        let offs: [usize; 2] = if matches!(targets[i], Type::Decimal128)
                            && self.target == Target::X86_64
                        {
                            [8, 0]
                        } else {
                            [0, 8]
                        };
                        for off in offs {
                            self.cx_load_part(mark, off, &Type::I64);
                            self.push();
                        }
                        let dist = self.sp_off - sp_before - 2 * self.b.slot();
                        if dist > 0 {
                            self.cx_slide_down(2 * self.b.slot(), dist);
                        }
                    } else if self.is_f80(&elem) {
                        let sp_before = self.sp_off;
                        let mark = self.eval_cx_typed(arg, &targets[i]);
                        let esz = self.type_size(&elem);
                        for off in [0usize, esz] {
                            self.cx_load_part(mark, off, &elem);
                            self.b.f80_arg_push();
                        }
                        let dist = self.sp_off - sp_before - 32;
                        if dist > 0 {
                            self.cx_slide_down(32, dist);
                        }
                    } else {
                        let sp_before = self.sp_off;
                        let mark = self.eval_cx_typed(arg, &targets[i]);
                        let esz = self.type_size(&elem);
                        for off in [0usize, esz] {
                            self.cx_load_part(mark, off, &elem);
                            self.push();
                        }
                        let dist = self.sp_off - sp_before - 2 * self.b.slot();
                        self.cx_slide_down(2 * self.b.slot(), dist);
                    }
                    continue;
                }
                if self.struct_lanes(&targets[i]) > 1 {
                    // Pass the struct by value: copy each eightbyte into its own
                    // outgoing slot. Parameter copies in the callee land at the
                    // same offsets, so member addresses stay correct.
                    self.eval_lvalue(arg);
                    if self.target == Target::X86 {
                        self.b.emit("mov esi, eax".into());
                        for k in 0..self.struct_lanes(&targets[i]) {
                            self.b.emit(format!("mov eax, [esi+{}]", 8 * k));
                            self.b.emit(format!("mov edx, [esi+{}]", 8 * k + 4));
                            self.push();
                        }
                    } else if self.target == Target::RiscV64 {
                        self.b.emit("mv t0, a0".into());
                        for k in 0..self.struct_lanes(&targets[i]) {
                            self.b.emit(format!("ld a0, {}(t0)", 8 * k));
                            self.push();
                        }
                    } else if self.target == Target::LoongArch64 {
                        self.b.emit("move $t0, $a0".into());
                        for k in 0..self.struct_lanes(&targets[i]) {
                            self.b.emit(format!("ld.d $a0, $t0, {}", 8 * k));
                            self.push();
                        }
                    } else if self.target == Target::Ppc64 {
                        self.b.emit("mr 12, 3".into());
                        for k in 0..self.struct_lanes(&targets[i]) {
                            self.b.emit(format!("ld 3, {}(12)", 8 * k));
                            self.push();
                        }
                    } else {
                        self.b.emit("movq %rax, %r10".into());
                        for k in 0..self.struct_lanes(&targets[i]) {
                            self.b.emit(format!("movq {}(%r10), %rax", 8 * k));
                            self.push();
                        }
                    }
                    continue;
                }
                if let Expr::StmtExpr { stmts, value } = arg {
                    self.gen_materialized_stmts(stmts);
                    self.eval(self.parser.expr_ref(*value));
                } else {
                    self.eval(arg);
                }
                let to = &targets[i];
                let numeric = |t: &Type| {
                    is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some()
                };
                if from != *to && numeric(&from) && numeric(to) {
                    self.cast_conv(&from, to);
                }
                if matches!(to, Type::F32) && self.target == Target::X86_64 {
                    // SysV passes float packed in the low half of an %xmm
                    // register; our internal form is double bits in acc.
                    self.b.emit("movq %rax, %xmm1".into());
                    self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                    self.b.emit("movd %xmm1, %eax".into());
                }
                if matches!(to, Type::F32) && self.target == Target::Aarch64 {
                    // AAPCS64 passes float in an s register; our internal
                    // form is double bits in acc.
                    self.b.emit("fmov d0, x0".into());
                    self.b.emit("fcvt s0, d0".into());
                    self.b.emit("fmov w0, s0".into());
                }
                if matches!(to, Type::F32) && self.target == Target::RiscV64 {
                    self.b.emit("fmv.d.x fa0, a0".into());
                    self.b.emit("fcvt.s.d fa0, fa0".into());
                    self.b.emit("fmv.x.d a0, fa0".into());
                }
                if matches!(to, Type::F32) && self.target == Target::LoongArch64 {
                    self.b.emit("movgr2fr.d $fa0, $a0".into());
                    self.b.emit("fcvt.s.d $fa0, $fa0".into());
                    self.b.emit("movfr2gr.d $a0, $fa0".into());
                }
                if matches!(to, Type::F32) && self.target == Target::Ppc64 {
                    self.b.emit("mtfprd 1, 3".into());
                    self.b.emit("frsp 1, 1".into());
                    self.b.emit("mffprd 3, 1".into());
                }
                self.push();
                // Temps leaked while evaluating this argument (complex/F80
                // subexpressions) sit between it and the previous outgoing
                // slots; copy those slots down over the temps so call_direct
                // sees contiguous argument slots.
            }
            // Bytes actually pushed for the lanes (_Decimal128 is one
            // 16-byte lane on x86_64/AArch64, two 8-byte lanes elsewhere).
            let n_pushed: usize = lane_types
                .iter()
                .map(|a| {
                    if (matches!(a.ty, Type::Decimal128) || matches!(a.ty, Type::Vector(..)))
                        && self.arg_lanes(&a.ty) == 1
                    {
                        16
                    } else {
                        self.b.slot()
                    }
                })
                .sum();
            // XMM regs are caller-saved; spill/reload allocated `double`s and const regs.
            for (i, slot) in &fp_spills {
                self.b.freg_save(*i, *slot);
            }
            self.b.fconst_save();
            if let Some(name) = direct {
                self.b.call_direct(&name, &lane_types, varargs);
                self.sp_off -= r + n_pushed;
            } else {
                self.b.call_indirect(&lane_types, varargs);
                self.sp_off -= r + n_pushed + self.b.slot();
            }
        }
        self.b.fconst_restore();
        for (i, slot) in &fp_spills {
            self.b.freg_restore(*i, *slot);
        }
        self.b.after_call(&ret);
        // Foreign callees only guarantee the low bits of a narrow
        // integer return (upper accumulator bits are undefined), so
        // extend to the canonical form — otherwise signed compares on
        // negative results break (e.g. `wait(&st) > 0` spins forever
        // when wait() returns -1 in %eax with zeroed upper bits).
        match &ret {
            Type::Bool => self.cast_conv(&ret, &Type::U8),
            Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32 => {
                self.cast_conv(&ret, &ret)
            }
            _ => {}
        }
        if self.is_f80(&ret) {
            self.sp_off += 16;
        }
        if matches!(ret, Type::Complex(_)) {
            // AArch64 backend materializes a 16-byte temp for float/double
            // complex (32 for long double complex, parts are 16 bytes).
            self.sp_off += if self.target == Target::Aarch64 {
                if matches!(&ret, Type::Complex(el) if matches!(el.as_ref(), Type::F80)) {
                    32
                } else {
                    16
                }
            } else {
                self.type_size(&ret)
            };
        }
        if is_wide_type(&ret) {
            self.sp_off += 2 * self.b.slot();
        }
        if matches!(ret, Type::Struct { .. }) && !self.struct_return_mem(&ret) {
            // Register-returned struct: materialize the register lanes
            // into a stack temp so acc = its address (like complex).
            // Single-lane (<=8 byte) structs need this too: the packed
            // register value is not an address.
            let lanes = self.type_size(&ret).div_ceil(8);
            match self.target {
                Target::X86_64 => {
                    // Return INTEGER lanes arrive in %rax/%rdx. Capture via
                    // the %r10 scratch: moving %rdx into %rax first would
                    // clobber lane 0 before it is pushed.
                    const INTREGS: [&str; 2] = ["rax", "rdx"];
                    let mut insns: Vec<String> = vec![];
                    let (mut si, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            insns.push(format!("movq %xmm{}, %r10", si));
                            si += 1;
                        } else {
                            insns.push(format!("movq %{}, %r10", INTREGS[ic]));
                            ic += 1;
                        }
                    }
                    for ins in insns.iter().rev() {
                        self.b.emit(ins.clone());
                        self.b.emit("pushq %r10".into());
                        self.sp_off += self.b.slot();
                    }
                    self.b.emit("leaq (%rsp), %rax".into());
                }
                Target::Aarch64 => {
                    // Packed layout: lane k at byte offset 8*k, matching
                    // struct field loads (which use byte offsets).
                    self.b.emit(format!("sub sp, sp, #{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("str d{}, [sp, #{}]", dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("str x{}, [sp, #{}]", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mov x0, sp".into());
                }
                Target::Arm => {
                    if lanes == 2 {
                        self.b.emit("strd r2, r3, [sp, #-8]!".into());
                    }
                    self.b.emit("strd r0, r1, [sp, #-8]!".into());
                    self.sp_off += lanes * 8;
                    self.b.emit("mov r0, sp".into());
                }
                Target::X86 => {
                    self.push();
                    if lanes == 2 {
                        self.push();
                    }
                    self.b.emit("mov eax, esp".into());
                }
                Target::RiscV64 => {
                    self.b.emit(format!("addi sp, sp, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("fsd f{}, {}(sp)", dc + 10, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("sd a{}, {}(sp)", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mv a0, sp".into());
                }
                Target::LoongArch64 => {
                    self.b.emit(format!("addi.d $sp, $sp, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("fst.d $fa{}, $sp, {}", dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("st.d $a{}, $sp, {}", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("move $a0, $sp".into());
                }
                Target::Ppc64 => {
                    self.b.emit(format!("addi 1, 1, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("stfd {}, {}(1)", 1 + dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("std {}, {}(1)", 3 + ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mr 3, 1".into());
                }
            }
        }
        if let Some(buf) = sret {
            if let Some(slot) = self.parser.syms[buf].slot {
                self.b.local_addr(slot);
            }
        }
    }

    /// Base of an index expression: arrays decay to their address,
    /// pointers are dereferenced to the stored pointer value.
    pub(super) fn eval_index_base(&mut self, base: &Expr) {
        match self.parser.expr_type(base) {
            Type::Array(..) | Type::Vla(..) | Type::Vector(..) => self.eval_lvalue(base),
            _ => self.eval(base),
        }
    }

    // ---------- lvalues: address lands in the accumulator ----------
    pub(super) fn eval_lvalue(&mut self, e: &Expr) {
        match e {
            Expr::WStr(s, kind) => {
                let label = self.gen_wstr(s, *kind);
                self.b.str_addr(&label);
            }
            Expr::Ident(sym) => {
                let s = &self.parser.syms[*sym];
                if s.is_func {
                    let name = s.link_name().to_string();
                    self.b.func_addr(&name);
                } else if let Some(slot) = s.slot {
                    if s.is_vla {
                        self.b.local_load(slot);
                    } else if let Some(a) = s.align {
                        self.b.local_addr_aligned(slot, a);
                    } else {
                        self.b.local_addr(slot);
                    }
                } else if s.tls {
                    self.b.tls_addr(s.link_name());
                } else {
                    let name = s.link_name().to_string();
                    self.emit_global_addr(*sym, &name);
                }
            }
            Expr::Index(base, idx) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let idx = parser.expr_ref(*idx);
                self.eval_index_base(base);
                self.push();
                self.eval(idx);
                let idx_ty = self.parser.resolve_ty(&self.parser.expr_type(idx));
                if matches!(idx_ty, Type::I8 | Type::I16 | Type::I32) {
                    self.cast_conv(&idx_ty, &Type::I64);
                }
                let elem = match self.parser.expr_type(base) {
                    Type::Array(e, _) | Type::Vla(e, _) => e.as_ref().clone(),
                    Type::Vector(e, _) => e.as_ref().clone(),
                    Type::Ptr(e) => e.as_ref().clone(),
                    other => other,
                };
                if crate::ast::type_has_vla(&elem) {
                    self.push();
                    self.emit_type_size(&elem);
                    self.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                    self.pop_second();
                    self.b.add_scaled(1);
                } else {
                    self.pop_second();
                    self.b.add_scaled(self.type_size(&elem));
                }
            }
            Expr::Field(base, name) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                self.eval_lvalue(base);
                let off = self.parser.field_offset(&self.parser.expr_type(base), name);
                self.b.add_const(off);
            }
            Expr::PtrField(base, name) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                self.eval(base);
                let off = self.parser.field_offset(&self.parser.expr_type(base), name);
                self.b.add_const(off);
            }
            Expr::UnaryOp(UnOp::Deref, inner) => {
                let parser = self.parser;
                self.eval(parser.expr_ref(*inner))
            }
            Expr::Cast(_, inner) if is_big_vec(&self.parser.expr_type(e)) => {
                let parser = self.parser;
                let inner = parser.expr_ref(*inner);
                let from = self.parser.expr_type(inner);
                let to = self.parser.expr_type(e);
                self.eval_lvalue(inner);
                self.cast_conv(&from, &to);
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.eval_lvalue(parser.expr_ref(*inner))
            }
            Expr::ComplexPart { imag, e: inner } => {
                // Address of a complex part: base address plus the part
                // offset (makes `__real__ z op= v`, `&__imag__ z`, and
                // part inc/dec work through the generic lvalue paths).
                let inner = self.parser.expr_ref(*inner);
                self.eval_lvalue(inner);
                if *imag {
                    let ity = self.parser.expr_type(inner);
                    let elem = self.cx_elem(&ity);
                    self.b.add_const(self.type_size(&elem));
                }
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
            }
            Expr::Cond(c, a, b) => {
                let parser = self.parser;
                let c = parser.expr_ref(*c);
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
                // A conditional yielding an aggregate: both branches must
                // produce an address, not the first eightbytes of a value.
                let els = self.new_label("else");
                let end = self.new_label("condend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                self.eval_lvalue(a);
                self.b.jmp(&end);
                self.b.label(&els);
                self.eval_lvalue(b);
                self.b.label(&end);
            }
            Expr::StmtExpr { stmts, value } => {
                self.gen_materialized_stmts(stmts);
                self.eval_lvalue(self.parser.expr_ref(*value));
            }
            other => {
                if std::env::var_os("CRUSTY_DEBUG").is_some() {
                    let d = format!("{:?}", other);
                    let mut extra = String::new();
                    if let Expr::IncDec { e, .. } = other {
                        if let Expr::Ident(s) = self.parser.expr_ref(*e) {
                            extra = format!(
                                " ident={} ty={:?}",
                                self.parser.syms[*s].name, self.parser.syms[*s].ty
                            );
                        }
                    }
                    eprintln!("eval_lvalue fallback:{} {}", extra, &d[..d.len().min(200)]);
                }
                self.eval(other)
            }
        }
    }
}

fn binop_ty(parser: &Parser, op: BinOp, a: &Type, b: &Type) -> Type {
    if matches!(op, BinOp::Add | BinOp::Sub) {
        if matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..)) && is_int_ty(b) {
            return match a {
                Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e.clone()),
                t => t.clone(),
            };
        }
        if matches!(op, BinOp::Add)
            && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
            && is_int_ty(a)
        {
            return match b {
                Type::Array(e, _) | Type::Vla(e, _) => Type::Ptr(e.clone()),
                t => t.clone(),
            };
        }
        if matches!(op, BinOp::Sub)
            && matches!(a, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
            && matches!(b, Type::Ptr(_) | Type::Array(..) | Type::Vla(..))
        {
            return if crate::ast::target_ptr_size(parser.target) == 4 {
                Type::I32
            } else {
                Type::I64
            };
        }
    }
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
    } else if crate::ast::decimal_width(a).is_some() || crate::ast::decimal_width(b).is_some() {
        match crate::ast::decimal_width(a)
            .unwrap_or(0)
            .max(crate::ast::decimal_width(b).unwrap_or(0))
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
    } else if let (Type::BitInt(ab, asg), Type::BitInt(bb, bsg)) = (a, b) {
        let bits = (*ab).max(*bb);
        let sg = if ab == bb {
            *asg && *bsg
        } else if ab > bb {
            *asg
        } else {
            *bsg
        };
        Type::BitInt(bits, sg)
    } else if matches!(a, Type::I128 | Type::U128) || matches!(b, Type::I128 | Type::U128) {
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
        let (bi_bits, bi_sg, other) = if let Type::BitInt(bits, sg) = a {
            (*bits, *sg, promoted(b))
        } else if let Type::BitInt(bits, sg) = b {
            (*bits, *sg, promoted(a))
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
        fn promoted(t: &Type) -> Type {
            match t {
                Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
                other => other.clone(),
            }
        }
        let pa = promoted(a);
        let pb = promoted(b);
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
