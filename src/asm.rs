// src/asm.rs - internal assembler for the subset of GNU assembly that
// crusty's own backends emit. Produces ELF relocatable objects directly
// (see src/elf.rs), replacing the external `as` step. Anything outside
// the emitted subset (e.g. verbatim user `asm(...)` lines) is an error;
// the driver falls back to the external assembler for such files.

use crate::backend::Target;
use crate::elf;
use std::collections::{HashMap, HashSet};

#[cfg(feature = "arm")]
pub mod arm;
#[cfg(feature = "loongarch64")]
pub mod loongarch64;
#[cfg(feature = "ppc64le")]
pub mod ppc64;
#[cfg(feature = "riscv64")]
pub mod riscv;
#[cfg(any(feature = "x86_64", feature = "i386"))]
pub mod x86;
#[cfg(any(feature = "x86_64", feature = "i386"))]
pub mod x86_vex;
#[cfg(feature = "aarch64")]
pub mod aarch64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Abs32,
    Abs64,
    // x86
    PcRel32,
    Plt32,
    GotPcRel,
    GotTpOff,
    TpOff32,
    TlsGd,
    Abs32S,
    // RISC-V
    RvHi20,
    RvLo12I,
    RvLo12S,
    RvPcrelHi20,
    RvPcrelLo12,
    RvCall,
    RvJal,
    RvBranch,
    // AArch64
    A64AdrP,
    A64AddLo12,
    A64LdrLit19,
    A64Branch26,
    A64Cond19,
    A64Cbz19,
    A64TlsGdAdrP,
    A64TlsGdLo12,
    A64GotAdrP,
    A64GotLo12,
    // ARM
    ArmMovw,
    ArmMovt,
    ArmCall24,
    ArmJump24,
    ArmPrel31,
    ArmTlsGd,
    // LoongArch64
    LaB16,
    LaB21,
    LaB26,
    LaPcalaHi20,
    LaPcalaLo12,
    LaGotHi20,
    LaGotLo12,
    LaTlsGdHi20,
}

#[derive(Clone)]
pub struct Expr {
    pub sym: Option<String>,
    pub add: i64,
}
impl Expr {
    pub fn num(v: i64) -> Expr {
        Expr { sym: None, add: v }
    }
    pub fn is_num(&self) -> bool {
        self.sym.is_none()
    }
}

#[derive(Clone)]
pub struct Fix {
    pub sec: usize,
    /// r_offset for the emitted relocation.
    pub off: u64,
    /// Byte offset of the container (instruction or data field).
    pub field_off: u64,
    /// Bit position of the field within the u32 at field_off (0 for data).
    pub bits: u32,
    /// Field length in bits (0 => full 32/64-bit data field per kind).
    pub blen: u32,
    pub kind: Kind,
    pub sym: String,
    pub add: i64,
    /// Partner instruction offset (same section), e.g. RISC-V hi20 for lo12.
    pub aux: u64,
}

pub struct Sec {
    pub name: String,
    pub typ: u32,
    pub flags: u64,
    pub data: Vec<u8>,
    pub align: u64,
}

pub struct Asm {
    pub target: Target,
    pub secs: Vec<Sec>,
    pub sec_index: HashMap<String, usize>,
    pub cur: usize,
    prev_sec: usize,
    sec_stack: Vec<(usize, usize)>,
    pub labels: HashMap<String, (usize, u64)>,
    pub num_labels: Vec<(u32, usize, u64)>,
    pub globals: HashSet<String>,
    pub weaks: HashSet<String>,
    pub hidden: HashSet<String>,
    pub aliases: Vec<(String, String)>,
    pub sym_types: HashMap<String, u8>,
    pub sym_sizes: HashMap<String, u64>,
    pub fixups: Vec<Fix>,
    pub dwarf_files: Vec<(u32, String)>,
    pub dwarf_locs: Vec<(usize, u64, u32, u32, u32)>,
    pub cfi_ranges: Vec<(usize, u64, u64)>,
    cfi_open: Option<(usize, u64)>,
}

pub fn parse_num(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, t) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let v: i128 = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(b) = t.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else {
        t.parse::<i128>().ok()?
    };
    Some((if neg { -v } else { v }) as i64)
}

pub fn parse_expr(s: &str) -> Result<Expr, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty expression".into());
    }
    let mut sym: Option<String> = None;
    let mut add: i64 = 0;
    let mut i = 0;
    let bytes = s.as_bytes();
    let mut first = true;
    while i < bytes.len() {
        let mut sign = 1i64;
        if bytes[i] == b'+' {
            i += 1;
        } else if bytes[i] == b'-' {
            sign = -1;
            i += 1;
        } else if !first {
            return Err(format!("bad expression {}", s));
        }
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let ndig0 = s[start..].chars().take_while(|c| c.is_ascii_digit()).count();
        let is_numref = bytes[i].is_ascii_digit()
            && ndig0 > 0
            && s.as_bytes().get(start + ndig0).map(|&c| c == b'b' || c == b'f').unwrap_or(false)
            && s.as_bytes().get(start + ndig0 + 1).map(|&c| !(c.is_ascii_alphanumeric() || c == b'_' || c == b'.' || c == b'$')).unwrap_or(true);
        if is_numref {
            // numeric local label reference like 1b / 2f
            let ndig = s[start..].chars().take_while(|c| c.is_ascii_digit()).count();
            let name = &s[start..start + ndig + 1];
            if sym.is_some() {
                return Err(format!("multiple symbols in {}", s));
            }
            if sign < 0 {
                return Err(format!("negated symbol in {}", s));
            }
            sym = Some(name.to_string());
            i = start + ndig + 1;
        } else if bytes[i].is_ascii_digit()
            || (bytes[i] == b'0' && i + 1 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X'))
        {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let n = parse_num(&s[start..i]).ok_or_else(|| format!("bad number in {}", s))?;
            add = add.wrapping_add(sign.wrapping_mul(n));
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' || bytes[i] == b'.' || bytes[i] == b'$' {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.' || bytes[i] == b'$')
            {
                i += 1;
            }
            let name = &s[start..i];
            if sym.is_some() {
                return Err(format!("multiple symbols in {}", s));
            }
            if sign < 0 {
                return Err(format!("negated symbol in {}", s));
            }
            sym = Some(name.to_string());
        } else {
            return Err(format!("bad expression {}", s));
        }
        first = false;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
    }
    Ok(Expr { sym, add })
}

/// Split operands on top-level commas (no nesting in crusty output except
/// brackets/braces/parens, which do not contain commas we must split on
/// except register lists `{r4, r5}` and memory `[r0, #8]` - handled by
/// depth tracking).
pub fn split_ops(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '[' | '(' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ']' | ')' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() || !out.is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn sec_defaults(name: &str) -> (u32, u64) {
    match name {
        ".text" | ".init" | ".fini" => (elf::SHT_PROGBITS, elf::SHF_ALLOC | elf::SHF_EXECINSTR),
        ".data" => (elf::SHT_PROGBITS, elf::SHF_ALLOC | elf::SHF_WRITE),
        ".bss" => (elf::SHT_NOBITS, elf::SHF_ALLOC | elf::SHF_WRITE),
        ".rodata" => (elf::SHT_PROGBITS, elf::SHF_ALLOC),
        ".tdata" => (elf::SHT_PROGBITS, elf::SHF_ALLOC | elf::SHF_WRITE | elf::SHF_TLS),
        ".tbss" => (elf::SHT_NOBITS, elf::SHF_ALLOC | elf::SHF_WRITE | elf::SHF_TLS),
        _ => (elf::SHT_PROGBITS, elf::SHF_ALLOC),
    }
}

impl Asm {
    pub fn new(target: Target) -> Asm {
        let mut a = Asm {
            target,
            secs: Vec::new(),
            sec_index: HashMap::new(),
            cur: 0,
            prev_sec: 0,
            sec_stack: Vec::new(),
            labels: HashMap::new(),
            num_labels: Vec::new(),
            globals: HashSet::new(),
            weaks: HashSet::new(),
            hidden: HashSet::new(),
            aliases: Vec::new(),
            sym_types: HashMap::new(),
            sym_sizes: HashMap::new(),
            fixups: Vec::new(),
            dwarf_files: Vec::new(),
            dwarf_locs: Vec::new(),
            cfi_ranges: Vec::new(),
            cfi_open: None,
        };
        a.section(".text", None, None);
        if target == Target::Arm {
            // .ARM.attributes: aeabi vendor, Tag_CPU_name "7-A", CPU_arch=10
            // (ARM v7), arch profile 'A', ARM/Thumb ISA use, FP_arch=4 (VFPv3),
            // Tag_ABI_VFP_args=1. Without this, objdump/ld default to ARMv4
            // and reject movw/strd/VFP instructions.
            let data: Vec<u8> = vec![
                0x41, 0x20, 0x00, 0x00, 0x00, b'a', b'e', b'a', b'b', b'i', 0x00, 0x01, 0x16,
                0x00, 0x00, 0x00, 0x05, b'7', b'-', b'A', 0x00, 0x06, 0x0a, 0x07, 0x41, 0x08,
                0x01, 0x09, 0x02, 0x0a, 0x04, 0x22, 0x01,
            ];
            let i = a.secs.len();
            a.secs.push(Sec {
                name: ".ARM.attributes".to_string(),
                typ: 0x7000_0003,
                flags: 0,
                data,
                align: 1,
            });
            a.sec_index.insert(".ARM.attributes".to_string(), i);
            a.cur = 0;
        }
        if target == Target::RiscV64 {
            // .riscv.attributes: "rv64imafdc" arch tag + stack align 16.
            let arch = b"rv64i2p1_m2p0_a2p1_f2p2_d2p2_c2p0\0";
            let mut data: Vec<u8> = vec![b'A'];
            // Tag_File(1) + uleb128 size + Tag_Arch(5) string + Tag_StackAlign(4) uleb 16
            let mut tags: Vec<u8> = vec![5u8];
            tags.extend_from_slice(arch);
            // Tag_File(1) + u32le size (incl. tag + size field) + tags
            let mut inner: Vec<u8> = vec![1u8];
            inner.extend_from_slice(&((tags.len() + 5) as u32).to_le_bytes());
            inner.extend_from_slice(&tags);
            let total = (4 + 6 + inner.len()) as u32;
            data.extend_from_slice(&total.to_le_bytes());
            data.extend_from_slice(b"riscv\0");
            data.extend_from_slice(&inner);
            let i = a.secs.len();
            a.secs.push(Sec {
                name: ".riscv.attributes".to_string(),
                typ: 0x7000_0003,
                flags: 0,
                data,
                align: 1,
            });
            a.sec_index.insert(".riscv.attributes".to_string(), i);
            a.cur = 0;
        }
        a
    }

    pub fn section(&mut self, name: &str, flags: Option<u64>, typ: Option<u32>) -> usize {
        if let Some(&i) = self.sec_index.get(name) {
            if self.cur != i {
                self.prev_sec = self.cur;
            }
            self.cur = i;
            return i;
        }
        let (mut t, mut f) = sec_defaults(name);
        if let Some(fl) = flags {
            f = fl;
        }
        if let Some(ty) = typ {
            t = ty;
        }
        let min_align = if name == ".text" {
            match self.target {
                Target::X86_64 => 16,
                _ => 4,
            }
        } else {
            1
        };
        self.secs.push(Sec {
            name: name.to_string(),
            typ: t,
            flags: f,
            data: Vec::new(),
            align: min_align,
        });
        let i = self.secs.len() - 1;
        self.sec_index.insert(name.to_string(), i);
        if self.cur != i {
            self.prev_sec = self.cur;
        }
        self.cur = i;
        i
    }

    pub fn off(&self) -> u64 {
        self.secs[self.cur].data.len() as u64
    }
    pub fn emit(&mut self, b: &[u8]) -> u64 {
        let o = self.off();
        self.secs[self.cur].data.extend_from_slice(b);
        o
    }
    pub fn emit_u32(&mut self, w: u32) -> u64 {
        self.emit(&w.to_le_bytes())
    }
    pub fn emit_u64(&mut self, w: u64) -> u64 {
        self.emit(&w.to_le_bytes())
    }
    pub fn pad_to(&mut self, align: u64) {
        if align <= 1 {
            return;
        }
        let s = &mut self.secs[self.cur];
        if align > s.align {
            s.align = align;
        }
        let len = s.data.len() as u64;
        let n = (align - len % align) % align;
        s.data.resize((len + n) as usize, 0);
    }
    pub fn patch_bits(&mut self, sec: usize, field_off: u64, bits: u32, blen: u32, val: u64) {
        let data = &mut self.secs[sec].data;
        if blen == 0 || blen >= 32 {
            // full-word field at field_off (instruction) - handled by caller
            let o = field_off as usize;
            if blen == 64 {
                data[o..o + 8].copy_from_slice(&val.to_le_bytes());
            } else {
                data[o..o + 4].copy_from_slice(&(val as u32).to_le_bytes());
            }
            return;
        }
        let o = field_off as usize;
        let cur = u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        let mask: u32 = if blen >= 32 { u32::MAX } else { ((1u64 << blen) - 1) as u32 };
        let new = (cur & !(mask << bits)) | (((val as u32) & mask) << bits);
        data[o..o + 4].copy_from_slice(&new.to_le_bytes());
    }
    pub fn add_fix(&mut self, f: Fix) {
        self.fixups.push(f);
    }
    pub fn fix(
        &self,
        off: u64,
        field_off: u64,
        bits: u32,
        blen: u32,
        kind: Kind,
        sym: String,
        add: i64,
        aux: u64,
    ) -> Fix {
        Fix {
            sec: self.cur,
            off,
            field_off,
            bits,
            blen,
            kind,
            sym,
            add,
            aux,
        }
    }

    fn directive(&mut self, name: &str, rest: &str) -> Result<(), String> {
        match name {
            "section" | "pushsection" => {
                let parts = split_ops(rest);
                let sec_name = parts.first().cloned().unwrap_or_default();
                let mut flags = None;
                let mut typ = None;
                for p in parts.iter().skip(1) {
                    let p = p.trim().to_string();
                    if p.starts_with('"') {
                        let inner = p.trim_matches('"');
                        let mut fl = 0u64;
                        for c in inner.chars() {
                            fl |= match c {
                                'a' => elf::SHF_ALLOC,
                                'w' => elf::SHF_WRITE,
                                'x' => elf::SHF_EXECINSTR,
                                'T' => elf::SHF_TLS,
                                'M' => elf::SHF_MERGE,
                                'S' => elf::SHF_STRINGS,
                                _ => 0,
                            };
                        }
                        flags = Some(fl);
                    } else if let Some(t) = p.strip_prefix('@') {
                        typ = Some(match t {
                            "progbits" => elf::SHT_PROGBITS,
                            "nobits" => elf::SHT_NOBITS,
                            "init_array" => elf::SHT_INIT_ARRAY,
                            "fini_array" => elf::SHT_FINI_ARRAY,
                            _ => elf::SHT_PROGBITS,
                        });
                    }
                }
                if name == "pushsection" {
                    self.sec_stack.push((self.cur, self.prev_sec));
                }
                self.section(&sec_name, flags, typ);
                Ok(())
            }
            "popsection" => {
                let (cur, prev) = self
                    .sec_stack
                    .pop()
                    .ok_or_else(|| ".popsection without matching .pushsection".to_string())?;
                self.cur = cur;
                self.prev_sec = prev;
                Ok(())
            }
            "previous" => {
                std::mem::swap(&mut self.cur, &mut self.prev_sec);
                Ok(())
            }
            "text" => {
                self.section(".text", None, None);
                Ok(())
            }
            "data" => {
                self.section(".data", None, None);
                Ok(())
            }
            "bss" => {
                self.section(".bss", None, None);
                Ok(())
            }
            "rodata" => {
                self.section(".rodata", None, None);
                Ok(())
            }
            "globl" | "global" => {
                for n in split_ops(rest) {
                    self.globals.insert(n.trim().to_string());
                }
                Ok(())
            }
            "weak" => {
                for n in split_ops(rest) {
                    let s = n.trim().to_string();
                    self.weaks.insert(s.clone());
                    self.globals.insert(s);
                }
                Ok(())
            }
            "set" | "equ" => {
                let parts = split_ops(rest);
                if parts.len() >= 2 {
                    self.aliases.push((parts[0].trim().to_string(), parts[1].trim().to_string()));
                }
                Ok(())
            }
            "hidden" => {
                for n in split_ops(rest) {
                    self.hidden.insert(n.trim().to_string());
                    self.globals.insert(n.trim().to_string());
                }
                Ok(())
            }
            "protected" => {
                for n in split_ops(rest) {
                    self.globals.insert(n.trim().to_string());
                }
                Ok(())
            }
            "internal" => {
                for n in split_ops(rest) {
                    self.globals.insert(n.trim().to_string());
                }
                Ok(())
            }
            "local" => {
                for n in split_ops(rest) {
                    self.globals.remove(n.trim());
                }
                Ok(())
            }
            "type" => {
                let parts = split_ops(rest);
                if parts.len() >= 2 {
                    let t = parts[1].trim().trim_start_matches('@').trim_start_matches('%');
                    let v = match t {
                        "function" => elf::STT_FUNC,
                        "object" => elf::STT_OBJECT,
                        "notype" => elf::STT_NOTYPE,
                        "tls_object" => 6,
                        _ => elf::STT_NOTYPE,
                    };
                    self.sym_types.insert(parts[0].trim().to_string(), v);
                }
                Ok(())
            }
            "size" => {
                let parts = split_ops(rest);
                if parts.len() >= 2 {
                    let nm = parts[0].trim().to_string();
                    let e = parts[1].trim();
                    let v = if let Some(rest2) = e.strip_prefix('.') {
                        if let Some(sym) = rest2.strip_prefix('-') {
                            let so = self.labels.get(sym).map(|&(_, o)| o).unwrap_or(0);
                            self.off().saturating_sub(so)
                        } else if let Some(n) = parse_num(e) {
                            n as u64
                        } else {
                            0
                        }
                    } else if let Some(n) = parse_num(e) {
                        n as u64
                    } else {
                        0
                    };
                    self.sym_sizes.insert(nm, v);
                }
                Ok(())
            }
            "balign" | "align" => {
                let n = parse_num(rest.trim()).ok_or("bad .balign")? as u64;
                self.pad_to(n);
                Ok(())
            }
            "p2align" => {
                let parts = split_ops(rest);
                let p = parts.first().and_then(|s| parse_num(s.trim())).ok_or("bad .p2align")? as u32;
                if p < 30 {
                    self.pad_to(1u64 << p);
                }
                Ok(())
            }
            "uleb128" | "sleb128" => {
                let is_signed = name == "sleb128";
                for part in split_ops(rest) {
                    let v = parse_num(part.trim()).ok_or("bad leb128 value")?;
                    if is_signed {
                        let mut val = v;
                        loop {
                            let byte = (val & 0x7f) as u8;
                            val >>= 7;
                            let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
                            self.emit(&[if done { byte } else { byte | 0x80 }]);
                            if done { break; }
                        }
                    } else {
                        let mut val = v as u64;
                        loop {
                            let byte = (val & 0x7f) as u8;
                            val >>= 7;
                            self.emit(&[if val == 0 { byte } else { byte | 0x80 }]);
                            if val == 0 { break; }
                        }
                    }
                }
                Ok(())
            }
            "zero" | "space" | "fill" => {
                let n = parse_num(split_ops(rest).first().cloned().unwrap_or_default().trim())
                    .ok_or("bad .zero")? as u64;
                let s = &mut self.secs[self.cur];
                s.data.resize(s.data.len() + n as usize, 0);
                Ok(())
            }
            "byte" | "word" | "hword" | "short" | "long" | "int" | "quad" | "xword" | "value" => {
                let (width, kind) = match name {
                    "byte" => (1u32, Kind::Abs32),
                    "word" | "hword" | "short" | "value" => (2u32, Kind::Abs32),
                    "quad" | "xword" => (8u32, Kind::Abs64),
                    _ => (4u32, Kind::Abs32),
                };
                for item in split_ops(rest) {
                    let item = item.trim().to_string();
                    if item.is_empty() {
                        continue;
                    }
                    let e = parse_expr(&item)?;
                    let o = self.off();
                    match width {
                        1 => {
                            self.secs[self.cur].data.push(e.add as u8);
                        }
                        2 => {
                            self.emit(&(e.add as u16).to_le_bytes());
                        }
                        4 => {
                            self.emit(&(e.add as u32).to_le_bytes());
                        }
                        _ => {
                            self.emit(&(e.add as u64).to_le_bytes());
                        }
                    }
                    if let Some(sym) = e.sym {
                        let kk = if width == 8 { Kind::Abs64 } else { kind };
                        let f = self.fix(o, o, 0, width * 8, kk, sym, e.add, 0);
                        self.add_fix(f);
                    }
                }
                Ok(())
            }
            "double" | "float" | "tfloat" | "single" => {
                for item in split_ops(rest) {
                    let item = item.trim().to_string();
                    if item.is_empty() {
                        continue;
                    }
                    let v: f64 = item.parse::<f64>().map_err(|_| format!("bad float {}", item))?;
                    match name {
                        "double" => {
                            self.emit(&v.to_bits().to_le_bytes());
                        }
                        "float" | "single" => {
                            self.emit(&(v as f32).to_bits().to_le_bytes());
                        }
                        _ => {
                            self.emit(&encode_f80(v));
                        }
                    }
                }
                Ok(())
            }
            "string" | "asciz" | "ascii" => {
                let bytes = parse_gas_string(rest.trim())?;
                self.emit(&bytes);
                if name != "ascii" {
                    self.secs[self.cur].data.push(0);
                }
                Ok(())
            }
            "comm" | "lcomm" => {
                let parts = split_ops(rest);
                if parts.len() < 2 {
                    return Err(".comm/.lcomm needs name,size".into());
                }
                let nm = parts[0].trim().to_string();
                let size = parse_num(parts[1].trim()).ok_or(".comm/.lcomm bad size")? as u64;
                let al = if parts.len() >= 3 {
                    parse_num(parts[2].trim()).unwrap_or(1) as u64
                } else {
                    1
                };
                self.section(".bss", None, None);
                self.pad_to(al);
                let o = self.off();
                self.secs[self.cur].data.resize((o + size) as usize, 0);
                self.labels.insert(nm.clone(), (self.cur, o));
                if name == "comm" {
                    self.globals.insert(nm);
                }
                Ok(())
            }
            "file" => {
                let mut parts = rest.splitn(2, char::is_whitespace);
                if let (Some(id_s), Some(name_s)) = (parts.next(), parts.next()) {
                    if let Ok(id) = id_s.trim().parse::<u32>() {
                        let fname = name_s.trim().trim_matches('"').to_string();
                        self.dwarf_files.push((id, fname));
                    }
                }
                Ok(())
            }
            "loc" => {
                let nums: Vec<u32> = rest.split_whitespace()
                    .filter_map(|t| t.parse::<u32>().ok())
                    .collect();
                if nums.len() >= 2 {
                    let col = nums.get(2).copied().unwrap_or(0);
                    self.dwarf_locs.push((self.cur, self.off(), nums[0], nums[1], col));
                }
                Ok(())
            }
            "cfi_startproc" => {
                self.cfi_open = Some((self.cur, self.off()));
                Ok(())
            }
            "cfi_endproc" => {
                if let Some((sec, start)) = self.cfi_open.take() {
                    self.cfi_ranges.push((sec, start, self.off()));
                }
                Ok(())
            }
            "intel_syntax" | "syntax" | "arch" | "fpu" | "code" | "thumb" | "arm" | "thumb_func"
            | "eabi_attribute" | "ident" | "cfi_sections" => Ok(()),
            s if s.starts_with("cfi_") => Ok(()),
            _ => Err(format!("unsupported directive .{}", name)),
        }
    }

    fn instruction(&mut self, mn: &str, ops: &[String], line: &str) -> Result<(), String> {
        match self.target {
            #[cfg(feature = "riscv64")]
            Target::RiscV64 => riscv::encode(self, mn, ops, line),
            #[cfg(feature = "loongarch64")]
            Target::LoongArch64 => loongarch64::encode(self, mn, ops, line),
            #[cfg(feature = "ppc64le")]
            Target::Ppc64 => ppc64::encode(self, mn, ops, line),
            #[cfg(feature = "aarch64")]
            Target::Aarch64 => aarch64::encode(self, mn, ops, line),
            #[cfg(any(feature = "x86_64", feature = "i386"))]
            Target::X86_64 | Target::X86 => x86::encode(self, mn, ops, line),
            #[cfg(feature = "arm")]
            Target::Arm => arm::encode(self, mn, ops, line),
            #[allow(unreachable_patterns)]
            _ => Err(format!("internal assembler for target '{}' is not enabled in this build", self.target.name())),
        }
    }
}

fn encode_f80(v: f64) -> [u8; 10] {
    // f64 -> 80-bit extended (explicit integer bit), as stored by .tfloat
    // (10 bytes; the backend pads slots to 16 with .zero 6).
    let mut out = [0u8; 10];
    if v == 0.0 {
        return out;
    }
    let bits = v.to_bits();
    let sign = ((bits >> 63) & 1) as u16;
    let bexp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mut exp, mut mant): (u16, u64);
    if bexp == 0x7ff {
        // inf / nan
        exp = 0x7fff;
        mant = if frac == 0 { 0x8000_0000_0000_0000 } else { 0xc000_0000_0000_0000 | (frac << 11) };
    } else if bexp == 0 {
        // subnormal f64: normalize
        let mut f = frac;
        let mut e = -1022i32;
        while f & (1u64 << 52) == 0 {
            f <<= 1;
            e -= 1;
        }
        exp = (e + 16383) as u16;
        mant = f << 11;
    } else {
        exp = (bexp - 1023 + 16383) as u16;
        mant = ((1u64 << 63) | (frac << 11)) as u64;
    }
    let _ = &mut exp;
    let _ = &mut mant;
    out[0..8].copy_from_slice(&mant.to_le_bytes());
    let se = (sign << 15) | (exp & 0x7fff);
    out[8..10].copy_from_slice(&se.to_le_bytes());
    out
}

pub fn parse_gas_string(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    let inner = if s.starts_with('"') && s.len() >= 2 {
        // find closing quote handling escapes by scanning
        let mut end = s.len();
        let b = s.as_bytes();
        let mut i = 1;
        while i < b.len() {
            if b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == b'"' {
                end = i;
                break;
            }
            i += 1;
        }
        &s[1..end]
    } else {
        return Err(format!("bad string {}", s));
    };
    let b = inner.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= b.len() {
            break;
        }
        let c = b[i] as char;
        i += 1;
        match c {
            'n' => out.push(b'\n'),
            't' => out.push(b'\t'),
            'r' => out.push(b'\r'),
            'a' => out.push(7),
            'b' => out.push(8),
            'f' => out.push(12),
            'v' => out.push(11),
            'e' => out.push(27),
            '\\' => out.push(b'\\'),
            '"' => out.push(b'"'),
            '\'' => out.push(b'\''),
            '0'..='7' => {
                let mut v = (c as u8 - b'0') as u32;
                for _ in 0..2 {
                    if i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                        v = v * 8 + (b[i] - b'0') as u32;
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(v as u8);
            }
            'x' => {
                let mut v: u32 = 0;
                let mut any = false;
                while i < b.len() && (b[i] as char).is_ascii_hexdigit() {
                    v = v.wrapping_mul(16)
                        + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                    any = true;
                }
                if !any {
                    return Err("bad \\x escape".into());
                }
                out.push(v as u8);
            }
            other => {
                out.push(other as u8);
            }
        }
    }
    Ok(out)
}

fn is_label_start(s: &str) -> Option<(String, &str)> {
    let b = s.as_bytes();
    if b.is_empty() || !(b[0].is_ascii_alphabetic() || b[0] == b'_' || b[0] == b'.' || b[0] == b'$' || b[0].is_ascii_digit()) {
        return None;
    }
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.' || b[i] == b'$') {
        i += 1;
    }
    if i < b.len() && b[i] == b':' {
        // avoid matching `a:` in e.g. `movw r0, #:lower16:x` - label must be at line start, already true
        Some((s[..i].to_string(), s[i + 1..].trim()))
    } else {
        None
    }
}

fn strip_asm_comments(raw: &str, in_block: &mut bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut in_str = false;
    while i < bytes.len() {
        if *in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block = false;
                i += 2;
                out.push(' ');
            } else {
                i += 1;
            }
            continue;
        }
        let c = bytes[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && c == b'/' && bytes[i + 1] == b'*' {
            *in_block = true;
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && c == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if c == b'#' {
            let at_start = out.trim().is_empty();
            let after_ws_comment = (i == 0 || bytes[i - 1].is_ascii_whitespace())
                && (i + 1 >= bytes.len() || bytes[i + 1].is_ascii_whitespace() || bytes[i + 1] == b'!');
            if at_start || after_ws_comment {
                break;
            }
        }
        out.push(c as char);
        i += 1;
    }
    out
}

pub struct DirectChunk {
    pub data: Vec<u8>,
    pub labels: Vec<(String, u64)>,
    pub globals: Vec<String>,
    pub sym_types: Vec<(String, u8)>,
    pub sym_sizes: Vec<(String, u64)>,
    pub fixups: Vec<DirectFix>,
}

#[derive(Clone)]
pub struct DirectFix {
    pub off: u64,
    pub field_off: u64,
    pub kind: Kind,
    pub sym: String,
    pub add: i64,
}

impl Asm {
    /// Append a pre-encoded machine code chunk directly into the current section
    /// without formatting or parsing any assembly text.
    pub fn emit_chunk(&mut self, chunk: &DirectChunk) {
        let base = self.off();
        let sec = self.cur;
        self.secs[sec].data.extend_from_slice(&chunk.data);
        for (name, off) in &chunk.labels {
            self.labels.insert(name.clone(), (sec, base + *off));
        }
        for name in &chunk.globals {
            self.globals.insert(name.clone());
        }
        for (name, typ) in &chunk.sym_types {
            self.sym_types.insert(name.clone(), *typ);
        }
        for (name, sz) in &chunk.sym_sizes {
            self.sym_sizes.insert(name.clone(), *sz);
        }
        for fx in &chunk.fixups {
            self.fixups.push(Fix {
                sec,
                off: base + fx.off,
                field_off: base + fx.field_off,
                bits: 0,
                blen: 0,
                kind: fx.kind,
                sym: fx.sym.clone(),
                add: fx.add,
                aux: 0,
            });
        }
    }

    pub fn define_label(&mut self, name: impl Into<String>) {
        self.labels.insert(name.into(), (self.cur, self.off()));
    }

    pub fn feed_line(&mut self, raw: &str, in_block_comment: &mut bool) -> Result<(), String> {
        let owned;
        let trimmed = if !*in_block_comment
            && !raw.contains('/')
            && !raw.contains('#')
            && !raw.contains(';')
            && !raw.contains('"')
        {
            raw.trim()
        } else {
            owned = strip_asm_comments(raw, in_block_comment);
            owned.trim()
        };
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut line = trimmed;
        // labels (possibly several, possibly followed by an instruction)
        while let Some((lab, rest)) = is_label_start(line) {
            if lab.starts_with('.')
                && !lab.starts_with(".L")
                && lab.len() > 1
                && !lab[1..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')
            {
                break;
            }
            if !lab.is_empty() && lab.chars().all(|c| c.is_ascii_digit()) {
                let n: u32 = lab.parse().unwrap_or(0);
                self.num_labels.push((n, self.cur, self.off()));
            } else {
                self.labels.insert(lab, (self.cur, self.off()));
            }
            line = rest;
            if line.is_empty() {
                return Ok(());
            }
        }
        if let Some(d) = line.strip_prefix('.') {
            let (name, rest) = match d.find(|c: char| c.is_whitespace()) {
                Some(p) => (&d[..p], d[p..].trim()),
                None => (d, ""),
            };
            return self.directive(name, rest);
        }
        let (mn, ops_str) = match line.find(|c: char| c.is_whitespace()) {
            Some(p) => (&line[..p], line[p..].trim()),
            None => (line, ""),
        };
        let ops = split_ops(ops_str);
        self.instruction(mn, &ops, line)
            .map_err(|e| format!("{}: {}", line, e))
    }

    pub fn finish(&mut self) -> Result<Vec<u8>, String> {
        finish(self)
    }
}

pub fn assemble(target: Target, text: &str) -> Result<Vec<u8>, String> {
    let mut a = Asm::new(target);
    let mut in_block_comment = false;
    for (ln, raw) in text.lines().enumerate() {
        a.feed_line(raw, &mut in_block_comment)
            .map_err(|e| format!("line {}: {}", ln + 1, e))?;
    }
    finish(&mut a)
}

fn rela_target(t: Target) -> bool {
    matches!(t, Target::X86_64 | Target::Aarch64 | Target::RiscV64 | Target::LoongArch64 | Target::Ppc64)
}

fn arch_patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    match a.target {
        #[cfg(feature = "riscv64")]
        Target::RiscV64 => riscv::patch_local(a, f, target_off),
        #[cfg(feature = "loongarch64")]
        Target::LoongArch64 => loongarch64::patch_local(a, f, target_off),
        #[cfg(feature = "ppc64le")]
        Target::Ppc64 => ppc64::patch_local(a, f, target_off),
        #[cfg(feature = "aarch64")]
        Target::Aarch64 => aarch64::patch_local(a, f, target_off),
        #[cfg(any(feature = "x86_64", feature = "i386"))]
        Target::X86_64 | Target::X86 => x86::patch_local(a, f, target_off),
        #[cfg(feature = "arm")]
        Target::Arm => arm::patch_local(a, f, target_off),
        #[allow(unreachable_patterns)]
        _ => Err(format!("internal assembler for target '{}' is not enabled in this build", a.target.name())),
    }
}
fn arch_reloc(a: &Asm, f: &Fix) -> (u32, i64) {
    match a.target {
        #[cfg(feature = "riscv64")]
        Target::RiscV64 => riscv::reloc(f),
        #[cfg(feature = "loongarch64")]
        Target::LoongArch64 => loongarch64::reloc(f),
        #[cfg(feature = "ppc64le")]
        Target::Ppc64 => ppc64::reloc(f),
        #[cfg(feature = "aarch64")]
        Target::Aarch64 => aarch64::reloc(f),
        #[cfg(feature = "x86_64")]
        Target::X86_64 => x86::reloc(f, true),
        #[cfg(feature = "i386")]
        Target::X86 => x86::reloc(f, false),
        #[cfg(feature = "arm")]
        Target::Arm => arm::reloc(f),
        #[allow(unreachable_patterns)]
        _ => (0, 0),
    }
}

fn is_numref(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && (b[b.len() - 1] == b'b' || b[b.len() - 1] == b'f')
        && s[..s.len() - 1].chars().all(|c| c.is_ascii_digit())
        && !s[..s.len() - 1].is_empty()
}

fn resolve_sym(a: &Asm, f: &Fix) -> Option<(usize, u64)> {
    let s = &f.sym;
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let last = bytes[bytes.len() - 1];
        let digits = &s[..s.len() - 1];
        if (last == b'b' || last == b'f') && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            let n: u32 = digits.parse().ok()?;
            let backward = last == b'b';
            let mut best: Option<u64> = None;
            for &(dn, dsec, doff) in &a.num_labels {
                if dn != n || dsec != f.sec {
                    continue;
                }
                match best {
                    None => best = Some(doff),
                    Some(cur) => {
                        if backward {
                            if doff <= f.off && doff > cur {
                                best = Some(doff);
                            }
                        } else if doff > f.off && doff < cur {
                            best = Some(doff);
                        }
                    }
                }
            }
            if let Some(off) = best {
                return Some((f.sec, off));
            }
            // fall back to any definition of this number in the section
            for &(dn, dsec, doff) in &a.num_labels {
                if dn == n && dsec == f.sec {
                    return Some((dsec, doff));
                }
            }
            return None;
        }
    }
    a.labels.get(s).copied()
}

fn push_sleb128(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done { break; }
    }
}

fn push_uleb128(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        out.push(if val == 0 { byte } else { byte | 0x80 });
        if val == 0 { break; }
    }
}

fn emit_dwarf_and_eh(a: &mut Asm) {
    let text_sec = a.sec_index.get(".text").copied().unwrap_or(0);
    let text_len = a.secs[text_sec].data.len() as u64;
    let is64 = !matches!(a.target, Target::Arm | Target::X86);
    let ptr_sz = if is64 { 8u8 } else { 4u8 };
    let abs_kind = if is64 { Kind::Abs64 } else { Kind::Abs32 };
    let need_base = (!a.dwarf_files.is_empty() && !a.dwarf_locs.is_empty())
        || (!a.cfi_ranges.is_empty() && a.target == Target::X86_64);
    if !need_base {
        return;
    }
    let base_sym = ".L__crusty_text_base".to_string();
    a.labels.insert(base_sym.clone(), (text_sec, 0));

    if !a.dwarf_files.is_empty() && !a.dwarf_locs.is_empty() {
        let files = a.dwarf_files.clone();
        let locs = a.dwarf_locs.clone();
        let main_name = files[0].1.clone();

        // 1) .debug_line (DWARF v4)
        let dl_sec = a.section(".debug_line", Some(0), Some(elf::SHT_PROGBITS));
        a.secs[dl_sec].align = 1;
        let mut dl = Vec::new();
        dl.extend_from_slice(&0u32.to_le_bytes()); // unit_length placeholder
        dl.extend_from_slice(&4u16.to_le_bytes()); // version = 4
        let hdr_len_off = dl.len();
        dl.extend_from_slice(&0u32.to_le_bytes()); // header_length placeholder
        let hdr_start = dl.len();
        dl.push(1); // minimum_instruction_length
        dl.push(1); // maximum_operations_per_instruction (DWARF 4)
        dl.push(1); // default_is_stmt
        dl.push((-5i8) as u8); // line_base
        dl.push(14); // line_range
        dl.push(13); // opcode_base
        dl.extend_from_slice(&[0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1]); // standard_opcode_lengths
        dl.push(0); // include_directories (empty)
        for (_, fname) in &files {
            dl.extend_from_slice(fname.as_bytes());
            dl.push(0);
            push_uleb128(&mut dl, 0); // dir index
            push_uleb128(&mut dl, 0); // mtime
            push_uleb128(&mut dl, 0); // file size
        }
        dl.push(0); // end of file_names
        let hdr_len = (dl.len() - hdr_start) as u32;
        dl[hdr_len_off..hdr_len_off + 4].copy_from_slice(&hdr_len.to_le_bytes());

        let mut cur_line: i64 = 1;
        for &(_sec, off, _fid, line, _col) in &locs {
            // DW_LNE_set_address
            dl.push(0);
            push_uleb128(&mut dl, 1 + ptr_sz as u64);
            dl.push(2);
            let addr_off = dl.len() as u64;
            dl.resize(dl.len() + ptr_sz as usize, 0);
            a.fixups.push(Fix {
                sec: dl_sec,
                off: addr_off,
                field_off: addr_off,
                bits: 0,
                blen: if is64 { 64 } else { 32 },
                kind: abs_kind,
                sym: base_sym.clone(),
                add: off as i64,
                aux: 0,
            });
            let delta = line as i64 - cur_line;
            if delta != 0 {
                dl.push(3); // DW_LNS_advance_line
                push_sleb128(&mut dl, delta);
                cur_line = line as i64;
            }
            dl.push(1); // DW_LNS_copy
        }
        // DW_LNE_end_sequence at end of .text
        dl.push(0);
        push_uleb128(&mut dl, 1 + ptr_sz as u64);
        dl.push(2);
        let end_addr_off = dl.len() as u64;
        dl.resize(dl.len() + ptr_sz as usize, 0);
        a.fixups.push(Fix {
            sec: dl_sec,
            off: end_addr_off,
            field_off: end_addr_off,
            bits: 0,
            blen: if is64 { 64 } else { 32 },
            kind: abs_kind,
            sym: base_sym.clone(),
            add: text_len as i64,
            aux: 0,
        });
        dl.extend_from_slice(&[0, 1, 1]); // DW_LNE_end_sequence
        let unit_len = (dl.len() - 4) as u32;
        dl[0..4].copy_from_slice(&unit_len.to_le_bytes());
        a.secs[dl_sec].data = dl;

        // 2) .debug_abbrev
        let da_sec = a.section(".debug_abbrev", Some(0), Some(elf::SHT_PROGBITS));
        a.secs[da_sec].align = 1;
        let mut da = Vec::new();
        push_uleb128(&mut da, 1); // abbrev code 1
        push_uleb128(&mut da, 0x11); // DW_TAG_compile_unit
        da.push(0); // DW_CHILDREN_no
        // DW_AT_name (0x03), DW_FORM_string (0x08)
        push_uleb128(&mut da, 0x03); push_uleb128(&mut da, 0x08);
        // DW_AT_stmt_list (0x10), DW_FORM_sec_offset (0x17)
        push_uleb128(&mut da, 0x10); push_uleb128(&mut da, 0x17);
        // DW_AT_low_pc (0x11), DW_FORM_addr (0x01)
        push_uleb128(&mut da, 0x11); push_uleb128(&mut da, 0x01);
        // DW_AT_high_pc (0x12), DW_FORM_data8 (0x07) or data4 (0x06)
        push_uleb128(&mut da, 0x12); push_uleb128(&mut da, if is64 { 0x07 } else { 0x06 });
        da.push(0); da.push(0); // end of attrs
        da.push(0); // end of abbrev table
        a.secs[da_sec].data = da;

        // 3) .debug_info
        let di_sec = a.section(".debug_info", Some(0), Some(elf::SHT_PROGBITS));
        a.secs[di_sec].align = 1;
        let mut di = Vec::new();
        di.extend_from_slice(&0u32.to_le_bytes()); // unit_length
        di.extend_from_slice(&4u16.to_le_bytes()); // version = 4
        di.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset = 0
        di.push(ptr_sz); // address_size
        push_uleb128(&mut di, 1); // abbrev code 1
        di.extend_from_slice(main_name.as_bytes());
        di.push(0);
        di.extend_from_slice(&0u32.to_le_bytes()); // DW_AT_stmt_list = 0
        let low_pc_off = di.len() as u64;
        di.resize(di.len() + ptr_sz as usize, 0);
        a.fixups.push(Fix {
            sec: di_sec,
            off: low_pc_off,
            field_off: low_pc_off,
            bits: 0,
            blen: if is64 { 64 } else { 32 },
            kind: abs_kind,
            sym: base_sym.clone(),
            add: 0,
            aux: 0,
        });
        if is64 {
            di.extend_from_slice(&text_len.to_le_bytes());
        } else {
            di.extend_from_slice(&(text_len as u32).to_le_bytes());
        }
        let di_len = (di.len() - 4) as u32;
        di[0..4].copy_from_slice(&di_len.to_le_bytes());
        a.secs[di_sec].data = di;
    }

    if !a.cfi_ranges.is_empty() && a.target == Target::X86_64 {
        let ranges = a.cfi_ranges.clone();
        let eh_sec = a.section(".eh_frame", Some(elf::SHF_ALLOC), Some(elf::SHT_PROGBITS));
        a.secs[eh_sec].align = 8;
        let mut eh = Vec::new();
        // CIE (24 bytes): length=20, id=0, ver=1, aug="zR\0", code=1, data=-8(0x78), ret=16, aug_len=1, enc=0x1b
        eh.extend_from_slice(&20u32.to_le_bytes());
        eh.extend_from_slice(&0u32.to_le_bytes());
        eh.push(1);
        eh.extend_from_slice(b"zR\0");
        eh.push(1);
        eh.push(0x78); // sleb128(-8)
        eh.push(16); // ret_addr reg = RIP (16)
        eh.push(1); // aug data len
        eh.push(0x1b); // DW_EH_PE_pcrel | DW_EH_PE_sdata4
        // DW_CFA_def_cfa(7, 8), DW_CFA_offset(16, 1)
        eh.extend_from_slice(&[0x0c, 7, 8, 0x80 | 16, 1]);
        while eh.len() % 8 != 0 { eh.push(0); } // DW_CFA_nop padding

        for &(_sec, start, end) in &ranges {
            let fde_start = eh.len();
            eh.extend_from_slice(&20u32.to_le_bytes()); // FDE length = 20
            let cie_ptr = (fde_start + 4) as u32;
            eh.extend_from_slice(&cie_ptr.to_le_bytes());
            let pc_off = eh.len() as u64;
            eh.extend_from_slice(&0i32.to_le_bytes()); // pc_begin (pcrel32)
            a.fixups.push(Fix {
                sec: eh_sec,
                off: pc_off,
                field_off: pc_off,
                bits: 0,
                blen: 32,
                kind: Kind::PcRel32,
                sym: base_sym.clone(),
                add: start as i64,
                aux: 0,
            });
            let range = end.saturating_sub(start) as u32;
            eh.extend_from_slice(&range.to_le_bytes());
            eh.push(0); // aug_len = 0
            while eh.len() % 8 != 0 { eh.push(0); }
        }
        a.secs[eh_sec].data = eh;
    }
}

fn finish(a: &mut Asm) -> Result<Vec<u8>, String> {
    emit_dwarf_and_eh(a);
    let rela = rela_target(a.target);
    let mut relocs: Vec<elf::Reloc> = Vec::new();
    // Global symbols referenced but never defined become undefined externs.
    let mut named_syms: Vec<elf::Symbol> = Vec::new();
    let mut named_index: HashMap<String, usize> = HashMap::new();
    let get_named = |name: &str, named_syms: &mut Vec<elf::Symbol>, named_index: &mut HashMap<String, usize>| -> usize {
        if let Some(&i) = named_index.get(name) {
            return i;
        }
        let i = named_syms.len();
        named_syms.push(elf::Symbol {
            name: name.to_string(),
            bind: elf::STB_GLOBAL,
            typ: elf::STT_NOTYPE,
            other: 0,
            sec: None,
            value: 0,
            size: 0,
        });
        named_index.insert(name.to_string(), i);
        i
    };

    let fixups = std::mem::take(&mut a.fixups);
    // Pre-scan: defined local symbols referenced by fixups get real LOCAL
    // symtab entries (section-symbol relocs misresolve for TLS GOTTPOFF).
    let mut local_syms: Vec<elf::Symbol> = Vec::new();
    let mut local_index: HashMap<String, usize> = HashMap::new();
    let mut pcrel_hi_syms: HashMap<(usize, u64), usize> = HashMap::new();
    for f in &fixups {
        if f.kind == Kind::RvPcrelLo12 {
            // Synthetic local symbol at the partner hi20 instruction, like
            // GAS's .Lpcrel_hiN (ld.bfd rejects section+addend here).
            if !pcrel_hi_syms.contains_key(&(f.sec, f.aux)) {
                let name = format!(".Lpcrel_hi{}", f.aux);
                pcrel_hi_syms.insert((f.sec, f.aux), local_syms.len());
                local_syms.push(elf::Symbol {
                    name,
                    bind: elf::STB_LOCAL,
                    typ: elf::STT_NOTYPE,
                    other: 0,
                    sec: Some(f.sec),
                    value: f.aux,
                    size: 0,
                });
            }
            continue;
        }
        if a.globals.contains(&f.sym) || is_numref(&f.sym) {
            continue;
        }
        if let Some((dsec, doff)) = resolve_sym(a, f) {
            if !local_index.contains_key(&f.sym) {
                let is_tls = a.secs[dsec].flags & elf::SHF_TLS != 0;
                let typ = *a.sym_types.get(&f.sym).unwrap_or(&0) as u8;
                let typ = if typ == 0 && is_tls { 6 } else { typ };
                local_index.insert(f.sym.clone(), local_syms.len());
                local_syms.push(elf::Symbol {
                    name: f.sym.clone(),
                    bind: elf::STB_LOCAL,
                    typ,
                    other: 0,
                    sec: Some(dsec),
                    value: doff,
                    size: *a.sym_sizes.get(&f.sym).unwrap_or(&0),
                });
            }
        }
    }
    let nlocals = local_syms.len();
    let fixups = fixups;
    for f in &fixups {
        let defined = resolve_sym(a, f);
        let is_glob = a.globals.contains(&f.sym);
        // Locally resolvable?
        if !is_glob {
            if let Some((dsec, doff)) = defined {
                if dsec == f.sec {
                    if arch_patch_local(a, f, doff)? {
                        continue;
                    }
                }
            }
        }
        let (typ, delta) = arch_reloc(a, f);
        if f.kind == Kind::RvPcrelLo12 {
            // Reloc references the synthetic local symbol at the partner
            // hi20 instruction (f.aux), not the target symbol.
            let li = pcrel_hi_syms[&(f.sec, f.aux)];
            relocs.push(elf::Reloc {
                sec: f.sec,
                offset: f.off,
                sym: elf::SymRef::Sym(li),
                typ,
                addend: delta,
            });
            continue;
        }
        let (symref, base_add) = match defined {
            Some((dsec, doff)) if !is_glob => {
                if let Some(&li) = local_index.get(&f.sym) {
                    (elf::SymRef::Sym(li), 0i64)
                } else {
                    (elf::SymRef::Section(dsec), doff as i64)
                }
            }
            _ => {
                let idx = get_named(&f.sym, &mut named_syms, &mut named_index);
                (elf::SymRef::Sym(idx + nlocals), 0i64)
            }
        };
        let total = base_add + f.add + delta;
        if !rela {
            // REL: the addend lives in the field itself.
            match f.kind {
                Kind::ArmMovw => {
                    let v = total as u64;
                    a.patch_bits(f.sec, f.field_off, 0, 12, v & 0xfff);
                    a.patch_bits(f.sec, f.field_off, 16, 4, (v >> 12) & 0xf);
                }
                Kind::ArmMovt => {
                    let v = (total as u64) >> 16;
                    a.patch_bits(f.sec, f.field_off, 0, 12, v & 0xfff);
                    a.patch_bits(f.sec, f.field_off, 16, 4, (v >> 12) & 0xf);
                }
                Kind::ArmTlsGd => {
                    // fields stay zero; linker builds the GD pair from relocs
                }
                Kind::ArmCall24 | Kind::ArmJump24 => {
                    // imm24 field holds (addend >> 2); addend includes the
                    // -8 pipeline compensation (see arm::reloc delta).
                    let v = (total >> 2) as u64;
                    a.patch_bits(f.sec, f.field_off, 0, 24, v & 0xffffff);
                    if f.aux == 1 {
                        // BLX immediate H bit
                        a.patch_bits(f.sec, f.field_off, 24, 1, ((total >> 1) & 1) as u64);
                    }
                }
                _ => {
                    let w = if f.blen == 64 { 64 } else if f.blen == 0 { 32 } else { f.blen };
                    a.patch_bits(f.sec, f.field_off, f.bits, w, total as u64);
                }
            }
        }
        relocs.push(elf::Reloc {
            sec: f.sec,
            offset: f.off,
            sym: symref,
            typ,
            addend: total,
        });
    }

    // Resolve `.set` / `.equ` symbol aliases before building symtab.
    for (alias, target) in &a.aliases {
        if let Some(&loc) = a.labels.get(target) {
            a.labels.insert(alias.clone(), loc);
            if !a.sym_types.contains_key(alias) {
                if let Some(&t) = a.sym_types.get(target) {
                    a.sym_types.insert(alias.clone(), t);
                }
            }
            if !a.sym_sizes.contains_key(alias) {
                if let Some(&sz) = a.sym_sizes.get(target) {
                    a.sym_sizes.insert(alias.clone(), sz);
                }
            }
        }
    }

    // Defined globals become symbols; undefined ones referenced by fixups
    // were added above (in first-reference order, matching SymRef indices).
    let mut syms: Vec<elf::Symbol> = Vec::new();
    for entry in local_syms.iter() {
        syms.push(entry.clone());
    }
    for entry in named_syms.iter() {
        syms.push(entry.clone());
    }
    for (name, &i0) in &named_index.clone() {
        let i = i0 + nlocals;
        syms[i].typ = *a.sym_types.get(name).unwrap_or(&elf::STT_NOTYPE);
        syms[i].other = if a.hidden.contains(name) { 2 } else { 0 };
        if a.weaks.contains(name) {
            syms[i].bind = elf::STB_WEAK;
        }
        if let Some(&(sec, off)) = a.labels.get(name) {
            if a.globals.contains(name) {
                syms[i].sec = Some(sec);
                syms[i].value = off;
                syms[i].size = *a.sym_sizes.get(name).unwrap_or(&0);
                if syms[i].typ == elf::STT_NOTYPE && a.secs[sec].flags & elf::SHF_TLS != 0 {
                    syms[i].typ = 6; // STT_TLS (inferred like GAS)
                }
            }
        }
    }
    // Defined-but-unreferenced globals also emitted (appended; unreferenced).
    let mut extra: Vec<&String> = a.globals.iter().filter(|g| !named_index.contains_key(*g)).collect();
    extra.sort();
    for g in extra {
        if let Some(&(sec, off)) = a.labels.get(g) {
            let mut typ = *a.sym_types.get(g).unwrap_or(&elf::STT_NOTYPE);
            if typ == elf::STT_NOTYPE && a.secs[sec].flags & elf::SHF_TLS != 0 {
                typ = 6; // STT_TLS (inferred like GAS)
            }
            syms.push(elf::Symbol {
                name: g.clone(),
                bind: if a.weaks.contains(g) { elf::STB_WEAK } else { elf::STB_GLOBAL },
                typ,
                other: if a.hidden.contains(g) { 2 } else { 0 },
                sec: Some(sec),
                value: off,
                size: *a.sym_sizes.get(g).unwrap_or(&0),
            });
        }
    }

    let secs: Vec<elf::Section> = a
        .secs
        .iter()
        .map(|s| elf::Section {
            name: s.name.clone(),
            typ: s.typ,
            flags: s.flags,
            data: s.data.clone(),
            align: s.align,
            entsize: 0,
        })
        .collect();

    let (is64, machine, flags) = match a.target {
        Target::X86_64 => (true, elf::EM_X86_64, 0),
        Target::Aarch64 => (true, elf::EM_AARCH64, 0),
        Target::RiscV64 => (true, elf::EM_RISCV, 0x5), // EF_RISCV_RVC | double-float ABI
        Target::LoongArch64 => (true, elf::EM_LOONGARCH, 0x43), // DOUBLE-FLOAT | OBJ-v1
        Target::Ppc64 => (true, elf::EM_PPC64, 2), // ELFv2 ABI
        Target::Arm => (false, elf::EM_ARM, 0x0500_0000),
        Target::X86 => (false, elf::EM_386, 0),
    };
    Ok(elf::write(is64, machine, flags, &secs, &syms, &relocs, rela))
}
