//! Native i386 (SysV cdecl, 32-bit, Intel syntax) code generator over CFG IR (`src/ir.rs`).
//!
//! Uses callee-saved `ebx`, `esi`, `edi` for locals/vregs, with stack spill
//! fallback off `ebp`. `eax`, `ecx`, `edx` are scratch registers.

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

const CALLEE_REGS: [&str; 3] = ["ebx", "esi", "edi"];

#[derive(Clone, Copy)]
enum Loc {
    Reg(&'static str),
    Spill(i32),
}

fn load_loc(out: &mut Vec<String>, loc: Loc, dst: &str) {
    match loc {
        Loc::Reg(r) => {
            if dst != r {
                out.push(format!("mov {}, {}", dst, r));
            }
        }
        Loc::Spill(off) => {
            let sign = if off < 0 { "" } else { "+" };
            out.push(format!("mov {}, [ebp{}{}]", dst, sign, off));
        }
    }
}

fn store_loc(out: &mut Vec<String>, loc: Loc, src: &str) {
    match loc {
        Loc::Reg(r) => {
            if src != r {
                out.push(format!("mov {}, {}", r, src));
            }
        }
        Loc::Spill(off) => {
            let sign = if off < 0 { "" } else { "+" };
            out.push(format!("mov [ebp{}{}], {}", sign, off, src));
        }
    }
}

fn lbl(name: &str, id: usize) -> String {
    format!(".Lir_{}_{}", name, id)
}

pub fn emit_i386(f: &IrFunc, _pic: bool, gen_str: &mut dyn FnMut(&[u8]) -> String) -> Vec<String> {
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
    let save_bytes = (saved_callee.len() as i32) * 4;
    let mut adjusted_homes: HashMap<SymId, Loc> = HashMap::new();
    for (k, loc) in homes {
        adjusted_homes.insert(
            k,
            match loc {
                Loc::Spill(o) => Loc::Spill(o - save_bytes),
                other => other,
            },
        );
    }
    for loc_opt in &mut vhomes {
        if let Some(Loc::Spill(o)) = loc_opt {
            *o -= save_bytes;
        }
    }
    let total_locals = ((-spill_off + save_bytes + 15) / 16) * 16;

    out.push(".section .text".into());
    out.push(".intel_syntax noprefix".into());
    if !f.is_static {
        out.push(format!(".globl {}", f.name));
    }
    out.push(format!(".type {}, @function", f.name));
    out.push(format!("{}:", f.name));
    out.push("push ebp".into());
    out.push("mov ebp, esp".into());
    if total_locals > 0 {
        out.push(format!("sub esp, {}", total_locals));
    }
    for (i, &r) in saved_callee.iter().enumerate() {
        out.push(format!("mov [ebp-{}], {}", (i as i32 + 1) * 4, r));
    }

    for (pi, &psym) in f.params.iter().enumerate() {
        if let Some(&loc) = adjusted_homes.get(&psym) {
            let param_off = 8 + (pi as i32) * 4;
            out.push(format!("mov eax, [ebp+{}]", param_off));
            store_loc(&mut out, loc, "eax");
        }
    }

    let load_v = |out: &mut Vec<String>, v: VReg, dst: &str| {
        if let Some(&c) = const_vals.get(&v) {
            out.push(format!("mov {}, {}", dst, c as i32));
        } else if let Some(l) = str_labels.get(&v) {
            out.push(format!("lea {}, [{}]", dst, l));
        } else if let Some(loc) = vhomes[v] {
            load_loc(out, loc, dst);
        }
    };

    let emit_epilogue = |out: &mut Vec<String>| {
        for (i, &r) in saved_callee.iter().enumerate() {
            out.push(format!("mov {}, [ebp-{}]", r, (i as i32 + 1) * 4));
        }
        out.push("mov esp, ebp".into());
        out.push("pop ebp".into());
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
                            load_v(&mut out, *s, "eax");
                            store_loc(&mut out, loc, "eax");
                        }
                    }
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&sloc), Some(dloc)) = (adjusted_homes.get(sym), vhomes[d]) {
                            load_loc(&mut out, sloc, "eax");
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::StoreLocal(sym, v) => {
                    if let Some(&loc) = adjusted_homes.get(sym) {
                        load_v(&mut out, *v, "eax");
                        store_loc(&mut out, loc, "eax");
                    }
                }
                IrOp::Select(c, t, e) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *c, "ecx");
                            load_v(&mut out, *t, "edx");
                            load_v(&mut out, *e, "eax");
                            out.push("test ecx, ecx".into());
                            out.push("cmovne eax, edx".into());
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::Alloca(_) => {}
                IrOp::LoadPtr(ty, p) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *p, "eax");
                            match ty {
                                IrTy::I8 => out.push("movsx eax, BYTE PTR [eax]".into()),
                                IrTy::U8 => out.push("movzx eax, BYTE PTR [eax]".into()),
                                IrTy::I16 => out.push("movsx eax, WORD PTR [eax]".into()),
                                IrTy::U16 => out.push("movzx eax, WORD PTR [eax]".into()),
                                _ => out.push("mov eax, [eax]".into()),
                            }
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    load_v(&mut out, *p, "ecx");
                    load_v(&mut out, *v, "eax");
                    match ty {
                        IrTy::I8 | IrTy::U8 => out.push("mov [ecx], al".into()),
                        IrTy::I16 | IrTy::U16 => out.push("mov [ecx], ax".into()),
                        _ => out.push("mov [ecx], eax".into()),
                    }
                }
                IrOp::Cast(dst_ty, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "eax");
                            match dst_ty {
                                IrTy::I8 => out.push("movsx eax, al".into()),
                                IrTy::U8 => out.push("movzx eax, al".into()),
                                IrTy::I16 => out.push("movsx eax, ax".into()),
                                IrTy::U16 => out.push("movzx eax, ax".into()),
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::UnaryOp(op, s) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            load_v(&mut out, *s, "eax");
                            match op {
                                UnOp::Neg => out.push("neg eax".into()),
                                UnOp::BitNot => out.push("not eax".into()),
                                UnOp::Not => {
                                    out.push("test eax, eax".into());
                                    out.push("sete al".into());
                                    out.push("movzx eax, al".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            let signed = f.vreg_tys[*a].is_signed();
                            load_v(&mut out, *a, "eax");
                            load_v(&mut out, *b, "ecx");
                            match op {
                                BinOp::Add => out.push("add eax, ecx".into()),
                                BinOp::Sub => out.push("sub eax, ecx".into()),
                                BinOp::Mul => out.push("imul eax, ecx".into()),
                                BinOp::Div => {
                                    if signed {
                                        out.push("cdq".into());
                                        out.push("idiv ecx".into());
                                    } else {
                                        out.push("xor edx, edx".into());
                                        out.push("div ecx".into());
                                    }
                                }
                                BinOp::Mod => {
                                    if signed {
                                        out.push("cdq".into());
                                        out.push("idiv ecx".into());
                                    } else {
                                        out.push("xor edx, edx".into());
                                        out.push("div ecx".into());
                                    }
                                    out.push("mov eax, edx".into());
                                }
                                BinOp::BitAnd => out.push("and eax, ecx".into()),
                                BinOp::BitOr => out.push("or eax, ecx".into()),
                                BinOp::BitXor => out.push("xor eax, ecx".into()),
                                BinOp::Shl => out.push("shl eax, cl".into()),
                                BinOp::Shr => {
                                    out.push(
                                        if signed { "sar eax, cl" } else { "shr eax, cl" }.into(),
                                    );
                                }
                                BinOp::Eq
                                | BinOp::Ne
                                | BinOp::Lt
                                | BinOp::Le
                                | BinOp::Gt
                                | BinOp::Ge => {
                                    out.push("cmp eax, ecx".into());
                                    let cc = match (op, signed) {
                                        (BinOp::Eq, _) => "sete",
                                        (BinOp::Ne, _) => "setne",
                                        (BinOp::Lt, true) => "setl",
                                        (BinOp::Lt, false) => "setb",
                                        (BinOp::Le, true) => "setle",
                                        (BinOp::Le, false) => "setbe",
                                        (BinOp::Gt, true) => "setg",
                                        (BinOp::Gt, false) => "seta",
                                        (BinOp::Ge, true) => "setge",
                                        (BinOp::Ge, false) => "setae",
                                        _ => "setne",
                                    };
                                    out.push(format!("{} al", cc));
                                    out.push("movzx eax, al".into());
                                }
                                _ => {}
                            }
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
                IrOp::Call { name, args, .. } => {
                    for &arg in args.iter().rev() {
                        load_v(&mut out, arg, "eax");
                        out.push("push eax".into());
                    }
                    out.push(format!("call {}", name));
                    if !args.is_empty() {
                        out.push(format!("add esp, {}", args.len() * 4));
                    }
                    if let Some(d) = inst.dst {
                        if let Some(dloc) = vhomes[d] {
                            store_loc(&mut out, dloc, "eax");
                        }
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Jump(target) => {
                if target != bi + 1 {
                    out.push(format!("jmp {}", lbl(&f.name, target)));
                }
            }
            IrTerm::Branch(cond, t_blk, f_blk) => {
                if let Some(&(op, a, b, signed)) = fused_cmp.get(&cond) {
                    load_v(&mut out, a, "eax");
                    load_v(&mut out, b, "ecx");
                    out.push("cmp eax, ecx".into());
                    let jcc = match (op, signed) {
                        (BinOp::Eq, _) => "je",
                        (BinOp::Ne, _) => "jne",
                        (BinOp::Lt, true) => "jl",
                        (BinOp::Lt, false) => "jb",
                        (BinOp::Le, true) => "jle",
                        (BinOp::Le, false) => "jbe",
                        (BinOp::Gt, true) => "jg",
                        (BinOp::Gt, false) => "ja",
                        (BinOp::Ge, true) => "jge",
                        (BinOp::Ge, false) => "jae",
                        _ => "jne",
                    };
                    out.push(format!("{} {}", jcc, lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("jmp {}", lbl(&f.name, f_blk)));
                    }
                } else {
                    load_v(&mut out, cond, "eax");
                    out.push("test eax, eax".into());
                    out.push(format!("jne {}", lbl(&f.name, t_blk)));
                    if f_blk != bi + 1 {
                        out.push(format!("jmp {}", lbl(&f.name, f_blk)));
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                load_v(&mut out, v, "eax");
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
