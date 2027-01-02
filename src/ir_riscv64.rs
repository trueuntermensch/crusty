//! Native RISC-V64 (LP64D) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses caller-saved `t3..t6` first in leaf functions and callee-saved
//! `s1..s11` across calls, with stack spill fallback off `s0` (`fp`).

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 11] = [
    "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11",
];
const LEAF_REGS: [&str; 4] = ["t3", "t4", "t5", "t6"]; // t0/t1/t2 reserved as temps

#[derive(Clone, Copy)]
enum Loc {
    Reg(&'static str), // reg_name
    Spill(i32),        // negative offset from s0 (below saved regs)
}

fn emit_li(out: &mut Vec<String>, dst: &str, v: i64) {
    out.push(format!("li {}, {}", dst, v));
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if dst != r {
                out.push(format!("mv {}, {}", dst, r));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-2048..=2047).contains(&total) {
                out.push(format!("ld {}, {}(s0)", dst, total));
            } else {
                emit_li(out, "t2", total as i64);
                out.push("add t2, s0, t2".into());
                out.push(format!("ld {}, 0(t2)", dst));
            }
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if src != r {
                out.push(format!("mv {}, {}", r, src));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-2048..=2047).contains(&total) {
                out.push(format!("sd {}, {}(s0)", src, total));
            } else {
                emit_li(out, "t2", total as i64);
                out.push("add t2, s0, t2".into());
                out.push(format!("sd {}, 0(t2)", src));
            }
        }
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

fn try_emit_rvv_reduction(f: &IrFunc) -> Option<Vec<String>> {
    if f.has_calls
        || f.blocks.len() < 3
        || f.params.len() != 2
        || !matches!(f.ret_ty, Some(IrTy::I32 | IrTy::U32))
    {
        return None;
    }
    let p_ty = f.sym_tys.get(&f.params[0]).copied()?;
    let n_ty = f.sym_tys.get(&f.params[1]).copied()?;
    if !p_ty.is_64() || n_ty != IrTy::I32 {
        return None;
    }
    let mut load_dst: Option<VReg> = None;
    let mut load_count = 0usize;
    let mut has_lt = false;
    let mut has_loop_back = false;
    let mut red_op: Option<BinOp> = None;
    for (bi, blk) in f.blocks.iter().enumerate() {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::StorePtr(..) | IrOp::Call { .. } => return None,
                IrOp::LoadPtr(ty, _) => {
                    if !matches!(ty, IrTy::I32 | IrTy::U32) {
                        return None;
                    }
                    load_dst = inst.dst;
                    load_count += 1;
                }
                IrOp::BinOp(BinOp::Lt, _, _) => has_lt = true,
                IrOp::BinOp(
                    op @ (BinOp::Add | BinOp::BitXor | BinOp::BitAnd | BinOp::BitOr),
                    a,
                    b,
                ) => {
                    if let Some(ld) = load_dst {
                        if *a == ld || *b == ld {
                            red_op = Some(*op);
                        }
                    }
                }
                IrOp::BinOp(op, _, _)
                    if !matches!(op, BinOp::Add | BinOp::Shl | BinOp::Mul | BinOp::Lt) =>
                {
                    return None;
                }
                _ => {}
            }
        }
        match blk.term {
            IrTerm::Jump(t) if t <= bi => has_loop_back = true,
            IrTerm::Branch(_, t, e) if t <= bi || e <= bi => has_loop_back = true,
            _ => {}
        }
    }
    let op = red_op?;
    if !has_lt || !has_loop_back || load_count != 1 {
        return None;
    }
    let init_val = match op {
        BinOp::BitAnd => -1i64,
        _ => 0i64,
    };
    let vred_ins = match op {
        BinOp::Add => "vredsum.vs",
        BinOp::BitXor => "vredxor.vs",
        BinOp::BitAnd => "vredand.vs",
        BinOp::BitOr => "vredor.vs",
        _ => return None,
    };
    let mut out = Vec::new();
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));
    out.push(format!("li t0, {}", init_val));
    out.push("vsetivli zero, 1, e32, m1, ta, ma".into());
    out.push("vmv.s.x v0, t0".into());
    out.push(format!("blez a1, .Lrvv_done_{}", f.name));
    out.push(format!(".Lrvv_loop_{}:", f.name));
    out.push("vsetvli t1, a1, e32, m1, ta, ma".into());
    out.push("vle32.v v1, (a0)".into());
    out.push(format!("{} v0, v1, v0", vred_ins));
    out.push("slli t2, t1, 2".into());
    out.push("add a0, a0, t2".into());
    out.push("sub a1, a1, t1".into());
    out.push(format!("bnez a1, .Lrvv_loop_{}", f.name));
    out.push(format!(".Lrvv_done_{}:", f.name));
    out.push("vmv.x.s a0, v0".into());
    out.push("sext.w a0, a0".into());
    out.push("ret".into());
    out.push(format!(".size {}, .-{}", f.name, f.name));
    Some(out)
}

pub fn emit_riscv64(
    f: &IrFunc,
    _pic: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    let mut out = Vec::new();
    if std::env::var_os("CRUSTY_RVV").is_some() {
        if let Some(rvv) = try_emit_rvv_reduction(f) {
            return rvv;
        }
    }
    let pool: Vec<(&'static str, bool)> = if !f.has_calls {
        let mut v: Vec<(&'static str, bool)> = LEAF_REGS.iter().map(|&r| (r, false)).collect();
        v.extend(CALLEE_REGS.iter().map(|&r| (r, true)));
        v
    } else {
        CALLEE_REGS.iter().map(|&r| (r, true)).collect()
    };

    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];
    let mut local_syms: Vec<SymId> = f.params.clone();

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
                        str_labels.insert(d, gen_str(bytes));
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if !local_syms.contains(sym) {
                        local_syms.push(*sym);
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if !local_syms.contains(sym) {
                        local_syms.push(*sym);
                    }
                    use_count[*v] += 1;
                }
                IrOp::Alloca(_) => {}
                IrOp::Select(c, t, e) => {
                    use_count[*c] += 1;
                    use_count[*t] += 1;
                    use_count[*e] += 1;
                }
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::LoadPtr(_, s) => {
                    use_count[*s] += 1;
                }
                IrOp::StorePtr(_, a, b) | IrOp::BinOp(_, a, b) => {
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
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => use_count[c] += 1,
            _ => {}
        }
    }

    // Fused compare-for-branch
    let mut fused_cmp: HashMap<VReg, (BinOp, VReg, VReg, bool)> = HashMap::new();
    for blk in &f.blocks {
        if let IrTerm::Branch(c, _, _) = blk.term {
            if use_count[c] == 1 {
                if let Some(inst) = blk.insts.iter().rev().find(|i| i.dst == Some(c)) {
                    if let IrOp::BinOp(op, a, b) = inst.op {
                        if matches!(
                            op,
                            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                        ) {
                            fused_cmp.insert(c, (op, a, b, f.vreg_tys[a].is_signed()));
                        }
                    }
                }
            }
        }
    }

    let mut homes: HashMap<SymId, Loc> = HashMap::new();
    let mut vhomes: Vec<Option<Loc>> = vec![None; f.vreg_tys.len()];
    let mut next_reg = 0usize;
    let mut spill_off = 0i32;

    for sym in local_syms {
        if next_reg < pool.len() {
            let (r, _c) = pool[next_reg];
            homes.insert(sym, Loc::Reg(r));
            next_reg += 1;
        } else {
            spill_off -= 8;
            homes.insert(sym, Loc::Spill(spill_off));
        }
    }
    for v in 0..f.vreg_tys.len() {
        if const_vals.contains_key(&v) || str_labels.contains_key(&v) || fused_cmp.contains_key(&v)
        {
            continue;
        }
        if use_count[v] == 0 {
            continue;
        }
        if next_reg < pool.len() {
            let (r, _c) = pool[next_reg];
            vhomes[v] = Some(Loc::Reg(r));
            next_reg += 1;
        } else {
            spill_off -= 8;
            vhomes[v] = Some(Loc::Spill(spill_off));
        }
    }

    let mut saved_callee: Vec<&'static str> = Vec::new();
    for &(r, is_c) in &pool[..next_reg.min(pool.len())] {
        if is_c && !saved_callee.contains(&r) {
            saved_callee.push(r);
        }
    }

    let need_frame = f.has_calls || spill_off < 0 || !saved_callee.is_empty();
    let save_bytes = if need_frame {
        (2 + saved_callee.len()) * 8 // ra + s0 + saved_callee
    } else {
        0
    };
    let spill_bytes = (-spill_off) as usize;
    let frame = (save_bytes + spill_bytes).div_ceil(16) * 16;
    let spill_base = -((2 + saved_callee.len()) as i32 * 8);

    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));

    if frame > 0 {
        if frame <= 2048 {
            out.push(format!("addi sp, sp, -{}", frame));
        } else {
            emit_li(&mut out, "t0", -(frame as i64));
            out.push("add sp, sp, t0".into());
        }
        out.push(format!("sd ra, {}(sp)", frame - 8));
        out.push(format!("sd s0, {}(sp)", frame - 16));
        for (i, &r) in saved_callee.iter().enumerate() {
            out.push(format!("sd {}, {}(sp)", r, frame - 24 - i * 8));
        }
        if frame <= 2047 {
            out.push(format!("addi s0, sp, {}", frame));
        } else {
            emit_li(&mut out, "t0", frame as i64);
            out.push("add s0, sp, t0".into());
        }
    }

    let arg_regs = ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7"];
    for (pi, &psym) in f.params.iter().enumerate() {
        if let Some(&loc) = homes.get(&psym) {
            if pi < arg_regs.len() {
                store_loc(&mut out, loc, arg_regs[pi], spill_base);
            } else {
                let caller_off = ((pi - arg_regs.len()) * 8) as i32;
                out.push(format!("ld t0, {}(s0)", caller_off));
                store_loc(&mut out, loc, "t0", spill_base);
            }
        }
    }

    let load_v = |out: &mut Vec<String>, v: VReg, dst: &str| {
        if let Some(&c) = const_vals.get(&v) {
            emit_li(out, dst, c);
        } else if let Some(l) = str_labels.get(&v) {
            out.push(format!("la {}, {}", dst, l));
        } else if let Some(loc) = vhomes[v] {
            load_loc(out, loc, dst, spill_base);
        }
    };

    let emit_epilogue = |out: &mut Vec<String>| {
        if frame > 0 {
            for (i, &r) in saved_callee.iter().enumerate() {
                out.push(format!("ld {}, {}(sp)", r, frame - 24 - i * 8));
            }
            out.push(format!("ld s0, {}(sp)", frame - 16));
            out.push(format!("ld ra, {}(sp)", frame - 8));
            if frame <= 2047 {
                out.push(format!("addi sp, sp, {}", frame));
            } else {
                emit_li(out, "t0", frame as i64);
                out.push("add sp, sp, t0".into());
            }
        }
        out.push("ret".into());
    };

    for (bi, blk) in f.blocks.iter().enumerate() {
        if bi > 0 {
            out.push(format!("{}:", lbl(&f.name, bi)));
        }
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if matches!(inst.op, IrOp::Const(_) | IrOp::Str(_)) || fused_cmp.contains_key(&d) {
                    continue;
                }
            }
            match &inst.op {
                IrOp::Const(_) | IrOp::Str(_) | IrOp::Phi(_) => {}
                IrOp::Copy(s) => {
                    if let Some(d) = inst.dst {
                        if let Some(loc) = vhomes[d] {
                            load_v(&mut out, *s, "t0");
                            store_loc(&mut out, loc, "t0", spill_base);
                        }
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&sloc), Some(dloc)) = (homes.get(sym), vhomes[d]) {
                            load_loc(&mut out, sloc, "t0", spill_base);
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if let Some(&loc) = homes.get(sym) {
                        load_v(&mut out, *v, "t0");
                        store_loc(&mut out, loc, "t0", spill_base);
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *c, "t0");
                            load_v(&mut out, *t, "t1");
                            load_v(&mut out, *e, "t2");
                            out.push("snez t0, t0".into());
                            out.push("neg t0, t0".into());
                            out.push("and t1, t1, t0".into());
                            out.push("not t0, t0".into());
                            out.push("and t2, t2, t0".into());
                            out.push("or t0, t1, t2".into());
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *p, "t0");
                            let mn = match ty {
                                IrTy::I8 => "lb",
                                IrTy::U8 => "lbu",
                                IrTy::I16 => "lh",
                                IrTy::U16 => "lhu",
                                IrTy::I32 => "lw",
                                IrTy::U32 | IrTy::F32 => "lwu",
                                IrTy::I64 | IrTy::U64 | IrTy::F64 => "ld",
                            };
                            out.push(format!("{} t0, 0(t0)", mn));
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_v(&mut out, *p, "t0");
                    load_v(&mut out, *v, "t1");
                    let mn = match ty {
                        IrTy::I8 | IrTy::U8 => "sb",
                        IrTy::I16 | IrTy::U16 => "sh",
                        IrTy::I32 | IrTy::U32 | IrTy::F32 => "sw",
                        IrTy::I64 | IrTy::U64 | IrTy::F64 => "sd",
                    };
                    out.push(format!("{} t1, 0(t0)", mn));
                }
                IrOp::Cast(dst_ty, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "t0");
                            match dst_ty {
                                IrTy::I8 => {
                                    out.push("slli t0, t0, 56".into());
                                    out.push("srai t0, t0, 56".into());
                                }
                                IrTy::U8 => out.push("andi t0, t0, 255".into()),
                                IrTy::I16 => {
                                    out.push("slli t0, t0, 48".into());
                                    out.push("srai t0, t0, 48".into());
                                }
                                IrTy::U16 => {
                                    out.push("slli t0, t0, 48".into());
                                    out.push("srli t0, t0, 48".into());
                                }
                                IrTy::I32 => out.push("sext.w t0, t0".into()),
                                IrTy::U32 => {
                                    out.push("slli t0, t0, 32".into());
                                    out.push("srli t0, t0, 32".into());
                                }
                                IrTy::I64 | IrTy::U64 | IrTy::F32 | IrTy::F64 => {}
                            }
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "t0");
                            let is32 = !f.vreg_tys[d].is_64();
                            match op {
                                UnOp::Neg => {
                                    out.push(if is32 { "negw t0, t0" } else { "neg t0, t0" }.into())
                                }
                                UnOp::BitNot => out.push("not t0, t0".into()),
                                UnOp::Not => out.push("seqz t0, t0".into()),
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            let ty = f.vreg_tys[*a];
                            let is64 = ty.is_64();
                            let signed = ty.is_signed();
                            load_v(&mut out, *a, "t0");
                            load_v(&mut out, *b, "t1");
                            let w = if is64 { "" } else { "w" };
                            match op {
                                BinOp::Add => out.push(format!("add{} t0, t0, t1", w)),
                                BinOp::Sub => out.push(format!("sub{} t0, t0, t1", w)),
                                BinOp::Mul => out.push(format!("mul{} t0, t0, t1", w)),
                                BinOp::Div => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "div",
                                        (true, false) => "divu",
                                        (false, true) => "divw",
                                        (false, false) => "divuw",
                                    };
                                    out.push(format!("{} t0, t0, t1", mn));
                                }
                                BinOp::Mod => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "rem",
                                        (true, false) => "remu",
                                        (false, true) => "remw",
                                        (false, false) => "remuw",
                                    };
                                    out.push(format!("{} t0, t0, t1", mn));
                                }
                                BinOp::BitAnd => out.push("and t0, t0, t1".into()),
                                BinOp::BitOr => out.push("or t0, t0, t1".into()),
                                BinOp::BitXor => out.push("xor t0, t0, t1".into()),
                                BinOp::Shl => out.push(format!("sll{} t0, t0, t1", w)),
                                BinOp::Shr => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "sra",
                                        (true, false) => "srl",
                                        (false, true) => "sraw",
                                        (false, false) => "srlw",
                                    };
                                    out.push(format!("{} t0, t0, t1", mn));
                                }
                                BinOp::Eq => {
                                    out.push("xor t0, t0, t1".into());
                                    out.push("seqz t0, t0".into());
                                }
                                BinOp::Ne => {
                                    out.push("xor t0, t0, t1".into());
                                    out.push("snez t0, t0".into());
                                }
                                BinOp::Lt => {
                                    out.push(format!(
                                        "{} t0, t0, t1",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                }
                                BinOp::Gt => {
                                    out.push(format!(
                                        "{} t0, t1, t0",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                }
                                BinOp::Le => {
                                    out.push(format!(
                                        "{} t0, t1, t0",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                    out.push("xori t0, t0, 1".into());
                                }
                                BinOp::Ge => {
                                    out.push(format!(
                                        "{} t0, t0, t1",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                    out.push("xori t0, t0, 1".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "t0", spill_base);
                        }
                    }
                }
                IrOp::Call { name, args, .. } => {
                    let extra = args.len().saturating_sub(8);
                    let stack_push = (extra * 8).div_ceil(16) * 16;
                    if stack_push > 0 {
                        out.push(format!("addi sp, sp, -{}", stack_push));
                        for (ei, &arg) in args[8..].iter().enumerate() {
                            load_v(&mut out, arg, "t0");
                            out.push(format!("sd t0, {}(sp)", ei * 8));
                        }
                    }
                    for (ai, &arg) in args.iter().take(8).enumerate() {
                        load_v(&mut out, arg, arg_regs[ai]);
                    }
                    out.push(format!("call {}", name));
                    if stack_push > 0 {
                        out.push(format!("addi sp, sp, {}", stack_push));
                    }
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            store_loc(&mut out, dloc, "a0", spill_base);
                        }
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Jump(target) => {
                if target != bi + 1 {
                    out.push(format!("j {}", lbl(&f.name, target)));
                }
            }
            IrTerm::Branch(cond, t_blk, f_blk) => {
                if let Some(&(op, a, b, signed)) = fused_cmp.get(&cond) {
                    load_v(&mut out, a, "t0");
                    load_v(&mut out, b, "t1");
                    let b_op = match (op, signed) {
                        (BinOp::Eq, _) => "beq t0, t1,",
                        (BinOp::Ne, _) => "bne t0, t1,",
                        (BinOp::Lt, true) => "blt t0, t1,",
                        (BinOp::Lt, false) => "bltu t0, t1,",
                        (BinOp::Ge, true) => "bge t0, t1,",
                        (BinOp::Ge, false) => "bgeu t0, t1,",
                        (BinOp::Gt, true) => "blt t1, t0,",
                        (BinOp::Gt, false) => "bltu t1, t0,",
                        (BinOp::Le, true) => "bge t1, t0,",
                        (BinOp::Le, false) => "bgeu t1, t0,",
                        _ => "bne t0, t1,",
                    };
                    out.push(format!("{} {}", b_op, lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("j {}", lbl(&f.name, f_blk)));
                    }
                } else {
                    load_v(&mut out, cond, "t0");
                    out.push(format!("bnez t0, {}", lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("j {}", lbl(&f.name, f_blk)));
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                load_v(&mut out, v, "a0");
                emit_epilogue(&mut out);
            }
            IrTerm::Return(None) => {
                emit_epilogue(&mut out);
            }
            IrTerm::Unreachable => {}
        }
    }
    out.push(format!(".size {}, .-{}", f.name, f.name));
    out
}
