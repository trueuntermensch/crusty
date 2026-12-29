//! Direct x86-64 machine-code emitter from CFG IR (`crate::ir`).
//! Emits raw x86-64 bytes, labels, symbols, and ELF fixups directly into
//! `crate::asm::DirectChunk`, bypassing assembly text formatting and parsing.

use crate::asm::{DirectChunk, DirectFix, Kind};
use crate::ast::{BinOp, SymId, UnOp};
use crate::elf::STT_FUNC;
use crate::ir::{IrFunc, IrInst, IrOp, IrTerm, IrTy, VReg};
use std::collections::{HashMap, HashSet};

// System V AMD64 register encodings.
const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSP: u8 = 4;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R10: u8 = 10;
const R11: u8 = 11;
const R12: u8 = 12;
const R13: u8 = 13;
const R14: u8 = 14;
const R15: u8 = 15;

const ARG_REGS: [u8; 6] = [RDI, RSI, RDX, RCX, R8, R9];
const CALLEE_REGS: [u8; 5] = [RBX, R12, R13, R14, R15];
const SCRATCH_LEAF_REGS: [u8; 2] = [R8, R9]; // R10/R11 kept free as temps

#[derive(Clone, Copy)]
enum Loc {
    Reg(u8),
    Spill(i32), // negative offset from %rbp
}

#[derive(Clone)]
enum VLoc {
    Const(i64),
    StrLabel(String),
    LocalAlias(SymId),
    Home(Loc),
}

struct X86Buf {
    code: Vec<u8>,
    labels: Vec<(String, u64)>,
    block_offs: Vec<Option<usize>>,
    /// (patch_offset_of_rel32, target_block_id)
    local_patches: Vec<(usize, usize)>,
    fixups: Vec<DirectFix>,
}

impl X86Buf {
    fn new(num_blocks: usize) -> Self {
        Self {
            code: Vec::with_capacity(num_blocks * 48 + 64),
            labels: Vec::new(),
            block_offs: vec![None; num_blocks],
            local_patches: Vec::new(),
            fixups: Vec::new(),
        }
    }

    #[inline]
    fn pos(&self) -> usize {
        self.code.len()
    }

    #[inline]
    fn emit1(&mut self, b: u8) {
        self.code.push(b);
    }

    #[inline]
    fn emit2(&mut self, a: u8, b: u8) {
        self.code.push(a);
        self.code.push(b);
    }

    #[inline]
    fn emit_i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_u64(&mut self, v: u64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let byte = 0x40
            | ((w as u8) << 3)
            | (((r >> 3) & 1) << 2)
            | (((x >> 3) & 1) << 1)
            | ((b >> 3) & 1);
        if byte != 0x40 {
            self.code.push(byte);
        }
    }

    #[inline]
    fn rex_byte(&mut self, w: bool, r: u8, x: u8, b: u8, force: bool) {
        let byte = 0x40
            | ((w as u8) << 3)
            | (((r >> 3) & 1) << 2)
            | (((x >> 3) & 1) << 1)
            | ((b >> 3) & 1);
        if byte != 0x40 || force {
            self.code.push(byte);
        }
    }

    #[inline]
    fn modrm(&mut self, md: u8, reg: u8, rm: u8) {
        self.code
            .push(((md & 3) << 6) | ((reg & 7) << 3) | (rm & 7));
    }

    /// Emit ModRM (+ optional SIB/disp) for `[base + disp]`.
    fn mem_disp(&mut self, reg: u8, base: u8, disp: i32) {
        let b7 = base & 7;
        if disp == 0 && b7 != 5 {
            self.modrm(0, reg, b7);
            if b7 == 4 {
                self.emit1(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.modrm(1, reg, b7);
            if b7 == 4 {
                self.emit1(0x24);
            }
            self.emit1(disp as u8);
        } else {
            self.modrm(2, reg, b7);
            if b7 == 4 {
                self.emit1(0x24);
            }
            self.emit_i32(disp);
        }
    }

    fn push_r(&mut self, r: u8) {
        if r >= 8 {
            self.emit1(0x41);
        }
        self.emit1(0x50 + (r & 7));
    }

    fn pop_r(&mut self, r: u8) {
        if r >= 8 {
            self.emit1(0x41);
        }
        self.emit1(0x58 + (r & 7));
    }

    fn ret(&mut self) {
        self.emit1(0xC3);
    }

    fn mov_rr(&mut self, is64: bool, src: u8, dst: u8) {
        if src == dst && is64 {
            return;
        }
        self.rex(is64, src, 0, dst);
        self.emit1(0x89);
        self.modrm(3, src, dst);
    }

    fn mov_imm(&mut self, is64: bool, imm: i64, dst: u8) {
        if imm == 0 {
            // xorl dst32, dst32 (zero-extends to 64-bit too)
            self.rex(false, dst, 0, dst);
            self.emit1(0x31);
            self.modrm(3, dst, dst);
        } else if !is64 || (imm >= 0 && imm <= u32::MAX as i64) {
            if dst >= 8 {
                self.emit1(0x41);
            }
            self.emit1(0xB8 + (dst & 7));
            self.emit_u32(imm as u32);
        } else if imm >= i32::MIN as i64 && imm <= i32::MAX as i64 {
            self.rex(true, 0, 0, dst);
            self.emit1(0xC7);
            self.modrm(3, 0, dst);
            self.emit_i32(imm as i32);
        } else {
            self.rex(true, 0, 0, dst);
            self.emit1(0xB8 + (dst & 7));
            self.emit_u64(imm as u64);
        }
    }

    fn mov_load(&mut self, is64: bool, base: u8, disp: i32, dst: u8) {
        self.rex(is64, dst, 0, base);
        self.emit1(0x8B);
        self.mem_disp(dst, base, disp);
    }

    fn mem_sib(&mut self, reg: u8, base: u8, idx: u8, scale: u8, disp: i32) {
        let ss = match scale {
            1 => 0,
            2 => 1,
            4 => 2,
            _ => 3,
        };
        let sib = (ss << 6) | ((idx & 7) << 3) | (base & 7);
        if disp == 0 && (base & 7) != 5 {
            self.modrm(0, reg, 4);
            self.emit1(sib);
        } else if (-128..=127).contains(&disp) {
            self.modrm(1, reg, 4);
            self.emit1(sib);
            self.emit1(disp as i8 as u8);
        } else {
            self.modrm(2, reg, 4);
            self.emit1(sib);
            self.emit_u32(disp as u32);
        }
    }

    fn mov_load_sib(&mut self, is64: bool, base: u8, idx: u8, scale: u8, disp: i32, dst: u8) {
        self.rex(is64, dst, idx, base);
        self.emit1(0x8B);
        self.mem_sib(dst, base, idx, scale, disp);
    }

    fn mov_store_sib(&mut self, is64: bool, src: u8, base: u8, idx: u8, scale: u8, disp: i32) {
        self.rex(is64, src, idx, base);
        self.emit1(0x89);
        self.mem_sib(src, base, idx, scale, disp);
    }

    fn cmovne_rr(&mut self, is64: bool, dst: u8, src: u8) {
        self.rex(is64, dst, 0, src);
        self.emit1(0x0F);
        self.emit1(0x45);
        self.modrm(3, dst, src);
    }

    fn mov_store(&mut self, is64: bool, src: u8, base: u8, disp: i32) {
        self.rex(is64, src, 0, base);
        self.emit1(0x89);
        self.mem_disp(src, base, disp);
    }

    fn mov_store_b(&mut self, src: u8, base: u8, disp: i32) {
        self.rex_byte(false, src, 0, base, src >= 4);
        self.emit1(0x88);
        self.mem_disp(src, base, disp);
    }

    fn mov_store_w(&mut self, src: u8, base: u8, disp: i32) {
        self.emit1(0x66);
        self.rex(false, src, 0, base);
        self.emit1(0x89);
        self.mem_disp(src, base, disp);
    }

    fn movzx_b(&mut self, base: u8, disp: i32, dst: u8) {
        self.rex(false, dst, 0, base);
        self.emit2(0x0F, 0xB6);
        self.mem_disp(dst, base, disp);
    }

    fn movsx_b(&mut self, base: u8, disp: i32, dst: u8) {
        self.rex(false, dst, 0, base);
        self.emit2(0x0F, 0xBE);
        self.mem_disp(dst, base, disp);
    }

    fn movzx_w(&mut self, base: u8, disp: i32, dst: u8) {
        self.rex(false, dst, 0, base);
        self.emit2(0x0F, 0xB7);
        self.mem_disp(dst, base, disp);
    }

    fn movsx_w(&mut self, base: u8, disp: i32, dst: u8) {
        self.rex(false, dst, 0, base);
        self.emit2(0x0F, 0xBF);
        self.mem_disp(dst, base, disp);
    }

    fn movzx_br(&mut self, src: u8, dst: u8) {
        self.rex_byte(false, dst, 0, src, src >= 4);
        self.emit2(0x0F, 0xB6);
        self.modrm(3, dst, src);
    }

    fn movsx_br(&mut self, src: u8, dst: u8) {
        self.rex_byte(false, dst, 0, src, src >= 4);
        self.emit2(0x0F, 0xBE);
        self.modrm(3, dst, src);
    }

    fn movzx_wr(&mut self, src: u8, dst: u8) {
        self.rex(false, dst, 0, src);
        self.emit2(0x0F, 0xB7);
        self.modrm(3, dst, src);
    }

    fn movsx_wr(&mut self, src: u8, dst: u8) {
        self.rex(false, dst, 0, src);
        self.emit2(0x0F, 0xBF);
        self.modrm(3, dst, src);
    }

    fn movslq(&mut self, src: u8, dst: u8) {
        self.rex(true, dst, 0, src);
        self.emit1(0x63);
        self.modrm(3, dst, src);
    }

    fn lea_rip(&mut self, sym: String, dst: u8) {
        self.rex(true, dst, 0, 0);
        self.emit1(0x8D);
        self.modrm(0, dst, 5);
        let off = self.pos() as u64;
        self.emit_i32(0);
        self.fixups.push(DirectFix {
            off,
            field_off: off,
            kind: Kind::PcRel32,
            sym,
            add: 0,
        });
    }

    fn alu_rr(&mut self, is64: bool, op: u8, src: u8, dst: u8) {
        self.rex(is64, src, 0, dst);
        self.emit1(op);
        self.modrm(3, src, dst);
    }

    fn alu_ri(&mut self, is64: bool, ext: u8, imm: i32, dst: u8) {
        self.rex(is64, 0, 0, dst);
        if (-128..=127).contains(&imm) {
            self.emit1(0x83);
            self.modrm(3, ext, dst);
            self.emit1(imm as u8);
        } else {
            self.emit1(0x81);
            self.modrm(3, ext, dst);
            self.emit_i32(imm);
        }
    }

    fn imul_rr(&mut self, is64: bool, src: u8, dst: u8) {
        self.rex(is64, dst, 0, src);
        self.emit2(0x0F, 0xAF);
        self.modrm(3, dst, src);
    }

    fn imul_rri(&mut self, is64: bool, src: u8, imm: i32, dst: u8) {
        self.rex(is64, dst, 0, src);
        if (-128..=127).contains(&imm) {
            self.emit1(0x6B);
            self.modrm(3, dst, src);
            self.emit1(imm as i8 as u8);
        } else {
            self.emit1(0x69);
            self.modrm(3, dst, src);
            self.emit_i32(imm);
        }
    }

    fn shift_ri(&mut self, is64: bool, ext: u8, amt: u8, dst: u8) {
        let a = if is64 { amt & 63 } else { amt & 31 };
        if a == 0 {
            return;
        }
        self.rex(is64, 0, 0, dst);
        self.emit1(0xC1);
        self.modrm(3, ext, dst);
        self.emit1(a);
    }

    fn shift_cl(&mut self, is64: bool, ext: u8, dst: u8) {
        self.rex(is64, 0, 0, dst);
        self.emit1(0xD3);
        self.modrm(3, ext, dst);
    }

    fn cdq_cqo(&mut self, is64: bool) {
        if is64 {
            self.emit1(0x48);
        }
        self.emit1(0x99);
    }

    fn idiv_r(&mut self, is64: bool, r: u8) {
        self.rex(is64, 0, 0, r);
        self.emit1(0xF7);
        self.modrm(3, 7, r);
    }

    fn div_r(&mut self, is64: bool, r: u8) {
        self.rex(is64, 0, 0, r);
        self.emit1(0xF7);
        self.modrm(3, 6, r);
    }

    fn neg_r(&mut self, is64: bool, r: u8) {
        self.rex(is64, 0, 0, r);
        self.emit1(0xF7);
        self.modrm(3, 3, r);
    }

    fn not_r(&mut self, is64: bool, r: u8) {
        self.rex(is64, 0, 0, r);
        self.emit1(0xF7);
        self.modrm(3, 2, r);
    }

    fn cmp_rr(&mut self, is64: bool, rhs: u8, lhs: u8) {
        self.alu_rr(is64, 0x39, rhs, lhs);
    }

    fn cmp_ri(&mut self, is64: bool, imm: i32, lhs: u8) {
        self.alu_ri(is64, 7, imm, lhs);
    }

    fn test_rr(&mut self, is64: bool, a: u8, b: u8) {
        self.rex(is64, a, 0, b);
        self.emit1(0x85);
        self.modrm(3, a, b);
    }

    fn setcc_al(&mut self, cc: u8) {
        self.emit2(0x0F, 0x90 + cc);
        self.emit1(0xC0);
    }

    fn jmp_block(&mut self, blk: usize) {
        self.emit1(0xE9);
        let p = self.pos();
        self.emit_i32(0);
        self.local_patches.push((p, blk));
    }

    fn jcc_block(&mut self, cc: u8, blk: usize) {
        self.emit2(0x0F, 0x80 + cc);
        let p = self.pos();
        self.emit_i32(0);
        self.local_patches.push((p, blk));
    }

    fn call_sym(&mut self, sym: String) {
        self.emit1(0xE8);
        let off = self.pos() as u64;
        self.emit_i32(0);
        self.fixups.push(DirectFix {
            off,
            field_off: off,
            kind: Kind::Plt32,
            sym,
            add: 0,
        });
    }

    fn patch_local_branches(&mut self) {
        for &(patch_off, target_blk) in &self.local_patches {
            let target_off = self.block_offs[target_blk].expect("target block emitted");
            let rel = (target_off as isize - (patch_off as isize + 4)) as i32;
            self.code[patch_off..patch_off + 4].copy_from_slice(&rel.to_le_bytes());
        }
    }
}

#[inline]
fn cmp_cc(op: BinOp, signed: bool, invert: bool) -> u8 {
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
        (BinOp::Eq, _) => 0x4,
        (BinOp::Ne, _) => 0x5,
        (BinOp::Lt, true) => 0xC,
        (BinOp::Le, true) => 0xE,
        (BinOp::Gt, true) => 0xF,
        (BinOp::Ge, true) => 0xD,
        (BinOp::Lt, false) => 0x2,
        (BinOp::Le, false) => 0x6,
        (BinOp::Gt, false) => 0x7,
        (BinOp::Ge, false) => 0x3,
        _ => 0x5,
    }
}

#[inline]
fn is_cmp_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}

#[inline]
fn fits_i32(v: i64) -> bool {
    v >= i32::MIN as i64 && v <= i32::MAX as i64
}

#[inline]
fn ty_is64(ty: IrTy) -> bool {
    ty.is_64()
}

#[inline]
fn ty_signed(ty: IrTy) -> bool {
    ty.is_signed()
}

/// Split hot pre-call live ranges out of call-crossing vregs when register pressure
/// exceeds the callee-saved pool, keeping pre-call uses in caller-saved scratch regs.
fn split_live_ranges_around_calls(f: &IrFunc) -> Option<IrFunc> {
    let mut out = f.clone();
    let mut changed = false;
    for bi in 0..out.blocks.len() {
        let mut call_idxs = Vec::new();
        for (ii, inst) in out.blocks[bi].insts.iter().enumerate() {
            if matches!(inst.op, IrOp::Call { .. }) {
                call_idxs.push(ii);
            }
        }
        if call_idxs.is_empty() {
            continue;
        }
        let first_call = call_idxs[0];
        let mut splits: Vec<(usize, VReg, VReg)> = Vec::new();
        for di in 0..first_call {
            let Some(v) = out.blocks[bi].insts[di].dst else {
                continue;
            };
            if matches!(
                out.blocks[bi].insts[di].op,
                IrOp::Const(_) | IrOp::Str(_) | IrOp::Alloca(_)
            ) {
                continue;
            }
            let pre_uses = out.blocks[bi].insts[di + 1..first_call]
                .iter()
                .filter(|i| inst_uses_vreg(&i.op, v))
                .count();
            if pre_uses < 2 {
                continue;
            }
            let post_uses_here = out.blocks[bi].insts[first_call..]
                .iter()
                .any(|i| inst_uses_vreg(&i.op, v))
                || term_uses_vreg(&out.blocks[bi].term, v);
            let used_other_blk = out.blocks.iter().enumerate().any(|(obi, ob)| {
                obi != bi
                    && (ob.insts.iter().any(|i| inst_uses_vreg(&i.op, v))
                        || term_uses_vreg(&ob.term, v))
            });
            if post_uses_here && !used_other_blk {
                let nv = out.fresh_vreg(out.vreg_tys[v]);
                splits.push((di, v, nv));
            }
        }
        if splits.len() <= CALLEE_REGS.len() {
            continue;
        }
        // Keep `v` for pre-call uses (`SCRATCH_LEAF_REGS`), copy to `nv` right before `first_call` for post-call.
        for (shift, (_, v, nv)) in splits.into_iter().enumerate() {
            let ty = out.vreg_tys[v];
            let c_pos = first_call + shift;
            out.blocks[bi].insts.insert(
                c_pos,
                crate::ir::IrInst {
                    dst: Some(nv),
                    ty,
                    op: IrOp::Copy(v),
                },
            );
            for inst in &mut out.blocks[bi].insts[c_pos + 1..] {
                replace_vreg_in_op(&mut inst.op, v, nv);
            }
            replace_vreg_in_term(&mut out.blocks[bi].term, v, nv);
            changed = true;
        }
    }
    if changed {
        Some(out)
    } else {
        None
    }
}

fn inst_uses_vreg(op: &IrOp, v: VReg) -> bool {
    match op {
        IrOp::Copy(s)
        | IrOp::UnaryOp(_, s)
        | IrOp::Cast(_, s)
        | IrOp::LoadPtr(_, s)
        | IrOp::StoreLocal(_, s) => *s == v,
        IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => *a == v || *b == v,
        IrOp::Select(c, t, e) => *c == v || *t == v || *e == v,
        IrOp::Call { args, .. } => args.contains(&v),
        IrOp::Phi(edges) => edges.iter().any(|&(_, ev)| ev == v),
        _ => false,
    }
}

fn term_uses_vreg(t: &IrTerm, v: VReg) -> bool {
    match t {
        IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => *c == v,
        _ => false,
    }
}

fn replace_vreg_in_op(op: &mut IrOp, old: VReg, new: VReg) {
    let rep = |x: &mut VReg| {
        if *x == old {
            *x = new;
        }
    };
    match op {
        IrOp::Copy(s)
        | IrOp::UnaryOp(_, s)
        | IrOp::Cast(_, s)
        | IrOp::LoadPtr(_, s)
        | IrOp::StoreLocal(_, s) => rep(s),
        IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => {
            rep(a);
            rep(b);
        }
        IrOp::Select(c, t, e) => {
            rep(c);
            rep(t);
            rep(e);
        }
        IrOp::Call { args, .. } => {
            for a in args {
                rep(a);
            }
        }
        IrOp::Phi(edges) => {
            for (_, ev) in edges {
                rep(ev);
            }
        }
        _ => {}
    }
}

fn replace_vreg_in_term(t: &mut IrTerm, old: VReg, new: VReg) {
    match t {
        IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) if *c == old => {
            *c = new;
        }
        _ => {}
    }
}

/// Emit an `IrFunc` directly into x86-64 machine bytes.
/// Returns `None` if the function uses a construct that should fall back to
/// the text emitter (e.g. >6 call args or SSE2 auto-vectorization pattern).
pub fn emit_x86_64_direct(
    f: &IrFunc,
    no_sse: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Option<DirectChunk> {
    // Reject >6 call args or float IR (handled by ir_codegen SSE emitter).
    if f.params.len() > 6 || crate::ir::has_float(f) {
        return None;
    }
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let IrOp::Call { args, .. } = &inst.op {
                if args.len() > 6 {
                    return None;
                }
            }
        }
    }
    // Vectorize unit-stride `i32`/`u32` reduction & elementwise array loops directly with AVX2 (256-bit),
    // and straight-line 4-wide i32/u32 vectorizable blocks with SSE2 SLP (128-bit).
    if !no_sse {
        if let Some(chunk) = try_emit_avx2_loop(f) {
            return Some(chunk);
        }
        if let Some(chunk) = try_emit_slp_sse2(f) {
            return Some(chunk);
        }
    }

    let split_func;
    let f = if f.has_calls {
        if let Some(sf) = split_live_ranges_around_calls(f) {
            split_func = sf;
            &split_func
        } else {
            f
        }
    } else {
        f
    };

    let pool: Vec<u8> = if !f.has_calls && f.params.len() <= 4 {
        let mut v = SCRATCH_LEAF_REGS.to_vec();
        v.extend_from_slice(&CALLEE_REGS);
        v
    } else {
        CALLEE_REGS.to_vec()
    };

    let loop_depth = compute_loop_depths(f);

    // 1. Collect constants, strings, uses (weighted by loop nesting depth).
    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut sym_uses: HashMap<SymId, usize> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];

    for (bi, blk) in f.blocks.iter().enumerate() {
        let weight = 10usize.pow(loop_depth[bi].min(4));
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
                IrOp::Alloca(_) => return None,
                IrOp::Select(c, t, e) => {
                    use_count[*c] += 1;
                    use_count[*t] += 1;
                    use_count[*e] += 1;
                }
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::LoadPtr(_, s) => {
                    use_count[*s] += 1;
                }
                IrOp::LoadLocal(sym) => {
                    *sym_uses.entry(*sym).or_insert(0) += weight;
                }
                IrOp::StoreLocal(sym, v) => {
                    *sym_uses.entry(*sym).or_insert(0) += weight;
                    use_count[*v] += 1;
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
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => use_count[c] += 1,
            _ => {}
        }
    }

    // 2. Identify fused compare-for-branch and intra-block aliased LoadLocals.
    let mut fused_cmp_for_term: HashMap<VReg, (BinOp, VReg, VReg, IrTy)> = HashMap::new();
    let mut aliased_loads: HashSet<VReg> = HashSet::new();
    let mut def_block: HashMap<VReg, usize> = HashMap::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                def_block.insert(d, bi);
            }
        }
    }
    for (bi, blk) in f.blocks.iter().enumerate() {
        let mut live_loads: HashMap<VReg, SymId> = HashMap::new();
        let mut dirty_loads: HashSet<VReg> = HashSet::new();
        for inst in &blk.insts {
            match &inst.op {
                IrOp::LoadLocal(sym) => {
                    if let Some(d) = inst.dst {
                        live_loads.insert(d, *sym);
                    }
                }
                IrOp::StoreLocal(sym, _) => {
                    for (&lv, &lsym) in &live_loads {
                        if lsym == *sym {
                            dirty_loads.insert(lv);
                        }
                    }
                }
                _ => {}
            }
        }
        // Only alias a LoadLocal if all its uses are in this block and it is not dirty.
        for &lv in live_loads.keys() {
            if !dirty_loads.contains(&lv) {
                let mut only_here = true;
                for (obi, oblk) in f.blocks.iter().enumerate() {
                    if obi == bi {
                        continue;
                    }
                    for oinst in &oblk.insts {
                        let used = match &oinst.op {
                            IrOp::Copy(s)
                            | IrOp::UnaryOp(_, s)
                            | IrOp::Cast(_, s)
                            | IrOp::LoadPtr(_, s)
                            | IrOp::StoreLocal(_, s) => *s == lv,
                            IrOp::Select(c, t, e) => *c == lv || *t == lv || *e == lv,
                            IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => *a == lv || *b == lv,
                            IrOp::Call { args, .. } => args.contains(&lv),
                            _ => false,
                        };
                        if used {
                            only_here = false;
                            break;
                        }
                    }
                    if matches!(oblk.term, IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) if c == lv)
                    {
                        only_here = false;
                    }
                    if !only_here {
                        break;
                    }
                }
                if only_here {
                    aliased_loads.insert(lv);
                }
            }
        }
        if let IrTerm::Branch(c, _, _) = blk.term {
            if use_count[c] == 1 {
                if let Some(inst) = blk.insts.iter().rev().find(|i| i.dst == Some(c)) {
                    if let IrOp::BinOp(op, a, b) = inst.op {
                        if is_cmp_op(op) {
                            fused_cmp_for_term.insert(c, (op, a, b, f.vreg_tys[a]));
                        }
                    }
                }
            }
        }
    }

    // 3. Allocate locals to registers or stack spills.
    let mut local_locs: HashMap<SymId, Loc> = HashMap::new();
    let mut next_reg = 0usize;
    let mut spill_off = 0i32;

    let mut ranked: Vec<(SymId, usize)> = sym_uses.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for &sym in &f.params {
        if let std::collections::hash_map::Entry::Vacant(e) = local_locs.entry(sym) {
            if next_reg < pool.len() {
                e.insert(Loc::Reg(pool[next_reg]));
                next_reg += 1;
            } else {
                spill_off -= 8;
                e.insert(Loc::Spill(spill_off));
            }
        }
    }
    for (sym, _) in ranked {
        if let std::collections::hash_map::Entry::Vacant(e) = local_locs.entry(sym) {
            if next_reg < pool.len() {
                e.insert(Loc::Reg(pool[next_reg]));
                next_reg += 1;
            } else {
                spill_off -= 8;
                e.insert(Loc::Spill(spill_off));
            }
        }
    }

    // 4. Linear-scan allocation for materialized vregs.
    let mut vlocs: Vec<VLoc> = vec![VLoc::Const(0); f.vreg_tys.len()];
    let mut mat_vregs: Vec<VReg> = Vec::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if let Some(&c) = const_vals.get(&d) {
                    vlocs[d] = VLoc::Const(c);
                } else if let Some(l) = str_labels.get(&d) {
                    vlocs[d] = VLoc::StrLabel(l.clone());
                } else if aliased_loads.contains(&d) {
                    if let IrOp::LoadLocal(sym) = inst.op {
                        vlocs[d] = VLoc::LocalAlias(sym);
                    }
                } else if fused_cmp_for_term.contains_key(&d) {
                    // computed directly at branch
                } else {
                    mat_vregs.push(d);
                }
            }
        }
    }

    let vreg_pool = &pool[next_reg.min(pool.len())..];
    let mut used_regs_set: HashSet<u8> = HashSet::new();
    for &loc in local_locs.values() {
        if let Loc::Reg(r) = loc {
            used_regs_set.insert(r);
        }
    }
    graph_color_vregs(
        f,
        &mat_vregs,
        &fused_cmp_for_term,
        &loop_depth,
        vreg_pool,
        &mut used_regs_set,
        &mut spill_off,
        &mut vlocs,
    );

    // Collect callee-saved regs actually used.
    let mut saved_regs: Vec<u8> = Vec::new();
    for &r in &CALLEE_REGS {
        if used_regs_set.contains(&r) {
            saved_regs.push(r);
        }
    }
    let has_frame = spill_off < 0 || f.has_calls;
    let stack_bytes = if spill_off < 0 {
        let raw = (-spill_off) as u32;
        let saved_parity = ((saved_regs.len() + if has_frame { 1 } else { 0 }) % 2) as u32;
        let aligned = (raw + 15) & !15;
        if saved_parity == 1 && f.has_calls {
            aligned + 8
        } else {
            aligned
        }
    } else if f.has_calls && saved_regs.len().is_multiple_of(2) {
        // %rbp push makes 16-byte aligned; even callee pushes keep it aligned.
        0
    } else if f.has_calls {
        8
    } else {
        0
    };

    let mut b = X86Buf::new(f.blocks.len());
    b.labels.push((f.name.clone(), 0));

    // Prologue
    if has_frame {
        b.push_r(RBP);
        b.mov_rr(true, RSP, RBP);
    }
    for &r in &saved_regs {
        b.push_r(r);
    }
    if stack_bytes > 0 {
        b.alu_ri(true, 5, stack_bytes as i32, RSP);
    }

    let spill_base = -(saved_regs.len() as i32 * 8);

    // Save incoming parameters to their homes.
    for (pi, &sym) in f.params.iter().enumerate() {
        let arg_r = ARG_REGS[pi];
        if let Some(&loc) = local_locs.get(&sym) {
            match loc {
                Loc::Reg(r) => b.mov_rr(true, arg_r, r),
                Loc::Spill(off) => b.mov_store(true, arg_r, RBP, spill_base + off),
            }
        }
    }

    // Helpers to load/store vregs and locals using R10/R11 as scratch.
    // Saved callee-saved registers sit directly below %rbp at
    // -8(%rbp) .. -(saved_regs.len() * 8)(%rbp), so spill slots live below them.
    let load_loc = |b: &mut X86Buf, loc: Loc, dst: u8| match loc {
        Loc::Reg(r) => {
            if r != dst {
                b.mov_rr(true, r, dst);
            }
        }
        Loc::Spill(off) => b.mov_load(true, RBP, spill_base + off, dst),
    };
    let store_loc = |b: &mut X86Buf, src: u8, loc: Loc| match loc {
        Loc::Reg(r) => {
            if r != src {
                b.mov_rr(true, src, r);
            }
        }
        Loc::Spill(off) => b.mov_store(true, src, RBP, spill_base + off),
    };
    let load_v = |b: &mut X86Buf, v: VReg, dst: u8, is64: bool| match &vlocs[v] {
        VLoc::Const(c) => b.mov_imm(is64, *c, dst),
        VLoc::StrLabel(l) => b.lea_rip(l.clone(), dst),
        VLoc::LocalAlias(sym) => {
            if let Some(&loc) = local_locs.get(sym) {
                load_loc(b, loc, dst);
            }
        }
        VLoc::Home(loc) => load_loc(b, *loc, dst),
    };
    let emit_epilogue = |b: &mut X86Buf| {
        if stack_bytes > 0 {
            b.alu_ri(true, 0, stack_bytes as i32, RSP);
        }
        for &r in saved_regs.iter().rev() {
            b.pop_r(r);
        }
        if has_frame {
            b.pop_r(RBP);
        }
        b.ret();
    };

    // Emit blocks
    for (bi, blk) in f.blocks.iter().enumerate() {
        b.block_offs[bi] = Some(b.pos());
        for (ii, inst) in blk.insts.iter().enumerate() {
            emit_inst(
                &mut b,
                bi,
                ii,
                inst,
                f,
                &vlocs,
                &local_locs,
                &fused_cmp_for_term,
                &load_loc,
                &store_loc,
                &load_v,
            );
        }
        match blk.term {
            IrTerm::Jump(target) => {
                if target != bi + 1 {
                    b.jmp_block(target);
                }
            }
            IrTerm::Branch(cond, t_blk, f_blk) => {
                if let Some(&(op, a, c, cty)) = fused_cmp_for_term.get(&cond) {
                    let is64 = ty_is64(cty);
                    let signed = ty_signed(cty);
                    load_v(&mut b, a, R10, is64);
                    if let VLoc::Const(imm) = vlocs[c] {
                        if fits_i32(imm) {
                            b.cmp_ri(is64, imm as i32, R10);
                        } else {
                            b.mov_imm(is64, imm, R11);
                            b.cmp_rr(is64, R11, R10);
                        }
                    } else {
                        load_v(&mut b, c, R11, is64);
                        b.cmp_rr(is64, R11, R10);
                    }
                    if f_blk == bi + 1 {
                        b.jcc_block(cmp_cc(op, signed, false), t_blk);
                    } else if t_blk == bi + 1 {
                        b.jcc_block(cmp_cc(op, signed, true), f_blk);
                    } else {
                        b.jcc_block(cmp_cc(op, signed, false), t_blk);
                        b.jmp_block(f_blk);
                    }
                } else {
                    let is64 = ty_is64(f.vreg_tys[cond]);
                    load_v(&mut b, cond, R10, is64);
                    b.test_rr(is64, R10, R10);
                    if f_blk == bi + 1 {
                        b.jcc_block(0x5, t_blk); // jne
                    } else if t_blk == bi + 1 {
                        b.jcc_block(0x4, f_blk); // je
                    } else {
                        b.jcc_block(0x5, t_blk);
                        b.jmp_block(f_blk);
                    }
                }
            }
            IrTerm::Return(Some(v)) => {
                let is64 = ty_is64(f.vreg_tys[v]);
                load_v(&mut b, v, RAX, is64);
                emit_epilogue(&mut b);
            }
            IrTerm::Return(None) => {
                emit_epilogue(&mut b);
            }
            IrTerm::Unreachable => {
                b.emit2(0x0F, 0x0B); // ud2
            }
        }
    }

    b.patch_local_branches();
    let total_size = b.code.len() as u64;
    let globals = if f.is_static {
        Vec::new()
    } else {
        vec![f.name.clone()]
    };
    Some(DirectChunk {
        data: b.code,
        labels: b.labels,
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), total_size)],
        fixups: b.fixups,
    })
}

fn match_sib_direct(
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
    let reg_of = |v: VReg| -> Option<u8> {
        match vlocs.get(v) {
            Some(VLoc::Home(Loc::Reg(r))) => Some(*r),
            _ => None,
        }
    };
    let no_clobber_reg = |start_at: usize, r: u8| -> bool {
        blk.insts[start_at..cur_ii].iter().all(|inst| {
            if matches!(inst.op, IrOp::Call { .. }) {
                return false;
            }
            match inst.dst {
                Some(d) => !matches!(vlocs.get(d), Some(VLoc::Home(Loc::Reg(dr))) if *dr == r),
                None => true,
            }
        })
    };
    let get_const = |v: VReg, limit: usize| -> Option<i64> {
        match find_def(v, limit)?.1.op {
            IrOp::Const(c) => Some(c),
            _ => None,
        }
    };
    let get_scaled = |v: VReg, limit: usize| -> Option<(VReg, u8)> {
        let (pos, inst) = find_def(v, limit)?;
        match inst.op {
            IrOp::BinOp(BinOp::Shl, idx, sh) => {
                let s = get_const(sh, pos)?;
                let ir = reg_of(idx)?;
                if (0..=3).contains(&s) && no_clobber_reg(pos, ir) {
                    Some((idx, 1u8 << s))
                } else {
                    None
                }
            }
            IrOp::BinOp(BinOp::Mul, idx, sc) => {
                let s = get_const(sc, pos)?;
                let ir = reg_of(idx)?;
                if matches!(s, 1 | 2 | 4 | 8) && no_clobber_reg(pos, ir) {
                    Some((idx, s as u8))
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
                if let Some(sc) = get_scaled(ib, apos) {
                    if let Some(br) = reg_of(ia) {
                        if no_clobber_reg(apos, br) {
                            return Some((ia, Some(sc), c));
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
    if let Some(sc) = get_scaled(b, ptr_pos) {
        if let Some(br) = reg_of(a) {
            if no_clobber_reg(ptr_pos, br) {
                return Some((a, Some(sc), 0));
            }
        }
    }
    if let Some(sc) = get_scaled(a, ptr_pos) {
        if let Some(br) = reg_of(b) {
            if no_clobber_reg(ptr_pos, br) {
                return Some((b, Some(sc), 0));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn emit_inst(
    b: &mut X86Buf,
    bi: usize,
    ii: usize,
    inst: &IrInst,
    f: &IrFunc,
    vlocs: &[VLoc],
    local_locs: &HashMap<SymId, Loc>,
    fused_cmp: &HashMap<VReg, (BinOp, VReg, VReg, IrTy)>,
    load_loc: &dyn Fn(&mut X86Buf, Loc, u8),
    store_loc: &dyn Fn(&mut X86Buf, u8, Loc),
    load_v: &dyn Fn(&mut X86Buf, VReg, u8, bool),
) {
    if let Some(d) = inst.dst {
        if matches!(inst.op, IrOp::Const(_) | IrOp::Str(_))
            || matches!(vlocs[d], VLoc::LocalAlias(_))
            || fused_cmp.contains_key(&d)
        {
            return;
        }
    }
    let store_dst = |b: &mut X86Buf, dst: VReg, src: u8| {
        if let VLoc::Home(loc) = vlocs[dst] {
            if !matches!(loc, Loc::Reg(r) if r == src) {
                store_loc(b, src, loc);
            }
        }
    };
    let dst_reg = |dst: VReg| -> Option<u8> {
        match vlocs[dst] {
            VLoc::Home(Loc::Reg(r)) => Some(r),
            _ => None,
        }
    };
    let src_reg = |v: VReg| -> Option<u8> {
        match vlocs[v] {
            VLoc::Home(Loc::Reg(r)) => Some(r),
            VLoc::LocalAlias(sym) => match local_locs.get(&sym) {
                Some(&Loc::Reg(r)) => Some(r),
                _ => None,
            },
            _ => None,
        }
    };

    match &inst.op {
        IrOp::Const(_) | IrOp::Str(_) | IrOp::Phi(_) => {}
        IrOp::Copy(s) => {
            if let Some(d) = inst.dst {
                let is64 = ty_is64(f.vreg_tys[d]);
                if let Some(dr) = dst_reg(d) {
                    if src_reg(*s) != Some(dr) {
                        load_v(b, *s, dr, is64);
                    }
                } else {
                    load_v(b, *s, R10, is64);
                    store_dst(b, d, R10);
                }
            }
        }
        IrOp::LoadLocal(sym) => {
            if let Some(d) = inst.dst {
                if let Some(&loc) = local_locs.get(sym) {
                    if let Some(dr) = dst_reg(d) {
                        if !matches!(loc, Loc::Reg(sr) if sr == dr) {
                            load_loc(b, loc, dr);
                        }
                    } else {
                        load_loc(b, loc, R10);
                        store_dst(b, d, R10);
                    }
                }
            }
        }
        IrOp::StoreLocal(sym, v) => {
            if let Some(&loc) = local_locs.get(sym) {
                let is64 = ty_is64(f.vreg_tys[*v]);
                if let Loc::Reg(dr) = loc {
                    if src_reg(*v) != Some(dr) {
                        load_v(b, *v, dr, is64);
                    }
                } else {
                    load_v(b, *v, R10, is64);
                    store_loc(b, R10, loc);
                }
            }
        }
        IrOp::Alloca(_) => {}
        IrOp::Select(c, t, e) => {
            if let Some(d) = inst.dst {
                let is64 = ty_is64(inst.ty);
                let c64 = ty_is64(f.vreg_tys[*c]);
                let cr = if let Some(sr) = src_reg(*c) {
                    sr
                } else {
                    load_v(b, *c, R10, c64);
                    R10
                };
                let tr = if let Some(sr) = src_reg(*t) {
                    sr
                } else {
                    load_v(b, *t, R11, is64);
                    R11
                };
                // Stage false-value in RAX so loading `*e` never clobbers `cr` or `tr`.
                load_v(b, *e, RAX, is64);
                b.test_rr(c64, cr, cr);
                b.cmovne_rr(is64, RAX, tr);
                store_dst(b, d, RAX);
            }
        }
        IrOp::LoadPtr(ty, p) => {
            if let Some(d) = inst.dst {
                let out_r = dst_reg(d).unwrap_or(R10);
                let mut sib_done = false;
                if matches!(ty, IrTy::I32 | IrTy::U32 | IrTy::I64 | IrTy::U64) {
                    if let Some((bv, idx_sc, disp)) = match_sib_direct(f, bi, ii, *p, vlocs) {
                        if let (Some(br), true) = (
                            src_reg(bv),
                            (i32::MIN as i64..=i32::MAX as i64).contains(&disp),
                        ) {
                            if let Some((iv, sc)) = idx_sc {
                                if let Some(ir) = src_reg(iv) {
                                    if (ir & 7) != 4 {
                                        b.mov_load_sib(
                                            ty_is64(*ty),
                                            br,
                                            ir,
                                            sc,
                                            disp as i32,
                                            out_r,
                                        );
                                        store_dst(b, d, out_r);
                                        sib_done = true;
                                    }
                                }
                            } else {
                                b.mov_load(ty_is64(*ty), br, disp as i32, out_r);
                                store_dst(b, d, out_r);
                                sib_done = true;
                            }
                        }
                    }
                }
                if !sib_done {
                    let base_r = if let Some(sr) = src_reg(*p) {
                        sr
                    } else {
                        load_v(b, *p, R10, true);
                        R10
                    };
                    match ty {
                        IrTy::I8 => b.movsx_b(base_r, 0, out_r),
                        IrTy::U8 => b.movzx_b(base_r, 0, out_r),
                        IrTy::I16 => b.movsx_w(base_r, 0, out_r),
                        IrTy::U16 => b.movzx_w(base_r, 0, out_r),
                        IrTy::I32 | IrTy::U32 | IrTy::F32 => b.mov_load(false, base_r, 0, out_r),
                        IrTy::I64 | IrTy::U64 | IrTy::F64 => b.mov_load(true, base_r, 0, out_r),
                    }
                    store_dst(b, d, out_r);
                }
            }
        }
        IrOp::StorePtr(ty, p, v) => {
            if matches!(ty, IrTy::I32 | IrTy::U32 | IrTy::I64 | IrTy::U64) {
                if let Some((bv, idx_sc, disp)) = match_sib_direct(f, bi, ii, *p, vlocs) {
                    if let (Some(br), true) = (
                        src_reg(bv),
                        (i32::MIN as i64..=i32::MAX as i64).contains(&disp),
                    ) {
                        let val_r = if let Some(vr) = src_reg(*v) {
                            vr
                        } else {
                            load_v(b, *v, R11, ty_is64(*ty));
                            R11
                        };
                        if let Some((iv, sc)) = idx_sc {
                            if let Some(ir) = src_reg(iv) {
                                if (ir & 7) != 4 && ir != val_r {
                                    b.mov_store_sib(ty_is64(*ty), val_r, br, ir, sc, disp as i32);
                                    return;
                                }
                            }
                        } else {
                            b.mov_store(ty_is64(*ty), val_r, br, disp as i32);
                            return;
                        }
                    }
                }
            }
            let base_r = if let Some(sr) = src_reg(*p) {
                sr
            } else {
                load_v(b, *p, R10, true);
                R10
            };
            let val_r = if let Some(vr) = src_reg(*v) {
                vr
            } else {
                load_v(b, *v, R11, ty_is64(*ty));
                R11
            };
            match ty {
                IrTy::I8 | IrTy::U8 => b.mov_store_b(val_r, base_r, 0),
                IrTy::I16 | IrTy::U16 => b.mov_store_w(val_r, base_r, 0),
                IrTy::I32 | IrTy::U32 | IrTy::F32 => b.mov_store(false, val_r, base_r, 0),
                IrTy::I64 | IrTy::U64 | IrTy::F64 => b.mov_store(true, val_r, base_r, 0),
            }
        }
        IrOp::Cast(dst_ty, s) => {
            if let Some(d) = inst.dst {
                let src_ty = f.vreg_tys[*s];
                load_v(b, *s, R10, ty_is64(src_ty));
                match (src_ty, *dst_ty) {
                    (_, IrTy::I8) => b.movsx_br(R10, R10),
                    (_, IrTy::U8) => b.movzx_br(R10, R10),
                    (_, IrTy::I16) => b.movsx_wr(R10, R10),
                    (_, IrTy::U16) => b.movzx_wr(R10, R10),
                    (IrTy::I8 | IrTy::I16 | IrTy::I32, IrTy::I64 | IrTy::U64) => b.movslq(R10, R10),
                    (IrTy::U32, IrTy::I64 | IrTy::U64) => b.mov_rr(false, R10, R10),
                    (IrTy::I64 | IrTy::U64, IrTy::I32 | IrTy::U32) => b.mov_rr(false, R10, R10),
                    _ => {}
                }
                store_dst(b, d, R10);
            }
        }
        IrOp::UnaryOp(op, s) => {
            if let Some(d) = inst.dst {
                let ty = f.vreg_tys[d];
                let is64 = ty_is64(ty);
                load_v(b, *s, R10, is64);
                match op {
                    UnOp::Neg => b.neg_r(is64, R10),
                    UnOp::BitNot => b.not_r(is64, R10),
                    UnOp::Not => {
                        b.test_rr(is64, R10, R10);
                        b.setcc_al(0x4); // sete %al
                        b.movzx_br(RAX, R10);
                    }
                    _ => {}
                }
                store_dst(b, d, R10);
            }
        }
        IrOp::BinOp(op, a, c) => {
            if let Some(d) = inst.dst {
                let ty = f.vreg_tys[*a];
                let is64 = ty_is64(ty);
                let signed = ty_signed(ty);
                if is_cmp_op(*op) {
                    load_v(b, *a, R10, is64);
                    if let VLoc::Const(imm) = vlocs[*c] {
                        if fits_i32(imm) {
                            b.cmp_ri(is64, imm as i32, R10);
                        } else {
                            b.mov_imm(is64, imm, R11);
                            b.cmp_rr(is64, R11, R10);
                        }
                    } else {
                        load_v(b, *c, R11, is64);
                        b.cmp_rr(is64, R11, R10);
                    }
                    b.setcc_al(cmp_cc(*op, signed, false));
                    b.movzx_br(RAX, R10);
                    store_dst(b, d, R10);
                    return;
                }
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                        let (op_rr, ext) = match op {
                            BinOp::Add => (0x01, 0),
                            BinOp::Sub => (0x29, 5),
                            BinOp::BitAnd => (0x21, 4),
                            BinOp::BitOr => (0x09, 1),
                            BinOp::BitXor => (0x31, 6),
                            _ => unreachable!(),
                        };
                        let work_r = match dst_reg(d) {
                            Some(dr) if src_reg(*c) != Some(dr) => dr,
                            _ => R10,
                        };
                        if src_reg(*a) != Some(work_r) {
                            load_v(b, *a, work_r, is64);
                        }
                        if let VLoc::Const(imm) = vlocs[*c] {
                            if fits_i32(imm) {
                                b.alu_ri(is64, ext, imm as i32, work_r);
                            } else {
                                b.mov_imm(is64, imm, R11);
                                b.alu_rr(is64, op_rr, R11, work_r);
                            }
                        } else if let Some(cr) = src_reg(*c) {
                            b.alu_rr(is64, op_rr, cr, work_r);
                        } else {
                            load_v(b, *c, R11, is64);
                            b.alu_rr(is64, op_rr, R11, work_r);
                        }
                        store_dst(b, d, work_r);
                    }
                    BinOp::Mul => {
                        if let VLoc::Const(imm) = vlocs[*c] {
                            if fits_i32(imm) {
                                let out_r = dst_reg(d).unwrap_or(R10);
                                let a_r = if let Some(ar) = src_reg(*a) {
                                    ar
                                } else {
                                    load_v(b, *a, R10, is64);
                                    R10
                                };
                                b.imul_rri(is64, a_r, imm as i32, out_r);
                                store_dst(b, d, out_r);
                                return;
                            }
                        }
                        let work_r = match dst_reg(d) {
                            Some(dr) if src_reg(*c) != Some(dr) => dr,
                            _ => R10,
                        };
                        if src_reg(*a) != Some(work_r) {
                            load_v(b, *a, work_r, is64);
                        }
                        if let Some(cr) = src_reg(*c) {
                            b.imul_rr(is64, cr, work_r);
                        } else {
                            load_v(b, *c, R11, is64);
                            b.imul_rr(is64, R11, work_r);
                        }
                        store_dst(b, d, work_r);
                    }
                    BinOp::Shl | BinOp::Shr => {
                        let ext = match op {
                            BinOp::Shl => 4,
                            BinOp::Shr => {
                                if signed {
                                    7
                                } else {
                                    5
                                }
                            }
                            _ => unreachable!(),
                        };
                        if let VLoc::Const(imm) = vlocs[*c] {
                            let work_r = dst_reg(d).unwrap_or(R10);
                            if src_reg(*a) != Some(work_r) {
                                load_v(b, *a, work_r, is64);
                            }
                            b.shift_ri(is64, ext, imm as u8, work_r);
                            store_dst(b, d, work_r);
                        } else {
                            let work_r = match dst_reg(d) {
                                Some(dr) if dr != RCX => dr,
                                _ => R10,
                            };
                            if src_reg(*a) != Some(work_r) {
                                load_v(b, *a, work_r, is64);
                            }
                            load_v(b, *c, RCX, false);
                            b.shift_cl(is64, ext, work_r);
                            store_dst(b, d, work_r);
                        }
                    }
                    BinOp::Div | BinOp::Mod => {
                        load_v(b, *a, RAX, is64);
                        load_v(b, *c, R11, is64);
                        if signed {
                            b.cdq_cqo(is64);
                            b.idiv_r(is64, R11);
                        } else {
                            b.mov_imm(false, 0, RDX);
                            b.div_r(is64, R11);
                        }
                        let res = if matches!(op, BinOp::Div) { RAX } else { RDX };
                        store_dst(b, d, res);
                    }
                    _ => {}
                }
            }
        }
        IrOp::Call {
            name,
            args,
            varargs,
            ..
        } => {
            let src_reg_of = |v: VReg| -> Option<u8> {
                match &vlocs[v] {
                    VLoc::Home(Loc::Reg(r)) => Some(*r),
                    VLoc::LocalAlias(sym) => match local_locs.get(sym) {
                        Some(Loc::Reg(r)) => Some(*r),
                        _ => None,
                    },
                    _ => None,
                }
            };
            let has_conflict = (0..args.len()).any(|ai| {
                let dst = ARG_REGS[ai];
                (ai + 1..args.len()).any(|aj| src_reg_of(args[aj]) == Some(dst))
            });
            if !has_conflict {
                for (ai, &arg) in args.iter().enumerate() {
                    let is64 = ty_is64(f.vreg_tys[arg]);
                    load_v(b, arg, ARG_REGS[ai], is64);
                }
            } else {
                for &arg in args.iter().rev() {
                    let is64 = ty_is64(f.vreg_tys[arg]);
                    load_v(b, arg, R10, is64);
                    b.push_r(R10);
                }
                for ai in 0..args.len() {
                    b.pop_r(ARG_REGS[ai]);
                }
            }
            if *varargs {
                b.mov_imm(false, 0, RAX);
            }
            b.call_sym(name.clone());
            if let Some(d) = inst.dst {
                store_dst(b, d, RAX);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VecRedOp {
    Add,
    BitXor,
    BitAnd,
    BitOr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VecElemOp {
    Add,
    Sub,
    Mul,
    BitAnd,
    BitOr,
    BitXor,
}

/// General unit-stride AVX2 (256-bit) loop vectorizer for:
/// 1) `i32`/`u32` reduction loops (`+`, `^`, `&`, `|`, 2x unrolled 16 elements/iter + scalar tail)
/// 2) `i32`/`u32` elementwise array loops (`c[i] = a[i] op b[i]` with runtime alias check + scalar tail)
///
/// Straight-line 4-wide SSE2 SLP vectorizer for `void f(int *c, int *a, int *b)`
/// performing 4 consecutive `c[k] = a[k] op b[k]` (`k = 0..4`) with `op` in `+|-|^|&||`
/// and runtime non-overlap check (`|c-a| >= 16 && |c-b| >= 16`) falling back to scalar.
fn try_emit_slp_sse2(f: &IrFunc) -> Option<DirectChunk> {
    if f.has_calls || f.blocks.len() != 1 || f.params.len() != 3 || f.ret_ty.is_some() {
        return None;
    }
    if !matches!(f.blocks[0].term, IrTerm::Return(None)) {
        return None;
    }
    let blk = &f.blocks[0];
    let c_sym = f.params[0];
    let a_sym = f.params[1];
    let b_sym = f.params[2];
    if !f.sym_tys.get(&c_sym)?.is_64()
        || !f.sym_tys.get(&a_sym)?.is_64()
        || !f.sym_tys.get(&b_sym)?.is_64()
    {
        return None;
    }
    let mut base_sym_of: HashMap<VReg, (SymId, i64)> = HashMap::new();
    let mut consts: HashMap<VReg, i64> = HashMap::new();
    let mut loads: HashMap<VReg, (SymId, i64)> = HashMap::new();
    let mut bops: HashMap<VReg, (BinOp, VReg, VReg)> = HashMap::new();
    let mut stores: [Option<(BinOp, bool, bool)>; 4] = [None, None, None, None];
    let mut store_cnt = 0usize;
    for inst in &blk.insts {
        match &inst.op {
            IrOp::Const(v) => {
                if let Some(d) = inst.dst {
                    consts.insert(d, *v);
                }
            }
            IrOp::LoadLocal(s) => {
                if let Some(d) = inst.dst {
                    base_sym_of.insert(d, (*s, 0));
                }
            }
            IrOp::Copy(s) | IrOp::Cast(_, s) => {
                if let (Some(d), Some(&bs)) = (inst.dst, base_sym_of.get(s)) {
                    base_sym_of.insert(d, bs);
                }
            }
            IrOp::BinOp(BinOp::Add, x, y) => {
                if let Some(d) = inst.dst {
                    if let (Some(&(s, off)), Some(&c)) = (base_sym_of.get(x), consts.get(y)) {
                        base_sym_of.insert(d, (s, off + c));
                    } else if let (Some(&c), Some(&(s, off))) = (consts.get(x), base_sym_of.get(y))
                    {
                        base_sym_of.insert(d, (s, off + c));
                    } else {
                        bops.insert(d, (BinOp::Add, *x, *y));
                    }
                }
            }
            IrOp::BinOp(op @ (BinOp::Sub | BinOp::BitXor | BinOp::BitAnd | BinOp::BitOr), x, y) => {
                if let Some(d) = inst.dst {
                    bops.insert(d, (*op, *x, *y));
                }
            }
            IrOp::LoadPtr(ty, p) => {
                if !matches!(ty, IrTy::I32 | IrTy::U32) {
                    return None;
                }
                if let (Some(d), Some(&(s, off))) = (inst.dst, base_sym_of.get(p)) {
                    loads.insert(d, (s, off));
                } else {
                    return None;
                }
            }
            IrOp::StorePtr(ty, p, v) => {
                if !matches!(ty, IrTy::I32 | IrTy::U32) {
                    return None;
                }
                let &(cs, coff) = base_sym_of.get(p)?;
                if cs != c_sym || coff < 0 || coff % 4 != 0 || coff >= 16 {
                    return None;
                }
                let lane = (coff / 4) as usize;
                let &(op, x, y) = bops.get(v)?;
                let &(ls1, lo1) = loads.get(&x)?;
                let &(ls2, lo2) = loads.get(&y)?;
                if lo1 != coff || lo2 != coff {
                    return None;
                }
                let order_ab = ls1 == a_sym && ls2 == b_sym;
                let order_ba = ls1 == b_sym && ls2 == a_sym;
                if !order_ab && !order_ba {
                    return None;
                }
                stores[lane] = Some((op, order_ab, true));
                store_cnt += 1;
            }
            _ => return None,
        }
    }
    if store_cnt != 4 {
        return None;
    }
    let (op0, ord0, _) = stores[0]?;
    for lane in 1..4 {
        let (opk, ordk, _) = stores[lane]?;
        if opk != op0 || ordk != ord0 {
            return None;
        }
    }
    let mut b = X86Buf::new(2);
    b.block_offs[0] = Some(0);
    b.labels.push((f.name.clone(), 0));
    let (src_a, src_b) = if ord0 { (RSI, RDX) } else { (RDX, RSI) };
    // Non-overlap check: (rdi + 15 - src) <= 31 unsigned -> overlap, jump to scalar fallback.
    b.mov_rr(true, RDI, R10);
    b.alu_ri(true, 0, 15, R10); // add r10, 15
    b.alu_rr(true, 0x29, RSI, R10); // sub r10, rsi
    b.cmp_ri(true, 31, R10);
    b.jcc_block(0x6, 1); // jbe scalar
    b.mov_rr(true, RDI, R10);
    b.alu_ri(true, 0, 15, R10);
    b.alu_rr(true, 0x29, RDX, R10);
    b.cmp_ri(true, 31, R10);
    b.jcc_block(0x6, 1); // jbe scalar

    // Vectorized 128-bit SSE2 path:
    // movdqu xmm0, [src_a] -> F3 0F 6F 00+reg
    b.emit1(0xF3);
    b.emit1(0x0F);
    b.emit1(0x6F);
    b.modrm(0, 0, src_a);
    // movdqu xmm1, [src_b]
    b.emit1(0xF3);
    b.emit1(0x0F);
    b.emit1(0x6F);
    b.modrm(0, 1, src_b);
    let sse_op = match op0 {
        BinOp::Add => 0xFE,    // paddd
        BinOp::Sub => 0xFA,    // psubd
        BinOp::BitAnd => 0xDB, // pand
        BinOp::BitOr => 0xEB,  // por
        BinOp::BitXor => 0xEF, // pxor
        _ => return None,
    };
    b.emit1(0x66);
    b.emit1(0x0F);
    b.emit1(sse_op);
    b.modrm(3, 0, 1);
    // movdqu [rdi], xmm0 -> F3 0F 7F 07
    b.emit1(0xF3);
    b.emit1(0x0F);
    b.emit1(0x7F);
    b.modrm(0, 0, RDI);
    b.ret();

    // Scalar fallback block (block 1)
    b.block_offs[1] = Some(b.pos());
    for lane in 0..4i32 {
        let off = lane * 4;
        b.mov_load(false, src_a, off, RAX);
        b.mov_load(false, src_b, off, R10);
        match op0 {
            BinOp::Add => b.alu_rr(false, 0x01, R10, RAX),
            BinOp::Sub => b.alu_rr(false, 0x29, R10, RAX),
            BinOp::BitAnd => b.alu_rr(false, 0x21, R10, RAX),
            BinOp::BitOr => b.alu_rr(false, 0x09, R10, RAX),
            BinOp::BitXor => b.alu_rr(false, 0x31, R10, RAX),
            _ => unreachable!(),
        }
        b.mov_store(false, RAX, RDI, off);
    }
    b.ret();
    b.patch_local_branches();
    let total_size = b.code.len() as u64;
    let globals = if f.is_static {
        Vec::new()
    } else {
        vec![f.name.clone()]
    };
    Some(DirectChunk {
        data: b.code,
        labels: b.labels,
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), total_size)],
        fixups: b.fixups,
    })
}

fn try_emit_avx2_loop(f: &IrFunc) -> Option<DirectChunk> {
    if f.has_calls || f.blocks.len() < 3 {
        return None;
    }
    if let Some(chunk) = try_emit_avx2_reduction(f) {
        return Some(chunk);
    }
    try_emit_avx2_elementwise(f)
}

fn try_emit_avx2_reduction(f: &IrFunc) -> Option<DirectChunk> {
    if f.params.len() != 2 || !matches!(f.ret_ty, Some(IrTy::I32 | IrTy::U32)) {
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
    let mut red_op: Option<VecRedOp> = None;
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
                            red_op = Some(match op {
                                BinOp::Add => VecRedOp::Add,
                                BinOp::BitXor => VecRedOp::BitXor,
                                BinOp::BitAnd => VecRedOp::BitAnd,
                                BinOp::BitOr => VecRedOp::BitOr,
                                _ => unreachable!(),
                            });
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
    let init_val = match red_op {
        VecRedOp::Add | VecRedOp::BitXor | VecRedOp::BitOr => 0i64,
        VecRedOp::BitAnd => -1i64,
    };
    let has_init = f.blocks.iter().any(|b| {
        b.insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Const(v) if v == init_val))
    });
    let has_one = f
        .blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Const(1))));
    if !has_init || !has_one {
        return None;
    }

    // Emit 2x unrolled 256-bit AVX2 reduction kernel for `f(rdi = p, esi = n)`:
    let mut c: Vec<u8> = Vec::with_capacity(192);
    if init_val == 0 {
        // xor eax, eax
        c.extend_from_slice(&[0x31, 0xC0]);
    } else {
        // mov eax, -1
        c.extend_from_slice(&[0xB8, 0xFF, 0xFF, 0xFF, 0xFF]);
    }
    // test esi, esi; jle exit
    c.extend_from_slice(&[0x85, 0xF6, 0x0F, 0x8E, 0, 0, 0, 0]);
    let jle_exit_pos = c.len() - 4;
    // xor ecx, ecx (i = 0)
    c.extend_from_slice(&[0x31, 0xC9]);
    // mov r10d, esi; and r10d, -16; jz tail
    c.extend_from_slice(&[
        0x41, 0x89, 0xF2, 0x41, 0x83, 0xE2, 0xF0, 0x0F, 0x84, 0, 0, 0, 0,
    ]);
    let jz_tail_pos = c.len() - 4;
    if init_val == 0 {
        // vpxor ymm0, ymm0, ymm0; vpxor ymm1, ymm1, ymm1
        c.extend_from_slice(&[0xC5, 0xFD, 0xEF, 0xC0, 0xC5, 0xF5, 0xEF, 0xC9]);
    } else {
        // vpcmpeqd ymm0, ymm0, ymm0; vpcmpeqd ymm1, ymm1, ymm1
        c.extend_from_slice(&[0xC5, 0xFD, 0x76, 0xC0, 0xC5, 0xF5, 0x76, 0xC9]);
    }
    let op_byte = match red_op {
        VecRedOp::Add => 0xFE,
        VecRedOp::BitXor => 0xEF,
        VecRedOp::BitAnd => 0xDB,
        VecRedOp::BitOr => 0xEB,
    };
    // loop16:
    let loop16_pos = c.len();
    // vp<op> ymm0, ymm0, [rdi + rcx*4]
    c.extend_from_slice(&[0xC5, 0xFD, op_byte, 0x04, 0x8F]);
    // vp<op> ymm1, ymm1, [rdi + rcx*4 + 32]
    c.extend_from_slice(&[0xC5, 0xF5, op_byte, 0x4C, 0x8F, 0x20]);
    // add rcx, 16
    c.extend_from_slice(&[0x48, 0x83, 0xC1, 0x10]);
    // cmp rcx, r10; jl loop16
    c.extend_from_slice(&[0x4C, 0x39, 0xD1, 0x7C]);
    let rel_loop16 = (loop16_pos as isize) - ((c.len() + 1) as isize);
    c.push(rel_loop16 as i8 as u8);
    // Combine ymm0 and ymm1: vp<op> ymm0, ymm0, ymm1
    c.extend_from_slice(&[0xC5, 0xFD, op_byte, 0xC1]);
    // vextracti128 xmm1, ymm0, 1
    c.extend_from_slice(&[0xC4, 0xE3, 0x7D, 0x39, 0xC1, 0x01]);
    // vp<op> xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, op_byte, 0xC1]);
    // vpshufd xmm1, xmm0, 0xEE; vp<op> xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, 0x70, 0xC8, 0xEE, 0xC5, 0xF9, op_byte, 0xC1]);
    // vpshufd xmm1, xmm0, 0x55; vp<op> xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, 0x70, 0xC8, 0x55, 0xC5, 0xF9, op_byte, 0xC1]);
    // vmovd eax, xmm0; vzeroupper
    c.extend_from_slice(&[0xC5, 0xF9, 0x7E, 0xC0, 0xC5, 0xF8, 0x77]);
    // tail: cmp ecx, esi; jge exit (+11 bytes past tail_loop)
    let tail_pos = c.len();
    c.extend_from_slice(&[0x39, 0xF1, 0x7D, 0x0B]);
    let scalar_op = match red_op {
        VecRedOp::Add => 0x03,
        VecRedOp::BitXor => 0x33,
        VecRedOp::BitAnd => 0x23,
        VecRedOp::BitOr => 0x0B,
    };
    // tail_loop: <op> eax, [rdi + rcx*4]; add rcx, 1; cmp ecx, esi; jl tail_loop
    c.extend_from_slice(&[
        scalar_op, 0x04, 0x8F, 0x48, 0x83, 0xC1, 0x01, 0x39, 0xF1, 0x7C, 0xF5,
    ]);
    // exit: ret
    let exit_pos = c.len();
    c.push(0xC3);

    let rel_exit = (exit_pos as i32) - ((jle_exit_pos + 4) as i32);
    c[jle_exit_pos..jle_exit_pos + 4].copy_from_slice(&rel_exit.to_le_bytes());
    let rel_tail = (tail_pos as i32) - ((jz_tail_pos + 4) as i32);
    c[jz_tail_pos..jz_tail_pos + 4].copy_from_slice(&rel_tail.to_le_bytes());

    let total_size = c.len() as u64;
    let globals = if f.is_static {
        Vec::new()
    } else {
        vec![f.name.clone()]
    };
    Some(DirectChunk {
        data: c,
        labels: vec![(f.name.clone(), 0)],
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), total_size)],
        fixups: Vec::new(),
    })
}

fn try_emit_avx2_elementwise(f: &IrFunc) -> Option<DirectChunk> {
    // Match `void f(int *c, const int *a, const int *b, int n)` with `c[i] = a[i] op b[i]`
    if f.params.len() != 4 || f.ret_ty.is_some() {
        return None;
    }
    let c_ty = f.sym_tys.get(&f.params[0]).copied()?;
    let a_ty = f.sym_tys.get(&f.params[1]).copied()?;
    let b_ty = f.sym_tys.get(&f.params[2]).copied()?;
    let n_ty = f.sym_tys.get(&f.params[3]).copied()?;
    if !c_ty.is_64() || !a_ty.is_64() || !b_ty.is_64() || n_ty != IrTy::I32 {
        return None;
    }
    let mut loads: Vec<VReg> = Vec::new();
    let mut store_val: Option<VReg> = None;
    let mut store_count = 0usize;
    let mut has_lt = false;
    let mut has_loop_back = false;
    let mut elem_op: Option<VecElemOp> = None;
    for (bi, blk) in f.blocks.iter().enumerate() {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Call { .. } => return None,
                IrOp::LoadPtr(ty, _) => {
                    if !matches!(ty, IrTy::I32 | IrTy::U32) {
                        return None;
                    }
                    if let Some(d) = inst.dst {
                        loads.push(d);
                    }
                }
                IrOp::StorePtr(ty, _, v) => {
                    if !matches!(ty, IrTy::I32 | IrTy::U32) {
                        return None;
                    }
                    store_val = Some(*v);
                    store_count += 1;
                }
                IrOp::BinOp(BinOp::Lt, _, _) => has_lt = true,
                IrOp::BinOp(
                    op @ (BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor),
                    x,
                    y,
                ) => {
                    if loads.len() == 2
                        && ((*x == loads[0] && *y == loads[1])
                            || (*x == loads[1] && *y == loads[0]))
                    {
                        elem_op = Some(match op {
                            BinOp::Add => VecElemOp::Add,
                            BinOp::Sub => VecElemOp::Sub,
                            BinOp::Mul => VecElemOp::Mul,
                            BinOp::BitAnd => VecElemOp::BitAnd,
                            BinOp::BitOr => VecElemOp::BitOr,
                            BinOp::BitXor => VecElemOp::BitXor,
                            _ => unreachable!(),
                        });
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
    let elem_op = elem_op?;
    if loads.len() != 2 || store_count != 1 || !has_lt || !has_loop_back || store_val.is_none() {
        return None;
    }

    // Emit `void f(rdi = c, rsi = a, rdx = b, ecx = n)` with runtime alias check + AVX2 + scalar tail.
    let mut c: Vec<u8> = Vec::with_capacity(192);
    // test ecx, ecx; jle exit
    c.extend_from_slice(&[0x85, 0xC9, 0x0F, 0x8E, 0, 0, 0, 0]);
    let jle_exit_pos = c.len() - 4;
    // xor eax, eax (i = 0)
    c.extend_from_slice(&[0x31, 0xC0]);
    // Runtime alias check: r8 = n * 4
    // movsxd r8, ecx; shl r8, 2
    c.extend_from_slice(&[0x4C, 0x63, 0xC1, 0x49, 0xC1, 0xE0, 0x02]);
    // Check c vs a: lea r9, [rsi + r8]; cmp rdi, r9; jae ok_a; lea r9, [rdi + r8]; cmp rsi, r9; jb scalar
    c.extend_from_slice(&[0x4E, 0x8D, 0x0C, 0x06, 0x4C, 0x39, 0xCF, 0x73, 0x0D]);
    c.extend_from_slice(&[
        0x4E, 0x8D, 0x0C, 0x07, 0x4C, 0x39, 0xCE, 0x0F, 0x82, 0, 0, 0, 0,
    ]);
    let jb_scalar_a = c.len() - 4;
    // Check c vs b: lea r9, [rdx + r8]; cmp rdi, r9; jae ok_b; lea r9, [rdi + r8]; cmp rdx, r9; jb scalar
    c.extend_from_slice(&[0x4E, 0x8D, 0x0C, 0x02, 0x4C, 0x39, 0xCF, 0x73, 0x0D]);
    c.extend_from_slice(&[
        0x4E, 0x8D, 0x0C, 0x07, 0x4C, 0x39, 0xCA, 0x0F, 0x82, 0, 0, 0, 0,
    ]);
    let jb_scalar_b = c.len() - 4;
    // mov r10d, ecx; and r10d, -8; jz scalar
    c.extend_from_slice(&[
        0x41, 0x89, 0xCA, 0x41, 0x83, 0xE2, 0xF8, 0x0F, 0x84, 0, 0, 0, 0,
    ]);
    let jz_scalar_pos = c.len() - 4;
    // vec_loop:
    let vec_pos = c.len();
    // vmovdqu ymm0, [rsi + rax*4]
    c.extend_from_slice(&[0xC5, 0xFE, 0x6F, 0x04, 0x86]);
    match elem_op {
        VecElemOp::Add => c.extend_from_slice(&[0xC5, 0xFD, 0xFE, 0x04, 0x82]),
        VecElemOp::Sub => c.extend_from_slice(&[0xC5, 0xFD, 0xFA, 0x04, 0x82]),
        VecElemOp::Mul => c.extend_from_slice(&[0xC4, 0xE2, 0x7D, 0x40, 0x04, 0x82]),
        VecElemOp::BitAnd => c.extend_from_slice(&[0xC5, 0xFD, 0xDB, 0x04, 0x82]),
        VecElemOp::BitOr => c.extend_from_slice(&[0xC5, 0xFD, 0xEB, 0x04, 0x82]),
        VecElemOp::BitXor => c.extend_from_slice(&[0xC5, 0xFD, 0xEF, 0x04, 0x82]),
    }
    // vmovdqu [rdi + rax*4], ymm0
    c.extend_from_slice(&[0xC5, 0xFE, 0x7F, 0x04, 0x87]);
    // add rax, 8; cmp rax, r10; jl vec_loop
    c.extend_from_slice(&[0x48, 0x83, 0xC0, 0x08, 0x4C, 0x39, 0xD0, 0x7C]);
    let rel_vec = (vec_pos as isize) - ((c.len() + 1) as isize);
    c.push(rel_vec as i8 as u8);
    // vzeroupper
    c.extend_from_slice(&[0xC5, 0xF8, 0x77]);

    // scalar: cmp eax, ecx; jge exit
    let scalar_pos = c.len();
    c.extend_from_slice(&[0x39, 0xC8, 0x0F, 0x8D, 0, 0, 0, 0]);
    let jge_exit_pos = c.len() - 4;
    // scalar_loop: mov r8d, [rsi + rax*4]
    let sc_loop = c.len();
    c.extend_from_slice(&[0x44, 0x8B, 0x04, 0x86]);
    match elem_op {
        VecElemOp::Add => c.extend_from_slice(&[0x44, 0x03, 0x04, 0x82]),
        VecElemOp::Sub => c.extend_from_slice(&[0x44, 0x2B, 0x04, 0x82]),
        VecElemOp::Mul => c.extend_from_slice(&[0x44, 0x0F, 0xAF, 0x04, 0x82]),
        VecElemOp::BitAnd => c.extend_from_slice(&[0x44, 0x23, 0x04, 0x82]),
        VecElemOp::BitOr => c.extend_from_slice(&[0x44, 0x0B, 0x04, 0x82]),
        VecElemOp::BitXor => c.extend_from_slice(&[0x44, 0x33, 0x04, 0x82]),
    }
    // mov [rdi + rax*4], r8d; add rax, 1; cmp eax, ecx; jl sc_loop
    c.extend_from_slice(&[
        0x44, 0x89, 0x04, 0x87, 0x48, 0x83, 0xC0, 0x01, 0x39, 0xC8, 0x7C,
    ]);
    let rel_sc = (sc_loop as isize) - ((c.len() + 1) as isize);
    c.push(rel_sc as i8 as u8);
    // exit: ret
    let exit_pos = c.len();
    c.push(0xC3);

    let patch = |buf: &mut [u8], pos: usize, target: usize| {
        let rel = (target as i32) - ((pos + 4) as i32);
        buf[pos..pos + 4].copy_from_slice(&rel.to_le_bytes());
    };
    patch(&mut c, jle_exit_pos, exit_pos);
    patch(&mut c, jb_scalar_a, scalar_pos);
    patch(&mut c, jb_scalar_b, scalar_pos);
    patch(&mut c, jz_scalar_pos, scalar_pos);
    patch(&mut c, jge_exit_pos, exit_pos);

    let total_size = c.len() as u64;
    let globals = if f.is_static {
        Vec::new()
    } else {
        vec![f.name.clone()]
    };
    Some(DirectChunk {
        data: c,
        labels: vec![(f.name.clone(), 0)],
        globals,
        sym_types: vec![(f.name.clone(), STT_FUNC)],
        sym_sizes: vec![(f.name.clone(), total_size)],
        fixups: Vec::new(),
    })
}

/// Compute natural loop nesting depth for each basic block in RPO order.
fn compute_loop_depths(f: &IrFunc) -> Vec<u32> {
    let n = f.blocks.len();
    let mut depths = vec![0u32; n];
    if n == 0 {
        return depths;
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut backedges: Vec<(usize, usize)> = Vec::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        let mut succs = [usize::MAX; 2];
        let mut sc = 0;
        match blk.term {
            IrTerm::Jump(t) if t < n => {
                succs[0] = t;
                sc = 1;
            }
            IrTerm::Branch(_, t, e) => {
                if t < n {
                    succs[sc] = t;
                    sc += 1;
                }
                if e < n && e != t {
                    succs[sc] = e;
                    sc += 1;
                }
            }
            _ => {}
        }
        for &s in &succs[..sc] {
            preds[s].push(bi);
            if s <= bi {
                backedges.push((bi, s));
            }
        }
    }
    for (tail, hdr) in backedges {
        let mut in_loop = vec![false; n];
        in_loop[hdr] = true;
        let mut stack = Vec::new();
        if !in_loop[tail] {
            in_loop[tail] = true;
            stack.push(tail);
        }
        while let Some(cur) = stack.pop() {
            for &p in &preds[cur] {
                if p >= hdr && !in_loop[p] {
                    in_loop[p] = true;
                    stack.push(p);
                }
            }
        }
        for (bi, &flag) in in_loop.iter().enumerate() {
            if flag {
                depths[bi] += 1;
            }
        }
    }
    depths
}

fn inst_uses(inst: &IrInst, out: &mut Vec<VReg>) {
    out.clear();
    match &inst.op {
        IrOp::Copy(s)
        | IrOp::UnaryOp(_, s)
        | IrOp::Cast(_, s)
        | IrOp::LoadPtr(_, s)
        | IrOp::StoreLocal(_, s) => out.push(*s),
        IrOp::Select(c, t, e) => {
            out.push(*c);
            out.push(*t);
            out.push(*e);
        }
        IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => {
            out.push(*a);
            out.push(*b);
        }
        IrOp::Call { args, .. } => out.extend_from_slice(args),
        _ => {}
    }
}

/// Chaitin-Briggs / IRC graph-coloring register allocator with conservative
/// Briggs coalescing, loop-depth spill priority, and spill-slot reuse.
#[allow(clippy::too_many_arguments)]
fn graph_color_vregs(
    f: &IrFunc,
    mat_vregs: &[VReg],
    fused_cmp_for_term: &HashMap<VReg, (BinOp, VReg, VReg, IrTy)>,
    loop_depth: &[u32],
    vreg_pool: &[u8],
    used_regs_set: &mut HashSet<u8>,
    spill_off: &mut i32,
    vlocs: &mut [VLoc],
) {
    let nv = mat_vregs.len();
    if nv == 0 {
        return;
    }
    let mut v2n = vec![usize::MAX; f.vreg_tys.len()];
    for (ni, &v) in mat_vregs.iter().enumerate() {
        v2n[v] = ni;
    }

    let nb = f.blocks.len();
    let mut blk_use: Vec<HashSet<usize>> = vec![HashSet::new(); nb];
    let mut blk_def: Vec<HashSet<usize>> = vec![HashSet::new(); nb];
    let mut spill_cost = vec![1usize; nv];
    let mut move_pairs: Vec<(usize, usize)> = Vec::new();
    let mut ubuf = Vec::new();

    for (bi, blk) in f.blocks.iter().enumerate() {
        let weight = 10usize.pow(loop_depth[bi].min(4));
        for inst in &blk.insts {
            inst_uses(inst, &mut ubuf);
            for &u in &ubuf {
                let nu = v2n[u];
                if nu != usize::MAX {
                    spill_cost[nu] = spill_cost[nu].saturating_add(weight);
                    if !blk_def[bi].contains(&nu) {
                        blk_use[bi].insert(nu);
                    }
                }
            }
            if let Some(d) = inst.dst {
                let nd = v2n[d];
                if nd != usize::MAX {
                    spill_cost[nd] = spill_cost[nd].saturating_add(weight);
                    blk_def[bi].insert(nd);
                    if let IrOp::Copy(s) = inst.op {
                        let ns = v2n[s];
                        if ns != usize::MAX && ns != nd {
                            move_pairs.push((nd, ns));
                        }
                    }
                }
            }
        }
        match blk.term {
            IrTerm::Branch(c, _, _) => {
                if let Some(&(_, a, b, _)) = fused_cmp_for_term.get(&c) {
                    for u in [a, b] {
                        let nu = v2n[u];
                        if nu != usize::MAX {
                            spill_cost[nu] = spill_cost[nu].saturating_add(weight);
                            if !blk_def[bi].contains(&nu) {
                                blk_use[bi].insert(nu);
                            }
                        }
                    }
                } else {
                    let nc = v2n[c];
                    if nc != usize::MAX {
                        spill_cost[nc] = spill_cost[nc].saturating_add(weight);
                        if !blk_def[bi].contains(&nc) {
                            blk_use[bi].insert(nc);
                        }
                    }
                }
            }
            IrTerm::Return(Some(c)) => {
                let nc = v2n[c];
                if nc != usize::MAX {
                    spill_cost[nc] = spill_cost[nc].saturating_add(weight);
                    if !blk_def[bi].contains(&nc) {
                        blk_use[bi].insert(nc);
                    }
                }
            }
            _ => {}
        }
    }

    // Backward dataflow liveness fixpoint.
    let mut live_in: Vec<HashSet<usize>> = vec![HashSet::new(); nb];
    let mut live_out: Vec<HashSet<usize>> = vec![HashSet::new(); nb];
    loop {
        let mut changed = false;
        for bi in (0..nb).rev() {
            let mut new_out = HashSet::new();
            match f.blocks[bi].term {
                IrTerm::Jump(t) if t < nb => {
                    new_out.extend(&live_in[t]);
                }
                IrTerm::Branch(_, t, e) => {
                    if t < nb {
                        new_out.extend(&live_in[t]);
                    }
                    if e < nb {
                        new_out.extend(&live_in[e]);
                    }
                }
                _ => {}
            }
            let mut new_in = blk_use[bi].clone();
            for &x in &new_out {
                if !blk_def[bi].contains(&x) {
                    new_in.insert(x);
                }
            }
            if new_out != live_out[bi] || new_in != live_in[bi] {
                live_out[bi] = new_out;
                live_in[bi] = new_in;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Build interference graph and `crosses_call`.
    let mut adj: Vec<HashSet<usize>> = vec![HashSet::new(); nv];
    let mut crosses_call = vec![false; nv];
    for (bi, blk) in f.blocks.iter().enumerate() {
        let mut live = live_out[bi].clone();
        match blk.term {
            IrTerm::Branch(c, _, _) => {
                if let Some(&(_, a, b, _)) = fused_cmp_for_term.get(&c) {
                    for u in [a, b] {
                        if v2n[u] != usize::MAX {
                            live.insert(v2n[u]);
                        }
                    }
                } else if v2n[c] != usize::MAX {
                    live.insert(v2n[c]);
                }
            }
            IrTerm::Return(Some(c)) if v2n[c] != usize::MAX => {
                live.insert(v2n[c]);
            }
            _ => {}
        }
        for inst in blk.insts.iter().rev() {
            if let Some(d) = inst.dst {
                let nd = v2n[d];
                if nd != usize::MAX {
                    let copy_src = if let IrOp::Copy(s) = inst.op {
                        v2n[s]
                    } else {
                        usize::MAX
                    };
                    for &u in &live {
                        if u != nd && u != copy_src {
                            adj[nd].insert(u);
                            adj[u].insert(nd);
                        }
                    }
                    live.remove(&nd);
                }
            }
            if matches!(inst.op, IrOp::Call { .. }) {
                for &u in &live {
                    crosses_call[u] = true;
                }
            }
            inst_uses(inst, &mut ubuf);
            for &u in &ubuf {
                let nu = v2n[u];
                if nu != usize::MAX {
                    live.insert(nu);
                }
            }
        }
    }

    // Conservative Briggs coalescing of non-interfering Copy pairs.
    let mut alias: Vec<usize> = (0..nv).collect();
    let mut active_node = vec![true; nv];
    let find = |alias: &mut Vec<usize>, mut x: usize| -> usize {
        while alias[x] != x {
            alias[x] = alias[alias[x]];
            x = alias[x];
        }
        x
    };
    let k_for = |cross: bool| -> usize {
        if !f.has_calls || cross {
            vreg_pool.len()
        } else {
            SCRATCH_LEAF_REGS.len() + vreg_pool.len()
        }
    };
    for &(a, b) in &move_pairs {
        let ra = find(&mut alias, a);
        let rb = find(&mut alias, b);
        if ra == rb || adj[ra].contains(&rb) {
            continue;
        }
        let cross = crosses_call[ra] || crosses_call[rb];
        let k = k_for(cross);
        if k == 0 {
            continue;
        }
        let mut combined: HashSet<usize> = adj[ra].iter().copied().collect();
        combined.extend(adj[rb].iter().copied());
        let high_deg = combined.iter().filter(|&&w| adj[w].len() >= k).count();
        if high_deg < k {
            alias[rb] = ra;
            active_node[rb] = false;
            crosses_call[ra] = cross;
            spill_cost[ra] = spill_cost[ra].saturating_add(spill_cost[rb]);
            let rb_nbrs: Vec<usize> = adj[rb].drain().collect();
            for w in rb_nbrs {
                adj[w].remove(&rb);
                if w != ra {
                    adj[ra].insert(w);
                    adj[w].insert(ra);
                }
            }
        }
    }

    // Simplify & Potential Spill (Chaitin-Briggs).
    let mut remaining: Vec<usize> = (0..nv).filter(|&i| active_node[i]).collect();
    let mut cur_deg: Vec<usize> = adj.iter().map(|s| s.len()).collect();
    let mut removed = vec![false; nv];
    let mut select_stack: Vec<usize> = Vec::with_capacity(remaining.len());

    while !remaining.is_empty() {
        let mut picked_idx = None;
        for (idx, &u) in remaining.iter().enumerate() {
            if cur_deg[u] < k_for(crosses_call[u]) {
                picked_idx = Some(idx);
                break;
            }
        }
        let idx = picked_idx.unwrap_or_else(|| {
            // Potential spill: pick node with smallest spill_cost / degree.
            remaining
                .iter()
                .enumerate()
                .min_by(|&(_, &a), &(_, &b)| {
                    let ca = (spill_cost[a] as f64) / (cur_deg[a].max(1) as f64);
                    let cb = (spill_cost[b] as f64) / (cur_deg[b].max(1) as f64);
                    ca.partial_cmp(&cb)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.cmp(&b))
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        });
        let u = remaining.swap_remove(idx);
        removed[u] = true;
        select_stack.push(u);
        for &w in &adj[u] {
            if !removed[w] && cur_deg[w] > 0 {
                cur_deg[w] -= 1;
            }
        }
    }

    // Select colors (or reuse spill slots across non-interfering spilled nodes).
    let mut node_loc: Vec<Option<Loc>> = vec![None; nv];
    let mut spill_slot_idx: Vec<Option<usize>> = vec![None; nv];
    let spill_base = *spill_off;
    let mut max_spill_slot = 0usize;

    while let Some(u) = select_stack.pop() {
        let mut forbidden_regs = HashSet::new();
        let mut forbidden_spills = HashSet::new();
        for &w in &adj[u] {
            match node_loc[w] {
                Some(Loc::Reg(r)) => {
                    forbidden_regs.insert(r);
                }
                Some(Loc::Spill(_)) => {
                    if let Some(si) = spill_slot_idx[w] {
                        forbidden_spills.insert(si);
                    }
                }
                None => {}
            }
        }
        let chosen = if f.has_calls && !crosses_call[u] {
            SCRATCH_LEAF_REGS
                .iter()
                .chain(vreg_pool.iter())
                .copied()
                .find(|r| !forbidden_regs.contains(r))
        } else {
            vreg_pool
                .iter()
                .copied()
                .find(|r| !forbidden_regs.contains(r))
        };
        if let Some(r) = chosen {
            used_regs_set.insert(r);
            node_loc[u] = Some(Loc::Reg(r));
        } else {
            let mut si = 0usize;
            while forbidden_spills.contains(&si) {
                si += 1;
            }
            spill_slot_idx[u] = Some(si);
            max_spill_slot = max_spill_slot.max(si + 1);
            let off = spill_base - ((si as i32 + 1) * 8);
            node_loc[u] = Some(Loc::Spill(off));
        }
    }
    if max_spill_slot > 0 {
        *spill_off = (*spill_off).min(spill_base - (max_spill_slot as i32 * 8));
    }
    for (ni, &v) in mat_vregs.iter().enumerate() {
        let r = find(&mut alias, ni);
        if let Some(loc) = node_loc[r] {
            vlocs[v] = VLoc::Home(loc);
        }
    }
}
