// src/asm/aarch64.rs - AArch64 assembler encoder for crusty-emitted assembly.

use super::{parse_expr, parse_num, Asm, Fix, Kind};

// ---------------- registers ----------------
fn reg(s: &str) -> Result<(u32, bool), String> {
    // returns (number, is64)
    let s = s.trim();
    match s {
        "sp" | "wsp" => return Ok((31, s.starts_with('x') || s == "sp")),
        "xzr" => return Ok((31, true)),
        "wzr" => return Ok((31, false)),
        "fp" => return Ok((29, true)),
        "lr" => return Ok((30, true)),
        _ => {}
    }
    let b = s.as_bytes();
    if b.len() >= 2 && (b[0] == b'x' || b[0] == b'w') {
        if let Ok(n) = s[1..].parse::<u32>() {
            if n < 31 {
                return Ok((n, b[0] == b'x'));
            }
        }
    }
    Err(format!("bad aarch64 reg {}", s))
}
fn reg64(s: &str) -> Result<u32, String> {
    Ok(reg(s)?.0)
}
fn freg(s: &str) -> Result<(u32, u32), String> {
    // returns (number, type-code): b=0? use layout type field: s=0,d=1,q=2(via size),h=3
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() >= 2
        && (b[0] == b's' || b[0] == b'd' || b[0] == b'q' || b[0] == b'h' || b[0] == b'b')
    {
        if let Ok(n) = s[1..].parse::<u32>() {
            if n < 32 {
                let ty = match b[0] {
                    b's' => 0,
                    b'd' => 1,
                    b'q' => 2,
                    b'h' => 3,
                    _ => 0,
                };
                return Ok((n, ty));
            }
        }
    }
    Err(format!("bad aarch64 fp reg {}", s))
}
fn fsize_log(_ty: u32, letter: u8) -> u32 {
    match letter {
        b'b' => 0,
        b'h' => 1,
        b's' => 2,
        b'd' => 3,
        _ => 4, // q
    }
}

fn cond_code(s: &str) -> Result<u32, String> {
    Ok(match s.trim() {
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
        "nv" => 15,
        other => return Err(format!("bad condition {}", other)),
    })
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
fn ext_option(s: &str) -> Result<u32, String> {
    Ok(match s.trim() {
        "uxtb" => 0,
        "uxth" => 1,
        "uxtw" => 2,
        "uxtx" | "lsl" => 3,
        "sxtb" => 4,
        "sxth" => 5,
        "sxtw" => 6,
        "sxtx" | "asr" => 7,
        other => return Err(format!("bad extend {}", other)),
    })
}

fn parse_imm(s: &str) -> Result<i64, String> {
    let t = s.trim().trim_start_matches('#');
    parse_num(t).ok_or_else(|| format!("bad immediate {}", s))
}

// ---------------- logical immediate ----------------
fn decode_bitmask(n: u32, immr: u32, imms: u32, size: u32) -> Option<u64> {
    // ARM DecodeBitMasks
    let concat = (n << 6) | ((!imms) & 0x3f);
    let len = 31 - concat.leading_zeros();
    if len == 0 {
        return None;
    }
    let levels = (1u32 << len) - 1;
    let esize = 1u32 << len;
    if esize > size {
        return None;
    }
    let s = imms & levels;
    let r = immr & levels;
    let elem_mask: u64 = if s + 1 >= 64 {
        u64::MAX
    } else {
        (1u64 << (s + 1)) - 1
    };
    let mut elem = elem_mask.rotate_right(r);
    // replicate elem across size
    let mut v: u64 = 0;
    let mut i = 0;
    while i < size {
        v |= elem << i;
        i += esize;
    }
    let _ = &mut elem;
    Some(v)
}

fn encode_bitmask(value: u64, size: u32) -> Result<(u32, u32, u32), String> {
    // brute force over (N, imms, immr), preferring larger element sizes first
    // (matches canonical assembler choices for the common constants).
    let mask: u64 = if size == 64 {
        u64::MAX
    } else {
        (1u64 << size) - 1
    };
    let v = value & mask;
    if v == 0 || v == mask {
        return Err("logical immediate cannot encode 0/all-ones".into());
    }
    for n in [1u32, 0u32] {
        for imms in 0..64u32 {
            for immr in 0..64u32 {
                if let Some(d) = decode_bitmask(n, immr, imms, size) {
                    if d == v {
                        return Ok((n, immr, imms));
                    }
                }
            }
        }
    }
    Err(format!("logical immediate {:#x} not encodable", value))
}

// ---------------- memory operands ----------------
#[allow(dead_code)]
enum Mem {
    Unsigned(u32, i64), // rn, imm (unscaled value)
    Unscaled(u32, i64), // rn, imm9
    Pre(u32, i64),
    Post(u32, i64),
    Reg(u32, u32, u32, u32), // rn, rm, option, shift(0/1 amount in bit12)
    Lo12(u32, String),       // [rn, :lo12:sym]
    GotLo12(u32, String),    // [rn, :got_lo12:sym]
}

fn parse_mem(ops: &[String], bracket_idx: usize) -> Result<Mem, String> {
    let raw = ops[bracket_idx].trim();
    let pre = raw.ends_with('!');
    let inside = raw
        .trim_end_matches('!')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_string();
    let _ = pre;
    let parts: Vec<String> = inside.split(',').map(|x| x.trim().to_string()).collect();
    let rn = reg64(&parts[0])?;
    // post-index: [rn], #imm  (imm is a separate operand)
    if ops.len() > bracket_idx + 1 && parts.len() == 1 {
        let imm = parse_imm(&ops[bracket_idx + 1])?;
        return Ok(Mem::Post(rn, imm));
    }
    if parts.len() == 1 {
        return Ok(Mem::Unsigned(rn, 0));
    }
    let second = &parts[1];
    if let Some(sym) = second.strip_prefix(":lo12:") {
        return Ok(Mem::Lo12(rn, sym.trim().to_string()));
    }
    if let Some(sym) = second.strip_prefix(":got_lo12:") {
        return Ok(Mem::GotLo12(rn, sym.trim().to_string()));
    }
    if let Ok(imm) = parse_imm(second) {
        if pre {
            return Ok(Mem::Pre(rn, imm));
        }
        return Ok(Mem::Unsigned(rn, imm));
    }
    // register offset
    let (rm, _is64) = reg(second)?;
    let mut opt = 3u32; // LSL (x reg)
    let mut sh = 0u32;
    if parts.len() >= 3 {
        let third = &parts[2];
        let toks: Vec<&str> = third.split_whitespace().collect();
        if toks.is_empty() {
            return Err(format!("bad mem operand {}", ops[bracket_idx]));
        }
        opt = ext_option(toks[0])?;
        if toks.len() >= 2 {
            let amt = parse_imm(toks[1])?;
            if amt != 0 {
                sh = 1;
            }
        }
    }
    Ok(Mem::Reg(rn, rm, opt, sh))
}

fn branch_fix(a: &mut Asm, off: u64, kind: Kind, target: &str) -> Result<(), String> {
    branch_fix_aux(a, off, kind, target, 0)
}
fn branch_fix_aux(a: &mut Asm, off: u64, kind: Kind, target: &str, aux: u64) -> Result<(), String> {
    let t = target.trim();
    let e = parse_expr(t)?;
    let sym = e
        .sym
        .ok_or_else(|| format!("branch to immediate {}", target))?;
    let f = a.fix(off, off, 0, 32, kind, sym, e.add, aux);
    a.add_fix(f);
    Ok(())
}

fn sf_of(s: &str) -> Result<u32, String> {
    Ok(if reg(s)?.1 { 1 } else { 0 })
}

pub fn encode(a: &mut Asm, mn: &str, ops: &[String], _line: &str) -> Result<(), String> {
    if let Some(res) = encode_sve(a, mn, ops) {
        return res;
    }
    // ---- moves (wide immediate) ----
    match mn {
        "dmb" | "dsb" | "isb" => {
            let w: u32 = match mn {
                "dmb" => 0xD5033ABF,
                "dsb" => 0xD5033A9F,
                _ => 0xD5033FDF,
            };
            a.emit_u32(w);
            return Ok(());
        }
        "movz" | "movk" | "movn" => {
            let sf = sf_of(&ops[0])?;
            let rd = reg64(&ops[0])?;
            let imm = parse_imm(&ops[1])?;
            let mut hw = 0u32;
            if ops.len() >= 3 {
                // `lsl #n`
                let sh = parse_imm(ops[2].split_whitespace().last().unwrap_or("#0"))?;
                hw = (sh / 16) as u32;
            }
            let opc: u32 = match mn {
                "movn" => 0,
                "movz" => 2,
                _ => 3,
            };
            let w = (sf << 31)
                | (opc << 29)
                | (0b100101 << 23)
                | (hw << 21)
                | (((imm as u64) & 0xffff) as u32) << 5
                | rd;
            a.emit_u32(w);
            return Ok(());
        }
        "mov" => {
            let (rd, sf) = (reg64(&ops[0])?, sf_of(&ops[0])?);
            if let Ok(imm) = parse_imm(&ops[1]) {
                // movz (or movn for inverted)
                if (0..=0xffff).contains(&imm) {
                    a.emit_u32((sf << 31) | (2 << 29) | (0b100101 << 23) | (imm as u32) << 5 | rd);
                } else if (imm as u64) >> 16 == 0xffff {
                    let v = (!imm as u64) & 0xffff;
                    a.emit_u32((sf << 31) | (0b100101 << 23) | (v as u32) << 5 | rd);
                } else {
                    return Err("mov immediate out of range for single movz".into());
                }
                return Ok(());
            }
            // register move: orr rd, xzr, rn; with SP involved GNU uses ADD
            let rn = reg64(&ops[1])?;
            let involves_sp = ops[0].trim() == "sp"
                || ops[0].trim() == "wsp"
                || ops[1].trim() == "sp"
                || ops[1].trim() == "wsp";
            if involves_sp {
                a.emit_u32((sf << 31) | (0b10001 << 24) | (rn << 5) | rd);
            } else {
                // orr rd, xzr, rn (shifted-register form)
                a.emit_u32((sf << 31) | (1 << 29) | (0b01010 << 24) | (rn << 16) | (31 << 5) | rd);
            }
            return Ok(());
        }
        "nop" => {
            a.emit_u32(0xd503201f);
            return Ok(());
        }
        "ret" => {
            let rn = if ops.is_empty() { 30 } else { reg64(&ops[0])? };
            a.emit_u32(0xd65f0000 | (rn << 5));
            return Ok(());
        }
        "br" => {
            a.emit_u32(0xd61f0000 | (reg64(&ops[0])? << 5));
            return Ok(());
        }
        "blr" => {
            a.emit_u32(0xd63f0000 | (reg64(&ops[0])? << 5));
            return Ok(());
        }
        _ => {}
    }
    // ---- add/sub immediate ----
    match mn {
        "add" | "adds" | "sub" | "subs" | "cmp" | "cmn" => {
            let (op_bit, s_bit) = match mn {
                "add" => (0, 0),
                "adds" => (0, 1),
                "sub" => (1, 0),
                "subs" => (1, 1),
                "cmp" => (1, 1),
                _ => (0, 1),
            };
            let is_cmp = mn == "cmp" || mn == "cmn";
            let rd_s = if is_cmp {
                "xzr".to_string()
            } else {
                ops[0].clone()
            };
            let sf = if is_cmp {
                sf_of(&ops[0])?
            } else {
                sf_of(&rd_s)?
            };
            let rd = reg64(&rd_s)?;
            let rn_idx = if is_cmp { 0 } else { 1 };
            let rn = reg64(&ops[rn_idx])?;
            let immop = &ops[rn_idx + 1];
            if let Some(sym) = immop.trim().strip_prefix(":lo12:") {
                let w =
                    (sf << 31) | (op_bit << 30) | (s_bit << 29) | (0b10001 << 24) | (rn << 5) | rd;
                let off = a.emit_u32(w);
                let f = a.fix(off, off, 10, 12, Kind::A64AddLo12, sym.to_string(), 0, 0);
                a.add_fix(f);
                return Ok(());
            }
            if let Some(sym) = immop
                .trim()
                .strip_prefix(":tls_gd_lo12:")
                .or_else(|| immop.trim().strip_prefix(":tlsdesc_lo12:"))
                .or_else(|| immop.trim().strip_prefix(":tprel_lo12_nc:"))
                .or_else(|| immop.trim().strip_prefix(":tprel_lo12:"))
            {
                let w =
                    (sf << 31) | (op_bit << 30) | (s_bit << 29) | (0b10001 << 24) | (rn << 5) | rd;
                let off = a.emit_u32(w);
                let f = a.fix(off, off, 10, 12, Kind::A64TlsGdLo12, sym.to_string(), 0, 0);
                a.add_fix(f);
                return Ok(());
            }
            if !immop.trim().starts_with('#') {
                // register form: handled by the shifted/extended match below
            } else {
                let imm = parse_imm(immop)?;
                let mut sh = 0u32;
                let mut v = imm as u64;
                if ops.len() > rn_idx + 2 {
                    // `lsl #12`
                    let t = &ops[rn_idx + 2];
                    if t.trim() == "lsl #12" {
                        sh = 1;
                        v = imm as u64 >> 12;
                    } else {
                        return Err(format!("unsupported shift {}", t));
                    }
                }
                if v > 0xfff && sh == 0 {
                    if v & 0xfff == 0 && (v >> 12) <= 0xfff {
                        sh = 1;
                        v >>= 12;
                    } else {
                        return Err("add/sub imm out of range".into());
                    }
                }
                let w = (sf << 31)
                    | (op_bit << 30)
                    | (s_bit << 29)
                    | (0b10001 << 24)
                    | (sh << 22)
                    | (((v & 0xfff) as u32) << 10)
                    | (rn << 5)
                    | rd;
                a.emit_u32(w);
                return Ok(());
            }
        }
        _ => {}
    }
    // ---- add/sub/logical shifted & extended registers ----
    match mn {
        "add" | "adds" | "sub" | "subs" | "cmp" | "cmn" | "and" | "orr" | "eor" | "ands"
        | "tst" | "bic" | "orn" | "eon" | "bics" => {
            let is_cmp = mn == "cmp" || mn == "cmn" || mn == "tst";
            let rd_s = if is_cmp {
                "xzr".to_string()
            } else {
                ops[0].clone()
            };
            let rn_idx = if is_cmp { 0 } else { 1 };
            let immop = &ops[rn_idx + 1];
            if immop.trim().starts_with('#') {
                // logical immediate
                let sf = if is_cmp {
                    sf_of(&ops[rn_idx])?
                } else {
                    sf_of(&rd_s)?
                };
                let rd = reg64(&rd_s)?;
                let rn = reg64(&ops[rn_idx])?;
                let imm = parse_imm(immop)?;
                let size = if sf == 1 { 64 } else { 32 };
                // bic #imm encodes as AND with the inverted mask
                let v = if mn == "bic" {
                    (!imm as u64)
                        & if size == 64 {
                            u64::MAX
                        } else {
                            (1u64 << 32) - 1
                        }
                } else {
                    imm as u64
                };
                let (n, immr, imms) = encode_bitmask(v, size)?;
                let opc: u32 = match mn {
                    "and" | "bic" => 0,
                    "orr" => 1,
                    "eor" => 2,
                    _ => 3, // ands/tst
                };
                let w = (sf << 31)
                    | (opc << 29)
                    | (0b100100 << 23)
                    | (n << 22)
                    | (immr << 16)
                    | (imms << 10)
                    | (rn << 5)
                    | rd;
                a.emit_u32(w);
                return Ok(());
            }
            // register form (shifted or extended)
            let sf = sf_of(&rd_s).or_else(|_| sf_of(&ops[rn_idx]))?;
            let rd = reg64(&rd_s)?;
            let rn = reg64(&ops[rn_idx])?;
            let rm = reg64(immop)?;
            let is_logical = matches!(
                mn,
                "and" | "orr" | "eor" | "ands" | "tst" | "bic" | "orn" | "eon" | "bics"
            );
            let mut shtype = 0u32;
            let mut shiftamt = 0u32;
            let mut extended = false;
            let mut extopt = 0u32;
            let extra_idx = rn_idx + 2;
            if ops.len() > extra_idx {
                let t = ops[extra_idx].trim();
                let toks: Vec<&str> = t.split_whitespace().collect();
                if toks.len() >= 2 {
                    if let Ok(amt) = parse_imm(toks[1]) {
                        shiftamt = amt as u32;
                    }
                }
                if matches!(
                    toks[0],
                    "uxtb" | "uxth" | "uxtw" | "uxtx" | "sxtb" | "sxth" | "sxtw" | "sxtx"
                ) && !is_logical
                {
                    extended = true;
                    extopt = ext_option(toks[0])?;
                } else {
                    shtype = shift_type(toks[0])?;
                }
            }
            let w = if is_logical {
                let opc: u32 = match mn {
                    "and" | "bic" => 0,
                    "orr" | "orn" => 1,
                    "eor" | "eon" => 2,
                    _ => 3,
                };
                let neg: u32 = if matches!(mn, "bic" | "orn" | "eon" | "bics") {
                    1
                } else {
                    0
                };
                (sf << 31)
                    | (opc << 29)
                    | (0b01010 << 24)
                    | (shtype << 22)
                    | (neg << 21)
                    | (rm << 16)
                    | (shiftamt << 10)
                    | (rn << 5)
                    | rd
            } else {
                let (op_bit, s_bit) = match mn {
                    "add" => (0, 0),
                    "adds" | "cmn" => (0, 1),
                    "sub" => (1, 0),
                    _ => (1, 1),
                };
                let involves_sp = ops[rn_idx].trim() == "sp"
                    || ops[rn_idx].trim() == "wsp"
                    || (!is_cmp && ops[0].trim() == "sp")
                    || (!is_cmp && ops[0].trim() == "wsp");
                if extended || involves_sp {
                    let eo = if extended { extopt } else { 3 }; // uxtx
                    let ia = if extended || shtype == 0 { shiftamt } else { 0 };
                    (sf << 31)
                        | (op_bit << 30)
                        | (s_bit << 29)
                        | (0b01011 << 24)
                        | (1 << 21)
                        | (rm << 16)
                        | (eo << 13)
                        | (ia << 10)
                        | (rn << 5)
                        | rd
                } else {
                    (sf << 31)
                        | (op_bit << 30)
                        | (s_bit << 29)
                        | (0b01011 << 24)
                        | (shtype << 22)
                        | (rm << 16)
                        | (shiftamt << 10)
                        | (rn << 5)
                        | rd
                }
            };
            a.emit_u32(w);
            return Ok(());
        }
        _ => {}
    }
    // ---- branches ----
    match mn {
        "b" => {
            let off = a.emit_u32(0x14000000);
            return branch_fix(a, off, Kind::A64Branch26, &ops[0]);
        }
        "bl" => {
            let off = a.emit_u32(0x94000000);
            return branch_fix_aux(a, off, Kind::A64Branch26, &ops[0], 1);
        }
        "cbz" | "cbnz" => {
            let sf = sf_of(&ops[0])?;
            let rt = reg64(&ops[0])?;
            let w = (sf << 31) | (0b011010 << 25) | ((mn == "cbnz") as u32) << 24 | (rt & 0x1f);
            let off = a.emit_u32(w);
            return branch_fix(a, off, Kind::A64Cbz19, &ops[1]);
        }
        _ => {}
    }
    if let Some(cond_s) = mn.strip_prefix("b.") {
        let cond = cond_code(cond_s)?;
        let off = a.emit_u32(0x54000000 | cond);
        return branch_fix(a, off, Kind::A64Cond19, &ops[0]);
    }
    // ---- adr/adrp ----
    match mn {
        "adrp" => {
            let rd = reg64(&ops[0])?;
            let target = ops[1].trim();
            if let Some(sym) = target
                .strip_prefix(":tls_gd:")
                .or_else(|| target.strip_prefix(":tlsdesc:"))
            {
                let off = a.emit_u32(0x90000000 | rd);
                let f = a.fix(off, off, 5, 21, Kind::A64TlsGdAdrP, sym.to_string(), 0, 0);
                a.add_fix(f);
                return Ok(());
            }
            if let Some(sym) = target.strip_prefix(":got:") {
                let off = a.emit_u32(0x90000000 | rd);
                let f = a.fix(off, off, 5, 21, Kind::A64GotAdrP, sym.to_string(), 0, 0);
                a.add_fix(f);
                return Ok(());
            }
            let e = parse_expr(target)?;
            let sym = e.sym.ok_or("adrp needs symbol")?;
            let off = a.emit_u32(0x90000000 | rd);
            let f = a.fix(off, off, 5, 21, Kind::A64AdrP, sym, e.add, 0);
            a.add_fix(f);
            return Ok(());
        }
        "adr" => {
            let rd = reg64(&ops[0])?;
            let e = parse_expr(&ops[1])?;
            let sym = e.sym.ok_or("adr needs symbol")?;
            let off = a.emit_u32(0x10000000 | rd);
            let f = a.fix(off, off, 5, 21, Kind::A64AdrP, sym, e.add, 1); // aux=1 marks ADR (lo21)
            a.add_fix(f);
            return Ok(());
        }
        _ => {}
    }
    // ---- data processing 2-source / madd / div ----
    match mn {
        "adc" | "adcs" | "sbc" | "sbcs" => {
            let sf = sf_of(&ops[0])?;
            let var: u32 = match mn {
                "adc" => 0,
                "adcs" => 1,
                "sbc" => 2,
                _ => 3,
            };
            let w = (sf << 31)
                | 0x1a000000
                | (var << 29)
                | (reg64(&ops[2])? << 16)
                | (reg64(&ops[1])? << 5)
                | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "umulh" => {
            let _ = sf_of(&ops[0])?;
            let w = 0x9bc07c00 | (reg64(&ops[2])? << 16) | (reg64(&ops[1])? << 5) | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "clz" => {
            let sf = sf_of(&ops[0])?;
            let w = (sf << 31) | 0x5ac01000 | (reg64(&ops[1])? << 5) | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "sdiv" | "udiv" | "lsl" | "lsr" | "asr" | "ror" => {
            let sf = sf_of(&ops[0])?;
            let rd = reg64(&ops[0])?;
            let rn = reg64(&ops[1])?;
            if ops[2].trim().starts_with('#') {
                // immediate shift via UBFM/SBFM
                let size = if sf == 1 { 64u32 } else { 32u32 };
                let n_bit = sf;
                let amt = parse_imm(&ops[2])? as u32;
                let (opc, immr, imms): (u32, u32, u32) = match mn {
                    "lsl" => (2, (size - amt % size) % size, size - 1 - amt % size),
                    "lsr" => (2, amt % size, size - 1),
                    "asr" => (0, amt % size, size - 1),
                    _ => return Err("ror immediate not supported".into()),
                };
                let w = (sf << 31)
                    | (opc << 29)
                    | (0b100110 << 23)
                    | (n_bit << 22)
                    | (immr << 16)
                    | (imms << 10)
                    | (rn << 5)
                    | rd;
                a.emit_u32(w);
                return Ok(());
            }
            let rm = reg64(&ops[2])?;
            let opc: u32 = match mn {
                "udiv" => 2,
                "sdiv" => 3,
                "lsl" => 8,
                "lsr" => 9,
                "asr" => 10,
                _ => 11,
            };
            let w = (sf << 31) | (0x1ac00000) | (rm << 16) | (opc << 10) | (rn << 5) | rd;
            a.emit_u32(w);
            return Ok(());
        }
        "mul" => {
            let sf = sf_of(&ops[0])?;
            let w = (sf << 31)
                | (0x1b000000)
                | (reg64(&ops[2])? << 16)
                | (31 << 10)
                | (reg64(&ops[1])? << 5)
                | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "madd" | "msub" => {
            let sf = sf_of(&ops[0])?;
            let rd = reg64(&ops[0])?;
            let rn = reg64(&ops[1])?;
            let rm = reg64(&ops[2])?;
            let ra = reg64(&ops[3])?;
            let o0: u32 = if mn == "msub" { 1 } else { 0 };
            let w =
                (sf << 31) | (0x1b000000) | (rm << 16) | (o0 << 15) | (ra << 10) | (rn << 5) | rd;
            a.emit_u32(w);
            return Ok(());
        }
        "neg" => {
            let sf = sf_of(&ops[0])?;
            let w = ((sf << 31) | (1 << 30) | (0b01011 << 24))
                | (reg64(&ops[1])? << 16)
                | (31 << 5)
                | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "mvn" => {
            let sf = sf_of(&ops[0])?;
            let w = ((sf << 31) | (1 << 29) | (0b01010 << 24))
                | (1 << 21)
                | (reg64(&ops[1])? << 16)
                | (31 << 5)
                | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "sxtb" | "sxth" | "sxtw" | "uxtb" | "uxth" | "uxtw" => {
            let sf = sf_of(&ops[0])?;
            let size = if sf == 1 { 64 } else { 32 };
            let n_bit: u32 = if size == 64 { 1 } else { 0 };
            let (immr, imms): (u32, u32) = match mn {
                "sxtb" | "uxtb" => (0, 7),
                "sxth" | "uxth" => (0, 15),
                _ => (0, 31),
            };
            let base_opc: u32 = if mn.starts_with('s') { 0 } else { 2 }; // SBFM=00, UBFM=10
            let w = (sf << 31)
                | (base_opc << 29)
                | (0b100110 << 23)
                | (n_bit << 22)
                | (immr << 16)
                | (imms << 10)
                | (reg64(&ops[1])? << 5)
                | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        "cset" => {
            let cond = cond_code(&ops[1])?;
            let inv = cond ^ 1;
            let w = 0x9a9f07e0 | (inv << 12) | reg64(&ops[0])?;
            a.emit_u32(w);
            return Ok(());
        }
        _ => {}
    }
    // ---- loads/stores ----
    if is_ldst(mn) {
        return encode_ldst(a, mn, ops);
    }
    // ---- FP ----
    if is_fp(mn) {
        return encode_fp(a, mn, ops);
    }
    Err(format!("unsupported aarch64 instruction {}", mn))
}

fn is_ldst(mn: &str) -> bool {
    matches!(
        mn,
        "ldr"
            | "str"
            | "ldrb"
            | "strb"
            | "ldrh"
            | "strh"
            | "ldrsb"
            | "ldrsh"
            | "ldrsw"
            | "ldur"
            | "stur"
            | "ldurb"
            | "sturb"
            | "ldurh"
            | "sturh"
            | "ldursb"
            | "ldursw"
            | "ldp"
            | "stp"
            | "ldaxr"
            | "stlxr"
            | "ldaxrb"
            | "stlxrb"
            | "ldaxrh"
            | "stlxrh"
            | "ldar"
            | "stlr"
            | "ldarb"
            | "stlrb"
            | "ldarh"
            | "stlrh"
            | "ldaxp"
            | "stlxp"
    )
}

fn encode_ldst(a: &mut Asm, mn: &str, ops: &[String]) -> Result<(), String> {
    let is_fp_reg = ops[0]
        .chars()
        .next()
        .map(|c| matches!(c, 's' | 'd' | 'q' | 'h' | 'b'))
        .unwrap_or(false);
    // Determine access: (size_log2, is_load, sign_extend_to: 0=none,9=by dest width)
    let (sz, load, sx): (u32, bool, u32) = {
        let l = mn.starts_with('l');
        match mn {
            "ldrb" | "ldurb" | "strb" | "sturb" => (0, l, 0),
            "ldrsb" | "ldursb" => (0, l, 9),
            "ldrh" | "ldurh" | "strh" | "sturh" => (1, l, 0),
            "ldrsh" => (1, l, 9),
            "ldrsw" | "ldursw" => (2, l, 9),
            "ldr" | "ldur" | "str" | "stur" => {
                if is_fp_reg {
                    (fsize_log(freg(&ops[0])?.1, ops[0].as_bytes()[0]), l, 0)
                } else {
                    let x = reg(&ops[0])?.1;
                    (if x { 3 } else { 2 }, l, 0)
                }
            }
            _ => (3, l, 0),
        }
    };
    // literal loads: ldr rt, label
    if ops.len() == 2 && !ops[1].trim().starts_with('[') && (mn == "ldr" || mn == "ldur") {
        let e = parse_expr(&ops[1])?;
        let sym = e.sym.ok_or("literal load needs symbol")?;
        let (rt, _ty) = if is_fp_reg {
            freg(&ops[0])?
        } else {
            (reg64(&ops[0])?, 0)
        };
        let w = if is_fp_reg {
            let opc: u32 = match ops[0].chars().next().unwrap() {
                's' => 0,
                'd' => 1,
                'q' => 2,
                _ => 0,
            };
            (opc << 30) | (0b011000 << 24) | rt
        } else {
            let opc: u32 = if reg(&ops[0])?.1 { 1 } else { 0 };
            (opc << 30) | (0b011000 << 24) | rt
        };
        let off = a.emit_u32(w);
        let f = a.fix(off, off, 5, 19, Kind::A64LdrLit19, sym, e.add, 0);
        a.add_fix(f);
        return Ok(());
    }
    // pair
    if mn == "ldp" || mn == "stp" {
        let load = mn == "ldp";
        let (rt, ty) = if is_fp_reg {
            freg(&ops[0])?
        } else {
            (reg64(&ops[0])?, 0)
        };
        let (rt2, _) = if is_fp_reg {
            freg(&ops[1])?
        } else {
            (reg64(&ops[1])?, 0)
        };
        let mem = parse_mem(ops, 2)?;
        let pair_sz: u32 = if is_fp_reg {
            fsize_log(ty, ops[0].as_bytes()[0])
        } else if reg(&ops[0])?.1 {
            3
        } else {
            2
        };
        let (rn, imm7v, mode) = pair_fields(&mem, pair_sz, is_fp_reg)?;
        let sizef: u32 = if is_fp_reg {
            match ty {
                0 => 0, // s
                1 => 1, // d
                _ => 2, // q
            }
        } else if reg(&ops[0])?.1 {
            2
        } else {
            0
        };
        let vr: u32 = if is_fp_reg { 1 } else { 0 };
        let mut w = (sizef << 30)
            | (0b101 << 27)
            | (vr << 26)
            | (mode << 23)
            | ((load as u32) << 22)
            | (((imm7v as u32) & 0x7f) << 15)
            | (rt2 << 10)
            | (rn << 5)
            | rt;
        if is_fp_reg {
            // FP pair size lives in bits31:30 only for GP; for FP the same
            // field position encodes size (s=00,d=01,q=10) - already set.
        }
        let _ = &mut w;
        a.emit_u32(w);
        return Ok(());
    }
    // exclusives / acquire-release
    if mn.starts_with("ldax")
        || mn.starts_with("stlx")
        || mn == "ldar"
        || mn == "stlr"
        || mn.starts_with("ldarb")
        || mn.starts_with("stlrb")
        || mn.starts_with("ldarh")
        || mn.starts_with("stlrh")
    {
        let size: u32 = if mn.ends_with('b') {
            0
        } else if mn.ends_with('h') {
            1
        } else if reg(&ops[0])?.1 {
            3
        } else {
            2
        };
        if mn.starts_with("st") && mn.contains('x') {
            // stlxr ws, wt, [xn]
            let rs = reg64(&ops[0])?;
            let rt = reg64(&ops[1])?;
            let mem = parse_mem(ops, 2)?;
            let rn = match mem {
                Mem::Unsigned(r, _) => r,
                _ => return Err("bad stlxr mem".into()),
            };
            a.emit_u32(0x0800fc00 | (size << 30) | (rs << 16) | (rn << 5) | rt);
            return Ok(());
        }
        let rt = reg64(&ops[0])?;
        let mem = parse_mem(ops, 1)?;
        let rn = match mem {
            Mem::Unsigned(r, _) => r,
            _ => return Err("bad ldaxr mem".into()),
        };
        let base: u32 = if mn.starts_with("ldar") {
            0x08dffc00
        } else if mn.starts_with("stlr") {
            0x089ffc00
        } else {
            0x085ffc00
        };
        a.emit_u32(base | (size << 30) | (rn << 5) | rt);
        return Ok(());
    }
    // single register load/store
    let rt = if is_fp_reg {
        freg(&ops[0])?.0
    } else {
        reg64(&ops[0])?
    };
    let mem = parse_mem(ops, 1)?;
    let vr: u32 = if is_fp_reg { 1 } else { 0 };
    let (sizef, opc): (u32, u32) = if is_fp_reg {
        let ty = freg(&ops[0])?.1;
        let sz = match ty {
            0 => 2, // s
            1 => 3, // d
            2 => 0, // q
            _ => 1, // h
        };
        (sz, if load { 1 } else { 0 })
    } else if sx == 9 {
        // sign-extending load: opc=10 (to x) or 11 (to w)
        let to_x = reg(&ops[0])?.1;
        (sz, if to_x { 2 } else { 3 })
    } else {
        (sz, if load { 1 } else { 0 })
    };
    if let Mem::Lo12(rn, sym) = mem {
        let w = (sizef << 30)
            | (0b111 << 27)
            | (vr << 26)
            | (0b01 << 24)
            | (opc << 22)
            | (rn << 5)
            | rt;
        let off = a.emit_u32(w);
        // aux = access-size log2 + 1 selects the LDST*_ABS_LO12_NC reloc kind
        let f = a.fix(off, off, 10, 12, Kind::A64AddLo12, sym, 0, sz as u64 + 1);
        a.add_fix(f);
        return Ok(());
    }
    if let Mem::GotLo12(rn, sym) = mem {
        let w = (sizef << 30)
            | (0b111 << 27)
            | (vr << 26)
            | (0b01 << 24)
            | (opc << 22)
            | (rn << 5)
            | rt;
        let off = a.emit_u32(w);
        let f = a.fix(off, off, 10, 12, Kind::A64GotLo12, sym, 0, 0);
        a.add_fix(f);
        return Ok(());
    }
    let w = match mem {
        Mem::Unsigned(rn, imm) if imm >= 0 && (imm >> sz) <= 0xfff && sz < 31 => {
            // scaled unsigned: only if divisible
            if (imm as u64) & ((1u64 << sz) - 1) != 0 && sz != 0 {
                // fall through to unscaled encoding below via re-dispatch
                (((sizef) << 30) | (0b111 << 27) | (vr << 26))
                    | (opc << 22)
                    | (((imm as u32) & 0x1ff) << 12)
                    | (rn << 5)
                    | rt
            } else {
                (sizef << 30)
                    | (0b111 << 27)
                    | (vr << 26)
                    | (0b01 << 24)
                    | (opc << 22)
                    | ((((imm as u64) >> sz) as u32 & 0xfff) << 10)
                    | (rn << 5)
                    | rt
            }
        }
        Mem::Unsigned(rn, imm) | Mem::Unscaled(rn, imm) => {
            ((sizef << 30) | (0b111 << 27) | (vr << 26))
                | (opc << 22)
                | (((imm & 0x1ff) as u32) << 12)
                | (rn << 5)
                | rt
        }
        Mem::Pre(rn, imm) => {
            ((sizef << 30) | (0b111 << 27) | (vr << 26))
                | (opc << 22)
                | (((imm & 0x1ff) as u32) << 12)
                | (0b11 << 10)
                | (rn << 5)
                | rt
        }
        Mem::Post(rn, imm) => {
            ((sizef << 30) | (0b111 << 27) | (vr << 26))
                | (opc << 22)
                | (((imm & 0x1ff) as u32) << 12)
                | (0b01 << 10)
                | (rn << 5)
                | rt
        }
        Mem::Reg(rn, rm, opt, sh) => {
            ((sizef << 30) | (0b111 << 27) | (vr << 26))
                | (opc << 22)
                | (1 << 21)
                | (rm << 16)
                | (opt << 13)
                | (sh << 12)
                | (rn << 5)
                | rt
        }
        Mem::Lo12(..) | Mem::GotLo12(..) => unreachable!(),
    };
    a.emit_u32(w);
    Ok(())
}

fn pair_fields(mem: &Mem, sz: u32, _fp: bool) -> Result<(u32, i64, u32), String> {
    // returns (rn, imm7 scaled, mode bits25:23)
    match mem {
        Mem::Unsigned(rn, imm) => {
            let scale = 1u32 << sz;
            Ok((*rn, *imm / (scale as i64), 0b010))
        }
        Mem::Pre(rn, imm) => {
            let scale = 1u32 << sz;
            Ok((*rn, *imm / (scale as i64), 0b011))
        }
        Mem::Post(rn, imm) => {
            let scale = 1u32 << sz;
            Ok((*rn, *imm / (scale as i64), 0b001))
        }
        _ => Err("bad pair mem".into()),
    }
}

fn is_fp(mn: &str) -> bool {
    matches!(
        mn,
        "fadd"
            | "fsub"
            | "fmul"
            | "fdiv"
            | "fneg"
            | "fmov"
            | "fcvt"
            | "fcmp"
            | "fcvtzs"
            | "fcvtzu"
            | "scvtf"
            | "ucvtf"
            | "fabs"
            | "fsqrt"
            | "fcsel"
    )
}

fn encode_fp(a: &mut Asm, mn: &str, ops: &[String]) -> Result<(), String> {
    match mn {
        "fadd" | "fsub" | "fmul" | "fdiv" => {
            let (rd, ty) = freg(&ops[0])?;
            let (rn, _) = freg(&ops[1])?;
            let (rm, _) = freg(&ops[2])?;
            let opc: u32 = match mn {
                "fmul" => 0,
                "fdiv" => 1,
                "fadd" => 2,
                _ => 3,
            };
            let w = 0x1e200000 | (ty << 22) | (rm << 16) | (opc << 12) | (1 << 11) | (rn << 5) | rd;
            a.emit_u32(w);
            Ok(())
        }
        "fmov" => {
            // forms: fmov d0, d1 | fmov d0, x0 | fmov x0, d0 | fmov s0, #imm | fmov d0, #imm
            let dst_is_fp = ops[0]
                .chars()
                .next()
                .map(|c| matches!(c, 's' | 'd' | 'q' | 'h'))
                .unwrap_or(false);
            let src_is_fp = ops[1]
                .chars()
                .next()
                .map(|c| matches!(c, 's' | 'd' | 'q' | 'h'))
                .unwrap_or(false);
            let src_is_imm = ops[1].trim().starts_with('#');
            if src_is_imm {
                let (rd, ty) = freg(&ops[0])?;
                let v: f64 = ops[1]
                    .trim()
                    .trim_start_matches('#')
                    .parse()
                    .map_err(|_| "bad fmov imm")?;
                let i8 = encode_fp_imm8(v)?;
                let w = 0x1e201000 | (ty << 22) | ((i8 as u32) << 13) | rd;
                a.emit_u32(w);
                return Ok(());
            }
            if dst_is_fp && src_is_fp {
                let (rd, ty) = freg(&ops[0])?;
                let (rn, _) = freg(&ops[1])?;
                let w = 0x1e200000 | (ty << 22) | (1 << 14) | (rn << 5) | rd;
                a.emit_u32(w);
                return Ok(());
            }
            // general <-> fp
            if dst_is_fp {
                let (rd, ty) = freg(&ops[0])?;
                let (rn, is64) = reg(&ops[1])?;
                let w =
                    ((is64 as u32) << 31) | 0x1e200000 | (ty << 22) | (7 << 16) | (rn << 5) | rd;
                a.emit_u32(w);
            } else {
                let rd = reg64(&ops[0])?;
                let (rn, ty) = freg(&ops[1])?;
                let sf = if reg(&ops[0])?.1 { 1 } else { 0 };
                let w = (sf << 31) | 0x1e200000 | (ty << 22) | (6 << 16) | (rn << 5) | rd;
                a.emit_u32(w);
            }
            Ok(())
        }
        "fneg" | "fabs" => {
            let (rd, ty) = freg(&ops[0])?;
            let (rn, _) = freg(&ops[1])?;
            let opc: u32 = if mn == "fneg" { 2 } else { 1 };
            let w = 0x1e200000 | (ty << 22) | (opc << 15) | (1 << 14) | (rn << 5) | rd;
            a.emit_u32(w);
            Ok(())
        }
        "fcvt" => {
            // fcvt dst, src : FP->FP (type from src), opc = 0x04 | to_type-ish
            let (rd, dty) = freg(&ops[0])?;
            let (rn, sty) = freg(&ops[1])?;
            // bits20:15: 000100 (to s) / 000101 (to d) / 000111 (to h) ; to-type: s=0,d=1,h=3
            let to_opc: u32 = match dty {
                0 => 4,
                1 => 5,
                _ => 7,
            };
            let w = 0x1e200000 | (sty << 22) | (to_opc << 15) | (1 << 14) | (rn << 5) | rd;
            a.emit_u32(w);
            Ok(())
        }
        "fcmp" => {
            let (rn, ty) = freg(&ops[0])?;
            let mut rm = 0u32;
            let mut opbits = 0u32;
            if ops[1].trim().starts_with('#') {
                let v: f64 = ops[1]
                    .trim()
                    .trim_start_matches('#')
                    .parse()
                    .map_err(|_| "bad fcmp imm")?;
                if v != 0.0 {
                    return Err("fcmp immediate must be 0.0".into());
                }
                opbits = 0b01000; // imm form: bits4:0 = 01000
            } else {
                rm = freg(&ops[1])?.0;
            }
            let w = 0x1e200000 | (ty << 22) | (rm << 16) | (0b0010 << 12) | (rn << 5) | opbits;
            a.emit_u32(w);
            Ok(())
        }
        "fcvtzs" | "fcvtzu" | "scvtf" | "ucvtf" => {
            let (opc, rmode): (u32, u32) = match mn {
                "fcvtzs" => (0, 3),
                "fcvtzu" => (1, 3),
                "scvtf" => (2, 0),
                _ => (3, 0),
            };
            let to_fp = mn.starts_with('s') || mn.starts_with('u');
            let (rd, ty, rn);
            if to_fp {
                let x = freg(&ops[0])?;
                rd = x.0;
                ty = x.1;
                rn = reg64(&ops[1])?;
            } else {
                rd = reg64(&ops[0])?;
                ty = freg(&ops[1])?.1;
                rn = freg(&ops[1])?.0;
            }
            let sf = if to_fp {
                if reg(&ops[1])?.1 {
                    1
                } else {
                    0
                }
            } else if reg(&ops[0])?.1 {
                1
            } else {
                0
            };
            let w =
                (sf << 31) | 0x1e200000 | (ty << 22) | (rmode << 19) | (opc << 16) | (rn << 5) | rd;
            a.emit_u32(w);
            Ok(())
        }
        _ => Err(format!("unsupported aarch64 FP instruction {}", mn)),
    }
}

fn encode_fp_imm8(v: f64) -> Result<u8, String> {
    if v == 0.0 {
        return Ok(if v.is_sign_negative() { 0x80 } else { 0x00 });
    }
    let sign = if v.is_sign_negative() { 0x80u32 } else { 0 };
    let av = v.abs();
    let e = av.log2().floor() as i32;
    let fracf = (av / 2f64.powi(e) - 1.0) * 16.0;
    let frac = fracf.round() as i64;
    if !(0..=15).contains(&frac) || (1.0 + frac as f64 / 16.0) * 2f64.powi(e) != av {
        return Err(format!("fmov immediate {} not representable", v));
    }
    let exp3 = ((e - 1) & 7) as u32;
    Ok((sign | (exp3 << 4) | frac as u32) as u8)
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
        Kind::A64Branch26 => {
            let disp = ((soff - f.off as i64) >> 2) as u32;
            let w = word_at(a, f.sec, f.field_off);
            put_word(a, f.sec, f.field_off, set_bits(w, 0, 26, disp & 0x3ffffff));
            Ok(true)
        }
        Kind::A64Cond19 | Kind::A64Cbz19 => {
            let disp = ((soff - f.off as i64) >> 2) as u32;
            let w = word_at(a, f.sec, f.field_off);
            put_word(a, f.sec, f.field_off, set_bits(w, 5, 19, disp & 0x7ffff));
            Ok(true)
        }
        Kind::A64AdrP => {
            let w = word_at(a, f.sec, f.field_off);
            if f.aux == 1 {
                // ADR: imm21 = S - P
                let disp = (soff - f.off as i64) as u32;
                let mut nw = set_bits(w, 29, 2, (disp >> 19) & 3);
                nw = set_bits(nw, 5, 19, disp & 0x7ffff);
                put_word(a, f.sec, f.field_off, nw);
            } else {
                let disp = soff - ((f.off as i64) & !0xfff);
                let page = ((disp >> 12) as u32) & 0x1fffff;
                let mut nw = set_bits(w, 29, 2, (page >> 19) & 3);
                nw = set_bits(nw, 5, 19, page & 0x7ffff);
                put_word(a, f.sec, f.field_off, nw);
            }
            Ok(true)
        }
        Kind::A64AddLo12 => {
            let w = word_at(a, f.sec, f.field_off);
            let shift = if f.aux == 0 { 0 } else { f.aux - 1 };
            put_word(
                a,
                f.sec,
                f.field_off,
                set_bits(w, 10, 12, ((soff as u64 >> shift) as u32) & 0xfff),
            );
            Ok(true)
        }
        Kind::A64LdrLit19 => {
            let disp = ((soff - f.off as i64) >> 2) as u32;
            let w = word_at(a, f.sec, f.field_off);
            put_word(a, f.sec, f.field_off, set_bits(w, 5, 19, disp & 0x7ffff));
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn reloc(f: &Fix) -> (u32, i64) {
    match f.kind {
        Kind::Abs32 => (258, 0),
        Kind::Abs64 => (257, 0),
        Kind::PcRel32 => (261, 0), // R_AARCH64_PREL32
        Kind::A64AdrP => {
            if f.aux == 1 {
                (274, 0)
            } else {
                (275, 0)
            }
        }
        Kind::A64AddLo12 => (
            match f.aux {
                0 => 277,
                1 => 278,
                2 => 284,
                3 => 285,
                4 => 286,
                _ => 299,
            },
            0,
        ),
        Kind::A64LdrLit19 => (273, 0),
        Kind::A64Branch26 => {
            // JUMP26 vs CALL26 distinguished by aux: 0 = b (jump), 1 = bl (call)
            if f.aux == 1 {
                (283, 0)
            } else {
                (282, 0)
            }
        }
        Kind::A64Cond19 | Kind::A64Cbz19 => (280, 0),
        Kind::A64TlsGdAdrP => (513, 0),
        Kind::A64TlsGdLo12 => (514, 0),
        Kind::A64GotAdrP => (311, 0),
        Kind::A64GotLo12 => (312, 0),
        _ => (0, 0),
    }
}

fn sve_esize(sfx: &str) -> Option<u32> {
    match sfx {
        "b" => Some(0),
        "h" => Some(1),
        "s" => Some(2),
        "d" => Some(3),
        _ => None,
    }
}

fn sve_zreg(s: &str) -> Result<(u32, u32), String> {
    let t = s
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    let (base, esz) = match t.split_once('.') {
        Some((b, fx)) => (
            b.trim(),
            sve_esize(fx.trim()).ok_or_else(|| format!("bad SVE elem: {}", s))?,
        ),
        None => (t, 3),
    };
    let rest = base
        .strip_prefix('z')
        .ok_or_else(|| format!("expected SVE Z reg, got {}", s))?;
    let n = rest
        .parse::<u32>()
        .map_err(|_| format!("bad SVE Z reg: {}", s))?;
    if n < 32 {
        Ok((n, esz))
    } else {
        Err(format!("SVE Z reg out of range: {}", s))
    }
}

fn sve_preg(s: &str) -> Result<(u32, u32), String> {
    let t = s.trim().split('/').next().unwrap_or("").trim();
    let (base, esz) = match t.split_once('.') {
        Some((b, fx)) => (
            b.trim(),
            sve_esize(fx.trim()).ok_or_else(|| format!("bad SVE pred elem: {}", s))?,
        ),
        None => (t, 0),
    };
    let rest = base
        .strip_prefix('p')
        .ok_or_else(|| format!("expected SVE P reg, got {}", s))?;
    let n = rest
        .parse::<u32>()
        .map_err(|_| format!("bad SVE P reg: {}", s))?;
    if n < 16 {
        Ok((n, esz))
    } else {
        Err(format!("SVE P reg out of range: {}", s))
    }
}

fn encode_sve(a: &mut Asm, mn: &str, ops: &[String]) -> Option<Result<(), String>> {
    match mn {
        "ptrue" => Some((|| {
            let (pd, esz) = sve_preg(&ops[0])?;
            // pattern = 31 (all) by default
            a.emit_u32(0x2518_e000 | (esz << 22) | (31 << 5) | pd);
            Ok(())
        })()),
        "pfalse" => Some((|| {
            let (pd, _) = sve_preg(&ops[0])?;
            a.emit_u32(0x2518_e400 | pd);
            Ok(())
        })()),
        "whilelo" | "whilelt" => Some((|| {
            let (pd, esz) = sve_preg(&ops[0])?;
            let sf = sf_of(&ops[1])?;
            let rn = reg64(&ops[1])?;
            let rm = reg64(&ops[2])?;
            let cc = if mn == "whilelo" {
                0x1000u32
            } else {
                0x0400u32
            };
            a.emit_u32(0x2520_0000 | (esz << 22) | (rm << 16) | (sf << 12) | cc | (rn << 5) | pd);
            Ok(())
        })()),
        "cntb" | "cnth" | "cntw" | "cntd" => Some((|| {
            let xd = reg64(&ops[0])?;
            let esz = match mn {
                "cntb" => 0u32,
                "cnth" => 1u32,
                "cntw" => 2u32,
                _ => 3u32,
            };
            // pattern = 31 (all), imm4 = 0 (mul 1)
            a.emit_u32(0x0420_e000 | (esz << 22) | (31 << 5) | xd);
            Ok(())
        })()),
        "incb" | "inch" | "incw" | "incd" | "decb" | "dech" | "decw" | "decd" => Some((|| {
            let xdn = reg64(&ops[0])?;
            let esz = match &mn[3..] {
                "b" => 0u32,
                "h" => 1u32,
                "w" => 2u32,
                _ => 3u32,
            };
            let is_dec = mn.starts_with("dec");
            let op = if is_dec {
                0x0430_e000u32
            } else {
                0x0420_e000u32
            };
            a.emit_u32(op | (esz << 22) | (31 << 5) | xdn);
            Ok(())
        })()),
        "ld1w" | "ld1d" | "st1w" | "st1d" => Some((|| {
            let (zt, _) = sve_zreg(&ops[0])?;
            let (pg, _) = sve_preg(&ops[1])?;
            if pg >= 8 {
                return Err("SVE ld1/st1 governing predicate must be p0..p7".into());
            }
            let inner = ops[2].trim().trim_start_matches('[').trim_end_matches(']');
            let parts: Vec<&str> = inner.split(',').map(|x| x.trim()).collect();
            let rn = reg64(parts[0])?;
            let rm = if parts.len() >= 2 {
                reg64(parts[1])?
            } else {
                31
            };
            let msz = if mn.ends_with('w') { 2u32 } else { 3u32 };
            let base = if mn.starts_with("ld1") {
                0xa400_4000u32 | (msz << 23)
            } else {
                0xe400_4000u32 | (msz << 23)
            };
            a.emit_u32(base | (rm << 16) | (pg << 10) | (rn << 5) | zt);
            Ok(())
        })()),
        "add" | "sub" | "mul" | "and" | "orr" | "eor"
            if ops.first().is_some_and(|o| o.trim().starts_with('z')) =>
        {
            Some((|| {
                let (zd, esz) = sve_zreg(&ops[0])?;
                let (zn, _) = sve_zreg(&ops[1])?;
                let (zm, _) = sve_zreg(&ops[2])?;
                let w = match mn {
                    "add" => 0x0420_0000 | (esz << 22),
                    "sub" => 0x0420_0400 | (esz << 22),
                    "mul" => 0x0420_0000 | (esz << 22) | (1 << 10),
                    "and" => 0x0420_3000,
                    "orr" => 0x0460_3000,
                    _ => 0x04a0_3000, // eor
                };
                a.emit_u32(w | (zm << 16) | (zn << 5) | zd);
                Ok(())
            })())
        }
        _ => None,
    }
}
