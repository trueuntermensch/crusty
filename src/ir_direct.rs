//! Direct machine-code emission (`DirectChunk`) for `aarch64` and `riscv64`
//! leaf integer IR functions, bypassing the textual `.s` round-trip.

use crate::asm::DirectChunk;
use crate::ast::{BinOp, SymId, UnOp};
use crate::elf::STT_FUNC;
use crate::ir::{has_alloca, IrFunc, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;

fn alloc_scratch(
    reg_map: &mut HashMap<VReg, u32>,
    next: &mut usize,
    pool: &[u32],
    v: VReg,
) -> Option<u32> {
    if let Some(&r) = reg_map.get(&v) {
        return Some(r);
    }
    if *next >= pool.len() {
        return None;
    }
    let r = pool[*next];
    *next += 1;
    reg_map.insert(v, r);
    Some(r)
}

fn check_leaf_single_block(f: &IrFunc) -> Option<&[crate::ir::IrInst]> {
    if f.has_calls || f.blocks.len() != 1 || f.params.len() > 6 || has_alloca(f) {
        return None;
    }
    if f.blocks[0].insts.len() > 64 {
        return None;
    }
    Some(&f.blocks[0].insts)
}

#[cfg(feature = "aarch64")]
fn a64_emit_imm(code: &mut Vec<u8>, rd: u32, imm: u64) {
    let lo = (imm & 0xffff) as u32;
    // MOVZ Xd, #lo
    let ins = 0xD280_0000 | (lo << 5) | (rd & 31);
    code.extend_from_slice(&ins.to_le_bytes());
    for shift in [16u32, 32, 48] {
        let part = ((imm >> shift) & 0xffff) as u32;
        if part != 0 {
            let hw = shift / 16;
            let movk = 0xF280_0000 | (hw << 21) | (part << 5) | (rd & 31);
            code.extend_from_slice(&movk.to_le_bytes());
        }
    }
}

#[cfg(feature = "aarch64")]
fn a64_emit_mov_rr(code: &mut Vec<u8>, is64: bool, rd: u32, rm: u32) {
    if rd == rm {
        return;
    }
    // ORR Xd/Wd, XZR/WZR, Xm/Wm
    let sf = if is64 { 1u32 << 31 } else { 0 };
    let ins = sf | 0x2A00_03E0 | ((rm & 31) << 16) | (rd & 31);
    code.extend_from_slice(&ins.to_le_bytes());
}

#[cfg(feature = "aarch64")]
pub fn emit_aarch64_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_leaf_single_block(f)?;
    let blk = &f.blocks[0];
    if !matches!(blk.term, IrTerm::Return(_)) {
        return None;
    }
    // Scratch registers x9..x15 (7 caller-saved temporaries) + x0..x5 for params.
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_map.insert(p, i as u32);
    }
    const A64_TMPS: [u32; 7] = [9, 10, 11, 12, 13, 14, 15];
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    for inst in insts {
        let is64 = inst.ty.is_64();
        let sf = if is64 { 1u32 << 31 } else { 0 };
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                a64_emit_imm(&mut code, rd, *c as u64);
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                a64_emit_mov_rr(&mut code, is64, rd, pr);
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                a64_emit_mov_rr(&mut code, is64, rd, sr);
            }
            IrOp::UnaryOp(op, s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                match op {
                    UnOp::Neg => {
                        // SUB rd, xzr, sr
                        let ins = sf | 0x4B00_03E0 | ((sr & 31) << 16) | (rd & 31);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    UnOp::BitNot => {
                        // ORN rd, xzr, sr
                        let ins = sf | 0x2A20_03E0 | ((sr & 31) << 16) | (rd & 31);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    _ => return None,
                }
            }
            IrOp::Cast(to, s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                match to {
                    IrTy::I32 | IrTy::U32 | IrTy::I64 | IrTy::U64 => {
                        a64_emit_mov_rr(&mut code, to.is_64(), rd, sr);
                    }
                    _ => return None,
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &A64_TMPS, d)?;
                let w64 = f.vreg_tys[*a].is_64() || f.vreg_tys[*b].is_64();
                let bsf = if w64 { 1u32 << 31 } else { 0 };
                let ins = match op {
                    BinOp::Add => bsf | 0x0B00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::Sub => bsf | 0x4B00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::BitAnd => bsf | 0x0A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::BitOr => bsf | 0x2A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::BitXor => bsf | 0x4A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::Shl => bsf | 0x1AC0_2000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31),
                    BinOp::Shr => {
                        let op2 = if f.vreg_tys[*a].is_signed() { 0x1AC0_2800 } else { 0x1AC0_2400 };
                        bsf | op2 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    _ => return None,
                };
                code.extend_from_slice(&ins.to_le_bytes());
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        a64_emit_mov_rr(&mut code, f.ret_ty.map_or(true, |t| t.is_64()), 0, r);
    }
    // RET (0xD65F03C0)
    code.extend_from_slice(&0xD65F_03C0u32.to_le_bytes());
    let sz = code.len() as u64;
    let globals = if f.is_static { Vec::new() } else { vec![f.name.clone()] };
    Some(DirectChunk {
        data: code,
        labels: vec![(f.name.clone(), 0)],
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), sz)],
        fixups: Vec::new(),
    })
}

#[cfg(feature = "riscv64")]
fn rv_r(funct7: u32, rs2: u32, rs1: u32, funct3: u32, rd: u32, opcode: u32) -> u32 {
    ((funct7 & 0x7f) << 25)
        | ((rs2 & 31) << 20)
        | ((rs1 & 31) << 15)
        | ((funct3 & 7) << 12)
        | ((rd & 31) << 7)
        | (opcode & 0x7f)
}

#[cfg(feature = "riscv64")]
fn rv_i(imm: i32, rs1: u32, funct3: u32, rd: u32, opcode: u32) -> u32 {
    (((imm as u32) & 0xfff) << 20)
        | ((rs1 & 31) << 15)
        | ((funct3 & 7) << 12)
        | ((rd & 31) << 7)
        | (opcode & 0x7f)
}

#[cfg(feature = "riscv64")]
pub fn emit_riscv64_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_leaf_single_block(f)?;
    let blk = &f.blocks[0];
    if !matches!(blk.term, IrTerm::Return(_)) {
        return None;
    }
    // Temporaries t0..t6 = x5,x6,x7,x28,x29,x30,x31; params a0..a5 = x10..x15.
    const TMPS: [u32; 7] = [5, 6, 7, 28, 29, 30, 31];
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_map.insert(p, 10 + i as u32);
    }
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    for inst in insts {
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                if !(-2048..=2047).contains(c) {
                    return None;
                }
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &TMPS, d)?;
                // ADDI rd, x0, imm
                code.extend_from_slice(&rv_i(*c as i32, 0, 0, rd, 0x13).to_le_bytes());
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &TMPS, d)?;
                if rd != pr {
                    code.extend_from_slice(&rv_i(0, pr, 0, rd, 0x13).to_le_bytes());
                }
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &TMPS, d)?;
                if rd != sr {
                    code.extend_from_slice(&rv_i(0, sr, 0, rd, 0x13).to_le_bytes());
                }
            }
            IrOp::UnaryOp(op, s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &TMPS, d)?;
                match op {
                    UnOp::Neg => {
                        let op_code = if inst.ty.is_64() { 0x33 } else { 0x3B };
                        code.extend_from_slice(&rv_r(0x20, sr, 0, 0, rd, op_code).to_le_bytes());
                    }
                    UnOp::BitNot => {
                        code.extend_from_slice(&rv_i(-1, sr, 4, rd, 0x13).to_le_bytes());
                    }
                    _ => return None,
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &TMPS, d)?;
                let w64 = f.vreg_tys[*a].is_64() || f.vreg_tys[*b].is_64();
                let opcode = if w64 { 0x33 } else { 0x3B };
                let ins = match op {
                    BinOp::Add => rv_r(0x00, rb, ra, 0, rd, opcode),
                    BinOp::Sub => rv_r(0x20, rb, ra, 0, rd, opcode),
                    BinOp::BitAnd => rv_r(0x00, rb, ra, 7, rd, 0x33),
                    BinOp::BitOr => rv_r(0x00, rb, ra, 6, rd, 0x33),
                    BinOp::BitXor => rv_r(0x00, rb, ra, 4, rd, 0x33),
                    BinOp::Shl => rv_r(0x00, rb, ra, 1, rd, opcode),
                    BinOp::Shr => {
                        let f7 = if f.vreg_tys[*a].is_signed() { 0x20 } else { 0x00 };
                        rv_r(f7, rb, ra, 5, rd, opcode)
                    }
                    _ => return None,
                };
                code.extend_from_slice(&ins.to_le_bytes());
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        if r != 10 {
            code.extend_from_slice(&rv_i(0, r, 0, 10, 0x13).to_le_bytes());
        }
    }
    // RET = JALR x0, 0(x1)
    code.extend_from_slice(&rv_i(0, 1, 0, 0, 0x67).to_le_bytes());
    let sz = code.len() as u64;
    let globals = if f.is_static { Vec::new() } else { vec![f.name.clone()] };
    Some(DirectChunk {
        data: code,
        labels: vec![(f.name.clone(), 0)],
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), sz)],
        fixups: Vec::new(),
    })
}
