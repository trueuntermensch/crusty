//! Native LoongArch64 (LP64D) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses caller-saved `$t3..$t8` first in leaf functions and callee-saved
//! `$s0..$s8` across calls, with stack spill fallback off `$fp` (`$r22`).

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 9] = [
    "$s0", "$s1", "$s2", "$s3", "$s4", "$s5", "$s6", "$s7", "$s8",
];
const LEAF_REGS: [&str; 6] = ["$t3", "$t4", "$t5", "$t6", "$t7", "$t8"]; // $t0/$t1/$t2 reserved as temps

#[derive(Clone, Copy)]
enum Loc {
    Reg(&'static str),
    Spill(i32),
}

fn emit_li(out: &mut Vec<String>, dst: &str, v: i64) {
    if (-2048..=2047).contains(&v) {
        out.push(format!("addi.d {}, $zero, {}", dst, v));
        return;
    }
    if (0..=4095).contains(&v) {
        out.push(format!("ori {}, $zero, {}", dst, v));
        return;
    }
    let u = v as u64;
    let b0 = u & 0xfff;
    let s1 = (((u >> 12) & 0xfffff) as i32) << 12 >> 12;
    out.push(format!("lu12i.w {}, {}", dst, s1));
    if b0 != 0 {
        out.push(format!("ori {}, {}, {}", dst, dst, b0));
    }
    let hi32_expected = if s1 < 0 { -1i32 } else { 0i32 };
    let hi32 = (u >> 32) as i32;
    if hi32 != hi32_expected {
        let s2 = (((u >> 32) & 0xfffff) as i32) << 12 >> 12;
        out.push(format!("lu32i.d {}, {}", dst, s2));
        let hi12_expected = if s2 < 0 { 0xfffi32 } else { 0i32 };
        let hi12 = ((u >> 52) & 0xfff) as i32;
        if hi12 != hi12_expected {
            let s3 = (hi12 << 20) >> 20;
            out.push(format!("lu52i.d {}, {}, {}", dst, dst, s3));
        }
    }
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if dst != r {
                out.push(format!("move {}, {}", dst, r));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-2048..=2047).contains(&total) {
                out.push(format!("ld.d {}, $fp, {}", dst, total));
            } else {
                emit_li(out, "$t2", total as i64);
                out.push("add.d $t2, $fp, $t2".into());
                out.push(format!("ld.d {}, $t2, 0", dst));
            }
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str, spill_base: i32) {
    match loc {
        Loc::Reg(r) => {
            if src != r {
                out.push(format!("move {}, {}", r, src));
            }
        }
        Loc::Spill(off) => {
            let total = spill_base + off;
            if (-2048..=2047).contains(&total) {
                out.push(format!("st.d {}, $fp, {}", src, total));
            } else {
                emit_li(out, "$t2", total as i64);
                out.push("add.d $t2, $fp, $t2".into());
                out.push(format!("st.d {}, $t2, 0", src));
            }
        }
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

pub fn emit_loongarch64(
    f: &IrFunc,
    _pic: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Vec<String> {
    let mut out = Vec::new();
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
        (2 + saved_callee.len()) * 8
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
            out.push(format!("addi.d $sp, $sp, -{}", frame));
        } else {
            emit_li(&mut out, "$t0", -(frame as i64));
            out.push("add.d $sp, $sp, $t0".into());
        }
        out.push(format!("st.d $ra, $sp, {}", frame - 8));
        out.push(format!("st.d $fp, $sp, {}", frame - 16));
        for (i, &r) in saved_callee.iter().enumerate() {
            out.push(format!("st.d {}, $sp, {}", r, frame - 24 - i * 8));
        }
        if frame <= 2047 {
            out.push(format!("addi.d $fp, $sp, {}", frame));
        } else {
            emit_li(&mut out, "$t0", frame as i64);
            out.push("add.d $fp, $sp, $t0".into());
        }
    }

    let arg_regs = ["$a0", "$a1", "$a2", "$a3", "$a4", "$a5", "$a6", "$a7"];
    for (pi, &psym) in f.params.iter().enumerate() {
        if let Some(&loc) = homes.get(&psym) {
            if pi < arg_regs.len() {
                store_loc(&mut out, loc, arg_regs[pi], spill_base);
            } else {
                let caller_off = ((pi - arg_regs.len()) * 8) as i32;
                out.push(format!("ld.d $t0, $fp, {}", caller_off));
                store_loc(&mut out, loc, "$t0", spill_base);
            }
        }
    }

    let load_v = |out: &mut Vec<String>, v: VReg, dst: &str| {
        if let Some(&c) = const_vals.get(&v) {
            emit_li(out, dst, c);
        } else if let Some(l) = str_labels.get(&v) {
            out.push(format!("la.local {}, {}", dst, l));
        } else if let Some(loc) = vhomes[v] {
            load_loc(out, loc, dst, spill_base);
        }
    };

    let emit_epilogue = |out: &mut Vec<String>| {
        if frame > 0 {
            for (i, &r) in saved_callee.iter().enumerate() {
                out.push(format!("ld.d {}, $sp, {}", r, frame - 24 - i * 8));
            }
            out.push(format!("ld.d $fp, $sp, {}", frame - 16));
            out.push(format!("ld.d $ra, $sp, {}", frame - 8));
            if frame <= 2047 {
                out.push(format!("addi.d $sp, $sp, {}", frame));
            } else {
                emit_li(out, "$t0", frame as i64);
                out.push("add.d $sp, $sp, $t0".into());
            }
        }
        out.push("jirl $zero, $ra, 0".into());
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
                            load_v(&mut out, *s, "$t0");
                            store_loc(&mut out, loc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&sloc), Some(dloc)) = (homes.get(sym), vhomes[d]) {
                            load_loc(&mut out, sloc, "$t0", spill_base);
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if let Some(&loc) = homes.get(sym) {
                        load_v(&mut out, *v, "$t0");
                        store_loc(&mut out, loc, "$t0", spill_base);
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *c, "$t0");
                            load_v(&mut out, *t, "$t1");
                            load_v(&mut out, *e, "$t2");
                            out.push("maskeqz $t1, $t1, $t0".into());
                            out.push("masknez $t2, $t2, $t0".into());
                            out.push("or $t0, $t1, $t2".into());
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *p, "$t0");
                            let mn = match ty {
                                IrTy::I8 => "ld.b",
                                IrTy::U8 => "ld.bu",
                                IrTy::I16 => "ld.h",
                                IrTy::U16 => "ld.hu",
                                IrTy::I32 => "ld.w",
                                IrTy::U32 | IrTy::F32 => "ld.wu",
                                IrTy::I64 | IrTy::U64 | IrTy::F64 => "ld.d",
                            };
                            out.push(format!("{} $t0, $t0, 0", mn));
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_v(&mut out, *p, "$t0");
                    load_v(&mut out, *v, "$t1");
                    let mn = match ty {
                        IrTy::I8 | IrTy::U8 => "st.b",
                        IrTy::I16 | IrTy::U16 => "st.h",
                        IrTy::I32 | IrTy::U32 | IrTy::F32 => "st.w",
                        IrTy::I64 | IrTy::U64 | IrTy::F64 => "st.d",
                    };
                    out.push(format!("{} $t1, $t0, 0", mn));
                }
                IrOp::Cast(dst_ty, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "$t0");
                            match dst_ty {
                                IrTy::I8 => out.push("ext.w.b $t0, $t0".into()),
                                IrTy::U8 => out.push("bstrpick.d $t0, $t0, 7, 0".into()),
                                IrTy::I16 => out.push("ext.w.h $t0, $t0".into()),
                                IrTy::U16 => out.push("bstrpick.d $t0, $t0, 15, 0".into()),
                                IrTy::I32 => out.push("addi.w $t0, $t0, 0".into()),
                                IrTy::U32 => out.push("bstrpick.d $t0, $t0, 31, 0".into()),
                                IrTy::I64 | IrTy::U64 | IrTy::F32 | IrTy::F64 => {}
                            }
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "$t0");
                            let is32 = !f.vreg_tys[d].is_64();
                            match op {
                                UnOp::Neg => out.push(
                                    if is32 {
                                        "sub.w $t0, $zero, $t0"
                                    } else {
                                        "sub.d $t0, $zero, $t0"
                                    }
                                    .into(),
                                ),
                                UnOp::BitNot => out.push("nor $t0, $t0, $zero".into()),
                                UnOp::Not => out.push("sltui $t0, $t0, 1".into()),
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            let ty = f.vreg_tys[*a];
                            let is64 = ty.is_64();
                            let signed = ty.is_signed();
                            load_v(&mut out, *a, "$t0");
                            load_v(&mut out, *b, "$t1");
                            let w = if is64 { "d" } else { "w" };
                            match op {
                                BinOp::Add => out.push(format!("add.{} $t0, $t0, $t1", w)),
                                BinOp::Sub => out.push(format!("sub.{} $t0, $t0, $t1", w)),
                                BinOp::Mul => out.push(format!("mul.{} $t0, $t0, $t1", w)),
                                BinOp::Div => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "div.d",
                                        (true, false) => "div.du",
                                        (false, true) => "div.w",
                                        (false, false) => "div.wu",
                                    };
                                    out.push(format!("{} $t0, $t0, $t1", mn));
                                }
                                BinOp::Mod => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "mod.d",
                                        (true, false) => "mod.du",
                                        (false, true) => "mod.w",
                                        (false, false) => "mod.wu",
                                    };
                                    out.push(format!("{} $t0, $t0, $t1", mn));
                                }
                                BinOp::BitAnd => out.push("and $t0, $t0, $t1".into()),
                                BinOp::BitOr => out.push("or $t0, $t0, $t1".into()),
                                BinOp::BitXor => out.push("xor $t0, $t0, $t1".into()),
                                BinOp::Shl => out.push(format!("sll.{} $t0, $t0, $t1", w)),
                                BinOp::Shr => {
                                    let mn = match (is64, signed) {
                                        (true, true) => "sra.d",
                                        (true, false) => "srl.d",
                                        (false, true) => "sra.w",
                                        (false, false) => "srl.w",
                                    };
                                    out.push(format!("{} $t0, $t0, $t1", mn));
                                }
                                BinOp::Eq => {
                                    out.push("xor $t0, $t0, $t1".into());
                                    out.push("sltui $t0, $t0, 1".into());
                                }
                                BinOp::Ne => {
                                    out.push("xor $t0, $t0, $t1".into());
                                    out.push("sltu $t0, $zero, $t0".into());
                                }
                                BinOp::Lt => {
                                    out.push(format!(
                                        "{} $t0, $t0, $t1",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                }
                                BinOp::Gt => {
                                    out.push(format!(
                                        "{} $t0, $t1, $t0",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                }
                                BinOp::Le => {
                                    out.push(format!(
                                        "{} $t0, $t1, $t0",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                    out.push("xori $t0, $t0, 1".into());
                                }
                                BinOp::Ge => {
                                    out.push(format!(
                                        "{} $t0, $t0, $t1",
                                        if signed { "slt" } else { "sltu" }
                                    ));
                                    out.push("xori $t0, $t0, 1".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "$t0", spill_base);
                        }
                    }
                }
                IrOp::Call { name, args, .. } => {
                    let extra = args.len().saturating_sub(8);
                    let stack_push = (extra * 8).div_ceil(16) * 16;
                    if stack_push > 0 {
                        out.push(format!("addi.d $sp, $sp, -{}", stack_push));
                        for (ei, &arg) in args[8..].iter().enumerate() {
                            load_v(&mut out, arg, "$t0");
                            out.push(format!("st.d $t0, $sp, {}", ei * 8));
                        }
                    }
                    for (ai, &arg) in args.iter().take(8).enumerate() {
                        load_v(&mut out, arg, arg_regs[ai]);
                    }
                    out.push(format!("bl {}", name));
                    if stack_push > 0 {
                        out.push(format!("addi.d $sp, $sp, {}", stack_push));
                    }
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            store_loc(&mut out, dloc, "$a0", spill_base);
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
                    load_v(&mut out, a, "$t0");
                    load_v(&mut out, b, "$t1");
                    let b_op = match (op, signed) {
                        (BinOp::Eq, _) => "beq $t0, $t1,",
                        (BinOp::Ne, _) => "bne $t0, $t1,",
                        (BinOp::Lt, true) => "blt $t0, $t1,",
                        (BinOp::Lt, false) => "bltu $t0, $t1,",
                        (BinOp::Ge, true) => "bge $t0, $t1,",
                        (BinOp::Ge, false) => "bgeu $t0, $t1,",
                        (BinOp::Gt, true) => "blt $t1, $t0,",
                        (BinOp::Gt, false) => "bltu $t1, $t0,",
                        (BinOp::Le, true) => "bge $t1, $t0,",
                        (BinOp::Le, false) => "bgeu $t1, $t0,",
                        _ => "bne $t0, $t1,",
                    };
                    out.push(format!("{} {}", b_op, lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                } else {
                    load_v(&mut out, cond, "$t0");
                    out.push(format!("bne $t0, $zero, {}", lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("b {}", lbl(&f.name, f_blk)));
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                load_v(&mut out, v, "$a0");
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
