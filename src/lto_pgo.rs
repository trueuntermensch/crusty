//! LTO (`.crusty.ir` serialization/deserialization + cross-module IR pool)
//! and PGO (edge-counter instrumentation, profile loading, hot-block layout).

use crate::ast::{BinOp, SymId, UnOp};
use crate::ir::{BasicBlock, BlockId, IrFunc, IrInst, IrOp, IrTerm, IrTy, VReg};
use std::collections::HashMap;
use std::path::Path;

const IR_MAGIC: &[u8; 5] = b"CRIR1";

struct Writer(Vec<u8>);
impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
}

struct Reader<'a>(&'a [u8], usize);
impl<'a> Reader<'a> {
    fn u8(&mut self) -> Option<u8> {
        let v = *self.0.get(self.1)?;
        self.1 += 1;
        Some(v)
    }
    fn u32(&mut self) -> Option<u32> {
        let s = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(u32::from_le_bytes(s.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        let s = self.0.get(self.1..self.1 + 8)?;
        self.1 += 8;
        Some(u64::from_le_bytes(s.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        let s = self.0.get(self.1..self.1 + 8)?;
        self.1 += 8;
        Some(i64::from_le_bytes(s.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.u32()? as usize;
        let s = self.0.get(self.1..self.1 + len)?;
        self.1 += len;
        Some(s.to_vec())
    }
    fn str(&mut self) -> Option<String> {
        let b = self.bytes()?;
        String::from_utf8(b).ok()
    }
}

fn enc_ty(ty: IrTy) -> u8 {
    match ty {
        IrTy::I8 => 0,
        IrTy::U8 => 1,
        IrTy::I16 => 2,
        IrTy::U16 => 3,
        IrTy::I32 => 4,
        IrTy::U32 => 5,
        IrTy::I64 => 6,
        IrTy::U64 => 7,
        IrTy::F32 => 8,
        IrTy::F64 => 9,
    }
}

fn dec_ty(v: u8) -> Option<IrTy> {
    Some(match v {
        0 => IrTy::I8,
        1 => IrTy::U8,
        2 => IrTy::I16,
        3 => IrTy::U16,
        4 => IrTy::I32,
        5 => IrTy::U32,
        6 => IrTy::I64,
        7 => IrTy::U64,
        8 => IrTy::F32,
        9 => IrTy::F64,
        _ => return None,
    })
}

fn enc_binop(op: BinOp) -> u8 {
    match op {
        BinOp::Add => 0,
        BinOp::Sub => 1,
        BinOp::Mul => 2,
        BinOp::Div => 3,
        BinOp::Mod => 4,
        BinOp::Shl => 5,
        BinOp::Shr => 6,
        BinOp::BitAnd => 7,
        BinOp::BitOr => 8,
        BinOp::BitXor => 9,
        BinOp::Eq => 10,
        BinOp::Ne => 11,
        BinOp::Lt => 12,
        BinOp::Le => 13,
        BinOp::Gt => 14,
        BinOp::Ge => 15,
        BinOp::LogAnd => 16,
        BinOp::LogOr => 17,
    }
}

fn dec_binop(v: u8) -> Option<BinOp> {
    Some(match v {
        0 => BinOp::Add,
        1 => BinOp::Sub,
        2 => BinOp::Mul,
        3 => BinOp::Div,
        4 => BinOp::Mod,
        5 => BinOp::Shl,
        6 => BinOp::Shr,
        7 => BinOp::BitAnd,
        8 => BinOp::BitOr,
        9 => BinOp::BitXor,
        10 => BinOp::Eq,
        11 => BinOp::Ne,
        12 => BinOp::Lt,
        13 => BinOp::Le,
        14 => BinOp::Gt,
        15 => BinOp::Ge,
        16 => BinOp::LogAnd,
        17 => BinOp::LogOr,
        _ => return None,
    })
}

fn enc_unop(op: UnOp) -> u8 {
    match op {
        UnOp::Neg => 0,
        UnOp::Plus => 1,
        UnOp::BitNot => 2,
        UnOp::Not => 3,
        UnOp::Addr => 4,
        UnOp::Deref => 5,
    }
}

fn dec_unop(v: u8) -> Option<UnOp> {
    Some(match v {
        0 => UnOp::Neg,
        1 => UnOp::Plus,
        2 => UnOp::BitNot,
        3 => UnOp::Not,
        4 => UnOp::Addr,
        5 => UnOp::Deref,
        _ => return None,
    })
}

pub fn serialize_ir_funcs(funcs: &[IrFunc]) -> Vec<u8> {
    let mut w = Writer(Vec::new());
    w.0.extend_from_slice(IR_MAGIC);
    w.u32(funcs.len() as u32);
    for f in funcs {
        w.str(&f.name);
        match f.ret_ty {
            Some(t) => {
                w.u8(1);
                w.u8(enc_ty(t));
            }
            None => w.u8(0),
        }
        w.u8(if f.has_calls { 1 } else { 0 });
        w.u8(if f.is_static { 1 } else { 0 });
        w.u8(if f.ptr_is_64 { 1 } else { 0 });
        w.u32(f.params.len() as u32);
        for &p in &f.params {
            w.u64(p as u64);
        }
        w.u32(f.locals.len() as u32);
        for &l in &f.locals {
            w.u64(l as u64);
        }
        w.u32(f.sym_tys.len() as u32);
        for (&s, &t) in &f.sym_tys {
            w.u64(s as u64);
            w.u8(enc_ty(t));
        }
        w.u32(f.vreg_tys.len() as u32);
        for &t in &f.vreg_tys {
            w.u8(enc_ty(t));
        }
        w.u32(f.loops.len() as u32);
        for &(a, b) in &f.loops {
            w.u32(a as u32);
            w.u32(b as u32);
        }
        w.u32(f.blocks.len() as u32);
        for blk in &f.blocks {
            w.u32(blk.id as u32);
            w.u32(blk.insts.len() as u32);
            for inst in &blk.insts {
                match inst.dst {
                    Some(d) => {
                        w.u8(1);
                        w.u32(d as u32);
                    }
                    None => w.u8(0),
                }
                w.u8(enc_ty(inst.ty));
                match &inst.op {
                    IrOp::Const(c) => {
                        w.u8(0);
                        w.i64(*c);
                    }
                    IrOp::Str(b) => {
                        w.u8(1);
                        w.bytes(b);
                    }
                    IrOp::Copy(s) => {
                        w.u8(2);
                        w.u32(*s as u32);
                    }
                    IrOp::BinOp(op, a, b) => {
                        w.u8(3);
                        w.u8(enc_binop(*op));
                        w.u32(*a as u32);
                        w.u32(*b as u32);
                    }
                    IrOp::UnaryOp(op, a) => {
                        w.u8(4);
                        w.u8(enc_unop(*op));
                        w.u32(*a as u32);
                    }
                    IrOp::Cast(t, a) => {
                        w.u8(5);
                        w.u8(enc_ty(*t));
                        w.u32(*a as u32);
                    }
                    IrOp::LoadLocal(s) => {
                        w.u8(6);
                        w.u64(*s as u64);
                    }
                    IrOp::StoreLocal(s, v) => {
                        w.u8(7);
                        w.u64(*s as u64);
                        w.u32(*v as u32);
                    }
                    IrOp::LoadPtr(t, p) => {
                        w.u8(8);
                        w.u8(enc_ty(*t));
                        w.u32(*p as u32);
                    }
                    IrOp::StorePtr(t, p, v) => {
                        w.u8(9);
                        w.u8(enc_ty(*t));
                        w.u32(*p as u32);
                        w.u32(*v as u32);
                    }
                    IrOp::Phi(arms) => {
                        w.u8(10);
                        w.u32(arms.len() as u32);
                        for &(bb, vr) in arms {
                            w.u32(bb as u32);
                            w.u32(vr as u32);
                        }
                    }
                    IrOp::Call {
                        name,
                        args,
                        varargs,
                        ret_void,
                    } => {
                        w.u8(11);
                        w.str(name);
                        w.u8(if *varargs { 1 } else { 0 });
                        w.u8(if *ret_void { 1 } else { 0 });
                        w.u32(args.len() as u32);
                        for &a in args {
                            w.u32(a as u32);
                        }
                    }
                    IrOp::Select(c, t, e) => {
                        w.u8(12);
                        w.u32(*c as u32);
                        w.u32(*t as u32);
                        w.u32(*e as u32);
                    }
                    IrOp::Alloca(sz) => {
                        w.u8(13);
                        w.u32(*sz);
                    }
                }
            }
            match blk.term {
                IrTerm::Jump(t) => {
                    w.u8(0);
                    w.u32(t as u32);
                }
                IrTerm::Branch(c, t, e) => {
                    w.u8(1);
                    w.u32(c as u32);
                    w.u32(t as u32);
                    w.u32(e as u32);
                }
                IrTerm::Return(Some(v)) => {
                    w.u8(2);
                    w.u8(1);
                    w.u32(v as u32);
                }
                IrTerm::Return(None) => {
                    w.u8(2);
                    w.u8(0);
                }
                IrTerm::Unreachable => {
                    w.u8(3);
                }
            }
        }
    }
    w.0
}

pub fn deserialize_ir_funcs(bytes: &[u8]) -> Option<Vec<IrFunc>> {
    if bytes.get(0..5) != Some(IR_MAGIC) {
        return None;
    }
    let mut r = Reader(bytes, 5);
    let nfuncs = r.u32()? as usize;
    let mut funcs = Vec::with_capacity(nfuncs);
    for _ in 0..nfuncs {
        let name = r.str()?;
        let ret_ty = match r.u8()? {
            0 => None,
            1 => Some(dec_ty(r.u8()?)?),
            _ => return None,
        };
        let has_calls = r.u8()? != 0;
        let is_static = r.u8()? != 0;
        let ptr_is_64 = r.u8()? != 0;
        let np = r.u32()? as usize;
        let mut params = Vec::with_capacity(np);
        for _ in 0..np {
            params.push(r.u64()? as SymId);
        }
        let nl = r.u32()? as usize;
        let mut locals = Vec::with_capacity(nl);
        for _ in 0..nl {
            locals.push(r.u64()? as SymId);
        }
        let nst = r.u32()? as usize;
        let mut sym_tys = HashMap::with_capacity(nst);
        for _ in 0..nst {
            let s = r.u64()? as SymId;
            let t = dec_ty(r.u8()?)?;
            sym_tys.insert(s, t);
        }
        let nvt = r.u32()? as usize;
        let mut vreg_tys = Vec::with_capacity(nvt);
        for _ in 0..nvt {
            vreg_tys.push(dec_ty(r.u8()?)?);
        }
        let nlp = r.u32()? as usize;
        let mut loops = Vec::with_capacity(nlp);
        for _ in 0..nlp {
            loops.push((r.u32()? as BlockId, r.u32()? as BlockId));
        }
        let nblk = r.u32()? as usize;
        let mut blocks = Vec::with_capacity(nblk);
        for _ in 0..nblk {
            let id = r.u32()? as BlockId;
            let ni = r.u32()? as usize;
            let mut insts = Vec::with_capacity(ni);
            for _ in 0..ni {
                let dst = match r.u8()? {
                    0 => None,
                    1 => Some(r.u32()? as VReg),
                    _ => return None,
                };
                let ty = dec_ty(r.u8()?)?;
                let op = match r.u8()? {
                    0 => IrOp::Const(r.i64()?),
                    1 => IrOp::Str(r.bytes()?),
                    2 => IrOp::Copy(r.u32()? as VReg),
                    3 => IrOp::BinOp(dec_binop(r.u8()?)?, r.u32()? as VReg, r.u32()? as VReg),
                    4 => IrOp::UnaryOp(dec_unop(r.u8()?)?, r.u32()? as VReg),
                    5 => IrOp::Cast(dec_ty(r.u8()?)?, r.u32()? as VReg),
                    6 => IrOp::LoadLocal(r.u64()? as SymId),
                    7 => IrOp::StoreLocal(r.u64()? as SymId, r.u32()? as VReg),
                    8 => IrOp::LoadPtr(dec_ty(r.u8()?)?, r.u32()? as VReg),
                    9 => IrOp::StorePtr(dec_ty(r.u8()?)?, r.u32()? as VReg, r.u32()? as VReg),
                    10 => {
                        let na = r.u32()? as usize;
                        let mut arms = Vec::with_capacity(na);
                        for _ in 0..na {
                            arms.push((r.u32()? as BlockId, r.u32()? as VReg));
                        }
                        IrOp::Phi(arms)
                    }
                    11 => {
                        let cname = r.str()?;
                        let varargs = r.u8()? != 0;
                        let ret_void = r.u8()? != 0;
                        let na = r.u32()? as usize;
                        let mut args = Vec::with_capacity(na);
                        for _ in 0..na {
                            args.push(r.u32()? as VReg);
                        }
                        IrOp::Call {
                            name: cname,
                            args,
                            varargs,
                            ret_void,
                        }
                    }
                    12 => IrOp::Select(r.u32()? as VReg, r.u32()? as VReg, r.u32()? as VReg),
                    13 => IrOp::Alloca(r.u32()?),
                    _ => return None,
                };
                insts.push(IrInst { dst, ty, op });
            }
            let term = match r.u8()? {
                0 => IrTerm::Jump(r.u32()? as BlockId),
                1 => IrTerm::Branch(r.u32()? as VReg, r.u32()? as BlockId, r.u32()? as BlockId),
                2 => match r.u8()? {
                    0 => IrTerm::Return(None),
                    1 => IrTerm::Return(Some(r.u32()? as VReg)),
                    _ => return None,
                },
                3 => IrTerm::Unreachable,
                _ => return None,
            };
            blocks.push(BasicBlock { id, insts, term });
        }
        funcs.push(IrFunc {
            name,
            ret_ty,
            params,
            locals,
            sym_tys,
            blocks,
            vreg_tys,
            loops,
            has_calls,
            is_static,
            ptr_is_64,
        });
    }
    Some(funcs)
}

/// Extract `.crusty.ir` section from an ELF64 relocatable object file.
pub fn extract_crusty_ir_from_elf(obj: &[u8]) -> Option<(Vec<IrFunc>, bool)> {
    if obj.len() < 64 || &obj[0..4] != b"\x7fELF" || obj[4] != 2 {
        return None;
    }
    let shoff = u64::from_le_bytes(obj[40..48].try_into().ok()?) as usize;
    let shentsize = u16::from_le_bytes(obj[58..60].try_into().ok()?) as usize;
    let shnum = u16::from_le_bytes(obj[60..62].try_into().ok()?) as usize;
    let shstrndx = u16::from_le_bytes(obj[62..64].try_into().ok()?) as usize;
    if shoff == 0 || shentsize < 64 || shstrndx >= shnum {
        return None;
    }
    let shstr_hdr = shoff + shstrndx * shentsize;
    let shstr_off =
        u64::from_le_bytes(obj.get(shstr_hdr + 24..shstr_hdr + 32)?.try_into().ok()?) as usize;
    let shstr_size =
        u64::from_le_bytes(obj.get(shstr_hdr + 32..shstr_hdr + 40)?.try_into().ok()?) as usize;
    let shstr = obj.get(shstr_off..shstr_off + shstr_size)?;

    fn read_cstr(tab: &[u8], off: usize) -> &str {
        let s = tab.get(off..).unwrap_or(&[]);
        let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
        std::str::from_utf8(&s[..end]).unwrap_or("")
    }

    let mut ir_bytes: Option<&[u8]> = None;
    let mut symtab_hdr: Option<(usize, usize, usize)> = None;
    let mut strtab: &[u8] = &[];
    let mut strtab_idx: Option<usize> = None;

    for i in 0..shnum {
        let h = shoff + i * shentsize;
        let name_off = u32::from_le_bytes(obj.get(h..h + 4)?.try_into().ok()?) as usize;
        let sh_type = u32::from_le_bytes(obj.get(h + 4..h + 8)?.try_into().ok()?);
        let off = u64::from_le_bytes(obj.get(h + 24..h + 32)?.try_into().ok()?) as usize;
        let size = u64::from_le_bytes(obj.get(h + 32..h + 40)?.try_into().ok()?) as usize;
        let link = u32::from_le_bytes(obj.get(h + 40..h + 44)?.try_into().ok()?) as usize;
        let name = read_cstr(shstr, name_off);
        if name == ".crusty.ir" {
            ir_bytes = obj.get(off..off + size);
        } else if sh_type == 2 {
            symtab_hdr = Some((off, size, link));
            strtab_idx = Some(link);
        }
    }
    if let Some(si) = strtab_idx {
        let h = shoff + si * shentsize;
        let off = u64::from_le_bytes(obj.get(h + 24..h + 32)?.try_into().ok()?) as usize;
        let size = u64::from_le_bytes(obj.get(h + 32..h + 40)?.try_into().ok()?) as usize;
        strtab = obj.get(off..off + size).unwrap_or(&[]);
    }

    let funcs = deserialize_ir_funcs(ir_bytes?)?;
    // Check if all defined functions in this .o are in `funcs` and there are no defined STT_OBJECT globals.
    let mut can_replace = true;
    if let Some((soff, ssize, _)) = symtab_hdr {
        let mut pos = soff;
        while pos + 24 <= soff + ssize {
            let st_name = u32::from_le_bytes(obj[pos..pos + 4].try_into().ok()?) as usize;
            let st_info = obj[pos + 4];
            let st_shndx = u16::from_le_bytes(obj[pos + 6..pos + 8].try_into().ok()?);
            let st_type = st_info & 0xf;
            if st_shndx != 0 {
                if st_type == 1 {
                    // STT_OBJECT defined in this .o
                    can_replace = false;
                    break;
                }
                if st_type == 2 {
                    let sname = read_cstr(strtab, st_name);
                    if !funcs.iter().any(|f| f.name == sname) {
                        can_replace = false;
                        break;
                    }
                }
            }
            pos += 24;
        }
    } else {
        can_replace = false;
    }

    Some((funcs, can_replace))
}

#[derive(Debug, Default, Clone)]
pub struct PgoProfile {
    pub func_counts: HashMap<String, Vec<u64>>,
}

impl PgoProfile {
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut func_counts: HashMap<String, Vec<u64>> = HashMap::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(name) = parts.next() else { continue };
            let Some(bi_str) = parts.next() else { continue };
            let Some(cnt_str) = parts.next() else {
                continue;
            };
            let (Ok(bi), Ok(cnt)) = (bi_str.parse::<usize>(), cnt_str.parse::<u64>()) else {
                continue;
            };
            let entry = func_counts.entry(name.to_string()).or_default();
            if entry.len() <= bi {
                entry.resize(bi + 1, 0);
            }
            entry[bi] = entry[bi].saturating_add(cnt);
        }
        Some(Self { func_counts })
    }

    pub fn inline_budget(&self, func: &str) -> usize {
        match self.func_counts.get(func) {
            Some(v) => {
                let total: u64 = v.iter().copied().sum();
                if total >= 100 {
                    96
                } else if total == 0 {
                    12
                } else {
                    32
                }
            }
            None => 32,
        }
    }
}

/// Reorder basic blocks so the hotter successor of each conditional branch
/// is placed immediately after it (`bi + 1`) as the fallthrough target.
pub fn apply_pgo_layout(f: &mut IrFunc, counts: &[u64]) {
    let n = f.blocks.len();
    if n <= 2 {
        return;
    }
    let cnt = |b: BlockId| -> u64 { counts.get(b).copied().unwrap_or(0) };
    let mut visited = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        if b >= n || visited[b] {
            continue;
        }
        visited[b] = true;
        order.push(b);
        match f.blocks[b].term {
            IrTerm::Jump(t) => work.push(t),
            IrTerm::Branch(_, t, e) => {
                // Push colder first so hotter is popped next (placed at bi + 1)
                if cnt(t) >= cnt(e) {
                    work.push(e);
                    work.push(t);
                } else {
                    work.push(t);
                    work.push(e);
                }
            }
            _ => {}
        }
    }
    for i in 0..n {
        if !visited[i] {
            order.push(i);
        }
    }
    if order.iter().enumerate().all(|(i, &o)| i == o) {
        return;
    }
    let mut remap = vec![0usize; n];
    for (new_i, &old_i) in order.iter().enumerate() {
        remap[old_i] = new_i;
    }
    let old_blocks = std::mem::take(&mut f.blocks);
    let mut old_opts: Vec<Option<BasicBlock>> = old_blocks.into_iter().map(Some).collect();
    for (new_i, &old_i) in order.iter().enumerate() {
        let mut blk = old_opts[old_i].take().unwrap();
        blk.id = new_i;
        for inst in &mut blk.insts {
            if let IrOp::Phi(arms) = &mut inst.op {
                for (bb, _) in arms {
                    *bb = remap[*bb];
                }
            }
        }
        blk.term = match blk.term {
            IrTerm::Jump(t) => IrTerm::Jump(remap[t]),
            IrTerm::Branch(c, t, e) => IrTerm::Branch(c, remap[t], remap[e]),
            other => other,
        };
        f.blocks.push(blk);
    }
}

/// Instrument x86_64 IR assembly lines to increment per-block 64-bit counters.
pub fn instrument_x86_64_ir_lines(
    lines: Vec<String>,
    func_name: &str,
    num_blocks: usize,
) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len() + num_blocks * 2);
    let cnt_sym = format!("__crusty_pgo_cnt_{}", func_name);
    let entry_lbl = format!("{}:", func_name);
    let mut instrumented_entry = false;
    for line in lines {
        out.push(line.clone());
        if !instrumented_entry && line == entry_lbl {
            instrumented_entry = true;
            out.push(format!("incq {}(%rip)", cnt_sym));
        } else if let Some(rest) = line.strip_prefix(&format!(".Lir_{}_", func_name)) {
            if let Some(num_str) = rest.strip_suffix(':') {
                if let Ok(bi) = num_str.parse::<usize>() {
                    if bi < num_blocks {
                        out.push(format!("incq {}+{}(%rip)", cnt_sym, bi * 8));
                    }
                }
            }
        }
    }
    out
}

/// Emit `.bss` counter arrays and `.fini_array` dumper writing `crusty_pgo.profraw` on exit.
pub fn emit_pgo_runtime_x86_64(funcs: &[(String, usize)], prof_path: &str, tu_id: usize) -> String {
    if funcs.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    s.push_str(".section .bss\n");
    for (name, nblocks) in funcs {
        let sym = format!("__crusty_pgo_cnt_{}", name);
        s.push_str(&format!(
            ".balign 8\n{}:\n.zero {}\n",
            sym,
            (*nblocks).max(1) * 8
        ));
    }
    let esc_path = prof_path.replace('\\', "\\\\").replace('"', "\\\"");
    s.push_str(".section .rodata\n");
    s.push_str(&format!(
        ".Lpgo_path_{}:\n.string \"{}\"\n",
        tu_id, esc_path
    ));
    s.push_str(&format!(".Lpgo_mode_{}:\n.string \"a\"\n", tu_id));
    s.push_str(&format!(
        ".Lpgo_fmt_{}:\n.string \"%s %lu %llu\\n\"\n",
        tu_id
    ));
    for (idx, (name, _)) in funcs.iter().enumerate() {
        s.push_str(&format!(
            ".Lpgo_fn_{}_{}:\n.string \"{}\"\n",
            tu_id, idx, name
        ));
    }
    s.push_str(".section .text\n");
    let dump_fn = format!("__crusty_pgo_dump_{}", tu_id);
    s.push_str(&format!(".type {}, @function\n{}:\n", dump_fn, dump_fn));
    s.push_str("pushq %rbp\nmovq %rsp, %rbp\npushq %rbx\npushq %r12\n");
    s.push_str(&format!("leaq .Lpgo_path_{}(%rip), %rdi\n", tu_id));
    s.push_str(&format!("leaq .Lpgo_mode_{}(%rip), %rsi\n", tu_id));
    s.push_str("call fopen@PLT\ntestq %rax, %rax\nje .Lpgo_done_");
    s.push_str(&format!("{}\nmovq %rax, %r12\n", tu_id));
    for (idx, (name, nblocks)) in funcs.iter().enumerate() {
        let sym = format!("__crusty_pgo_cnt_{}", name);
        let lp = format!(".Lpgo_lp_{}_{}", tu_id, idx);
        let sk = format!(".Lpgo_sk_{}_{}", tu_id, idx);
        s.push_str(&format!("xorl %ebx, %ebx\n{}:\n", lp));
        s.push_str(&format!("leaq {}(%rip), %rax\n", sym));
        s.push_str("movq (%rax, %rbx, 8), %rcx\ntestq %rcx, %rcx\nje ");
        s.push_str(&format!("{}\n", sk));
        s.push_str("movq %r12, %rdi\n");
        s.push_str(&format!("leaq .Lpgo_fmt_{}(%rip), %rsi\n", tu_id));
        s.push_str(&format!("leaq .Lpgo_fn_{}_{}(%rip), %rdx\n", tu_id, idx));
        s.push_str("movq %rbx, %r8\nmovq %rcx, %r9\n");
        // fprintf(fp, "%s %lu %llu\n", fn_name, bi, cnt): rdi=fp, rsi=fmt, rdx=fn, rcx=bi, r8=cnt
        s.push_str(
            "movq %rbx, %rcx\nmovq (%rax, %rbx, 8), %r8\nxorl %eax, %eax\ncall fprintf@PLT\n",
        );
        s.push_str(&format!(
            "{}:\naddq $1, %rbx\ncmpq ${}, %rbx\njb {}\n",
            sk, nblocks, lp
        ));
    }
    s.push_str("movq %r12, %rdi\ncall fclose@PLT\n");
    s.push_str(&format!(
        ".Lpgo_done_{}:\npopq %r12\npopq %rbx\npopq %rbp\nret\n",
        tu_id
    ));
    s.push_str(".section .fini_array,\"aw\",@fini_array\n.balign 8\n");
    s.push_str(&format!(".quad {}\n", dump_fn));
    s
}
