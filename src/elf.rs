// src/elf.rs - minimal ELF relocatable-object writer (32/64-bit).
// Used by the internal assembler (src/asm.rs) to emit .o files directly.

pub const SHT_NULL: u32 = 0;
pub const SHT_PROGBITS: u32 = 1;
pub const SHT_SYMTAB: u32 = 2;
pub const SHT_STRTAB: u32 = 3;
pub const SHT_RELA: u32 = 4;
pub const SHT_NOBITS: u32 = 8;
pub const SHT_REL: u32 = 9;
pub const SHT_INIT_ARRAY: u32 = 14;
pub const SHT_FINI_ARRAY: u32 = 15;

pub const SHF_WRITE: u64 = 0x1;
pub const SHF_ALLOC: u64 = 0x2;
pub const SHF_EXECINSTR: u64 = 0x4;
pub const SHF_MERGE: u64 = 0x10;
pub const SHF_STRINGS: u64 = 0x20;
pub const SHF_TLS: u64 = 0x400;

pub const STB_LOCAL: u8 = 0;
pub const STB_GLOBAL: u8 = 1;
pub const STB_WEAK: u8 = 2;
pub const STT_NOTYPE: u8 = 0;
pub const STT_OBJECT: u8 = 1;
pub const STT_FUNC: u8 = 2;
pub const STT_SECTION: u8 = 3;

pub const EM_386: u16 = 3;
pub const EM_ARM: u16 = 40;
pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;
pub const EM_RISCV: u16 = 243;
pub const EM_PPC64: u16 = 21;
pub const EM_LOONGARCH: u16 = 258;

#[derive(Clone)]
pub struct Section {
    pub name: String,
    pub typ: u32,
    pub flags: u64,
    pub data: Vec<u8>,
    pub align: u64,
    pub entsize: u64,
}

impl Section {
    pub fn new(name: &str, typ: u32, flags: u64) -> Section {
        Section {
            name: name.to_string(),
            typ,
            flags,
            data: Vec::new(),
            align: 1,
            entsize: 0,
        }
    }
    pub fn nobits(&self) -> bool {
        self.typ == SHT_NOBITS
    }
}

#[derive(Clone)]
pub struct Symbol {
    pub name: String,
    pub bind: u8,
    pub typ: u8,
    pub other: u8,
    /// Section index into the `secs` slice passed to `write`, or None (SHN_UNDEF).
    pub sec: Option<usize>,
    pub value: u64,
    pub size: u64,
}

#[derive(Clone)]
pub struct Reloc {
    /// Section index (into `secs`) the relocation applies to.
    pub sec: usize,
    pub offset: u64,
    /// Index into the symbols slice passed to `write` (section symbols are
    /// synthesized by `write`; use `SymRef` via `sym` encoded as below).
    pub sym: SymRef,
    pub typ: u32,
    pub addend: i64,
}

#[derive(Clone, Copy)]
pub enum SymRef {
    /// Index into the user symbols slice.
    Sym(usize),
    /// Section symbol for section idx (into secs slice).
    Section(usize),
}

struct StrTab {
    buf: Vec<u8>,
}
impl StrTab {
    fn new() -> StrTab {
        StrTab { buf: vec![0] }
    }
    fn add(&mut self, s: &str) -> u32 {
        let off = self.buf.len() as u32;
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        off
    }
}

fn align_up(v: u64, a: u64) -> u64 {
    if a <= 1 {
        v
    } else {
        (v + a - 1) & !(a - 1)
    }
}

fn put16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// Serialize a relocatable object. `is64` selects ELF64/ELF32; `rela`
/// selects RELA vs REL relocation sections; `machine` is e_machine;
/// `flags` is e_flags (ARM EABI version for EM_ARM).
pub fn write(
    is64: bool,
    machine: u16,
    flags: u32,
    secs: &[Section],
    syms: &[Symbol],
    relocs: &[Reloc],
    rela: bool,
) -> Vec<u8> {
    // Final section list: 0 = NULL, then user sections, then generated ones.
    struct Out {
        name_off: u32,
        typ: u32,
        flags: u64,
        offset: u64,
        size: u64,
        link: u32,
        info: u32,
        align: u64,
        entsize: u64,
    }
    let nuser = secs.len();
    let first_gen = 1 + nuser as u32; // final index of first generated section
    let symtab_idx = first_gen;
    let strtab_idx = first_gen + 1;
    let _shstrtab_idx = first_gen + 2;
    // One reloc section per user section that has relocs, in section order.
    let mut reloc_secs: Vec<usize> = Vec::new(); // user sec indices with relocs
    for (i, _) in secs.iter().enumerate() {
        if relocs.iter().any(|r| r.sec == i) {
            reloc_secs.push(i);
        }
    }
    let nrel = reloc_secs.len() as u32;
    let total_secs = first_gen + 3 + nrel;

    let ehdr_size: u64 = if is64 { 64 } else { 52 };
    let shdr_size: u64 = if is64 { 64 } else { 40 };
    let mut out: Vec<u8> = vec![0u8; ehdr_size as usize];

    let mut shstr = StrTab::new();
    let mut outs: Vec<Out> = Vec::new();
    outs.push(Out {
        name_off: 0,
        typ: SHT_NULL,
        flags: 0,
        offset: 0,
        size: 0,
        link: 0,
        info: 0,
        align: 0,
        entsize: 0,
    });

    // User sections' contents.
    for s in secs {
        let name_off = shstr.add(&s.name);
        let align = s.align.max(1);
        let off = align_up(out.len() as u64, align);
        out.resize(off as usize, 0);
        let data_off = out.len();
        if !s.nobits() {
            out.extend_from_slice(&s.data);
        }
        outs.push(Out {
            name_off,
            typ: s.typ,
            flags: s.flags,
            offset: if s.nobits() { off } else { data_off as u64 },
            size: s.data.len() as u64,
            link: 0,
            info: 0,
            align,
            entsize: s.entsize,
        });
    }

    // Symbol table: null, section symbols (locals), then user symbols.
    let sym_index = |r: &SymRef| -> u32 {
        match r {
            SymRef::Section(i) => 1 + *i as u32,
            SymRef::Sym(i) => 1 + nuser as u32 + *i as u32,
        }
    };
    let mut strtab = StrTab::new();
    let mut symtab: Vec<u8> = Vec::new();
    let emit_sym = |name_off: u32,
                    info: u8,
                    other: u8,
                    shndx: u16,
                    value: u64,
                    size: u64,
                    buf: &mut Vec<u8>| {
        if is64 {
            put32(buf, name_off);
            buf.push(info);
            buf.push(other);
            put16(buf, shndx);
            put64(buf, value);
            put64(buf, size);
        } else {
            put32(buf, name_off);
            put32(buf, value as u32);
            put32(buf, size as u32);
            buf.push(info);
            buf.push(other);
            put16(buf, shndx);
        }
    };
    emit_sym(0, 0, 0, 0, 0, 0, &mut symtab);
    for i in 0..nuser {
        emit_sym(
            0,
            (STB_LOCAL << 4) | STT_SECTION,
            0,
            (i + 1) as u16,
            0,
            0,
            &mut symtab,
        );
    }
    // Locals (bind == STB_LOCAL at the head of `syms`) precede globals/weaks.
    let mut first_global = (1 + nuser) as u32;
    for s in syms {
        if s.bind == STB_LOCAL {
            first_global += 1;
        } else {
            break;
        }
    }
    for s in syms {
        let name_off = if s.name.is_empty() {
            0
        } else {
            strtab.add(&s.name)
        };
        let shndx = match s.sec {
            None => 0u16,
            Some(i) => (i + 1) as u16,
        };
        emit_sym(
            name_off,
            (s.bind << 4) | s.typ,
            s.other,
            shndx,
            s.value,
            s.size,
            &mut symtab,
        );
    }
    let symtab_off = align_up(out.len() as u64, if is64 { 8 } else { 4 });
    out.resize(symtab_off as usize, 0);
    let symtab_file_off = out.len() as u64;
    out.extend_from_slice(&symtab);
    outs.push(Out {
        name_off: shstr.add(".symtab"),
        typ: SHT_SYMTAB,
        flags: 0,
        offset: symtab_file_off,
        size: symtab.len() as u64,
        link: strtab_idx,
        info: first_global,
        align: if is64 { 8 } else { 4 },
        entsize: if is64 { 24 } else { 16 },
    });

    let strtab_off = out.len() as u64;
    out.extend_from_slice(&strtab.buf);
    outs.push(Out {
        name_off: shstr.add(".strtab"),
        typ: SHT_STRTAB,
        flags: 0,
        offset: strtab_off,
        size: strtab.buf.len() as u64,
        link: 0,
        info: 0,
        align: 1,
        entsize: 0,
    });

    // Relocation sections.
    for &usec in &reloc_secs {
        let mut data: Vec<u8> = Vec::new();
        for r in relocs.iter().filter(|r| r.sec == usec) {
            let si = sym_index(&r.sym);
            if is64 {
                put64(&mut data, r.offset);
                put64(&mut data, ((si as u64) << 32) | r.typ as u64);
                if rela {
                    put64(&mut data, r.addend as u64);
                }
            } else {
                put32(&mut data, r.offset as u32);
                put32(&mut data, (si << 8) | r.typ);
                if rela {
                    put32(&mut data, r.addend as u32);
                }
            }
        }
        let roff = align_up(out.len() as u64, if is64 { 8 } else { 4 });
        out.resize(roff as usize, 0);
        let file_off = out.len() as u64;
        out.extend_from_slice(&data);
        let rname = if rela {
            format!(".rela{}", secs[usec].name)
        } else {
            format!(".rel{}", secs[usec].name)
        };
        outs.push(Out {
            name_off: shstr.add(&rname),
            typ: if rela { SHT_RELA } else { SHT_REL },
            flags: 0,
            offset: file_off,
            size: data.len() as u64,
            link: symtab_idx,
            info: (usec + 1) as u32,
            align: if is64 { 8 } else { 4 },
            entsize: if is64 {
                if rela {
                    24
                } else {
                    16
                }
            } else {
                if rela {
                    12
                } else {
                    8
                }
            },
        });
    }

    // shstrtab contents (names of generated sections were added above;
    // its own name goes last but order in the table does not matter).
    let shstr_self = shstr.add(".shstrtab");
    let shstr_off = out.len() as u64;
    out.extend_from_slice(&shstr.buf);
    outs.push(Out {
        name_off: shstr_self,
        typ: SHT_STRTAB,
        flags: 0,
        offset: shstr_off,
        size: shstr.buf.len() as u64,
        link: 0,
        info: 0,
        align: 1,
        entsize: 0,
    });

    // Section headers.
    let shoff = align_up(out.len() as u64, if is64 { 8 } else { 4 });
    out.resize(shoff as usize, 0);
    for s in &outs {
        if is64 {
            put32(&mut out, s.name_off);
            put32(&mut out, s.typ);
            put64(&mut out, s.flags);
            put64(&mut out, 0); // sh_addr
            put64(&mut out, s.offset);
            put64(&mut out, s.size);
            put32(&mut out, s.link);
            put32(&mut out, s.info);
            put64(&mut out, s.align);
            put64(&mut out, s.entsize);
        } else {
            put32(&mut out, s.name_off);
            put32(&mut out, s.typ);
            put32(&mut out, s.flags as u32);
            put32(&mut out, 0);
            put32(&mut out, s.offset as u32);
            put32(&mut out, s.size as u32);
            put32(&mut out, s.link);
            put32(&mut out, s.info);
            put32(&mut out, s.align as u32);
            put32(&mut out, s.entsize as u32);
        }
    }
    debug_assert_eq!(outs.len() as u32, total_secs);
    let _ = shdr_size;

    // ELF header.
    let mut hdr: Vec<u8> = Vec::new();
    hdr.extend_from_slice(b"\x7fELF");
    hdr.push(if is64 { 2 } else { 1 }); // ELFCLASS64/32
    hdr.push(1); // little-endian
    hdr.push(1); // EV_CURRENT
    hdr.push(0); // SYSV
    hdr.extend_from_slice(&[0u8; 8]);
    put16(&mut hdr, 1); // ET_REL
    put16(&mut hdr, machine);
    put32(&mut hdr, 1); // e_version
    let shstrndx = (total_secs - 1) as u16;
    if is64 {
        put64(&mut hdr, 0);
        put64(&mut hdr, 0);
        put64(&mut hdr, 0);
        put32(&mut hdr, flags);
        put16(&mut hdr, 64); // e_ehsize
        put16(&mut hdr, 0); // e_phentsize
        put16(&mut hdr, 0); // e_phnum
        put16(&mut hdr, 64); // e_shentsize
        put16(&mut hdr, total_secs as u16); // e_shnum
        put16(&mut hdr, shstrndx); // e_shstrndx
    } else {
        put32(&mut hdr, 0);
        put32(&mut hdr, 0);
        put32(&mut hdr, 0);
        put32(&mut hdr, flags);
        put16(&mut hdr, 52);
        put16(&mut hdr, 0);
        put16(&mut hdr, 0);
        put16(&mut hdr, 40);
        put16(&mut hdr, total_secs as u16);
        put16(&mut hdr, shstrndx);
    }
    out[0..hdr.len()].copy_from_slice(&hdr);
    // e_shoff
    let shoff_pos = if is64 { 40 } else { 32 };
    if is64 {
        out[shoff_pos..shoff_pos + 8].copy_from_slice(&shoff.to_le_bytes());
    } else {
        out[shoff_pos..shoff_pos + 4].copy_from_slice(&(shoff as u32).to_le_bytes());
    }
    out
}
