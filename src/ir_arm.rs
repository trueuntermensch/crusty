//! Native ARM (ARMv7 AAPCS, 32-bit) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses callee-saved `r4..r10` for locals/vregs, with stack spill fallback off
//! `fp` (`r11`). `r0..r3` and `r12` (`ip`) are scratch / call arg registers.

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 7] = ["r4", "r5", "r6", "r7", "r8", "r9", "r10"];

#[derive(Clone, Copy)]
enum Loc {
    Reg(&'static str),
    Spill(i32),
}

fn emit_li(out: &mut Vec<String>, dst: &str, v: i32) {
    let u = v as u32;
    let lo = (u & 0xffff) as u16;
    let hi = ((u >> 16) & 0xffff) as u16;
    out.push(format!("movw {}, #{}", dst, lo));
    if hi != 0 {
        out.push(format!("movt {}, #{}", dst, hi));
    }
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if dst != r {
                out.push(format!("mov {}, {}", dst, r));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-4095..=4095).contains(&total) {
                out.push(format!("ldr {}, [fp, #{}]", dst, total));
            } else {
                emit_li(out, "r12", total);
                out.push("add r12, fp, r12".into());
                out.push(format!("ldr {}, [r12]", dst));
            }
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if src != r {
                out.push(format!("mov {}, {}", r, src));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-4095..=4095).contains(&total) {
                out.push(format!("str {}, [fp, #{}]", src, total));
            } else {
                emit_li(out, "r12", total);
                out.push("add r12, fp, r12".into());
                out.push(format!("str {}, [r12]", src));
            }
        }
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

pub fn emit_arm(f: &IrFunc, _pic: bool, gen_str: &mut dyn FnMut(&[u8]) -> String) -> Vec<String> {
    let mut out = Vec::new();
    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];
    let mut local_syms: Vec<SymId> = f.params.clone();
    let mut needs_div_helper = false;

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
                IrOp::StorePtr(_, a, b) => {
                    use_count[*a] += 1;
                    use_count[*b] += 1;
                }
                IrOp::BinOp(op, a, b) => {
                    if matches!(op, BinOp::Div | BinOp::Mod) {
                        needs_div_helper = true;
                    }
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
        if next_reg < CALLEE_REGS.len() {
            homes.insert(sym, Loc::Reg(CALLEE_REGS[next_reg]));
            next_reg += 1;
        } else {
            spill_off -= 4;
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
        if next_reg < CALLEE_REGS.len() {
            vhomes[v] = Some(Loc::Reg(CALLEE_REGS[next_reg]));
            next_reg += 1;
        } else {
            spill_off -= 4;
            vhomes[v] = Some(Loc::Spill(spill_off));
        }
    }

    let saved_callee: Vec<&'static str> = CALLEE_REGS[..next_reg.min(CALLEE_REGS.len())].to_vec();
    let spill_bytes = ((-spill_off) as usize + 7) & !7;

    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, %function", f.name));
    out.push(format!("{}:", f.name));

    let mut push_regs: Vec<&str> = saved_callee.clone();
    push_regs.push("fp");
    push_regs.push("lr");
    // Keep 8-byte stack alignment
    let need_pad = !push_regs.len().is_multiple_of(2);
    if need_pad {
        push_regs.push("r3");
    }
    out.push(format!("push {{{}}}", push_regs.join(", ")));
    let fp_off = (saved_callee.len() * 4) as i32;
    out.push(format!("add fp, sp, #{}", fp_off));
    if spill_bytes > 0 {
        if spill_bytes <= 1020 {
            out.push(format!("sub sp, sp, #{}", spill_bytes));
        } else {
            emit_li(&mut out, "r12", spill_bytes as i32);
            out.push("sub sp, sp, r12".into());
        }
    }
    let spill_base = -fp_off;

    let arg_regs = ["r0", "r1", "r2", "r3"];
    let caller_arg_base = ((push_regs.len() as i32) * 4) - fp_off;
    for (pi, &psym) in f.params.iter().enumerate() {
        if let Some(&loc) = homes.get(&psym) {
            if pi < arg_regs.len() {
                store_loc(&mut out, loc, arg_regs[pi], spill_base);
            } else {
                let caller_off = caller_arg_base + ((pi - arg_regs.len()) as i32) * 4;
                out.push(format!("ldr r12, [fp, #{}]", caller_off));
                store_loc(&mut out, loc, "r12", spill_base);
            }
        }
    }

    let load_v = |out: &mut Vec<String>, v: VReg, dst: &str| {
        if let Some(&c) = const_vals.get(&v) {
            emit_li(out, dst, c as i32);
        } else if let Some(l) = str_labels.get(&v) {
            out.push(format!("movw {}, #:lower16:{}", dst, l));
            out.push(format!("movt {}, #:upper16:{}", dst, l));
        } else if let Some(loc) = vhomes[v] {
            load_loc(out, loc, dst, spill_base);
        }
    };

    let emit_epilogue = |out: &mut Vec<String>| {
        if spill_bytes > 0 {
            out.push(format!("sub sp, fp, #{}", fp_off));
        }
        let mut pop_regs: Vec<&str> = saved_callee.clone();
        pop_regs.push("fp");
        pop_regs.push("lr");
        if need_pad {
            pop_regs.push("r3");
        }
        out.push(format!("pop {{{}}}", pop_regs.join(", ")));
        out.push("bx lr".into());
    };

    let udiv_lbl = format!(".Lir_{}_udiv32", f.name);
    let mut div_tag = 0usize;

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
                            load_v(&mut out, *s, "r0");
                            store_loc(&mut out, loc, "r0", spill_base);
                        }
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&sloc), Some(dloc)) = (homes.get(sym), vhomes[d]) {
                            load_loc(&mut out, sloc, "r0", spill_base);
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if let Some(&loc) = homes.get(sym) {
                        load_v(&mut out, *v, "r0");
                        store_loc(&mut out, loc, "r0", spill_base);
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *c, "r2");
                            load_v(&mut out, *t, "r1");
                            load_v(&mut out, *e, "r0");
                            out.push("cmp r2, #0".into());
                            out.push("movne r0, r1".into());
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *p, "r0");
                            let mn = match ty {
                                IrTy::I8 => "ldrsb",
                                IrTy::U8 => "ldrb",
                                IrTy::I16 => "ldrsh",
                                IrTy::U16 => "ldrh",
                                _ => "ldr",
                            };
                            out.push(format!("{} r0, [r0]", mn));
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_v(&mut out, *p, "r0");
                    load_v(&mut out, *v, "r1");
                    let mn = match ty {
                        IrTy::I8 | IrTy::U8 => "strb",
                        IrTy::I16 | IrTy::U16 => "strh",
                        _ => "str",
                    };
                    out.push(format!("{} r1, [r0]", mn));
                }
                IrOp::Cast(dst_ty, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "r0");
                            match dst_ty {
                                IrTy::I8 => {
                                    out.push("lsl r0, r0, #24".into());
                                    out.push("asr r0, r0, #24".into());
                                }
                                IrTy::U8 => out.push("and r0, r0, #255".into()),
                                IrTy::I16 => {
                                    out.push("lsl r0, r0, #16".into());
                                    out.push("asr r0, r0, #16".into());
                                }
                                IrTy::U16 => {
                                    out.push("lsl r0, r0, #16".into());
                                    out.push("lsr r0, r0, #16".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "r0");
                            match op {
                                UnOp::Neg => out.push("rsb r0, r0, #0".into()),
                                UnOp::BitNot => out.push("mvn r0, r0".into()),
                                UnOp::Not => {
                                    out.push("cmp r0, #0".into());
                                    out.push("movw r0, #0".into());
                                    out.push("moveq r0, #1".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            let signed = f.vreg_tys[*a].is_signed();
                            load_v(&mut out, *a, "r0");
                            load_v(&mut out, *b, "r1");
                            match op {
                                BinOp::Add => out.push("add r0, r0, r1".into()),
                                BinOp::Sub => out.push("sub r0, r0, r1".into()),
                                BinOp::Mul => out.push("mul r0, r0, r1".into()),
                                BinOp::Div | BinOp::Mod => {
                                    let is_mod = *op == BinOp::Mod;
                                    if !signed {
                                        out.push(format!("bl {}", udiv_lbl));
                                        if is_mod {
                                            out.push("mov r0, r1".into());
                                        }
                                    } else {
                                        div_tag += 1;
                                        let neg_l = format!(".Lir_{}_sd_{}", f.name, div_tag);
                                        out.push("eor r12, r0, r1".into());
                                        out.push("push {r0, r12}".into());
                                        out.push("cmp r0, #0".into());
                                        out.push("rsblt r0, r0, #0".into());
                                        out.push("cmp r1, #0".into());
                                        out.push("rsblt r1, r1, #0".into());
                                        out.push(format!("bl {}", udiv_lbl));
                                        out.push("pop {r2, r12}".into());
                                        if is_mod {
                                            out.push("mov r0, r1".into());
                                            out.push("cmp r2, #0".into());
                                            out.push("rsblt r0, r0, #0".into());
                                        } else {
                                            out.push("cmp r12, #0".into());
                                            out.push("rsblt r0, r0, #0".into());
                                        }
                                        let _ = neg_l;
                                    }
                                }
                                BinOp::BitAnd => out.push("and r0, r0, r1".into()),
                                BinOp::BitOr => out.push("orr r0, r0, r1".into()),
                                BinOp::BitXor => out.push("eor r0, r0, r1".into()),
                                BinOp::Shl => out.push("lsl r0, r0, r1".into()),
                                BinOp::Shr => {
                                    out.push(
                                        if signed {
                                            "asr r0, r0, r1"
                                        } else {
                                            "lsr r0, r0, r1"
                                        }
                                        .into(),
                                    );
                                }
                                BinOp::Eq
                                | BinOp::Ne
                                | BinOp::Lt
                                | BinOp::Le
                                | BinOp::Gt
                                | BinOp::Ge => {
                                    out.push("cmp r0, r1".into());
                                    let cc = match (op, signed) {
                                        (BinOp::Eq, _) => "eq",
                                        (BinOp::Ne, _) => "ne",
                                        (BinOp::Lt, true) => "lt",
                                        (BinOp::Lt, false) => "cc",
                                        (BinOp::Le, true) => "le",
                                        (BinOp::Le, false) => "ls",
                                        (BinOp::Gt, true) => "gt",
                                        (BinOp::Gt, false) => "hi",
                                        (BinOp::Ge, true) => "ge",
                                        (BinOp::Ge, false) => "cs",
                                        _ => "ne",
                                    };
                                    out.push("movw r0, #0".into());
                                    out.push(format!("mov{} r0, #1", cc));
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
                IrOp::Call { name, args, .. } => {
                    let extra = args.len().saturating_sub(4);
                    let stack_push = (extra * 4).div_ceil(8) * 8;
                    if stack_push > 0 {
                        out.push(format!("sub sp, sp, #{}", stack_push));
                        for (ei, &arg) in args[4..].iter().enumerate() {
                            load_v(&mut out, arg, "r12");
                            out.push(format!("str r12, [sp, #{}]", ei * 4));
                        }
                    }
                    for (ai, &arg) in args.iter().take(4).enumerate() {
                        load_v(&mut out, arg, arg_regs[ai]);
                    }
                    out.push(format!("bl {}", name));
                    if stack_push > 0 {
                        out.push(format!("add sp, sp, #{}", stack_push));
                    }
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            store_loc(&mut out, dloc, "r0", spill_base);
                        }
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Jump(target) => {
                if target != bi + 1 {
                    out.push(format!("b {}", lbl(&f.name, target)));
                }
            }
            IrTerm::Branch(cond, t_blk, f_blk) => {
                if let Some(&(op, a, b, signed)) = fused_cmp.get(&cond) {
                    load_v(&mut out, a, "r0");
                    load_v(&mut out, b, "r1");
                    out.push("cmp r0, r1".into());
                    let cc = match (op, signed) {
                        (BinOp::Eq, _) => "beq",
                        (BinOp::Ne, _) => "bne",
                        (BinOp::Lt, true) => "blt",
                        (BinOp::Lt, false) => "bcc",
                        (BinOp::Le, true) => "ble",
                        (BinOp::Le, false) => "bls",
                        (BinOp::Gt, true) => "bgt",
                        (BinOp::Gt, false) => "bhi",
                        (BinOp::Ge, true) => "bge",
                        (BinOp::Ge, false) => "bcs",
                        _ => "bne",
                    };
                    out.push(format!("{} {}", cc, lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                } else {
                    load_v(&mut out, cond, "r0");
                    out.push("cmp r0, #0".into());
                    out.push(format!("bne {}", lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                load_v(&mut out, v, "r0");
                emit_epilogue(&mut out);
            }
            IrTerm::Return(None) => {
                emit_epilogue(&mut out);
            }
            IrTerm::Unreachable => {}
        }
    }

    if needs_div_helper {
        let lp = format!(".Lir_{}_ud_lp", f.name);
        let sk = format!(".Lir_{}_ud_sk", f.name);
        let dn = format!(".Lir_{}_ud_dn", f.name);
        out.push(format!("{}:", udiv_lbl));
        out.push("cmp r1, #0".into());
        out.push(format!("beq {}", dn));
        out.push("movw r2, #0".into());
        out.push("movw r3, #0".into());
        out.push("movw r12, #32".into());
        out.push(format!("{}:", lp));
        out.push("lsl r3, r3, #1".into());
        out.push("lsr r0, r0, #0".into());
        out.push("cmp r0, #0".into());
        out.push("orrlt r3, r3, #1".into());
        out.push("lsl r0, r0, #1".into());
        out.push("lsl r2, r2, #1".into());
        out.push("cmp r3, r1".into());
        out.push(format!("bcc {}", sk));
        out.push("sub r3, r3, r1".into());
        out.push("orr r2, r2, #1".into());
        out.push(format!("{}:", sk));
        out.push("subs r12, r12, #1".into());
        out.push(format!("bne {}", lp));
        out.push("mov r0, r2".into());
        out.push("mov r1, r3".into());
        out.push(format!("{}:", dn));
        out.push("bx lr".into());
    }

    out.push(format!(".size {}, .-{}", f.name, f.name));
    out
}
