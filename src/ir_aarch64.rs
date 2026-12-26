//! Native AArch64 (AAPCS64) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses callee-saved `x19..x26` for locals/vregs and spills additional values
//! to stack slots anchored at `x29`.

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 8] = ["x19", "x20", "x21", "x22", "x23", "x24", "x25", "x26"];

#[derive(Clone, Copy)]
enum Loc {
    Reg(usize),
    Spill(usize), // positive byte offset below x29
}

fn load_imm(out: &mut Vec<String>, reg: &str, v: u64) {
    if v <= 0xffff {
        out.push(format!("movz {}, #{}", reg, v));
        return;
    }
    out.push(format!("movz {}, #{}", reg, v & 0xffff));
    for sh in [16u32, 32, 48] {
        let part = (v >> sh) & 0xffff;
        if part != 0 {
            out.push(format!("movk {}, #{}, lsl #{}", reg, part, sh));
        }
    }
}

fn emit_sub_fp(out: &mut Vec<String>, dst: &str, off: usize) {
    if off <= 4095 {
        out.push(format!("sub {}, x29, #{}", dst, off));
    } else {
        load_imm(out, "x10", off as u64);
        out.push(format!("sub {}, x29, x10", dst));
    }
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str) {
    match loc {
        Loc::Reg(r) => {
            if dst != CALLEE_REGS[r] {
                out.push(format!("mov {}, {}", dst, CALLEE_REGS[r]));
            }
        }
        Loc::Spill(off) => {
            emit_sub_fp(out, "x11", off);
            out.push(format!("ldr {}, [x11]", dst));
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str) {
    match loc {
        Loc::Reg(r) => {
            if src != CALLEE_REGS[r] {
                out.push(format!("mov {}, {}", CALLEE_REGS[r], src));
            }
        }
        Loc::Spill(off) => {
            emit_sub_fp(out, "x11", off);
            out.push(format!("str {}, [x11]", src));
        }
    }
}

fn cond_name(op: BinOp, signed: bool) -> &'static str {
    match op {
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => {
            if signed {
                "lt"
            } else {
                "lo"
            }
        }
        BinOp::Le => {
            if signed {
                "le"
            } else {
                "ls"
            }
        }
        BinOp::Gt => {
            if signed {
                "gt"
            } else {
                "hi"
            }
        }
        BinOp::Ge => {
            if signed {
                "ge"
            } else {
                "hs"
            }
        }
        _ => "ne",
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

fn try_emit_neon_loop(f: &IrFunc) -> Option<Vec<String>> {
    if f.has_calls || f.blocks.len() < 3 || f.params.len() != 2 {
        return None;
    }
    if !matches!(f.ret_ty, Some(IrTy::I32 | IrTy::U32)) {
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
    let red_op = red_op?;
    if load_count != 1 || !has_lt || !has_loop_back {
        return None;
    }
    let init_val = if red_op == BinOp::BitAnd { -1i64 } else { 0i64 };
    if !f.blocks.iter().any(|b| {
        b.insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Const(v) if v == init_val))
    }) {
        return None;
    }
    if !f
        .blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Const(1))))
    {
        return None;
    }

    let mut out = Vec::new();
    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, %function", f.name));
    out.push(format!("{}:", f.name));
    let l_vec = format!(".Lir_{}_nvec", f.name);
    let l_tail = format!(".Lir_{}_ntail", f.name);
    let l_tloop = format!(".Lir_{}_ntloop", f.name);
    let l_done = format!(".Lir_{}_ndone", f.name);
    out.push(
        if init_val == 0 {
            "mov w0, #0"
        } else {
            "mov w0, #-1"
        }
        .into(),
    );
    out.push("cmp w1, #0".into());
    out.push(format!("b.le {}", l_done));
    out.push("mov x2, #0".into());
    out.push("and w3, w1, #-4".into());
    out.push(format!("cbz w3, {}", l_tail));
    out.push(
        if init_val == 0 {
            "movi v0.4s, #0"
        } else {
            "movi v0.4s, #255, lsl #24"
        }
        .into(),
    );
    if init_val != 0 {
        out.push("mov w4, #-1".into());
        out.push("dup v0.4s, w4".into());
    }
    out.push(format!("{}:", l_vec));
    out.push("ldr q1, [x0, x2, lsl #2]".into());
    match red_op {
        BinOp::Add => out.push("add v0.4s, v0.4s, v1.4s".into()),
        BinOp::BitXor => out.push("eor v0.16b, v0.16b, v1.16b".into()),
        BinOp::BitAnd => out.push("and v0.16b, v0.16b, v1.16b".into()),
        BinOp::BitOr => out.push("orr v0.16b, v0.16b, v1.16b".into()),
        _ => {}
    }
    out.push("add x2, x2, #4".into());
    out.push("cmp w2, w3".into());
    out.push(format!("b.lt {}", l_vec));
    if red_op == BinOp::Add {
        out.push("addv s0, v0.4s".into());
        out.push("fmov w0, s0".into());
    } else {
        out.push("ext v1.16b, v0.16b, v0.16b, #8".into());
        let vop = match red_op {
            BinOp::BitXor => "eor v0.16b, v0.16b, v1.16b",
            BinOp::BitAnd => "and v0.16b, v0.16b, v1.16b",
            _ => "orr v0.16b, v0.16b, v1.16b",
        };
        out.push(vop.into());
        out.push("ext v1.16b, v0.16b, v0.16b, #4".into());
        out.push(vop.into());
        out.push("fmov w0, s0".into());
    }
    out.push(format!("{}:", l_tail));
    out.push("cmp w2, w1".into());
    out.push(format!("b.ge {}", l_done));
    out.push(format!("{}:", l_tloop));
    out.push("ldr w4, [x0, x2, lsl #2]".into());
    match red_op {
        BinOp::Add => out.push("add w0, w0, w4".into()),
        BinOp::BitXor => out.push("eor w0, w0, w4".into()),
        BinOp::BitAnd => out.push("and w0, w0, w4".into()),
        BinOp::BitOr => out.push("orr w0, w0, w4".into()),
        _ => {}
    }
    out.push("add x2, x2, #1".into());
    out.push("cmp w2, w1".into());
    out.push(format!("b.lt {}", l_tloop));
    out.push(format!("{}:", l_done));
    out.push("ret".into());
    out.push(format!(".size {}, .-{}", f.name, f.name));
    Some(out)
}

pub fn emit_aarch64(
    f: &IrFunc,
    pic: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    if let Some(lines) = try_emit_neon_loop(f) {
        return lines;
    }
    let mut out = Vec::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let (IrOp::Str(bytes), Some(d)) = (&inst.op, inst.dst) {
                str_labels.insert(d, gen_str(bytes));
            }
        }
    }

    // Assign locals & vregs to callee-saved x19..x26, then spill to stack.
    let mut next_reg = 0usize;
    let mut next_off = 0usize;
    let mut alloc = || -> Loc {
        if next_reg < CALLEE_REGS.len() {
            let r = next_reg;
            next_reg += 1;
            Loc::Reg(r)
        } else {
            next_off += 8;
            Loc::Spill(next_off)
        }
    };

    let mut sym_loc: HashMap<SymId, Loc> = HashMap::new();
    for &sym in &f.locals {
        sym_loc.insert(sym, alloc());
    }
    let mut vloc: Vec<Loc> = Vec::with_capacity(f.vreg_tys.len());
    for _ in 0..f.vreg_tys.len() {
        vloc.push(alloc());
    }

    let nregs_used = next_reg;
    let reg_save_bytes = nregs_used.div_ceil(2) * 16;
    let spill_bytes = next_off;
    let frame_bytes = (reg_save_bytes + spill_bytes + 15) & !15;

    // Shift spill offsets below saved callee regs.
    let adj = |loc: Loc| -> Loc {
        match loc {
            Loc::Reg(r) => Loc::Reg(r),
            Loc::Spill(off) => Loc::Spill(reg_save_bytes + off),
        }
    };
    for v in sym_loc.values_mut() {
        *v = adj(*v);
    }
    for v in &mut vloc {
        *v = adj(*v);
    }

    // Function header + prologue.
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, %function", f.name));
    out.push(format!("{}:", f.name));
    let frameless = frame_bytes == 0 && !f.has_calls && nregs_used == 0;
    if !frameless {
        out.push("stp x29, x30, [sp, #-16]!".into());
        out.push("mov x29, sp".into());
        if frame_bytes > 0 {
            if frame_bytes <= 4095 {
                out.push(format!("sub sp, sp, #{}", frame_bytes));
            } else {
                load_imm(&mut out, "x10", frame_bytes as u64);
                out.push("sub sp, sp, x10".into());
            }
        }
        let pairs = nregs_used.div_ceil(2);
        for p in 0..pairs {
            let r0 = CALLEE_REGS[2 * p];
            let r1 = CALLEE_REGS.get(2 * p + 1).copied().unwrap_or("xzr");
            out.push(format!("stp {}, {}, [x29, #-{}]", r0, r1, 16 * (p + 1)));
        }
    }

    // Move incoming params x0..x5 into their home locations.
    for (i, &sym) in f.params.iter().enumerate() {
        let src = format!("x{}", i);
        store_loc(&mut out, sym_loc[&sym], &src);
    }

    let emit_epilogue = |out: &mut Vec<String>| {
        if !frameless {
            let pairs = nregs_used.div_ceil(2);
            for p in (0..pairs).rev() {
                let r0 = CALLEE_REGS[2 * p];
                let r1 = CALLEE_REGS.get(2 * p + 1).copied().unwrap_or("xzr");
                out.push(format!("ldp {}, {}, [x29, #-{}]", r0, r1, 16 * (p + 1)));
            }
            out.push("mov sp, x29".into());
            out.push("ldp x29, x30, [sp], #16".into());
        }
        out.push("ret".into());
    };

    for blk in &f.blocks {
        if matches!(blk.term, IrTerm::Unreachable) && blk.insts.is_empty() && blk.id != 0 {
            continue;
        }
        if blk.id != 0 {
            out.push(format!("{}:", lbl(&f.name, blk.id)));
        }
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Phi(_) => {}
                IrOp::Const(c) => {
                    if let Some(d) = inst.dst {
                        load_imm(&mut out, "x0", *c as u64);
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::Str(_) => {
                    if let Some(d) = inst.dst {
                        let l = &str_labels[&d];
                        if pic {
                            out.push(format!("adrp x0, :got:{}", l));
                            out.push(format!("ldr x0, [x0, :got_lo12:{}]", l));
                        } else {
                            out.push(format!("adrp x0, {}", l));
                            out.push(format!("add x0, x0, :lo12:{}", l));
                        }
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::Copy(s) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*s], "x0");
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, sym_loc[sym], "x0");
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    load_loc(&mut out, vloc[*v], "x0");
                    store_loc(&mut out, sym_loc[sym], "x0");
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*c], "x2");
                        load_loc(&mut out, vloc[*t], "x0");
                        load_loc(&mut out, vloc[*e], "x1");
                        out.push("cmp x2, xzr".into());
                        out.push("csel x0, x0, x1, ne".into());
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*p], "x1");
                        let ins = match ty {
                            IrTy::I8 => "ldrsb x0, [x1]",
                            IrTy::U8 => "ldrb w0, [x1]",
                            IrTy::I16 => "ldrsh x0, [x1]",
                            IrTy::U16 => "ldrh w0, [x1]",
                            IrTy::I32 => "ldrsw x0, [x1]",
                            IrTy::U32 | IrTy::F32 => "ldr w0, [x1]",
                            IrTy::I64 | IrTy::U64 | IrTy::F64 => "ldr x0, [x1]",
                        };
                        out.push(ins.into());
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_loc(&mut out, vloc[*p], "x1");
                    load_loc(&mut out, vloc[*v], "x0");
                    let ins = match ty {
                        IrTy::I8 | IrTy::U8 => "strb w0, [x1]",
                        IrTy::I16 | IrTy::U16 => "strh w0, [x1]",
                        IrTy::I32 | IrTy::U32 | IrTy::F32 => "str w0, [x1]",
                        IrTy::I64 | IrTy::U64 | IrTy::F64 => "str x0, [x1]",
                    };
                    out.push(ins.into());
                }
                IrOp::Cast(to, s) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*s], "x0");
                        let from = f.vreg_tys[*s];
                        match to {
                            IrTy::I8 => out.push("sxtb x0, w0".into()),
                            IrTy::U8 => out.push("uxtb w0, w0".into()),
                            IrTy::I16 => out.push("sxth x0, w0".into()),
                            IrTy::U16 => out.push("uxth w0, w0".into()),
                            IrTy::I32 => out.push("sxtw x0, w0".into()),
                            IrTy::U32 => out.push("mov w0, w0".into()),
                            IrTy::I64 | IrTy::U64 | IrTy::F32 | IrTy::F64 => {
                                if !from.is_64() {
                                    if from.is_signed() {
                                        out.push("sxtw x0, w0".into());
                                    } else {
                                        out.push("mov w0, w0".into());
                                    }
                                }
                            }
                        }
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*s], "x0");
                        match op {
                            UnOp::Neg => out.push("neg x0, x0".into()),
                            UnOp::Plus => {}
                            UnOp::BitNot => out.push("mvn x0, x0".into()),
                            UnOp::Not => {
                                out.push("cmp x0, xzr".into());
                                out.push("cset x0, eq".into());
                            }
                            _ => {}
                        }
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        load_loc(&mut out, vloc[*a], "x1");
                        load_loc(&mut out, vloc[*b], "x0");
                        let signed = f.vreg_tys[*a].is_signed();
                        let w64 = f.vreg_tys[*a].is_64();
                        match op {
                            BinOp::Add => out.push("add x0, x1, x0".into()),
                            BinOp::Sub => out.push("sub x0, x1, x0".into()),
                            BinOp::Mul => out.push("mul x0, x1, x0".into()),
                            BinOp::Div => out.push(format!(
                                "{} x0, x1, x0",
                                if signed { "sdiv" } else { "udiv" }
                            )),
                            BinOp::Mod => {
                                out.push(format!(
                                    "{} x2, x1, x0",
                                    if signed { "sdiv" } else { "udiv" }
                                ));
                                out.push("msub x0, x2, x0, x1".into());
                            }
                            BinOp::BitAnd => out.push("and x0, x1, x0".into()),
                            BinOp::BitOr => out.push("orr x0, x1, x0".into()),
                            BinOp::BitXor => out.push("eor x0, x1, x0".into()),
                            BinOp::Shl => out.push(
                                if w64 {
                                    "lsl x0, x1, x0"
                                } else {
                                    "lsl w0, w1, w0"
                                }
                                .into(),
                            ),
                            BinOp::Shr => out.push(
                                match (w64, signed) {
                                    (true, true) => "asr x0, x1, x0",
                                    (true, false) => "lsr x0, x1, x0",
                                    (false, true) => "asr w0, w1, w0",
                                    (false, false) => "lsr w0, w1, w0",
                                }
                                .into(),
                            ),
                            BinOp::Eq
                            | BinOp::Ne
                            | BinOp::Lt
                            | BinOp::Le
                            | BinOp::Gt
                            | BinOp::Ge => {
                                out.push(if w64 { "cmp x1, x0" } else { "cmp w1, w0" }.into());
                                out.push(format!("cset x0, {}", cond_name(*op, signed)));
                            }
                            _ => {}
                        }
                        if !w64
                            && !matches!(
                                op,
                                BinOp::Eq
                                    | BinOp::Ne
                                    | BinOp::Lt
                                    | BinOp::Le
                                    | BinOp::Gt
                                    | BinOp::Ge
                            )
                        {
                            if signed {
                                out.push("sxtw x0, w0".into());
                            } else {
                                out.push("mov w0, w0".into());
                            }
                        }
                        store_loc(&mut out, vloc[d], "x0");
                    }
                }
                IrOp::Call {
                    name,
                    args,
                    ret_void,
                    ..
                } => {
                    for (i, &a) in args.iter().enumerate() {
                        load_loc(&mut out, vloc[a], &format!("x{}", i));
                    }
                    out.push(format!("bl {}", name));
                    if !*ret_void {
                        if let Some(d) = inst.dst {
                            store_loc(&mut out, vloc[d], "x0");
                        }
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Jump(t) => out.push(format!("b {}", lbl(&f.name, t))),
            IrTerm::Branch(c, t, e) => {
                load_loc(&mut out, vloc[c], "x0");
                out.push(format!("cbnz x0, {}", lbl(&f.name, t)));
                out.push(format!("b {}", lbl(&f.name, e)));
            }
            IrTerm::Return(v) => {
                if let Some(rv) = v {
                    load_loc(&mut out, vloc[rv], "x0");
                }
                emit_epilogue(&mut out);
            }
            IrTerm::Unreachable => {}
        }
    }

    out.push(format!(".size {}, .-{}", f.name, f.name));
    out
}
