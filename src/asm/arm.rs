// src/asm/arm.rs - ARM32 (ARM state, AAPCS) assembler encoder for
// crusty-emitted assembly.

use super::{parse_expr, parse_num, Asm, Fix, Kind};

fn reg(s: &str) -> Result<u32, String> {
    let t = s.trim();
    Ok(match t {
        "sp" => 13,
        "lr" => 14,
        "pc" => 15,
        "fp" => 11,
        "ip" => 12,
        "sl" => 10,
        _ => {
            if let Some(rest) = t.strip_prefix('r') {
                rest.parse::<u32>()
                    .map_err(|_| format!("bad arm reg {}", s))?
            } else {
                return Err(format!("bad arm reg {}", s));
            }
        }
    })
}

fn cond_code(s: &str) -> Option<u32> {
    Some(match s {
        "eq" => 0,
        "ne" => 1,
        "cs" | "hs" => 2,
        "cc" | "lo" => 3,
        "mi" => 4,
        "pl" => 5,
        "vs" => 6,
        "vc" => 7,
        "hi" => 8,
        "ls" => 9,
        "ge" => 10,
        "lt" => 11,
        "gt" => 12,
        "le" => 13,
        "al" => 14,
        "" => 14,
        _ => return None,
    })
}

fn dp_opcode(base: &str) -> Option<u32> {
    Some(match base {
        "and" => 0,
        "eor" => 1,
        "sub" => 2,
        "rsb" => 3,
        "add" => 4,
        "adc" => 5,
        "sbc" => 6,
        "rsc" => 7,
        "tst" => 8,
        "teq" => 9,
        "cmp" => 10,
        "cmn" => 11,
        "orr" => 12,
        "mov" => 13,
        "bic" => 14,
        "mvn" => 15,
        _ => return None,
    })
}

/// Parse `base[cond][s]` mnemonic into (base, cond, s_bit).
fn parse_dp_mn(mn: &str) -> Option<(&'static str, u32, bool)> {
    const BASES: &[&str] = &[
        "mov", "mvn", "add", "adc", "sub", "sbc", "rsb", "rsc", "and", "eor", "orr", "bic", "tst",
        "teq", "cmp", "cmn",
    ];
    for &b in BASES {
        if let Some(rest) = mn.strip_prefix(b) {
            // rest is "", "s", cond, or cond+"s"
            let (cond_s, s) = if let Some(c) = rest.strip_suffix('s') {
                if cond_code(c).is_some() && rest.len() > 1 {
                    (c, true)
                } else if rest == "s" {
                    ("", true)
                } else {
                    continue;
                }
            } else {
                (rest, false)
            };
            if let Some(cond) = cond_code(cond_s) {
                return Some((
                    match b {
                        "mov" => "mov",
                        "mvn" => "mvn",
                        "add" => "add",
                        "adc" => "adc",
                        "sub" => "sub",
                        "sbc" => "sbc",
                        "rsb" => "rsb",
                        "rsc" => "rsc",
                        "and" => "and",
                        "eor" => "eor",
                        "orr" => "orr",
                        "bic" => "bic",
                        "tst" => "tst",
                        "teq" => "teq",
                        "cmp" => "cmp",
                        _ => "cmn",
                    },
                    cond,
                    s,
                ));
            }
        }
    }
    None
}

fn parse_shift_mn(mn: &str) -> Option<(u32, u32, bool)> {
    for (base, ty) in [("lsl", 0u32), ("lsr", 1), ("asr", 2), ("ror", 3)] {
        if let Some(rest) = mn.strip_prefix(base) {
            let (cond_s, s) = if let Some(c) = rest.strip_suffix('s') {
                if cond_code(c).is_some() && rest.len() > 1 {
                    (c, true)
                } else if rest == "s" {
                    ("", true)
                } else {
                    continue;
                }
            } else {
                (rest, false)
            };
            if let Some(cond) = cond_code(cond_s) {
                return Some((ty, cond, s));
            }
        }
    }
    None
}

fn encode_mod_imm(v: u64) -> Result<u32, String> {
    // returns bits11:0 = rot:imm8 (value = imm8 ror 2*rot)
    for rot in 0..16u32 {
        let r = (2 * rot) % 32;
        let rotated = if r == 0 {
            v
        } else {
            ((v << r) | (v >> (32 - r))) & 0xffffffff
        };
        if rotated <= 0xff {
            return Ok((rot << 8) | rotated as u32);
        }
    }
    Err(format!("immediate {} not encodable as modified imm", v))
}

fn shift_type(s: &str) -> Result<u32, String> {
    Ok(match s.trim() {
        "lsl" => 0,
        "lsr" => 1,
        "asr" => 2,
        "ror" => 3,
        other => return Err(format!("bad shift {}", other)),
    })
}

/// Operand2: `#imm` | `rm` | `rm, lsl #n` | `rm, lsl rs` etc.
/// ops slice starting at the operand2 first token.
fn operand2(ops: &[String], start: usize) -> Result<(u32, bool), String> {
    // returns (bits11:0, is_imm)
    let first = ops[start].trim();
    if let Some(imm) = first.strip_prefix('#') {
        let v = parse_num(imm).ok_or_else(|| format!("bad imm {}", first))?;
        return Ok((encode_mod_imm(v as u64)?, true));
    }
    let rm = reg(first)?;
    if ops.len() <= start + 1 {
        return Ok((rm, false));
    }
    let sh = ops[start + 1].trim();
    let toks: Vec<&str> = sh.split_whitespace().collect();
    if toks.len() < 2 {
        return Err(format!("bad shift operand {}", sh));
    }
    let ty = shift_type(toks[0])?;
    if let Some(amt) = toks[1].strip_prefix('#') {
        let n = parse_num(amt).ok_or("bad shift imm")? as u32;
        Ok((((n & 0x1f) << 7) | (ty << 5) | rm, false))
    } else {
        let rs = reg(toks[1])?;
        Ok((((rs & 0xf) << 8) | (ty << 5) | (1 << 4) | rm, false))
    }
}

enum MemArm {
    Imm {
        rn: u32,
        imm: i64,
        pre: bool,
        writeback: bool,
    },
    Reg {
        rn: u32,
        rm: u32,
        shift: u32,
    },
}

fn parse_mem_arm(
    ops: &[String],
    idx: usize,
    post_imm_idx: Option<usize>,
) -> Result<MemArm, String> {
    let raw = ops[idx].trim();
    let writeback = raw.ends_with('!');
    let inside = raw
        .trim_end_matches('!')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_string();
    let parts: Vec<String> = inside.split(',').map(|x| x.trim().to_string()).collect();
    let rn = reg(&parts[0])?;
    if parts.len() == 1 {
        if let Some(pi) = post_imm_idx {
            let imm = parse_num(ops[pi].trim().trim_start_matches('#')).ok_or("bad post imm")?;
            return Ok(MemArm::Imm {
                rn,
                imm,
                pre: false,
                writeback: false,
            });
        }
        return Ok(MemArm::Imm {
            rn,
            imm: 0,
            pre: true,
            writeback: false,
        });
    }
    let second = &parts[1];
    if let Some(imm_s) = second.strip_prefix('#') {
        let imm = parse_num(imm_s).ok_or("bad mem imm")?;
        return Ok(MemArm::Imm {
            rn,
            imm,
            pre: true,
            writeback,
        });
    }
    if let Some(v) = parse_num(second) {
        return Ok(MemArm::Imm {
            rn,
            imm: v,
            pre: true,
            writeback,
        });
    }
    // register offset, optionally shifted (parts[2] = "lsl #n")
    let neg = second.starts_with('-');
    let rm_name = second.trim_start_matches('-');
    let rm = reg(rm_name)?;
    let mut shift_bits = rm;
    if parts.len() >= 3 {
        let toks: Vec<&str> = parts[2].split_whitespace().collect();
        let ty = shift_type(toks[0])?;
        let n = parse_num(toks[1].trim_start_matches('#')).ok_or("bad shift")? as u32;
        shift_bits = ((n & 0x1f) << 7) | (ty << 5) | rm;
    }
    if neg {
        // encode sign via U=0 handled by caller flag in shift sign bit: use high bit trick
        // We encode negative reg offset by setting bit... ARM has no sign bit for reg
        // offsets; negative form uses Rn with U=0. Caller needs sign: fold into shift_bits
        // with sentinel: return Imm with special marker via shift_bits | (1<<12) is wrong.
        // Instead: this form is not emitted by crusty (uses rsb); error out.
        return Err("negative register offset unsupported".into());
    }
    Ok(MemArm::Reg {
        rn,
        rm: shift_bits,
        shift: 0,
    })
}

fn branch_fix(a: &mut Asm, off: u64, kind: Kind, target: &str, aux: u64) -> Result<(), String> {
    let e = parse_expr(target.trim())?;
    let sym = e.sym.ok_or_else(|| format!("branch to {}", target))?;
    let f = a.fix(off, off, 0, 24, kind, sym, e.add, aux);
    a.add_fix(f);
    Ok(())
}

pub fn encode(a: &mut Asm, mn: &str, ops: &[String], _line: &str) -> Result<(), String> {
    if mn == "dmb" {
        let opt = ops.first().map(|s| s.trim()).unwrap_or("");
        let code = match opt {
            "ish" => 0xF57FF05B,
            "ishst" => 0xF57FF05A,
            "osh" => 0xF57FF053,
            "st" => 0xF57FF05E,
            _ => 0xF57FF05F,
        };
        a.emit_u32(code);
        return Ok(());
    }
    if mn == "dsb" {
        a.emit_u32(0xF57FF04F);
        return Ok(());
    }
    if mn == "isb" {
        a.emit_u32(0xF57FF06F);
        return Ok(());
    }
    // ---- movw / movt ----
    if mn == "movw" || mn == "movt" {
        let rd = reg(&ops[0])?;
        let target = ops[1].trim();
        let base: u32 = if mn == "movw" { 0xe3000000 } else { 0xe3400000 };
        if let Some(sym) = target.strip_prefix("#:lower16:") {
            let off = a.emit_u32(base | (rd << 12));
            let f = a.fix(off, off, 0, 16, Kind::ArmMovw, sym.trim().to_string(), 0, 0);
            a.add_fix(f);
            return Ok(());
        }
        if let Some(sym) = target.strip_prefix("#:upper16:") {
            let off = a.emit_u32(base | (rd << 12));
            let f = a.fix(off, off, 0, 16, Kind::ArmMovt, sym.trim().to_string(), 0, 0);
            a.add_fix(f);
            return Ok(());
        }
        if let Some(sym) = target
            .strip_prefix("#:tls_gd_lo16:")
            .or_else(|| target.strip_prefix("#:tprel_lo16:"))
        {
            let off = a.emit_u32(base | (rd << 12));
            let f = a.fix(
                off,
                off,
                0,
                16,
                Kind::ArmTlsGd,
                sym.trim().to_string(),
                0,
                0,
            );
            a.add_fix(f);
            return Ok(());
        }
        if let Some(sym) = target
            .strip_prefix("#:tls_gd_hi16:")
            .or_else(|| target.strip_prefix("#:tprel_hi16:"))
        {
            let off = a.emit_u32(base | (rd << 12));
            let f = a.fix(
                off,
                off,
                0,
                16,
                Kind::ArmTlsGd,
                sym.trim().to_string(),
                0,
                1,
            );
            a.add_fix(f);
            return Ok(());
        }
        let imm = parse_num(target.trim_start_matches('#')).ok_or("bad movw imm")? as u32;
        let w = base | (((imm >> 12) & 0xf) << 16) | (rd << 12) | (imm & 0xfff);
        a.emit_u32(w);
        return Ok(());
    }
    // ---- branches ----
    if mn == "bx" || mn == "blx" {
        // register form (ops[0] is a register) — label form handled below
        if reg(&ops[0]).is_ok() {
            let rm = reg(&ops[0])?;
            let w = if mn == "bx" {
                0xe12fff10 | rm
            } else {
                0xe12fff30 | rm
            };
            a.emit_u32(w);
            return Ok(());
        }
    }
    if mn == "b" || mn == "bl" {
        let off = a.emit_u32(if mn == "bl" { 0xeb000000 } else { 0xea000000 });
        return branch_fix(
            a,
            off,
            if mn == "bl" {
                Kind::ArmCall24
            } else {
                Kind::ArmJump24
            },
            &ops[0],
            0,
        );
    }
    if mn == "blx" {
        let off = a.emit_u32(0xfa000000);
        return branch_fix(a, off, Kind::ArmCall24, &ops[0], 1);
    }
    if let Some(cond_s) = mn.strip_prefix('b') {
        if mn.len() == 3 {
            if let Some(cond) = cond_code(cond_s) {
                let off = a.emit_u32((cond << 28) | 0x0a000000);
                return branch_fix(a, off, Kind::ArmJump24, &ops[0], 0);
            }
        }
    }
    if mn.len() == 4 && mn.starts_with("bl") {
        if let Some(cond) = cond_code(&mn[2..]) {
            let off = a.emit_u32((cond << 28) | 0x0b000000);
            return branch_fix(a, off, Kind::ArmCall24, &ops[0], 0);
        }
    }
    // ---- push/pop ----
    if mn == "push" || mn == "pop" {
        let list = ops[0].trim().trim_start_matches('{').trim_end_matches('}');
        let mut mask: u32 = 0;
        for r in list.split(',') {
            let r = r.trim();
            if r.contains('-') {
                let pp: Vec<&str> = r.split('-').collect();
                let lo = reg(pp[0].trim())?;
                let hi = reg(pp[1].trim())?;
                for x in lo..=hi {
                    mask |= 1 << x;
                }
            } else if !r.is_empty() {
                mask |= 1 << reg(r)?;
            }
        }
        let w = if mn == "push" {
            0xe92d0000 | mask
        } else {
            0xe8bd0000 | mask
        };
        a.emit_u32(w);
        return Ok(());
    }
    // ---- multiply ----
    match mn {
        "mul" | "muls" => {
            let (rd, rm, rs) = (reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?);
            let s_bit = if mn == "muls" { 1 << 20 } else { 0 };
            a.emit_u32(0xe0000090 | s_bit | (rd << 16) | (rs << 8) | rm);
            return Ok(());
        }
        "mla" | "mlas" => {
            let (rd, rm, rs, rn) = (reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, reg(&ops[3])?);
            let s_bit = if mn == "mlas" { 1 << 20 } else { 0 };
            a.emit_u32(0xe0200090 | s_bit | (rd << 16) | (rn << 12) | (rs << 8) | rm);
            return Ok(());
        }
        "umull" | "umulls" | "smull" | "smulls" | "umlal" | "smlal" => {
            let (rdlo, rdhi, rm, rs) = (reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, reg(&ops[3])?);
            let u: u32 = if mn.starts_with('s') { 1 << 22 } else { 0 };
            let acc: u32 = if mn.contains("lal") { 1 << 21 } else { 0 };
            let s_bit = if mn.ends_with('s') { 1 << 20 } else { 0 };
            a.emit_u32(0xe0800090 | u | acc | s_bit | (rdhi << 16) | (rdlo << 12) | (rs << 8) | rm);
            return Ok(());
        }
        _ => {}
    }
    // ---- extends / pack ----
    match mn {
        "sxtb" | "sxth" | "sxtab" | "sxtah" | "uxtb" | "uxth" | "uxtab" | "uxtah" => {
            // sxtb rd, rn[, ror #n] ; sxtab rd, rn, rm[, ror #n]
            let is_add = mn.contains("ta");
            let (_rd, rn, rm_op) = if is_add {
                (reg(&ops[0])?, reg(&ops[1])?, Some((reg(&ops[2])?, 3)))
            } else {
                (reg(&ops[0])?, reg(&ops[1])?, None)
            };
            let _ = (rn, rm_op);
            let (rd2, rn2, rm2, rot_idx) = if is_add {
                (reg(&ops[0])?, reg(&ops[1])?, reg(&ops[2])?, 3)
            } else {
                (reg(&ops[0])?, 15, reg(&ops[1])?, 2)
            };
            let rot = if ops.len() > rot_idx {
                let t = ops[rot_idx].trim();
                let amt = parse_num(
                    t.split_whitespace()
                        .last()
                        .unwrap_or("#0")
                        .trim_start_matches('#'),
                )
                .unwrap_or(0);
                ((amt / 8) & 3) as u32
            } else {
                0
            };
            // base opcodes: SXTB 01101010, SXTH 01111010, UXTB 01101110, UXTH 01111110
            // with add: opcode | 0x80? sxtab: 01100010 / uxxtab similar pattern +0010xx10
            let base: u32 = match mn {
                "sxtb" => 0xe6af0070,
                "sxth" => 0xe6bf0070,
                "uxtb" => 0xe6ef0070,
                "uxth" => 0xe6ff0070,
                "sxtab" => 0xe68f0070,
                "sxtah" => 0xe69f0070,
                "uxtab" => 0xe6cf0070,
                _ => 0xe6df0070,
            };
            let w = base | (rn2 << 16) | (rd2 << 12) | (rot << 10) | rm2;
            a.emit_u32(w);
            return Ok(());
        }
        _ => {}
    }
    // ---- shift aliases: lsl/lsr/asr/ror rd, rn, #imm|rs  ==  mov rd, rn, shift ----
    if let Some((sty, cond, s_bit)) = parse_shift_mn(mn) {
        let rd = reg(&ops[0])?;
        let rn = reg(&ops[1])?;
        let third = ops[2].trim();
        let op2 = if let Some(amt) = third.strip_prefix('#') {
            let n = parse_num(amt).ok_or("bad shift imm")? as u32;
            ((n & 0x1f) << 7) | (sty << 5) | rn
        } else {
            let rs = reg(third)?;
            ((rs & 0xf) << 8) | (sty << 5) | (1 << 4) | rn
        };
        let w = (cond << 28) | (13 << 21) | ((s_bit as u32) << 20) | (rd << 12) | op2;
        a.emit_u32(w);
        return Ok(());
    }
    // ---- data processing ----
    if let Some((base, cond, s_bit)) = parse_dp_mn(mn) {
        let opcode = dp_opcode(base).unwrap();
        let is_test = matches!(base, "tst" | "teq" | "cmp" | "cmn");
        let s = if is_test { 1u32 } else { s_bit as u32 };
        let (rn, rd, op2_start) = if matches!(base, "mov" | "mvn") {
            (0, reg(&ops[0])?, 1)
        } else if is_test {
            (reg(&ops[0])?, 0, 1)
        } else {
            (reg(&ops[1])?, reg(&ops[0])?, 2)
        };
        let (op2, is_imm) = operand2(ops, op2_start)?;
        let w = (cond << 28)
            | ((is_imm as u32) << 25)
            | (opcode << 21)
            | (s << 20)
            | (rn << 16)
            | (rd << 12)
            | op2;
        a.emit_u32(w);
        return Ok(());
    }
    // ---- load/store single ----
    if is_word_ldst(mn) {
        return encode_word_ldst(a, mn, ops);
    }
    if is_half_ldst(mn) {
        return encode_half_ldst(a, mn, ops);
    }
    // ---- exclusives ----
    match mn {
        "ldrex" | "ldrexb" | "ldrexh" => {
            let rd = reg(&ops[0])?;
            let mem = parse_mem_arm(ops, 1, None)?;
            let rn = match mem {
                MemArm::Imm { rn, .. } => rn,
                _ => return Err("bad ldrex mem".into()),
            };
            let base: u32 = match mn {
                "ldrex" => 0xe1900f9f,
                "ldrexb" => 0xe1d00f9f,
                _ => 0xe1f00f9f,
            };
            a.emit_u32(base | (rn << 16) | (rd << 12));
            return Ok(());
        }
        "strex" | "strexb" | "strexh" => {
            let rd = reg(&ops[0])?;
            let rm = reg(&ops[1])?;
            let mem = parse_mem_arm(ops, 2, None)?;
            let rn = match mem {
                MemArm::Imm { rn, .. } => rn,
                _ => return Err("bad strex mem".into()),
            };
            let base: u32 = match mn {
                "strex" => 0xe1800f90,
                "strexb" => 0xe1c00f90,
                _ => 0xe1e00f90,
            };
            a.emit_u32(base | (rn << 16) | (rd << 12) | rm);
            return Ok(());
        }
        _ => {}
    }
    // ---- VFP ----
    if is_vfp(mn) {
        return encode_vfp(a, mn, ops);
    }
    if mn == "nop" {
        a.emit_u32(0xe320f000);
        return Ok(());
    }
    Err(format!("unsupported arm instruction {}", mn))
}

fn is_word_ldst(mn: &str) -> bool {
    matches!(mn, "ldr" | "str" | "ldrb" | "strb")
}
fn is_half_ldst(mn: &str) -> bool {
    matches!(mn, "ldrh" | "strh" | "ldrsb" | "ldrsh" | "ldrd" | "strd")
}

fn encode_word_ldst(a: &mut Asm, mn: &str, ops: &[String]) -> Result<(), String> {
    let load = mn.starts_with('l');
    let byte = mn.ends_with('b');
    let rd = reg(&ops[0])?;
    let mem = parse_mem_arm(ops, 1, if ops.len() > 2 { Some(2) } else { None })?;
    let word =
        |u: u32, p: u32, w: u32, off_bits: u32, is_imm: bool, rn: u32, off_is_reg: bool| -> u32 {
            let _ = off_is_reg;
            // LDR/STR: I bit (25) = 1 means register offset, 0 means immediate
            (0xe4000000)
                | (((!is_imm) as u32) << 25)
                | (p << 24)
                | (u << 23)
                | ((byte as u32) << 22)
                | (w << 21)
                | ((load as u32) << 20)
                | (rn << 16)
                | (rd << 12)
                | off_bits
        };
    let w = match mem {
        MemArm::Imm {
            rn,
            imm,
            pre,
            writeback,
        } => {
            let u = if imm >= 0 { 1 } else { 0 };
            let p = if pre { 1 } else { 0 };
            let wb = if pre && writeback { 1 } else { 0 };
            word(
                u,
                p,
                wb,
                (imm.unsigned_abs() & 0xfff) as u32,
                true,
                rn,
                false,
            )
        }
        MemArm::Reg { rn, rm, shift } => {
            let _ = shift;
            word(1, 1, 0, rm, false, rn, true)
        }
    };
    a.emit_u32(w);
    Ok(())
}

fn encode_half_ldst(a: &mut Asm, mn: &str, ops: &[String]) -> Result<(), String> {
    // returns via extra load/store encoding
    let (ld_bit, sh_bits): (u32, u32) = match mn {
        "strh" => (0, 0b01),
        "ldrh" => (1, 0b01),
        "ldrsb" => (1, 0b10),
        "ldrsh" => (1, 0b11),
        "ldrd" => (0, 0b10),
        "strd" => (0, 0b11),
        _ => (0, 0),
    };
    let rd = reg(&ops[0])?;
    // ldrd/strd have rd, rd2, [mem]
    let mem_idx = if mn == "ldrd" || mn == "strd" { 2 } else { 1 };
    let _rd2 = if mn == "ldrd" || mn == "strd" {
        let _ = reg(&ops[1])?;
        0
    } else {
        0
    };
    let mem = parse_mem_arm(
        ops,
        mem_idx,
        if ops.len() > mem_idx + 1 {
            Some(mem_idx + 1)
        } else {
            None
        },
    )?;
    let base_extra: u32 = 0xe0000090;
    let w = match mem {
        MemArm::Imm {
            rn,
            imm,
            pre,
            writeback,
        } => {
            let u = if imm >= 0 { 1 } else { 0 };
            let p = if pre { 1 } else { 0 };
            let wb = if pre && writeback { 1 } else { 0 };
            let mag = imm.unsigned_abs();
            base_extra
                | (p << 24)
                | (u << 23)
                | (1 << 22)
                | (wb << 21)
                | (ld_bit << 20)
                | (rn << 16)
                | (rd << 12)
                | (((mag >> 4) & 0xf) as u32) << 8
                | (sh_bits << 5)
                | (1 << 7)
                | (1 << 4)
                | (mag & 0xf) as u32
        }
        MemArm::Reg { rn, rm, .. } => {
            base_extra
                | (1 << 24) // P=1 (pre-indexed reg form; post form rare)
                | (1 << 23)
                | (ld_bit << 20)
                | (rn << 16)
                | (rd << 12)
                | (1 << 7)
                | (sh_bits << 5)
                | (1 << 4)
                | rm
        }
    };
    a.emit_u32(w);
    Ok(())
}

fn is_vfp(mn: &str) -> bool {
    mn.starts_with('v')
}

/// Encode a VFP register into (field4, hi_bit) at the given positions by OR-ing into word.
fn vreg_field(word: u32, regnum: u32, is_double: bool, shift4: u32, hi_bit: u32) -> u32 {
    if is_double {
        word | ((regnum & 0xf) << shift4) | (((regnum >> 4) & 1) << hi_bit)
    } else {
        word | (((regnum >> 1) & 0xf) << shift4) | ((regnum & 1) << hi_bit)
    }
}

fn parse_vreg(s: &str) -> Result<(u32, bool), String> {
    let t = s.trim();
    if let Some(n) = t.strip_prefix('d') {
        return Ok((n.parse().map_err(|_| format!("bad vreg {}", s))?, true));
    }
    if let Some(n) = t.strip_prefix('s') {
        return Ok((n.parse().map_err(|_| format!("bad vreg {}", s))?, false));
    }
    Err(format!("bad vreg {}", s))
}

fn encode_vfp(a: &mut Asm, mn: &str, ops: &[String]) -> Result<(), String> {
    // split type suffix: vadd.f64 / vcvt.f64.s32 etc.
    let (base, tys) = match mn.split_once('.') {
        Some((b, t)) => (b, t),
        None => (mn, ""),
    };
    match base {
        "vadd" | "vsub" | "vmul" | "vdiv" => {
            let is_d = tys == "f64";
            let (vd, _) = parse_vreg(&ops[0])?;
            let (vn, _) = parse_vreg(&ops[1])?;
            let (vm, _) = parse_vreg(&ops[2])?;
            let mut w: u32 = match base {
                "vadd" => 0xee300a00,
                "vsub" => 0xee300a40,
                "vmul" => 0xee200a00,
                _ => 0xee800a00,
            };
            if is_d {
                w |= 0x100;
            }
            w = vreg_field(w, vd, is_d, 12, 22);
            w = vreg_field(w, vn, is_d, 16, 7);
            w = vreg_field(w, vm, is_d, 0, 5);
            a.emit_u32(w);
            Ok(())
        }
        "vneg" | "vabs" => {
            let is_d = tys == "f64";
            let (vd, _) = parse_vreg(&ops[0])?;
            let (vm, _) = parse_vreg(&ops[1])?;
            let mut w: u32 = if base == "vneg" {
                0xeeb10a40
            } else {
                0xeeb00a40
            };
            if is_d {
                w |= 0x100;
            }
            w = vreg_field(w, vd, is_d, 12, 22);
            w = vreg_field(w, vm, is_d, 0, 5);
            a.emit_u32(w);
            Ok(())
        }
        "vcmp" | "vcmpe" => {
            let is_d = tys == "f64";
            let (vn, _) = parse_vreg(&ops[0])?;
            let (vm, _) = parse_vreg(&ops[1])?;
            let mut w: u32 = 0xeeb40a40;
            if is_d {
                w |= 0x100;
            }
            if base == "vcmpe" {
                w |= 1 << 4;
            }
            w = vreg_field(w, vn, is_d, 12, 22);
            w = vreg_field(w, vm, is_d, 0, 5);
            a.emit_u32(w);
            Ok(())
        }
        "vcvt" => {
            // tys like "f64.f32", "f64.s32", "s32.f64", "u32.f64", "f32.s32"
            let tt: Vec<&str> = tys.split('.').collect();
            let (to, from) = (tt[0], tt[1]);
            let to_is_float = to.starts_with('f');
            let to_d = to == "f64";
            let from_d = from == "f64";
            let from_float = from.starts_with('f');
            let (opc2, opc1, sz): (u32, u32, u32) = if to_is_float && from_float {
                (7, 3, if from_d { 1 } else { 0 })
            } else if to_is_float && from == "s32" {
                (8, 3, if to_d { 1 } else { 0 })
            } else if to_is_float && from == "u32" {
                (8, 1, if to_d { 1 } else { 0 })
            } else if from_float && to == "s32" {
                (13, 3, if from_d { 1 } else { 0 })
            } else if from_float && to == "u32" {
                (12, 3, if from_d { 1 } else { 0 })
            } else {
                return Err(format!("unsupported vcvt {}", mn));
            };
            let (vd, vd_is_d) = parse_vreg(&ops[0])?;
            let (vm, vm_is_d) = parse_vreg(&ops[1])?;
            let mut w: u32 = 0xeeb00000 | (opc2 << 16) | (opc1 << 6) | (sz << 8) | 0xa00;
            // sz bit is bit8; 0xa00 already includes bit8=1 for "1010" pattern: clear first
            w &= !(1 << 8);
            w |= sz << 8;
            w = vreg_field(w, vd, if to_is_float { to_d } else { vm_is_d }, 12, 22);
            w = vreg_field(w, vm, if from_float { from_d } else { vd_is_d }, 0, 5);
            a.emit_u32(w);
            Ok(())
        }
        "vmov" => {
            // forms: vmov d0, r0, r1 | vmov r0, r1, d0 | vmov s0, r0 | vmov r0, s0 | vmov d0, d1
            if ops.len() == 3 {
                // could be (d, r, r), (r, r, d), or three-reg vmov? backend emits pair forms
                let v0 = parse_vreg(&ops[0]);
                let v2 = parse_vreg(&ops[2]);
                if let Ok((vd, is_d)) = v0 {
                    // vmov dX, rA, rB
                    let rt = reg(&ops[1])?;
                    let rt2 = reg(&ops[2])?;
                    let mut w: u32 = 0xec400b10;
                    if is_d {
                        w |= (vd & 0xf) | (((vd >> 4) & 1) << 5);
                    } else {
                        w |= ((vd >> 1) & 0xf) | ((vd & 1) << 5);
                    }
                    w |= (rt2 << 16) | (rt << 12);
                    a.emit_u32(w);
                    return Ok(());
                }
                if let Ok((vd, is_d)) = v2 {
                    let rt = reg(&ops[0])?;
                    let rt2 = reg(&ops[1])?;
                    let mut w: u32 = 0xec500b10;
                    if is_d {
                        w |= (vd & 0xf) | (((vd >> 4) & 1) << 5);
                    } else {
                        w |= ((vd >> 1) & 0xf) | ((vd & 1) << 5);
                    }
                    w |= (rt2 << 16) | (rt << 12);
                    a.emit_u32(w);
                    return Ok(());
                }
                return Err("bad vmov pair".into());
            }
            if ops.len() == 2 {
                // vmov sX, rN | vmov rN, sX | vmov dX, dY
                let p0 = parse_vreg(&ops[0]);
                let p1 = parse_vreg(&ops[1]);
                if let (Ok((vd, is_d)), Ok((vm, _))) = (p0.as_ref(), p1.as_ref()) {
                    let (vd, is_d, vm) = (*vd, *is_d, *vm);
                    // vmov reg, reg (same size)
                    let mut w: u32 = if is_d { 0xee000b10 } else { 0xee000a10 };
                    w = vreg_field(w, vd, is_d, 12, 22);
                    w = vreg_field(w, vm, is_d, 16, 7);
                    a.emit_u32(w);
                    return Ok(());
                }
                if let Ok((vd, is_d)) = p0 {
                    let rt = reg(&ops[1])?;
                    let mut w: u32 = if is_d { 0xee000b10 } else { 0xee000a10 };
                    // destination encoded in Vn field for core transfers
                    w = vreg_field(w, vd, is_d, 16, 7);
                    w |= rt << 12;
                    a.emit_u32(w);
                    return Ok(());
                }
                if let Ok((vm, is_d)) = p1 {
                    let rt = reg(&ops[0])?;
                    let mut w: u32 = if is_d { 0xee100b10 } else { 0xee100a10 };
                    w = vreg_field(w, vm, is_d, 16, 7);
                    w |= rt << 12;
                    a.emit_u32(w);
                    return Ok(());
                }
                return Err("bad vmov".into());
            }
            Err("bad vmov".into())
        }
        "vmrs" => {
            let rt = if ops[0].trim().eq_ignore_ascii_case("apsr_nzcv") {
                15
            } else {
                reg(&ops[0])?
            };
            a.emit_u32(0xeef10a10 | (rt << 12));
            Ok(())
        }
        "vldr" | "vstr" => {
            let load = base == "vldr";
            let (vd, is_d) = parse_vreg(&ops[0])?;
            let mem = parse_mem_arm(ops, 1, if ops.len() > 2 { Some(2) } else { None })?;
            let (rn, imm, u, p) = match mem {
                MemArm::Imm { rn, imm, pre, .. } => (
                    rn,
                    imm,
                    if imm >= 0 { 1 } else { 0 },
                    if pre { 1 } else { 0 },
                ),
                _ => return Err("bad vldr mem".into()),
            };
            let mut w: u32 = 0xed000a00;
            if is_d {
                w |= 0x100;
            }
            w |= (u << 23) | (p << 24) | ((load as u32) << 20) | (rn << 16);
            w = vreg_field(w, vd, is_d, 12, 22);
            w |= ((imm.unsigned_abs() / 4) & 0xff) as u32;
            a.emit_u32(w);
            Ok(())
        }
        _ => Err(format!("unsupported vfp instruction {}", mn)),
    }
}

fn word_at(a: &Asm, sec: usize, off: u64) -> u32 {
    let d = &a.secs[sec].data;
    let o = off as usize;
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}
fn put_word(a: &mut Asm, sec: usize, off: u64, w: u32) {
    let o = off as usize;
    a.secs[sec].data[o..o + 4].copy_from_slice(&w.to_le_bytes());
}
fn set_bits(w: u32, bits: u32, len: u32, val: u32) -> u32 {
    let mask = (((1u64 << len) - 1) as u32) << bits;
    (w & !mask) | ((val << bits) & mask)
}

pub fn patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    let soff = (target_off as i64) + f.add;
    match f.kind {
        Kind::ArmCall24 | Kind::ArmJump24 => {
            let w = word_at(a, f.sec, f.field_off);
            let disp = ((soff - (f.field_off as i64 + 8)) >> 2) as u32;
            let mut nw = set_bits(w, 0, 24, disp & 0xffffff);
            if f.aux == 1 {
                // BLX immediate: H bit at bit24 from disp bit1
                let d = soff - (f.field_off as i64 + 8);
                nw = set_bits(nw, 24, 1, ((d >> 1) & 1) as u32);
            }
            put_word(a, f.sec, f.field_off, nw);
            Ok(true)
        }
        Kind::ArmMovw => {
            let w = word_at(a, f.sec, f.field_off);
            let v = (soff as u64) & 0xffff;
            let mut nw = set_bits(w, 16, 4, ((v >> 12) & 0xf) as u32);
            nw = set_bits(nw, 0, 12, (v & 0xfff) as u32);
            put_word(a, f.sec, f.field_off, nw);
            Ok(true)
        }
        Kind::ArmMovt => {
            let w = word_at(a, f.sec, f.field_off);
            let v = ((soff as u64) >> 16) & 0xffff;
            let mut nw = set_bits(w, 16, 4, ((v >> 12) & 0xf) as u32);
            nw = set_bits(nw, 0, 12, (v & 0xfff) as u32);
            put_word(a, f.sec, f.field_off, nw);
            Ok(true)
        }
        Kind::Abs32 => {
            let data = &mut a.secs[f.sec].data;
            let o = f.field_off as usize;
            if o + 4 <= data.len() {
                data[o..o + 4].copy_from_slice(&(soff as u32).to_le_bytes());
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn reloc(f: &Fix) -> (u32, i64) {
    match f.kind {
        Kind::Abs32 => (2, 0),
        Kind::PcRel32 => (3, 0), // R_ARM_REL32
        Kind::ArmMovw => (43, 0),
        Kind::ArmMovt => (44, 0),
        Kind::ArmCall24 => (28, -8),
        Kind::ArmJump24 => (29, -8),
        Kind::ArmPrel31 => (42, 0),
        Kind::ArmTlsGd => (104, 0),
        _ => (0, 0),
    }
}
