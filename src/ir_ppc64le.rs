//! Native PowerPC64le (ELFv2) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses callee-saved `14..30` (GPRs `r14..r30`), with stack spill fallback off
//! frame pointer `31` (`r31`). `11` (`r11`) and `12` (`r12`) are scratch temps.

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 17] = [
    "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29",
    "30",
];

#[derive(Clone, Copy)]
enum Loc {
    Reg(&'static str),
    Spill(i32),
}

fn emit_li(out: &mut Vec<String>, dst: &str, v: i64) {
    if (-32768..=32767).contains(&v) {
        out.push(format!("li {}, {}", dst, v));
    } else if (-2147483648..=2147483647).contains(&v) {
        let hi = (v >> 16) as i16;
        let lo = (v & 0xffff) as u16;
        out.push(format!("lis {}, {}", dst, hi));
        if lo != 0 {
            out.push(format!("ori {}, {}, {}", dst, dst, lo));
        }
    } else {
        let hi32 = v >> 32;
        let h1 = (hi32 >> 16) as i16;
        let h0 = (hi32 & 0xffff) as u16;
        let l1 = ((v >> 16) & 0xffff) as u16;
        let l0 = (v & 0xffff) as u16;
        out.push(format!("lis {}, {}", dst, h1));
        if h0 != 0 {
            out.push(format!("ori {}, {}, {}", dst, dst, h0));
        }
        out.push("li 0, 32".into());
        out.push(format!("sld {}, {}, 0", dst, dst));
        if l1 != 0 {
            out.push(format!("oris {}, {}, {}", dst, dst, l1));
        }
        if l0 != 0 {
            out.push(format!("ori {}, {}, {}", dst, dst, l0));
        }
    }
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if dst != r {
                out.push(format!("mr {}, {}", dst, r));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-32768..=32767).contains(&total) {
                out.push(format!("ld {}, {}(31)", dst, total));
            } else {
                emit_li(out, "0", total as i64);
                out.push(format!("ldx {}, 31, 0", dst));
            }
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if src != r {
                out.push(format!("mr {}, {}", r, src));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-32768..=32767).contains(&total) {
                out.push(format!("std {}, {}(31)", src, total));
            } else {
                emit_li(out, "0", total as i64);
                out.push(format!("stdx {}, 31, 0", src));
            }
        }
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

pub fn emit_ppc64le(
    f: &IrFunc,
    pic: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    let mut out = Vec::new();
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

    let mut fused_cmp: HashMap<VReg, (BinOp, VReg, VReg, bool, bool)> = HashMap::new();
    for blk in &f.blocks {
        if let IrTerm::Branch(c, _, _) = blk.term {
            if use_count[c] == 1 {
                if let Some(inst) = blk.insts.iter().rev().find(|i| i.dst == Some(c)) {
                    if let IrOp::BinOp(op, a, b) = inst.op {
                        if matches!(
                            op,
                            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                        ) {
                            fused_cmp.insert(
                                c,
                                (op, a, b, f.vreg_tys[a].is_signed(), f.vreg_tys[a].is_64()),
                            );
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
        if next_reg < CALLEE_REGS.len() {
            vhomes[v] = Some(Loc::Reg(CALLEE_REGS[next_reg]));
            next_reg += 1;
        } else {
            spill_off -= 8;
            vhomes[v] = Some(Loc::Spill(spill_off));
        }
    }

    let saved_callee: Vec<&'static str> = CALLEE_REGS[..next_reg.min(CALLEE_REGS.len())].to_vec();
    let extra_call_args = f
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .filter_map(|i| match &i.op {
            IrOp::Call { args, .. } => Some(args.len().saturating_sub(8) * 8),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    // ELFv2 minimum frame: 32 bytes param save + LR/CR/r31 + saved_callee + spills
    let save_bytes = (saved_callee.len() + 4) * 8 + extra_call_args;
    let spill_bytes = (-spill_off) as usize;
    let frame = (save_bytes + spill_bytes + 32).div_ceil(16) * 16;
    let spill_base = 0i32; // spill_off is negative relative to r31 (which points near top of frame)

    out.push(".text".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));

    out.push("mflr 0".into());
    out.push("std 0, 16(1)".into());
    out.push("std 31, -8(1)".into());
    emit_li(&mut out, "12", -(frame as i64));
    out.push("stdux 1, 1, 12".into());
    emit_li(&mut out, "31", frame as i64 - 16);
    out.push("add 31, 31, 1".into());
    for (i, &r) in saved_callee.iter().enumerate() {
        out.push(format!("std {}, {}(31)", r, -(i as i32 + 1) * 8));
    }
    let spill_base = spill_base - (saved_callee.len() as i32) * 8;

    let arg_regs = ["3", "4", "5", "6", "7", "8", "9", "10"];
    for (pi, &psym) in f.params.iter().enumerate() {
        if let Some(&loc) = homes.get(&psym) {
            if pi < arg_regs.len() {
                store_loc(&mut out, loc, arg_regs[pi], spill_base);
            } else {
                // Caller's param save area starts at caller_sp + 32 + 8*8 = r31 + 16 + 96
                let caller_off = 16 + 32 + (pi as i32) * 8;
                out.push(format!("ld 11, {}(31)", caller_off));
                store_loc(&mut out, loc, "11", spill_base);
            }
        }
    }

    let load_v = |out: &mut Vec<String>, v: VReg, dst: &str| {
        if let Some(&c) = const_vals.get(&v) {
            emit_li(out, dst, c);
        } else if let Some(l) = str_labels.get(&v) {
            if pic {
                out.push(format!("addis {}, 2, {}@toc@ha", dst, l));
                out.push(format!("addi {}, {}, {}@toc@l", dst, dst, l));
            } else {
                out.push(format!("lis {}, {}@ha", dst, l));
                out.push(format!("addi {}, {}, {}@l", dst, dst, l));
            }
        } else if let Some(loc) = vhomes[v] {
            load_loc(out, loc, dst, spill_base);
        }
    };

    let emit_epilogue = |out: &mut Vec<String>| {
        for (i, &r) in saved_callee.iter().enumerate() {
            out.push(format!("ld {}, {}(31)", r, -(i as i32 + 1) * 8));
        }
        out.push("ld 1, 0(1)".into());
        out.push("ld 0, 16(1)".into());
        out.push("ld 31, -8(1)".into());
        out.push("mtlr 0".into());
        out.push("blr".into());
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
                            load_v(&mut out, *s, "11");
                            store_loc(&mut out, loc, "11", spill_base);
                        }
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&sloc), Some(dloc)) = (homes.get(sym), vhomes[d]) {
                            load_loc(&mut out, sloc, "11", spill_base);
                            store_loc(&mut out, dloc, "11", spill_base);
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if let Some(&loc) = homes.get(sym) {
                        load_v(&mut out, *v, "11");
                        store_loc(&mut out, loc, "11", spill_base);
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *c, "11");
                            load_v(&mut out, *t, "12");
                            load_v(&mut out, *e, "0");
                            out.push("cmpdi 11, 0".into());
                            out.push("beq 0, .+8".into());
                            out.push("mr 0, 12".into());
                            store_loc(&mut out, dloc, "0", spill_base);
                        }
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *p, "11");
                            match ty {
                                IrTy::I8 => {
                                    out.push("lbz 11, 0(11)".into());
                                    out.push("extsb 11, 11".into());
                                }
                                IrTy::U8 => out.push("lbz 11, 0(11)".into()),
                                IrTy::I16 => out.push("lha 11, 0(11)".into()),
                                IrTy::U16 => out.push("lhz 11, 0(11)".into()),
                                IrTy::I32 => out.push("lwa 11, 0(11)".into()),
                                IrTy::U32 | IrTy::F32 => out.push("lwz 11, 0(11)".into()),
                                IrTy::I64 | IrTy::U64 | IrTy::F64 => {
                                    out.push("ld 11, 0(11)".into())
                                }
                            }
                            store_loc(&mut out, dloc, "11", spill_base);
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_v(&mut out, *p, "11");
                    load_v(&mut out, *v, "12");
                    let mn = match ty {
                        IrTy::I8 | IrTy::U8 => "stb",
                        IrTy::I16 | IrTy::U16 => "sth",
                        IrTy::I32 | IrTy::U32 | IrTy::F32 => "stw",
                        IrTy::I64 | IrTy::U64 | IrTy::F64 => "std",
                    };
                    out.push(format!("{} 12, 0(11)", mn));
                }
                IrOp::Cast(dst_ty, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "11");
                            match dst_ty {
                                IrTy::I8 => out.push("extsb 11, 11".into()),
                                IrTy::U8 => out.push("andi. 11, 11, 255".into()),
                                IrTy::I16 => out.push("extsh 11, 11".into()),
                                IrTy::U16 => out.push("andi. 11, 11, 65535".into()),
                                IrTy::I32 => out.push("extsw 11, 11".into()),
                                IrTy::U32 => {
                                    out.push("li 0, 32".into());
                                    out.push("sld 11, 11, 0".into());
                                    out.push("srd 11, 11, 0".into());
                                }
                                IrTy::I64 | IrTy::U64 | IrTy::F32 | IrTy::F64 => {}
                            }
                            store_loc(&mut out, dloc, "11", spill_base);
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "11");
                            match op {
                                UnOp::Neg => out.push("neg 11, 11".into()),
                                UnOp::BitNot => out.push("nor 11, 11, 11".into()),
                                UnOp::Not => {
                                    out.push("cntlzd 11, 11".into());
                                    out.push("srdi 11, 11, 6".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "11", spill_base);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            let ty = f.vreg_tys[*a];
                            let is64 = ty.is_64();
                            let signed = ty.is_signed();
                            load_v(&mut out, *a, "11");
                            load_v(&mut out, *b, "12");
                            match op {
                                BinOp::Add => out.push("add 11, 11, 12".into()),
                                BinOp::Sub => out.push("subf 11, 12, 11".into()),
                                BinOp::Mul => out.push(
                                    if is64 {
                                        "mulld 11, 11, 12"
                                    } else {
                                        "mullw 11, 11, 12"
                                    }
                                    .into(),
                                ),
                                BinOp::Div => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "divd",
                                        (true, false) => "divdu",
                                        (false, true) => "divw",
                                        (false, false) => "divwu",
                                    };
                                    out.push(format!("{} 11, 11, 12", mn));
                                }
                                BinOp::Mod => {
                                    let dmn = match (is64, signed) {
                                        (true, true) => "divd",
                                        (true, false) => "divdu",
                                        (false, true) => "divw",
                                        (false, false) => "divwu",
                                    };
                                    let mmn = if is64 { "mulld" } else { "mullw" };
                                    out.push(format!("{} 0, 11, 12", dmn));
                                    out.push(format!("{} 0, 0, 12", mmn));
                                    out.push("subf 11, 0, 11".into());
                                }
                                BinOp::BitAnd => out.push("and 11, 11, 12".into()),
                                BinOp::BitOr => out.push("or 11, 11, 12".into()),
                                BinOp::BitXor => out.push("xor 11, 11, 12".into()),
                                BinOp::Shl => out.push(
                                    if is64 {
                                        "sld 11, 11, 12"
                                    } else {
                                        "slw 11, 11, 12"
                                    }
                                    .into(),
                                ),
                                BinOp::Shr => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "srad",
                                        (true, false) => "srd",
                                        (false, true) => "sraw",
                                        (false, false) => "srw",
                                    };
                                    out.push(format!("{} 11, 11, 12", mn));
                                }
                                BinOp::Eq
                                | BinOp::Ne
                                | BinOp::Lt
                                | BinOp::Le
                                | BinOp::Gt
                                | BinOp::Ge => {
                                    let cmp = match (is64, signed) {
                                        (true, true) => "cmpd",
                                        (true, false) => "cmpld",
                                        (false, true) => "cmpw",
                                        (false, false) => "cmplw",
                                    };
                                    out.push(format!("{} 0, 11, 12", cmp));
                                    let br = match op {
                                        BinOp::Eq => "beq",
                                        BinOp::Ne => "bne",
                                        BinOp::Lt => "blt",
                                        BinOp::Le => "ble",
                                        BinOp::Gt => "bgt",
                                        BinOp::Ge => "bge",
                                        _ => "bne",
                                    };
                                    let t_lbl = format!(".Lir_{}_ct_{}_{}", f.name, bi, d);
                                    out.push("li 11, 1".into());
                                    out.push(format!("{} {}", br, t_lbl));
                                    out.push("li 11, 0".into());
                                    out.push(format!("{}:", t_lbl));
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "11", spill_base);
                        }
                    }
                }
                IrOp::Call { name, args, .. } => {
                    for (ei, &arg) in args.iter().enumerate().skip(8) {
                        load_v(&mut out, arg, "11");
                        out.push(format!("std 11, {}(1)", 32 + ei * 8));
                    }
                    for (ai, &arg) in args.iter().take(8).enumerate() {
                        load_v(&mut out, arg, arg_regs[ai]);
                    }
                    out.push(format!("bl {}", name));
                    out.push("nop".into());
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            store_loc(&mut out, dloc, "3", spill_base);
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
                if let Some(&(op, a, b, signed, is64)) = fused_cmp.get(&cond) {
                    load_v(&mut out, a, "11");
                    load_v(&mut out, b, "12");
                    let cmp = match (is64, signed) {
                        (true, true) => "cmpd",
                        (true, false) => "cmpld",
                        (false, true) => "cmpw",
                        (false, false) => "cmplw",
                    };
                    out.push(format!("{} 0, 11, 12", cmp));
                    let b_op = match op {
                        BinOp::Eq => "beq",
                        BinOp::Ne => "bne",
                        BinOp::Lt => "blt",
                        BinOp::Le => "ble",
                        BinOp::Gt => "bgt",
                        BinOp::Ge => "bge",
                        _ => "bne",
                    };
                    out.push(format!("{} {}", b_op, lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                } else {
                    load_v(&mut out, cond, "11");
                    out.push("cmpdi 0, 11, 0".into());
                    out.push(format!("bne {}", lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                load_v(&mut out, v, "3");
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
