//! Built-in x86-64 dynamic ELF linker (ET_EXEC with PT_INTERP/PT_DYNAMIC/PLT/GOT,
//! and ET_DYN `-shared` libraries). Parses `.so` dynamic symbol tables and GNU ld
//! linker scripts (`GROUP(...)` / `INPUT(...)`) so linking works without `ld` or `lld`.

use crate::backend::Target;
use crate::link::{
    align_up, parse_archive, parse_object, rd16, rd32, rd64, w16, w32, w64, Obj, SHF_ALLOC,
    SHF_EXEC, SHF_TLS, SHF_WRITE, SHN_ABS, SHN_COMMON, SHN_UNDEF, SHT_NOBITS, STB_GLOBAL,
    STB_LOCAL, STB_WEAK,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const SHT_DYNSYM: u32 = 11;
const SHT_HASH: u32 = 5;
const SHT_DYNAMIC: u32 = 6;
const SHT_STRTAB: u32 = 3;
const SHT_RELA: u32 = 4;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_PLTRELSZ: i64 = 2;
const DT_PLTGOT: i64 = 3;
const DT_HASH: i64 = 4;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_STRSZ: i64 = 10;
const DT_SYMENT: i64 = 11;
const DT_SONAME: i64 = 14;
const DT_RPATH: i64 = 15;
const DT_PLTREL: i64 = 20;
const DT_JMPREL: i64 = 23;
const DT_INIT_ARRAY: i64 = 25;
const DT_FINI_ARRAY: i64 = 26;
const DT_INIT_ARRAYSZ: i64 = 27;
const DT_FINI_ARRAYSZ: i64 = 28;
const DT_PREINIT_ARRAY: i64 = 32;
const DT_PREINIT_ARRAYSZ: i64 = 33;

pub struct SharedLib {
    pub soname: String,
    pub exports: HashMap<String, (u8, u64)>, // name -> (stt_type, size)
}

pub enum InputEntry {
    ObjectOrArchive(PathBuf),
    Shared(SharedLib),
}

pub fn expand_link_input(
    path: &Path,
    out: &mut Vec<InputEntry>,
    seen: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(canon.clone()) {
        return Ok(());
    }
    let data = fs::read(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    if data.len() >= 8 && &data[0..8] == b"!<arch>\n" {
        out.push(InputEntry::ObjectOrArchive(path.to_path_buf()));
        return Ok(());
    }
    if data.len() >= 20 && &data[0..4] == b"\x7fELF" {
        let etype = rd16(&data, 16);
        if etype == 3 {
            let slib = parse_shared_object(&data, path)?;
            out.push(InputEntry::Shared(slib));
        } else {
            out.push(InputEntry::ObjectOrArchive(path.to_path_buf()));
        }
        return Ok(());
    }
    // Text linker script (e.g. /usr/lib/x86_64-linux-gnu/libc.so)
    let text = String::from_utf8_lossy(&data);
    if text.contains("GROUP") || text.contains("INPUT") {
        for tok in parse_ld_script_paths(&text) {
            let p = PathBuf::from(&tok);
            let resolved = if p.is_absolute() {
                p
            } else {
                path.parent().unwrap_or_else(|| Path::new(".")).join(p)
            };
            if resolved.exists() {
                expand_link_input(&resolved, out, seen)?;
            }
        }
        return Ok(());
    }
    Err(format!("unsupported linker input {}", path.display()))
}

fn parse_ld_script_paths(text: &str) -> Vec<String> {
    // Strip /* ... */ comments and extract path tokens inside GROUP(...) / INPUT(...)
    let mut cleaned = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            cleaned.push(' ');
            continue;
        }
        cleaned.push(b[i] as char);
        i += 1;
    }
    let mut paths = Vec::new();
    for raw_tok in cleaned.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',')) {
        let t = raw_tok.trim().trim_matches('"');
        if t.is_empty() || matches!(t, "GROUP" | "INPUT" | "AS_NEEDED" | "OUTPUT_FORMAT") {
            continue;
        }
        if t.contains('/') || t.ends_with(".so") || t.contains(".so.") || t.ends_with(".a") {
            paths.push(t.to_string());
        }
    }
    paths
}

fn parse_shared_object(data: &[u8], path: &Path) -> Result<SharedLib, String> {
    if data.len() < 52 || !matches!(data[4], 1 | 2) || data[5] != 1 {
        return Err(format!(
            "{}: only little-endian ELF32/ELF64 .so supported",
            path.display()
        ));
    }
    let is_elf32 = data[4] == 1;
    let shoff = if is_elf32 {
        rd32(data, 32) as usize
    } else {
        rd64(data, 40) as usize
    };
    let shentsize = if is_elf32 { 40usize } else { 64usize };
    let shnum = rd16(data, if is_elf32 { 48 } else { 60 }) as usize;
    let mut dynsym_off = 0usize;
    let mut dynsym_sz = 0usize;
    let mut dynstr_off = 0usize;
    let mut dynstr_sz = 0usize;
    let mut dyn_off = 0usize;
    let mut dyn_sz = 0usize;
    for i in 0..shnum {
        let o = shoff + i * shentsize;
        if o + shentsize > data.len() {
            break;
        }
        let typ = rd32(data, o + 4);
        let (offset, size, link) = if is_elf32 {
            (
                rd32(data, o + 16) as usize,
                rd32(data, o + 20) as usize,
                rd32(data, o + 24) as usize,
            )
        } else {
            (
                rd64(data, o + 24) as usize,
                rd64(data, o + 32) as usize,
                rd32(data, o + 40) as usize,
            )
        };
        if typ == SHT_DYNSYM {
            dynsym_off = offset;
            dynsym_sz = size;
            if link < shnum {
                let lo = shoff + link * shentsize;
                if is_elf32 {
                    dynstr_off = rd32(data, lo + 16) as usize;
                    dynstr_sz = rd32(data, lo + 20) as usize;
                } else {
                    dynstr_off = rd64(data, lo + 24) as usize;
                    dynstr_sz = rd64(data, lo + 32) as usize;
                }
            }
        } else if typ == SHT_DYNAMIC {
            dyn_off = offset;
            dyn_sz = size;
        }
    }
    let get_str = |off: u32| -> String {
        let s = dynstr_off + off as usize;
        let e = (dynstr_off + dynstr_sz).min(data.len());
        if s >= e {
            return String::new();
        }
        let sl = &data[s..e];
        let end = sl.iter().position(|&c| c == 0).unwrap_or(sl.len());
        String::from_utf8_lossy(&sl[..end]).into_owned()
    };
    let mut soname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if dyn_off != 0 && dynstr_sz != 0 {
        let ent = if is_elf32 { 8 } else { 16 };
        let mut p = dyn_off;
        while p + ent <= dyn_off + dyn_sz && p + ent <= data.len() {
            let (tag, val) = if is_elf32 {
                (rd32(data, p) as i32 as i64, rd32(data, p + 4) as u64)
            } else {
                (rd64(data, p) as i64, rd64(data, p + 8))
            };
            if tag == DT_NULL {
                break;
            }
            if tag == DT_SONAME {
                let s = get_str(val as u32);
                if !s.is_empty() {
                    soname = s;
                }
            }
            p += ent;
        }
    }
    let mut exports = HashMap::new();
    if dynsym_off != 0 && dynstr_sz != 0 {
        let symsz = if is_elf32 { 16 } else { 24 };
        let count = dynsym_sz / symsz;
        for i in 0..count {
            let o = dynsym_off + i * symsz;
            if o + symsz > data.len() {
                break;
            }
            let (info, shndx, sz) = if is_elf32 {
                (data[o + 12], rd16(data, o + 14), rd32(data, o + 8) as u64)
            } else {
                (data[o + 4], rd16(data, o + 6), rd64(data, o + 16))
            };
            let bind = info >> 4;
            let stt = info & 0xf;
            if bind != STB_LOCAL && shndx != SHN_UNDEF {
                let name = get_str(rd32(data, o));
                if !name.is_empty() {
                    exports.insert(name, (stt, sz));
                }
            }
        }
    }
    Ok(SharedLib { soname, exports })
}

fn elf_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in name {
        h = (h << 4).wrapping_add(b as u32);
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DSecCat {
    Ro = 0,
    Rx = 1,
    Rw = 2,
}

#[derive(Clone)]
struct DOutSec {
    name: String,
    typ: u32,
    flags: u64,
    align: u64,
    data: Vec<u8>,
    size: u64,
    vaddr: u64,
    file_off: u64,
    cat: DSecCat,
    is_tls: bool,
}

pub fn link_dynamic(
    inputs: &[InputEntry],
    target: Target,
    shared: bool,
    interp: Option<&str>,
    soname: Option<&str>,
    rpaths: &[String],
) -> Result<Vec<u8>, String> {
    let (e_machine, r_jump_slot, r_glob_dat, r_relative, abs64_typ): (u16, u64, u64, u64, u32) =
        match target {
            Target::X86_64 => (62, 7, 6, 8, 1),
            Target::Aarch64 => (183, 1026, 1025, 1027, 257),
            Target::RiscV64 => (243, 5, 6, 3, 2),
            Target::LoongArch64 => (258, 5, 6, 3, 2),
            Target::Ppc64 => (21, 21, 20, 22, 38),
            Target::Arm => (40, 22, 21, 23, 2),
            Target::X86 => (3, 7, 6, 8, 1),
        };
    let mut objs: Vec<Obj> = Vec::new();
    let mut archives: Vec<(Vec<crate::link::Member>, HashMap<String, usize>, Vec<bool>)> =
        Vec::new();
    let mut shared_libs: Vec<SharedLib> = Vec::new();
    let mut undefined: HashMap<String, bool> = HashMap::new();

    let load_obj = |obj: Obj, objs: &mut Vec<Obj>, undefined: &mut HashMap<String, bool>| {
        for s in &obj.syms {
            if s.bind != STB_LOCAL && !s.name.is_empty() {
                if s.shndx == SHN_UNDEF {
                    let is_weak = s.bind == STB_WEAK;
                    undefined
                        .entry(s.name.clone())
                        .and_modify(|w| *w &= is_weak)
                        .or_insert(is_weak);
                } else {
                    undefined.remove(&s.name);
                }
            }
        }
        objs.push(obj);
    };

    for inp in inputs {
        match inp {
            InputEntry::Shared(sl) => {
                shared_libs.push(SharedLib {
                    soname: sl.soname.clone(),
                    exports: sl.exports.clone(),
                });
            }
            InputEntry::ObjectOrArchive(p) => {
                let data =
                    fs::read(p).map_err(|e| format!("cannot read {}: {}", p.display(), e))?;
                if data.len() >= 8 && &data[0..8] == b"!<arch>\n" {
                    let members = parse_archive(&data)?;
                    let mut index: HashMap<String, usize> = HashMap::new();
                    for (mi, m) in members.iter().enumerate() {
                        if let Ok(o) = parse_object(&m.data) {
                            for s in &o.syms {
                                if s.bind != STB_LOCAL && s.shndx != SHN_UNDEF && !s.name.is_empty()
                                {
                                    index.entry(s.name.clone()).or_insert(mi);
                                }
                            }
                        }
                    }
                    let used = vec![false; members.len()];
                    archives.push((members, index, used));
                } else {
                    let obj = parse_object(&data)?;
                    load_obj(obj, &mut objs, &mut undefined);
                }
            }
        }
    }

    // Pull needed members from static archives
    loop {
        let mut pulled = false;
        for ai in 0..archives.len() {
            let names: Vec<String> = undefined
                .iter()
                .filter(|(_, &w)| !w)
                .map(|(n, _)| n.clone())
                .collect();
            for name in names {
                if let Some(mi) = archives[ai].1.get(&name).copied() {
                    if archives[ai].2[mi] {
                        continue;
                    }
                    archives[ai].2[mi] = true;
                    let mdata = archives[ai].0[mi].data.clone();
                    if let Ok(o) = parse_object(&mdata) {
                        load_obj(o, &mut objs, &mut undefined);
                        pulled = true;
                    }
                }
            }
        }
        if !pulled {
            break;
        }
    }

    if objs.is_empty() {
        return Err("no object files to link".into());
    }

    // Resolve local/static definitions across objects
    let mut defs: HashMap<String, (usize, usize)> = HashMap::new();
    let mut commons: HashMap<String, (u64, u64)> = HashMap::new();
    for (oi, o) in objs.iter().enumerate() {
        for (si, s) in o.syms.iter().enumerate() {
            if s.bind == STB_LOCAL || s.name.is_empty() {
                continue;
            }
            if s.shndx == SHN_COMMON {
                let e = commons.entry(s.name.clone()).or_insert((0, 0));
                e.0 = e.0.max(s.value);
                e.1 = e.1.max(s.size);
                continue;
            }
            if s.shndx != SHN_UNDEF {
                match defs.get(&s.name) {
                    None => {
                        defs.insert(s.name.clone(), (oi, si));
                    }
                    Some(&(po, ps)) => {
                        if s.bind == STB_GLOBAL && objs[po].syms[ps].bind == STB_GLOBAL {
                            return Err(format!("multiple definition of {}", s.name));
                        }
                        if s.bind == STB_GLOBAL {
                            defs.insert(s.name.clone(), (oi, si));
                        }
                    }
                }
            }
        }
    }

    // Collect shared library exports
    let mut dyn_exports: HashMap<String, (u8, u64)> = HashMap::new();
    let mut needed_sonames: Vec<String> = Vec::new();
    let mut seen_so: HashSet<String> = HashSet::new();
    for sl in &shared_libs {
        if !sl.soname.is_empty() && seen_so.insert(sl.soname.clone()) {
            needed_sonames.push(sl.soname.clone());
        }
        for (k, &v) in &sl.exports {
            dyn_exports.entry(k.clone()).or_insert(v);
        }
    }

    // Scan relocations for dynamic imports (PLT & GOT)
    let mut plt_syms: Vec<String> = Vec::new();
    let mut plt_idx: HashMap<String, usize> = HashMap::new();
    let mut got_syms: Vec<String> = Vec::new();
    let mut got_idx: HashMap<String, usize> = HashMap::new();
    for (oi, o) in objs.iter().enumerate() {
        for r in &o.relocs {
            let s = &o.syms[r.sym];
            if s.shndx == SHN_UNDEF
                && s.bind == STB_WEAK
                && !defs.contains_key(&s.name)
                && !dyn_exports.contains_key(&s.name)
            {
                continue;
            }
            if matches!(r.typ, 9 | 41 | 42 | 3) && !s.name.is_empty() {
                if !got_idx.contains_key(&s.name) {
                    got_idx.insert(s.name.clone(), got_syms.len());
                    got_syms.push(s.name.clone());
                }
                continue;
            }
            if s.name.is_empty()
                || s.shndx != SHN_UNDEF
                || defs.contains_key(&s.name)
                || commons.contains_key(&s.name)
            {
                continue;
            }
            if matches!(
                s.name.as_str(),
                "__init_array_start"
                    | "__init_array_end"
                    | "__fini_array_start"
                    | "__fini_array_end"
                    | "__preinit_array_start"
                    | "__preinit_array_end"
            ) {
                continue;
            }
            if matches!(r.typ, 2 | 4) {
                if !plt_idx.contains_key(&s.name) {
                    plt_idx.insert(s.name.clone(), plt_syms.len());
                    plt_syms.push(s.name.clone());
                }
            } else if r.typ == 1 && !shared {
                // Direct 64-bit pointer reference to a dynamic symbol -> GOT or PLT
                if !plt_idx.contains_key(&s.name) {
                    plt_idx.insert(s.name.clone(), plt_syms.len());
                    plt_syms.push(s.name.clone());
                }
            }
        }
        let _ = oi;
    }

    // Build .dynstr, .dynsym, .hash
    let mut dynstr: Vec<u8> = vec![0];
    let mut add_str = |s: &str| -> u32 {
        let off = dynstr.len() as u32;
        dynstr.extend_from_slice(s.as_bytes());
        dynstr.push(0);
        off
    };
    let needed_offs: Vec<u32> = needed_sonames.iter().map(|s| add_str(s)).collect();
    let soname_off = soname.map(&mut add_str);
    let rpath_joined = if rpaths.is_empty() {
        None
    } else {
        Some(rpaths.join(":"))
    };
    let rpath_off = rpath_joined.as_deref().map(&mut add_str);

    // dynsym[0] = null, then plt_syms, then got_syms, then (if shared) exported defs
    let mut dynsym_entries: Vec<(u32, u8, u16, u64, u64)> = vec![(0, 0, 0, 0, 0)];
    let mut dynsym_name_map: HashMap<String, usize> = HashMap::new();
    let mut dynsym_raw_names: Vec<String> = vec![String::new()];

    for name in plt_syms.iter().chain(got_syms.iter()) {
        if dynsym_name_map.contains_key(name)
            || defs.contains_key(name)
            || commons.contains_key(name)
        {
            continue;
        }
        let idx = dynsym_entries.len();
        dynsym_name_map.insert(name.clone(), idx);
        dynsym_raw_names.push(name.clone());
        let noff = add_str(name);
        let stt = dyn_exports.get(name).map(|x| x.0).unwrap_or(2); // STT_FUNC=2
        let info = (STB_GLOBAL << 4) | (stt & 0xf);
        dynsym_entries.push((noff, info, 0, 0, 0));
    }

    let mut export_list: Vec<(String, usize, usize)> = Vec::new();
    if shared {
        let mut names: Vec<String> = defs.keys().cloned().collect();
        names.sort();
        for n in names {
            let (oi, si) = defs[&n];
            if dynsym_name_map.contains_key(&n) {
                continue;
            }
            let idx = dynsym_entries.len();
            dynsym_name_map.insert(n.clone(), idx);
            dynsym_raw_names.push(n.clone());
            export_list.push((n.clone(), oi, si));
            let noff = add_str(&n);
            let sym = &objs[oi].syms[si];
            let info = (sym.bind << 4) | 2;
            dynsym_entries.push((noff, info, 1, 0, sym.size));
        }
    }

    // SysV .hash
    let nchain = dynsym_entries.len() as u32;
    let nbucket = nchain.max(1);
    let mut buckets = vec![0u32; nbucket as usize];
    let mut chains = vec![0u32; nchain as usize];
    for i in 1..dynsym_entries.len() {
        let h = elf_hash(dynsym_raw_names[i].as_bytes()) % nbucket;
        chains[i] = buckets[h as usize];
        buckets[h as usize] = i as u32;
    }
    let mut hash_bytes = Vec::new();
    w32(&mut hash_bytes, nbucket);
    w32(&mut hash_bytes, nchain);
    for b in buckets {
        w32(&mut hash_bytes, b);
    }
    for c in chains {
        w32(&mut hash_bytes, c);
    }

    // Merge object sections into DOutSec
    let mut out_secs: Vec<DOutSec> = Vec::new();
    let mut sec_map: HashMap<(usize, usize), (usize, u64)> = HashMap::new(); // (oi, si) -> (out_idx, offset_in_out)
    let mut merged_idx: HashMap<String, usize> = HashMap::new();
    for (oi, o) in objs.iter().enumerate() {
        for (si, s) in o.secs.iter().enumerate() {
            if s.flags & SHF_ALLOC == 0 {
                continue;
            }
            let is_tls = s.flags & SHF_TLS != 0;
            let cat = if s.flags & SHF_EXEC != 0 {
                DSecCat::Rx
            } else if s.flags & SHF_WRITE != 0 || is_tls {
                DSecCat::Rw
            } else {
                DSecCat::Ro
            };
            let canonical_name = if s.name.starts_with(".init_array") {
                ".init_array".to_string()
            } else if s.name.starts_with(".fini_array") {
                ".fini_array".to_string()
            } else if s.name.starts_with(".preinit_array") {
                ".preinit_array".to_string()
            } else {
                s.name.clone()
            };
            if let Some(&idx) = merged_idx.get(&canonical_name) {
                let os = &mut out_secs[idx];
                let al = s.align.max(1);
                if al > os.align {
                    os.align = al;
                }
                let off = align_up(os.size, al);
                if os.typ != SHT_NOBITS {
                    os.data.resize(off as usize, 0);
                    os.data.extend_from_slice(&s.data);
                }
                os.size = off + s.size;
                sec_map.insert((oi, si), (idx, off));
            } else {
                let idx = out_secs.len();
                merged_idx.insert(canonical_name.clone(), idx);
                out_secs.push(DOutSec {
                    name: canonical_name,
                    typ: s.typ,
                    flags: s.flags,
                    align: s.align.max(1),
                    data: if s.typ == SHT_NOBITS {
                        Vec::new()
                    } else {
                        s.data.clone()
                    },
                    size: s.size,
                    vaddr: 0,
                    file_off: 0,
                    cat,
                    is_tls,
                });
                sec_map.insert((oi, si), (idx, 0));
            }
        }
    }

    // Add commons to .bss
    let mut common_off: HashMap<String, (usize, u64)> = HashMap::new();
    if !commons.is_empty() {
        let bss_idx = if let Some(&idx) = merged_idx.get(".bss") {
            idx
        } else {
            let idx = out_secs.len();
            merged_idx.insert(".bss".into(), idx);
            out_secs.push(DOutSec {
                name: ".bss".into(),
                typ: SHT_NOBITS,
                flags: SHF_ALLOC | SHF_WRITE,
                align: 16,
                data: Vec::new(),
                size: 0,
                vaddr: 0,
                file_off: 0,
                cat: DSecCat::Rw,
                is_tls: false,
            });
            idx
        };
        let mut names: Vec<String> = commons.keys().cloned().collect();
        names.sort();
        for n in names {
            let (al, sz) = commons[&n];
            let os = &mut out_secs[bss_idx];
            let off = align_up(os.size, al.max(1));
            os.size = off + sz;
            common_off.insert(n, (bss_idx, off));
        }
    }

    // Add synthetic dynamic sections
    let interp_bytes = interp.map(|s| {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    });
    let interp_idx = if !shared {
        interp_bytes.as_ref().map(|b| {
            let idx = out_secs.len();
            out_secs.push(DOutSec {
                name: ".interp".into(),
                typ: 1,
                flags: SHF_ALLOC,
                align: 1,
                data: b.clone(),
                size: b.len() as u64,
                vaddr: 0,
                file_off: 0,
                cat: DSecCat::Ro,
                is_tls: false,
            });
            idx
        })
    } else {
        None
    };

    let hash_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".hash".into(),
        typ: SHT_HASH,
        flags: SHF_ALLOC,
        align: 4,
        data: hash_bytes.clone(),
        size: hash_bytes.len() as u64,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Ro,
        is_tls: false,
    });

    let dynsym_idx = out_secs.len();
    let dynsym_sz = (dynsym_entries.len() * 24) as u64;
    out_secs.push(DOutSec {
        name: ".dynsym".into(),
        typ: SHT_DYNSYM,
        flags: SHF_ALLOC,
        align: 8,
        data: vec![0; dynsym_sz as usize],
        size: dynsym_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Ro,
        is_tls: false,
    });

    let dynstr_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".dynstr".into(),
        typ: SHT_STRTAB,
        flags: SHF_ALLOC,
        align: 1,
        data: dynstr.clone(),
        size: dynstr.len() as u64,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Ro,
        is_tls: false,
    });

    let rela_plt_sz = (plt_syms.len() * 24) as u64;
    let rela_plt_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".rela.plt".into(),
        typ: SHT_RELA,
        flags: SHF_ALLOC,
        align: 8,
        data: vec![0; rela_plt_sz as usize],
        size: rela_plt_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Ro,
        is_tls: false,
    });

    // Count relative relocs if shared
    let mut rel_count = 0usize;
    if shared {
        for o in &objs {
            for r in &o.relocs {
                if r.typ == abs64_typ
                    && out_secs[sec_map[&(oi_of(&objs, o), r.sec)].0].flags & SHF_ALLOC != 0
                {
                    let s = &o.syms[r.sym];
                    if s.shndx != SHN_UNDEF || defs.contains_key(&s.name) {
                        rel_count += 1;
                    }
                }
            }
        }
    }
    let rela_dyn_sz = ((got_syms.len() + rel_count) * 24) as u64;
    let rela_dyn_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".rela.dyn".into(),
        typ: SHT_RELA,
        flags: SHF_ALLOC,
        align: 8,
        data: vec![0; rela_dyn_sz as usize],
        size: rela_dyn_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Ro,
        is_tls: false,
    });

    let plt_sz = if plt_syms.is_empty() {
        0
    } else {
        16 + (plt_syms.len() as u64) * 16
    };
    let plt_sec_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".plt".into(),
        typ: 1,
        flags: SHF_ALLOC | SHF_EXEC,
        align: 16,
        data: vec![0x90; plt_sz as usize],
        size: plt_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Rx,
        is_tls: false,
    });

    let got_plt_sz = (3 + plt_syms.len()) as u64 * 8;
    let got_plt_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".got.plt".into(),
        typ: 1,
        flags: SHF_ALLOC | SHF_WRITE,
        align: 8,
        data: vec![0; got_plt_sz as usize],
        size: got_plt_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Rw,
        is_tls: false,
    });

    let got_sz = (got_syms.len() as u64) * 8;
    let got_sec_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".got".into(),
        typ: 1,
        flags: SHF_ALLOC | SHF_WRITE,
        align: 8,
        data: vec![0; got_sz as usize],
        size: got_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Rw,
        is_tls: false,
    });

    // Reserve .dynamic entries
    let mut dyn_entry_count = 12
        + needed_offs.len()
        + usize::from(soname_off.is_some())
        + usize::from(rpath_off.is_some());
    if merged_idx.contains_key(".init_array") {
        dyn_entry_count += 2;
    }
    if merged_idx.contains_key(".fini_array") {
        dyn_entry_count += 2;
    }
    if merged_idx.contains_key(".preinit_array") {
        dyn_entry_count += 2;
    }
    let dyn_sz = (dyn_entry_count * 16) as u64;
    let dynamic_idx = out_secs.len();
    out_secs.push(DOutSec {
        name: ".dynamic".into(),
        typ: SHT_DYNAMIC,
        flags: SHF_ALLOC | SHF_WRITE,
        align: 8,
        data: vec![0; dyn_sz as usize],
        size: dyn_sz,
        vaddr: 0,
        file_off: 0,
        cat: DSecCat::Rw,
        is_tls: false,
    });

    // Order sections: RO (with .interp first!), RX, RW (with NOBITS .bss/.tbss last!)
    let mut order: Vec<usize> = (0..out_secs.len()).collect();
    order.sort_by_key(|&i| {
        let os = &out_secs[i];
        let sub = if os.name == ".interp" {
            0
        } else if os.typ == SHT_NOBITS {
            3
        } else if os.is_tls {
            1
        } else {
            2
        };
        (os.cat, sub, i)
    });

    let base: u64 = if shared { 0 } else { 0x400000 };
    let page: u64 = 0x1000;
    let has_tls = out_secs.iter().any(|o| o.is_tls);
    let phnum: u64 = 5 + u64::from(interp_idx.is_some()) + u64::from(has_tls);
    let headers_sz = 64 + phnum * 56;

    let mut cur_vaddr = base + headers_sz;
    let mut cur_off = headers_sz;
    let mut prev_cat: Option<DSecCat> = None;
    let mut tls_base = 0u64;
    let mut tls_file_end = 0u64;
    let mut tls_mem_end = 0u64;

    for &idx in &order {
        let os = &mut out_secs[idx];
        if let Some(pc) = prev_cat {
            if pc != os.cat {
                cur_off = align_up(cur_off, page);
                cur_vaddr = align_up(cur_vaddr, page);
            }
        }
        prev_cat = Some(os.cat);
        let al = os.align.max(1);
        cur_vaddr = align_up(cur_vaddr, al);
        if os.typ != SHT_NOBITS {
            cur_off = align_up(cur_off, al);
            // Keep vaddr % page == file_off % page
            let rem_v = cur_vaddr % page;
            let rem_f = cur_off % page;
            if rem_v != rem_f {
                cur_vaddr += (rem_f + page - rem_v) % page;
            }
        }
        os.vaddr = cur_vaddr;
        os.file_off = cur_off;
        if os.is_tls {
            if tls_base == 0 {
                tls_base = os.vaddr;
            }
            if os.typ != SHT_NOBITS {
                tls_file_end = os.vaddr + os.size;
            }
            tls_mem_end = os.vaddr + os.size;
        }
        cur_vaddr += os.size;
        if os.typ != SHT_NOBITS {
            cur_off += os.size;
        }
    }
    let file_total = cur_off as usize;

    // Helper closures for symbol resolution
    let sec_vaddrs: Vec<(u64, u64)> = out_secs.iter().map(|o| (o.vaddr, o.size)).collect();
    let tls_align = out_secs
        .iter()
        .filter(|o| o.is_tls)
        .map(|o| o.align)
        .max()
        .unwrap_or(1);
    let sec_addr = |oi: usize, si: usize| -> u64 {
        let (oidx, off) = sec_map[&(oi, si)];
        sec_vaddrs[oidx].0 + off
    };
    let synth_addr = |name: &str| -> Option<u64> {
        let target_sec = match name {
            "__init_array_start" | "__init_array_end" => ".init_array",
            "__fini_array_start" | "__fini_array_end" => ".fini_array",
            "__preinit_array_start" | "__preinit_array_end" => ".preinit_array",
            _ => return None,
        };
        if let Some(&idx) = merged_idx.get(target_sec) {
            let (va, sz) = sec_vaddrs[idx];
            Some(if name.ends_with("_end") { va + sz } else { va })
        } else {
            Some(0)
        }
    };

    // Populate .dynsym with resolved export vaddrs if shared
    if shared {
        for (n, oi, si) in &export_list {
            let idx = dynsym_name_map[n];
            let s = &objs[*oi].syms[*si];
            let v = if s.shndx == SHN_ABS {
                s.value
            } else {
                sec_addr(*oi, s.shndx as usize) + s.value
            };
            dynsym_entries[idx].3 = v;
        }
    }
    let mut dynsym_bytes = Vec::with_capacity(dynsym_sz as usize);
    for &(noff, info, shndx, val, sz) in &dynsym_entries {
        w32(&mut dynsym_bytes, noff);
        dynsym_bytes.push(info);
        dynsym_bytes.push(0);
        w16(&mut dynsym_bytes, shndx);
        w64(&mut dynsym_bytes, val);
        w64(&mut dynsym_bytes, sz);
    }
    out_secs[dynsym_idx].data = dynsym_bytes;

    // Populate .plt, .got.plt, .rela.plt
    let plt_vaddr = out_secs[plt_sec_idx].vaddr;
    let got_plt_vaddr = out_secs[got_plt_idx].vaddr;
    let dyn_vaddr = out_secs[dynamic_idx].vaddr;
    let mut plt = Vec::with_capacity(plt_sz as usize);
    let mut got_plt = Vec::with_capacity(got_plt_sz as usize);
    let mut rela_plt = Vec::with_capacity(rela_plt_sz as usize);
    if !plt_syms.is_empty() {
        match target {
            Target::X86_64 | Target::X86 => {
                let d_push = ((got_plt_vaddr + 8) as i64 - (plt_vaddr + 6) as i64) as i32;
                let d_jmp = ((got_plt_vaddr + 16) as i64 - (plt_vaddr + 12) as i64) as i32;
                plt.extend_from_slice(&[0xff, 0x35]);
                plt.extend_from_slice(&d_push.to_le_bytes());
                plt.extend_from_slice(&[0xff, 0x25]);
                plt.extend_from_slice(&d_jmp.to_le_bytes());
                plt.extend_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
            }
            Target::Aarch64 => {
                for _ in 0..4 {
                    plt.extend_from_slice(&0xd503_201fu32.to_le_bytes());
                }
            }
            Target::RiscV64 => {
                for _ in 0..4 {
                    plt.extend_from_slice(&0x0000_0013u32.to_le_bytes());
                }
            }
            Target::LoongArch64 => {
                for _ in 0..4 {
                    plt.extend_from_slice(&0x0340_0000u32.to_le_bytes());
                }
            }
            Target::Ppc64 | Target::Arm => {
                for _ in 0..4 {
                    plt.extend_from_slice(&0x6000_0000u32.to_le_bytes());
                }
            }
        }

        w64(&mut got_plt, dyn_vaddr);
        w64(&mut got_plt, 0);
        w64(&mut got_plt, 0);

        for (i, name) in plt_syms.iter().enumerate() {
            let entry_vaddr = plt_vaddr + 16 + (i as u64) * 16;
            let got_slot_vaddr = got_plt_vaddr + (3 + i as u64) * 8;
            match target {
                Target::X86_64 | Target::X86 => {
                    let d_slot = (got_slot_vaddr as i64 - (entry_vaddr + 6) as i64) as i32;
                    let d_plt0 = (plt_vaddr as i64 - (entry_vaddr + 16) as i64) as i32;
                    plt.extend_from_slice(&[0xff, 0x25]);
                    plt.extend_from_slice(&d_slot.to_le_bytes());
                    plt.push(0x68);
                    plt.extend_from_slice(&(i as u32).to_le_bytes());
                    plt.push(0xe9);
                    plt.extend_from_slice(&d_plt0.to_le_bytes());
                    w64(&mut got_plt, entry_vaddr + 6);
                }
                Target::Aarch64 => {
                    let pc_pg = (entry_vaddr & !0xfff) as i64;
                    let slot_pg = (got_slot_vaddr & !0xfff) as i64;
                    let imm = ((slot_pg - pc_pg) >> 12) as i32;
                    let lo12 = ((got_slot_vaddr & 0xfff) >> 3) as u32;
                    let adrp: u32 = 0x9000_0010
                        | (((imm as u32) & 0x3) << 29)
                        | ((((imm as u32) >> 2) & 0x7ffff) << 5);
                    let ldr: u32 = 0xf940_0211 | ((lo12 & 0xfff) << 10);
                    let br: u32 = 0xd61f_0220;
                    let nop: u32 = 0xd503_201f;
                    plt.extend_from_slice(&adrp.to_le_bytes());
                    plt.extend_from_slice(&ldr.to_le_bytes());
                    plt.extend_from_slice(&br.to_le_bytes());
                    plt.extend_from_slice(&nop.to_le_bytes());
                    w64(&mut got_plt, 0);
                }
                Target::RiscV64 => {
                    let delta = got_slot_vaddr as i64 - entry_vaddr as i64;
                    let hi20 = (((delta + 0x800) >> 12) as i32) as u32;
                    let lo12 = (delta as i32 & 0xfff) as u32;
                    let auipc: u32 = (hi20 << 12) | (28 << 7) | 0x17;
                    let ld: u32 = (lo12 << 20) | (28 << 15) | (3 << 12) | (28 << 7) | 0x03;
                    let jalr: u32 = (28 << 15) | 0x67;
                    let nop: u32 = 0x0000_0013;
                    plt.extend_from_slice(&auipc.to_le_bytes());
                    plt.extend_from_slice(&ld.to_le_bytes());
                    plt.extend_from_slice(&jalr.to_le_bytes());
                    plt.extend_from_slice(&nop.to_le_bytes());
                    w64(&mut got_plt, 0);
                }
                Target::LoongArch64 => {
                    let pc_pg = (entry_vaddr & !0xfff) as i64;
                    let slot_pg = (got_slot_vaddr & !0xfff) as i64;
                    let hi20 = (((slot_pg - pc_pg) >> 12) as i32) as u32;
                    let lo12 = (got_slot_vaddr & 0xfff) as u32;
                    let pcala: u32 = 0x1a00_0000 | ((hi20 & 0xfffff) << 5) | 20;
                    let ldd: u32 = 0x28c0_0000 | ((lo12 & 0xfff) << 10) | (20 << 5) | 20;
                    let jirl: u32 = 0x4c00_0000 | (20 << 5);
                    let nop: u32 = 0x0340_0000;
                    plt.extend_from_slice(&pcala.to_le_bytes());
                    plt.extend_from_slice(&ldd.to_le_bytes());
                    plt.extend_from_slice(&jirl.to_le_bytes());
                    plt.extend_from_slice(&nop.to_le_bytes());
                    w64(&mut got_plt, 0);
                }
                Target::Ppc64 | Target::Arm => {
                    for _ in 0..4 {
                        plt.extend_from_slice(&0x6000_0000u32.to_le_bytes());
                    }
                    w64(&mut got_plt, 0);
                }
            }

            let dsym_i = dynsym_name_map[name] as u64;
            w64(&mut rela_plt, got_slot_vaddr);
            w64(&mut rela_plt, (dsym_i << 32) | r_jump_slot);
            w64(&mut rela_plt, 0);
        }
        out_secs[plt_sec_idx].data = plt;
        out_secs[got_plt_idx].data = got_plt;
        out_secs[rela_plt_idx].data = rela_plt;
    }

    // Populate .got and .rela.dyn for GLOB_DAT / local GOT entries
    let got_vaddr = out_secs[got_sec_idx].vaddr;
    let mut got_bytes = vec![0u8; got_sz as usize];
    let mut rela_dyn = Vec::with_capacity(rela_dyn_sz as usize);
    for (i, name) in got_syms.iter().enumerate() {
        let slot_vaddr = got_vaddr + (i as u64) * 8;
        if let Some(&(doi, dsi)) = defs.get(name) {
            let ds = &objs[doi].syms[dsi];
            let v = if ds.shndx == SHN_ABS {
                ds.value
            } else {
                sec_addr(doi, ds.shndx as usize) + ds.value
            };
            got_bytes[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
            if shared && ds.shndx != SHN_ABS {
                w64(&mut rela_dyn, slot_vaddr);
                w64(&mut rela_dyn, r_relative);
                w64(&mut rela_dyn, v);
            }
        } else if let Some(&(bidx, boff)) = common_off.get(name) {
            let v = sec_vaddrs[bidx].0 + boff;
            got_bytes[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
            if shared {
                w64(&mut rela_dyn, slot_vaddr);
                w64(&mut rela_dyn, r_relative);
                w64(&mut rela_dyn, v);
            }
        } else if let Some(&dsym_i) = dynsym_name_map.get(name) {
            w64(&mut rela_dyn, slot_vaddr);
            w64(&mut rela_dyn, ((dsym_i as u64) << 32) | r_glob_dat);
            w64(&mut rela_dyn, 0);
        }
    }
    out_secs[got_sec_idx].data = got_bytes;

    // Apply static & dynamic relocations across objects
    for (oi, o) in objs.iter().enumerate() {
        for r in &o.relocs {
            let Some(&(oidx, base_off)) = sec_map.get(&(oi, r.sec)) else {
                continue;
            };
            let off = (base_off + r.offset) as usize;
            let p = (out_secs[oidx].vaddr + off as u64) as i64;
            let sym = &o.syms[r.sym];
            let resolved_local = if sym.shndx == SHN_UNDEF {
                if let Some(&(doi, dsi)) = defs.get(&sym.name) {
                    let ds = &objs[doi].syms[dsi];
                    Some(if ds.shndx == SHN_ABS {
                        ds.value as i64
                    } else {
                        (sec_addr(doi, ds.shndx as usize) + ds.value) as i64
                    })
                } else if let Some(&(bidx, boff)) = common_off.get(&sym.name) {
                    Some((out_secs[bidx].vaddr + boff) as i64)
                } else if let Some(sa) = synth_addr(&sym.name) {
                    Some(sa as i64)
                } else if sym.bind == STB_WEAK
                    && !plt_idx.contains_key(&sym.name)
                    && !got_idx.contains_key(&sym.name)
                {
                    Some(0)
                } else {
                    None
                }
            } else if sym.shndx == SHN_ABS {
                Some(sym.value as i64)
            } else if sym.shndx == SHN_COMMON {
                Some((out_secs[common_off[&sym.name].0].vaddr + common_off[&sym.name].1) as i64)
            } else {
                Some((sec_addr(oi, sym.shndx as usize) + sym.value) as i64)
            };

            let target_val = if let Some(v) = resolved_local {
                if shared && r.typ == abs64_typ && sym.shndx != SHN_ABS && v != 0 {
                    w64(&mut rela_dyn, p as u64);
                    w64(&mut rela_dyn, r_relative);
                    w64(&mut rela_dyn, (v + r.addend) as u64);
                }
                v
            } else if let Some(&pi) = plt_idx.get(&sym.name) {
                (plt_vaddr + 16 + (pi as u64) * 16) as i64
            } else if let Some(&gi) = got_idx.get(&sym.name) {
                (got_vaddr + (gi as u64) * 8) as i64
            } else if sym.bind == STB_WEAK {
                0
            } else {
                return Err(format!("undefined symbol: {}", sym.name));
            };

            let sec_data = &mut out_secs[oidx].data;
            if sec_data.len() < off + 8 {
                sec_data.resize(off + 8, 0);
            }
            match r.typ {
                1 => {
                    let v = (target_val + r.addend) as u64;
                    sec_data[off..off + 8].copy_from_slice(&v.to_le_bytes());
                }
                2 | 4 => {
                    let v = (target_val + r.addend - p) as i32;
                    sec_data[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                24 => {
                    let v = (target_val + r.addend - p) as u64;
                    sec_data[off..off + 8].copy_from_slice(&v.to_le_bytes());
                }
                9 | 41 | 42 => {
                    let slot = if let Some(&gi) = got_idx.get(&sym.name) {
                        (got_vaddr + (gi as u64) * 8) as i64
                    } else {
                        target_val
                    };
                    let v = (slot + r.addend - p) as i32;
                    sec_data[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                10 | 11 => {
                    let v = (target_val + r.addend) as u32;
                    sec_data[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                23 => {
                    // TPOFF32
                    let mem_sz = align_up(tls_mem_end - tls_base, tls_align);
                    let tp_off = target_val - (tls_base as i64 + mem_sz as i64);
                    let v = (tp_off + r.addend) as i32;
                    sec_data[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                _ => {
                    // Target-specific relocations (AArch64 / RISC-V / LoongArch64 / PPC64 / ARM / i386)
                    let s = target_val + r.addend;
                    match (target, r.typ) {
                        (Target::Aarch64, 257)
                        | (Target::RiscV64, 2)
                        | (Target::LoongArch64, 2)
                        | (Target::Ppc64, 38) => {
                            sec_data[off..off + 8].copy_from_slice(&(s as u64).to_le_bytes());
                        }
                        (Target::Aarch64, 282 | 283) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let imm26 = (((s - p) >> 2) as u32) & 0x03ff_ffff;
                            sec_data[off..off + 4]
                                .copy_from_slice(&((insn & 0xfc00_0000) | imm26).to_le_bytes());
                        }
                        (Target::Aarch64, 275) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let imm = (((s & !0xfff) - (p & !0xfff)) >> 12) as i32 as u32;
                            let patched = (insn & 0x9f00_001f)
                                | ((imm & 0x3) << 29)
                                | (((imm >> 2) & 0x7ffff) << 5);
                            sec_data[off..off + 4].copy_from_slice(&patched.to_le_bytes());
                        }
                        (Target::Aarch64, 277) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let patched = (insn & 0xffc0_03ff) | (((s as u32) & 0xfff) << 10);
                            sec_data[off..off + 4].copy_from_slice(&patched.to_le_bytes());
                        }
                        (Target::Aarch64, 286) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let patched =
                                (insn & 0xffc0_03ff) | ((((s as u32) & 0xfff) >> 3) << 10);
                            sec_data[off..off + 4].copy_from_slice(&patched.to_le_bytes());
                        }
                        (Target::RiscV64, 18 | 19) => {
                            let delta = s - p;
                            let hi20 = (((delta + 0x800) >> 12) as i32 as u32) << 12;
                            let lo12 = ((delta as i32 & 0xfff) as u32) << 20;
                            let w0 = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let w1 = u32::from_le_bytes(
                                sec_data[off + 4..off + 8].try_into().unwrap_or([0; 4]),
                            );
                            sec_data[off..off + 4]
                                .copy_from_slice(&((w0 & 0xfff) | hi20).to_le_bytes());
                            sec_data[off + 4..off + 8]
                                .copy_from_slice(&((w1 & 0x000f_ffff) | lo12).to_le_bytes());
                        }
                        (Target::LoongArch64, 21) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let imm = ((s - p) >> 2) as i32 as u32;
                            let patched = (insn & 0xfc00_0000)
                                | ((imm & 0xffff) << 10)
                                | ((imm >> 16) & 0x3ff);
                            sec_data[off..off + 4].copy_from_slice(&patched.to_le_bytes());
                        }
                        (Target::Arm, 2) | (Target::X86, 1) => {
                            sec_data[off..off + 4].copy_from_slice(&(s as u32).to_le_bytes());
                        }
                        (Target::X86, 2 | 4) => {
                            sec_data[off..off + 4].copy_from_slice(&((s - p) as i32).to_le_bytes());
                        }
                        (Target::Ppc64, 10) => {
                            let insn = u32::from_le_bytes(
                                sec_data[off..off + 4].try_into().unwrap_or([0; 4]),
                            );
                            let li = ((s - p) as i32 as u32) & 0x03ff_fffc;
                            sec_data[off..off + 4]
                                .copy_from_slice(&((insn & 0xfc00_0003) | li).to_le_bytes());
                        }
                        _ => {
                            return Err(format!("unsupported {:?} dynamic reloc {}", target, r.typ))
                        }
                    }
                }
            }
        }
    }
    out_secs[rela_dyn_idx].data = rela_dyn;

    // Populate .dynamic
    let mut dyn_bytes = Vec::with_capacity(dyn_sz as usize);
    let mut push_dyn = |tag: i64, val: u64| {
        w64(&mut dyn_bytes, tag as u64);
        w64(&mut dyn_bytes, val);
    };
    for &noff in &needed_offs {
        push_dyn(DT_NEEDED, noff as u64);
    }
    if let Some(so) = soname_off {
        push_dyn(DT_SONAME, so as u64);
    }
    if let Some(rp) = rpath_off {
        push_dyn(DT_RPATH, rp as u64);
    }
    push_dyn(DT_HASH, out_secs[hash_idx].vaddr);
    push_dyn(DT_STRTAB, out_secs[dynstr_idx].vaddr);
    push_dyn(DT_SYMTAB, out_secs[dynsym_idx].vaddr);
    push_dyn(DT_STRSZ, dynstr.len() as u64);
    push_dyn(DT_SYMENT, 24);
    push_dyn(DT_PLTGOT, got_plt_vaddr);
    push_dyn(DT_PLTREL, DT_RELA as u64);
    push_dyn(DT_PLTRELSZ, rela_plt_sz);
    push_dyn(DT_JMPREL, out_secs[rela_plt_idx].vaddr);
    push_dyn(DT_RELA, out_secs[rela_dyn_idx].vaddr);
    push_dyn(DT_RELASZ, out_secs[rela_dyn_idx].data.len() as u64);
    push_dyn(DT_RELAENT, 24);
    if let Some(&ia) = merged_idx.get(".init_array") {
        push_dyn(DT_INIT_ARRAY, out_secs[ia].vaddr);
        push_dyn(DT_INIT_ARRAYSZ, out_secs[ia].size);
    }
    if let Some(&fa) = merged_idx.get(".fini_array") {
        push_dyn(DT_FINI_ARRAY, out_secs[fa].vaddr);
        push_dyn(DT_FINI_ARRAYSZ, out_secs[fa].size);
    }
    if let Some(&pa) = merged_idx.get(".preinit_array") {
        push_dyn(DT_PREINIT_ARRAY, out_secs[pa].vaddr);
        push_dyn(DT_PREINIT_ARRAYSZ, out_secs[pa].size);
    }
    push_dyn(DT_NULL, 0);
    dyn_bytes.resize(dyn_sz as usize, 0);
    out_secs[dynamic_idx].data = dyn_bytes;

    // Entry point
    let entry_vaddr = if shared {
        0
    } else if let Some(&(doi, dsi)) = defs.get("_start") {
        let ds = &objs[doi].syms[dsi];
        sec_addr(doi, ds.shndx as usize) + ds.value
    } else {
        return Err("undefined entry symbol: _start".into());
    };

    // Assemble final ELF image
    let mut out = vec![0u8; file_total];
    // ELF64 header
    out[0..4].copy_from_slice(b"\x7fELF");
    out[4] = 2;
    out[5] = 1;
    out[6] = 1;
    let etype: u16 = if shared { 3 } else { 2 };
    out[16..18].copy_from_slice(&etype.to_le_bytes());
    out[18..20].copy_from_slice(&e_machine.to_le_bytes());
    out[20..24].copy_from_slice(&1u32.to_le_bytes());
    out[24..32].copy_from_slice(&entry_vaddr.to_le_bytes());
    out[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    out[52..54].copy_from_slice(&64u16.to_le_bytes());
    out[54..56].copy_from_slice(&56u16.to_le_bytes());
    out[56..58].copy_from_slice(&(phnum as u16).to_le_bytes());

    // Compute PT_LOAD bounds per category
    let mut cat_bounds: [(u64, u64, u64, u64); 3] = [(u64::MAX, 0, u64::MAX, 0); 3];
    cat_bounds[0] = (base, headers_sz, 0, headers_sz); // RO starts at file offset 0 / vaddr base
    for &idx in &order {
        let os = &out_secs[idx];
        let c = os.cat as usize;
        if cat_bounds[c].0 == u64::MAX {
            cat_bounds[c].0 = os.vaddr;
            cat_bounds[c].2 = os.file_off;
        }
        cat_bounds[c].1 = cat_bounds[c].1.max(os.vaddr + os.size);
        if os.typ != SHT_NOBITS {
            cat_bounds[c].3 = cat_bounds[c].3.max(os.file_off + os.size);
        }
    }

    let mut ph = Vec::new();
    let push_ph = |ph: &mut Vec<u8>,
                   typ: u32,
                   flags: u32,
                   off: u64,
                   vaddr: u64,
                   filesz: u64,
                   memsz: u64,
                   align: u64| {
        w32(ph, typ);
        w32(ph, flags);
        w64(ph, off);
        w64(ph, vaddr);
        w64(ph, vaddr);
        w64(ph, filesz);
        w64(ph, memsz);
        w64(ph, align);
    };
    push_ph(&mut ph, 6, 4, 64, base + 64, phnum * 56, phnum * 56, 8); // PT_PHDR
    if let Some(ii) = interp_idx {
        let os = &out_secs[ii];
        push_ph(&mut ph, 3, 4, os.file_off, os.vaddr, os.size, os.size, 1); // PT_INTERP
    }
    for (ci, pf) in [(0usize, 4u32), (1usize, 5u32), (2usize, 6u32)] {
        let (v0, v1, f0, f1) = cat_bounds[ci];
        if v0 == u64::MAX {
            push_ph(&mut ph, 1, pf, 0, base, 0, 0, page);
        } else {
            push_ph(
                &mut ph,
                1,
                pf,
                f0,
                v0,
                f1.saturating_sub(f0),
                v1.saturating_sub(v0),
                page,
            );
        }
    }
    let dyn_os = &out_secs[dynamic_idx];
    push_ph(
        &mut ph,
        2,
        6,
        dyn_os.file_off,
        dyn_os.vaddr,
        dyn_os.size,
        dyn_os.size,
        8,
    ); // PT_DYNAMIC
    if has_tls {
        let tls_off = out_secs
            .iter()
            .filter(|o| o.is_tls)
            .map(|o| o.file_off)
            .min()
            .unwrap_or(0);
        push_ph(
            &mut ph,
            7,
            4,
            tls_off,
            tls_base,
            tls_file_end.saturating_sub(tls_base),
            tls_mem_end.saturating_sub(tls_base),
            8,
        );
    }
    push_ph(&mut ph, 0x6474e551, 6, 0, 0, 0, 0, 0x10); // PT_GNU_STACK
    out[64..64 + ph.len()].copy_from_slice(&ph);

    for os in &out_secs {
        if os.typ != SHT_NOBITS && !os.data.is_empty() {
            let fo = os.file_off as usize;
            let len = (os.size as usize).min(os.data.len());
            if fo + len <= out.len() {
                out[fo..fo + len].copy_from_slice(&os.data[..len]);
            }
        }
    }
    Ok(out)
}

fn oi_of(objs: &[Obj], o: &Obj) -> usize {
    let ptr = o as *const Obj as usize;
    objs.iter()
        .position(|x| (x as *const Obj as usize) == ptr)
        .unwrap_or(0)
}
