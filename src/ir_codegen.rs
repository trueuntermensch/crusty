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
        let mut names64: Vec<&'static str> = CALLEE_64.to_vec();
        let mut names32: Vec<&'static str> = CALLEE_32.to_vec();
        let callee_count = names64.len();
        if !has_calls {
            names64.extend_from_slice(&SCRATCH_LEAF_64);
            names32.extend_from_slice(&SCRATCH_LEAF_32);
        }
        Self {
            names64,
            names32,
            callee_count,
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
        idx < self.callee_count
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
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    let pool = PhysPool::new(f.has_calls);

    // 1. Collect global constant & string definitions (vregs are single-def).
    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];
    let mut sym_uses: HashMap<SymId, usize> = HashMap::new();

    for blk in &f.blocks {
        for inst in &blk.insts {
            match &inst.op {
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
        for (&lv, _) in &live_loads {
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
                            fused_cmp_for_term.insert(c, (op, a, b, cmp_ty));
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
                        BinOp::Add
                            | BinOp::Sub
                            | BinOp::BitAnd
                            | BinOp::BitOr
                            | BinOp::BitXor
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

    // 4. Allocate homes for materialized vregs.
    let mut vlocs: Vec<VLoc> = vec![VLoc::Const(0); f.vreg_tys.len()];
    let mut vreg_pool_start = next_reg;
    let _ = &mut vreg_pool_start;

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
            vlocs[v] = VLoc::Home(loc);
        }
    }

    used_callee.sort_unstable();
    used_callee.dedup();

    // 5. Compute aligned stack frame size.
    let raw_spill = (next_spill - 8).max(0) as usize;
    let callee_bytes = used_callee.len() * 8;
    let total = raw_spill + callee_bytes;
    let pad = if total % 16 != 0 { 16 - (total % 16) } else { 0 };
    let spill_frame = raw_spill + pad;

    // 6. Emit prologue.
    let mut out: Vec<String> = Vec::with_capacity(64);
    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));
    out.push("pushq %rbp".into());
    out.push("movq %rsp, %rbp".into());
    for &r in &used_callee {
        out.push(format!("pushq {}", pool.name(r, true)));
    }
    if spill_frame > 0 {
        out.push(format!("subq ${}, %rsp", spill_frame));
    }

    // Move incoming params into their local homes.
    for (pi, &sym) in f.params.iter().enumerate() {
        let ty = f.sym_tys.get(&sym).copied().unwrap_or(IrTy::I32);
        let is64 = ty.is_64();
        let src = if is64 { ARG_REGS_64[pi] } else { ARG_REGS_32[pi] };
        let dst_loc = local_homes[&sym];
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
        out.push("popq %rbp".into());
        out.push("ret".into());
    };

    // Helpers for loading/storing operands.
    let load_val = |out: &mut Vec<String>, v: VReg, dst_reg64: &str, dst_reg32: &str, is64: bool| {
        let dst = if is64 { dst_reg64 } else { dst_reg32 };
        match &vlocs[v] {
            VLoc::Const(c) => {
                if *c == 0 {
                    out.push(format!("xorl {}, {}", dst_reg32, dst_reg32));
                } else if is64 && !fits_i32(*c) {
                    out.push(format!("movabsq ${}, {}", c, dst_reg64));
                } else {
                    out.push(format!("{} ${}, {}", if is64 { "movq" } else { "movl" }, c, dst));
                }
            }
            VLoc::StrLabel(l) => {
                out.push(format!("leaq {}(%rip), {}", l, dst_reg64));
            }
            VLoc::LocalAlias(sym) => match local_homes[sym] {
                Loc::Reg64(r) => {
                    let src = pool.name(r, is64);
                    if src != dst {
                        out.push(format!("{} {}, {}", if is64 { "movq" } else { "movl" }, src, dst));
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
                    out.push(format!("{} {}, {}", if is64 { "movq" } else { "movl" }, src, dst));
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
                    out.push(format!("{} {}, {}", if is64 { "movq" } else { "movl" }, src, dst));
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
        if bi > 0 {
            out.push(format!("{}:", lbl(&f.name, blk.id)));
        }
        let mut ii = 0usize;
        while ii < blk.insts.len() {
            let inst = &blk.insts[ii];
            let is64 = inst.ty.is_64();

            // Check fused BinOp + StoreLocal.
            if let Some(d) = inst.dst {
                if fused_store_binops.contains(&d) && ii + 1 < blk.insts.len() {
                    if let (
                        IrOp::BinOp(op, _a, b),
                        IrOp::StoreLocal(sym, _),
                    ) = (&inst.op, &blk.insts[ii + 1].op)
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
                                let Loc::Reg64(br) = local_homes[bsym] else { unreachable!() };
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
                if fused_cmp_for_term.contains_key(&d)
                    || matches!(
                        vlocs[d],
                        VLoc::Const(_) | VLoc::StrLabel(_) | VLoc::LocalAlias(_)
                    )
                    || use_count[d] == 0
                {
                    if !matches!(inst.op, IrOp::Call { .. }) {
                        ii += 1;
                        continue;
                    }
                }
            }

            match &inst.op {
                IrOp::Const(_) | IrOp::Str(_) => {}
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
                        (VLoc::LocalAlias(ssym), Loc::Reg64(dr)) => {
                            match local_homes[ssym] {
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
                            }
                        }
                        _ => {
                            load_val(&mut out, *v, "%rax", "%eax", is64);
                            store_loc(&mut out, dloc, "%rax", "%eax", is64);
                        }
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
                            if to64 && !from.is_64() {
                                load_val(&mut out, *s, "%rax", "%eax", false);
                                if from.is_signed() {
                                    out.push("movslq %eax, %rax".into());
                                }
                                // unsigned 32->64 is already zero-extended by writing %eax.
                                store_loc(&mut out, dloc, "%rax", "%eax", true);
                            } else {
                                load_val(&mut out, *s, "%rax", "%eax", to64);
                                store_loc(&mut out, dloc, "%rax", "%eax", to64);
                            }
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let VLoc::Home(dloc) = vlocs[d] {
                            load_val(&mut out, *s, "%rax", "%eax", is64);
                            match op {
                                UnOp::Neg => out.push(if is64 { "negq %rax" } else { "negl %eax" }.into()),
                                UnOp::BitNot => out.push(if is64 { "notq %rax" } else { "notl %eax" }.into()),
                                UnOp::Not => {
                                    out.push(if is64 { "testq %rax, %rax" } else { "testl %eax, %eax" }.into());
                                    out.push("sete %al".into());
                                    out.push("movzbl %al, %eax".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "%rax", "%eax", is64);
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
                                let target64 = direct_reg.map(|r| pool.name(r, true)).unwrap_or("%rax");
                                let target32 = direct_reg.map(|r| pool.name(r, false)).unwrap_or("%eax");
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
                                let target64 = direct_reg.map(|r| pool.name(r, true)).unwrap_or("%rax");
                                let target32 = direct_reg.map(|r| pool.name(r, false)).unwrap_or("%eax");
                                let tname = if o64 { target64 } else { target32 };
                                load_val(&mut out, *a, target64, target32, o64);
                                match &vlocs[*b] {
                                    VLoc::Const(c) if fits_i32(*c) => {
                                        out.push(format!("{} ${}, {}", mn, c, tname));
                                    }
                                    VLoc::LocalAlias(bsym)
                                        if matches!(local_homes[bsym], Loc::Reg64(_)) =>
                                    {
                                        let Loc::Reg64(br) = local_homes[bsym] else { unreachable!() };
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
                    for (ai, &av) in args.iter().enumerate() {
                        let aty = f.vreg_tys[av];
                        let a64 = aty.is_64();
                        load_val(&mut out, av, ARG_REGS_64[ai], ARG_REGS_32[ai], a64);
                    }
                    if *varargs {
                        out.push("xorl %eax, %eax".into());
                    }
                    out.push(format!("call {}@PLT", name));
                    if !*ret_void {
                        if let Some(d) = inst.dst {
                            if let VLoc::Home(dloc) = vlocs[d] {
                                store_loc(&mut out, dloc, "%rax", "%eax", is64);
                            }
                        }
                    }
                }
            }
            ii += 1;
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
                        if o64 { "%rax" } else { "%eax" }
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
                        VLoc::LocalAlias(sym)
                            if matches!(local_homes[sym], Loc::Reg64(_)) =>
                        {
                            let Loc::Reg64(r) = local_homes[sym] else { unreachable!() };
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
                    let c64 = f.vreg_tys[*c].is_64();
                    load_val(&mut out, *c, "%rax", "%eax", c64);
                    out.push(if c64 { "testq %rax, %rax" } else { "testl %eax, %eax" }.into());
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
        IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::StoreLocal(_, s) => *s == v,
        IrOp::BinOp(_, a, b) => *a == v || *b == v,
        IrOp::Call { args, .. } => args.contains(&v),
        IrOp::Const(_) | IrOp::Str(_) | IrOp::LoadLocal(_) => false,
    }
}
