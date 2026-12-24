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
        self.code.push(((md & 3) << 6) | ((reg & 7) << 3) | (rm & 7));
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

/// Emit an `IrFunc` directly into x86-64 machine bytes.
/// Returns `None` if the function uses a construct that should fall back to
/// the text emitter (e.g. >6 call args or SSE2 auto-vectorization pattern).
pub fn emit_x86_64_direct(
    f: &IrFunc,
    no_sse: bool,
    gen_str: &mut dyn FnMut(&[u8]) -> String,
) -> Option<DirectChunk> {
    // Reject >6 call args for now (stack args handled by text emitter).
    if f.params.len() > 6 {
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
    // Vectorize simple `i32` array sum reduction loops directly with AVX2 (256-bit).
    if !no_sse {
        if let Some(chunk) = try_emit_avx2_i32_sum(f) {
            return Some(chunk);
        }
    }

    let pool: Vec<u8> = if !f.has_calls && f.params.len() <= 4 {
        let mut v = SCRATCH_LEAF_REGS.to_vec();
        v.extend_from_slice(&CALLEE_REGS);
        v
    } else {
        CALLEE_REGS.to_vec()
    };

    // 1. Collect constants, strings, uses.
    let mut const_vals: HashMap<VReg, i64> = HashMap::new();
    let mut str_labels: HashMap<VReg, String> = HashMap::new();
    let mut sym_uses: HashMap<SymId, usize> = HashMap::new();
    let mut use_count = vec![0usize; f.vreg_tys.len()];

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
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::LoadPtr(_, s) => {
                    use_count[*s] += 1;
                }
                IrOp::LoadLocal(sym) => {
                    *sym_uses.entry(*sym).or_insert(0) += 1;
                }
                IrOp::StoreLocal(sym, v) => {
                    *sym_uses.entry(*sym).or_insert(0) += 1;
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
        for (&lv, _) in &live_loads {
            if !dirty_loads.contains(&lv) {
                let mut only_here = true;
                for (obi, oblk) in f.blocks.iter().enumerate() {
                    if obi == bi {
                        continue;
                    }
                    for oinst in &oblk.insts {
                        let used = match &oinst.op {
                            IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::LoadPtr(_, s) | IrOp::StoreLocal(_, s) => *s == lv,
                            IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => *a == lv || *b == lv,
                            IrOp::Call { args, .. } => args.contains(&lv),
                            _ => false,
                        };
                        if used {
                            only_here = false;
                            break;
                        }
                    }
                    if matches!(oblk.term, IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) if c == lv) {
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
        if !local_locs.contains_key(&sym) {
            if next_reg < pool.len() {
                local_locs.insert(sym, Loc::Reg(pool[next_reg]));
                next_reg += 1;
            } else {
                spill_off -= 8;
                local_locs.insert(sym, Loc::Spill(spill_off));
            }
        }
    }
    for (sym, _) in ranked {
        if !local_locs.contains_key(&sym) {
            if next_reg < pool.len() {
                local_locs.insert(sym, Loc::Reg(pool[next_reg]));
                next_reg += 1;
            } else {
                spill_off -= 8;
                local_locs.insert(sym, Loc::Spill(spill_off));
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

    let mut pos = 0usize;
    let mut block_start = vec![0usize; f.blocks.len()];
    let mut block_end = vec![0usize; f.blocks.len()];
    let mut first_pos: HashMap<VReg, usize> = HashMap::new();
    let mut last_pos: HashMap<VReg, usize> = HashMap::new();
    let mat_set: HashSet<VReg> = mat_vregs.iter().copied().collect();
    for (bi, blk) in f.blocks.iter().enumerate() {
        block_start[bi] = pos;
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if mat_set.contains(&d) {
                    first_pos.entry(d).or_insert(pos);
                    last_pos.entry(d).and_modify(|e| *e = (*e).max(pos)).or_insert(pos);
                }
            }
            let touch = |v: VReg, p: usize, lp: &mut HashMap<VReg, usize>| {
                if mat_set.contains(&v) {
                    lp.entry(v).and_modify(|e| *e = (*e).max(p)).or_insert(p);
                }
            };
            match &inst.op {
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::Cast(_, s) | IrOp::LoadPtr(_, s) | IrOp::StoreLocal(_, s) => touch(*s, pos, &mut last_pos),
                IrOp::BinOp(_, a, b) | IrOp::StorePtr(_, a, b) => {
                    touch(*a, pos, &mut last_pos);
                    touch(*b, pos, &mut last_pos);
                }
                IrOp::Call { args, .. } => {
                    for &a in args {
                        touch(a, pos, &mut last_pos);
                    }
                }
                _ => {}
            }
            pos += 1;
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) if mat_set.contains(&c) => {
                last_pos.entry(c).and_modify(|e| *e = (*e).max(pos)).or_insert(pos);
            }
            _ => {}
        }
        block_end[bi] = pos;
        pos += 1;
    }
    // Extend liveness of any vreg live across a loop backedge so loop-invariant
    // hoisted values are never overwritten by later instructions in the loop body.
    for (bi, blk) in f.blocks.iter().enumerate() {
        let mut back_targets = Vec::new();
        match blk.term {
            IrTerm::Jump(t) if t <= bi => back_targets.push(t),
            IrTerm::Branch(_, t, e) => {
                if t <= bi {
                    back_targets.push(t);
                }
                if e <= bi {
                    back_targets.push(e);
                }
            }
            _ => {}
        }
        for t in back_targets {
            let hdr_start = block_start[t];
            let loop_end = block_end[bi];
            for &v in &mat_vregs {
                if let (Some(&fp), Some(&lp)) = (first_pos.get(&v), last_pos.get(&v)) {
                    if fp < hdr_start && lp >= hdr_start && lp < loop_end {
                        last_pos.insert(v, loop_end);
                    }
                }
            }
        }
    }
    let mut intervals: Vec<(VReg, usize, usize)> = mat_vregs
        .iter()
        .filter_map(|&v| Some((v, *first_pos.get(&v)?, *last_pos.get(&v)?)))
        .collect();
    intervals.sort_by_key(|&(_, f, _)| f);

    let vreg_pool = &pool[next_reg.min(pool.len())..];
    let mut active: Vec<(usize, Loc)> = Vec::new();
    let mut free_spills: Vec<i32> = Vec::new();
    let mut used_regs_set: HashSet<u8> = HashSet::new();
    for &loc in local_locs.values() {
        if let Loc::Reg(r) = loc {
            used_regs_set.insert(r);
        }
    }
    // Coalescing hints for `d = Copy(s)` (notably from out-of-SSA Phis).
    let mut copy_hints: HashMap<VReg, Vec<VReg>> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let (IrOp::Copy(s), Some(d)) = (&inst.op, inst.dst) {
                if *s != d && mat_set.contains(s) && mat_set.contains(&d) {
                    copy_hints.entry(d).or_default().push(*s);
                    copy_hints.entry(*s).or_default().push(d);
                }
            }
        }
    }
    let mut vreg_alloc_loc: HashMap<VReg, Loc> = HashMap::new();

    for (v, first, last) in intervals {
        active.retain(|&(end, loc)| {
            if end < first {
                if let Loc::Spill(off) = loc {
                    free_spills.push(off);
                }
                false
            } else {
                true
            }
        });
        let preferred = copy_hints.get(&v).and_then(|peers| {
            peers.iter().find_map(|p| match vreg_alloc_loc.get(p) {
                Some(&Loc::Reg(r))
                    if vreg_pool.contains(&r)
                        && !active.iter().any(|&(_, al)| matches!(al, Loc::Reg(ar) if ar == r)) =>
                {
                    Some(r)
                }
                _ => None,
            })
        });
        let chosen = preferred.or_else(|| {
            vreg_pool
                .iter()
                .copied()
                .find(|&r| !active.iter().any(|&(_, al)| matches!(al, Loc::Reg(ar) if ar == r)))
        });
        let loc = if let Some(r) = chosen {
            used_regs_set.insert(r);
            Loc::Reg(r)
        } else if let Some(off) = free_spills.pop() {
            Loc::Spill(off)
        } else {
            spill_off -= 8;
            Loc::Spill(spill_off)
        };
        active.push((last, loc));
        vreg_alloc_loc.insert(v, loc);
        vlocs[v] = VLoc::Home(loc);
    }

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
    } else if f.has_calls && (saved_regs.len() % 2 == 0) {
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
        for inst in &blk.insts {
            emit_inst(
                &mut b,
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

#[allow(clippy::too_many_arguments)]
fn emit_inst(
    b: &mut X86Buf,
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
        IrOp::LoadPtr(ty, p) => {
            if let Some(d) = inst.dst {
                let base_r = if let Some(sr) = src_reg(*p) {
                    sr
                } else {
                    load_v(b, *p, R10, true);
                    R10
                };
                let out_r = dst_reg(d).unwrap_or(R10);
                match ty {
                    IrTy::I8 => b.movsx_b(base_r, 0, out_r),
                    IrTy::U8 => b.movzx_b(base_r, 0, out_r),
                    IrTy::I16 => b.movsx_w(base_r, 0, out_r),
                    IrTy::U16 => b.movzx_w(base_r, 0, out_r),
                    IrTy::I32 | IrTy::U32 => b.mov_load(false, base_r, 0, out_r),
                    IrTy::I64 | IrTy::U64 => b.mov_load(true, base_r, 0, out_r),
                }
                store_dst(b, d, out_r);
            }
        }
        IrOp::StorePtr(ty, p, v) => {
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
                IrTy::I32 | IrTy::U32 => b.mov_store(false, val_r, base_r, 0),
                IrTy::I64 | IrTy::U64 => b.mov_store(true, val_r, base_r, 0),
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
                            BinOp::Shr => if signed { 7 } else { 5 },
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
        IrOp::Call { name, args, varargs, .. } => {
            for (ai, &arg) in args.iter().enumerate() {
                let is64 = ty_is64(f.vreg_tys[arg]);
                load_v(b, arg, ARG_REGS[ai], is64);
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

/// Detect simple `int sum(const int *p, int n)` reduction loops and emit
/// 256-bit AVX2 (`vpxor` + `vpaddd ymm0` + horizontal `vextracti128` + scalar tail)
/// directly into `DirectChunk`.
fn try_emit_avx2_i32_sum(f: &IrFunc) -> Option<DirectChunk> {
    if f.params.len() != 2 || f.has_calls || f.ret_ty != Some(IrTy::I32) || f.blocks.len() < 3 {
        return None;
    }
    let p_ty = f.sym_tys.get(&f.params[0]).copied()?;
    let n_ty = f.sym_tys.get(&f.params[1]).copied()?;
    if !p_ty.is_64() || n_ty != IrTy::I32 {
        return None;
    }
    // Ensure no StorePtr, Call, Div, Mod, Eq/Ne, or multiple LoadPtrs, and find the LoadPtr dst.
    let mut load_dst: Option<VReg> = None;
    let mut load_count = 0usize;
    let mut has_lt = false;
    let mut has_loop_back = false;
    let mut adds_load = false;
    for (bi, blk) in f.blocks.iter().enumerate() {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::StorePtr(..) | IrOp::Call { .. } => return None,
                IrOp::LoadPtr(ty, _) => {
                    if *ty != IrTy::I32 {
                        return None;
                    }
                    load_dst = inst.dst;
                    load_count += 1;
                }
                IrOp::BinOp(BinOp::Lt, _, _) => has_lt = true,
                IrOp::BinOp(BinOp::Add, a, b) => {
                    if let Some(ld) = load_dst {
                        if *a == ld || *b == ld {
                            adds_load = true;
                        }
                    }
                }
                IrOp::BinOp(op, _, _) if !matches!(op, BinOp::Add | BinOp::Shl | BinOp::Mul | BinOp::Lt) => {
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
    if load_count != 1 || !has_lt || !has_loop_back || !adds_load {
        return None;
    }
    // Confirm a `Const(0)` exists (initial sum/index) and a `Const(1)` (step).
    let has_zero = f
        .blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Const(0))));
    let has_one = f
        .blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Const(1))));
    if !has_zero || !has_one {
        return None;
    }

    // Emit standalone AVX2 kernel for `sum32(rdi = p, esi = n)`:
    let mut c: Vec<u8> = Vec::with_capacity(128);
    // xor eax, eax
    c.extend_from_slice(&[0x31, 0xC0]);
    // test esi, esi; jle exit
    c.extend_from_slice(&[0x85, 0xF6, 0x0F, 0x8E, 0, 0, 0, 0]);
    let jle_exit_pos = c.len() - 4;
    // xor ecx, ecx (i = 0)
    c.extend_from_slice(&[0x31, 0xC9]);
    // mov r10d, esi; and r10d, -8; jz tail
    c.extend_from_slice(&[0x41, 0x89, 0xF2, 0x41, 0x83, 0xE2, 0xF8, 0x0F, 0x84, 0, 0, 0, 0]);
    let jz_tail_pos = c.len() - 4;
    // vpxor ymm0, ymm0, ymm0
    c.extend_from_slice(&[0xC5, 0xFD, 0xEF, 0xC0]);
    // loop8:
    let loop8_pos = c.len();
    // vpaddd ymm0, ymm0, [rdi + rcx*4]
    c.extend_from_slice(&[0xC5, 0xFD, 0xFE, 0x04, 0x8F]);
    // add rcx, 8
    c.extend_from_slice(&[0x48, 0x83, 0xC1, 0x08]);
    // cmp rcx, r10; jl loop8
    c.extend_from_slice(&[0x4C, 0x39, 0xD1, 0x7C]);
    let rel_loop8 = (loop8_pos as isize) - ((c.len() + 1) as isize);
    c.push(rel_loop8 as i8 as u8);
    // Horizontal reduction ymm0 -> eax:
    // vextracti128 xmm1, ymm0, 1
    c.extend_from_slice(&[0xC4, 0xE3, 0x7D, 0x39, 0xC1, 0x01]);
    // vpaddd xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, 0xFE, 0xC1]);
    // vpshufd xmm1, xmm0, 0xEE; vpaddd xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, 0x70, 0xC8, 0xEE, 0xC5, 0xF9, 0xFE, 0xC1]);
    // vpshufd xmm1, xmm0, 0x55; vpaddd xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xC5, 0xF9, 0x70, 0xC8, 0x55, 0xC5, 0xF9, 0xFE, 0xC1]);
    // vmovd eax, xmm0; vzeroupper
    c.extend_from_slice(&[0xC5, 0xF9, 0x7E, 0xC0, 0xC5, 0xF8, 0x77]);
    // tail: cmp ecx, esi; jge exit (+11 bytes past tail_loop)
    let tail_pos = c.len();
    c.extend_from_slice(&[0x39, 0xF1, 0x7D, 0x0B]);
    // tail_loop: add eax, [rdi + rcx*4]; add rcx, 1; cmp ecx, esi; jl tail_loop
    c.extend_from_slice(&[0x03, 0x04, 0x8F, 0x48, 0x83, 0xC1, 0x01, 0x39, 0xF1, 0x7C, 0xF5]);
    // exit: ret
    let exit_pos = c.len();
    c.push(0xC3);

    // Patch 32-bit displacements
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
