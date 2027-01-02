use super::*;

impl<'a> CodeGen<'a> {
    // ---------- complex values: acc = address of a stack temp ----------
    // Temps are pushed slots; `mark` is the sp_off value right after the
    // temp was pushed (deepest point). The temp address at any later
    // moment is rsp + (sp_off - mark), recomputed by cx_temp_addr.

    pub(super) fn cx_elem(&self, ty: &Type) -> Type {
        match ty {
            Type::Complex(el) => el.as_ref().clone(),
            _ => Type::F64,
        }
    }

    pub(super) fn cx_new_temp(&mut self, elem: &Type) -> usize {
        let size = 2 * self.type_size(elem);
        let slots = (size + self.b.slot() - 1) / self.b.slot();
        for _ in 0..slots {
            self.b.imm(0);
            self.push();
        }
        self.sp_off
    }

    pub(super) fn cx_temp_size(&self, elem: &Type) -> usize {
        let size = 2 * self.type_size(elem);
        (size + self.b.slot() - 1) / self.b.slot() * self.b.slot()
    }

    pub(super) fn cx_temp_addr(&mut self, mark: usize) {
        self.b.stack_addr();
        let d = self.sp_off.saturating_sub(mark);
        if d > 0 {
            self.b.add_const(d);
        }
    }

    /// Store acc (a scalar part value) into temp at `off`.
    /// Slide the top `copy_size` bytes up by `dist` bytes (over a dead
    /// temp range of `dist` bytes directly above them), dropping the
    /// redundant top copy. Used after pushing complex call arguments so
    /// outgoing slots stay contiguous. The ascending chunked copy in
    /// copy_ind is safe here because dist >= one chunk (8 bytes).
    pub(super) fn cx_slide_down(&mut self, copy_size: usize, dist: usize) {
        self.b.stack_addr();
        self.push();
        self.b.stack_addr();
        self.b.add_const(self.b.slot());
        self.b.add_const(dist);
        self.pop_second();
        let ty = Type::Array(std::rc::Rc::new(Type::U8), Some(copy_size));
        self.b.copy_ind(&ty);
        // Drop exactly `dist`: the copied block lands at rsp+dist, so
        // raising rsp by dist puts it at the top (contiguous outgoing
        // slots). Dropping only copy_size would leave a gap.
        self.drop_slots(dist / self.b.slot());
    }

    /// Pad the stack by 8 bytes if needed so a following call is
    /// 16-byte aligned (sp_off is a multiple of the slot size).
    pub(super) fn align_stack_for_call(&mut self) {
        if !(self.sp_off + self.align_base).is_multiple_of(16) {
            match self.target {
                Target::X86_64 => self.b.emit("subq $8, %rsp".into()),
                Target::Aarch64 => self.b.emit("sub sp, sp, #8".into()),
                Target::Arm => self.b.emit("sub sp, sp, #8".into()),
                Target::X86 => self.b.emit("sub esp, 8".into()),
                Target::RiscV64 => self.b.emit("addi sp, sp, -8".into()),
                Target::LoongArch64 => self.b.emit("addi.d $sp, $sp, -8".into()),
                Target::Ppc64 => self.b.emit("addi 1, 1, -8".into()),
            }
            self.sp_off += 8;
        }
    }

    /// Generate a materialized argument's assignment statements, then
    /// drop any stack temps they leaked so outgoing slots stay contiguous.
    pub(super) fn gen_materialized_stmts(&mut self, stmts: &[Stmt]) {
        let spb = self.sp_off;
        for s in stmts {
            self.gen_stmt(s);
        }
        let leaked = self.sp_off - spb;
        if leaked > 0 {
            self.drop_slots(leaked / self.b.slot());
        }
    }

    pub(super) fn cx_store_part(&mut self, mark: usize, off: usize, elem: &Type) {
        if self.is_f80(elem) {
            // x87 convention: acc = address of the 16-byte source temp.
            // f80_store_ind pops the pushed source address and stores
            // through ax = destination (same net stack effect as
            // push+pop_second below).
            let base = self.sp_off;
            self.push();
            self.cx_temp_addr(mark);
            if off > 0 {
                self.b.add_const(off);
            }
            self.b.f80_store_ind();
            self.sp_off = base;
            return;
        }
        self.push();
        self.cx_temp_addr(mark);
        if off > 0 {
            self.b.add_const(off);
        }
        self.pop_second();
        self.b.store_ind(elem);
    }

    /// Load the part at the address in acc into acc (scalar convention:
    /// bits, or for x87 F80 the address of a fresh 16-byte copy temp).
    pub(super) fn cx_load_from_acc(&mut self, elem: &Type) {
        if self.is_f80(elem) {
            self.b.f80_copy_to_temp();
            self.sp_off += 16;
        } else {
            self.b.load_ind(elem);
        }
    }

    /// Load temp part at `off` into acc.
    pub(super) fn cx_load_part(&mut self, mark: usize, off: usize, elem: &Type) {
        self.cx_temp_addr(mark);
        if off > 0 {
            self.b.add_const(off);
        }
        self.cx_load_from_acc(elem);
    }

    /// Copy the complex value at acc (address) into a fresh temp,
    /// converting element type if needed. acc = new temp address.
    pub(super) fn cx_convert_from_acc(&mut self, src_elem: &Type, dst_elem: &Type) -> usize {
        self.push(); // save src address (below the new temp)
        let mark = self.cx_new_temp(dst_elem);
        let ssz = self.type_size(src_elem);
        let dsz = self.type_size(dst_elem);
        let tsize = self.cx_temp_size(dst_elem);
        for (soff, doff) in [(0usize, 0usize), (ssz, dsz)] {
            self.cx_temp_addr(mark);
            self.b.add_const(tsize);
            self.b.load_ind(&Type::I64);
            if soff > 0 {
                self.b.add_const(soff);
            }
            // Load the part as a scalar value. For x87 F80 this copies
            // the part into a fresh temp (balanced with the sp_off
            // adjustment cast_conv(F80 -> x) performs); a bare pointer
            // into the source temp would corrupt stack accounting.
            self.cx_load_from_acc(src_elem);
            if src_elem != dst_elem {
                self.cast_conv(src_elem, dst_elem);
            }
            self.cx_store_part(mark, doff, dst_elem);
        }
        self.cx_temp_addr(mark);
        mark
    }

    /// Evaluate `e` as a value of complex type `target_ty`;
    /// acc = address of a temp holding it. Returns the temp's mark
    /// (sp_off right after the temp was pushed), which callers such as
    /// the Cond copy loop need — final sp_off is not the mark when
    /// evaluation leaked conversion temps below the result temp.
    pub(super) fn eval_cx_typed(&mut self, e: &Expr, target_ty: &Type) -> usize {
        let dst_elem = self.cx_elem(target_ty);
        match self.parser.expr_type(e) {
            Type::Complex(el) => {
                let m = self.eval_cx(e);
                if *el != dst_elem {
                    self.cx_convert_from_acc(&el, &dst_elem)
                } else {
                    m
                }
            }
            from => {
                // Temp first: cx_new_temp loads imm(0) into acc, which
                // would clobber the scalar value if evaluated before.
                let mark = self.cx_new_temp(&dst_elem);
                self.eval(e);
                self.cast_conv(&from, &dst_elem);
                self.cx_store_part(mark, 0, &dst_elem);
                self.cx_temp_addr(mark);
                mark
            }
        }
    }

    pub(super) fn eval_cx(&mut self, e: &Expr) -> usize {
        let ty = self.parser.expr_type(e);
        let elem = self.cx_elem(&ty);
        match e {
            Expr::ComplexLit { re, im, .. } => {
                let mark = self.cx_new_temp(&elem);
                for (part, off) in [
                    (self.parser.expr_ref(*re), 0usize),
                    (self.parser.expr_ref(*im), self.type_size(&elem)),
                ] {
                    let pty = self.parser.expr_type(part);
                    self.eval(part);
                    if pty != elem {
                        self.cast_conv(&pty, &elem);
                    }
                    self.cx_store_part(mark, off, &elem);
                }
                self.cx_temp_addr(mark);
                mark
            }
            Expr::Ident(_)
            | Expr::Index(..)
            | Expr::Field(..)
            | Expr::PtrField(..)
            | Expr::UnaryOp(UnOp::Deref, _) => {
                self.eval_lvalue(e);
                self.cx_convert_from_acc(&elem, &elem)
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
                self.cx_convert_from_acc(&elem, &elem)
            }
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
                let parser = self.parser;
                self.gen_call(parser.expr_ref(*callee), args, *ret_buf);
                // The return temp is topmost after the call.
                self.sp_off.saturating_sub(self.cx_temp_size(&elem))
            }
            Expr::Cast(to, inner) => {
                let parser = self.parser;
                self.eval_cx_typed(parser.expr_ref(*inner), self.parser.ty(*to))
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.eval_cx_typed(parser.expr_ref(*inner), &ty)
            }
            Expr::Cond(c, a, b) => {
                let parser = self.parser;
                let c = parser.expr_ref(*c);
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
                let els = self.new_label("els");
                let end = self.new_label("cxend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                let sp_start = self.sp_off;
                let mark_t = self.eval_cx_typed(a, &ty);
                // acc already holds the then-temp address (absolute);
                // keep it across the jmp. sp_off at `end` must be the
                // then-path level on both paths: cx_temp_addr(mark)
                // computations by callers rely on sp_off tracking rsp,
                // and F80 evaluation leaks temps (cast/copy) that make
                // the else-path level differ.
                let sp_then = self.sp_off;
                self.b.jmp(&end);
                self.b.label(&els);
                let mark_e = self.eval_cx_typed(b, &ty);
                // Copy else-temp (top) down into then-temp.
                let esz = self.type_size(&elem);
                for off in [0usize, esz] {
                    self.cx_load_part(mark_e, off, &elem);
                    self.cx_store_part(mark_t, off, &elem);
                }
                self.cx_temp_addr(mark_t);
                // Runtime stack adjustment only: compile-time sp_off ran
                // through both arms, but at runtime the else path never
                // pushed the then-arm temps. Drop (else pushes + copy
                // loop) - (then pushes), then fix sp_off to sp_then so
                // it again tracks rsp on both paths.
                let diff =
                    (self.sp_off as i64 - sp_start as i64) - 2 * (sp_then as i64 - sp_start as i64);
                if diff >= 0 {
                    self.drop_slots((diff as usize) / self.b.slot());
                } else {
                    for _ in 0..(((-diff) as usize) / self.b.slot()) {
                        self.b.imm(0);
                        self.push();
                    }
                }
                self.sp_off = sp_then;
                self.b.label(&end);
                mark_t
            }
            Expr::Comma(v) => {
                for x in &v[..v.len().saturating_sub(1)] {
                    self.eval(x);
                }
                match v.last() {
                    Some(last) => self.eval_cx_typed(last, &ty),
                    None => self.sp_off,
                }
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts {
                    self.gen_stmt(s);
                }
                self.eval_cx_typed(self.parser.expr_ref(*value), &ty)
            }
            Expr::Assign(op, l, r) => {
                let parser = self.parser;
                self.eval_assign(*op, parser.expr_ref(*l), parser.expr_ref(*r));
                self.sp_off
            }
            Expr::ComplexPart { imag, e: inner } => {
                // Scalar result: routed here only from eval_cx_typed
                // contexts; compute the part directly.
                let inner = self.parser.expr_ref(*inner);
                let inner_ty = self.parser.expr_type(inner);
                let part_elem = self.cx_elem(&inner_ty);
                if matches!(inner_ty, Type::Complex(_)) {
                    let off = if *imag { self.type_size(&part_elem) } else { 0 };
                    self.eval_cx(inner);
                    if off > 0 {
                        self.b.add_const(off);
                    }
                    self.cx_load_from_acc(&part_elem);
                } else if *imag {
                    self.b.imm(0);
                } else {
                    self.eval(inner);
                }
                self.sp_off
            }
            Expr::UnaryOp(UnOp::BitNot, inner) => {
                // Conjugate (GCC's `~` on complex): negate the imaginary part
                // in place. Defensive: the parser desugars this already, but
                // falling to the `_` arm here would recurse forever.
                let parser = self.parser;
                let m = self.eval_cx_typed(parser.expr_ref(*inner), &ty);
                let esz = self.type_size(&elem);
                self.cx_load_part(m, esz, &elem);
                if self.is_f80(&elem) {
                    self.b.f80_neg();
                } else {
                    self.b.neg(&elem);
                }
                self.cx_store_part(m, esz, &elem);
                m
            }
            Expr::BinOp(..) => panic!(
                "internal error: complex binary op reached codegen (parser desugaring missed it)"
            ),
            _ => self.eval_cx_typed(e, &ty),
        }
    }

    // ---------- 128-bit integers: acc = address of a 16-byte temp ----------
    // Same temp-address convention as complex (elem = I64 halves).
    // `mark` = sp_off right after the temp was pushed (deepest point).

    pub(super) fn wide_binop_marks(&mut self, op: BinOp, ml: usize, mr: usize, dst: usize) {
        let u = Type::U64;
        let i64t = Type::I64;
        if op == BinOp::Sub {
            // Compute borrow = (lo_a < lo_b) before overwriting dst (dst may alias mr).
            self.cx_load_part(ml, 0, &i64t);
            self.push();
            self.cx_load_part(mr, 0, &i64t);
            self.pop_second();
            self.b.compare(BinOp::Lt, false, &u);
            self.push();
        }
        // lo part: load left, push, load right, pop_second (second=left)
        self.cx_load_part(ml, 0, &i64t);
        self.push();
        self.cx_load_part(mr, 0, &i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.cx_store_part(dst, 0, &i64t);
        if op == BinOp::Add {
            // carry = (lo_result < lo_a)
            self.cx_load_part(dst, 0, &i64t);
            self.push();
            self.cx_load_part(ml, 0, &i64t);
            self.pop_second();
            self.b.compare(BinOp::Lt, false, &u);
            self.push(); // save carry
        }
        // hi partial
        self.cx_load_part(ml, 8, &i64t);
        self.push();
        self.cx_load_part(mr, 8, &i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.push(); // save hi partial; stack: [hi_partial][carry]
                     // acc = carry (slot above the top), second = hi_partial
        self.b.stack_addr();
        self.b.add_const(self.b.slot());
        self.b.load_ind(&i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.drop_slots(1);
        self.cx_store_part(dst, 8, &i64t);
    }

    pub(super) fn wide_cmp(&mut self, op: BinOp, ml: usize, mr: usize, signed: bool) {
        let i64t = Type::I64;
        let hi_ty = if signed { Type::I64 } else { Type::U64 };
        let load_cmp = |this: &mut Self, off: usize, cmp_op: BinOp, ty: &Type| {
            this.cx_load_part(ml, off, &i64t);
            this.push();
            this.cx_load_part(mr, off, &i64t);
            this.pop_second();
            this.b.compare(cmp_op, false, ty);
        };
        match op {
            BinOp::Eq | BinOp::Ne => {
                load_cmp(self, 8, BinOp::Ne, &hi_ty);
                self.push();
                load_cmp(self, 0, BinOp::Ne, &Type::U64);
                self.pop_second();
                self.b.binop(BinOp::BitOr, false, &i64t);
                if op == BinOp::Eq {
                    self.b.logical_not();
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // No stack slots are kept across the branches: sp_off is
                // tracked linearly, so a slot pushed before the branch must
                // not be dropped on both paths (that desyncs sp_off by one
                // slot at the merge label). Recompute the hi compare on the
                // taken path instead.
                let lhi = self.new_label("widehi");
                let lend = self.new_label("wideend");
                load_cmp(self, 8, BinOp::Ne, &hi_ty);
                self.b.jump_if_nonzero(&lhi);
                load_cmp(self, 0, op, &Type::U64);
                self.b.jmp(&lend);
                self.b.label(&lhi);
                load_cmp(self, 8, op, &hi_ty);
                self.b.label(&lend);
            }
            _ => panic!("wide compare with {:?}", op),
        }
    }

    pub(super) fn truncate_wide(&mut self, mark: usize, ty: &Type) {
        let (bits, signed) = match ty {
            Type::BitInt(b, s) => (*b as u32, *s),
            _ => return,
        };
        if bits >= 128 {
            return;
        }
        let i64t = Type::I64;
        let u = Type::U64;
        let mask128: u128 = (1u128 << bits) - 1;
        let lo_mask = mask128 as u64;
        let hi_mask = (mask128 >> 64) as u64;
        for (off, mask) in [(0usize, lo_mask), (8usize, hi_mask)] {
            self.cx_load_part(mark, off, &i64t);
            self.push();
            self.b.imm_bits(mask);
            self.pop_second();
            self.b.binop(BinOp::BitAnd, false, &u);
            self.cx_store_part(mark, off, &i64t);
        }
        if signed && bits > 64 {
            // Fill hi bits [bits-64..64] with the sign bit (bit bits-1).
            self.cx_load_part(mark, 8, &i64t);
            self.push();
            self.b.imm((bits - 65) as i64);
            self.pop_second();
            self.b.binop(BinOp::Shr, false, &u); // acc = sign (0/1)
            self.push();
            self.b.imm_bits(u64::MAX);
            self.pop_second();
            self.b.binop(BinOp::Mul, false, &u); // acc = 0 or ~0
            self.push();
            self.b.imm((bits - 64) as i64);
            self.pop_second();
            self.b.binop(BinOp::Shl, false, &u); // acc = fill mask
            self.push();
            self.cx_load_part(mark, 8, &i64t);
            self.pop_second();
            self.b.binop(BinOp::BitOr, false, &u);
            self.cx_store_part(mark, 8, &i64t);
        }
        self.cx_temp_addr(mark);
    }

    pub(super) fn eval_wide_typed_m(&mut self, e: &Expr, target_ty: &Type) -> usize {
        let from = self.parser.expr_type(e);
        if crate::ast::decimal_width(target_ty).is_some()
            || crate::ast::decimal_width(&from).is_some()
        {
            self.eval(e);
            self.cast_conv(&from, target_ty);
            if is_wide_type(target_ty) {
                // acc = temp address holding the decimal128 value.
                return self.cx_convert_from_acc(&Type::I64, &Type::I64);
            }
            let mark = self.cx_new_temp(&Type::I64);
            self.cx_store_part(mark, 0, &Type::I64);
            self.b.imm(0);
            self.cx_store_part(mark, 8, &Type::I64);
            self.cx_temp_addr(mark);
            return mark;
        }
        if is_wide_type(&from) {
            let mark = self.eval_wide_m(e);
            if matches!(target_ty, Type::BitInt(..)) {
                self.truncate_wide(mark, target_ty);
            }
            self.cx_temp_addr(mark);
            return mark;
        }
        if is_double_ty(&from) {
            self.eval(e);
            if self.is_f80(&from) {
                self.b.f80_to_double();
                self.sp_off -= 16;
            }
            self.align_stack_for_call();
            self.b.i128_from_double(is_signed_ty(target_ty));
            self.sp_off += 2 * self.b.slot();
            let mark = self.sp_off;
            if matches!(target_ty, Type::BitInt(..)) {
                self.truncate_wide(mark, target_ty);
            }
            self.cx_temp_addr(mark);
            return mark;
        }
        let mark = self.cx_new_temp(&Type::I64);
        self.eval(e);
        self.cast_conv(&from, &Type::I64);
        self.cx_store_part(mark, 0, &Type::I64);
        if is_signed_ty(&from) && !matches!(from, Type::U64 | Type::U128) {
            self.cx_load_part(mark, 0, &Type::I64);
            self.push();
            self.b.imm(63);
            self.pop_second();
            self.b.binop(BinOp::Shr, false, &Type::I64);
            self.cx_store_part(mark, 8, &Type::I64);
        }
        if matches!(target_ty, Type::BitInt(..)) {
            self.truncate_wide(mark, target_ty);
        }
        self.cx_temp_addr(mark);
        mark
    }

    pub(super) fn eval_wide_binop_m(&mut self, op: BinOp, l: &Expr, r: &Expr, ty: &Type) -> usize {
        let signed = is_signed_ty(ty);
        match op {
            BinOp::Add | BinOp::Sub => {
                let ml = self.eval_wide_m(l);
                let mr = self.eval_wide_m(r);
                self.wide_binop_marks(op, ml, mr, mr);
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mr, ty);
                }
                self.cx_temp_addr(mr);
                mr
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                let ml = self.eval_wide_m(l);
                let mr = self.eval_wide_m(r);
                for off in [0usize, 8] {
                    self.cx_load_part(ml, off, &Type::I64);
                    self.push();
                    self.cx_load_part(mr, off, &Type::I64);
                    self.pop_second();
                    self.b.binop(op, false, &Type::U64);
                    self.cx_store_part(mr, off, &Type::I64);
                }
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mr, ty);
                }
                self.cx_temp_addr(mr);
                mr
            }
            BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let name = match (op, signed) {
                    (BinOp::Mul, _) => "__multi3",
                    (BinOp::Div, true) => "__divti3",
                    (BinOp::Div, false) => "__udivti3",
                    (BinOp::Mod, true) => "__modti3",
                    _ => "__umodti3",
                };
                if self.target == Target::X86_64 {
                    let ml = self.eval_wide_m(l);
                    let mr = self.eval_wide_m(r);
                    let mark = self.wide_libcall_regs(name, ml, mr);
                    if matches!(ty, Type::BitInt(..)) {
                        self.truncate_wide(mark, ty);
                    }
                    self.cx_temp_addr(mark);
                    return mark;
                }
                self.align_stack_for_call();
                let _ml = self.eval_wide_m(l);
                self.push(); // addr of a (backend consumes this slot)
                let _mr = self.eval_wide_m(r);
                self.b.i128_libcall(name, false);
                // Backend consumed B temp (16B) + addrA slot, pushed result (2 slots).
                self.sp_off = (self.sp_off as isize + self.b.slot() as isize - 16).max(0) as usize;
                let mark = self.sp_off;
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mark, ty);
                }
                self.cx_temp_addr(mark);
                mark
            }
            BinOp::Shl | BinOp::Shr => {
                let name = match (op, signed) {
                    (BinOp::Shl, _) => "__ashlti3",
                    (BinOp::Shr, true) => "__ashrti3",
                    _ => "__lshrti3",
                };
                if self.target == Target::X86_64 {
                    let mark = self.wide_shift_regs(name, l, r);
                    if matches!(ty, Type::BitInt(..)) {
                        self.truncate_wide(mark, ty);
                    }
                    self.cx_temp_addr(mark);
                    return mark;
                }
                self.align_stack_for_call();
                let ml = self.eval_wide_m(l);
                self.push(); // addr of a (backend consumes this slot)
                self.eval(r);
                self.b.i128_libcall(name, true);
                self.sp_off += self.b.slot();
                let _ = ml;
                let mark = self.sp_off;
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mark, ty);
                }
                self.cx_temp_addr(mark);
                mark
            }
            _ => panic!("wide binary op {:?} not supported", op),
        }
    }

    /// x86-64 wide libcall with operands passed in registers (SysV TI
    /// pair rdi:rsi / rdx:rcx): load A and B from their temp addresses,
    /// call, push the 128-bit result. Operand temps stay on the stack
    /// (callers drop leaked temps as usual). Returns the result mark.
    pub(super) fn wide_libcall_regs(&mut self, name: &str, ml: usize, mr: usize) -> usize {
        self.align_stack_for_call();
        self.cx_temp_addr(ml);
        self.b.emit("movq %rax, %r10".into());
        self.cx_temp_addr(mr);
        self.b.emit("movq (%r10), %rdi".into());
        self.b.emit("movq 8(%r10), %rsi".into());
        self.b.emit("movq (%rax), %rdx".into());
        self.b.emit("movq 8(%rax), %rcx".into());
        self.b
            .emit(format!("call {}", i128_helper_label_for(self.target, name)));
        self.b.emit("pushq %rdx".into());
        self.b.emit("pushq %rax".into());
        self.b.emit("movq %rsp, %rax".into());
        self.sp_off += 2 * self.b.slot();
        self.sp_off
    }

    /// Shift variant: materialize the count first (it may contain temps
    /// of its own), then load A into rdi:rsi and the count into rdx.
    pub(super) fn wide_shift_regs(&mut self, name: &str, l: &Expr, r: &Expr) -> usize {
        self.b.imm(0);
        self.push();
        let mc = self.sp_off;
        self.eval(r);
        self.cx_store_part(mc, 0, &Type::I64);
        let ml = self.eval_wide_m(l);
        self.align_stack_for_call();
        self.cx_temp_addr(mc);
        self.b.emit("movq (%rax), %rdx".into());
        self.cx_temp_addr(ml);
        self.b.emit("movq %rax, %r10".into());
        self.b.emit("movq (%r10), %rdi".into());
        self.b.emit("movq 8(%r10), %rsi".into());
        self.b
            .emit(format!("call {}", i128_helper_label_for(self.target, name)));
        self.b.emit("pushq %rdx".into());
        self.b.emit("pushq %rax".into());
        self.b.emit("movq %rsp, %rax".into());
        self.sp_off += 2 * self.b.slot();
        self.sp_off
    }

    pub(super) fn eval_wide_m(&mut self, e: &Expr) -> usize {
        let mark = self.eval_wide_m_inner(e);
        let ty = self.parser.expr_type(e);
        if is_wide_type(&ty) && matches!(ty, Type::BitInt(..)) {
            self.truncate_wide(mark, &ty);
        }
        self.cx_temp_addr(mark);
        mark
    }

    pub(super) fn eval_wide_m_inner(&mut self, e: &Expr) -> usize {
        let ty = self.parser.expr_type(e);
        if !is_wide_type(&ty) {
            return self.eval_wide_typed_m(e, &Type::I128);
        }
        let i64t = Type::I64;
        match e {
            Expr::Ident(_)
            | Expr::Index(..)
            | Expr::Field(..)
            | Expr::PtrField(..)
            | Expr::UnaryOp(UnOp::Deref, _) => {
                self.eval_lvalue(e);
                self.cx_convert_from_acc(&i64t, &i64t)
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
                self.cx_convert_from_acc(&i64t, &i64t)
            }
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
                let parser = self.parser;
                self.gen_call(parser.expr_ref(*callee), args, *ret_buf);
                self.sp_off
            }
            Expr::Cast(to, inner) => {
                let parser = self.parser;
                self.eval_wide_typed_m(parser.expr_ref(*inner), self.parser.ty(*to))
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.eval_wide_typed_m(parser.expr_ref(*inner), &ty)
            }
            Expr::BinOp(op, l, r) => {
                let parser = self.parser;
                self.eval_wide_binop_m(*op, parser.expr_ref(*l), parser.expr_ref(*r), &ty)
            }
            Expr::Cond(c, a, b) => {
                let parser = self.parser;
                let c = parser.expr_ref(*c);
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
                let els = self.new_label("welse");
                let end = self.new_label("wend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                let mark_t = self.eval_wide_typed_m(a, &ty);
                self.b.jmp(&end);
                self.b.label(&els);
                let mark_e = self.eval_wide_typed_m(b, &ty);
                for off in [0usize, 8] {
                    self.cx_load_part(mark_e, off, &i64t);
                    self.cx_store_part(mark_t, off, &i64t);
                }
                self.drop_slots((mark_e - mark_t) / self.b.slot());
                self.b.label(&end);
                self.cx_temp_addr(mark_t);
                mark_t
            }
            Expr::Comma(v) => {
                for x in &v[..v.len().saturating_sub(1)] {
                    self.eval(x);
                }
                match v.last() {
                    Some(last) => self.eval_wide_typed_m(last, &ty),
                    None => self.cx_new_temp(&i64t),
                }
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts {
                    self.gen_stmt(s);
                }
                self.eval_wide_typed_m(self.parser.expr_ref(*value), &ty)
            }
            Expr::Assign(op, l, r) => {
                let parser = self.parser;
                self.eval_assign(*op, parser.expr_ref(*l), parser.expr_ref(*r));
                self.sp_off
            }
            Expr::UnaryOp(UnOp::Neg, inner) => {
                let parser = self.parser;
                let mark = self.eval_wide_m(parser.expr_ref(*inner));
                let zero = self.cx_new_temp(&i64t);
                self.wide_binop_marks(BinOp::Sub, zero, mark, mark);
                self.cx_temp_addr(mark);
                mark
            }
            Expr::UnaryOp(UnOp::BitNot, inner) => {
                let parser = self.parser;
                let mark = self.eval_wide_m(parser.expr_ref(*inner));
                for off in [0usize, 8] {
                    self.cx_load_part(mark, off, &i64t);
                    self.b.bit_not();
                    self.cx_store_part(mark, off, &i64t);
                }
                self.cx_temp_addr(mark);
                mark
            }
            Expr::UnaryOp(_, inner) => {
                let parser = self.parser;
                self.eval_wide_m(parser.expr_ref(*inner))
            }
            Expr::DecimalLit { bits, width: 128 } => {
                let mark = self.cx_new_temp(&i64t);
                self.b.imm(*bits as i64);
                self.cx_store_part(mark, 0, &i64t);
                self.b.imm((*bits >> 64) as i64);
                self.cx_store_part(mark, 8, &i64t);
                self.cx_temp_addr(mark);
                mark
            }
            _ => self.eval_wide_typed_m(e, &ty),
        }
    }

    pub(super) fn eval_atomic_op(&mut self, e: &Expr) {
        let (kind, ptr, val, expected) = match e {
            Expr::AtomicOp {
                kind,
                ptr,
                val,
                expected,
            } => (
                *kind,
                self.parser.expr_ref(*ptr),
                val.map(|id| self.parser.expr_ref(id)),
                expected.map(|id| self.parser.expr_ref(id)),
            ),
            _ => unreachable!(),
        };
        let pty = match self.parser.expr_type(ptr) {
            Type::Ptr(el) => el.as_ref().clone(),
            t => t,
        };
        // atomic_flag is a 1-byte struct wrapper around _Bool.
        let pty = if matches!(pty, Type::Struct { .. }) && self.type_size(&pty) == 1 {
            Type::U8
        } else {
            pty
        };
        // Floating exchange/CAS operate on the bit pattern (u64/u32).
        let inty = match pty {
            Type::F64 => Type::U64,
            Type::F32 => Type::U32,
            ref t => t.clone(),
        };
        let is_f32 = matches!(pty, Type::F32);
        match kind {
            AtomicKind::Fence => {
                match self.target {
                    Target::X86_64 | Target::X86 => self.b.emit("mfence".into()),
                    Target::Aarch64 | Target::Arm => self.b.emit("dmb sy".into()),
                    Target::RiscV64 => self.b.emit("fence rw, rw".into()),
                    Target::LoongArch64 => self.b.emit("dbar 0".into()),
                    Target::Ppc64 => self.b.emit("lwsync".into()),
                }
                self.b.imm(0);
            }
            AtomicKind::Load => {
                self.eval(ptr);
                if is_f32 {
                    self.b.load_ind(&pty);
                } else {
                    self.b.atomic_load(&pty);
                    self.truncate_bitint(&pty);
                }
            }
            AtomicKind::Store => {
                let v = val.as_ref().expect("atomic store needs a value");
                self.eval(v);
                self.push();
                self.eval(ptr);
                self.pop_second();
                if is_f32 {
                    self.b.store_ind(&pty);
                } else {
                    self.b.atomic_store(&pty);
                }
            }
            AtomicKind::Exchange => {
                let v = val.as_ref().expect("atomic exchange needs a value");
                self.eval(v);
                if is_f32 {
                    // Internal float values are doubles: convert to the
                    // stored 32-bit pattern for the exchange.
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("movd %xmm0, %eax".into());
                }
                self.push();
                self.eval(ptr);
                self.pop_second();
                self.b.atomic_exchange(&inty);
                if is_f32 {
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                    self.b.emit("movq %xmm0, %rax".into());
                }
                self.truncate_bitint(&pty);
            }
            AtomicKind::Cas => {
                let v = val.as_ref().expect("atomic cas needs a desired value");
                let x = expected
                    .as_ref()
                    .expect("atomic cas needs an expected pointer");
                self.eval(x);
                self.push();
                self.eval(v);
                if is_f32 {
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("movd %xmm0, %eax".into());
                }
                self.push();
                self.eval(ptr);
                self.pop_second();
                self.b.atomic_cas(&inty);
                self.drop_slots(1);
            }
            AtomicKind::FetchAdd
            | AtomicKind::FetchSub
            | AtomicKind::FetchAnd
            | AtomicKind::FetchOr
            | AtomicKind::FetchXor => {
                let v = val.as_ref().expect("atomic fetch-op needs a value");
                self.eval(v);
                self.push();
                self.eval(ptr);
                self.pop_second();
                if is_f32 {
                    panic!("__atomic_fetch_* on float is not supported");
                }
                let bop = match kind {
                    AtomicKind::FetchAdd => BinOp::Add,
                    AtomicKind::FetchSub => BinOp::Sub,
                    AtomicKind::FetchAnd => BinOp::BitAnd,
                    AtomicKind::FetchOr => BinOp::BitOr,
                    _ => BinOp::BitXor,
                };
                self.b.atomic_fetch_op(bop, &pty);
                self.truncate_bitint(&pty);
            }
        }
    }

    pub(super) fn eval_assign(&mut self, op: AssignOp, l: &Expr, r: &Expr) {
        let ty = self.parser.resolve_ty(&self.parser.expr_type(l));
        let rty = self.parser.resolve_ty(&self.parser.expr_type(r));
        if matches!(ty, Type::Complex(_)) {
            if !matches!(op, AssignOp::Set) {
                panic!("internal error: complex compound assignment reached codegen (parser desugaring missed it)");
            }
            let sp_before_rhs = self.sp_off;
            // Direct address copy is only valid when the element types
            // already match; otherwise convert through a temp.
            let is_lval = matches!(
                r,
                Expr::Ident(_)
                    | Expr::Index(..)
                    | Expr::Field(..)
                    | Expr::PtrField(..)
                    | Expr::UnaryOp(UnOp::Deref, _)
            ) && self.parser.expr_type(r) == ty;
            if is_lval {
                self.eval_lvalue(r);
            } else {
                self.eval_cx_typed(r, &ty);
            }
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            let leaked = self.sp_off - sp_before_rhs;
            if leaked > 0 {
                self.drop_slots(leaked / self.b.slot());
            }
            return;
        }
        if is_wide_type(&ty) {
            if !matches!(op, AssignOp::Set) {
                panic!("internal error: wide compound assignment reached codegen (parser desugaring missed it)");
            }
            let sp_before_rhs = self.sp_off;
            let rty = self.parser.expr_type(r);
            let is_lval = is_wide_type(&rty)
                && matches!(
                    r,
                    Expr::Ident(_)
                        | Expr::Index(..)
                        | Expr::Field(..)
                        | Expr::PtrField(..)
                        | Expr::UnaryOp(UnOp::Deref, _)
                );
            if is_lval {
                self.eval_lvalue(r);
                self.cx_convert_from_acc(&Type::I64, &Type::I64);
                if matches!(ty, Type::BitInt(..)) {
                    let m = self.sp_off;
                    self.truncate_wide(m, &ty);
                    self.cx_temp_addr(m);
                }
            } else {
                self.eval_wide_typed_m(r, &ty);
            }
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            let leaked = self.sp_off - sp_before_rhs;
            if leaked > 0 {
                self.drop_slots(leaked / self.b.slot());
            }
            return;
        }
        // Scalar variables can be updated directly, without taking
        // their address and going through the generic lvalue path.
        if let Expr::Ident(sym) = l {
            let direct = {
                let s = &self.parser.syms[*sym];
                !matches!(
                    ty,
                    Type::Array(..) | Type::Struct { .. } | Type::Func { .. }
                ) && !is_big_vec(&ty)
                    && (s.slot.is_some() || s.is_global)
            };
            if direct {
                if matches!(op, AssignOp::Set) {
                    self.eval(r);
                    if self.is_f80(&ty) {
                        self.cast_conv(&rty, &ty);
                        self.store_var(*sym, &ty);
                        return;
                    }
                    if is_double_ty(&ty) && !is_double_ty(&rty) {
                        self.b.cast(&rty, &Type::F64);
                        // acc now holds F64 bits already; do not let
                        // store_var convert from the original type again.
                        self.store_var(*sym, &Type::F64);
                    } else {
                        self.store_var(*sym, &rty);
                    }
                    return;
                }
                if self.is_f80(&ty) {
                    if let Some(bop) = assign_binop(op) {
                        let base = self.sp_off;
                        self.load_var(*sym);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_binop(bop);
                        self.sp_off = base + 16;
                        self.store_var(*sym, &ty);
                        return;
                    }
                }
                // x86-64 direct FP compound assignment: s op= rhs entirely
                // in xmm registers when both sides are directly loadable.
                if self.target == Target::X86_64 && matches!(ty, Type::F64) {
                    if let Some(bop) = assign_binop(op) {
                        if matches!(bop, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
                            let l_expr = Expr::Ident(*sym);
                            let freg = self.freg_of.get(*sym).copied().flatten();
                            let can_direct_home =
                                freg.is_some() && self.fp_can_eval(r, "%xmm1", "%xmm0", 2);
                            if can_direct_home {
                                // Operate directly on the home xmm register:
                                // no load/store round-trip through %xmm0.
                                self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                                let ins = fp_arith_ins(bop).unwrap();
                                self.b
                                    .emit(format!("{} %xmm1, %xmm{}", ins, 8 + freg.unwrap()));
                                return;
                            }
                            if self.fp_can_load(&l_expr)
                                && self.fp_can_store(*sym)
                                && self.fp_can_eval(r, "%xmm1", "%xmm0", 2)
                            {
                                self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                                self.fp_load_xmm(&l_expr, "%xmm0");
                                let ins = fp_arith_ins(bop).unwrap();
                                self.b.emit(format!("{} %xmm1, %xmm0", ins));
                                self.fp_store_xmm0(*sym);
                                return;
                            }
                        }
                    }
                }
                if let Some(bop) = assign_binop(op) {
                    // Usual arithmetic conversions with the LHS type.
                    let common: Option<Type> = if is_int_ty(&ty)
                        && is_int_ty(&rty)
                        && !matches!(bop, BinOp::Shl | BinOp::Shr)
                        && !matches!(ty, Type::BitInt(..))
                        && !matches!(rty, Type::BitInt(..))
                    {
                        Some(usual_common_ty(&ty, &rty))
                    } else {
                        None
                    };
                    self.load_var(*sym);
                    if let Some(ct) = &common {
                        if &ty != ct {
                            self.cast_conv(&ty, ct);
                        }
                    }
                    self.push();
                    self.eval(r);
                    if is_double_ty(&ty) && !is_double_ty(&rty) {
                        self.b.cast(&rty, &Type::F64);
                    } else if let Some(ct) = &common {
                        if &rty != ct {
                            self.cast_conv(&rty, ct);
                        }
                    }
                    if matches!(bop, BinOp::Add | BinOp::Sub) {
                        if let Type::Ptr(e) = &ty {
                            if matches!(rty, Type::I8 | Type::I16 | Type::I32) {
                                self.cast_conv(&rty, &Type::I64);
                            }
                            let sz = self.type_size(e);
                            if sz != 1 {
                                self.push();
                                self.b.imm(sz as i64);
                                self.pop_second();
                                self.b.binop(BinOp::Mul, false, &Type::I64);
                            }
                        }
                    }
                    self.pop_second();
                    self.b
                        .binop(bop, is_double_ty(&ty), common.as_ref().unwrap_or(&ty));
                    self.store_var(*sym, &ty);
                    return;
                }
            }
        }
        if self.is_f80(&ty) {
            let base = self.sp_off;
            if matches!(op, AssignOp::Set) {
                self.eval(r);
                let rr = self.parser.expr_type(r);
                self.cast_conv(&rr, &ty);
                self.push();
                self.eval_lvalue(l);
                self.b.f80_store_ind();
                self.sp_off = base + 16;
            } else if let Some(bop) = assign_binop(op) {
                self.eval_lvalue(l);
                self.push();
                self.b.f80_copy_to_temp();
                self.push();
                self.eval_f80(r);
                self.push();
                self.b.f80_binop(bop);
                self.b.f80_store_below();
                self.sp_off = base + 16;
            }
            return;
        }
        // Bitfield assignment: read-modify-write.
        {
            let (st, name, base_expr, is_ptr) = match l {
                Expr::Field(b, n) => {
                    let b = self.parser.expr_ref(*b);
                    (self.parser.expr_type(b), n, b, false)
                }
                Expr::PtrField(b, n) => {
                    let b = self.parser.expr_ref(*b);
                    (self.parser.expr_type(b), n, b, true)
                }
                _ => (Type::Void, &String::new(), l, false),
            };
            if let Some(bit) = self.parser.field_bit(&st, name) {
                if matches!(l, Expr::Field(..) | Expr::PtrField(..)) {
                    if matches!(op, AssignOp::Set) {
                        self.bitfield_write(base_expr, is_ptr, bit, r);
                        return;
                    } else if let Some(bop) = assign_binop(op) {
                        self.bitfield_assign_op(base_expr, is_ptr, bit, bop, r);
                        return;
                    }
                }
            }
        }
        // 16-byte vector assignment through a general lvalue: the value
        // stays in the vector register while the destination address is
        // computed in the accumulator.
        if matches!(op, AssignOp::Set)
            && matches!(ty, Type::Vector(..))
            && self.type_size(&ty) == 16
        {
            self.eval(r);
            if rty != ty {
                self.cast_conv(&rty, &ty);
            }
            self.eval_lvalue(l);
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
        // Structs are copied by address. Register-returned <=8-byte structs
        // are materialized into a temp by gen_call, so acc is an address
        // there too, never a packed register value.
        if matches!(op, AssignOp::Set) && (matches!(ty, Type::Struct { .. }) || is_big_vec(&ty)) {
            self.eval_lvalue(r);
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        self.eval(r);
        if matches!(ty, Type::BitInt(..)) {
            self.cast_conv(&rty, &ty);
        } else if is_double_ty(&ty) && !is_double_ty(&rty) {
            self.b.cast(&rty, &Type::F64);
        } else if !is_double_ty(&ty) && is_double_ty(&rty) {
            // Floating value stored into an integer lvalue (e.g. a struct
            // field or through a pointer): convert, don't store raw bits.
            self.cast_conv(&rty, &ty);
        }
        self.push();
        self.eval_lvalue(l);
        self.pop_second();
        let eff_ty =
            if !matches!(op, AssignOp::Set) && matches!(ty, Type::F80) && !self.b.f80_supported() {
                Type::F64
            } else {
                ty.clone()
            };
        self.b.assign_op(op, &eff_ty);
    }

    pub(super) fn call_sig(&self, callee: &Expr) -> (Type, bool, Vec<Type>) {
        let ty = if let Expr::Ident(sym) = callee {
            self.parser.sym_ty(*sym).clone()
        } else {
            self.parser.expr_type(callee)
        };
        let sig = match &ty {
            Type::Func {
                ret,
                params,
                varargs,
            } => Some((ret.as_ref().clone(), *varargs, params.clone())),
            Type::Ptr(inner) => match inner.as_ref() {
                Type::Func {
                    ret,
                    params,
                    varargs,
                } => Some((ret.as_ref().clone(), *varargs, params.clone())),
                _ => None,
            },
            _ => None,
        };
        match sig {
            Some((ret, varargs, params)) => (
                ret,
                varargs,
                params.iter().map(|t| t.as_ref().clone()).collect(),
            ),
            None => (Type::I64, false, vec![]),
        }
    }

    /// x2 loop unrolling for counted `for` loops with literal bounds:
    /// `for (iv = a; iv < b; iv++) BODY` (and the other three
    /// comparisons / directions). An odd trip count peels one iteration
    /// so the main loop runs in pairs with a single condition test.
    /// Bodies with break/continue/goto/labels, or writes to the
    /// induction variable, are rejected.
    pub(super) fn try_vectorize_fp_sum(
        &mut self,
        iv: SymId,
        lo: i64,
        diff: i64,
        body: &Stmt,
    ) -> bool {
        // Only vectorize exact-in-double integer induction ranges.
        if diff < 4 || lo < 0 || lo.saturating_add(diff) > (1i64 << 52) {
            return false;
        }
        fn unwrap_expr(mut s: &Stmt) -> Option<&Expr> {
            loop {
                match s {
                    Stmt::Block(v) if v.len() == 1 => s = &v[0],
                    Stmt::Expr(e) => return Some(e),
                    _ => return None,
                }
            }
        }
        let Some(expr) = unwrap_expr(body) else {
            return false;
        };
        let parser = self.parser;
        let Expr::Assign(AssignOp::Add, lhs, rhs) = expr else {
            return false;
        };
        let lhs = parser.expr_ref(*lhs);
        let rhs = parser.expr_ref(*rhs);
        let Expr::Ident(acc) = lhs else {
            return false;
        };
        if *acc == iv || self.addr_taken.contains(acc) {
            return false;
        }
        if !matches!(self.parser.sym_ty(*acc), Type::F64) {
            return false;
        }
        let Expr::BinOp(BinOp::Div, num, den) = rhs else {
            return false;
        };
        let num = parser.expr_ref(*num);
        let den = parser.expr_ref(*den);
        let num_val = match num {
            Expr::Float(v) => *v,
            _ => return false,
        };
        let den_is_iv = match den {
            Expr::Ident(s) => *s == iv,
            Expr::Cast(_, inner) => {
                matches!(parser.expr_ref(*inner), Expr::Ident(s) if *s == iv)
            }
            _ => false,
        };
        if !den_is_iv {
            return false;
        }

        let vec_count = (diff / 4) * 4;
        let rem = diff - vec_count;
        let c_lbl = self.fp_const_label(num_val.to_bits());
        let step_lbl = self.fp_const_label(4.0f64.to_bits());
        let v0_lbl = self.fp_const_label((lo as f64).to_bits());
        let v1_lbl = self.fp_const_label(((lo + 1) as f64).to_bits());
        let v2_lbl = self.fp_const_label(((lo + 2) as f64).to_bits());
        let v3_lbl = self.fp_const_label(((lo + 3) as f64).to_bits());
        let loop_lbl = self.new_label("vecfp");

        // Initialize packed induction vectors [lo, lo+1] and [lo+2, lo+3].
        self.b.emit(format!("movsd {}(%rip), %xmm0", v0_lbl));
        self.b.emit(format!("movsd {}(%rip), %xmm1", v1_lbl));
        self.b.emit("unpcklpd %xmm1, %xmm0".into());
        self.b.emit(format!("movsd {}(%rip), %xmm1", v2_lbl));
        self.b.emit(format!("movsd {}(%rip), %xmm3", v3_lbl));
        self.b.emit("unpcklpd %xmm3, %xmm1".into());
        // Constant broadcast [C, C] in %xmm2, [4.0, 4.0] in %xmm6.
        self.b.emit(format!("movsd {}(%rip), %xmm2", c_lbl));
        self.b.emit("unpcklpd %xmm2, %xmm2".into());
        self.b.emit(format!("movsd {}(%rip), %xmm6", step_lbl));
        self.b.emit("unpcklpd %xmm6, %xmm6".into());
        // Two independent vector accumulators %xmm4, %xmm5.
        self.b.emit("pxor %xmm4, %xmm4".into());
        self.b.emit("pxor %xmm5, %xmm5".into());
        self.b.emit(format!("movq ${}, %rcx", vec_count));

        self.b.label(&loop_lbl);
        self.b.emit("movapd %xmm2, %xmm3".into());
        self.b.emit("divpd %xmm0, %xmm3".into());
        self.b.emit("addpd %xmm3, %xmm4".into());
        self.b.emit("addpd %xmm6, %xmm0".into());
        self.b.emit("movapd %xmm2, %xmm7".into());
        self.b.emit("divpd %xmm1, %xmm7".into());
        self.b.emit("addpd %xmm7, %xmm5".into());
        self.b.emit("addpd %xmm6, %xmm1".into());
        self.b.emit("subq $4, %rcx".into());
        self.b.emit(format!("jne {}", loop_lbl));

        // Horizontal reduction into %xmm4.
        self.b.emit("addpd %xmm5, %xmm4".into());
        self.b.emit("movapd %xmm4, %xmm0".into());
        self.b.emit("unpckhpd %xmm4, %xmm0".into());
        self.b.emit("addsd %xmm0, %xmm4".into());

        // Scalar tail (0..3 iterations).
        if rem > 0 {
            self.b.emit(format!("movsd {}(%rip), %xmm2", c_lbl));
            for k in 0..rem {
                let idx_val = lo + vec_count + k;
                self.b.emit(format!("movq ${}, %rax", idx_val));
                self.b.emit("cvtsi2sd %rax, %xmm0".into());
                self.b.emit("movapd %xmm2, %xmm1".into());
                self.b.emit("divsd %xmm0, %xmm1".into());
                self.b.emit("addsd %xmm1, %xmm4".into());
            }
        }

        // Add reduced sum into `acc`.
        if let Some(r) = self.freg_of.get(*acc).copied().flatten() {
            self.b.emit(format!("addsd %xmm4, %xmm{}", 8 + r));
        } else {
            let slot = self.sym_slot(*acc);
            self.b.emit(format!("movsd -{}(%rbp), %xmm0", slot));
            self.b.emit("addsd %xmm4, %xmm0".into());
            self.b.emit(format!("movsd %xmm0, -{}(%rbp)", slot));
        }
        // Set induction var `iv` to final value `lo + diff`.
        self.b.imm(lo + diff);
        let iv_ty = self.parser.sym_ty(iv).clone();
        self.store_var(iv, &iv_ty);
        true
    }

    pub(super) fn try_unroll_for(
        &mut self,
        init: Option<&Stmt>,
        cond: &Option<Expr>,
        step: &Option<Expr>,
        body: &Stmt,
    ) -> bool {
        let lit = |e: &Expr| match e {
            Expr::Int(x) => Some(*x),
            Expr::Char(x) => Some(*x),
            _ => None,
        };
        let ident = |e: &Expr| match e {
            Expr::Ident(s) => Some(*s),
            _ => None,
        };
        let (iv, a) = match init {
            Some(s) => match s {
                Stmt::Decl(vars) if vars.len() == 1 => {
                    let v = &vars[0];
                    match &v.init {
                        Some(e) => match lit(e) {
                            Some(x) => (v.sym, x),
                            None => return false,
                        },
                        None => return false,
                    }
                }
                Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) => {
                    let parser = self.parser;
                    let iv = match ident(parser.expr_ref(*lhs)) {
                        Some(s) => s,
                        None => return false,
                    };
                    match lit(parser.expr_ref(*rhs)) {
                        Some(x) => (iv, x),
                        None => return false,
                    }
                }
                _ => return false,
            },
            None => return false,
        };
        let cond = match cond {
            Some(c) => c,
            None => return false,
        };
        let step = match step {
            Some(s) => s,
            None => return false,
        };
        // (trip count, increasing?)
        let parsed: Option<(i64, bool)> = (|| {
            let parser = self.parser;
            let (op, l, r) = match cond {
                Expr::BinOp(op, l, r) => (*op, parser.expr_ref(*l), parser.expr_ref(*r)),
                _ => return None,
            };
            if ident(l) == Some(iv) {
                let b = lit(r)?;
                match op {
                    BinOp::Lt => b.checked_sub(a).map(|d| (d, true)),
                    BinOp::Le => b
                        .checked_add(1)
                        .and_then(|b1| b1.checked_sub(a))
                        .map(|d| (d, true)),
                    BinOp::Gt => a.checked_sub(b).map(|d| (d, false)),
                    BinOp::Ge => a
                        .checked_add(1)
                        .and_then(|a1| a1.checked_sub(b))
                        .map(|d| (d, false)),
                    _ => None,
                }
            } else if ident(r) == Some(iv) {
                let b = lit(l)?;
                match op {
                    BinOp::Gt => b.checked_sub(a).map(|d| (d, true)),
                    BinOp::Ge => b
                        .checked_add(1)
                        .and_then(|b1| b1.checked_sub(a))
                        .map(|d| (d, true)),
                    BinOp::Lt => a.checked_sub(b).map(|d| (d, false)),
                    BinOp::Le => a
                        .checked_add(1)
                        .and_then(|a1| a1.checked_sub(b))
                        .map(|d| (d, false)),
                    _ => None,
                }
            } else {
                None
            }
        })();
        let (diff, inc) = match parsed {
            Some(x) => x,
            None => return false,
        };
        let parser = self.parser;
        let step_ok = match step {
            Expr::IncDec {
                inc: i,
                pre: false,
                e,
            } => ident(parser.expr_ref(*e)) == Some(iv) && *i == inc,
            Expr::Assign(op2, lhs, rhs) => {
                ident(parser.expr_ref(*lhs)) == Some(iv)
                    && lit(parser.expr_ref(*rhs)) == Some(1)
                    && matches!((op2, inc), (AssignOp::Add, true) | (AssignOp::Sub, false))
            }
            _ => false,
        };
        if !step_ok
            || stmt_has_break_continue(&self.parser.expr_arena, &self.parser.stmt_arena, body)
            || stmt_has_label(&self.parser.expr_arena, &self.parser.stmt_arena, body)
            || stmt_assigns_sym(&self.parser.expr_arena, &self.parser.stmt_arena, body, iv)
            || self.addr_taken.contains(&iv)
        {
            return false;
        }
        if !self.no_sse
            && self.target == Target::X86_64
            && inc
            && diff >= 4
            && self.try_vectorize_fp_sum(iv, a, diff, body)
        {
            return true;
        }
        let end = self.new_label("forend");
        let peel_label = self.new_label("forpeel");
        let main_label = self.new_label("forbody_v");
        let cond_label = self.new_label("forcond_v");
        if let Some(init) = init {
            self.gen_stmt(init);
        }
        if diff <= 0 {
            self.b.jmp(&end);
        }
        if diff & 1 != 0 {
            self.b.jmp(&peel_label);
        }
        self.b.jmp(&cond_label);
        self.b.label(&peel_label);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.b.jmp(&cond_label);
        self.b.label(&main_label);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.b.label(&cond_label);
        self.eval_cond(cond);
        self.b.jump_if_nonzero(&main_label);
        self.b.label(&end);
        true
    }

    pub(super) fn arg_is_trivial(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::Char(_)
            | Expr::Sizeof { .. }
            | Expr::BuiltinConstP(_) => true,
            Expr::Ident(sym) => {
                let s = &self.parser.syms[*sym];
                let sty = self.parser.ty(s.ty);
                !s.tls && is_int_ty(sty) && !is_wide_type(sty)
            }
            Expr::Cast(to, inner) => {
                let to_ty = self.parser.ty(*to);
                is_int_ty(to_ty)
                    && !is_wide_type(to_ty)
                    && self.arg_is_trivial(self.parser.expr_ref(*inner))
            }
            Expr::Qual(_, inner) => self.arg_is_trivial(self.parser.expr_ref(*inner)),
            Expr::UnaryOp(UnOp::Plus, inner) => self.arg_is_trivial(self.parser.expr_ref(*inner)),
            _ => false,
        }
    }

    /// x86-64 direct-register call: all-int args (<= 6), call-free, no
    /// sret/materialized args. Args are evaluated into %rax and moved to
    /// their SysV register in an order that accumulator evaluation
    /// (which clobbers %rcx/%rdx) cannot disturb: rdi/rsi/r8/r9 first,
    /// then rdx, then rcx (whose argument must be trivial).
    pub(super) fn direct_call_ok(
        &self,
        direct: &Option<String>,
        sret: &Option<SymId>,
        args: &[Expr],
        targets: &[Type],
    ) -> bool {
        if self.target != Target::X86_64
            || self.opt_level == 0
            || direct.is_none()
            || sret.is_some()
            || args.len() > 6
        {
            return false;
        }
        for (i, a) in args.iter().enumerate() {
            let to = &targets[i];
            let from = self.parser.expr_type(a);
            if !is_int_ty(to) && !matches!(to, Type::Ptr(_)) {
                return false;
            }
            if is_wide_type(to) || self.is_f80(to) || is_wide_type(&from) || self.is_f80(&from) {
                return false;
            }
            if matches!(a, Expr::StmtExpr { .. })
                || expr_has_call(&self.parser.expr_arena, &self.parser.stmt_arena, a)
            {
                return false;
            }
        }
        args.len() <= 3 || self.arg_is_trivial(&args[3])
    }

    pub(super) fn eval_f128_temp(&mut self, e: &Expr, ty: &Type) -> usize {
        if self.is_f128(ty) {
            self.eval(e);
            self.cx_convert_from_acc(&Type::I64, &Type::I64)
        } else {
            self.eval(e);
            self.cast_f128(ty, &Type::F80);
            self.cx_convert_from_acc(&Type::I64, &Type::I64)
        }
    }

    pub(super) fn call_f128_helper(&mut self, name: &str, args: &[(usize, bool)], ret_u128: bool) {
        let mut arg_desc = Vec::new();
        for &(_, is_u128) in args {
            if is_u128 {
                arg_desc.push(Arg {
                    ty: Type::U128,
                    mem: false,
                    group: 1,
                });
                arg_desc.push(Arg {
                    ty: Type::U128,
                    mem: false,
                    group: 1,
                });
            } else {
                arg_desc.push(Arg {
                    ty: Type::I64,
                    mem: false,
                    group: 0,
                });
            }
        }
        let saved_sp = self.sp_off;
        self.align_stack_for_call();
        let res = self.b.call_pre(&arg_desc, self.sp_off, false, false);
        self.sp_off += res;
        let mut pushed = 0usize;
        for &(mark, is_u128) in args.iter().rev() {
            if is_u128 {
                self.cx_load_part(mark, 8, &Type::I64);
                self.b.push();
                self.sp_off += self.b.slot();
                pushed += self.b.slot();
                self.cx_load_part(mark, 0, &Type::I64);
                self.b.push();
                self.sp_off += self.b.slot();
                pushed += self.b.slot();
            } else {
                self.cx_load_part(mark, 0, &Type::I64);
                self.b.push();
                self.sp_off += self.b.slot();
                pushed += self.b.slot();
            }
        }
        let _ = pushed;
        self.b.call_direct(name, &arg_desc, false);
        let ret_ty = if ret_u128 { Type::U128 } else { Type::I64 };
        self.b.after_call(&ret_ty);
        self.sp_off = if ret_u128 {
            saved_sp + 2 * self.b.slot()
        } else {
            saved_sp
        };
    }

    pub(super) fn eval_f128_binop(
        &mut self,
        op: BinOp,
        l: &Expr,
        lty: &Type,
        r: &Expr,
        rty: &Type,
    ) {
        let ml = self.eval_f128_temp(l, lty);
        let mr = self.eval_f128_temp(r, rty);
        match op {
            BinOp::Add => self.call_f128_helper("__crc_f128_add", &[(ml, true), (mr, true)], true),
            BinOp::Sub => self.call_f128_helper("__crc_f128_sub", &[(ml, true), (mr, true)], true),
            BinOp::Mul => self.call_f128_helper("__crc_f128_mul", &[(ml, true), (mr, true)], true),
            BinOp::Div => self.call_f128_helper("__crc_f128_div", &[(ml, true), (mr, true)], true),
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le => {
                self.call_f128_helper("__crc_f128_cmp", &[(ml, true), (mr, true)], false);
                self.push();
                self.b.imm(0);
                self.pop_second();
                self.b.compare(op, false, &Type::I32);
            }
            BinOp::Gt => {
                self.call_f128_helper("__crc_f128_cmp", &[(ml, true), (mr, true)], false);
                self.push();
                self.b.imm(1);
                self.pop_second();
                self.b.compare(BinOp::Eq, false, &Type::I32);
            }
            BinOp::Ge => {
                self.call_f128_helper("__crc_f128_cmp", &[(ml, true), (mr, true)], false);
                let m = self.cx_new_temp(&Type::I64);
                self.cx_store_part(m, 0, &Type::I64);
                self.cx_load_part(m, 0, &Type::I64);
                self.push();
                self.b.imm(0);
                self.pop_second();
                self.b.compare(BinOp::Eq, false, &Type::I32);
                self.push();
                self.cx_load_part(m, 0, &Type::I64);
                self.push();
                self.b.imm(1);
                self.pop_second();
                self.b.compare(BinOp::Eq, false, &Type::I32);
                self.pop_second();
                self.b.binop(BinOp::BitOr, false, &Type::I32);
            }
            _ => {}
        }
    }

    pub(super) fn cast_f128(&mut self, from: &Type, to: &Type) {
        if self.is_f128(from) && self.is_f128(to) {
            return;
        }
        if self.is_f128(to) {
            if matches!(from, Type::F32) {
                self.b.cast(&Type::F32, &Type::F64);
            }
            let mark = self.cx_new_temp(&Type::I64);
            self.cx_store_part(mark, 0, &Type::I64);
            let helper = match from {
                Type::F32 | Type::F64 => "__crc_f128_from_f64",
                t if is_signed_ty(t) => "__crc_f128_from_i64",
                _ => "__crc_f128_from_u64",
            };
            self.call_f128_helper(helper, &[(mark, false)], true);
        } else {
            let mark = self.cx_convert_from_acc(&Type::I64, &Type::I64);
            let helper = match to {
                Type::F32 | Type::F64 => "__crc_f128_to_f64",
                t if is_signed_ty(t) => "__crc_f128_to_i64",
                _ => "__crc_f128_to_u64",
            };
            self.call_f128_helper(helper, &[(mark, true)], false);
            if matches!(to, Type::F32) {
                self.b.f32_round();
            } else if matches!(to, Type::Bool) {
                self.push();
                self.b.imm(0);
                self.pop_second();
                self.b.compare(BinOp::Ne, false, &Type::I64);
            } else if !matches!(to, Type::F64 | Type::I64 | Type::U64) {
                self.b.cast(&Type::I64, to);
            }
        }
    }
}
