use super::*;

impl<'a> CodeGen<'a> {
    // ---------- x86-64 direct FP evaluation (fast path) ----------
    pub(super) fn fp_const_label(&mut self, bits: u64) -> String {
        if let Some(l) = self.fp_const_map.get(&bits) {
            return l.clone();
        }
        let label = format!(".Lk{}", self.fp_consts.len() + 1);
        self.fp_consts.push((label.clone(), bits));
        self.fp_const_map.insert(bits, label.clone());
        label
    }

    pub(super) fn fp_ident_can_load(&self, sym: SymId) -> bool {
        let s = &self.parser.syms[sym];
        let ty = self.parser.ty(s.ty);
        if matches!(ty, Type::F64) {
            if self.freg_of.get(sym).copied().flatten().is_some() {
                return true;
            }
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic;
        }
        if matches!(ty, Type::F32) {
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic;
        }
        if is_int_ty(ty) {
            if s.const_value.is_some() {
                return true;
            }
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            if self.reg_of.get(sym).copied().flatten().is_some() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic && self.type_size(ty) <= 4;
        }
        false
    }

    pub(super) fn fp_can_load(&self, e: &Expr) -> bool {
        match e {
            Expr::Float(_) | Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) => true,
            Expr::Sizeof { .. } => self.parser.const_eval(e).is_some(),
            Expr::BuiltinConstP(_) => true,
            Expr::Ident(sym) => self.fp_ident_can_load(*sym),
            Expr::Cast(to, inner) => {
                matches!(self.parser.ty(*to), Type::F64 | Type::F32)
                    && self.fp_can_load(self.parser.expr_ref(*inner))
            }
            Expr::Qual(_, inner) => self.fp_can_load(self.parser.expr_ref(*inner)),
            _ => false,
        }
    }

    pub(super) fn fp_load_ident_xmm(&mut self, sym: SymId, dest: &str) {
        let (ty, slot, name, is_global) = {
            let s = &self.parser.syms[sym];
            (
                self.parser.ty(s.ty).clone(),
                s.slot,
                s.link_name().to_string(),
                s.is_global,
            )
        };
        if matches!(ty, Type::F64 | Type::F32) {
            if matches!(ty, Type::F64) {
                if let Some(n) = self.freg_of.get(sym).copied().flatten() {
                    self.b.emit(format!("movapd %xmm{}, {}", 8 + n, dest));
                    return;
                }
            }
            let ins = if matches!(ty, Type::F32) {
                "cvtss2sd"
            } else {
                "movsd"
            };
            match slot {
                Some(slot) => self.b.emit(format!("{} -{}(%rbp), {}", ins, slot, dest)),
                None => self.b.emit(format!("{} {}(%rip), {}", ins, name, dest)),
            }
            return;
        }
        // integer -> double conversion
        if let Some(v) = self.parser.syms[sym].const_value {
            let label = self.fp_const_label((v as f64).to_bits());
            self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            return;
        }
        if let Some(n) = self.reg_of.get(sym).copied().flatten() {
            if n < 4 {
                // CREGS in the x86-64 backend are %r12..%r15 here.
                self.b.emit(format!("cvtsi2sd %r{}, {}", 12 + n, dest));
                return;
            }
            self.load_var(sym);
            self.b.emit(format!("cvtsi2sd %rax, {}", dest));
            return;
        }
        if let Some(slot) = slot.filter(|_| self.type_size(&ty) <= 4) {
            self.b.emit(format!("cvtsi2sd -{}(%rbp), {}", slot, dest));
            return;
        }
        if is_global && !self.pic && self.type_size(&ty) <= 4 {
            self.b.emit(format!("cvtsi2sd {}(%rip), {}", name, dest));
            return;
        }
        self.load_var(sym);
        self.b.emit(format!("cvtsi2sd %rax, {}", dest));
    }

    pub(super) fn fp_load_xmm(&mut self, e: &Expr, dest: &str) -> bool {
        if !self.fp_can_load(e) {
            return false;
        }
        match e {
            Expr::Float(f) => {
                if let Some(reg) = self.fp_const_regs.get(&f.to_bits()) {
                    self.b.emit(format!("movapd %xmm{}, {}", reg, dest));
                } else {
                    let label = self.fp_const_label(f.to_bits());
                    self.b.emit(format!("movsd {}(%rip), {}", label, dest));
                }
            }
            Expr::Int(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::UInt(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Char(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Sizeof { .. } => {
                let v = self.parser.const_eval(e).unwrap_or(0);
                let label = self.fp_const_label((v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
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
                let label = self.fp_const_label((v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Ident(sym) => self.fp_load_ident_xmm(*sym, dest),
            Expr::Cast(to, inner) => {
                let inner = self.parser.expr_ref(*inner);
                let inner_ty = self.parser.expr_type(inner);
                if !self.fp_load_xmm(inner, dest) {
                    return false;
                }
                if matches!(self.parser.ty(*to), Type::F32) && !matches!(inner_ty, Type::F32) {
                    // round to single precision, keep widened double repr
                    self.b.emit(format!("cvtsd2ss {0}, {0}", dest));
                    self.b.emit(format!("cvtss2sd {0}, {0}", dest));
                }
            }
            Expr::Qual(_, inner) => return self.fp_load_xmm(self.parser.expr_ref(*inner), dest),
            _ => return false,
        }
        true
    }

    pub(super) fn fp_third_reg(a: &str, b: &str) -> &'static str {
        for r in ["%xmm0", "%xmm1", "%xmm2"] {
            if r != a && r != b {
                return r;
            }
        }
        "%xmm2"
    }

    pub(super) fn fp_can_eval(&self, e: &Expr, dest: &str, scratch: &str, depth: u32) -> bool {
        if self.fp_can_load(e) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        if let Expr::BinOp(op, l, r) = e {
            let l = self.parser.expr_ref(*l);
            let r = self.parser.expr_ref(*r);
            if fp_arith_ins(*op).is_some() && matches!(self.parser.expr_type(e), Type::F64) {
                let third = Self::fp_third_reg(dest, scratch);
                return self.fp_can_eval(r, scratch, third, depth - 1) && self.fp_can_load(l);
            }
        }
        false
    }

    pub(super) fn fp_eval_to(&mut self, e: &Expr, dest: &str, scratch: &str, depth: u32) -> bool {
        if self.fp_load_xmm(e, dest) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        if let Expr::BinOp(op, l, r) = e {
            let l = self.parser.expr_ref(*l);
            let r = self.parser.expr_ref(*r);
            if let Some(ins) = fp_arith_ins(*op) {
                if !matches!(self.parser.expr_type(e), Type::F64) {
                    return false;
                }
                let third = Self::fp_third_reg(dest, scratch);
                if !self.fp_can_eval(r, scratch, third, depth - 1) {
                    return false;
                }
                if !self.fp_can_load(l) {
                    return false;
                }
                self.fp_eval_to(r, scratch, third, depth - 1);
                self.fp_load_xmm(l, dest);
                self.b.emit(format!("{} {}, {}", ins, scratch, dest));
                return true;
            }
        }
        false
    }

    pub(super) fn fp_can_store(&self, sym: SymId) -> bool {
        let s = &self.parser.syms[sym];
        if matches!(self.parser.ty(s.ty), Type::F64)
            && self.freg_of.get(sym).copied().flatten().is_some()
        {
            return true;
        }
        if s.slot.is_some() && s.align.is_none() {
            return true;
        }
        s.is_global && !s.tls && !self.pic
    }

    pub(super) fn fp_store_xmm0(&mut self, sym: SymId) {
        let (slot, name) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string())
        };
        if let Some(n) = self.freg_of.get(sym).copied().flatten() {
            self.b.emit(format!("movapd %xmm0, %xmm{}", 8 + n));
        } else if let Some(slot) = slot {
            self.b.emit(format!("movsd %xmm0, -{}(%rbp)", slot));
        } else {
            self.b.emit(format!("movsd %xmm0, {}(%rip)", name));
        }
    }

    pub(super) fn load_var(&mut self, sym: SymId) {
        if let Some(v) = self.parser.syms[sym].const_value {
            self.b.imm(v);
            return;
        }
        // A function designator decays to its address.
        if self.parser.syms[sym].is_func {
            let name = self.parser.syms[sym].link_name().to_string();
            self.b.func_addr(&name);
            return;
        }
        let vty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(vty, Type::Vector(..)) && self.type_size(&vty) == 16 {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.vec16_load_from_acc();
            return;
        }
        if matches!(vty, Type::Decimal32 | Type::Decimal64) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.load_ind(if matches!(vty, Type::Decimal32) {
                &Type::U32
            } else {
                &Type::U64
            });
            return;
        }
        if self.is_f80(&vty) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.f80_copy_to_temp();
            self.sp_off += 16;
            return;
        }
        if is_wide_type(&vty) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.cx_convert_from_acc(&Type::I64, &Type::I64);
            self.truncate_bitint(&vty);
            return;
        }
        if matches!(vty, Type::F32) {
            // `float` occupies four bytes in memory and is widened on load.
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.load_ind(&vty);
            return;
        }
        if let Some(r) = self.freg_of.get(sym).copied().flatten() {
            self.b.freg_load(r);
            return;
        }
        if let Some(r) = self.reg_of.get(sym).copied().flatten() {
            self.b.reg_load(r);
            return;
        }
        let (slot, name, align) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string(), s.align)
        };
        if let Some(slot) = slot {
            if let Some(a) = align {
                let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
                self.b.local_addr_aligned(slot, a);
                self.b.load_ind(&lty);
                // Narrow integer objects: extend after load.
                if matches!(lty, Type::Bool) {
                    self.b.bool_normalize();
                } else if is_int_ty(&lty) {
                    self.cast_conv(&lty, &lty);
                }
                return;
            } else {
                // Width-aware load for narrow objects: the slot may have been
                // written through a pointer (e.g. an `int *` out-parameter),
                // which stores only the object's own bytes, leaving garbage
                // in the slot's upper bytes.
                let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
                let base = match &lty {
                    Type::Atomic(inner) => (**inner).clone(),
                    _ => lty.clone(),
                };
                if matches!(
                    base,
                    Type::I8
                        | Type::I16
                        | Type::I32
                        | Type::U8
                        | Type::U16
                        | Type::U32
                        | Type::Bool
                ) {
                    self.b.local_addr(slot);
                    self.b.load_ind(&base);
                } else {
                    self.b.local_load(slot);
                }
            }
        } else if self.parser.syms[sym].is_register {
            if let Some(reg_name) = self.parser.syms[sym].asm_name.as_deref() {
                let root = self.b.asm_canonical_reg(reg_name);
                self.b.emit(self.b.asm_move_reg_to_acc(&root));
            }
            return;
        } else if self.parser.syms[sym].tls {
            let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
            self.b.tls_addr(&name);
            self.b.load_ind(&lty);
        } else {
            let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
            let base = match &lty {
                Type::Atomic(inner) => (**inner).clone(),
                _ => lty.clone(),
            };
            if matches!(
                base,
                Type::I8 | Type::I16 | Type::I32 | Type::U8 | Type::U16 | Type::U32 | Type::Bool
            ) || matches!(
                self.parser.syms[sym].visibility.as_deref(),
                Some("hidden" | "internal")
            ) {
                self.emit_global_addr(sym, &name);
                self.b.load_ind(&base);
            } else {
                self.b.global_load(&name);
            }
        }
        // Narrow integer objects are stored 8-byte-wide in their slot; bring
        // the loaded value back to the declared C type (sign/zero extension).
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(ty, Type::Bool) {
            self.b.bool_normalize();
        } else if is_int_ty(&ty) {
            // Slots hold sign-extended values for narrow signed locals
            // (store_var extends on store), so the load-time extension
            // is redundant at -O2 for slot-resident variables.
            let skip_extend = self.opt_level >= 2
                && self.target == Target::X86_64
                && slot.is_some()
                && matches!(ty, Type::I8 | Type::I16 | Type::I32);
            if !skip_extend {
                self.cast_conv(&ty, &ty);
            }
        }
    }

    pub(super) fn store_var(&mut self, sym: SymId, from: &Type) {
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(ty, Type::Vector(..)) && self.type_size(&ty) == 16 {
            if *from != ty {
                self.cast_conv(from, &ty);
            }
            // Value is in the vector register(s); compute the address
            // (acc) without disturbing them, then store.
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            match self.target {
                Target::X86_64 => {
                    self.b.emit("movq %rax, %r11".into());
                    self.b.emit("movups %xmm0, (%r11)".into());
                }
                Target::Aarch64 => self.b.emit("str q0, [x0]".into()),
                Target::Arm => self.b.emit("vst1.8 {q0}, [r0]".into()),
                Target::X86 => self.b.emit("movups [eax], xmm0".into()),
                Target::RiscV64 => {
                    self.b.emit("fsd fa0, 0(a0)".into());
                    self.b.emit("fsd fa1, 8(a0)".into());
                }
                Target::LoongArch64 => {
                    self.b.emit("fst.d $fa0, $a0, 0".into());
                    self.b.emit("fst.d $fa1, $a0, 8".into());
                }
                Target::Ppc64 => {
                    self.b.emit("stfd 1, 0(3)".into());
                    self.b.emit("stfd 2, 8(3)".into());
                }
            }
            return;
        }
        if is_big_vec(&ty) {
            // acc = address of source value.
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if matches!(ty, Type::Decimal32 | Type::Decimal64) {
            if *from != ty {
                self.cast_conv(from, &ty);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.pop_second();
            self.b.store_ind(if matches!(ty, Type::Decimal32) {
                &Type::U32
            } else {
                &Type::U64
            });
            return;
        }
        if matches!(ty, Type::Complex(_)) && matches!(from, Type::Complex(_)) {
            // acc = address of a complex temp holding the value.
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if is_wide_type(&ty) {
            if !is_wide_type(from) {
                self.cast_conv(from, &ty);
            }
            if matches!(ty, Type::BitInt(..)) {
                let m = self.sp_off;
                self.truncate_wide(m, &ty);
                self.cx_temp_addr(m);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if self.is_f80(&ty) {
            if !matches!(from, Type::F80) {
                self.cast_conv(from, &Type::F80);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.b.f80_store_ind();
            self.sp_off -= self.b.slot();
            return;
        }
        if matches!(ty, Type::F32) {
            self.b.f32_round();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            self.push();
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls {
                        self.b.tls_addr(&name);
                    } else {
                        self.emit_global_addr(sym, &name);
                    }
                }
            }
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
            return;
        }
        if matches!(ty, Type::Bool) {
            if self.is_f80(from) || is_double_ty(from) {
                self.cast_conv(from, &Type::Bool);
            } else {
                self.b.bool_normalize();
            }
        } else if is_int_ty(&ty) {
            // truncate to the declared width, then sign/zero-extend
            self.cast_conv(from, &ty);
            // Keep narrow signed locals sign-extended in their slots so
            // loads can skip the extension at -O2 (and register copies
            // are correct at every level).
            if self.target == Target::X86_64 && self.parser.syms[sym].slot.is_some() {
                match ty {
                    Type::I32 => self.b.emit("movslq %eax, %rax".into()),
                    Type::I16 => self.b.emit("movswq %ax, %rax".into()),
                    Type::I8 => self.b.emit("movsbq %al, %rax".into()),
                    _ => {}
                }
            }
        } else if is_double_ty(&ty) && !is_double_ty(from) {
            // cast_conv, not b.cast: wide (__int128) sources leave a temp
            // address in acc and need the i128_to_double libcall path.
            self.cast_conv(from, &Type::F64);
        }
        if let Some(r) = self.freg_of.get(sym).copied().flatten() {
            self.b.freg_store(r);
            return;
        }
        if let Some(r) = self.reg_of.get(sym).copied().flatten() {
            self.b.reg_store(r);
            return;
        }
        let (slot, name, align) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string(), s.align)
        };
        if let Some(slot) = slot {
            if let Some(a) = align {
                // value -> rcx; store at aligned address
                self.push();
                self.b.local_addr_aligned(slot, a);
                self.pop_second();
                self.b.assign_op(AssignOp::Set, &ty);
            } else {
                self.b.local_store(slot);
            }
        } else if self.parser.syms[sym].is_register {
            if let Some(reg_name) = self.parser.syms[sym].asm_name.as_deref() {
                let root = self.b.asm_canonical_reg(reg_name);
                self.b.emit(self.b.asm_move_reg_to_acc(&root));
            }
        } else if self.parser.syms[sym].tls {
            self.push();
            self.b.tls_addr(&name);
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
        } else if self.type_size(&ty) < 8
            || matches!(
                self.parser.syms[sym].visibility.as_deref(),
                Some("hidden" | "internal")
            )
        {
            self.push();
            self.emit_global_addr(sym, &name);
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
        } else {
            self.b.global_store(&name);
        }
    }
}
