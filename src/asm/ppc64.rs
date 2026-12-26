// src/asm/ppc64.rs - PowerPC 64-bit Little-Endian (ELFv2 ABI) assembler.
// Encodes fixed 32-bit PowerISA instructions in little-endian byte order.

use crate::asm::{parse_expr, parse_num, Asm, Fix, Kind};

// Relocation types (ELF64 PPC64 ELFv2 ABI)
pub const R_PPC64_ADDR32: u32 = 1;
pub const R_PPC64_ADDR16_LO: u32 = 4;
pub const R_PPC64_ADDR16_HI: u32 = 5;
pub const R_PPC64_ADDR16_HA: u32 = 6;
pub const R_PPC64_REL24: u32 = 10;
pub const R_PPC64_REL14: u32 = 11;
pub const R_PPC64_REL32: u32 = 26;
pub const R_PPC64_ADDR64: u32 = 38;

fn reg(s: &str) -> Result<u32, String> {
    let t = s
        .trim()
        .trim_start_matches('r')
        .trim_start_matches('f')
        .trim_start_matches('$');
    let n: u32 = t
        .parse()
        .map_err(|_| format!("ppc64: bad register '{}'", s))?;
    if n >= 32 {
        return Err(format!("ppc64: register out of range '{}'", s));
    }
    Ok(n)
}

fn imm(s: &str) -> Result<i64, String> {
    parse_num(s.trim()).ok_or_else(|| format!("ppc64: bad immediate '{}'", s))
}

/// Parse `disp(base)` -> `(disp_str, base_reg)`.
fn mem_op(s: &str) -> Result<(&str, u32), String> {
    let s = s.trim();
    let open = s
        .find('(')
        .ok_or_else(|| format!("ppc64: expected disp(reg), got '{}'", s))?;
    let close = s
        .rfind(')')
        .ok_or_else(|| format!("ppc64: missing ')' in '{}'", s))?;
    let disp = s[..open].trim();
    let base = reg(&s[open + 1..close])?;
    Ok((disp, base))
}

// D-form: opcd[0:5] | rt[6:10] | ra[11:15] | d[16:31]
fn enc_d(opcd: u32, rt: u32, ra: u32, d: i32) -> u32 {
    (opcd << 26) | ((rt & 31) << 21) | ((ra & 31) << 16) | ((d as u32) & 0xffff)
}

// DS-form: opcd[0:5] | rt[6:10] | ra[11:15] | ds[16:29] | xo[30:31]
fn enc_ds(opcd: u32, rt: u32, ra: u32, d: i32, xo: u32) -> u32 {
    (opcd << 26) | ((rt & 31) << 21) | ((ra & 31) << 16) | ((d as u32) & 0xfffc) | (xo & 3)
}

// X-form: opcd[0:5] | rs[6:10] | ra[11:15] | rb[16:20] | xo[21:30] | rc[31]
fn enc_x(opcd: u32, rs: u32, ra: u32, rb: u32, xo: u32, rc: u32) -> u32 {
    (opcd << 26)
        | ((rs & 31) << 21)
        | ((ra & 31) << 16)
        | ((rb & 31) << 11)
        | ((xo & 0x3ff) << 1)
        | (rc & 1)
}

// XO-form: opcd[0:5] | rt[6:10] | ra[11:15] | rb[16:20] | oe[21] | xo[22:30] | rc[31]
fn enc_xo(opcd: u32, rt: u32, ra: u32, rb: u32, xo: u32, rc: u32) -> u32 {
    (opcd << 26)
        | ((rt & 31) << 21)
        | ((ra & 31) << 16)
        | ((rb & 31) << 11)
        | ((xo & 0x1ff) << 1)
        | (rc & 1)
}

// A-form (FP): opcd[0:5] | frt[6:10] | fra[11:15] | frb[16:20] | frc[21:25] | xo[26:30] | rc[31]
fn enc_a(opcd: u32, frt: u32, fra: u32, frb: u32, frc: u32, xo: u32) -> u32 {
    (opcd << 26)
        | ((frt & 31) << 21)
        | ((fra & 31) << 16)
        | ((frb & 31) << 11)
        | ((frc & 31) << 6)
        | ((xo & 31) << 1)
}

// B-form: opcd[0:5] | bo[6:10] | bi[11:15] | bd[16:29] | aa[30] | lk[31]
fn enc_b(bo: u32, bi: u32, bd: i32, lk: u32) -> u32 {
    (16 << 26) | ((bo & 31) << 21) | ((bi & 31) << 16) | ((bd as u32) & 0xfffc) | (lk & 1)
}

fn emit_w(a: &mut Asm, w: u32) {
    a.emit(&w.to_le_bytes());
}

fn emit_sym_fix(a: &mut Asm, sym: String, add: i64, kind: Kind, bits: u8, aux: u64) {
    let off = a.off();
    let f = a.fix(off, off, 0, bits as u32, kind, sym, add, aux);
    a.add_fix(f);
}

pub fn encode(a: &mut Asm, mn: &str, ops: &[String], _line: &str) -> Result<(), String> {
    let mn = mn.to_ascii_lowercase();
    let w = match mn.as_str() {
        "nop" => 0x6000_0000, // ori 0,0,0
        "blr" => 0x4e80_0020,
        "bctr" => 0x4e80_0420,
        "bctrl" => 0x4e80_0421,
        "trap" => 0x7fe0_0008, // tw 31, 0, 0
        "sync" => 0x7c00_04ac,
        "lwsync" => 0x7c20_04ac,
        "isync" => 0x4c00_012c,
        "sc" => 0x4400_0002,

        "mr" => {
            let (rt, rs) = (reg(&ops[0])?, reg(&ops[1])?);
            enc_x(31, rs, rt, rs, 444, 0) // or rt, rs, rs
        }
        "li" => {
            let rt = reg(&ops[0])?;
            let v = imm(&ops[1])? as i32;
            enc_d(14, rt, 0, v) // addi rt, 0, v
        }
        "lis" => {
            let rt = reg(&ops[0])?;
            let s = ops[1].trim();
            if let Some(sym) = s.strip_suffix("@ha") {
                let off = a.off();
                let w = enc_d(15, rt, 0, 0);
                emit_w(a, w);
                let f = a.fix(
                    off,
                    off,
                    0,
                    16,
                    Kind::Abs32,
                    sym.to_string(),
                    0,
                    R_PPC64_ADDR16_HA as u64,
                );
                a.add_fix(f);
                return Ok(());
            }
            if let Some(sym) = s.strip_suffix("@h") {
                let off = a.off();
                let w = enc_d(15, rt, 0, 0);
                emit_w(a, w);
                let f = a.fix(
                    off,
                    off,
                    0,
                    16,
                    Kind::Abs32,
                    sym.to_string(),
                    0,
                    R_PPC64_ADDR16_HI as u64,
                );
                a.add_fix(f);
                return Ok(());
            }
            let v = imm(s)? as i32;
            enc_d(15, rt, 0, v) // addis rt, 0, v
        }
        "mflr" => enc_x(31, reg(&ops[0])?, 8, 0, 339, 0),
        "mtlr" => enc_x(31, reg(&ops[0])?, 8, 0, 467, 0),
        "mfctr" => enc_x(31, reg(&ops[0])?, 9, 0, 339, 0),
        "mtctr" => enc_x(31, reg(&ops[0])?, 9, 0, 467, 0),
        "mfcr" => enc_x(31, reg(&ops[0])?, 0, 0, 19, 0),

        "addi" => {
            let (rt, ra) = (reg(&ops[0])?, reg(&ops[1])?);
            let s = ops[2].trim();
            if let Some(sym) = s.strip_suffix("@l") {
                let off = a.off();
                let w = enc_d(14, rt, ra, 0);
                emit_w(a, w);
                let f = a.fix(
                    off,
                    off,
                    0,
                    16,
                    Kind::Abs32,
                    sym.to_string(),
                    0,
                    R_PPC64_ADDR16_LO as u64,
                );
                a.add_fix(f);
                return Ok(());
            }
            enc_d(14, rt, ra, imm(s)? as i32)
        }
        "addis" => enc_d(15, reg(&ops[0])?, reg(&ops[1])?, imm(&ops[2])? as i32),
        "ori" => enc_d(24, reg(&ops[0])?, reg(&ops[1])?, imm(&ops[2])? as i32),
        "oris" => enc_d(25, reg(&ops[0])?, reg(&ops[1])?, imm(&ops[2])? as i32),
        "xori" => enc_d(26, reg(&ops[0])?, reg(&ops[1])?, imm(&ops[2])? as i32),
        "andi." => enc_d(28, reg(&ops[0])?, reg(&ops[1])?, imm(&ops[2])? as i32),

        "add" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 266, 0),
        "subf" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 40, 0),
        "neg" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, 0, 104, 0),
        "mullw" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 235, 0),
        "mulld" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 233, 0),
        "divw" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 491, 0),
        "divwu" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 459, 0),
        "divd" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 489, 0),
        "divdu" => enc_xo(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 457, 0),

        "and" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 28, 0),
        "or" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 444, 0),
        "xor" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 316, 0),
        "nor" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 124, 0),
        "slw" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 24, 0),
        "srw" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 536, 0),
        "sraw" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 792, 0),
        "sld" => {
            // Support either `sld rt, rs, rb` or `sld rt, rs, 32` (encode as rldicr)
            let (rt, rs) = (reg(&ops[0])?, reg(&ops[1])?);
            if let Some(sh) = parse_num(ops[2].trim()) {
                let sh = (sh as u32) & 63;
                let me = 63 - sh;
                (30 << 26)
                    | ((rs & 31) << 21)
                    | ((rt & 31) << 16)
                    | ((sh & 31) << 11)
                    | ((me & 31) << 6)
                    | (((me >> 5) & 1) << 5)
                    | (1 << 2)
                    | (((sh >> 5) & 1) << 1)
            } else {
                enc_x(31, rs, rt, reg(&ops[2])?, 27, 0)
            }
        }
        "srd" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 539, 0),
        "srad" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, reg(&ops[2])?, 794, 0),
        "extsb" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 954, 0),
        "extsh" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 922, 0),
        "extsw" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 986, 0),
        "cntlzw" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 26, 0),
        "cntlzd" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 58, 0),

        // Compares (CR0..CR7)
        "cmpw" => enc_x(31, reg(&ops[0])? << 2, reg(&ops[1])?, reg(&ops[2])?, 0, 0),
        "cmplw" => enc_x(31, reg(&ops[0])? << 2, reg(&ops[1])?, reg(&ops[2])?, 32, 0),
        "cmpd" => enc_x(
            31,
            (reg(&ops[0])? << 2) | 1,
            reg(&ops[1])?,
            reg(&ops[2])?,
            0,
            0,
        ),
        "cmpld" => enc_x(
            31,
            (reg(&ops[0])? << 2) | 1,
            reg(&ops[1])?,
            reg(&ops[2])?,
            32,
            0,
        ),
        "cmpwi" => enc_d(11, reg(&ops[0])? << 2, reg(&ops[1])?, imm(&ops[2])? as i32),
        "cmplwi" => enc_d(10, reg(&ops[0])? << 2, reg(&ops[1])?, imm(&ops[2])? as i32),
        "cmpdi" => enc_d(
            11,
            (reg(&ops[0])? << 2) | 1,
            reg(&ops[1])?,
            imm(&ops[2])? as i32,
        ),
        "cmpldi" => enc_d(
            10,
            (reg(&ops[0])? << 2) | 1,
            reg(&ops[1])?,
            imm(&ops[2])? as i32,
        ),

        // Loads / stores
        "lbz" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(34, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "lhz" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(40, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "lha" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(42, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "lwz" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(32, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "lwa" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_ds(58, reg(&ops[0])?, b, imm(d)? as i32, 2)
        }
        "ld" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_ds(58, reg(&ops[0])?, b, imm(d)? as i32, 0)
        }
        "stb" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(38, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "sth" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(44, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "stw" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(36, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "std" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_ds(62, reg(&ops[0])?, b, imm(d)? as i32, 0)
        }
        "stdu" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_ds(62, reg(&ops[0])?, b, imm(d)? as i32, 1)
        }

        "lbzx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 87, 0),
        "lhzx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 279, 0),
        "lhax" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 343, 0),
        "lwzx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 23, 0),
        "lwax" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 341, 0),
        "ldx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 21, 0),
        "stbx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 215, 0),
        "sthx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 407, 0),
        "stwx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 151, 0),
        "stdx" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 149, 0),
        "stdux" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 181, 0),

        // Floating-point
        "lfs" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(48, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "lfd" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(50, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "stfs" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(52, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "stfd" => {
            let (d, b) = mem_op(&ops[1])?;
            enc_d(54, reg(&ops[0])?, b, imm(d)? as i32)
        }
        "fmr" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 72, 0),
        "fneg" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 40, 0),
        "frsp" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 12, 0),
        "fcfid" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 846, 0),
        "fcfidu" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 974, 0),
        "fctidz" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 815, 0),
        "fctiduz" => enc_x(63, reg(&ops[0])?, 0, reg(&ops[1])?, 943, 0),
        "fadd" => enc_a(63, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 21),
        "fsub" => enc_a(63, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 20),
        "fmul" => enc_a(63, reg(&ops[0])?, reg(&ops[1])?, 0, reg(&ops[2])?, 25),
        "fdiv" => enc_a(63, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 18),
        "fadds" => enc_a(59, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 21),
        "fsubs" => enc_a(59, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 20),
        "fmuls" => enc_a(59, reg(&ops[0])?, reg(&ops[1])?, 0, reg(&ops[2])?, 25),
        "fdivs" => enc_a(59, reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 0, 18),
        "fcmpu" => enc_x(63, reg(&ops[0])? << 2, reg(&ops[1])?, reg(&ops[2])?, 0, 0),
        // Power8 direct move between GPR and FPR
        "mtfprd" => enc_x(31, reg(&ops[0])?, reg(&ops[1])?, 0, 179, 0),
        "mffprd" => enc_x(31, reg(&ops[1])?, reg(&ops[0])?, 0, 51, 0),

        // Branches
        "b" | "bl" => {
            let lk = if mn == "bl" { 1u32 } else { 0u32 };
            let e = parse_expr(&ops[0])?;
            let sym = e.sym.ok_or_else(|| format!("ppc64: {} needs label", mn))?;
            emit_sym_fix(a, sym, e.add, Kind::PcRel32, 24, R_PPC64_REL24 as u64);
            (18 << 26) | lk
        }
        "beq" | "bne" | "blt" | "ble" | "bgt" | "bge" => {
            let (bo, bi) = match mn.as_str() {
                "beq" => (12, 2),
                "bne" => (4, 2),
                "blt" => (12, 0),
                "bge" => (4, 0),
                "bgt" => (12, 1),
                "ble" => (4, 1),
                _ => unreachable!(),
            };
            let e = parse_expr(&ops[0])?;
            let sym = e.sym.ok_or_else(|| format!("ppc64: {} needs label", mn))?;
            emit_sym_fix(a, sym, e.add, Kind::PcRel32, 14, R_PPC64_REL14 as u64);
            enc_b(bo, bi, 0, 0)
        }
        other => return Err(format!("ppc64: unsupported instruction '{}'", other)),
    };
    emit_w(a, w);
    Ok(())
}

pub fn patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    let off = f.off as usize;
    let delta = target_off as i64 - f.off as i64 + f.add;
    let mut w = u32::from_le_bytes([
        a.secs[f.sec].data[off],
        a.secs[f.sec].data[off + 1],
        a.secs[f.sec].data[off + 2],
        a.secs[f.sec].data[off + 3],
    ]);
    match f.aux as u32 {
        R_PPC64_REL24 => {
            w = (w & !0x03ff_fffc) | ((delta as u32) & 0x03ff_fffc);
            a.secs[f.sec].data[off..off + 4].copy_from_slice(&w.to_le_bytes());
            Ok(true)
        }
        R_PPC64_REL14 => {
            w = (w & !0x0000_fffc) | ((delta as u32) & 0x0000_fffc);
            a.secs[f.sec].data[off..off + 4].copy_from_slice(&w.to_le_bytes());
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn reloc(f: &Fix) -> (u32, i64) {
    if f.aux != 0 {
        return (f.aux as u32, f.add);
    }
    match (f.kind, f.bits) {
        (Kind::Abs64, _) => (R_PPC64_ADDR64, f.add),
        (Kind::Abs32, _) => (R_PPC64_ADDR32, f.add),
        (Kind::PcRel32, 32) => (R_PPC64_REL32, f.add),
        (Kind::PcRel32, 24) => (R_PPC64_REL24, f.add),
        (Kind::PcRel32, 14) => (R_PPC64_REL14, f.add),
        _ => (0, f.add),
    }
}
