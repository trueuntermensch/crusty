// src/link.rs - built-in static linker for freestanding executables.
// Links ELF relocatable objects (pulling members from .a archives as
// needed) into a static ET_EXEC. Dynamic linking, shared libraries and
// GD-model TLS are out of scope: unsupported inputs are an error and
// the driver falls back to the external linker.

use crate::backend::Target;
use std::collections::HashMap;
use std::fs;

pub(crate) const SHT_SYMTAB: u32 = 2;
pub(crate) const SHT_RELA: u32 = 4;
pub(crate) const SHT_NOBITS: u32 = 8;
pub(crate) const SHT_REL: u32 = 9;

pub(crate) const SHF_WRITE: u64 = 0x1;
pub(crate) const SHF_ALLOC: u64 = 0x2;
pub(crate) const SHF_EXEC: u64 = 0x4;
pub(crate) const SHF_TLS: u64 = 0x400;

pub(crate) const STB_LOCAL: u8 = 0;
pub(crate) const STB_GLOBAL: u8 = 1;
pub(crate) const STB_WEAK: u8 = 2;

pub(crate) const SHN_UNDEF: u16 = 0;
pub(crate) const SHN_ABS: u16 = 0xfff1;
pub(crate) const SHN_COMMON: u16 = 0xfff2;

#[derive(Clone)]
pub(crate) struct OSec {
    pub(crate) name: String,
    pub(crate) typ: u32,
    pub(crate) flags: u64,
    pub(crate) data: Vec<u8>,
    pub(crate) size: u64,
    pub(crate) align: u64,
    pub(crate) off: u64,
    pub(crate) link: u32,
    pub(crate) info: u32,
}

#[derive(Clone)]
pub(crate) struct OSym {
    pub(crate) name: String,
    pub(crate) bind: u8,
    pub(crate) shndx: u16,
    pub(crate) value: u64,
    pub(crate) size: u64,
}

#[derive(Clone)]
pub(crate) struct RReloc {
    pub(crate) sec: usize,
    pub(crate) offset: u64,
    pub(crate) sym: usize,
    pub(crate) typ: u32,
    pub(crate) addend: i64,
    pub(crate) rela: bool,
}

pub(crate) struct Obj {
    pub(crate) is64: bool,
    pub(crate) machine: u16,
    pub(crate) secs: Vec<OSec>,
    pub(crate) syms: Vec<OSym>,
    pub(crate) relocs: Vec<RReloc>,
}

pub(crate) fn rd16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .unwrap_or(0)
}
pub(crate) fn rd32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .unwrap_or(0)
}
pub(crate) fn rd64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map(|s| {
            let mut a = [0u8; 8];
            a.copy_from_slice(s);
            u64::from_le_bytes(a)
        })
        .unwrap_or(0)
}

pub fn collect_undef_syms(data: &[u8]) -> Vec<String> {
    match parse_object(data) {
        Ok(obj) => obj
            .syms
            .into_iter()
            .filter(|s| s.shndx == 0 && !s.name.is_empty())
            .map(|s| s.name)
            .collect(),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn parse_object(data: &[u8]) -> Result<Obj, String> {
    if data.len() < 52 || &data[0..4] != b"\x7fELF" {
        return Err("not an ELF object".into());
    }
    let is64 = data[4] == 2;
    if data[5] != 1 {
        return Err("only little-endian objects supported".into());
    }
    let ehsize = if is64 { 64 } else { 52 };
    let shentsize = if is64 { 64 } else { 40 };
    if data.len() < ehsize {
        return Err("truncated ELF header".into());
    }
    let shoff = if is64 {
        rd64(data, 40) as usize
    } else {
        rd32(data, 32) as usize
    };
    let (mut shnum, mut shstrndx) = if is64 {
        (rd16(data, 60) as usize, rd16(data, 62) as usize)
    } else {
        (rd16(data, 48) as usize, rd16(data, 50) as usize)
    };
    if shoff == 0 {
        return Err("object has no section headers".into());
    }
    if shnum == 0 && shoff + shentsize <= data.len() {
        shnum = if is64 {
            rd64(data, shoff + 32) as usize
        } else {
            rd32(data, shoff + 20) as usize
        };
    }
    if shstrndx == 0xffff && shoff + shentsize <= data.len() {
        shstrndx = if is64 {
            rd32(data, shoff + 40) as usize
        } else {
            rd32(data, shoff + 24) as usize
        };
    }
    if shnum == 0 {
        return Err("object has no section headers".into());
    }
    let get_str = |tab_off: usize, tab_size: usize, off: u32| -> String {
        let s = tab_off + off as usize;
        let e = (tab_off + tab_size).min(data.len());
        if s >= e {
            return String::new();
        }
        let slice = &data[s..e];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf8_lossy(&slice[..end]).to_string()
    };
    let mut secs: Vec<OSec> = Vec::new();
    for i in 0..shnum {
        let o = shoff + i * shentsize;
        if o + shentsize > data.len() {
            return Err("truncated section headers".into());
        }
        let (name_off, typ, flags, offset, size, link, info, align) = if is64 {
            (
                rd32(data, o),
                rd32(data, o + 4),
                rd64(data, o + 8),
                rd64(data, o + 24),
                rd64(data, o + 32),
                rd32(data, o + 40),
                rd32(data, o + 44),
                rd64(data, o + 48),
            )
        } else {
            (
                rd32(data, o),
                rd32(data, o + 4),
                rd32(data, o + 8) as u64,
                rd32(data, o + 16) as u64,
                rd32(data, o + 20) as u64,
                rd32(data, o + 24),
                rd32(data, o + 28),
                rd32(data, o + 32) as u64,
            )
        };
        secs.push(OSec {
            name: String::new(),
            typ,
            flags,
            data: Vec::new(),
            size,
            align,
            off: offset,
            link,
            info,
        });
        let _ = name_off;
    }
    // names via shstrtab
    if shstrndx < secs.len() {
        let (so, ss) = (secs[shstrndx].off as usize, secs[shstrndx].size as usize);
        for i in 0..shnum {
            let o = shoff + i * shentsize;
            let no = rd32(data, o);
            secs[i].name = get_str(so, ss, no);
        }
        for s in secs.iter_mut() {
            if s.typ != SHT_NOBITS {
                let o = s.off as usize;
                let e = (o + s.size as usize).min(data.len());
                if o <= data.len() {
                    s.data = data[o..e].to_vec();
                }
            }
        }
    }
    // symbols (with optional SHT_SYMTAB_SHNDX for SHN_XINDEX)
    let shndx_tab: Option<&OSec> = secs.iter().find(|s| s.typ == 18);
    let mut syms: Vec<OSym> = Vec::new();
    for s in secs.iter() {
        if s.typ != SHT_SYMTAB {
            continue;
        }
        let strsec = &secs[s.link as usize];
        let (soff, ssize) = (strsec.off as usize, strsec.size as usize);
        let esz = if is64 { 24 } else { 16 };
        let count = (s.size as usize) / esz;
        for i in 0..count {
            let o = s.off as usize + i * esz;
            if o + esz > data.len() {
                break;
            }
            let mut sym = if is64 {
                OSym {
                    name: get_str(soff, ssize, rd32(data, o)),
                    bind: data[o + 4] >> 4,
                    shndx: rd16(data, o + 6),
                    value: rd64(data, o + 8),
                    size: rd64(data, o + 16),
                }
            } else {
                OSym {
                    name: get_str(soff, ssize, rd32(data, o)),
                    bind: data[o + 12] >> 4,
                    shndx: rd16(data, o + 14),
                    value: rd32(data, o + 4) as u64,
                    size: rd32(data, o + 8) as u64,
                }
            };
            if sym.shndx == 0xffff {
                if let Some(xt) = shndx_tab {
                    let xo = i * 4;
                    if xo + 4 <= xt.data.len() {
                        let real = u32::from_le_bytes([
                            xt.data[xo],
                            xt.data[xo + 1],
                            xt.data[xo + 2],
                            xt.data[xo + 3],
                        ]);
                        if real <= u16::MAX as u32 {
                            sym.shndx = real as u16;
                        }
                    }
                }
            }
            syms.push(sym);
        }
        break;
    }
    // relocations
    let mut relocs: Vec<RReloc> = Vec::new();
    for s in secs.iter() {
        if s.typ != SHT_REL && s.typ != SHT_RELA {
            continue;
        }
        let rela = s.typ == SHT_RELA;
        let esz = if is64 {
            if rela {
                24
            } else {
                16
            }
        } else if rela {
            12
        } else {
            8
        };
        let count = (s.size as usize) / esz;
        let target = s.info as usize;
        for i in 0..count {
            let o = s.off as usize + i * esz;
            if o + esz > data.len() {
                break;
            }
            let (off, sym, typ, add) = if is64 {
                let info = rd64(data, o + 8);
                (
                    rd64(data, o),
                    (info >> 32) as usize,
                    info as u32,
                    if rela { rd64(data, o + 16) as i64 } else { 0 },
                )
            } else {
                let info = rd32(data, o + 4);
                (
                    rd32(data, o) as u64,
                    (info >> 8) as usize,
                    info & 0xff,
                    if rela {
                        rd32(data, o + 8) as i32 as i64
                    } else {
                        0
                    },
                )
            };
            relocs.push(RReloc {
                sec: target,
                offset: off,
                sym,
                typ,
                addend: add,
                rela,
            });
        }
    }
    Ok(Obj {
        is64,
        machine: rd16(data, 18),
        secs,
        syms,
        relocs,
    })
}

// ---------------- archives ----------------

pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) data: Vec<u8>,
}

pub(crate) fn parse_archive(data: &[u8]) -> Result<Vec<Member>, String> {
    if data.len() < 8 || &data[0..8] != b"!<arch>\n" {
        return Err("bad archive".into());
    }
    let mut members = Vec::new();
    let mut longnames: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    while pos + 60 <= data.len() {
        let hdr = &data[pos..pos + 60];
        if &hdr[58..60] != b"`\n" {
            break;
        }
        let name_raw = String::from_utf8_lossy(&hdr[0..16]).trim().to_string();
        let size: usize = String::from_utf8_lossy(&hdr[48..58])
            .trim()
            .parse()
            .unwrap_or(0);
        let body_off = pos + 60;
        let body_end = (body_off + size).min(data.len());
        if name_raw == "//" {
            longnames = data[body_off..body_end].to_vec();
        } else if name_raw == "/" || name_raw == "/SYM64/" {
            // symbol index: contents handled by scanning members instead
        } else {
            let name = if let Some(off) = name_raw.strip_prefix('/') {
                let o: usize = off.parse().unwrap_or(0);
                let s = &longnames[o.min(longnames.len())..];
                let e = s.iter().position(|&c| c == b'/').unwrap_or(s.len());
                String::from_utf8_lossy(&s[..e]).trim().to_string()
            } else {
                name_raw.trim_end_matches('/').to_string()
            };
            members.push(Member {
                name,
                data: data[body_off..body_end].to_vec(),
            });
        }
        pos = body_off + size + (size & 1);
    }
    Ok(members)
}

fn defined_globals(obj: &Obj) -> Vec<String> {
    let mut out = Vec::new();
    for s in &obj.syms {
        if s.bind != STB_LOCAL && s.shndx != SHN_UNDEF && s.shndx != SHN_COMMON {
            out.push(s.name.clone());
        }
    }
    out
}

fn is_archive_file(path: &str) -> bool {
    path.ends_with(".a")
}

/// Does any listed plain object define a global `_start`? (cheap pre-scan)
pub fn defines_entry(objects: &[String]) -> bool {
    for p in objects {
        if is_archive_file(p) || p.ends_with(".so") {
            continue;
        }
        if let Ok(data) = fs::read(p) {
            if let Ok(obj) = parse_object(&data) {
                for s in &obj.syms {
                    if s.name == "_start"
                        && s.bind == STB_GLOBAL
                        && s.shndx != SHN_UNDEF
                        && s.shndx != SHN_COMMON
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

// ---------------- linking ----------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cat {
    Text,
    Rodata,
    Note,
    TlsData,
    TlsBss,
    PreinitArray,
    InitArray,
    FiniArray,
    Data,
    Bss,
}

fn classify(sec: &OSec) -> Option<Cat> {
    if sec.flags & SHF_ALLOC == 0 {
        return None;
    }
    if sec.flags & SHF_TLS != 0 {
        return Some(if sec.typ == SHT_NOBITS {
            Cat::TlsBss
        } else {
            Cat::TlsData
        });
    }
    if sec.typ == 16 || sec.name == ".preinit_array" || sec.name.starts_with(".preinit_array.") {
        return Some(Cat::PreinitArray);
    }
    if sec.typ == 14 || sec.name == ".init_array" || sec.name.starts_with(".init_array.") {
        return Some(Cat::InitArray);
    }
    if sec.typ == 15 || sec.name == ".fini_array" || sec.name.starts_with(".fini_array.") {
        return Some(Cat::FiniArray);
    }
    if sec.typ == 7 || sec.name.starts_with(".note.") {
        return Some(Cat::Note);
    }
    if sec.flags & SHF_EXEC != 0 {
        return Some(Cat::Text);
    }
    if sec.flags & SHF_WRITE != 0 {
        return Some(if sec.typ == SHT_NOBITS {
            Cat::Bss
        } else {
            Cat::Data
        });
    }
    Some(Cat::Rodata)
}

struct OutSec {
    name: String,
    typ: u32,
    flags: u64,
    align: u64,
    // per-category concatenated contents (nobits: zeros not written to file)
    data: Vec<u8>,
    size: u64,
    vaddr: u64,
    file_off: u64,
}

struct Resolver<'x> {
    objs: &'x [Obj],
    // (obj, sec) -> output section index
    sec_map: HashMap<(usize, usize), usize>,
    out_secs: Vec<OutSec>,
    // global name -> (obj, sym idx) of definition
    defs: HashMap<String, (usize, usize)>,
    common_addr: HashMap<String, u64>,
    tls_total: u64,
    tls_base: u64, // vaddr of TLS block start
    target: Target,
    got_slots: HashMap<GotKey, u64>, // key -> slot index
    got_vaddr: u64,
    got_count: u64,
}

#[derive(Hash, PartialEq, Eq, Clone)]
enum GotKey {
    // resolved definition identity: (obj, secidx, value) or name
    Def(usize, usize, u64),
    Name(String),
    TlsDef(usize, usize, u64),
    TlsName(String),
}

impl<'x> Resolver<'x> {
    fn sec_addr(&self, obj: usize, sec: usize) -> u64 {
        let oi = self.sec_map[&(obj, sec)];
        self.out_secs[oi].vaddr + self.in_sec_off(obj, sec)
    }
    fn in_sec_off(&self, _obj: usize, _sec: usize) -> u64 {
        0 // refined below via out_sec_base_off
    }
    fn sym_value(&self, obj: usize, symidx: usize) -> Result<i64, String> {
        let s = &self.objs[obj].syms[symidx];
        self.sym_value_named(obj, s)
    }
    fn sym_value_named(&self, obj: usize, s: &OSym) -> Result<i64, String> {
        if s.shndx == SHN_UNDEF {
            // undefined: resolve by name
            if let Some(&(dobj, dsym)) = self.defs.get(&s.name) {
                let ds = &self.objs[dobj].syms[dsym];
                return self.defined_value(dobj, ds);
            }
            if let Some(&addr) = self.common_addr.get(&s.name) {
                return Ok(addr as i64);
            }
            if let Some(a) = self.linker_synth_sym(&s.name) {
                return Ok(a as i64);
            }
            if s.bind == STB_WEAK {
                return Ok(0);
            }
            return Err(format!("undefined symbol: {}", s.name));
        }
        if s.shndx == SHN_COMMON {
            if let Some(&addr) = self.common_addr.get(&s.name) {
                return Ok(addr as i64);
            }
            return Err(format!("common symbol not allocated: {}", s.name));
        }
        if s.shndx == SHN_ABS {
            return Ok(s.value as i64);
        }
        self.defined_value(obj, s)
    }
    fn defined_value(&self, obj: usize, s: &OSym) -> Result<i64, String> {
        let sec = s.shndx as usize;
        Ok((self.sec_addr(obj, sec) + s.value) as i64)
    }

    fn linker_synth_sym(&self, name: &str) -> Option<u64> {
        let cat = match name {
            "__preinit_array_start" | "__preinit_array_end" => Cat::PreinitArray,
            "__init_array_start" | "__init_array_end" => Cat::InitArray,
            "__fini_array_start" | "__fini_array_end" => Cat::FiniArray,
            _ => return None,
        };
        let is_end = name.ends_with("_end");
        let mut lo = u64::MAX;
        let mut hi = 0u64;
        for os in &self.out_secs {
            if classify_out(os) == Some(cat) {
                lo = lo.min(os.vaddr);
                hi = hi.max(os.vaddr + os.size);
            }
        }
        if lo == u64::MAX {
            Some(0)
        } else if is_end {
            Some(hi)
        } else {
            Some(lo)
        }
    }
    fn tls_offset(&self, obj: usize, s: &OSym) -> Result<i64, String> {
        // offset within TLS block (variant-independent start-relative)
        if s.shndx == SHN_UNDEF {
            if let Some(&(dobj, dsym)) = self.defs.get(&s.name) {
                let ds = &self.objs[dobj].syms[dsym];
                return self.tls_offset(dobj, ds);
            }
            if s.bind == STB_WEAK {
                return Ok(0);
            }
            return Err(format!("undefined TLS symbol: {}", s.name));
        }
        if s.shndx == SHN_COMMON || s.shndx == SHN_ABS {
            return Err("TLS common/abs unsupported".into());
        }
        let sec = s.shndx as usize;
        let osec = &self.objs[obj].secs[sec];
        if osec.flags & SHF_TLS == 0 {
            return Err(format!("symbol {} is not TLS", s.name));
        }
        // TLS block start-relative offset: out_vaddr(sec) already includes
        // in-section base offsets because sections are concatenated in order.
        Ok((self.sec_addr(obj, sec) + s.value - self.tls_base) as i64)
    }
    fn tp_offset(&self, obj: usize, s: &OSym) -> Result<i64, String> {
        let off = self.tls_offset(obj, s)?;
        Ok(match self.target {
            // variant I (TP = end of TLS block): x86-64, i386, arm
            Target::X86_64 | Target::X86 | Target::Arm => off - self.tls_total as i64,
            // variant I with TP at block start: aarch64, riscv
            _ => off,
        })
    }
    fn got_slot(&mut self, obj: usize, s: &OSym, tls: bool) -> Result<u64, String> {
        let key = got_key(self, obj, s, tls);
        if let Some(&i) = self.got_slots.get(&key) {
            return Ok(self.got_vaddr + i * self.slot_size());
        }
        Err("internal: GOT slot not allocated".into())
    }
    fn slot_size(&self) -> u64 {
        if self.objs[0].is64 {
            8
        } else {
            4
        }
    }
}

fn got_key(r: &Resolver, obj: usize, s: &OSym, tls: bool) -> GotKey {
    // resolve to definition identity when possible
    let (dobj, ds) = if s.shndx == SHN_UNDEF {
        match r.defs.get(&s.name) {
            Some(&(o, i)) => (o, &r.objs[o].syms[i]),
            None => {
                return if tls {
                    GotKey::TlsName(s.name.clone())
                } else {
                    GotKey::Name(s.name.clone())
                }
            }
        }
    } else {
        (obj, s)
    };
    if ds.shndx == SHN_COMMON || ds.shndx >= 0xff00 {
        return if tls {
            GotKey::TlsName(s.name.clone())
        } else {
            GotKey::Name(s.name.clone())
        };
    }
    if tls {
        GotKey::TlsDef(dobj, ds.shndx as usize, ds.value)
    } else {
        GotKey::Def(dobj, ds.shndx as usize, ds.value)
    }
}

pub(crate) fn align_up(v: u64, a: u64) -> u64 {
    if a <= 1 {
        v
    } else {
        (v + a - 1) & !(a - 1)
    }
}

pub fn link(objects: &[String], target: Target) -> Result<Vec<u8>, String> {
    link_gc(objects, target, false)
}

pub fn link_gc(objects: &[String], target: Target, gc_sections: bool) -> Result<Vec<u8>, String> {
    // ---- load objects, pulling archive members on demand ----
    let mut objs: Vec<Obj> = Vec::new();
    let mut archives: Vec<(Vec<Member>, HashMap<String, usize>, Vec<bool>)> = Vec::new();
    let mut undefined: HashMap<String, bool> = HashMap::new(); // name -> weak?
    let mut archive_order: Vec<usize> = Vec::new(); // indices into archives (in command order)
    let load_obj = |obj: Obj, objs: &mut Vec<Obj>, undefined: &mut HashMap<String, bool>| {
        for s in &obj.syms {
            if s.bind != STB_LOCAL && s.shndx != SHN_UNDEF {
                undefined.remove(&s.name);
            }
        }
        for s in &obj.syms {
            if s.bind != STB_LOCAL && s.shndx == SHN_UNDEF && !s.name.is_empty() {
                undefined
                    .entry(s.name.clone())
                    .or_insert(s.bind == STB_WEAK);
            }
        }
        objs.push(obj);
    };
    for p in objects {
        let data = fs::read(p).map_err(|e| format!("{}: {}", p, e))?;
        if is_archive_file(p) {
            let members = parse_archive(&data)?;
            let mut index: HashMap<String, usize> = HashMap::new();
            let mut parsed: Vec<Option<Obj>> = Vec::new();
            for (i, m) in members.iter().enumerate() {
                match parse_object(&m.data) {
                    Ok(o) => {
                        for g in defined_globals(&o) {
                            index.entry(g).or_insert(i);
                        }
                        parsed.push(Some(o));
                    }
                    Err(_) => parsed.push(None),
                }
            }
            let ai = archives.len();
            archives.push((
                members
                    .into_iter()
                    .map(|m| Member {
                        name: m.name,
                        data: m.data,
                    })
                    .collect(),
                index,
                vec![false; 0],
            ));
            // placeholder for taken flags, resized below
            archives[ai].2 = vec![false; archives[ai].0.len()];
            let _ = &mut parsed;
            archive_order.push(ai);
            let _ = parsed;
        } else if p.ends_with(".so") {
            return Err("shared libraries require the external linker".into());
        } else {
            let obj = parse_object(&data)?;
            load_obj(obj, &mut objs, &mut undefined);
        }
        // pull archive members for current undefineds (repeat until stable)
        loop {
            let mut pulled_any = false;
            for &ai in &archive_order.clone() {
                let names: Vec<String> = undefined
                    .iter()
                    .filter(|(_, &weak)| !weak)
                    .map(|(n, _)| n.clone())
                    .collect();
                for name in names {
                    let taken_idx = archives[ai].1.get(&name).copied();
                    if let Some(mi) = taken_idx {
                        if archives[ai].2[mi] {
                            continue;
                        }
                        archives[ai].2[mi] = true;
                        let mdata = archives[ai].0[mi].data.clone();
                        if let Ok(obj) = parse_object(&mdata) {
                            load_obj(obj, &mut objs, &mut undefined);
                            pulled_any = true;
                        }
                    }
                }
            }
            if !pulled_any {
                break;
            }
        }
    }
    if objs.is_empty() {
        return Err("no objects to link".into());
    }
    let is64 = objs[0].is64;
    for o in &objs {
        if o.is64 != is64 {
            return Err("mixed 32/64-bit objects".into());
        }
    }

    // ---- global symbol resolution ----
    let mut defs: HashMap<String, (usize, usize)> = HashMap::new();
    let mut commons: HashMap<String, (u64, u64)> = HashMap::new();
    for (oi, o) in objs.iter().enumerate() {
        for (si, s) in o.syms.iter().enumerate() {
            if s.bind == STB_LOCAL || s.name.is_empty() {
                continue;
            }
            if s.shndx == SHN_COMMON {
                let e = commons.entry(s.name.clone()).or_insert((0, 0));
                e.0 = e.0.max(s.value); // alignment in value for commons
                e.1 = e.1.max(s.size);
                continue;
            }
            if s.shndx != SHN_UNDEF {
                match defs.get(&s.name) {
                    None => {
                        defs.insert(s.name.clone(), (oi, si));
                    }
                    Some(_) => {
                        if s.bind == STB_GLOBAL {
                            let prev_bind = objs[defs[&s.name].0].syms[defs[&s.name].1].bind;
                            if prev_bind == STB_GLOBAL {
                                return Err(format!("multiple definition of {}", s.name));
                            }
                            defs.insert(s.name.clone(), (oi, si));
                        }
                    }
                }
            }
        }
    }

    // ---- --gc-sections reachability BFS ----
    let live_secs: Option<std::collections::HashSet<(usize, usize)>> = if gc_sections {
        let mut live = std::collections::HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        let mark = |oi: usize,
                    si: usize,
                    live: &mut std::collections::HashSet<(usize, usize)>,
                    queue: &mut std::collections::VecDeque<(usize, usize)>| {
            if oi < objs.len() && si < objs[oi].secs.len() && live.insert((oi, si)) {
                queue.push_back((oi, si));
            }
        };
        for root in ["_start", "main"] {
            if let Some(&(oi, si)) = defs.get(root) {
                let shndx = objs[oi].syms[si].shndx;
                if shndx < 0xff00 && shndx != SHN_UNDEF {
                    mark(oi, shndx as usize, &mut live, &mut queue);
                }
            }
        }
        for (oi, o) in objs.iter().enumerate() {
            for (si, s) in o.secs.iter().enumerate() {
                if s.name.starts_with(".init_array")
                    || s.name.starts_with(".fini_array")
                    || s.name.starts_with(".preinit_array")
                    || s.name.starts_with(".ctors")
                    || s.name.starts_with(".dtors")
                    || s.name.starts_with(".note")
                    || s.name == ".eh_frame"
                {
                    mark(oi, si, &mut live, &mut queue);
                }
            }
        }
        if !queue.is_empty() {
            while let Some((oi, si)) = queue.pop_front() {
                for rel in &objs[oi].relocs {
                    if rel.sec != si {
                        continue;
                    }
                    let sym = &objs[oi].syms[rel.sym];
                    if sym.bind == STB_LOCAL || sym.name.is_empty() {
                        if sym.shndx < 0xff00 && sym.shndx != SHN_UNDEF {
                            mark(oi, sym.shndx as usize, &mut live, &mut queue);
                        }
                    } else if let Some(&(doi, dsi)) = defs.get(&sym.name) {
                        let dsym = &objs[doi].syms[dsi];
                        if dsym.shndx < 0xff00 && dsym.shndx != SHN_UNDEF {
                            mark(doi, dsym.shndx as usize, &mut live, &mut queue);
                        }
                    }
                }
            }
            Some(live)
        } else {
            None
        }
    } else {
        None
    };

    // ---- GOT slot pre-scan ----
    let got_needs: Vec<(usize, usize, bool)> = {
        let mut needs: Vec<(usize, usize, bool)> = Vec::new();
        let mut seen: HashMap<GotKey, ()> = HashMap::new();
        // temporary resolver-less key computation needs defs; do a light version
        for (oi, o) in objs.iter().enumerate() {
            for r in &o.relocs {
                let tls = got_reloc_is_tls(target, r.typ);
                if got_reloc_needs_slot(target, r.typ) {
                    let s = &o.syms[r.sym];
                    let key = {
                        // inline got_key logic using defs map
                        let (dobj, ds) = if s.shndx == SHN_UNDEF {
                            match defs.get(&s.name) {
                                Some(&(a, b)) => (a, &o.syms[b]),
                                None => (oi, s),
                            }
                        } else {
                            (oi, s)
                        };
                        let _ = dobj;
                        if ds.shndx < 0xff00 && ds.shndx != SHN_UNDEF && ds.shndx != SHN_COMMON {
                            if tls {
                                GotKey::TlsDef(
                                    inner_obj(&defs, &s.name).unwrap_or(oi),
                                    ds.shndx as usize,
                                    ds.value,
                                )
                            } else {
                                GotKey::Def(
                                    inner_obj(&defs, &s.name).unwrap_or(oi),
                                    ds.shndx as usize,
                                    ds.value,
                                )
                            }
                        } else if tls {
                            GotKey::TlsName(s.name.clone())
                        } else {
                            GotKey::Name(s.name.clone())
                        }
                    };
                    if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(key) {
                        e.insert(());
                        needs.push((oi, r.sym, tls));
                    }
                }
            }
        }
        needs
    };
    let _ = got_needs.len();

    // ---- layout ----
    let base: u64 = match target {
        Target::X86_64 | Target::Aarch64 => 0x400000,
        Target::Arm => 0x8000,
        Target::X86 => 0x8048000,
        Target::RiscV64 | Target::LoongArch64 => 0x10000,
        Target::Ppc64 => 0x1000_0000,
    };
    let page: u64 = 0x1000;
    let phnum: u64 = 5; // 3 LOAD + PT_TLS + PT_GNU_STACK (phnum adjusted if no TLS)
    let _hdr_size = if is64 {
        64 + phnum * 56
    } else {
        52 + phnum * 32
    };

    // output sections in category order
    let cats = [
        Cat::Text,
        Cat::Rodata,
        Cat::TlsData,
        Cat::TlsBss,
        Cat::Data,
        Cat::Bss,
    ];
    let mut out_secs: Vec<OutSec> = Vec::new();
    let mut sec_map: HashMap<(usize, usize), usize> = HashMap::new();
    let mut sec_off_in_out: HashMap<(usize, usize), u64> = HashMap::new();
    for cat in cats {
        for (oi, o) in objs.iter().enumerate() {
            for (si, s) in o.secs.iter().enumerate() {
                if classify(s) == Some(cat) {
                    if let Some(ref live) = live_secs {
                        if !live.contains(&(oi, si)) {
                            continue;
                        }
                    }
                    // merge into one output section per input section (keep
                    // simple: one output section per input section, named as-is)
                    let idx = out_secs.len();
                    sec_map.insert((oi, si), idx);
                    sec_off_in_out.insert((oi, si), 0);
                    out_secs.push(OutSec {
                        name: s.name.clone(),
                        typ: s.typ,
                        flags: s.flags,
                        align: s.align.max(1),
                        data: s.data.clone(),
                        size: s.size,
                        vaddr: 0,
                        file_off: 0,
                    });
                }
            }
        }
    }
    // GOT section (created if any GOT relocation exists), placed at the
    // head of the Data category.
    let needs_got = objs
        .iter()
        .flat_map(|o| o.relocs.iter())
        .any(|r| got_reloc_needs_slot(target, r.typ));
    let got_idx = if needs_got {
        let pos = out_secs
            .iter()
            .position(|o| classify_out(o) == Some(Cat::Data))
            .unwrap_or(out_secs.len());
        out_secs.insert(
            pos,
            OutSec {
                name: ".got".to_string(),
                typ: 1,
                flags: SHF_WRITE | SHF_ALLOC,
                align: if is64 { 8 } else { 4 },
                data: Vec::new(),
                size: 0,
                vaddr: 0,
                file_off: 0,
            },
        );
        // fix sec_map indices at/after insertion point
        for v in sec_map.values_mut() {
            if *v >= pos {
                *v += 1;
            }
        }
        Some(pos)
    } else {
        None
    };
    let _ = got_idx;

    // assign addresses segment by segment (first page reserved for headers)
    let mut cursor = base + page;
    let mut tls_base = 0u64;
    let mut tls_file_end = 0u64;
    let mut tls_mem_end = 0u64;
    let mut first = true;
    let mut prev_pf: u32 = 0;
    for (i, os) in out_secs.iter_mut().enumerate() {
        let _ = i;
        let is_tls = os.flags & SHF_TLS != 0;
        // page-align at segment (permission) boundaries so segments never
        // share a page with different protections
        let pf: u32 = (if os.flags & SHF_EXEC != 0 { 1 } else { 0 })
            | (if os.flags & SHF_WRITE != 0 { 2 } else { 0 })
            | 4;
        if !first && pf != prev_pf {
            cursor = align_up(cursor, page);
        }
        prev_pf = pf;
        if is_tls && tls_base == 0 {
            tls_base = align_up(cursor, os.align.max(1));
            cursor = tls_base;
        }
        cursor = align_up(cursor, os.align.max(1));
        if is_tls && os.typ == 1 {
            // tls file size grows to cursor+size
        }
        os.vaddr = cursor;
        os.file_off = cursor - base;
        cursor += os.size;
        if is_tls {
            if os.typ != SHT_NOBITS {
                tls_file_end = cursor;
            }
            tls_mem_end = cursor;
        }
        first = false;
    }
    // NOTE: page alignment between segments is handled by section aligns in
    // practice for our objects (backend emits .balign); segments below are
    // derived from section flags, so exact page breaks are not required for
    // qemu/ld.so-less static executables as long as each LOAD is congruent.

    // commons after bss
    let mut common_addr: HashMap<String, u64> = HashMap::new();
    {
        let mut names: Vec<String> = commons.keys().cloned().collect();
        names.sort();
        for n in names {
            if defs.contains_key(&n) {
                continue;
            }
            let (al, sz) = commons[&n];
            cursor = align_up(cursor, al.max(1));
            common_addr.insert(n, cursor);
            cursor += sz;
        }
    }

    let tls_total = if tls_base != 0 {
        tls_mem_end - tls_base
    } else {
        0
    };
    let _ = tls_file_end;

    // check undefined strong symbols
    for (name, &weak) in &undefined {
        if !weak && !defs.contains_key(name) && !common_addr.contains_key(name) {
            return Err(format!("undefined symbol: {}", name));
        }
    }
    // also undefined referenced by relocs via defs miss -> resolver will error

    let mut r = Resolver {
        objs: &objs,
        sec_map: sec_map.clone(),
        out_secs,
        defs,
        common_addr,
        tls_total,
        tls_base,
        target,
        got_slots: HashMap::new(),
        got_vaddr: 0,
        got_count: 0,
    };
    // allocate GOT slots from prescan (recompute keys with resolver)
    {
        let needs = collect_got_needs(&r);
        r.got_count = needs.len() as u64;
        if let Some(gi) = got_idx {
            r.got_vaddr = r.out_secs[gi].vaddr;
            let slot_size = r.slot_size();
            r.out_secs[gi].size = r.got_count * slot_size;
            r.out_secs[gi].data = vec![0u8; (r.got_count * slot_size) as usize];
            for (i, key) in needs.iter().enumerate() {
                r.got_slots.insert(key.clone(), i as u64);
            }
            // fill slot contents after addresses known (below, before relocs)
            let mut contents: HashMap<u64, u64> = HashMap::new();
            for (key, &slot) in r.got_slots.iter() {
                let v = got_slot_value(&r, key)?;
                contents.insert(slot, v);
            }
            for (slot, v) in contents {
                let pos = (slot * slot_size) as usize;
                let bytes = if slot_size == 8 {
                    { v }.to_le_bytes().to_vec()
                } else {
                    (v as u32).to_le_bytes().to_vec()
                };
                r.out_secs[gi].data[pos..pos + slot_size as usize].copy_from_slice(&bytes);
            }
        }
    }

    // entry
    let entry = match r.defs.get("_start") {
        Some(&(o, s)) => r.defined_value(o, &r.objs[o].syms[s])? as u64,
        None => return Err("no _start symbol (freestanding programs must define _start)".into()),
    };

    // ---- apply relocations ----
    // two passes for RISC-V pcrel_lo (needs hi20 already applied); every
    // relocation must be applied exactly once (REL addends live in fields)
    for pass in 0..2 {
        for i in 0..r.objs.len() {
            let relocs = r.objs[i].relocs.clone();
            for rel in &relocs {
                let is_lo12 = target == Target::RiscV64 && rel.typ == 24;
                if pass == 0 && is_lo12 {
                    continue;
                }
                if pass == 1 && !is_lo12 {
                    continue;
                }
                apply_reloc(&mut r, i, rel)?;
            }
        }
    }

    // ---- emit EXEC ----
    emit_exec(&r, entry, base, page, tls_base, tls_total)
}

fn inner_obj(defs: &HashMap<String, (usize, usize)>, name: &str) -> Option<usize> {
    defs.get(name).map(|&(o, _)| o)
}

fn got_reloc_needs_slot(t: Target, typ: u32) -> bool {
    match t {
        Target::LoongArch64 => matches!(typ, 75 | 76 | 97),
        Target::Ppc64 => false,
        _ => matches!(typ, 3 | 9 | 20 | 22 | 41 | 42),
    }
}

fn got_reloc_is_tls(t: Target, typ: u32) -> bool {
    match t {
        Target::X86_64 => typ == 22,
        Target::X86 => matches!(typ, 14..=17),
        Target::LoongArch64 => typ == 97,
        Target::Ppc64 => false,
        _ => false,
    }
}

fn classify_out(o: &OutSec) -> Option<Cat> {
    if o.flags & SHF_TLS != 0 {
        return Some(if o.typ == SHT_NOBITS {
            Cat::TlsBss
        } else {
            Cat::TlsData
        });
    }
    if o.typ == 16 || o.name == ".preinit_array" || o.name.starts_with(".preinit_array.") {
        return Some(Cat::PreinitArray);
    }
    if o.typ == 14 || o.name == ".init_array" || o.name.starts_with(".init_array.") {
        return Some(Cat::InitArray);
    }
    if o.typ == 15 || o.name == ".fini_array" || o.name.starts_with(".fini_array.") {
        return Some(Cat::FiniArray);
    }
    if o.typ == 7 || o.name.starts_with(".note.") {
        return Some(Cat::Note);
    }
    if o.flags & SHF_EXEC != 0 {
        return Some(Cat::Text);
    }
    if o.flags & SHF_WRITE != 0 {
        return Some(if o.typ == SHT_NOBITS {
            Cat::Bss
        } else {
            Cat::Data
        });
    }
    Some(Cat::Rodata)
}

fn collect_got_needs(r: &Resolver) -> Vec<GotKey> {
    let mut out: Vec<GotKey> = Vec::new();
    let mut seen: HashMap<GotKey, ()> = HashMap::new();
    for (oi, o) in r.objs.iter().enumerate() {
        for rel in &o.relocs {
            if got_reloc_needs_slot(r.target, rel.typ) {
                let s = &o.syms[rel.sym];
                let tls = got_reloc_is_tls(r.target, rel.typ);
                let key = got_key(r, oi, s, tls);
                if !seen.contains_key(&key) {
                    seen.insert(key.clone(), ());
                    out.push(key);
                }
            }
        }
    }
    out
}

fn got_slot_value(r: &Resolver, key: &GotKey) -> Result<u64, String> {
    match key {
        GotKey::Def(o, sec, v) => Ok(r.sec_addr(*o, *sec) + *v),
        GotKey::Name(n) => {
            if let Some(&(o, s)) = r.defs.get(n) {
                r.defined_value(o, &r.objs[o].syms[s]).map(|x| x as u64)
            } else if let Some(&a) = r.common_addr.get(n) {
                Ok(a)
            } else {
                Ok(0)
            }
        }
        GotKey::TlsDef(o, sec, v) => {
            let s = OSym {
                name: String::new(),
                bind: STB_LOCAL,
                shndx: *sec as u16,
                value: *v,
                size: 0,
            };
            r.tp_offset(*o, &s).map(|x| x as u64)
        }
        GotKey::TlsName(n) => {
            if let Some(&(o, s)) = r.defs.get(n) {
                r.tp_offset(o, &r.objs[o].syms[s]).map(|x| x as u64)
            } else {
                Ok(0)
            }
        }
    }
}

pub(crate) fn w16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn w32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn w64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn emit_exec(
    r: &Resolver,
    entry: u64,
    base: u64,
    _page: u64,
    tls_base: u64,
    tls_total: u64,
) -> Result<Vec<u8>, String> {
    let is64 = r.objs[0].is64;
    // segments: group output sections by flags into LOADs, preserving order
    struct Seg {
        flags: u32, // R=4,W=2,X=1 (p_flags: PF_R=4, PF_W=2, PF_X=1)
        vaddr: u64,
        offset: u64,
        filesz: u64,
        memsz: u64,
        align: u64,
    }
    let mut segs: Vec<Seg> = Vec::new();
    for os in &r.out_secs {
        let pf = (if os.flags & SHF_EXEC != 0 { 1 } else { 0 })
            | (if os.flags & SHF_WRITE != 0 { 2 } else { 0 })
            | 4;
        let filesz = if os.typ == SHT_NOBITS { 0 } else { os.size };
        match segs.last_mut() {
            Some(s) if s.flags == pf && s.vaddr + s.memsz == os.vaddr => {
                s.memsz = os.vaddr + os.size - s.vaddr;
                if os.typ != SHT_NOBITS {
                    s.filesz = os.vaddr + os.size - s.vaddr;
                }
            }
            _ => segs.push(Seg {
                flags: pf,
                vaddr: os.vaddr,
                offset: os.file_off,
                filesz,
                memsz: os.size,
                align: 0x1000,
            }),
        }
    }
    // extend last seg memsz for commons (already in cursor? commons not in out_secs)
    let mut phnum = segs.len() as u64 + 1; // + GNU_STACK
    let has_tls = tls_total > 0;
    if has_tls {
        phnum += 1;
    }
    let ehdr_size = if is64 { 64 } else { 52 };
    let phdr_size = if is64 { 56 } else { 32 };
    // file size: max(offset+filesz) over segs, but headers occupy beginning of seg1
    let mut file_size = ehdr_size + phnum * phdr_size;
    for s in &segs {
        if s.filesz > 0 {
            file_size = file_size.max(s.offset + s.filesz);
        }
    }
    // section headers + shstrtab appended after file data
    let shstr = build_shstrtab(&r.out_secs);
    let shoff = align_up(file_size, if is64 { 8 } else { 4 });
    let total = shoff + (r.out_secs.len() as u64 + 2) * (if is64 { 64 } else { 40 });
    let mut out = vec![0u8; total as usize];
    let write_at = |out: &mut Vec<u8>, off: u64, data: &[u8]| {
        let o = off as usize;
        if o + data.len() > out.len() {
            out.resize(o + data.len(), 0);
        }
        out[o..o + data.len()].copy_from_slice(data);
    };
    // ehdr
    let mut hdr: Vec<u8> = Vec::new();
    hdr.extend_from_slice(b"\x7fELF");
    hdr.push(if is64 { 2 } else { 1 });
    hdr.push(1);
    hdr.push(1);
    hdr.push(0);
    hdr.extend_from_slice(&[0u8; 8]);
    w16(&mut hdr, 2); // ET_EXEC
    w16(&mut hdr, r.objs[0].machine());
    w32(&mut hdr, 1);
    let phoff = ehdr_size;
    if is64 {
        w64(&mut hdr, entry);
        w64(&mut hdr, phoff);
        w64(&mut hdr, shoff);
        w32(&mut hdr, r.eflags());
        w16(&mut hdr, 64);
        w16(&mut hdr, 56);
        w16(&mut hdr, phnum as u16);
        w16(&mut hdr, 64);
        w16(&mut hdr, (r.out_secs.len() + 2) as u16);
        w16(&mut hdr, (r.out_secs.len() + 1) as u16);
    } else {
        w32(&mut hdr, entry as u32);
        w32(&mut hdr, phoff as u32);
        w32(&mut hdr, shoff as u32);
        w32(&mut hdr, r.eflags());
        w16(&mut hdr, 52);
        w16(&mut hdr, 32);
        w16(&mut hdr, phnum as u16);
        w16(&mut hdr, 40);
        w16(&mut hdr, (r.out_secs.len() + 2) as u16);
        w16(&mut hdr, (r.out_secs.len() + 1) as u16);
    }
    write_at(&mut out, 0, &hdr);
    // phdrs
    let mut ph: Vec<u8> = Vec::new();
    let push_ph = |typ: u32,
                   flags: u32,
                   offset: u64,
                   vaddr: u64,
                   filesz: u64,
                   memsz: u64,
                   align: u64,
                   ph: &mut Vec<u8>| {
        if is64 {
            w32(ph, typ);
            w32(ph, flags);
            w64(ph, offset);
            w64(ph, vaddr);
            w64(ph, vaddr);
            w64(ph, filesz);
            w64(ph, memsz);
            w64(ph, align);
        } else {
            w32(ph, typ);
            w32(ph, offset as u32);
            w32(ph, vaddr as u32);
            w32(ph, vaddr as u32);
            w32(ph, filesz as u32);
            w32(ph, memsz as u32);
            w32(ph, flags);
            w32(ph, align as u32);
        }
    };
    for s in &segs {
        push_ph(
            1, s.flags, s.offset, s.vaddr, s.filesz, s.memsz, s.align, &mut ph,
        );
    }
    if has_tls {
        // PT_TLS: filesz spans from tls_base to end of last TlsData section (includes alignment)
        let tdata_sz = r
            .out_secs
            .iter()
            .filter(|o| o.flags & SHF_TLS != 0 && o.typ != SHT_NOBITS)
            .map(|o| (o.vaddr + o.size).saturating_sub(tls_base))
            .max()
            .unwrap_or(0);
        let tls_off = tls_base - base;
        push_ph(
            7, 4, tls_off, tls_base, tdata_sz, tls_total, 0x1000, &mut ph,
        );
    }
    push_ph(0x6474e551, 6, 0, 0, 0, 0, 0x10, &mut ph); // PT_GNU_STACK RW
    write_at(&mut out, phoff, &ph);
    // section contents
    for os in &r.out_secs {
        if os.typ != SHT_NOBITS && !os.data.is_empty() {
            write_at(
                &mut out,
                os.file_off,
                &os.data[..(os.size as usize).min(os.data.len())],
            );
        }
    }
    // shstrtab + section headers
    let shstr_off = align_up(file_size, 1);
    write_at(&mut out, shstr_off, &shstr.0);
    let mut sh: Vec<u8> = Vec::new();
    let push_sh = |name_off: u32,
                   typ: u32,
                   flags: u64,
                   addr: u64,
                   off: u64,
                   size: u64,
                   link: u32,
                   info: u32,
                   align: u64,
                   entsize: u64,
                   sh: &mut Vec<u8>| {
        if is64 {
            w32(sh, name_off);
            w32(sh, typ);
            w64(sh, flags);
            w64(sh, addr);
            w64(sh, off);
            w64(sh, size);
            w32(sh, link);
            w32(sh, info);
            w64(sh, align);
            w64(sh, entsize);
        } else {
            w32(sh, name_off);
            w32(sh, typ);
            w32(sh, flags as u32);
            w32(sh, addr as u32);
            w32(sh, off as u32);
            w32(sh, size as u32);
            w32(sh, link);
            w32(sh, info);
            w32(sh, align as u32);
            w32(sh, entsize as u32);
        }
    };
    push_sh(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, &mut sh);
    for (i, os) in r.out_secs.iter().enumerate() {
        push_sh(
            shstr.1[i],
            os.typ,
            os.flags,
            os.vaddr,
            os.file_off,
            os.size,
            0,
            0,
            os.align,
            0,
            &mut sh,
        );
    }
    push_sh(
        shstr.1[r.out_secs.len()],
        3,
        0,
        0,
        shstr_off,
        shstr.0.len() as u64,
        0,
        0,
        1,
        0,
        &mut sh,
    );
    write_at(&mut out, shoff, &sh);
    Ok(out)
}

fn build_shstrtab(secs: &[OutSec]) -> (Vec<u8>, Vec<u32>) {
    let mut buf: Vec<u8> = vec![0];
    let mut offs: Vec<u32> = Vec::new();
    for s in secs {
        offs.push(buf.len() as u32);
        buf.extend_from_slice(s.name.as_bytes());
        buf.push(0);
    }
    offs.push(buf.len() as u32);
    buf.extend_from_slice(b".shstrtab\0");
    (buf, offs)
}

impl Obj {
    fn machine(&self) -> u16 {
        self.machine
    }
}

impl<'x> Resolver<'x> {
    fn eflags(&self) -> u32 {
        match self.target {
            Target::RiscV64 => 0x5,
            Target::LoongArch64 => 0x43,
            Target::Ppc64 => 2, // ELFv2 ABI
            Target::Arm => 0x05000000,
            _ => 0,
        }
    }
}

fn rel_field_addend(r: &Resolver, oi: usize, rel: &RReloc) -> i64 {
    // Read the current field contents from the input object section data.
    let o = &r.objs[oi];
    let sec = &o.secs[rel.sec];
    let off = rel.offset as usize;
    if sec.typ == SHT_NOBITS || off + 4 > sec.data.len() {
        return 0;
    }
    let w = u32::from_le_bytes([
        sec.data[off],
        sec.data[off + 1],
        sec.data[off + 2],
        sec.data[off + 3],
    ]);
    match (r.target, rel.typ) {
        (Target::Arm, 43) => (((w >> 16) & 0xf) << 12 | (w & 0xfff)) as i64,
        (Target::Arm, 44) => ((((w >> 16) & 0xf) << 12 | (w & 0xfff)) as i64) << 16,
        _ => w as i32 as i64,
    }
}

fn wr_bytes(r: &mut Resolver, oi: usize, sec: usize, off: u64, bytes: &[u8]) {
    let oidx = r.sec_map[&(oi, sec)];
    let os = &mut r.out_secs[oidx];
    let o = off as usize;
    if o + bytes.len() > os.data.len() {
        os.data.resize(o + bytes.len(), 0);
    }
    os.data[o..o + bytes.len()].copy_from_slice(bytes);
}
fn wr32(r: &mut Resolver, oi: usize, sec: usize, off: u64, v: i64) {
    wr_bytes(r, oi, sec, off, &(v as u32).to_le_bytes());
}
fn wr64(r: &mut Resolver, oi: usize, sec: usize, off: u64, v: i64) {
    wr_bytes(r, oi, sec, off, &(v as u64).to_le_bytes());
}

fn apply_reloc(r: &mut Resolver, oi: usize, rel: &RReloc) -> Result<(), String> {
    let osec_idx = match r.sec_map.get(&(oi, rel.sec)) {
        Some(&i) => i,
        None => return Ok(()), // reloc against non-alloc section: ignore
    };
    let p = (r.out_secs[osec_idx].vaddr + rel.offset) as i64;
    // RELAX relocs carry no symbol (sym 0); nothing to apply.
    if r.target == Target::RiscV64 && rel.typ == 51 {
        return Ok(());
    }
    let sym = r.objs[oi]
        .syms
        .get(rel.sym)
        .ok_or_else(|| format!("reloc symbol index {} out of range", rel.sym))?;
    let s_val = r.sym_value(oi, rel.sym)?;
    // REL relocations carry the addend in the field itself.
    let a = if rel.rela {
        rel.addend
    } else {
        rel_field_addend(r, oi, rel)
    };
    match r.target {
        Target::X86_64 => apply_x86_64(r, oi, rel, sym, s_val, a, p),
        Target::X86 => apply_i386(r, oi, rel, sym, s_val, a, p),
        Target::Aarch64 => apply_aarch64(r, oi, rel, sym, s_val, a, p),
        Target::Arm => apply_arm(r, oi, rel, sym, s_val, a, p),
        Target::RiscV64 => apply_riscv(r, oi, rel, sym, s_val, a, p),
        Target::LoongArch64 => apply_loongarch64(r, oi, rel, sym, s_val, a, p),
        Target::Ppc64 => apply_ppc64(r, oi, rel, sym, s_val, a, p),
    }
}

fn apply_ppc64(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    _sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    let rd = |r: &Resolver| -> u32 {
        let osec = &r.out_secs[r.sec_map[&(oi, rel.sec)]];
        let o = rel.offset as usize;
        u32::from_le_bytes([
            osec.data[o],
            osec.data[o + 1],
            osec.data[o + 2],
            osec.data[o + 3],
        ])
    };
    let val = s.wrapping_add(a);
    match rel.typ {
        1 => wr32(r, oi, rel.sec, rel.offset, val),  // ADDR32
        38 => wr64(r, oi, rel.sec, rel.offset, val), // ADDR64
        26 => wr32(r, oi, rel.sec, rel.offset, val.wrapping_sub(p)), // REL32
        4 => {
            // ADDR16_LO
            let w = (rd(r) & !0xffff) | ((val as u32) & 0xffff);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        5 => {
            // ADDR16_HI
            let w = (rd(r) & !0xffff) | (((val >> 16) as u32) & 0xffff);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        6 => {
            // ADDR16_HA
            let ha = (val.wrapping_add(0x8000) >> 16) as u32;
            let w = (rd(r) & !0xffff) | (ha & 0xffff);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        10 => {
            // REL24
            let d = val.wrapping_sub(p);
            let w = (rd(r) & !0x03ff_fffc) | ((d as u32) & 0x03ff_fffc);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        11 => {
            // REL14
            let d = val.wrapping_sub(p);
            let w = (rd(r) & !0x0000_fffc) | ((d as u32) & 0x0000_fffc);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        0 => {}
        other => return Err(format!("ppc64: unsupported relocation type {}", other)),
    }
    Ok(())
}

fn apply_loongarch64(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    let rd = |r: &Resolver| -> u32 {
        let osec = &r.out_secs[r.sec_map[&(oi, rel.sec)]];
        let o = rel.offset as usize;
        u32::from_le_bytes([
            osec.data[o],
            osec.data[o + 1],
            osec.data[o + 2],
            osec.data[o + 3],
        ])
    };
    match rel.typ {
        1 => wr32(r, oi, rel.sec, rel.offset, s + a),
        2 => wr64(r, oi, rel.sec, rel.offset, s + a),
        66 => {
            let d = ((s + a - p) >> 2) as u32;
            let lo16 = d & 0xffff;
            let hi10 = (d >> 16) & 0x3ff;
            let w = (rd(r) & 0xfc00_0000) | (lo16 << 10) | hi10;
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        71 => {
            let target = s + a;
            let hi20 = (((target + 0x800) & !0xfff) - (p & !0xfff)) >> 12;
            let w = (rd(r) & 0xfe00_001f) | (((hi20 as u32) & 0xfffff) << 5);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        72 => {
            let lo12 = (s + a) & 0xfff;
            let w = (rd(r) & 0xffc0_03ff) | (((lo12 as u32) & 0xfff) << 10);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        75 => {
            let g = r.got_slot(oi, sym, false)? as i64;
            let hi20 = (((g + 0x800) & !0xfff) - (p & !0xfff)) >> 12;
            let w = (rd(r) & 0xfe00_001f) | (((hi20 as u32) & 0xfffff) << 5);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        76 => {
            let g = r.got_slot(oi, sym, false)? as i64;
            let lo12 = g & 0xfff;
            let w = (rd(r) & 0xffc0_03ff) | (((lo12 as u32) & 0xfff) << 10);
            wr32(r, oi, rel.sec, rel.offset, w as i64);
        }
        100 => {}
        _ => return Err(format!("unsupported loongarch64 reloc type {}", rel.typ)),
    }
    Ok(())
}

fn apply_x86_64(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    match rel.typ {
        1 => wr64(r, oi, rel.sec, rel.offset, s + a),
        2 | 4 => {
            let v = s + a - p;
            if v < i32::MIN as i64 || v > i32::MAX as i64 {
                return Err(format!("relocation overflow for {}: {}", sym.name, v));
            }
            wr32(r, oi, rel.sec, rel.offset, v);
        }
        10 => {
            let v = s + a;
            if v < 0 || v > u32::MAX as i64 {
                return Err(format!("R_X86_64_32 overflow for {}: {}", sym.name, v));
            }
            wr32(r, oi, rel.sec, rel.offset, v);
        }
        11 => {
            let v = s + a;
            if v < i32::MIN as i64 || v > i32::MAX as i64 {
                return Err(format!("R_X86_64_32S overflow for {}: {}", sym.name, v));
            }
            wr32(r, oi, rel.sec, rel.offset, v);
        }
        24 => wr64(r, oi, rel.sec, rel.offset, s + a - p),
        9 | 41 | 42 => {
            let slot = r.got_slot(oi, sym, false)?;
            wr32(r, oi, rel.sec, rel.offset, slot as i64 + a - p);
        }
        3 => {
            let slot = r.got_slot(oi, sym, false)?;
            wr32(r, oi, rel.sec, rel.offset, slot as i64 + a);
        }
        27 => {
            let slot = r.got_slot(oi, sym, false)?;
            wr64(r, oi, rel.sec, rel.offset, slot as i64 + a);
        }
        28 => {
            let slot = r.got_slot(oi, sym, false)?;
            wr64(r, oi, rel.sec, rel.offset, slot as i64 + a - p);
        }
        22 => {
            let slot = r.got_slot(oi, sym, true)?;
            wr32(r, oi, rel.sec, rel.offset, slot as i64 + a - p);
        }
        23 => {
            let v = r.tp_offset(oi, sym)?;
            wr32(r, oi, rel.sec, rel.offset, v + a);
        }
        18 => wr64(r, oi, rel.sec, rel.offset, r.tp_offset(oi, sym)? + a),
        t => return Err(format!("unsupported x86-64 relocation type {}", t)),
    }
    Ok(())
}

fn apply_i386(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    match rel.typ {
        1 => wr32(r, oi, rel.sec, rel.offset, s + a),
        2 | 4 => wr32(r, oi, rel.sec, rel.offset, s + a - p),
        3 => {
            let slot = r.got_slot(oi, sym, false)?;
            wr32(r, oi, rel.sec, rel.offset, slot as i64 + a);
        }
        17 => {
            let v = r.tp_offset(oi, sym)?;
            wr32(r, oi, rel.sec, rel.offset, v + a);
        }
        15 | 16 => {
            let slot = r.got_slot(oi, sym, true)?;
            wr32(r, oi, rel.sec, rel.offset, slot as i64 + a - p);
        }
        t => return Err(format!("unsupported i386 relocation type {}", t)),
    }
    Ok(())
}

fn word_at(r: &Resolver, oi: usize, sec: usize, off: u64) -> u32 {
    let oidx = r.sec_map[&(oi, sec)];
    let os = &r.out_secs[oidx];
    let o = off as usize;
    if o + 4 > os.data.len() {
        return 0;
    }
    u32::from_le_bytes([os.data[o], os.data[o + 1], os.data[o + 2], os.data[o + 3]])
}
fn put_word_at(r: &mut Resolver, oi: usize, sec: usize, off: u64, w: u32) {
    let oidx = r.sec_map[&(oi, sec)];
    let os = &mut r.out_secs[oidx];
    let o = off as usize;
    if o + 4 > os.data.len() {
        os.data.resize(o + 4, 0);
    }
    os.data[o..o + 4].copy_from_slice(&w.to_le_bytes());
}
fn set_bits(w: u32, bits: u32, len: u32, val: u32) -> u32 {
    let mask = (((1u64 << len) - 1) as u32) << bits;
    (w & !mask) | ((val << bits) & mask)
}

fn apply_aarch64(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    let sec = rel.sec;
    let off = rel.offset;
    let w = word_at(r, oi, sec, off);
    let mut nw = w;
    match rel.typ {
        257 => {
            // ABS64: 64-bit field (may span two words; write via byte put)
            let pos = off as usize;
            let oidx = r.sec_map[&(oi, sec)];
            let os = &mut r.out_secs[oidx];
            if pos + 8 > os.data.len() {
                os.data.resize(pos + 8, 0);
            }
            os.data[pos..pos + 8].copy_from_slice(&(s + a).to_le_bytes());
        }
        258 => {
            put_word_at(r, oi, sec, off, (s + a) as u32);
        }
        261 => {
            put_word_at(r, oi, sec, off, (s + a - p) as u32);
        }
        260 => {
            let pos = off as usize;
            let oidx = r.sec_map[&(oi, sec)];
            let os = &mut r.out_secs[oidx];
            if pos + 8 > os.data.len() {
                os.data.resize(pos + 8, 0);
            }
            os.data[pos..pos + 8].copy_from_slice(&(s + a - p).to_le_bytes());
        }
        263 | 264 => nw = set_bits(w, 5, 16, ((s + a) & 0xffff) as u32),
        265 | 266 => nw = set_bits(w, 5, 16, (((s + a) >> 16) & 0xffff) as u32),
        267 | 268 => nw = set_bits(w, 5, 16, (((s + a) >> 32) & 0xffff) as u32),
        269 => nw = set_bits(w, 5, 16, (((s + a) >> 48) & 0xffff) as u32),
        273 => {
            let v = ((s + a - p) >> 2) as u32;
            nw = set_bits(w, 5, 19, v & 0x7ffff);
        }
        274 => {
            let v = (s + a - p) as u32;
            nw = set_bits(w, 29, 2, (v >> 19) & 3);
            nw = set_bits(nw, 5, 19, v & 0x7ffff);
        }
        275 | 276 => {
            let v = (((s + a) & !0xfff) - (p & !0xfff)) >> 12;
            let v = v as u32;
            nw = set_bits(w, 29, 2, (v >> 19) & 3);
            nw = set_bits(nw, 5, 19, v & 0x7ffff);
        }
        277 => {
            nw = set_bits(w, 10, 12, ((s + a) & 0xfff) as u32);
        }
        278 | 284 | 285 | 286 | 299 => {
            let sh = match rel.typ {
                278 => 0,
                284 => 1,
                285 => 2,
                286 => 3,
                _ => 4,
            };
            nw = set_bits(w, 10, 12, (((s + a) >> sh) & 0xfff) as u32);
        }
        280 => {
            let v = ((s + a - p) >> 2) as u32;
            nw = set_bits(w, 5, 19, v & 0x7ffff);
        }
        282 | 283 => {
            let v = ((s + a - p) >> 2) as u32;
            nw = set_bits(w, 0, 26, v & 0x3ffffff);
        }
        287 | 288 => {
            let v = (s + a - p) as u64;
            nw = set_bits(w, 5, 16, (v & 0xffff) as u32);
        }
        289 | 290 => {
            let v = (s + a - p) as u64;
            nw = set_bits(w, 5, 16, ((v >> 16) & 0xffff) as u32);
        }
        291 | 292 => {
            let v = (s + a - p) as u64;
            nw = set_bits(w, 5, 16, ((v >> 32) & 0xffff) as u32);
        }
        293 => {
            let v = (s + a - p) as u64;
            nw = set_bits(w, 5, 16, ((v >> 48) & 0xffff) as u32);
        }
        _ => {
            let _ = sym;
            return Err(format!("unsupported aarch64 relocation type {}", rel.typ));
        }
    }
    if rel.typ != 257 && rel.typ != 258 && rel.typ != 260 && rel.typ != 261 {
        put_word_at(r, oi, sec, off, nw);
    }
    Ok(())
}

fn apply_arm(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    match rel.typ {
        2 => wr32(r, oi, rel.sec, rel.offset, s + a),
        3 => wr32(r, oi, rel.sec, rel.offset, s + a - p),
        42 => {
            // PREL31: bits30:0 = S+A-P, preserve bit31
            let sec = rel.sec;
            let cur = word_at(r, oi, sec, rel.offset);
            let v = ((s + a - p) as u32) & 0x7fffffff;
            put_word_at(r, oi, sec, rel.offset, (cur & 0x80000000) | v);
        }
        43 => {
            let sec = rel.sec;
            let cur = word_at(r, oi, sec, rel.offset);
            let v = ((s + a) & 0xffff) as u32;
            let mut nw = set_bits(cur, 16, 4, (v >> 12) & 0xf);
            nw = set_bits(nw, 0, 12, v & 0xfff);
            put_word_at(r, oi, sec, rel.offset, nw);
        }
        44 => {
            let sec = rel.sec;
            let cur = word_at(r, oi, sec, rel.offset);
            let v = (((s + a) >> 16) & 0xffff) as u32;
            let mut nw = set_bits(cur, 16, 4, (v >> 12) & 0xf);
            nw = set_bits(nw, 0, 12, v & 0xfff);
            put_word_at(r, oi, sec, rel.offset, nw);
        }
        28 | 29 => {
            let sec = rel.sec;
            let cur = word_at(r, oi, sec, rel.offset);
            // A is extracted from the imm24 field (REL)
            let cur_imm = (cur & 0xffffff) as i32;
            let a_field = ((cur_imm << 8) >> 8) as i64 * 4;
            // REL: addend already extracted from the field (passed via `a`
            // only for RELA; for REL the field extraction above is the
            // addend, and `a` holds the raw word - do not add it again).
            let v = if rel.rela { s + a - p } else { s + a_field - p };
            let mut nw = set_bits(cur, 0, 24, ((v >> 2) as u32) & 0xffffff);
            // BLX immediate: H bit at bit24 when cond==1111 and bits27:25==101
            if (cur >> 28) == 0xf && ((cur >> 25) & 0x7) == 0b101 {
                nw = set_bits(nw, 24, 1, ((v >> 1) & 1) as u32);
            }
            put_word_at(r, oi, sec, rel.offset, nw);
        }
        _ => {
            let _ = sym;
            return Err(format!("unsupported arm relocation type {}", rel.typ));
        }
    }
    Ok(())
}

fn hi20_of(v: i64) -> u32 {
    (((v as u64).wrapping_add(0x800) >> 12) & 0xfffff) as u32
}
fn lo12_of(v: i64) -> u32 {
    ((v as u64) & 0xfff) as u32
}

fn apply_riscv(
    r: &mut Resolver,
    oi: usize,
    rel: &RReloc,
    sym: &OSym,
    s: i64,
    a: i64,
    p: i64,
) -> Result<(), String> {
    let sec = rel.sec;
    let off = rel.offset;
    match rel.typ {
        1 => wr32(r, oi, rel.sec, rel.offset, s + a),
        2 => wr64(r, oi, rel.sec, rel.offset, s + a),
        16 => {
            // BRANCH
            let v = (s + a - p) as u32;
            let cur = word_at(r, oi, sec, off);
            let mut nw = set_bits(cur, 31, 1, (v >> 12) & 1);
            nw = set_bits(nw, 25, 6, (v >> 5) & 0x3f);
            nw = set_bits(nw, 8, 4, (v >> 1) & 0xf);
            nw = set_bits(nw, 7, 1, (v >> 11) & 1);
            put_word_at(r, oi, sec, off, nw);
        }
        17 => {
            let v = (s + a - p) as u32;
            let cur = word_at(r, oi, sec, off);
            let mut nw = set_bits(cur, 31, 1, (v >> 20) & 1);
            nw = set_bits(nw, 21, 10, (v >> 1) & 0x3ff);
            nw = set_bits(nw, 20, 1, (v >> 11) & 1);
            nw = set_bits(nw, 12, 8, (v >> 12) & 0xff);
            put_word_at(r, oi, sec, off, nw);
        }
        18 | 19 => {
            // CALL pair at P (auipc) and P+4 (jalr)
            let v = s + a - p;
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 12, 20, hi20_of(v)));
            let cur2 = word_at(r, oi, sec, off + 4);
            put_word_at(r, oi, sec, off + 4, set_bits(cur2, 20, 12, lo12_of(v)));
        }
        20 => {
            // GOT_HI20
            let slot = r.got_slot(oi, sym, false)?;
            let v = slot as i64 + a - p;
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 12, 20, hi20_of(v)));
        }
        23 => {
            let v = s + a - p;
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 12, 20, hi20_of(v)));
        }
        24 => {
            // PCREL_LO12_I: S is the partner hi20 instruction address.
            // Find the hi20 reloc at S to learn its target.
            let partner = s; // vaddr of hi20 insn
            let hi_imm = {
                let cur = word_at(r, oi, sec, off - 4);
                let _ = cur;
                // partner word is in its section at (partner - sec_addr); we
                // stored synthetic symbol value = partner offset in its section;
                // read via the hi reloc search below instead.
                0u32
            };
            let _ = hi_imm;
            // locate hi20 reloc whose place == partner
            let mut target_val: Option<i64> = None;
            let mut partner_imm: u32 = 0;
            for (hoi, o) in r.objs.iter().enumerate() {
                if hoi == oi {
                    // search in all objects (partner is in same object normally)
                }
                for hr in &o.relocs {
                    if hr.typ == 23 || hr.typ == 20 {
                        let hp = r.sec_addr(hoi, hr.sec) + hr.in_sec_offset(o, hr);
                        if hp == partner as u64 {
                            let hs = r.sym_value(hoi, hr.sym)?;
                            target_val = Some(hs + hr.addend);
                            partner_imm = word_at(r, hoi, hr.sec, hr.offset) >> 12;
                        }
                    }
                }
            }
            let tv = target_val.ok_or("pcrel_lo without matching hi20")?;
            let sext = ((partner_imm << 12) as i32) >> 12_i64;
            let page_base = (partner & !0xfff) + ((sext as i64) << 12);
            let lo = (tv - page_base) as u32 & 0xfff;
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 20, 12, lo));
        }
        26 => {
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 12, 20, hi20_of(s + a)));
        }
        27 | 28 => {
            let cur = word_at(r, oi, sec, off);
            put_word_at(r, oi, sec, off, set_bits(cur, 20, 12, lo12_of(s + a)));
        }
        51 => {}
        t => return Err(format!("unsupported riscv relocation type {}", t)),
    }
    Ok(())
}

trait InSecOff {
    fn in_sec_offset(&self, _obj: &Obj, _rel: &RReloc) -> u64;
}
impl InSecOff for RReloc {
    fn in_sec_offset(&self, _obj: &Obj, _rel: &RReloc) -> u64 {
        self.offset
    }
}
