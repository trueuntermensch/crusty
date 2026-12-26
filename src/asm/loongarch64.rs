// src/asm/loongarch64.rs - LoongArch64 (LP64D) instruction encoder for src/asm.rs.

use super::{parse_expr, Asm, Fix, Kind};

fn gpr(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('$');
    match t {
        "zero" | "r0" => Some(0),
        "ra" | "r1" => Some(1),
        "tp" | "r2" => Some(2),
        "sp" | "r3" => Some(3),
        "a0" | "v0" | "r4" => Some(4),
        "a1" | "v1" | "r5" => Some(5),
        "a2" | "r6" => Some(6),
        "a3" | "r7" => Some(7),
        "a4" | "r8" => Some(8),
        "a5" | "r9" => Some(9),
        "a6" | "r10" => Some(10),
        "a7" | "r11" => Some(11),
        "t0" | "r12" => Some(12),
        "t1" | "r13" => Some(13),
        "t2" | "r14" => Some(14),
        "t3" | "r15" => Some(15),
        "t4" | "r16" => Some(16),
        "t5" | "r17" => Some(17),
        "t6" | "r18" => Some(18),
        "t7" | "r19" => Some(19),
        "t8" | "r20" => Some(20),
        "u0" | "r21" => Some(21),
        "fp" | "s9" | "r22" => Some(22),
        "s0" | "r23" => Some(23),
        "s1" | "r24" => Some(24),
        "s2" | "r25" => Some(25),
        "s3" | "r26" => Some(26),
        "s4" | "r27" => Some(27),
        "s5" | "r28" => Some(28),
        "s6" | "r29" => Some(29),
        "s7" | "r30" => Some(30),
        "s8" | "r31" => Some(31),
        _ => None,
    }
}

fn fpr(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('$');
    if let Some(n) = t.strip_prefix("fa").and_then(|x| x.parse::<u32>().ok()) {
        if n < 8 {
            return Some(n);
        }
    }
    if let Some(n) = t.strip_prefix("ft").and_then(|x| x.parse::<u32>().ok()) {
        if n < 16 {
            return Some(8 + n);
        }
    }
    if let Some(n) = t.strip_prefix("fs").and_then(|x| x.parse::<u32>().ok()) {
        if n < 8 {
            return Some(24 + n);
        }
    }
    if let Some(n) = t.strip_prefix('f').and_then(|x| x.parse::<u32>().ok()) {
        if n < 32 {
            return Some(n);
        }
    }
    None
}

fn fcc(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('$');
    t.strip_prefix("fcc")
        .and_then(|x| x.parse::<u32>().ok())
        .filter(|&n| n < 8)
}

fn imm_num(s: &str) -> Result<i64, String> {
    let e = parse_expr(s.trim())?;
    if e.sym.is_some() {
        return Err(format!("expected immediate integer, got '{}'", s));
    }
    Ok(e.add)
}

fn reloc_expr(s: &str, prefix: &str) -> Option<String> {
    let t = s.trim();
    t.strip_prefix(prefix)
        .and_then(|r| r.strip_prefix('('))
        .and_then(|r| r.strip_suffix(')'))
        .map(|x| x.trim().to_string())
}

fn add_sym_fix(a: &mut Asm, kind: Kind, sym: String, add: i64) {
    let off = a.off();
    let f = a.fix(off, off, 0, 32, kind, sym, add, 0);
    a.add_fix(f);
}

fn enc_3r(op: u32, rd: u32, rj: u32, rk: u32) -> u32 {
    op | ((rk & 0x1f) << 10) | ((rj & 0x1f) << 5) | (rd & 0x1f)
}

fn enc_2r(op: u32, rd: u32, rj: u32) -> u32 {
    op | ((rj & 0x1f) << 5) | (rd & 0x1f)
}

fn enc_2ri12(op: u32, rd: u32, rj: u32, imm: i64) -> u32 {
    op | (((imm as u32) & 0xfff) << 10) | ((rj & 0x1f) << 5) | (rd & 0x1f)
}

fn enc_1ri20(op: u32, rd: u32, imm: i64) -> u32 {
    op | (((imm as u32) & 0xfffff) << 5) | (rd & 0x1f)
}

pub fn encode(a: &mut Asm, mn: &str, ops: &[String], line: &str) -> Result<(), String> {
    let reg = |i: usize| -> Result<u32, String> {
        let s = ops
            .get(i)
            .ok_or_else(|| format!("missing operand {}: {}", i, line))?;
        gpr(s).ok_or_else(|| format!("bad loongarch gpr '{}'", s))
    };
    let freg = |i: usize| -> Result<u32, String> {
        let s = ops
            .get(i)
            .ok_or_else(|| format!("missing operand {}: {}", i, line))?;
        fpr(s).ok_or_else(|| format!("bad loongarch fpr '{}'", s))
    };
    let creg = |i: usize| -> Result<u32, String> {
        let s = ops
            .get(i)
            .ok_or_else(|| format!("missing operand {}: {}", i, line))?;
        fcc(s).ok_or_else(|| format!("bad loongarch fcc '{}'", s))
    };

    let w: u32 = match mn {
        "ret" => 0x4c00_0020,
        "move" => enc_3r(0x0015_0000, reg(0)?, reg(1)?, 0),
        "dbar" => {
            let h = imm_num(ops.first().map(String::as_str).unwrap_or("0"))? as u32;
            0x3872_0000 | (h & 0x7fff)
        }
        // 3R integer
        "add.w" => enc_3r(0x0010_0000, reg(0)?, reg(1)?, reg(2)?),
        "add.d" => enc_3r(0x0010_8000, reg(0)?, reg(1)?, reg(2)?),
        "sub.w" => enc_3r(0x0011_0000, reg(0)?, reg(1)?, reg(2)?),
        "sub.d" => enc_3r(0x0011_8000, reg(0)?, reg(1)?, reg(2)?),
        "slt" => enc_3r(0x0012_0000, reg(0)?, reg(1)?, reg(2)?),
        "sltu" => enc_3r(0x0012_8000, reg(0)?, reg(1)?, reg(2)?),
        "nor" => enc_3r(0x0014_0000, reg(0)?, reg(1)?, reg(2)?),
        "and" => enc_3r(0x0014_8000, reg(0)?, reg(1)?, reg(2)?),
        "or" => enc_3r(0x0015_0000, reg(0)?, reg(1)?, reg(2)?),
        "xor" => enc_3r(0x0015_8000, reg(0)?, reg(1)?, reg(2)?),
        "sll.w" => enc_3r(0x0017_0000, reg(0)?, reg(1)?, reg(2)?),
        "srl.w" => enc_3r(0x0017_8000, reg(0)?, reg(1)?, reg(2)?),
        "sra.w" => enc_3r(0x0018_0000, reg(0)?, reg(1)?, reg(2)?),
        "sll.d" => enc_3r(0x0018_8000, reg(0)?, reg(1)?, reg(2)?),
        "srl.d" => enc_3r(0x0019_0000, reg(0)?, reg(1)?, reg(2)?),
        "sra.d" => enc_3r(0x0019_8000, reg(0)?, reg(1)?, reg(2)?),
        "mul.w" => enc_3r(0x001c_0000, reg(0)?, reg(1)?, reg(2)?),
        "mul.d" => enc_3r(0x001d_8000, reg(0)?, reg(1)?, reg(2)?),
        "mulh.du" => enc_3r(0x001e_8000, reg(0)?, reg(1)?, reg(2)?),
        "div.w" => enc_3r(0x0020_0000, reg(0)?, reg(1)?, reg(2)?),
        "mod.w" => enc_3r(0x0020_8000, reg(0)?, reg(1)?, reg(2)?),
        "div.wu" => enc_3r(0x0021_0000, reg(0)?, reg(1)?, reg(2)?),
        "mod.wu" => enc_3r(0x0021_8000, reg(0)?, reg(1)?, reg(2)?),
        "div.d" => enc_3r(0x0022_0000, reg(0)?, reg(1)?, reg(2)?),
        "mod.d" => enc_3r(0x0022_8000, reg(0)?, reg(1)?, reg(2)?),
        "div.du" => enc_3r(0x0023_0000, reg(0)?, reg(1)?, reg(2)?),
        "mod.du" => enc_3r(0x0023_8000, reg(0)?, reg(1)?, reg(2)?),
        "syscall" => {
            let code = ops.first().and_then(|s| imm_num(s).ok()).unwrap_or(0) as u32;
            0x002b_0000 | (code & 0x7fff)
        }
        "break" => {
            let code = ops.first().and_then(|s| imm_num(s).ok()).unwrap_or(0) as u32;
            0x002a_0000 | (code & 0x7fff)
        }
        // 2R integer
        "ext.w.b" => enc_2r(0x0000_5c00, reg(0)?, reg(1)?),
        "ext.w.h" => enc_2r(0x0000_5800, reg(0)?, reg(1)?),
        // shift imm / bitfield
        "slli.d" | "srli.d" | "srai.d" => {
            let op = match mn {
                "slli.d" => 0x0041_0000,
                "srli.d" => 0x0045_0000,
                _ => 0x0049_0000,
            };
            let sh = imm_num(ops.get(2).ok_or("missing shift")?)? as u32;
            op | ((sh & 0x3f) << 10) | (reg(1)? << 5) | reg(0)?
        }
        "bstrpick.d" => {
            let msb = imm_num(ops.get(2).ok_or("missing msb")?)? as u32;
            let lsb = imm_num(ops.get(3).ok_or("missing lsb")?)? as u32;
            0x00c0_0000 | ((msb & 0x3f) << 16) | ((lsb & 0x3f) << 10) | (reg(1)? << 5) | reg(0)?
        }
        // 2RI12 ALU / lu52i.d / loads / stores
        "sltui" | "addi.w" | "addi.d" | "lu52i.d" | "andi" | "ori" | "xori" => {
            let op = match mn {
                "sltui" => 0x0240_0000,
                "addi.w" => 0x0280_0000,
                "addi.d" => 0x02c0_0000,
                "lu52i.d" => 0x0300_0000,
                "andi" => 0x0340_0000,
                "ori" => 0x0380_0000,
                _ => 0x03c0_0000,
            };
            let s2 = ops.get(2).ok_or("missing imm")?;
            if let Some(sym) = reloc_expr(s2, "%pc_lo12") {
                add_sym_fix(a, Kind::LaPcalaLo12, sym, 0);
                enc_2ri12(op, reg(0)?, reg(1)?, 0)
            } else if let Some(sym) = reloc_expr(s2, "%got_pc_lo12") {
                add_sym_fix(a, Kind::LaGotLo12, sym, 0);
                enc_2ri12(op, reg(0)?, reg(1)?, 0)
            } else {
                enc_2ri12(op, reg(0)?, reg(1)?, imm_num(s2)?)
            }
        }
        "ld.b" | "ld.h" | "ld.w" | "ld.d" | "ld.bu" | "ld.hu" | "ld.wu" | "st.b" | "st.h"
        | "st.w" | "st.d" => {
            let op = match mn {
                "ld.b" => 0x2800_0000,
                "ld.h" => 0x2840_0000,
                "ld.w" => 0x2880_0000,
                "ld.d" => 0x28c0_0000,
                "st.b" => 0x2900_0000,
                "st.h" => 0x2940_0000,
                "st.w" => 0x2980_0000,
                "st.d" => 0x29c0_0000,
                "ld.bu" => 0x2a00_0000,
                "ld.hu" => 0x2a40_0000,
                _ => 0x2a80_0000,
            };
            let s2 = ops.get(2).ok_or("missing offset")?;
            if let Some(sym) = reloc_expr(s2, "%got_pc_lo12") {
                add_sym_fix(a, Kind::LaGotLo12, sym, 0);
                enc_2ri12(op, reg(0)?, reg(1)?, 0)
            } else {
                enc_2ri12(op, reg(0)?, reg(1)?, imm_num(s2)?)
            }
        }
        "fld.s" | "fst.s" | "fld.d" | "fst.d" => {
            let op = match mn {
                "fld.s" => 0x2b00_0000,
                "fst.s" => 0x2b40_0000,
                "fld.d" => 0x2b80_0000,
                _ => 0x2bc0_0000,
            };
            enc_2ri12(
                op,
                freg(0)?,
                reg(1)?,
                imm_num(ops.get(2).ok_or("missing offset")?)?,
            )
        }
        "ll.w" | "sc.w" | "ll.d" | "sc.d" => {
            let op = match mn {
                "ll.w" => 0x2000_0000,
                "sc.w" => 0x2100_0000,
                "ll.d" => 0x2200_0000,
                _ => 0x2300_0000,
            };
            let off = imm_num(ops.get(2).ok_or("missing offset")?)? >> 2;
            op | (((off as u32) & 0x3fff) << 10) | (reg(1)? << 5) | reg(0)?
        }
        // 1RI20
        "lu12i.w" | "lu32i.d" => {
            let op = if mn == "lu12i.w" {
                0x1400_0000
            } else {
                0x1600_0000
            };
            enc_1ri20(op, reg(0)?, imm_num(ops.get(1).ok_or("missing imm20")?)?)
        }
        "pcalau12i" => {
            let s1 = ops.get(1).ok_or("missing pcalau12i imm")?;
            if let Some(sym) = reloc_expr(s1, "%pc_hi20") {
                add_sym_fix(a, Kind::LaPcalaHi20, sym, 0);
                enc_1ri20(0x1a00_0000, reg(0)?, 0)
            } else if let Some(sym) = reloc_expr(s1, "%got_pc_hi20") {
                add_sym_fix(a, Kind::LaGotHi20, sym, 0);
                enc_1ri20(0x1a00_0000, reg(0)?, 0)
            } else if let Some(sym) = reloc_expr(s1, "%gd_pc_hi20") {
                add_sym_fix(a, Kind::LaTlsGdHi20, sym, 0);
                enc_1ri20(0x1a00_0000, reg(0)?, 0)
            } else {
                enc_1ri20(0x1a00_0000, reg(0)?, imm_num(s1)?)
            }
        }
        // FP 3R & 2R
        "fadd.s" => enc_3r(0x0100_8000, freg(0)?, freg(1)?, freg(2)?),
        "fadd.d" => enc_3r(0x0101_0000, freg(0)?, freg(1)?, freg(2)?),
        "fsub.s" => enc_3r(0x0102_8000, freg(0)?, freg(1)?, freg(2)?),
        "fsub.d" => enc_3r(0x0103_0000, freg(0)?, freg(1)?, freg(2)?),
        "fmul.s" => enc_3r(0x0104_8000, freg(0)?, freg(1)?, freg(2)?),
        "fmul.d" => enc_3r(0x0105_0000, freg(0)?, freg(1)?, freg(2)?),
        "fdiv.s" => enc_3r(0x0106_8000, freg(0)?, freg(1)?, freg(2)?),
        "fdiv.d" => enc_3r(0x0107_0000, freg(0)?, freg(1)?, freg(2)?),
        "fneg.s" => enc_2r(0x0114_1400, freg(0)?, freg(1)?),
        "fneg.d" => enc_2r(0x0114_1800, freg(0)?, freg(1)?),
        "fcvt.s.d" => enc_2r(0x0119_1800, freg(0)?, freg(1)?),
        "fcvt.d.s" => enc_2r(0x0119_2400, freg(0)?, freg(1)?),
        "ffint.s.w" => enc_2r(0x011d_1000, freg(0)?, freg(1)?),
        "ffint.s.l" => enc_2r(0x011d_1800, freg(0)?, freg(1)?),
        "ffint.d.w" => enc_2r(0x011d_2000, freg(0)?, freg(1)?),
        "ffint.d.l" => enc_2r(0x011d_2800, freg(0)?, freg(1)?),
        "ftintrz.w.s" => enc_2r(0x011a_8400, freg(0)?, freg(1)?),
        "ftintrz.l.s" => enc_2r(0x011a_a400, freg(0)?, freg(1)?),
        "ftintrz.w.d" => enc_2r(0x011a_8800, freg(0)?, freg(1)?),
        "ftintrz.l.d" => enc_2r(0x011a_a800, freg(0)?, freg(1)?),
        "movgr2fr.w" => enc_2r(0x0114_a400, freg(0)?, reg(1)?),
        "movgr2fr.d" => enc_2r(0x0114_a800, freg(0)?, reg(1)?),
        "movfr2gr.s" => enc_2r(0x0114_b400, reg(0)?, freg(1)?),
        "movfr2gr.d" => enc_2r(0x0114_b800, reg(0)?, freg(1)?),
        "movcf2gr" => enc_2r(0x0114_dc00, reg(0)?, creg(1)?),
        "fcmp.ceq.s" | "fcmp.clt.s" | "fcmp.cle.s" | "fcmp.ceq.d" | "fcmp.clt.d" | "fcmp.cle.d" => {
            let op = match mn {
                "fcmp.ceq.s" => 0x0c12_0000,
                "fcmp.clt.s" => 0x0c11_0000,
                "fcmp.cle.s" => 0x0c13_0000,
                "fcmp.ceq.d" => 0x0c22_0000,
                "fcmp.clt.d" => 0x0c21_0000,
                _ => 0x0c23_0000,
            };
            op | (freg(2)? << 10) | (freg(1)? << 5) | creg(0)?
        }
        // Branches / jumps
        "b" | "bl" => {
            let op = if mn == "b" { 0x5000_0000 } else { 0x5400_0000 };
            let e = parse_expr(ops.first().ok_or("missing branch target")?)?;
            if let Some(sym) = e.sym {
                add_sym_fix(a, Kind::LaB26, sym, e.add);
            }
            op
        }
        "jirl" => {
            let off = imm_num(ops.get(2).ok_or("missing jirl offset")?)? >> 2;
            0x4c00_0000 | (((off as u32) & 0xffff) << 10) | (reg(1)? << 5) | reg(0)?
        }
        "beq" | "bne" | "blt" | "bge" | "bltu" | "bgeu" => {
            let op = match mn {
                "beq" => 0x5800_0000,
                "bne" => 0x5c00_0000,
                "blt" => 0x6000_0000,
                "bge" => 0x6400_0000,
                "bltu" => 0x6800_0000,
                _ => 0x6c00_0000,
            };
            let e = parse_expr(ops.get(2).ok_or("missing branch target")?)?;
            if let Some(sym) = e.sym {
                add_sym_fix(a, Kind::LaB16, sym, e.add);
            }
            op | (reg(0)? << 5) | reg(1)?
        }
        "bceqz" | "bcnez" => {
            let op = if mn == "bceqz" {
                0x4800_0000
            } else {
                0x4800_0100
            };
            let e = parse_expr(ops.get(1).ok_or("missing branch target")?)?;
            if let Some(sym) = e.sym {
                add_sym_fix(a, Kind::LaB21, sym, e.add);
            }
            op | (creg(0)? << 5)
        }
        _ => return Err(format!("unsupported loongarch64 insn: {}", line)),
    };
    a.emit(&w.to_le_bytes());
    Ok(())
}

pub fn patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    let off = f.off as usize;
    let rel = (target_off as i64) - (f.off as i64);
    let mut w = u32::from_le_bytes(a.secs[f.sec].data[off..off + 4].try_into().unwrap());
    match f.kind {
        Kind::LaB26 => {
            let d = (rel >> 2) as u32;
            let lo16 = d & 0xffff;
            let hi10 = (d >> 16) & 0x3ff;
            w = (w & 0xfc00_0000) | (lo16 << 10) | hi10;
        }
        Kind::LaB16 => {
            let d = ((rel >> 2) as u32) & 0xffff;
            w = (w & 0xfc00_03ff) | (d << 10);
        }
        Kind::LaB21 => {
            let d = (rel >> 2) as u32;
            let lo16 = d & 0xffff;
            let hi5 = (d >> 16) & 0x1f;
            w = (w & 0xfc00_03e0) | (lo16 << 10) | hi5;
        }
        _ => return Ok(false),
    }
    a.secs[f.sec].data[off..off + 4].copy_from_slice(&w.to_le_bytes());
    Ok(true)
}

pub fn reloc(f: &Fix) -> (u32, i64) {
    let typ = match f.kind {
        Kind::Abs32 => 1,        // R_LARCH_32
        Kind::Abs64 => 2,        // R_LARCH_64
        Kind::PcRel32 => 99,     // R_LARCH_32_PCREL
        Kind::LaB26 => 66,       // R_LARCH_B26
        Kind::LaPcalaHi20 => 71, // R_LARCH_PCALA_HI20
        Kind::LaPcalaLo12 => 72, // R_LARCH_PCALA_LO12
        Kind::LaGotHi20 => 75,   // R_LARCH_GOT_PC_HI20
        Kind::LaGotLo12 => 76,   // R_LARCH_GOT_PC_LO12
        Kind::LaTlsGdHi20 => 97, // R_LARCH_TLS_GD_PC_HI20
        _ => 0,
    };
    (typ, f.add)
}
