//! Direct x86-64 machine-assembly emitter from CFG IR (`crate::ir`).
//! Allocates scalar locals and virtual registers directly into hardware
//! registers, fuses comparisons into branches, and emits immediate operands
//! without pushing/popping intermediate values on the hardware stack.

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrInst, IrOp, IrTerm, IrTy, VReg};
use std::collections::{HashMap, HashSet};

const ARG_REGS_64: [&str; 6] = ["%rdi", "%rsi", "%rdx", "%rcx", "%r8", "%r9"];
const ARG_REGS_32: [&str; 6] = ["%edi", "%esi", "%edx", "%ecx", "%r8d", "%r9d"];
const CALLEE_64: [&str; 5] = ["%rbx", "%r12", "%r13", "%r14", "%r15"];
const CALLEE_32: [&str; 5] = ["%ebx", "%r12d", "%r13d", "%r14d", "%r15d"];
const SCRATCH_LEAF_64: [&str; 4] = ["%r8", "%r9", "%r10", "%r11"];
const SCRATCH_LEAF_32: [&str; 4] = ["%r8d", "%r9d", "%r10d", "%r11d"];

#[derive(Debug, Clone, Copy)]
enum Loc {
    Reg64(usize), // index into phys_regs
    Spill(i32),   // negative offset from %rbp
}

#[derive(Debug, Clone)]
enum VLoc {
    Const(i64),
    StrLabel(String),
    LocalAlias(SymId),
    Home(Loc),
}

struct PhysPool {
    names64: Vec<&'static str>,
    names32: Vec<&'static str>,
    callee_count: usize,
}

impl PhysPool {
    fn new(has_calls: bool) -> Self {
        if !has_calls {
            // Prefer caller-saved scratch regs first for leaf functions so
            // short functions need ZERO push/pop instructions.
            let mut names64: Vec<&'static str> = SCRATCH_LEAF_64.to_vec();
            let mut names32: Vec<&'static str> = SCRATCH_LEAF_32.to_vec();
            names64.extend_from_slice(&CALLEE_64);
            names32.extend_from_slice(&CALLEE_32);
            Self {
                names64,
                names32,
                callee_count: 0, // handled via index check below
            }
        } else {
            Self {
                names64: CALLEE_64.to_vec(),
                names32: CALLEE_32.to_vec(),
                callee_count: CALLEE_64.len(),
            }
        }
    }

    fn name(&self, idx: usize, is64: bool) -> &'static str {
        if is64 {
            self.names64[idx]
        } else {
            self.names32[idx]
        }
    }

    fn is_callee(&self, idx: usize) -> bool {
        if self.callee_count == 0 {
            // Leaf pool: first 4 are scratch (%r8..%r11), rest are callee-saved.
            idx >= SCRATCH_LEAF_64.len()
        } else {
            idx < self.callee_count
        }
    }
}

fn fits_i32(v: i64) -> bool {
    v >= i32::MIN as i64 && v <= i32::MAX as i64
}

fn cmp_jcc(op: BinOp, signed: bool, invert: bool) -> &'static str {
    let op = if invert {
        match op {
            BinOp::Eq => BinOp::Ne,
            BinOp::Ne => BinOp::Eq,
            BinOp::Lt => BinOp::Ge,
            BinOp::Le => BinOp::Gt,
            BinOp::Gt => BinOp::Le,
            BinOp::Ge => BinOp::Lt,
            other => other,
        }
    } else {
        op
    };
    match (op, signed) {
        (BinOp::Eq, _) => "je",
        (BinOp::Ne, _) => "jne",
        (BinOp::Lt, true) => "jl",
        (BinOp::Le, true) => "jle",
        (BinOp::Gt, true) => "jg",
        (BinOp::Ge, true) => "jge",
        (BinOp::Lt, false) => "jb",
        (BinOp::Le, false) => "jbe",
        (BinOp::Gt, false) => "ja",
        (BinOp::Ge, false) => "jae",
        _ => "jne",
    }
}

fn cmp_setcc(op: BinOp, signed: bool) -> &'static str {
    match (op, signed) {
        (BinOp::Eq, _) => "sete",
        (BinOp::Ne, _) => "setne",
        (BinOp::Lt, true) => "setl",
        (BinOp::Le, true) => "setle",
        (BinOp::Gt, true) => "setg",
        (BinOp::Ge, true) => "setge",
        (BinOp::Lt, false) => "setb",
        (BinOp::Le, false) => "setbe",
        (BinOp::Gt, false) => "seta",
        (BinOp::Ge, false) => "setae",
        _ => "setne",
    }
}

fn is_cmp_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}

fn lbl(func_name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", func_name, id)
}

pub fn emit_x86_64(
    f: &IrFunc,
    _pic: bool,
    no_sse: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    let pool = PhysPool::new(f.has_calls || f.params.len() > 4);

    // 1. Collect global constant & string definitions (vregs are single-def).
    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];
    let mut sym_uses: HashMap<SymId, usize> = HashMap::new();

    for blk in &f.blocks {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Phi(_) => {}
                IrOp::Const(c) => {
                    if let Some(d) = inst.dst {
                        const_vals.insert(d, *c);
                    }
                }
                IrOp::Str(bytes) => {
                    if let Some(d) = inst.dst {
                        let l = gen_str(bytes);
                        str_labels.insert(d, l);
                    }
                }
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) => {
                    use_count[*s] += 1;
                }
                IrOp::LoadLocal(sym) => {
                    *sym_uses.entry(*sym).or_insert(0) += 1;
                }
                IrOp::StoreLocal(sym, v) => {
                    *sym_uses.entry(*sym).or_insert(0) += 1;
                    use_count[*v] += 1;
                }
                IrOp::Select(c, t, e) => {
                    use_count[*c] += 1;
                    use_count[*t] += 1;
                    use_count[*e] += 1;
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(_, p) => {
                    use_count[*p] += 1;
                }
                IrOp::StorePtr(_, p, v) => {
                    use_count[*p] += 1;
                    use_count[*v] += 1;
                }
                IrOp::BinOp(_, a, b) => {
                    use_count[*a] += 1;
                    use_count[*b] += 1;
                }
                IrOp::Call { args, .. } => {
                    for &a in args {
                        use_count[a] += 1;
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => {
                use_count[c] += 1;
            }
            _ => {}
        }
    }

    // 2. Identify fused compare-for-branch and aliasable LoadLocals.
    let mut fused_cmp_for_term: HashMap<VReg, (BinOp, VReg, VReg, IrTy)> = HashMap::new();
    let mut aliased_loads: HashSet<VReg> = HashSet::new();
    let mut fused_store_binops: HashSet<VReg> = HashSet::new();
    let mut def_block: HashMap<VReg, usize> = HashMap::new();

    for (bi, blk) in f.blocks.iter().enumerate() {
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                def_block.insert(d, bi);
            }
        }
    }

    for (bi, blk) in f.blocks.iter().enumerate() {
        // Track LoadLocals that are used only in this block before any StoreLocal of the same sym.
        let mut live_loads: HashMap<VReg, SymId> = HashMap::new();
        let mut dirty_loads: HashSet<VReg> = HashSet::new();
        for (ii, inst) in blk.insts.iter().enumerate() {
            match &inst.op {
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        live_loads.insert(d, *sym);
                    }
                }
                IrOp::StoreLocal(sym, _) => {
                    // Any load of `sym` still used AFTER this store cannot alias.
                    for (&lv, &lsym) in &live_loads {
                        if lsym == *sym {
                            // Check if `lv` is used after this instruction in this block or any other.
                            if is_used_after_in_block(blk, ii + 1, lv)
                                || is_used_in_other_block(f, bi, lv)
                            {
                                dirty_loads.insert(lv);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for &lv in live_loads.keys() {
            if !dirty_loads.contains(&lv) && !is_used_in_other_block(f, bi, lv) {
                aliased_loads.insert(lv);
            }
        }

        // Fuse single-use compare feeding Branch terminator.
        if let IrTerm::Branch(c, _, _) = blk.term {
            if use_count[c] == 1 {
                if let Some(inst) = blk.insts.iter().rev().find(|i| i.dst == Some(c)) {
                    if let IrOp::BinOp(op, a, b) = inst.op {
                        if is_cmp_op(op) {
                            let cmp_ty = IrTy::common(f.vreg_tys[a], f.vreg_tys[b]);
                            if !cmp_ty.is_float() {
                                fused_cmp_for_term.insert(c, (op, a, b, cmp_ty));
                            }
                        }
                    }
                }
            }
        }

        // Fuse single-use BinOp feeding immediate StoreLocal(sym, dst) where lhs is local `sym`.
        for w in blk.insts.windows(2) {
            if let (
                IrInst {
                    dst: Some(d),
                    op: IrOp::BinOp(op, a, _b),
                    ..
                },
                IrInst {
                    op: IrOp::StoreLocal(sym, sv),
                    ..
                },
            ) = (&w[0], &w[1])
            {
                if *sv == *d
                    && use_count[*d] == 1
                    && matches!(
                        op,
                        BinOp::Add | BinOp::Sub | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor
                    )
                {
                    if let Some(&lsym) = live_loads.get(a) {
                        if lsym == *sym && aliased_loads.contains(a) {
                            fused_store_binops.insert(*d);
                        }
                    }
                }
            }
        }
    }

    // 3. Allocate homes for locals (sorted by use count descending).
    let mut locals_sorted = f.locals.clone();
    locals_sorted.sort_by(|a, b| {
        let ua = sym_uses.get(a).copied().unwrap_or(0);
        let ub = sym_uses.get(b).copied().unwrap_or(0);
        ub.cmp(&ua)
    });

    let mut next_reg = 0usize;
    let mut next_spill = 8i32;
    let mut used_callee: Vec<usize> = Vec::new();
    let mut local_homes: HashMap<SymId, Loc> = HashMap::new();

    for sym in locals_sorted {
        let loc = if next_reg < pool.names64.len() {
            let r = next_reg;
            next_reg += 1;
            if pool.is_callee(r) {
                used_callee.push(r);
            }
            Loc::Reg64(r)
        } else {
            let off = next_spill;
            next_spill += 8;
            Loc::Spill(off)
        };
        local_homes.insert(sym, loc);
    }

    // 4. Linear-scan register allocation for materialized vregs.
    let mut vlocs: Vec<VLoc> = vec![VLoc::Const(0); f.vreg_tys.len()];
    let vreg_pool_start = next_reg;
    let mut mat_vregs: Vec<VReg> = Vec::new();

    for v in 0..f.vreg_tys.len() {
        if let Some(&c) = const_vals.get(&v) {
            vlocs[v] = VLoc::Const(c);
        } else if let Some(l) = str_labels.get(&v) {
            vlocs[v] = VLoc::StrLabel(l.clone());
        } else if aliased_loads.contains(&v) {
            // Find which local it loads.
            let mut found = None;
            for blk in &f.blocks {
                for inst in &blk.insts {
                    if inst.dst == Some(v) {
                        if let IrOp::LoadLocal(sym) = inst.op {
                            found = Some(sym);
                        }
                    }
                }
            }
            if let Some(sym) = found {
                vlocs[v] = VLoc::LocalAlias(sym);
            }
        } else if fused_cmp_for_term.contains_key(&v) || fused_store_binops.contains(&v) {
            // Will be fused directly into terminator or store.
        } else if use_count[v] > 0 {
            mat_vregs.push(v);
        }
    }

    // Compute (first_def, last_use) intervals across flattened block order.
    let intervals = compute_vreg_intervals(f, &mat_vregs);
    let mut active: Vec<(usize, Loc)> = Vec::new(); // (last_pos, loc)
    let mut free_spills: Vec<i32> = Vec::new();

    for (v, first, last) in intervals {
        let mut still_active = Vec::with_capacity(active.len());
        for (end, loc) in active {
            if end < first {
                if let Loc::Spill(off) = loc {
                    free_spills.push(off);
                }
            } else {
                still_active.push((end, loc));
            }
        }
        active = still_active;

        let chosen_reg = (vreg_pool_start..pool.names64.len()).find(|&r| {
            !active
                .iter()
                .any(|&(_, al)| matches!(al, Loc::Reg64(ar) if ar == r))
        });
        let loc = if let Some(r) = chosen_reg {
            if pool.is_callee(r) {
                used_callee.push(r);
            }
            Loc::Reg64(r)
        } else if let Some(off) = free_spills.pop() {
            Loc::Spill(off)
        } else {
            let off = next_spill;
            next_spill += 8;
            Loc::Spill(off)
        };
        active.push((last, loc));
        vlocs[v] = VLoc::Home(loc);
    }

    let mut alloca_offs: HashMap<VReg, i32> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let (Some(d), IrOp::Alloca(sz)) = (inst.dst, &inst.op) {
                let aligned = ((*sz as i32) + 15) & !15;
                let bytes = aligned.max(16);
                let off = next_spill + bytes - 8;
                next_spill += bytes;
                alloca_offs.insert(d, off);
            }
        }
    }

    used_callee.sort_unstable();
    used_callee.dedup();

    // Saved callee-saved registers sit directly below %rbp at
    // -8(%rbp) .. -(used_callee.len() * 8)(%rbp), so shift all spill
    // slots below them to avoid clobbering saved registers.
    let callee_bytes = used_callee.len() * 8;
    if callee_bytes > 0 {
        let shift = callee_bytes as i32;
        for loc in local_homes.values_mut() {
            if let Loc::Spill(off) = loc {
                *off += shift;
            }
        }
        for vloc in vlocs.iter_mut() {
            if let VLoc::Home(Loc::Spill(off)) = vloc {
                *off += shift;
            }
        }
        for off in alloca_offs.values_mut() {
            *off += shift;
        }
    }

    // 5. Compute aligned stack frame size.
    let raw_spill = (next_spill - 8).max(0) as usize;
    let use_rbp = f.has_calls || raw_spill > 0;
    let total = raw_spill + callee_bytes + if use_rbp { 0 } else { 8 };
    let pad = if f.has_calls || raw_spill > 0 {
        if !total.is_multiple_of(16) {
            16 - (total % 16)
        } else {
            0
        }
    } else {
        0
    };
    let spill_frame = raw_spill + pad;

    // 5b. Detect shrink-wrap opportunity for entry block:
    // If block 0 is a pure param/const comparison branching directly to a
    // leaf return block (`fast_b`), emit the fast path BEFORE the prologue
    // using incoming ABI registers directly!
    let shrink_wrap = detect_shrink_wrap(f, &const_vals, &fused_cmp_for_term, &aliased_loads);

    // 5c. Binary additive self-recursion elimination (e.g. fib(n-1) + fib(n-2)):
    // Convert the recursive sum into an accumulator loop over the smaller step
    // while recursing on the larger step with an inlined base-case check.
    if let Some(sw) = &shrink_wrap {
        if let Some(tre_asm) = try_emit_binary_add_tre(f, sw, &const_vals, &aliased_loads) {
            return tre_asm;
        }
    }

    // 6. Emit prologue.
    let mut out: Vec<String> = Vec::with_capacity(64);
    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));

    let mut skip_blocks: HashSet<usize> = HashSet::new();
    // 5d. Detect SSE2-vectorizable int64 xor-shift reduction loop:
    //   for (long i = lo; i < hi; i++) acc += i ^ (i >> K);
    let vec_xor_shift = if no_sse {
        None
    } else {
        detect_vec_xor_shift_loop(f, &const_vals, &aliased_loads)
    };
    if let Some(ref vl) = vec_xor_shift {
        skip_blocks.insert(vl.body_id);
        skip_blocks.insert(vl.step_id);
    }
    // 5e. Detect SSE2-vectorizable int32 array sum reduction loop:
    //   for (int i = lo; i < n; i++) acc += a[i];
    let vec_i32_sum = if no_sse || vec_xor_shift.is_some() {
        None
    } else {
        detect_vec_i32_sum_loop(f, &const_vals)
    };
    if let Some(ref vl) = vec_i32_sum {
        skip_blocks.insert(vl.body_id);
        skip_blocks.insert(vl.step_id);
    }
    if let Some(sw) = &shrink_wrap {
        let slow_lbl = format!(".Lir_{}_slow", f.name);
        let lhs_reg = if sw.cmp_ty.is_64() {
            ARG_REGS_64[sw.lhs_param_idx]
        } else {
            ARG_REGS_32[sw.lhs_param_idx]
        };
        if fits_i32(sw.rhs_const) {
            out.push(format!(
                "{} ${}, {}",
                if sw.cmp_ty.is_64() { "cmpq" } else { "cmpl" },
                sw.rhs_const,
                lhs_reg
            ));
        } else {
            out.push(format!("movabsq ${}, %rax", sw.rhs_const));
            out.push(format!(
                "{} {}, {}",
                if sw.cmp_ty.is_64() { "cmpq" } else { "cmpl" },
                if sw.cmp_ty.is_64() { "%rax" } else { "%eax" },
                lhs_reg
            ));
        }
        // Jump to slow path if fast-path condition is FALSE.
        out.push(format!(
            "{} {}",
            cmp_jcc(sw.op, sw.cmp_ty.is_signed(), sw.fast_on_true),
            slow_lbl
        ));
        match sw.fast_ret {
            SwRet::Param(pi) => {
                let r64 = f.ret_ty.is_some_and(|t| t.is_64());
                let src = if r64 {
                    ARG_REGS_64[pi]
                } else {
                    ARG_REGS_32[pi]
                };
                out.push(format!(
                    "{} {}, {}",
                    if r64 { "movq" } else { "movl" },
                    src,
                    if r64 { "%rax" } else { "%eax" }
                ));
            }
            SwRet::Const(c) => {
                let r64 = f.ret_ty.is_some_and(|t| t.is_64());
                if c == 0 {
                    out.push("xorl %eax, %eax".into());
                } else if r64 && !fits_i32(c) {
                    out.push(format!("movabsq ${}, %rax", c));
                } else {
                    out.push(format!(
                        "{} ${}, {}",
                        if r64 { "movq" } else { "movl" },
                        c,
                        if r64 { "%rax" } else { "%eax" }
                    ));
                }
            }
        }
        out.push("ret".into());
        out.push(format!("{}:", slow_lbl));
        skip_blocks.insert(0);
        skip_blocks.insert(sw.fast_block_id);
    }

    if use_rbp {
        out.push("pushq %rbp".into());
        out.push("movq %rsp, %rbp".into());
    }
    for &r in &used_callee {
        out.push(format!("pushq {}", pool.name(r, true)));
    }
    if spill_frame > 0 {
        out.push(format!("subq ${}, %rsp", spill_frame));
    }

    // Move incoming params into their local homes.
    let mut int_pi = 0usize;
    let mut flt_pi = 0usize;
    for &sym in f.params.iter() {
        let ty = f.sym_tys.get(&sym).copied().unwrap_or(IrTy::I32);
        let is64 = ty.is_64();
        let dst_loc = local_homes[&sym];
        if ty.is_float() {
            let xmm = format!("%xmm{}", flt_pi);
            flt_pi += 1;
            match dst_loc {
                Loc::Reg64(r) => {
                    let mv = if ty == IrTy::F64 { "movq" } else { "movd" };
                    out.push(format!("{} {}, {}", mv, xmm, pool.name(r, is64)));
                }
                Loc::Spill(off) => {
                    let mv = if ty == IrTy::F64 { "movsd" } else { "movss" };
                    out.push(format!("{} {}, -{}(%rbp)", mv, xmm, off));
                }
            }
            continue;
        }
        let src = if is64 {
            ARG_REGS_64[int_pi]
        } else {
            ARG_REGS_32[int_pi]
        };
        int_pi += 1;
        match dst_loc {
            Loc::Reg64(r) => {
                let dst = pool.name(r, is64);
                if dst != src {
                    out.push(format!(
                        "{} {}, {}",
                        if is64 { "movq" } else { "movl" },
                        src,
                        dst
                    ));
                }
            }
            Loc::Spill(off) => {
                out.push(format!(
                    "{} {}, -{}(%rbp)",
                    if is64 { "movq" } else { "movl" },
                    src,
                    off
                ));
            }
        }
    }

    let emit_epilogue = |out: &mut Vec<String>| {
        if spill_frame > 0 {
            out.push(format!("addq ${}, %rsp", spill_frame));
        }
        for &r in used_callee.iter().rev() {
            out.push(format!("popq {}", pool.name(r, true)));
        }
        if use_rbp {
            out.push("popq %rbp".into());
        }
        out.push("ret".into());
    };

    // Helpers for loading/storing operands.
    let load_val =
        |out: &mut Vec<String>, v: VReg, dst_reg64: &str, dst_reg32: &str, is64: bool| {
            let dst = if is64 { dst_reg64 } else { dst_reg32 };
            match &vlocs[v] {
                VLoc::Const(c) => {
                    if *c == 0 {
                        out.push(format!("xorl {}, {}", dst_reg32, dst_reg32));
                    } else if is64 && !fits_i32(*c) {
                        out.push(format!("movabsq ${}, {}", c, dst_reg64));
                    } else {
                        out.push(format!(
                            "{} ${}, {}",
                            if is64 { "movq" } else { "movl" },
                            c,
                            dst
                        ));
                    }
                }
                VLoc::StrLabel(l) => {
                    out.push(format!("leaq {}(%rip), {}", l, dst_reg64));
                }
                VLoc::LocalAlias(sym) => match local_homes[sym] {
                    Loc::Reg64(r) => {
                        let src = pool.name(r, is64);
                        if src != dst {
                            out.push(format!(
                                "{} {}, {}",
                                if is64 { "movq" } else { "movl" },
                                src,
                                dst
                            ));
                        }
                    }
                    Loc::Spill(off) => {
                        out.push(format!(
                            "{} -{}(%rbp), {}",
                            if is64 { "movq" } else { "movl" },
                            off,
                            dst
                        ));
                    }
                },
                VLoc::Home(Loc::Reg64(r)) => {
                    let src = pool.name(*r, is64);
                    if src != dst {
                        out.push(format!(
                            "{} {}, {}",
                            if is64 { "movq" } else { "movl" },
                            src,
                            dst
                        ));
                    }
                }
                VLoc::Home(Loc::Spill(off)) => {
                    out.push(format!(
                        "{} -{}(%rbp), {}",
                        if is64 { "movq" } else { "movl" },
                        off,
                        dst
                    ));
                }
            }
        };

    let store_loc = |out: &mut Vec<String>, loc: Loc, src64: &str, src32: &str, is64: bool| {
        let src = if is64 { src64 } else { src32 };
        match loc {
            Loc::Reg64(r) => {
                let dst = pool.name(r, is64);
                if dst != src {
                    out.push(format!(
                        "{} {}, {}",
                        if is64 { "movq" } else { "movl" },
                        src,
                        dst
                    ));
                }
            }
            Loc::Spill(off) => {
                out.push(format!(
                    "{} {}, -{}(%rbp)",
                    if is64 { "movq" } else { "movl" },
                    src,
                    off
                ));
            }
        }
    };

    // 7. Emit basic blocks.
    for (bi, blk) in f.blocks.iter().enumerate() {
        if skip_blocks.contains(&blk.id) {
            continue;
        }
        if let Some(ref vl) = vec_xor_shift {
            if blk.id == vl.hdr_id {
                emit_vec_xor_shift_loop(&mut out, &f.name, vl, &local_homes, &pool);
                continue;
            }
        }
        if let Some(ref vl) = vec_i32_sum {
            if blk.id == vl.hdr_id {
                emit_vec_i32_sum_loop(&mut out, &f.name, vl, &local_homes, &pool);
                continue;
            }
        }
        if bi > 0 {
            out.push(format!("{}:", lbl(&f.name, blk.id)));
        }
        let mut ii = 0usize;
        let mut skip_term = false;
        while ii < blk.insts.len() {
            let inst = &blk.insts[ii];
            let is64 = inst.ty.is_64();

            // Check fused BinOp + StoreLocal.
            if let Some(d) = inst.dst {
                if fused_store_binops.contains(&d) && ii + 1 < blk.insts.len() {
                    if let (IrOp::BinOp(op, _a, b), IrOp::StoreLocal(sym, _)) =
                        (&inst.op, &blk.insts[ii + 1].op)
                    {
                        let l_loc = local_homes[sym];
                        let mn = match (op, is64) {
                            (BinOp::Add, true) => "addq",
                            (BinOp::Add, false) => "addl",
                            (BinOp::Sub, true) => "subq",
                            (BinOp::Sub, false) => "subl",
                            (BinOp::BitAnd, true) => "andq",
                            (BinOp::BitAnd, false) => "andl",
                            (BinOp::BitOr, true) => "orq",
                            (BinOp::BitOr, false) => "orl",
                            (BinOp::BitXor, true) => "xorq",
                            (BinOp::BitXor, false) => "xorl",
                            _ => unreachable!(),
                        };
                        match (&vlocs[*b], l_loc) {
                            (VLoc::Const(c), Loc::Reg64(r)) if fits_i32(*c) => {
                                out.push(format!("{} ${}, {}", mn, c, pool.name(r, is64)));
                            }
                            (VLoc::LocalAlias(bsym), Loc::Reg64(r))
                                if matches!(local_homes[bsym], Loc::Reg64(_)) =>
                            {
                                let Loc::Reg64(br) = local_homes[bsym] else {
                                    unreachable!()
                                };
                                out.push(format!(
                                    "{} {}, {}",
                                    mn,
                                    pool.name(br, is64),
                                    pool.name(r, is64)
                                ));
                            }
                            (_, Loc::Reg64(r)) => {
                                load_val(&mut out, *b, "%rax", "%eax", is64);
                                out.push(format!(
                                    "{} {}, {}",
                                    mn,
                                    if is64 { "%rax" } else { "%eax" },
                                    pool.name(r, is64)
                                ));
                            }
                            (_, Loc::Spill(off)) => {
                                load_val(&mut out, *b, "%rax", "%eax", is64);
                                out.push(format!(
                                    "{} {}, -{}(%rbp)",
                                    mn,
                                    if is64 { "%rax" } else { "%eax" },
                                    off
                                ));
                            }
                        }
                        ii += 2;
                        continue;
                    }
                }
            }

            // Skip instructions whose vreg is fused, constant, string, or aliased.
            if let Some(d) = inst.dst {
                if (fused_cmp_for_term.contains_key(&d)
                    || matches!(
                        vlocs[d],
                        VLoc::Const(_) | VLoc::StrLabel(_) | VLoc::LocalAlias(_)
                    )
                    || use_count[d] == 0)
                    && !matches!(inst.op, IrOp::Call { .. })
                {
                    ii += 1;
                    continue;
                }
            }

            match &inst.op {
                IrOp::Const(_) | IrOp::Str(_) | IrOp::Phi(_) => {}
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let sloc = local_homes[sym];
                            match (sloc, dloc) {
                                (Loc::Reg64(sr), Loc::Reg64(dr)) if sr == dr => {}
                                (Loc::Reg64(sr), _) => {
                                    store_loc(
                                        &mut out,
                                        dloc,
                                        pool.name(sr, true),
                                        pool.name(sr, false),
                                        is64,
                                    );
                                }
                                (Loc::Spill(off), _) => {
                                    out.push(format!(
                                        "{} -{}(%rbp), {}",
                                        if is64 { "movq" } else { "movl" },
                                        off,
                                        if is64 { "%rax" } else { "%eax" }
                                    ));
                                    store_loc(&mut out, dloc, "%rax", "%eax", is64);
                                }
                            }
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    let ty = f.sym_tys.get(sym).copied().unwrap_or(inst.ty);
                    let is64 = ty.is_64();
                    let dloc = local_homes[sym];
                    match (&vlocs[*v], dloc) {
                        (VLoc::Const(c), Loc::Reg64(r)) => {
                            if *c == 0 {
                                out.push(format!(
                                    "xorl {}, {}",
                                    pool.name(r, false),
                                    pool.name(r, false)
                                ));
                            } else if is64 && !fits_i32(*c) {
                                out.push(format!("movabsq ${}, {}", c, pool.name(r, true)));
                            } else {
                                out.push(format!(
                                    "{} ${}, {}",
                                    if is64 { "movq" } else { "movl" },
                                    c,
                                    pool.name(r, is64)
                                ));
                            }
                        }
                        (VLoc::Home(Loc::Reg64(sr)), Loc::Reg64(dr)) => {
                            if sr != &dr {
                                out.push(format!(
                                    "{} {}, {}",
                                    if is64 { "movq" } else { "movl" },
                                    pool.name(*sr, is64),
                                    pool.name(dr, is64)
                                ));
                            }
                        }
                        (VLoc::LocalAlias(ssym), Loc::Reg64(dr)) => match local_homes[ssym] {
                            Loc::Reg64(sr) if sr != dr => {
                                out.push(format!(
                                    "{} {}, {}",
                                    if is64 { "movq" } else { "movl" },
                                    pool.name(sr, is64),
                                    pool.name(dr, is64)
                                ));
                            }
                            Loc::Reg64(_) => {}
                            Loc::Spill(off) => {
                                out.push(format!(
                                    "{} -{}(%rbp), {}",
                                    if is64 { "movq" } else { "movl" },
                                    off,
                                    pool.name(dr, is64)
                                ));
                            }
                        },
                        _ => {
                            load_val(&mut out, *v, "%rax", "%eax", is64);
                            store_loc(&mut out, dloc, "%rax", "%eax", is64);
                        }
                    }
                }
                IrOp::Alloca(_) => {
                    if let Some(d) = inst.dst {
                        if let (VLoc::Home(dloc), Some(&off)) = (&vlocs[d], alloca_offs.get(&d)) {
                            out.push(format!("leaq -{}(%rbp), %rax", off));
                            store_loc(&mut out, *dloc, "%rax", "%eax", true);
                        }
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let is64 = inst.ty.is_64();
                            load_val(&mut out, *c, "%rcx", "%ecx", f.vreg_tys[*c].is_64());
                            load_val(&mut out, *e, "%rax", "%eax", is64);
                            load_val(&mut out, *t, "%rdx", "%edx", is64);
                            if f.vreg_tys[*c].is_64() {
                                out.push("testq %rcx, %rcx".into());
                            } else {
                                out.push("testl %ecx, %ecx".into());
                            }
                            if is64 {
                                out.push("cmovneq %rdx, %rax".into());
                            } else {
                                out.push("cmovnel %edx, %eax".into());
                            }
                            store_loc(&mut out, dloc, "%rax", "%eax", is64);
                        }
                    }
                }
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let mut emitted_sib = false;
                            if let Some((base_v, idx_sc, disp)) =
                                match_sib_expr(f, bi, ii, *p, &vlocs)
                            {
                                if let (VLoc::Home(Loc::Reg64(br)), true) = (
                                    &vlocs[base_v],
                                    (i32::MIN as i64..=i32::MAX as i64).contains(&disp),
                                ) {
                                    let bname = pool.names64[*br];
                                    let mem = if let Some((iv, sc)) = idx_sc {
                                        if let VLoc::Home(Loc::Reg64(ir)) = vlocs[iv] {
                                            if disp == 0 {
                                                format!("({}, {}, {})", bname, pool.names64[ir], sc)
                                            } else {
                                                format!(
                                                    "{}({}, {}, {})",
                                                    disp, bname, pool.names64[ir], sc
                                                )
                                            }
                                        } else {
                                            String::new()
                                        }
                                    } else if disp == 0 {
                                        format!("({})", bname)
                                    } else {
                                        format!("{}({})", disp, bname)
                                    };
                                    if !mem.is_empty() {
                                        let ins = match ty {
                                            crate::ir::IrTy::I8 => format!("movsbl {}, %eax", mem),
                                            crate::ir::IrTy::U8 => format!("movzbl {}, %eax", mem),
                                            crate::ir::IrTy::I16 => format!("movswl {}, %eax", mem),
                                            crate::ir::IrTy::U16 => format!("movzwl {}, %eax", mem),
                                            crate::ir::IrTy::I32
                                            | crate::ir::IrTy::U32
                                            | crate::ir::IrTy::F32 => format!("movl {}, %eax", mem),
                                            crate::ir::IrTy::I64
                                            | crate::ir::IrTy::U64
                                            | crate::ir::IrTy::F64 => format!("movq {}, %rax", mem),
                                        };
                                        out.push(ins);
                                        store_loc(&mut out, dloc, "%rax", "%eax", ty.is_64());
                                        emitted_sib = true;
                                    }
                                }
                            }
                            if !emitted_sib {
                                load_val(&mut out, *p, "%rcx", "%ecx", true);
                                let ins = match ty {
                                    crate::ir::IrTy::I8 => "movsbl (%rcx), %eax",
                                    crate::ir::IrTy::U8 => "movzbl (%rcx), %eax",
                                    crate::ir::IrTy::I16 => "movswl (%rcx), %eax",
                                    crate::ir::IrTy::U16 => "movzwl (%rcx), %eax",
                                    crate::ir::IrTy::I32
                                    | crate::ir::IrTy::U32
                                    | crate::ir::IrTy::F32 => "movl (%rcx), %eax",
                                    crate::ir::IrTy::I64
                                    | crate::ir::IrTy::U64
                                    | crate::ir::IrTy::F64 => "movq (%rcx), %rax",
                                };
                                out.push(ins.into());
                                store_loc(&mut out, dloc, "%rax", "%eax", ty.is_64());
                            }
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    let mut emitted_sib = false;
                    if let Some((base_v, idx_sc, disp)) = match_sib_expr(f, bi, ii, *p, &vlocs) {
                        if let (VLoc::Home(Loc::Reg64(br)), true) = (
                            &vlocs[base_v],
                            (i32::MIN as i64..=i32::MAX as i64).contains(&disp),
                        ) {
                            let bname = pool.names64[*br];
                            let mem = if let Some((iv, sc)) = idx_sc {
                                if let VLoc::Home(Loc::Reg64(ir)) = vlocs[iv] {
                                    if disp == 0 {
                                        format!("({}, {}, {})", bname, pool.names64[ir], sc)
                                    } else {
                                        format!("{}({}, {}, {})", disp, bname, pool.names64[ir], sc)
                                    }
                                } else {
                                    String::new()
                                }
                            } else if disp == 0 {
                                format!("({})", bname)
                            } else {
                                format!("{}({})", disp, bname)
                            };
                            if !mem.is_empty() {
                                load_val(&mut out, *v, "%rax", "%eax", ty.is_64());
                                let ins = match ty {
                                    crate::ir::IrTy::I8 | crate::ir::IrTy::U8 => {
                                        format!("movb %al, {}", mem)
                                    }
                                    crate::ir::IrTy::I16 | crate::ir::IrTy::U16 => {
                                        format!("movw %ax, {}", mem)
                                    }
                                    crate::ir::IrTy::I32
                                    | crate::ir::IrTy::U32
                                    | crate::ir::IrTy::F32 => format!("movl %eax, {}", mem),
                                    crate::ir::IrTy::I64
                                    | crate::ir::IrTy::U64
                                    | crate::ir::IrTy::F64 => format!("movq %rax, {}", mem),
                                };
                                out.push(ins);
                                emitted_sib = true;
                            }
                        }
                    }
                    if !emitted_sib {
                        load_val(&mut out, *p, "%rcx", "%ecx", true);
                        load_val(&mut out, *v, "%rax", "%eax", ty.is_64());
                        let ins = match ty {
                            crate::ir::IrTy::I8 | crate::ir::IrTy::U8 => "movb %al, (%rcx)",
                            crate::ir::IrTy::I16 | crate::ir::IrTy::U16 => "movw %ax, (%rcx)",
                            crate::ir::IrTy::I32 | crate::ir::IrTy::U32 | crate::ir::IrTy::F32 => {
                                "movl %eax, (%rcx)"
                            }
                            crate::ir::IrTy::I64 | crate::ir::IrTy::U64 | crate::ir::IrTy::F64 => {
                                "movq %rax, (%rcx)"
                            }
                        };
                        out.push(ins.into());
                    }
                }
                IrOp::Copy(s) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            load_val(&mut out, *s, "%rax", "%eax", is64);
                            store_loc(&mut out, dloc, "%rax", "%eax", is64);
                        }
                    }
                }
                IrOp::Cast(to, s) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let from = f.vreg_tys[*s];
                            let to64 = to.is_64();
                            if to.is_float() || from.is_float() {
                                if *to == from {
                                    load_val(&mut out, *s, "%rax", "%eax", to64);
                                    store_loc(&mut out, dloc, "%rax", "%eax", to64);
                                } else if from == IrTy::F32 && *to == IrTy::F64 {
                                    load_val(&mut out, *s, "%rax", "%eax", false);
                                    out.push("movd %eax, %xmm0".into());
                                    out.push("cvtss2sd %xmm0, %xmm0".into());
                                    out.push("movq %xmm0, %rax".into());
                                    store_loc(&mut out, dloc, "%rax", "%eax", true);
                                } else if from == IrTy::F64 && *to == IrTy::F32 {
                                    load_val(&mut out, *s, "%rax", "%eax", true);
                                    out.push("movq %rax, %xmm0".into());
                                    out.push("cvtsd2ss %xmm0, %xmm0".into());
                                    out.push("movd %xmm0, %eax".into());
                                    store_loc(&mut out, dloc, "%rax", "%eax", false);
                                } else if to.is_float() {
                                    load_val(&mut out, *s, "%rax", "%eax", from.is_64());
                                    if !from.is_64() {
                                        if from.is_signed() {
                                            out.push("movslq %eax, %rax".into());
                                        } else {
                                            out.push("movl %eax, %eax".into());
                                        }
                                    }
                                    let cvt = if *to == IrTy::F64 {
                                        "cvtsi2sdq"
                                    } else {
                                        "cvtsi2ssq"
                                    };
                                    out.push(format!("{} %rax, %xmm0", cvt));
                                    if *to == IrTy::F64 {
                                        out.push("movq %xmm0, %rax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", true);
                                    } else {
                                        out.push("movd %xmm0, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                } else {
                                    // F32/F64 -> integer
                                    if from == IrTy::F64 {
                                        load_val(&mut out, *s, "%rax", "%eax", true);
                                        out.push("movq %rax, %xmm0".into());
                                        out.push("cvttsd2siq %xmm0, %rax".into());
                                    } else {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        out.push("movd %eax, %xmm0".into());
                                        out.push("cvttss2siq %xmm0, %rax".into());
                                    }
                                    store_loc(&mut out, dloc, "%rax", "%eax", to64);
                                }
                            } else {
                                match to {
                                    crate::ir::IrTy::I8 => {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        out.push("movsbl %al, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                    crate::ir::IrTy::U8 => {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        out.push("movzbl %al, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                    crate::ir::IrTy::I16 => {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        out.push("movswl %ax, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                    crate::ir::IrTy::U16 => {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        out.push("movzwl %ax, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                    _ if to64 && !from.is_64() => {
                                        load_val(&mut out, *s, "%rax", "%eax", false);
                                        if from.is_signed() {
                                            out.push("movslq %eax, %rax".into());
                                        }
                                        store_loc(&mut out, dloc, "%rax", "%eax", true);
                                    }
                                    _ => {
                                        load_val(&mut out, *s, "%rax", "%eax", to64);
                                        store_loc(&mut out, dloc, "%rax", "%eax", to64);
                                    }
                                }
                            }
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let src_ty = f.vreg_tys[*s];
                            if src_ty.is_float() {
                                let s64 = src_ty.is_64();
                                load_val(&mut out, *s, "%rax", "%eax", s64);
                                match op {
                                    UnOp::Neg => {
                                        if s64 {
                                            out.push("movabsq $-9223372036854775808, %rcx".into());
                                            out.push("xorq %rcx, %rax".into());
                                        } else {
                                            out.push("xorl $-2147483648, %eax".into());
                                        }
                                        store_loc(&mut out, dloc, "%rax", "%eax", s64);
                                    }
                                    UnOp::Plus => store_loc(&mut out, dloc, "%rax", "%eax", s64),
                                    UnOp::Not => {
                                        out.push(
                                            if s64 {
                                                "movq %rax, %xmm0"
                                            } else {
                                                "movd %eax, %xmm0"
                                            }
                                            .into(),
                                        );
                                        out.push("xorpd %xmm1, %xmm1".into());
                                        out.push(
                                            if s64 {
                                                "ucomisd %xmm1, %xmm0"
                                            } else {
                                                "ucomiss %xmm1, %xmm0"
                                            }
                                            .into(),
                                        );
                                        out.push("sete %al".into());
                                        out.push("setnp %cl".into());
                                        out.push("andb %cl, %al".into());
                                        out.push("movzbl %al, %eax".into());
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                    _ => {}
                                }
                            } else {
                                load_val(&mut out, *s, "%rax", "%eax", is64);
                                match op {
                                    UnOp::Neg => out
                                        .push(if is64 { "negq %rax" } else { "negl %eax" }.into()),
                                    UnOp::BitNot => out
                                        .push(if is64 { "notq %rax" } else { "notl %eax" }.into()),
                                    UnOp::Not => {
                                        out.push(
                                            if is64 {
                                                "testq %rax, %rax"
                                            } else {
                                                "testl %eax, %eax"
                                            }
                                            .into(),
                                        );
                                        out.push("sete %al".into());
                                        out.push("movzbl %al, %eax".into());
                                    }
                                    _ => {}
                                }
                                store_loc(&mut out, dloc, "%rax", "%eax", is64);
                            }
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            let op_ty = if is_cmp_op(*op) {
                                IrTy::common(f.vreg_tys[*a], f.vreg_tys[*b])
                            } else {
                                inst.ty
                            };
                            let o64 = op_ty.is_64();
                            let signed = op_ty.is_signed();

                            if op_ty.is_float() {
                                load_val(&mut out, *a, "%rax", "%eax", o64);
                                load_val(&mut out, *b, "%rcx", "%ecx", o64);
                                out.push(
                                    if o64 {
                                        "movq %rax, %xmm0"
                                    } else {
                                        "movd %eax, %xmm0"
                                    }
                                    .into(),
                                );
                                out.push(
                                    if o64 {
                                        "movq %rcx, %xmm1"
                                    } else {
                                        "movd %ecx, %xmm1"
                                    }
                                    .into(),
                                );
                                let suf = if o64 { "sd" } else { "ss" };
                                if is_cmp_op(*op) {
                                    match op {
                                        BinOp::Eq => {
                                            out.push(format!("ucomi{} %xmm1, %xmm0", suf));
                                            out.push("sete %al".into());
                                            out.push("setnp %cl".into());
                                            out.push("andb %cl, %al".into());
                                        }
                                        BinOp::Ne => {
                                            out.push(format!("ucomi{} %xmm1, %xmm0", suf));
                                            out.push("setne %al".into());
                                            out.push("setp %cl".into());
                                            out.push("orb %cl, %al".into());
                                        }
                                        BinOp::Lt => {
                                            out.push(format!("ucomi{} %xmm0, %xmm1", suf));
                                            out.push("seta %al".into());
                                        }
                                        BinOp::Le => {
                                            out.push(format!("ucomi{} %xmm0, %xmm1", suf));
                                            out.push("setae %al".into());
                                        }
                                        BinOp::Gt => {
                                            out.push(format!("ucomi{} %xmm1, %xmm0", suf));
                                            out.push("seta %al".into());
                                        }
                                        BinOp::Ge => {
                                            out.push(format!("ucomi{} %xmm1, %xmm0", suf));
                                            out.push("setae %al".into());
                                        }
                                        _ => {}
                                    }
                                    out.push("movzbl %al, %eax".into());
                                    store_loc(&mut out, dloc, "%rax", "%eax", false);
                                } else {
                                    let mnem = match op {
                                        BinOp::Add => "add",
                                        BinOp::Sub => "sub",
                                        BinOp::Mul => "mul",
                                        BinOp::Div => "div",
                                        _ => "add",
                                    };
                                    out.push(format!("{}{} %xmm1, %xmm0", mnem, suf));
                                    out.push(
                                        if o64 {
                                            "movq %xmm0, %rax"
                                        } else {
                                            "movd %xmm0, %eax"
                                        }
                                        .into(),
                                    );
                                    store_loc(&mut out, dloc, "%rax", "%eax", o64);
                                }
                                ii += 1;
                                continue;
                            }

                            // Fast path for register destination without clobbering.
                            let direct_reg = if let Loc::Reg64(r) = dloc {
                                Some(r)
                            } else {
                                None
                            };

                            if is_cmp_op(*op) {
                                load_val(&mut out, *a, "%rax", "%eax", o64);
                                if let VLoc::Const(c) = vlocs[*b] {
                                    if fits_i32(c) {
                                        out.push(format!(
                                            "{} ${}, {}",
                                            if o64 { "cmpq" } else { "cmpl" },
                                            c,
                                            if o64 { "%rax" } else { "%eax" }
                                        ));
                                    } else {
                                        load_val(&mut out, *b, "%rcx", "%ecx", o64);
                                        out.push(format!(
                                            "{} {}, {}",
                                            if o64 { "cmpq" } else { "cmpl" },
                                            if o64 { "%rcx" } else { "%ecx" },
                                            if o64 { "%rax" } else { "%eax" }
                                        ));
                                    }
                                } else {
                                    load_val(&mut out, *b, "%rcx", "%ecx", o64);
                                    out.push(format!(
                                        "{} {}, {}",
                                        if o64 { "cmpq" } else { "cmpl" },
                                        if o64 { "%rcx" } else { "%ecx" },
                                        if o64 { "%rax" } else { "%eax" }
                                    ));
                                }
                                out.push(format!("{} %al", cmp_setcc(*op, signed)));
                                out.push("movzbl %al, %eax".into());
                                store_loc(&mut out, dloc, "%rax", "%eax", false);
                            } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                                let target64 =
                                    direct_reg.map(|r| pool.name(r, true)).unwrap_or("%rax");
                                let target32 =
                                    direct_reg.map(|r| pool.name(r, false)).unwrap_or("%eax");
                                let tname = if o64 { target64 } else { target32 };
                                load_val(&mut out, *a, target64, target32, o64);
                                let sh_mn = match (op, o64, signed) {
                                    (BinOp::Shl, true, _) => "shlq",
                                    (BinOp::Shl, false, _) => "shll",
                                    (BinOp::Shr, true, true) => "sarq",
                                    (BinOp::Shr, true, false) => "shrq",
                                    (BinOp::Shr, false, true) => "sarl",
                                    (BinOp::Shr, false, false) => "shrl",
                                    _ => unreachable!(),
                                };
                                if let VLoc::Const(c) = vlocs[*b] {
                                    out.push(format!("{} ${}, {}", sh_mn, c & 63, tname));
                                } else {
                                    load_val(&mut out, *b, "%rcx", "%ecx", false);
                                    out.push(format!("{} %cl, {}", sh_mn, tname));
                                }
                                if direct_reg.is_none() {
                                    store_loc(&mut out, dloc, "%rax", "%eax", o64);
                                }
                            } else if matches!(op, BinOp::Div | BinOp::Mod) {
                                load_val(&mut out, *a, "%rax", "%eax", o64);
                                load_val(&mut out, *b, "%rcx", "%ecx", o64);
                                if o64 {
                                    if signed {
                                        out.push("cqo".into());
                                        out.push("idivq %rcx".into());
                                    } else {
                                        out.push("xorl %edx, %edx".into());
                                        out.push("divq %rcx".into());
                                    }
                                    if *op == BinOp::Mod {
                                        store_loc(&mut out, dloc, "%rdx", "%edx", true);
                                    } else {
                                        store_loc(&mut out, dloc, "%rax", "%eax", true);
                                    }
                                } else {
                                    if signed {
                                        out.push("cdq".into());
                                        out.push("idivl %ecx".into());
                                    } else {
                                        out.push("xorl %edx, %edx".into());
                                        out.push("divl %ecx".into());
                                    }
                                    if *op == BinOp::Mod {
                                        store_loc(&mut out, dloc, "%rdx", "%edx", false);
                                    } else {
                                        store_loc(&mut out, dloc, "%rax", "%eax", false);
                                    }
                                }
                            } else {
                                let mn = match (op, o64) {
                                    (BinOp::Add, true) => "addq",
                                    (BinOp::Add, false) => "addl",
                                    (BinOp::Sub, true) => "subq",
                                    (BinOp::Sub, false) => "subl",
                                    (BinOp::Mul, true) => "imulq",
                                    (BinOp::Mul, false) => "imull",
                                    (BinOp::BitAnd, true) => "andq",
                                    (BinOp::BitAnd, false) => "andl",
                                    (BinOp::BitOr, true) => "orq",
                                    (BinOp::BitOr, false) => "orl",
                                    (BinOp::BitXor, true) => "xorq",
                                    (BinOp::BitXor, false) => "xorl",
                                    _ => "addq",
                                };
                                let target64 =
                                    direct_reg.map(|r| pool.name(r, true)).unwrap_or("%rax");
                                let target32 =
                                    direct_reg.map(|r| pool.name(r, false)).unwrap_or("%eax");
                                let tname = if o64 { target64 } else { target32 };
                                load_val(&mut out, *a, target64, target32, o64);
                                match &vlocs[*b] {
                                    VLoc::Const(c) if fits_i32(*c) => {
                                        out.push(format!("{} ${}, {}", mn, c, tname));
                                    }
                                    VLoc::LocalAlias(bsym)
                                        if matches!(local_homes[bsym], Loc::Reg64(_)) =>
                                    {
                                        let Loc::Reg64(br) = local_homes[bsym] else {
                                            unreachable!()
                                        };
                                        out.push(format!(
                                            "{} {}, {}",
                                            mn,
                                            pool.name(br, o64),
                                            tname
                                        ));
                                    }
                                    VLoc::Home(Loc::Reg64(br)) => {
                                        out.push(format!(
                                            "{} {}, {}",
                                            mn,
                                            pool.name(*br, o64),
                                            tname
                                        ));
                                    }
                                    _ => {
                                        load_val(&mut out, *b, "%rcx", "%ecx", o64);
                                        out.push(format!(
                                            "{} {}, {}",
                                            mn,
                                            if o64 { "%rcx" } else { "%ecx" },
                                            tname
                                        ));
                                    }
                                }
                                if direct_reg.is_none() {
                                    store_loc(&mut out, dloc, "%rax", "%eax", o64);
                                }
                            }
                        }
                    }
                }
                IrOp::Call {
                    name,
                    args,
                    varargs,
                    ret_void,
                } => {
                    let mut int_ai = 0usize;
                    let mut flt_ai = 0usize;
                    for &av in args.iter() {
                        let aty = f.vreg_tys[av];
                        let a64 = aty.is_64();
                        if aty.is_float() {
                            load_val(&mut out, av, "%rax", "%eax", a64);
                            out.push(format!(
                                "{} {}, %xmm{}",
                                if a64 { "movq" } else { "movd" },
                                if a64 { "%rax" } else { "%eax" },
                                flt_ai
                            ));
                            flt_ai += 1;
                        } else {
                            load_val(&mut out, av, ARG_REGS_64[int_ai], ARG_REGS_32[int_ai], a64);
                            int_ai += 1;
                        }
                    }
                    let is_tail = alloca_offs.is_empty()
                        && ii + 1 == blk.insts.len()
                        && !*varargs
                        && !*ret_void
                        && matches!(blk.term, IrTerm::Return(Some(rv)) if Some(rv) == inst.dst)
                        && inst.dst.is_some_and(|d| use_count[d] == 1);
                    if is_tail {
                        if spill_frame > 0 {
                            out.push(format!("addq ${}, %rsp", spill_frame));
                        }
                        for &r in used_callee.iter().rev() {
                            out.push(format!("popq {}", pool.name(r, true)));
                        }
                        if use_rbp {
                            out.push("popq %rbp".into());
                        }
                        out.push(format!("jmp {}@PLT", name));
                        skip_term = true;
                        ii += 1;
                        continue;
                    }
                    if *varargs {
                        out.push(format!("movb ${}, %al", flt_ai.min(8)));
                    }
                    out.push(format!("call {}@PLT", name));
                    if !*ret_void {
                        if let Some(d) = inst.dst {
                            if let VLoc::Home(dloc) = vlocs[d] {
                                if inst.ty.is_float() {
                                    out.push(
                                        if is64 {
                                            "movq %xmm0, %rax"
                                        } else {
                                            "movd %xmm0, %eax"
                                        }
                                        .into(),
                                    );
                                }
                                store_loc(&mut out, dloc, "%rax", "%eax", is64);
                            }
                        }
                    }
                }
            }
            ii += 1;
        }

        if skip_term {
            continue;
        }

        // Emit terminator.
        match &blk.term {
            IrTerm::Jump(target) => {
                // Elide jump to immediately following block.
                if bi + 1 < f.blocks.len() && f.blocks[bi + 1].id == *target {
                    // fallthrough
                } else {
                    out.push(format!("jmp {}", lbl(&f.name, *target)));
                }
            }
            IrTerm::Branch(c, t, el) => {
                let fall_next = if bi + 1 < f.blocks.len() {
                    Some(f.blocks[bi + 1].id)
                } else {
                    None
                };
                if let Some(&(op, a, b, cmp_ty)) = fused_cmp_for_term.get(c) {
                    let o64 = cmp_ty.is_64();
                    let signed = cmp_ty.is_signed();
                    let lhs_reg = match &vlocs[a] {
                        VLoc::LocalAlias(sym) => match local_homes[sym] {
                            Loc::Reg64(r) => Some(pool.name(r, o64)),
                            Loc::Spill(_) => None,
                        },
                        VLoc::Home(Loc::Reg64(r)) => Some(pool.name(*r, o64)),
                        _ => None,
                    };
                    let lhs_name = if let Some(lr) = lhs_reg {
                        lr
                    } else {
                        load_val(&mut out, a, "%rax", "%eax", o64);
                        if o64 {
                            "%rax"
                        } else {
                            "%eax"
                        }
                    };
                    match &vlocs[b] {
                        VLoc::Const(cv) if fits_i32(*cv) => {
                            out.push(format!(
                                "{} ${}, {}",
                                if o64 { "cmpq" } else { "cmpl" },
                                cv,
                                lhs_name
                            ));
                        }
                        VLoc::LocalAlias(sym) if matches!(local_homes[sym], Loc::Reg64(_)) => {
                            let Loc::Reg64(r) = local_homes[sym] else {
                                unreachable!()
                            };
                            out.push(format!(
                                "{} {}, {}",
                                if o64 { "cmpq" } else { "cmpl" },
                                pool.name(r, o64),
                                lhs_name
                            ));
                        }
                        VLoc::Home(Loc::Reg64(r)) => {
                            out.push(format!(
                                "{} {}, {}",
                                if o64 { "cmpq" } else { "cmpl" },
                                pool.name(*r, o64),
                                lhs_name
                            ));
                        }
                        _ => {
                            load_val(&mut out, b, "%rcx", "%ecx", o64);
                            out.push(format!(
                                "{} {}, {}",
                                if o64 { "cmpq" } else { "cmpl" },
                                if o64 { "%rcx" } else { "%ecx" },
                                lhs_name
                            ));
                        }
                    }
                    if fall_next == Some(*t) {
                        out.push(format!(
                            "{} {}",
                            cmp_jcc(op, signed, true),
                            lbl(&f.name, *el)
                        ));
                    } else {
                        out.push(format!(
                            "{} {}",
                            cmp_jcc(op, signed, false),
                            lbl(&f.name, *t)
                        ));
                        if fall_next != Some(*el) {
                            out.push(format!("jmp {}", lbl(&f.name, *el)));
                        }
                    }
                } else {
                    let cty = f.vreg_tys[*c];
                    let c64 = cty.is_64();
                    load_val(&mut out, *c, "%rax", "%eax", c64);
                    if cty.is_float() {
                        out.push(
                            if c64 {
                                "movq %rax, %xmm0"
                            } else {
                                "movd %eax, %xmm0"
                            }
                            .into(),
                        );
                        out.push("xorpd %xmm1, %xmm1".into());
                        out.push(
                            if c64 {
                                "ucomisd %xmm1, %xmm0"
                            } else {
                                "ucomiss %xmm1, %xmm0"
                            }
                            .into(),
                        );
                        out.push("setne %al".into());
                        out.push("setp %cl".into());
                        out.push("orb %cl, %al".into());
                        out.push("testb %al, %al".into());
                    } else {
                        out.push(
                            if c64 {
                                "testq %rax, %rax"
                            } else {
                                "testl %eax, %eax"
                            }
                            .into(),
                        );
                    }
                    if fall_next == Some(*t) {
                        out.push(format!("je {}", lbl(&f.name, *el)));
                    } else {
                        out.push(format!("jne {}", lbl(&f.name, *t)));
                        if fall_next != Some(*el) {
                            out.push(format!("jmp {}", lbl(&f.name, *el)));
                        }
                    }
                }
            }
            IrTerm::Return(v) => {
                if let (Some(rv), Some(rt)) = (v, f.ret_ty) {
                    load_val(&mut out, *rv, "%rax", "%eax", rt.is_64());
                    if rt.is_float() {
                        out.push(
                            if rt.is_64() {
                                "movq %rax, %xmm0"
                            } else {
                                "movd %eax, %xmm0"
                            }
                            .into(),
                        );
                    }
                }
                emit_epilogue(&mut out);
            }
            IrTerm::Unreachable => {}
        }
    }

    out.push(format!(".size {}, .-{}", f.name, f.name));
    out
}

fn is_used_after_in_block(blk: &crate::ir::BasicBlock, start_idx: usize, v: VReg) -> bool {
    for inst in &blk.insts[start_idx..] {
        if inst_uses(&inst.op, v) {
            return true;
        }
    }
    match blk.term {
        IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => c == v,
        _ => false,
    }
}

fn is_used_in_other_block(f: &IrFunc, cur_bi: usize, v: VReg) -> bool {
    for (bi, blk) in f.blocks.iter().enumerate() {
        if bi == cur_bi {
            continue;
        }
        if is_used_after_in_block(blk, 0, v) {
            return true;
        }
    }
    false
}

fn inst_uses(op: &IrOp, v: VReg) -> bool {
    match op {
        IrOp::Copy(s)
        | IrOp::UnaryOp(_, s)
        | IrOp::Cast(_, s)
        | IrOp::StoreLocal(_, s)
        | IrOp::LoadPtr(_, s) => *s == v,
        IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => *a == v || *b == v,
        IrOp::Call { args, .. } => args.contains(&v),
        IrOp::Select(c, t, e) => *c == v || *t == v || *e == v,
        IrOp::Const(_) | IrOp::Str(_) | IrOp::LoadLocal(_) | IrOp::Phi(_) | IrOp::Alloca(_) => {
            false
        }
    }
}

fn match_sib_expr(
    f: &IrFunc,
    bi: usize,
    cur_ii: usize,
    ptr: VReg,
    vlocs: &[VLoc],
) -> Option<(VReg, Option<(VReg, u8)>, i64)> {
    let blk = &f.blocks[bi];
    let find_def = |v: VReg, limit: usize| -> Option<(usize, &IrInst)> {
        blk.insts[..limit]
            .iter()
            .enumerate()
            .rev()
            .find(|(_, i)| i.dst == Some(v))
    };
    let no_clobber_reg = |start_after: usize, r: usize| -> bool {
        blk.insts[start_after + 1..cur_ii].iter().all(|inst| {
            if matches!(inst.op, IrOp::Call { .. }) {
                return false;
            }
            match inst.dst {
                Some(d) => !matches!(vlocs.get(d), Some(VLoc::Home(Loc::Reg64(dr))) if *dr == r),
                None => true,
            }
        })
    };
    let reg_of = |v: VReg| -> Option<usize> {
        match vlocs.get(v) {
            Some(VLoc::Home(Loc::Reg64(r))) => Some(*r),
            _ => None,
        }
    };
    let get_const = |v: VReg, limit: usize| -> Option<i64> {
        match find_def(v, limit)?.1.op {
            IrOp::Const(c) => Some(c),
            _ => None,
        }
    };
    let get_scaled = |v: VReg, limit: usize| -> Option<(usize, VReg, u8)> {
        let (pos, inst) = find_def(v, limit)?;
        match inst.op {
            IrOp::BinOp(BinOp::Shl, idx, sh) => {
                let s = get_const(sh, pos)?;
                let ir = reg_of(idx)?;
                if (0..=3).contains(&s) && no_clobber_reg(pos, ir) {
                    Some((pos, idx, 1u8 << s))
                } else {
                    None
                }
            }
            IrOp::BinOp(BinOp::Mul, idx, sc) => {
                let s = get_const(sc, pos)?;
                let ir = reg_of(idx)?;
                if matches!(s, 1 | 2 | 4 | 8) && no_clobber_reg(pos, ir) {
                    Some((pos, idx, s as u8))
                } else {
                    None
                }
            }
            _ => None,
        }
    };
    let (ptr_pos, inst) = find_def(ptr, cur_ii)?;
    let IrOp::BinOp(BinOp::Add, a, b) = inst.op else {
        return None;
    };
    if let Some(c) = get_const(b, ptr_pos) {
        if get_scaled(a, ptr_pos).is_some() {
            return None;
        }
        if let Some((apos, inner)) = find_def(a, ptr_pos) {
            if let IrOp::BinOp(BinOp::Add, ia, ib) = inner.op {
                if let Some((_, iv, sc)) = get_scaled(ib, apos) {
                    if let Some(br) = reg_of(ia) {
                        if no_clobber_reg(apos, br) {
                            return Some((ia, Some((iv, sc)), c));
                        }
                    }
                }
            }
        }
        if let Some(br) = reg_of(a) {
            if no_clobber_reg(ptr_pos, br) {
                return Some((a, None, c));
            }
        }
    }
    if let Some((_, iv, sc)) = get_scaled(b, ptr_pos) {
        if let Some(br) = reg_of(a) {
            if no_clobber_reg(ptr_pos, br) {
                return Some((a, Some((iv, sc)), 0));
            }
        }
    }
    if let Some((_, iv, sc)) = get_scaled(a, ptr_pos) {
        if let Some(br) = reg_of(b) {
            if no_clobber_reg(ptr_pos, br) {
                return Some((b, Some((iv, sc)), 0));
            }
        }
    }
    None
}

/// Compute linear `(vreg, first_def, last_use)` intervals across the
/// flattened CFG order, conservatively extending intervals that span any
/// loop header/backedge so registers are never clobbered across iterations.
fn compute_vreg_intervals(f: &IrFunc, mat_vregs: &[VReg]) -> Vec<(VReg, usize, usize)> {
    let mat_set: HashSet<VReg> = mat_vregs.iter().copied().collect();
    let mut first: HashMap<VReg, usize> = HashMap::new();
    let mut last: HashMap<VReg, usize> = HashMap::new();
    let mut pos = 0usize;
    let mut block_start = vec![0usize; f.blocks.len()];
    let mut block_end = vec![0usize; f.blocks.len()];

    for (bi, blk) in f.blocks.iter().enumerate() {
        block_start[bi] = pos;
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if mat_set.contains(&d) {
                    first.entry(d).or_insert(pos);
                    last.insert(d, pos);
                }
            }
            for &v in mat_vregs {
                if inst_uses(&inst.op, v) {
                    last.insert(v, pos);
                }
            }
            pos += 1;
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) if mat_set.contains(&c) => {
                last.insert(c, pos);
            }
            _ => {}
        }
        block_end[bi] = pos;
        pos += 1;
    }

    // Extend intervals that cross loop regions conservatively to the end of the loop.
    let mut loop_spans: Vec<(usize, usize)> = Vec::new();
    for &(_pre, hdr) in &f.loops {
        if hdr < f.blocks.len() {
            let lstart = block_start[hdr];
            let mut lend = block_end[hdr];
            for (bi, blk) in f.blocks.iter().enumerate() {
                if let IrTerm::Jump(t) | IrTerm::Branch(_, t, _) = blk.term {
                    if t == hdr && bi >= hdr {
                        lend = lend.max(block_end[bi]);
                    }
                }
            }
            loop_spans.push((lstart, lend));
        }
    }

    let mut out = Vec::with_capacity(mat_vregs.len());
    for &v in mat_vregs {
        if let (Some(&f_pos), Some(&l_pos)) = (first.get(&v), last.get(&v)) {
            let mut end = l_pos;
            for &(ls, le) in &loop_spans {
                if f_pos < ls && end >= ls && end < le {
                    end = le;
                }
            }
            out.push((v, f_pos, end));
        }
    }
    out.sort_by_key(|&(_, f_pos, l_pos)| (f_pos, l_pos));
    out
}

#[derive(Debug, Clone, Copy)]
enum SwRet {
    Param(usize),
    Const(i64),
}

struct ShrinkWrap {
    op: BinOp,
    lhs_param_idx: usize,
    rhs_const: i64,
    cmp_ty: IrTy,
    fast_block_id: usize,
    fast_on_true: bool,
    fast_ret: SwRet,
}

fn detect_shrink_wrap(
    f: &IrFunc,
    const_vals: &HashMap<VReg, i64>,
    fused_cmp_for_term: &HashMap<VReg, (BinOp, VReg, VReg, IrTy)>,
    aliased_loads: &HashSet<VReg>,
) -> Option<ShrinkWrap> {
    if !f.has_calls || f.blocks.len() < 3 || f.ret_ty.is_none() {
        return None;
    }
    let b0 = &f.blocks[0];
    // Block 0 must not contain calls or stores.
    if b0
        .insts
        .iter()
        .any(|i| matches!(i.op, IrOp::Call { .. } | IrOp::StoreLocal(..)))
    {
        return None;
    }
    let IrTerm::Branch(c, then_id, else_id) = b0.term else {
        return None;
    };
    let &(op, a, b, cmp_ty) = fused_cmp_for_term.get(&c)?;
    let &rhs_const = const_vals.get(&b)?;
    if !aliased_loads.contains(&a) {
        return None;
    }
    let lhs_sym = b0.insts.iter().find_map(|i| {
        if i.dst == Some(a) {
            if let IrOp::LoadLocal(sym) = i.op {
                return Some(sym);
            }
        }
        None
    })?;
    let lhs_param_idx = f.params.iter().position(|&p| p == lhs_sym)?;

    let check_fast = |bid: usize| -> Option<SwRet> {
        let blk = f.blocks.iter().find(|bk| bk.id == bid)?;
        if blk
            .insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Call { .. } | IrOp::StoreLocal(..)))
        {
            return None;
        }
        let IrTerm::Return(Some(rv)) = blk.term else {
            return None;
        };
        if let Some(&cv) = const_vals.get(&rv) {
            return Some(SwRet::Const(cv));
        }
        if aliased_loads.contains(&rv) {
            let sym = blk.insts.iter().find_map(|i| {
                if i.dst == Some(rv) {
                    if let IrOp::LoadLocal(s) = i.op {
                        return Some(s);
                    }
                }
                None
            })?;
            let pi = f.params.iter().position(|&p| p == sym)?;
            return Some(SwRet::Param(pi));
        }
        None
    };

    if let Some(fr) = check_fast(then_id) {
        return Some(ShrinkWrap {
            op,
            lhs_param_idx,
            rhs_const,
            cmp_ty,
            fast_block_id: then_id,
            fast_on_true: true,
            fast_ret: fr,
        });
    }
    if let Some(fr) = check_fast(else_id) {
        return Some(ShrinkWrap {
            op,
            lhs_param_idx,
            rhs_const,
            cmp_ty,
            fast_block_id: else_id,
            fast_on_true: false,
            fast_ret: fr,
        });
    }
    None
}

/// Detect and emit accumulator-based tail-recursion elimination for
/// single-parameter functions of the form:
///   if (n < K) return n;  // or return C;
///   return self(n - c1) + self(n - c2);  (with c1 > 0, c2 > 0)
///
/// Transforms the call tree into a loop stepping by `min(c1, c2)` and
/// recursing on `max(c1, c2)`, with the base case inlined before the call.
fn try_emit_binary_add_tre(
    f: &IrFunc,
    sw: &ShrinkWrap,
    const_vals: &HashMap<VReg, i64>,
    aliased_loads: &HashSet<VReg>,
) -> Option<Vec<String>> {
    if f.params.len() != 1 || f.blocks.len() != 3 || sw.lhs_param_idx != 0 {
        return None;
    }
    let rt = f.ret_ty?;
    let p_sym = f.params[0];
    let p_ty = f.sym_tys.get(&p_sym).copied()?;
    if p_ty != rt || p_ty.is_64() {
        // Keep v1 focused on 32-bit int/uint (matches fib, tribonacci helpers, etc.)
        return None;
    }
    // Check that the fast path is a lower-bound guard:
    //   fast on `n < K` or `n <= K` (so slow path decrements n toward the base case).
    let base_excl_k: i64 = match (sw.op, sw.fast_on_true) {
        (BinOp::Lt, true) | (BinOp::Ge, false) => sw.rhs_const,
        (BinOp::Le, true) | (BinOp::Gt, false) => sw.rhs_const.checked_add(1)?,
        _ => return None,
    };
    if !fits_i32(base_excl_k) {
        return None;
    }
    // Find slow block.
    let slow_blk = f
        .blocks
        .iter()
        .find(|bk| bk.id != 0 && bk.id != sw.fast_block_id)?;
    let IrTerm::Return(Some(ret_v)) = slow_blk.term else {
        return None;
    };
    // Verify slow block computes `self(n - c1) + self(n - c2)` with no stores or other calls.
    let mut sub_consts: HashMap<VReg, i64> = HashMap::new();
    let mut self_calls: Vec<(VReg, i64)> = Vec::new();
    let mut sum_pair: Option<(VReg, VReg, VReg)> = None;
    let is_param_load = |v: VReg| -> bool {
        if !aliased_loads.contains(&v) {
            return false;
        }
        for blk in &f.blocks {
            for inst in &blk.insts {
                if inst.dst == Some(v) {
                    return matches!(inst.op, IrOp::LoadLocal(s) if s == p_sym);
                }
            }
        }
        false
    };

    for inst in &slow_blk.insts {
        match &inst.op {
            IrOp::LoadLocal(s) if *s == p_sym => {}
            IrOp::Const(_) => {}
            IrOp::BinOp(BinOp::Sub, a, b) => {
                if is_param_load(*a) {
                    if let Some(&c) = const_vals.get(b) {
                        if c > 0 && fits_i32(c) {
                            if let Some(d) = inst.dst {
                                sub_consts.insert(d, c);
                            }
                            continue;
                        }
                    }
                }
                return None;
            }
            IrOp::Call {
                name,
                args,
                varargs: false,
                ret_void: false,
            } if *name == f.name && args.len() == 1 => {
                let &step = sub_consts.get(&args[0])?;
                let d = inst.dst?;
                self_calls.push((d, step));
            }
            IrOp::BinOp(BinOp::Add, a, b) => {
                let d = inst.dst?;
                sum_pair = Some((d, *a, *b));
            }
            _ => return None,
        }
    }
    if self_calls.len() != 2 {
        return None;
    }
    let (sum_d, sa, sb) = sum_pair?;
    if sum_d != ret_v {
        return None;
    }
    let (c0_v, c0_step) = self_calls[0];
    let (c1_v, c1_step) = self_calls[1];
    if !((sa == c0_v && sb == c1_v) || (sa == c1_v && sb == c0_v)) {
        return None;
    }

    // Loop on the smaller step, recurse on the larger step to minimize the call tree!
    let loop_step = c0_step.min(c1_step);
    let rec_step = c0_step.max(c1_step);

    let signed = sw.cmp_ty.is_signed();
    let j_to_slow = if signed { "jge" } else { "jae" };
    let j_to_base = if signed { "jl" } else { "jb" };
    let slow_lbl = format!(".Lir_{}_slow", f.name);
    let loop_lbl = format!(".Lir_{}_loop", f.name);
    let base_lbl = format!(".Lir_{}_base", f.name);
    let next_lbl = format!(".Lir_{}_next", f.name);

    let mut out = Vec::with_capacity(40);
    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));
    // Fast path (no frame / no push/pop):
    out.push(format!("cmpl ${}, %edi", base_excl_k));
    out.push(format!("{} {}", j_to_slow, slow_lbl));
    match sw.fast_ret {
        SwRet::Param(0) => out.push("movl %edi, %eax".into()),
        SwRet::Const(0) => out.push("xorl %eax, %eax".into()),
        SwRet::Const(c) => out.push(format!("movl ${}, %eax", c)),
        _ => return None,
    }
    out.push("ret".into());

    // Slow path with accumulator loop:
    out.push(format!("{}:", slow_lbl));
    out.push("pushq %rbp".into());
    out.push("movq %rsp, %rbp".into());
    out.push("pushq %rbx".into());
    out.push("pushq %r12".into());
    out.push("movl %edi, %ebx".into());
    out.push("xorl %r12d, %r12d".into());

    out.push(format!("{}:", loop_lbl));
    out.push(format!("leal -{}(%rbx), %edi", rec_step));
    out.push(format!("cmpl ${}, %edi", base_excl_k));
    out.push(format!("{} {}", j_to_base, base_lbl));
    out.push(format!("call {}@PLT", f.name));
    out.push("addl %eax, %r12d".into());
    out.push(format!("jmp {}", next_lbl));

    out.push(format!("{}:", base_lbl));
    match sw.fast_ret {
        SwRet::Param(0) => out.push("addl %edi, %r12d".into()),
        SwRet::Const(0) => {}
        SwRet::Const(c) => out.push(format!("addl ${}, %r12d", c)),
        _ => return None,
    }

    out.push(format!("{}:", next_lbl));
    out.push(format!("subl ${}, %ebx", loop_step));
    out.push(format!("cmpl ${}, %ebx", base_excl_k));
    out.push(format!("{} {}", j_to_slow, loop_lbl));

    match sw.fast_ret {
        SwRet::Param(0) => {
            out.push("movl %r12d, %eax".into());
            out.push("addl %ebx, %eax".into());
        }
        SwRet::Const(0) => out.push("movl %r12d, %eax".into()),
        SwRet::Const(c) => {
            out.push(format!("leal {}(%r12), %eax", c));
        }
        _ => return None,
    }
    out.push("popq %r12".into());
    out.push("popq %rbx".into());
    out.push("popq %rbp".into());
    out.push("ret".into());
    out.push(format!(".size {}, .-{}", f.name, f.name));
    Some(out)
}

struct VecXorShiftLoop {
    hdr_id: usize,
    body_id: usize,
    step_id: usize,
    exit_id: usize,
    iv_sym: SymId,
    acc_sym: SymId,
    shift_k: i64,
    lo: i64,
    hi: i64,
}

fn detect_vec_xor_shift_loop(
    f: &IrFunc,
    const_vals: &HashMap<VReg, i64>,
    aliased_loads: &HashSet<VReg>,
) -> Option<VecXorShiftLoop> {
    if f.loops.is_empty() {
        return None;
    }
    let load_sym = |v: VReg| -> Option<SymId> {
        if !aliased_loads.contains(&v) {
            return None;
        }
        for blk in &f.blocks {
            for inst in &blk.insts {
                if inst.dst == Some(v) {
                    if let IrOp::LoadLocal(s) = inst.op {
                        return Some(s);
                    }
                }
            }
        }
        None
    };

    for &(pre_id, hdr_id) in &f.loops {
        let pre = f.blocks.iter().find(|b| b.id == pre_id)?;
        let hdr = f.blocks.iter().find(|b| b.id == hdr_id)?;
        let IrTerm::Branch(cond_v, body_id, exit_id) = hdr.term else {
            continue;
        };
        let (iv_sym, hi) = match hdr.insts.iter().find(|i| i.dst == Some(cond_v)) {
            Some(inst) => match inst.op {
                IrOp::BinOp(BinOp::Lt, a, b) => {
                    let iv = load_sym(a)?;
                    let hi = *const_vals.get(&b)?;
                    (iv, hi)
                }
                _ => continue,
            },
            None => continue,
        };
        let iv_ty = f.sym_tys.get(&iv_sym).copied()?;
        if !iv_ty.is_64() {
            continue;
        }
        // Check `iv = lo` in preheader.
        let mut lo_opt = None;
        for inst in &pre.insts {
            if let IrOp::StoreLocal(s, v) = inst.op {
                if s == iv_sym {
                    lo_opt = const_vals.get(&v).copied();
                }
            }
        }
        let lo = match lo_opt {
            Some(v) if v >= 0 && hi - v >= 4 => v,
            _ => continue,
        };
        let body = f.blocks.iter().find(|b| b.id == body_id)?;
        let IrTerm::Jump(step_id) = body.term else {
            continue;
        };
        let step = f.blocks.iter().find(|b| b.id == step_id)?;
        if !matches!(step.term, IrTerm::Jump(t) if t == hdr_id) {
            continue;
        }
        // Check `step` is strictly `iv = iv + 1`.
        let mut step_ok = false;
        let mut step_stores = 0usize;
        for inst in &step.insts {
            match inst.op {
                IrOp::LoadLocal(s) if s == iv_sym => {}
                IrOp::Const(_) => {}
                IrOp::BinOp(BinOp::Add, a, b)
                    if load_sym(a) == Some(iv_sym) && const_vals.get(&b) == Some(&1) => {}
                IrOp::StoreLocal(s, _) if s == iv_sym => {
                    step_stores += 1;
                    step_ok = true;
                }
                _ => {
                    step_ok = false;
                    break;
                }
            }
        }
        if !step_ok || step_stores != 1 {
            continue;
        }
        // Check `body` is strictly `acc += iv ^ (iv >> K)`.
        let mut shift_k: Option<i64> = None;
        let mut xor_v: Option<VReg> = None;
        let mut shr_v: Option<VReg> = None;
        let mut acc_sym: Option<SymId> = None;
        let mut body_ok = true;
        for inst in &body.insts {
            match inst.op {
                IrOp::LoadLocal(_) | IrOp::Const(_) => {}
                IrOp::BinOp(BinOp::Shr, a, b) => {
                    if load_sym(a) == Some(iv_sym) {
                        if let Some(&k) = const_vals.get(&b) {
                            if (0..64).contains(&k) {
                                shift_k = Some(k);
                                shr_v = inst.dst;
                                continue;
                            }
                        }
                    }
                    body_ok = false;
                    break;
                }
                IrOp::BinOp(BinOp::BitXor, a, b) => {
                    if (load_sym(a) == Some(iv_sym) && Some(b) == shr_v)
                        || (load_sym(b) == Some(iv_sym) && Some(a) == shr_v)
                    {
                        xor_v = inst.dst;
                        continue;
                    }
                    body_ok = false;
                    break;
                }
                IrOp::BinOp(BinOp::Add, a, b) => {
                    if Some(b) == xor_v {
                        acc_sym = load_sym(a);
                        continue;
                    } else if Some(a) == xor_v {
                        acc_sym = load_sym(b);
                        continue;
                    }
                    body_ok = false;
                    break;
                }
                IrOp::StoreLocal(s, _) => {
                    if Some(s) != acc_sym {
                        body_ok = false;
                        break;
                    }
                }
                _ => {
                    body_ok = false;
                    break;
                }
            }
        }
        if !body_ok {
            continue;
        }
        let (Some(k), Some(acc)) = (shift_k, acc_sym) else {
            continue;
        };
        if acc == iv_sym {
            continue;
        }
        if !f.sym_tys.get(&acc).is_some_and(|t| t.is_64()) {
            continue;
        }
        return Some(VecXorShiftLoop {
            hdr_id,
            body_id,
            step_id,
            exit_id,
            iv_sym,
            acc_sym: acc,
            shift_k: k,
            lo,
            hi,
        });
    }
    None
}

fn emit_vec_xor_shift_loop(
    out: &mut Vec<String>,
    func_name: &str,
    vl: &VecXorShiftLoop,
    local_homes: &HashMap<SymId, Loc>,
    pool: &PhysPool,
) {
    let diff = vl.hi - vl.lo;
    let vec_count = (diff / 4) * 4;
    let rem = diff - vec_count;
    let loop_lbl = format!(".Lir_{}_vecxs_{}", func_name, vl.hdr_id);

    // Initialize [lo, lo+1] in %xmm0, [lo+2, lo+3] in %xmm1.
    out.push(format!("movq ${}, %rax", vl.lo));
    out.push("movq %rax, %xmm0".into());
    out.push(format!("movq ${}, %rax", vl.lo + 1));
    out.push("movq %rax, %xmm2".into());
    out.push("unpcklpd %xmm2, %xmm0".into());

    out.push(format!("movq ${}, %rax", vl.lo + 2));
    out.push("movq %rax, %xmm1".into());
    out.push(format!("movq ${}, %rax", vl.lo + 3));
    out.push("movq %rax, %xmm2".into());
    out.push("unpcklpd %xmm2, %xmm1".into());

    // Step vector [4, 4] in %xmm6, shift count [K, 0] in %xmm7.
    out.push("movq $4, %rax".into());
    out.push("movq %rax, %xmm6".into());
    out.push("unpcklpd %xmm6, %xmm6".into());
    out.push(format!("movq ${}, %rax", vl.shift_k));
    out.push("movq %rax, %xmm7".into());

    // Independent vector accumulators %xmm4, %xmm5.
    out.push("pxor %xmm4, %xmm4".into());
    out.push("pxor %xmm5, %xmm5".into());
    out.push(format!("movq ${}, %rcx", vec_count));

    out.push(format!("{}:", loop_lbl));
    out.push("movapd %xmm0, %xmm2".into());
    out.push("psrlq %xmm7, %xmm2".into());
    out.push("pxor %xmm0, %xmm2".into());
    out.push("paddq %xmm2, %xmm4".into());
    out.push("paddq %xmm6, %xmm0".into());
    out.push("movapd %xmm1, %xmm3".into());
    out.push("psrlq %xmm7, %xmm3".into());
    out.push("pxor %xmm1, %xmm3".into());
    out.push("paddq %xmm3, %xmm5".into());
    out.push("paddq %xmm6, %xmm1".into());
    out.push("subq $4, %rcx".into());
    out.push(format!("jne {}", loop_lbl));

    // Horizontal reduce into %rax.
    out.push("paddq %xmm5, %xmm4".into());
    out.push("movapd %xmm4, %xmm0".into());
    out.push("unpckhpd %xmm4, %xmm0".into());
    out.push("paddq %xmm0, %xmm4".into());
    out.push("movq %xmm4, %rax".into());

    // Scalar tail (0..3 iterations).
    for t in 0..rem {
        let val = vl.lo + vec_count + t;
        let term = val ^ ((val as u64 >> vl.shift_k) as i64);
        out.push(format!("movq ${}, %rcx", term));
        out.push("addq %rcx, %rax".into());
    }

    // Add reduced sum into `acc_sym`.
    match local_homes[&vl.acc_sym] {
        Loc::Reg64(r) => out.push(format!("addq %rax, {}", pool.name(r, true))),
        Loc::Spill(off) => out.push(format!("addq %rax, -{}(%rbp)", off)),
    }
    // Set `iv_sym` to `hi`.
    match local_homes[&vl.iv_sym] {
        Loc::Reg64(r) => out.push(format!("movq ${}, {}", vl.hi, pool.name(r, true))),
        Loc::Spill(off) => out.push(format!("movq ${}, -{}(%rbp)", vl.hi, off)),
    }
    out.push(format!("jmp {}", lbl(func_name, vl.exit_id)));
}

struct VecI32SumLoop {
    hdr_id: usize,
    body_id: usize,
    step_id: usize,
    exit_id: usize,
    iv_sym: SymId,
    limit_sym: SymId,
    base_sym: SymId,
    acc_sym: SymId,
}

fn detect_vec_i32_sum_loop(f: &IrFunc, const_vals: &HashMap<VReg, i64>) -> Option<VecI32SumLoop> {
    if f.loops.is_empty() {
        return None;
    }
    let resolve_copy = |mut v: VReg, copies: &HashMap<VReg, VReg>| -> VReg {
        while let Some(&n) = copies.get(&v) {
            if n == v {
                break;
            }
            v = n;
        }
        v
    };
    for &(_pre, hdr_id) in &f.loops {
        let hdr = &f.blocks[hdr_id];
        let IrTerm::Branch(cond_v, body_id, exit_id) = hdr.term else {
            continue;
        };
        let mut load_map: HashMap<VReg, SymId> = HashMap::new();
        let mut copies: HashMap<VReg, VReg> = HashMap::new();
        let mut cond_pair: Option<(SymId, SymId)> = None;
        for inst in &hdr.insts {
            match inst.op {
                IrOp::LoadLocal(s) => {
                    if let Some(d) = inst.dst {
                        load_map.insert(d, s);
                    }
                }
                IrOp::Copy(s) => {
                    if let Some(d) = inst.dst {
                        copies.insert(d, resolve_copy(s, &copies));
                    }
                }
                IrOp::BinOp(BinOp::Lt, a, b) if inst.dst == Some(cond_v) => {
                    let ra = resolve_copy(a, &copies);
                    let rb = resolve_copy(b, &copies);
                    if let (Some(&sa), Some(&sb)) = (load_map.get(&ra), load_map.get(&rb)) {
                        cond_pair = Some((sa, sb));
                    }
                }
                _ => {}
            }
        }
        let Some((iv_sym, limit_sym)) = cond_pair else {
            continue;
        };

        let body = &f.blocks[body_id];
        let IrTerm::Jump(step_id) = body.term else {
            continue;
        };
        let step = &f.blocks[step_id];
        if !matches!(step.term, IrTerm::Jump(h) if h == hdr_id) {
            continue;
        }
        // Check step is `iv = iv + 1` (single StoreLocal to iv_sym).
        let mut step_ok = false;
        let mut sload: HashMap<VReg, SymId> = HashMap::new();
        let mut sops: HashMap<VReg, (BinOp, VReg, VReg)> = HashMap::new();
        let mut sstores = 0usize;
        for inst in &step.insts {
            match inst.op {
                IrOp::LoadLocal(s) => {
                    if let Some(d) = inst.dst {
                        sload.insert(d, s);
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        sops.insert(d, (op, a, b));
                    }
                }
                IrOp::StoreLocal(s, v) => {
                    sstores += 1;
                    if s == iv_sym {
                        if let Some(&(BinOp::Add, a, b)) = sops.get(&v) {
                            if sload.get(&a) == Some(&iv_sym) && const_vals.get(&b) == Some(&1) {
                                step_ok = true;
                            }
                        }
                    }
                }
                IrOp::Const(_) | IrOp::Copy(_) | IrOp::Cast(..) => {}
                _ => {
                    sstores = 99;
                }
            }
        }
        if !step_ok || sstores != 1 {
            continue;
        }

        // Check body is `acc = acc + base[iv]` with `base[iv]` an I32/U32 LoadPtr.
        let mut bload: HashMap<VReg, SymId> = HashMap::new();
        let mut bcast: HashMap<VReg, VReg> = HashMap::new();
        let mut bops: HashMap<VReg, (BinOp, VReg, VReg)> = HashMap::new();
        let mut ptr_loads: HashMap<VReg, (IrTy, VReg)> = HashMap::new();
        let mut acc_store: Option<(SymId, VReg)> = None;
        let mut ok_body = true;
        for inst in &body.insts {
            match inst.op {
                IrOp::Const(_) => {}
                IrOp::LoadLocal(s) => {
                    if let Some(d) = inst.dst {
                        bload.insert(d, s);
                    }
                }
                IrOp::Copy(s) | IrOp::Cast(_, s) => {
                    if let Some(d) = inst.dst {
                        let r = *bcast.get(&s).unwrap_or(&s);
                        bcast.insert(d, r);
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        bops.insert(d, (op, a, b));
                    }
                }
                IrOp::LoadPtr(ty, p) => {
                    if matches!(ty, IrTy::I32 | IrTy::U32) {
                        if let Some(d) = inst.dst {
                            ptr_loads.insert(d, (ty, p));
                        }
                    } else {
                        ok_body = false;
                    }
                }
                IrOp::StoreLocal(s, v) => {
                    if acc_store.is_some() {
                        ok_body = false;
                    }
                    acc_store = Some((s, v));
                }
                _ => {
                    ok_body = false;
                }
            }
        }
        if !ok_body {
            continue;
        }
        let Some((acc_sym, acc_val)) = acc_store else {
            continue;
        };
        if acc_sym == iv_sym || acc_sym == limit_sym {
            continue;
        }
        if matches!(f.sym_tys.get(&acc_sym), Some(IrTy::I64 | IrTy::U64)) {
            continue;
        }

        let root = |v: VReg| -> VReg { *bcast.get(&v).unwrap_or(&v) };
        let Some(&(BinOp::Add, add_a, add_b)) = bops.get(&root(acc_val)) else {
            continue;
        };
        let (acc_v, ld_v) = if bload.get(&root(add_a)) == Some(&acc_sym) {
            (add_a, add_b)
        } else if bload.get(&root(add_b)) == Some(&acc_sym) {
            (add_b, add_a)
        } else {
            continue;
        };
        let _ = acc_v;
        let Some(&(_ld_ty, addr_v)) = ptr_loads.get(&root(ld_v)) else {
            continue;
        };
        let Some(&(BinOp::Add, p_a, p_b)) = bops.get(&root(addr_v)) else {
            continue;
        };
        let check_scaled_iv = |v: VReg| -> bool {
            let rv = root(v);
            match bops.get(&rv) {
                Some(&(BinOp::Mul, x, c)) => {
                    bload.get(&root(x)) == Some(&iv_sym) && const_vals.get(&c) == Some(&4)
                }
                Some(&(BinOp::Shl, x, c)) => {
                    bload.get(&root(x)) == Some(&iv_sym) && const_vals.get(&c) == Some(&2)
                }
                _ => false,
            }
        };
        let base_sym = if check_scaled_iv(p_b) {
            bload.get(&root(p_a)).copied()
        } else if check_scaled_iv(p_a) {
            bload.get(&root(p_b)).copied()
        } else {
            None
        };
        let Some(base_sym) = base_sym else {
            continue;
        };
        if base_sym == acc_sym || base_sym == iv_sym {
            continue;
        }

        return Some(VecI32SumLoop {
            hdr_id,
            body_id,
            step_id,
            exit_id,
            iv_sym,
            limit_sym,
            base_sym,
            acc_sym,
        });
    }
    None
}

fn emit_vec_i32_sum_loop(
    out: &mut Vec<String>,
    func_name: &str,
    vl: &VecI32SumLoop,
    local_homes: &HashMap<SymId, Loc>,
    pool: &PhysPool,
) {
    let load_home = |out: &mut Vec<String>, sym: SymId, r64: &str, r32: &str, is64: bool| {
        match local_homes[&sym] {
            Loc::Reg64(r) => {
                if is64 {
                    out.push(format!("movq {}, {}", pool.name(r, true), r64));
                } else {
                    out.push(format!("movslq {}, {}", pool.name(r, false), r64));
                }
            }
            Loc::Spill(off) => {
                if is64 {
                    out.push(format!("movq -{}(%rbp), {}", off, r64));
                } else {
                    out.push(format!("movslq -{}(%rbp), {}", off, r64));
                }
            }
        }
        let _ = r32;
    };
    let vl_lbl = format!(".Lir_{}_vsum_vec", func_name);
    let vr_lbl = format!(".Lir_{}_vsum_red", func_name);
    let sc_lbl = format!(".Lir_{}_vsum_sc", func_name);
    let dn_lbl = format!(".Lir_{}_vsum_done", func_name);

    // %rax = i, %rcx = n, %rdx = base, %esi = acc
    load_home(out, vl.iv_sym, "%rax", "%eax", false);
    load_home(out, vl.limit_sym, "%rcx", "%ecx", false);
    load_home(out, vl.base_sym, "%rdx", "%edx", true);
    load_home(out, vl.acc_sym, "%rsi", "%esi", false);
    out.push("pxor %xmm0, %xmm0".into());
    out.push("lea -3(%rcx), %rdi".into());
    out.push(format!("{}:", vl_lbl));
    out.push("cmpq %rdi, %rax".into());
    out.push(format!("jge {}", vr_lbl));
    out.push("movdqu (%rdx, %rax, 4), %xmm1".into());
    out.push("paddd %xmm1, %xmm0".into());
    out.push("addq $4, %rax".into());
    out.push(format!("jmp {}", vl_lbl));
    out.push(format!("{}:", vr_lbl));
    out.push("pshufd $0xee, %xmm0, %xmm1".into());
    out.push("paddd %xmm1, %xmm0".into());
    out.push("pshufd $0x55, %xmm0, %xmm1".into());
    out.push("paddd %xmm1, %xmm0".into());
    out.push("movd %xmm0, %edi".into());
    out.push("addl %edi, %esi".into());
    out.push(format!("{}:", sc_lbl));
    out.push("cmpq %rcx, %rax".into());
    out.push(format!("jge {}", dn_lbl));
    out.push("addl (%rdx, %rax, 4), %esi".into());
    out.push("addq $1, %rax".into());
    out.push(format!("jmp {}", sc_lbl));
    out.push(format!("{}:", dn_lbl));
    match local_homes[&vl.acc_sym] {
        Loc::Reg64(r) => out.push(format!("movl %esi, {}", pool.name(r, false))),
        Loc::Spill(off) => out.push(format!("movl %esi, -{}(%rbp)", off)),
    }
    match local_homes[&vl.iv_sym] {
        Loc::Reg64(r) => out.push(format!("movq %rax, {}", pool.name(r, true))),
        Loc::Spill(off) => out.push(format!("movq %rax, -{}(%rbp)", off)),
    }
    out.push(format!("jmp {}", lbl(func_name, vl.exit_id)));
}
