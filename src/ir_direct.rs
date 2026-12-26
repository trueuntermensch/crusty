//! Direct machine-code emission (`DirectChunk`) for non-`x86_64` targets
//! (`aarch64`, `riscv64`, `arm`, `i386`, `loongarch64`, `ppc64le`),
//! bypassing the textual `.s` round-trip.

#[cfg(feature = "aarch64")]
use crate::asm::Kind;
use crate::asm::{DirectChunk, DirectFix};
use crate::ast::{BinOp, SymId, UnOp};
use crate::elf::STT_FUNC;
#[cfg(feature = "aarch64")]
use crate::ir::IrTy;
use crate::ir::{has_alloca, has_float, IrFunc, IrOp, IrTerm, VReg};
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

fn finish_chunk(name: &str, is_static: bool, data: Vec<u8>, fixups: Vec<DirectFix>) -> DirectChunk {
    let sz = data.len() as u64;
    let globals = if is_static {
        Vec::new()
    } else {
        vec![name.to_string()]
    };
    DirectChunk {
        data,
        labels: vec![(name.to_string(), 0)],
        globals,
        sym_types: vec![(name.to_string(), STT_FUNC)],
        sym_sizes: vec![(name.to_string(), sz)],
        fixups,
    }
}

fn check_single_block(
    f: &IrFunc,
    allow_calls: bool,
    max_params: usize,
) -> Option<&[crate::ir::IrInst]> {
    if (!allow_calls && f.has_calls)
        || f.blocks.len() != 1
        || f.params.len() > max_params
        || has_alloca(f)
        || has_float(f)
    {
        return None;
    }
    if f.blocks[0].insts.len() > 64 || !matches!(f.blocks[0].term, IrTerm::Return(_)) {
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
    let insts = check_single_block(f, true, 6)?;
    let blk = &f.blocks[0];
    if f.has_calls && f.params.len() > 4 {
        return None;
    }
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    let mut code = Vec::new();
    let mut fixups = Vec::new();
    if f.has_calls {
        // STP x29, x30, [sp, #-16]! ; STP x19, x20, [sp, #-16]! ; STP x21, x22, [sp, #-16]!
        code.extend_from_slice(&0xA9BF_7BFDu32.to_le_bytes());
        code.extend_from_slice(&0xA9BF_53F3u32.to_le_bytes());
        code.extend_from_slice(&0xA9BF_5BF5u32.to_le_bytes());
        for (i, &p) in f.params.iter().enumerate() {
            let pr = 19 + i as u32;
            a64_emit_mov_rr(&mut code, true, pr, i as u32);
            param_map.insert(p, pr);
        }
    } else {
        for (i, &p) in f.params.iter().enumerate() {
            param_map.insert(p, i as u32);
        }
    }
    const A64_TMPS: [u32; 7] = [9, 10, 11, 12, 13, 14, 15];
    const A64_CALL_TMPS: [u32; 4] = [23, 24, 25, 26]; // callee-saved when has_calls
    let pool: &[u32] = if f.has_calls {
        &A64_CALL_TMPS
    } else {
        &A64_TMPS
    };
    if f.has_calls {
        // Save x23, x24, x25, x26 too
        code.extend_from_slice(&0xA9BF_63F7u32.to_le_bytes());
        code.extend_from_slice(&0xA9BF_6BF9u32.to_le_bytes());
    }
    let mut next_tmp = 0usize;
    for inst in insts {
        let is64 = inst.ty.is_64();
        let sf = if is64 { 1u32 << 31 } else { 0 };
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                a64_emit_imm(&mut code, rd, *c as u64);
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                a64_emit_mov_rr(&mut code, is64, rd, pr);
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                a64_emit_mov_rr(&mut code, is64, rd, sr);
            }
            IrOp::UnaryOp(op, s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                match op {
                    UnOp::Neg => {
                        let ins = sf | 0x4B00_03E0 | ((sr & 31) << 16) | (rd & 31);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    UnOp::BitNot => {
                        let ins = sf | 0x2A20_03E0 | ((sr & 31) << 16) | (rd & 31);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    _ => return None,
                }
            }
            IrOp::Cast(to, s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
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
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                let w64 = f.vreg_tys[*a].is_64() || f.vreg_tys[*b].is_64();
                let bsf = if w64 { 1u32 << 31 } else { 0 };
                let ins = match op {
                    BinOp::Add => {
                        bsf | 0x0B00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::Sub => {
                        bsf | 0x4B00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::BitAnd => {
                        bsf | 0x0A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::BitOr => {
                        bsf | 0x2A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::BitXor => {
                        bsf | 0x4A00_0000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::Shl => {
                        bsf | 0x1AC0_2000 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    BinOp::Shr => {
                        let op2 = if f.vreg_tys[*a].is_signed() {
                            0x1AC0_2800
                        } else {
                            0x1AC0_2400
                        };
                        bsf | op2 | ((rb & 31) << 16) | ((ra & 31) << 5) | (rd & 31)
                    }
                    _ => return None,
                };
                code.extend_from_slice(&ins.to_le_bytes());
            }
            IrOp::Call {
                name,
                args,
                varargs,
                ret_void,
            } if !*varargs && args.len() <= 6 => {
                for (ai, &av) in args.iter().enumerate() {
                    let ar = *reg_map.get(&av)?;
                    a64_emit_mov_rr(&mut code, f.vreg_tys[av].is_64(), ai as u32, ar);
                }
                let off = code.len() as u64;
                code.extend_from_slice(&0x9400_0000u32.to_le_bytes()); // BL sym
                fixups.push(DirectFix {
                    off,
                    field_off: off,
                    kind: Kind::A64Branch26,
                    sym: name.clone(),
                    add: 0,
                });
                if !*ret_void {
                    if let Some(d) = inst.dst {
                        let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                        a64_emit_mov_rr(&mut code, is64, rd, 0);
                    }
                }
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        a64_emit_mov_rr(&mut code, f.ret_ty.is_none_or(|t| t.is_64()), 0, r);
    }
    if f.has_calls {
        code.extend_from_slice(&0xA8C1_6BF9u32.to_le_bytes());
        code.extend_from_slice(&0xA8C1_63F7u32.to_le_bytes());
        code.extend_from_slice(&0xA8C1_5BF5u32.to_le_bytes());
        code.extend_from_slice(&0xA8C1_53F3u32.to_le_bytes());
        code.extend_from_slice(&0xA8C1_7BFDu32.to_le_bytes());
    }
    // RET (0xD65F03C0)
    code.extend_from_slice(&0xD65F_03C0u32.to_le_bytes());
    Some(finish_chunk(&f.name, f.is_static, code, fixups))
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
    let insts = check_single_block(f, false, 6)?;
    let blk = &f.blocks[0];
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
                        let f7 = if f.vreg_tys[*a].is_signed() {
                            0x20
                        } else {
                            0x00
                        };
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
    Some(finish_chunk(&f.name, f.is_static, code, Vec::new()))
}

#[cfg(feature = "i386")]
pub fn emit_i386_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_single_block(f, false, 4)?;
    let blk = &f.blocks[0];
    let mut param_off: HashMap<SymId, u8> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_off.insert(p, (4 + i * 4) as u8);
    }
    const X86_TMPS: [u32; 2] = [1, 2]; // ecx, edx
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    for inst in insts {
        if inst.ty.is_64() {
            return None;
        }
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &X86_TMPS, d)?;
                code.push(0xB8 + rd as u8);
                code.extend_from_slice(&(*c as i32).to_le_bytes());
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &off = param_off.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &X86_TMPS, d)?;
                code.extend_from_slice(&[0x8B, 0x44 | ((rd as u8) << 3), 0x24, off]);
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &X86_TMPS, d)?;
                if rd != sr {
                    code.extend_from_slice(&[0x89, 0xC0 | ((sr as u8) << 3) | (rd as u8)]);
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &X86_TMPS, d)?;
                if rd != ra {
                    code.extend_from_slice(&[0x89, 0xC0 | ((ra as u8) << 3) | (rd as u8)]);
                }
                let opcode = match op {
                    BinOp::Add => 0x01u8,
                    BinOp::Sub => 0x29u8,
                    BinOp::BitAnd => 0x21u8,
                    BinOp::BitOr => 0x09u8,
                    BinOp::BitXor => 0x31u8,
                    _ => return None,
                };
                code.extend_from_slice(&[opcode, 0xC0 | ((rb as u8) << 3) | (rd as u8)]);
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        if r != 0 {
            code.extend_from_slice(&[0x89, 0xC0 | ((r as u8) << 3)]);
        }
    }
    code.push(0xC3);
    Some(finish_chunk(&f.name, f.is_static, code, Vec::new()))
}

#[cfg(feature = "arm")]
pub fn emit_arm_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_single_block(f, false, 4)?;
    let blk = &f.blocks[0];
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_map.insert(p, i as u32);
    }
    let pool: &[u32] = if f.params.len() <= 2 {
        &[12, 3, 2]
    } else {
        &[12]
    };
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    for inst in insts {
        if inst.ty.is_64() {
            return None;
        }
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                let v = *c as u32;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                let lo = v & 0xFFFF;
                let ins_lo = 0xE300_0000 | ((lo >> 12) << 16) | (rd << 12) | (lo & 0xFFF);
                code.extend_from_slice(&ins_lo.to_le_bytes());
                let hi = v >> 16;
                if hi != 0 {
                    let ins_hi = 0xE340_0000 | ((hi >> 12) << 16) | (rd << 12) | (hi & 0xFFF);
                    code.extend_from_slice(&ins_hi.to_le_bytes());
                }
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                if rd != pr {
                    code.extend_from_slice(&(0xE1A0_0000 | (rd << 12) | pr).to_le_bytes());
                }
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                if rd != sr {
                    code.extend_from_slice(&(0xE1A0_0000 | (rd << 12) | sr).to_le_bytes());
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, pool, d)?;
                let ins = match op {
                    BinOp::Add => 0xE080_0000 | (ra << 16) | (rd << 12) | rb,
                    BinOp::Sub => 0xE040_0000 | (ra << 16) | (rd << 12) | rb,
                    BinOp::BitAnd => 0xE000_0000 | (ra << 16) | (rd << 12) | rb,
                    BinOp::BitOr => 0xE180_0000 | (ra << 16) | (rd << 12) | rb,
                    BinOp::BitXor => 0xE020_0000 | (ra << 16) | (rd << 12) | rb,
                    _ => return None,
                };
                code.extend_from_slice(&ins.to_le_bytes());
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        if r != 0 {
            code.extend_from_slice(&(0xE1A0_0000 | r).to_le_bytes());
        }
    }
    code.extend_from_slice(&0xE12F_FF1Eu32.to_le_bytes());
    Some(finish_chunk(&f.name, f.is_static, code, Vec::new()))
}

#[cfg(feature = "loongarch64")]
pub fn emit_loongarch64_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_single_block(f, false, 6)?;
    let blk = &f.blocks[0];
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_map.insert(p, 4 + i as u32);
    }
    const LA_TMPS: [u32; 7] = [12, 13, 14, 15, 16, 17, 18];
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    let la_3r = |op17: u32, rk: u32, rj: u32, rd: u32| -> u32 {
        (op17 << 15) | ((rk & 31) << 10) | ((rj & 31) << 5) | (rd & 31)
    };
    let la_addi_d = |imm12: i32, rj: u32, rd: u32| -> u32 {
        (0x00B << 22) | (((imm12 as u32) & 0xfff) << 10) | ((rj & 31) << 5) | (rd & 31)
    };
    for inst in insts {
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                if !(-2048..=2047).contains(c) {
                    return None;
                }
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &LA_TMPS, d)?;
                code.extend_from_slice(&la_addi_d(*c as i32, 0, rd).to_le_bytes());
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &LA_TMPS, d)?;
                if rd != pr {
                    code.extend_from_slice(&la_addi_d(0, pr, rd).to_le_bytes());
                }
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &LA_TMPS, d)?;
                if rd != sr {
                    code.extend_from_slice(&la_addi_d(0, sr, rd).to_le_bytes());
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &LA_TMPS, d)?;
                let w64 = f.vreg_tys[*a].is_64() || f.vreg_tys[*b].is_64();
                let op17 = match op {
                    BinOp::Add => {
                        if w64 {
                            0x00021
                        } else {
                            0x00020
                        }
                    }
                    BinOp::Sub => {
                        if w64 {
                            0x00023
                        } else {
                            0x00022
                        }
                    }
                    BinOp::BitAnd => 0x00029,
                    BinOp::BitOr => 0x0002A,
                    BinOp::BitXor => 0x0002B,
                    BinOp::Mul => {
                        if w64 {
                            0x0003B
                        } else {
                            0x00038
                        }
                    }
                    _ => return None,
                };
                code.extend_from_slice(&la_3r(op17, rb, ra, rd).to_le_bytes());
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        if r != 4 {
            code.extend_from_slice(&la_addi_d(0, r, 4).to_le_bytes());
        }
    }
    code.extend_from_slice(&((0x13u32 << 26) | (1 << 5)).to_le_bytes());
    Some(finish_chunk(&f.name, f.is_static, code, Vec::new()))
}

#[cfg(feature = "ppc64le")]
pub fn emit_ppc64le_direct(f: &IrFunc) -> Option<DirectChunk> {
    let insts = check_single_block(f, false, 6)?;
    let blk = &f.blocks[0];
    let mut param_map: HashMap<SymId, u32> = HashMap::new();
    for (i, &p) in f.params.iter().enumerate() {
        param_map.insert(p, 3 + i as u32);
    }
    const PPC_TMPS: [u32; 4] = [9, 10, 11, 12];
    let mut reg_map: HashMap<VReg, u32> = HashMap::new();
    let mut next_tmp = 0usize;
    let mut code = Vec::new();
    let ppc_xo = |po: u32, rt: u32, ra: u32, rb: u32, xo: u32| -> u32 {
        (po << 26) | ((rt & 31) << 21) | ((ra & 31) << 16) | ((rb & 31) << 11) | ((xo & 0x3ff) << 1)
    };
    let ppc_logic = |rt: u32, ra: u32, rb: u32, xo: u32| -> u32 {
        (31 << 26) | ((ra & 31) << 21) | ((rt & 31) << 16) | ((rb & 31) << 11) | ((xo & 0x3ff) << 1)
    };
    for inst in insts {
        match &inst.op {
            IrOp::Const(c) => {
                let d = inst.dst?;
                if !(-32768..=32767).contains(c) {
                    return None;
                }
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &PPC_TMPS, d)?;
                let ins = (14u32 << 26) | (rd << 21) | ((*c as u32) & 0xFFFF);
                code.extend_from_slice(&ins.to_le_bytes());
            }
            IrOp::LoadLocal(sym) => {
                let d = inst.dst?;
                let &pr = param_map.get(sym)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &PPC_TMPS, d)?;
                if rd != pr {
                    code.extend_from_slice(&ppc_logic(rd, pr, pr, 444).to_le_bytes());
                }
            }
            IrOp::Copy(s) => {
                let d = inst.dst?;
                let sr = *reg_map.get(s)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &PPC_TMPS, d)?;
                if rd != sr {
                    code.extend_from_slice(&ppc_logic(rd, sr, sr, 444).to_le_bytes());
                }
            }
            IrOp::BinOp(op, a, b) => {
                let d = inst.dst?;
                let ra = *reg_map.get(a)?;
                let rb = *reg_map.get(b)?;
                let rd = alloc_scratch(&mut reg_map, &mut next_tmp, &PPC_TMPS, d)?;
                let w64 = f.vreg_tys[*a].is_64() || f.vreg_tys[*b].is_64();
                let ins = match op {
                    BinOp::Add => ppc_xo(31, rd, ra, rb, 266),
                    BinOp::Sub => ppc_xo(31, rd, rb, ra, 40),
                    BinOp::BitAnd => ppc_logic(rd, ra, rb, 28),
                    BinOp::BitOr => ppc_logic(rd, ra, rb, 444),
                    BinOp::BitXor => ppc_logic(rd, ra, rb, 316),
                    BinOp::Mul => ppc_xo(31, rd, ra, rb, if w64 { 233 } else { 235 }),
                    _ => return None,
                };
                code.extend_from_slice(&ins.to_le_bytes());
            }
            _ => return None,
        }
    }
    if let IrTerm::Return(Some(rv)) = blk.term {
        let r = *reg_map.get(&rv)?;
        if r != 3 {
            code.extend_from_slice(&ppc_logic(3, r, r, 444).to_le_bytes());
        }
    }
    code.extend_from_slice(&0x4E80_0020u32.to_le_bytes());
    Some(finish_chunk(&f.name, f.is_static, code, Vec::new()))
}
