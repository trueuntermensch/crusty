use super::*;

impl<'a> CodeGen<'a> {
    pub(super) fn gen_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.gen_stmt(s);
        }
    }

    /// Evaluate an expression whose value is discarded.
    pub(super) fn gen_expr_stmt(&mut self, e: &Expr) {
        // `x++;` as a statement only needs the update, not the old
        // value: fold it into a single memory operation.
        if let Expr::IncDec { inc, e: inner, .. } = e {
            let inner = self.parser.expr_ref(*inner);
            if let Expr::Ident(sym) = inner {
                let ty = self.parser.expr_type(inner);
                let step = self.pointed_size(&ty) as i64;
                let delta = if *inc { step } else { -step };
                if let Some(r) = self.reg_of.get(*sym).copied().flatten() {
                    self.b.reg_add_const(r, delta);
                    return;
                }
                if let Some(slot) = self.parser.syms[*sym].slot {
                    let scalar = !matches!(
                        ty,
                        Type::Array(..)
                            | Type::Struct { .. }
                            | Type::F32
                            | Type::F64
                            | Type::F80
                            | Type::Atomic(_)
                            | Type::Complex(_)
                            | Type::BitInt(..)
                    );
                    if scalar {
                        self.b.add_const_to(slot, delta);
                        return;
                    }
                }
            }
        }
        self.eval(e);
    }

    pub(super) fn gen_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Empty => {}
            Stmt::Loc { line, col } => {
                if self.debug_info && !self.parser.file_name.is_empty() {
                    self.b.emit(format!(".loc 1 {} {}", line, col));
                }
            }
            Stmt::InlineAsm(s) => {
                let non_empty = s.lines().any(|l| !l.trim().is_empty());
                if non_empty && self.target == Target::X86 {
                    self.b.emit(".att_syntax prefix".to_string());
                }
                for line in s.lines() {
                    if !line.is_empty() {
                        self.b.emit(line.to_string());
                    }
                }
                if non_empty && self.target == Target::X86 {
                    self.b.emit(".intel_syntax noprefix".to_string());
                }
            }
            Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                clobbers,
                labels,
            } => {
                self.gen_inline_asm_ext(template, outputs, inputs, clobbers, labels);
            }
            Stmt::Block(stmts) => {
                if self.debug_info && self.emit_dwarf_meta {
                    self.b.emit(".crusty_dbg_block_begin".into());
                }
                self.gen_stmts(stmts);
                if self.debug_info && self.emit_dwarf_meta {
                    self.b.emit(".crusty_dbg_block_end".into());
                }
            }
            Stmt::Seq(stmts) => self.gen_stmts(stmts),
            Stmt::VlaScope { sp_save, stmts } => {
                self.b.stack_addr();
                self.store_var(*sp_save, &Type::I64);
                self.vla_stack.push(*sp_save);
                self.gen_stmts(stmts);
                self.vla_stack.pop();
                self.load_var(*sp_save);
                self.b.stack_restore();
            }
            Stmt::Expr(e) => self.gen_expr_stmt(e),
            Stmt::Decl(vars) => {
                for v in vars {
                    if let Some(init) = &v.init {
                        let is_agg_init = matches!(init, Expr::InitList(_))
                            || (matches!(init, Expr::Str(_) | Expr::WStr(..))
                                && matches!(self.parser.sym_ty(v.sym), Type::Array(..)));
                        if is_agg_init {
                            self.emit_local_init(v.sym, init);
                        } else {
                            let ity = self.parser.expr_type(init);
                            let target_agg =
                                matches!(self.parser.sym_ty(v.sym), Type::Struct { .. });
                            if target_agg {
                                if let Some(slot) = self.parser.syms[v.sym].slot {
                                    self.eval_lvalue(init);
                                    self.push();
                                    self.b.local_addr(slot);
                                    self.pop_second();
                                    self.b.copy_ind(&ity);
                                }
                            } else if matches!(self.parser.sym_ty(v.sym), Type::Complex(_))
                                || is_wide_type(self.parser.sym_ty(v.sym))
                            {
                                let tty = self.parser.sym_ty(v.sym).clone();
                                let sp_before_init = self.sp_off;
                                if is_wide_type(&tty) {
                                    self.eval_wide_typed_m(init, &tty);
                                } else {
                                    self.eval_cx_typed(init, &tty);
                                }
                                self.push();
                                if let Some(slot) = self.parser.syms[v.sym].slot {
                                    self.b.local_addr(slot);
                                    self.pop_second();
                                    self.b.copy_ind(&tty);
                                } else {
                                    self.drop_slots(1);
                                }
                                let leaked = self.sp_off - sp_before_init;
                                if leaked > 0 {
                                    self.drop_slots(leaked / self.b.slot());
                                }
                            } else {
                                self.eval(init);
                                self.store_var(v.sym, &ity);
                            }
                        }
                    }
                }
            }
            Stmt::If { cond, then, els } => {
                // Constant conditions (e.g. `if (HAVE_THREADS && ...)`) are
                // folded so the dead branch emits no symbol references.
                if let Some(v) = self.parser.const_truthy(cond).map(|t| t as i64) {
                    // Never drop a branch containing labelled statements:
                    // `if (0) { fail: ... }` is a common "goto target" idiom.
                    if stmt_has_label(
                        &self.parser.expr_arena,
                        &self.parser.stmt_arena,
                        self.parser.stmt_ref(*then),
                    ) || els.is_some_and(|e| {
                        stmt_has_label(
                            &self.parser.expr_arena,
                            &self.parser.stmt_arena,
                            self.parser.stmt_ref(e),
                        )
                    }) {
                        // fall through to normal codegen
                    } else {
                        if v != 0 {
                            self.gen_stmt(self.parser.stmt_ref(*then));
                        } else if let Some(e) = els {
                            self.gen_stmt(self.parser.stmt_ref(*e));
                        }
                        return;
                    }
                }
                let else_label = self.new_label("else");
                let end_label = self.new_label("endif");
                self.eval_cond(cond);
                self.b.jump_if_zero(&else_label);
                self.gen_stmt(self.parser.stmt_ref(*then));
                if els.is_some() {
                    self.b.jmp(&end_label);
                }
                self.b.label(&else_label);
                if let Some(e) = els {
                    self.gen_stmt(self.parser.stmt_ref(*e));
                }
                self.b.label(&end_label);
            }
            Stmt::While { cond, body } => {
                // Rotated loop: condition tested at the bottom, one
                // conditional branch per iteration.
                let start = self.new_label("whilebody");
                let cond_label = self.new_label("whilecond");
                let end = self.new_label("whileend");
                self.b.jmp(&cond_label);
                self.b.label(&start);
                self.break_stack.push((end.clone(), self.vla_stack.len()));
                self.cont_stack
                    .push((cond_label.clone(), self.sw_depth, self.vla_stack.len()));
                self.gen_stmt(self.parser.stmt_ref(*body));
                self.break_stack.pop();
                self.cont_stack.pop();
                self.b.label(&cond_label);
                self.eval_cond(cond);
                self.b.jump_if_nonzero(&start);
                self.b.label(&end);
            }
            Stmt::DoWhile { body, cond } => {
                let start = self.new_label("dobody");
                let cond_label = self.new_label("docond");
                let end = self.new_label("dowhend");
                self.b.label(&start);
                self.break_stack.push((end.clone(), self.vla_stack.len()));
                self.cont_stack
                    .push((cond_label.clone(), self.sw_depth, self.vla_stack.len()));
                self.gen_stmt(self.parser.stmt_ref(*body));
                self.break_stack.pop();
                self.cont_stack.pop();
                self.b.label(&cond_label);
                self.eval_cond(cond);
                self.b.jump_if_nonzero(&start);
                self.b.label(&end);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                let init_ref = init.map(|id| self.parser.stmt_ref(id));
                let body_ref = self.parser.stmt_ref(*body);
                let unrolled = self.opt_level >= 2
                    && self.opt_level < 4
                    && self.try_unroll_for(init_ref, cond, step, body_ref);
                if !unrolled {
                    if let Some(init) = init {
                        self.gen_stmt(self.parser.stmt_ref(*init));
                    }
                    let end = self.new_label("forend");
                    let step_label = self.new_label("forstep");
                    if let Some(cond) = cond {
                        // Rotated loop: condition tested at the bottom.
                        let body_label = self.new_label("forbody");
                        let cond_label = self.new_label("forcond");
                        self.b.jmp(&cond_label);
                        self.b.label(&body_label);
                        self.break_stack.push((end.clone(), self.vla_stack.len()));
                        self.cont_stack.push((
                            step_label.clone(),
                            self.sw_depth,
                            self.vla_stack.len(),
                        ));
                        self.gen_stmt(body_ref);
                        self.break_stack.pop();
                        self.cont_stack.pop();
                        self.b.label(&step_label);
                        if let Some(step) = step {
                            self.gen_expr_stmt(step);
                        }
                        self.b.label(&cond_label);
                        self.eval_cond(cond);
                        self.b.jump_if_nonzero(&body_label);
                        self.b.label(&end);
                    } else {
                        self.b.label(&step_label);
                        self.break_stack.push((end.clone(), self.vla_stack.len()));
                        self.cont_stack.push((
                            step_label.clone(),
                            self.sw_depth,
                            self.vla_stack.len(),
                        ));
                        self.gen_stmt(body_ref);
                        self.break_stack.pop();
                        self.cont_stack.pop();
                        if let Some(step) = step {
                            self.gen_expr_stmt(step);
                        }
                        self.b.jmp(&step_label);
                        self.b.label(&end);
                    }
                }
            }
            Stmt::Switch { tag, cases } => {
                self.eval(tag);
                // two copies keep the stack aligned during dispatch
                self.push();
                self.push();
                let ty = self.parser.expr_type(tag);
                let end_label = self.new_label("swend");
                let no_match_label = self.new_label("swnone");
                self.break_stack
                    .push((end_label.clone(), self.vla_stack.len()));
                let mut labels: Vec<String> = Vec::with_capacity(cases.len());
                let mut disp_labels: Vec<String> = Vec::with_capacity(cases.len());
                for _ in cases.iter() {
                    labels.push(self.new_label("case"));
                    disp_labels.push(self.new_label("swdisp"));
                }
                for (case, dlabel) in cases.iter().zip(disp_labels.iter()) {
                    for e in &case.exprs {
                        self.b.peek();
                        self.push();
                        self.eval(e);
                        self.pop_second();
                        self.b.compare(BinOp::Eq, false, &ty);
                        self.b.jump_if_nonzero(dlabel);
                    }
                }
                match cases
                    .iter()
                    .zip(disp_labels.iter())
                    .find(|(c, _)| c.is_default)
                {
                    Some((_, dlabel)) => self.b.jmp(dlabel),
                    None => self.b.jmp(&no_match_label),
                }
                // Drop switch tag slots before entering any case body so
                // break/continue/goto/return inside cases never leak stack slots.
                self.sp_off -= 2 * self.b.slot();
                self.b.label(&no_match_label);
                self.b.drop_slots(2);
                self.b.jmp(&end_label);
                for (dlabel, label) in disp_labels.iter().zip(labels.iter()) {
                    self.b.label(dlabel);
                    self.b.drop_slots(2);
                    self.b.jmp(label);
                }
                for (case, label) in cases.iter().zip(labels.iter()) {
                    self.b.label(label);
                    self.gen_stmt(&case.body);
                    // No implicit break: C falls through to the next case.
                }
                self.b.label(&end_label);
                self.break_stack.pop();
            }
            Stmt::Return(e) => {
                if self.sw_depth > 0 {
                    let d = self.sw_depth;
                    self.b.drop_slots(d);
                }
                // Struct returns larger than 8 bytes copy into the sret buffer.
                if self.struct_return_mem(&self.cur_ret.clone()) {
                    let slot = self.cur_sret.unwrap_or(0);
                    match e {
                        Some(e) => self.eval_lvalue(e),
                        None => self.b.imm(0),
                    }
                    self.push();
                    self.b.local_load(slot);
                    self.pop_second();
                    self.b.copy_ind(&self.cur_ret.clone());
                    self.b
                        .ret(&Type::Ptr(std::rc::Rc::new(self.cur_ret.clone())));
                } else {
                    let ret_ty = self.cur_ret.clone();
                    if self.is_f80(&ret_ty) {
                        match e {
                            Some(e) => self.eval_f80(e),
                            None => {
                                self.b.imm(0);
                                self.b.f80_from_int();
                            }
                        }
                        self.b.f80_return();
                    } else if matches!(ret_ty, Type::Struct { .. }) {
                        // Register-returned struct: acc = its address,
                        // backend ret() loads the lanes into registers.
                        match e {
                            Some(e) => self.eval_lvalue(e),
                            None => self.b.imm(0),
                        }
                    } else {
                        if let Some(e) = e {
                            if self.try_tail_call(e, &ret_ty) {
                                return;
                            }
                            self.eval(e);
                            let from = self.parser.expr_type(e);
                            let to = self.cur_ret.clone();
                            if matches!(to, Type::BitInt(..))
                                || self.is_f80(&from)
                                || (from != to && (is_double_ty(&to) || is_double_ty(&from)))
                            {
                                self.cast_conv(&from, &to);
                            }
                        } else {
                            self.b.imm(0);
                        }
                    }
                    self.emit_canary_check(!matches!(ret_ty, Type::Void));
                    self.b.ret(&ret_ty);
                }
            }
            Stmt::Vla {
                sym,
                size,
                elem_size,
            } => {
                self.eval(size);
                if *elem_size != 1 {
                    self.b.push();
                    self.b.imm(*elem_size as i64);
                    self.b.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                }
                self.b.alloca();
                let from = Type::I64;
                self.store_var(*sym, &from);
            }
            Stmt::Goto { label } => {
                self.b.jmp(&self.lgt_name(label));
            }
            Stmt::GotoExpr(e) => {
                self.eval(e);
                self.b.jmp_acc();
            }
            Stmt::CaseLabel(_) => {}
            Stmt::Label { name, body } => {
                self.b.label(&self.lgt_name(name));
                self.gen_stmt(self.parser.stmt_ref(*body));
            }
            Stmt::Break => {
                if let Some((l, vd)) = self.break_stack.last().cloned() {
                    if let Some(&sp_save) = self.vla_stack.get(vd) {
                        self.load_var(sp_save);
                        self.b.stack_restore();
                    }
                    self.b.jmp(&l);
                }
            }
            Stmt::Continue => {
                if let Some((l, d, vd)) = self.cont_stack.last().cloned() {
                    if let Some(&sp_save) = self.vla_stack.get(vd) {
                        self.load_var(sp_save);
                        self.b.stack_restore();
                    }
                    let extra = self.sw_depth.saturating_sub(d);
                    if extra > 0 {
                        self.b.drop_slots(extra);
                    }
                    self.b.jmp(&l);
                }
            }
        }
    }
}
