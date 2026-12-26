// src/asm/x86.rs - x86-64 (AT&T) and i386 (Intel) assembler encoder for
// crusty-emitted assembly.

use super::{parse_expr, split_ops, Asm, Expr, Fix, Kind};
use crate::backend::Target;

#[derive(Clone)]
pub(crate) enum Op {
    Reg(u32, u32), // code, size bytes (1,2,4,8); code 0..15 (8-bit high regs 4..7 with hi=true)
    Xmm(u32),
    Ymm(u32),
    Zmm(u32),
    K(u32),
    Imm(Expr),
    Mem(Mem),
    St(u32),
}

#[derive(Clone)]
pub(crate) struct Mem {
    pub(crate) seg: u8, // 0, 0x64 fs, 0x65 gs
    pub(crate) base: Option<u32>,
    pub(crate) index: Option<u32>,
    pub(crate) scale: u32, // 1,2,4,8
    pub(crate) disp: Disp,
    pub(crate) rip: bool,
}

#[derive(Clone)]
pub(crate) enum Disp {
    Num(i64),
    Sym(Expr, Kind), // expr + reloc kind for the disp32 field
}

struct Enc {
    mode64: bool,
    prefixes: Vec<u8>,
    rex_w: bool,
    rex_r: bool,
    rex_x: bool,
    rex_b: bool,
    opcode: u8,
    opcode2: Option<u8>, // 0x0f escape second byte
    opcode3: Option<u8>, // 0x0f 0x38/0x3a third byte
    reg_field: u32,
    rm: Option<Op>,
    lock: bool,
}

enum ImmEnc {
    I8(i64),
    I16(i64),
    I32(i64),
    I64(u64),
    Sym(Expr, Kind, u32), // expr, kind, byte width
}

fn gp_reg_full(name: &str) -> Option<(u32, u32, bool)> {
    // returns (code, size, hi)
    let table64 = ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi"];
    let table32 = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
    let table16 = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    let table8 = ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    let table8h = ["ah", "ch", "dh", "bh"];
    if let Some(i) = table64.iter().position(|&x| x == name) {
        return Some((i as u32, 8, false));
    }
    if let Some(i) = table32.iter().position(|&x| x == name) {
        return Some((i as u32, 4, false));
    }
    if let Some(i) = table16.iter().position(|&x| x == name) {
        return Some((i as u32, 2, false));
    }
    if let Some(i) = table8.iter().position(|&x| x == name) {
        return Some((i as u32, 1, false));
    }
    if let Some(i) = table8h.iter().position(|&x| x == name) {
        return Some(((i + 4) as u32, 1, true));
    }
    if name.starts_with('r') && name.len() > 1 && name[1..].chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = name[1..].parse::<u32>() {
            // r8..r15 (64), r8d.. (32), r8w (16), r8b (8)
            return Some((n, 8, false));
        }
    }
    None
}

fn int_reg(name: &str) -> Option<(u32, u32, bool)> {
    // AT&T: %reg ; Intel: reg
    let t = name.trim().trim_start_matches('%');
    if let Some(x) = t.strip_suffix('d').filter(|_| t.starts_with('r')) {
        if let Ok(n) = x[1..].parse::<u32>() {
            return Some((n, 4, false));
        }
    }
    if let Some(x) = t.strip_suffix('w').filter(|_| t.starts_with('r')) {
        if let Ok(n) = x[1..].parse::<u32>() {
            return Some((n, 2, false));
        }
    }
    if let Some(x) = t.strip_suffix('b').filter(|_| t.starts_with('r')) {
        if let Ok(n) = x[1..].parse::<u32>() {
            return Some((n, 1, false));
        }
    }
    if t.strip_prefix("xmm").is_some()
        || t.strip_prefix("ymm").is_some()
        || t.strip_prefix("zmm").is_some()
    {
        return None;
    }
    gp_reg_full(t)
}

fn is_xmm_reg(name: &str) -> Option<u32> {
    let t = name.trim().trim_start_matches('%');
    t.strip_prefix("xmm")
        .and_then(|n| n.parse().ok())
        .filter(|&n| n < 32)
}

fn is_ymm_reg(name: &str) -> Option<u32> {
    let t = name.trim().trim_start_matches('%');
    t.strip_prefix("ymm")
        .and_then(|n| n.parse().ok())
        .filter(|&n| n < 32)
}

fn is_zmm_reg(name: &str) -> Option<u32> {
    let t = name.trim().trim_start_matches('%');
    t.strip_prefix("zmm")
        .and_then(|n| n.parse().ok())
        .filter(|&n| n < 32)
}

fn is_k_reg(name: &str) -> Option<u32> {
    let t = name.trim().trim_start_matches('%');
    t.strip_prefix('k')
        .and_then(|n| n.parse().ok())
        .filter(|&n| n < 8)
}

fn parse_op_att(s: &str) -> Result<Op, String> {
    let s = s.trim();
    if let Some(st) = s.strip_prefix("%st") {
        let t = st.trim_start_matches('(').trim_end_matches(')');
        let n: u32 = if t.is_empty() {
            0
        } else {
            t.parse().map_err(|_| format!("bad st reg {}", s))?
        };
        return Ok(Op::St(n));
    }
    if s.starts_with('%') {
        if let Some(x) = is_xmm_reg(s) {
            return Ok(Op::Xmm(x));
        }
        if let Some(y) = is_ymm_reg(s) {
            return Ok(Op::Ymm(y));
        }
        if let Some(z) = is_zmm_reg(s) {
            return Ok(Op::Zmm(z));
        }
        if let Some(k) = is_k_reg(s) {
            return Ok(Op::K(k));
        }
        if let Some((c, sz, hi)) = int_reg(s) {
            let _ = hi;
            return Ok(Op::Reg(c, sz));
        }
        if s == "%fs:0" || s.starts_with("%fs:") || s.starts_with("%gs:") {
            let seg = if s.starts_with("%fs") { 0x64 } else { 0x65 };
            let rest = s[4..].trim();
            if let Some(sym) = rest.strip_suffix("@tpoff") {
                return Ok(Op::Mem(Mem {
                    seg,
                    base: None,
                    index: None,
                    scale: 1,
                    disp: Disp::Sym(
                        Expr {
                            sym: Some(sym.to_string()),
                            add: 0,
                        },
                        Kind::TpOff32,
                    ),
                    rip: false,
                }));
            }
            let v = super::parse_num(rest).ok_or_else(|| format!("bad segment operand {}", s))?;
            return Ok(Op::Mem(Mem {
                seg,
                base: None,
                index: None,
                scale: 1,
                disp: Disp::Num(v),
                rip: false,
            }));
        }
        return Err(format!("bad register {}", s));
    }
    if let Some(imm) = s.strip_prefix('$') {
        let e = parse_expr(imm.trim())?;
        return Ok(Op::Imm(e));
    }
    if s.contains('(') {
        return parse_mem_att(s);
    }
    // label / symbol (branch target or absolute address in mov)
    let e = parse_expr(s)?;
    Ok(Op::Imm(e))
}

fn parse_mem_att(s: &str) -> Result<Op, String> {
    let s = s.trim();
    let lp = s.find('(').unwrap();
    let disp_part = s[..lp].trim();
    let inside = s[lp + 1..].trim().trim_end_matches(')');
    let parts: Vec<&str> = inside.split(',').map(|x| x.trim()).collect();
    let mut seg = 0u8;
    let mut dp = disp_part.to_string();
    if let Some(rest) = dp.strip_prefix("%fs:") {
        seg = 0x64;
        dp = rest.to_string();
    } else if let Some(rest) = dp.strip_prefix("%gs:") {
        seg = 0x65;
        dp = rest.to_string();
    }
    let base = if parts[0].is_empty() || parts[0] == "%rip" {
        None
    } else {
        Some(
            int_reg(parts[0])
                .ok_or_else(|| format!("bad base reg {}", parts[0]))?
                .0,
        )
    };
    let rip = parts[0] == "%rip";
    let mut index = None;
    let mut scale = 1u32;
    if parts.len() >= 2 && !parts[1].is_empty() {
        index = Some(
            int_reg(parts[1])
                .ok_or_else(|| format!("bad index reg {}", parts[1]))?
                .0,
        );
    }
    if parts.len() >= 3 && !parts[2].is_empty() {
        scale = parts[2]
            .parse()
            .map_err(|_| format!("bad scale {}", parts[2]))?;
    }
    // displacement / symbol
    let disp = if dp.is_empty() {
        Disp::Num(0)
    } else if let Some(sym) = dp.strip_suffix("@GOTPCREL") {
        Disp::Sym(
            Expr {
                sym: Some(sym.to_string()),
                add: 0,
            },
            Kind::GotPcRel,
        )
    } else if let Some(sym) = dp.strip_suffix("@GOTTPOFF") {
        Disp::Sym(
            Expr {
                sym: Some(sym.to_string()),
                add: 0,
            },
            Kind::GotTpOff,
        )
    } else if let Some(sym) = dp.strip_suffix("@TLSGD") {
        Disp::Sym(
            Expr {
                sym: Some(sym.to_string()),
                add: 0,
            },
            Kind::TlsGd,
        )
    } else if let Some(sym) = dp.strip_suffix("@TPOFF") {
        Disp::Sym(
            Expr {
                sym: Some(sym.to_string()),
                add: 0,
            },
            Kind::TpOff32,
        )
    } else if let Some(v) = super::parse_num(&dp) {
        Disp::Num(v)
    } else {
        let e = parse_expr(&dp)?;
        // plain symbol: rip-relative if rip else absolute disp32
        Disp::Sym(e, if rip { Kind::PcRel32 } else { Kind::Abs32 })
    };
    Ok(Op::Mem(Mem {
        seg,
        base,
        index,
        scale,
        disp,
        rip,
    }))
}

fn parse_op_intel(s: &str) -> Result<Op, String> {
    let mut s = s.trim().to_string();
    for p in [
        "dword ptr ",
        "qword ptr ",
        "word ptr ",
        "byte ptr ",
        "tbyte ptr ",
    ] {
        if let Some(r) = s.strip_prefix(p) {
            s = r.trim().to_string();
            break;
        }
    }
    if s.starts_with("st(") {
        let n: u32 = s
            .trim_start_matches("st(")
            .trim_end_matches(')')
            .parse()
            .map_err(|_| format!("bad st {}", s))?;
        return Ok(Op::St(n));
    }
    if let Some(x) = is_xmm_reg(&s) {
        return Ok(Op::Xmm(x));
    }
    if let Some(y) = is_ymm_reg(&s) {
        return Ok(Op::Ymm(y));
    }
    if let Some(z) = is_zmm_reg(&s) {
        return Ok(Op::Zmm(z));
    }
    if let Some(k) = is_k_reg(&s) {
        return Ok(Op::K(k));
    }
    if let Some((c, sz, _)) = int_reg(&s) {
        return Ok(Op::Reg(c, sz));
    }
    if let Some(sym) = s.strip_prefix("OFFSET FLAT:") {
        let e = parse_expr(sym.trim())?;
        return Ok(Op::Imm(e));
    }
    if s.starts_with('[') {
        return parse_mem_intel(&s);
    }
    // number or symbol or label
    let e = parse_expr(&s)?;
    Ok(Op::Imm(e))
}

fn parse_mem_intel(s: &str) -> Result<Op, String> {
    let inside = s
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_string();
    // split on + and - keeping signs
    let mut terms: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in inside.chars() {
        if (c == '+' || c == '-') && !cur.is_empty() {
            terms.push(cur.trim().to_string());
            cur = String::new();
            cur.push(c);
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        terms.push(cur.trim().to_string());
    }
    let mut base = None;
    let mut index = None;
    let mut scale = 1u32;
    let mut add: i64 = 0;
    let mut sym: Option<String> = None;
    for t in &terms {
        let t = t.trim();
        let (sign, body) = if let Some(r) = t.strip_prefix('-') {
            (-1i64, r.trim())
        } else if let Some(r) = t.strip_prefix('+') {
            (1i64, r.trim())
        } else {
            (1i64, t)
        };
        if body.contains('*') {
            let pp: Vec<&str> = body.split('*').collect();
            let rc = int_reg(pp[0])
                .ok_or_else(|| format!("bad index {}", pp[0]))?
                .0;
            if sign < 0 {
                return Err("negated index".into());
            }
            index = Some(rc);
            scale = pp[1]
                .trim()
                .parse()
                .map_err(|_| format!("bad scale {}", pp[1]))?;
            continue;
        }
        if let Some((c, _, _)) = int_reg(body) {
            if sign < 0 {
                return Err("negated base".into());
            }
            if base.is_none() {
                base = Some(c);
            } else if index.is_none() {
                index = Some(c);
                scale = 1;
            } else {
                return Err("too many registers in mem operand".into());
            }
            continue;
        }
        if let Some(v) = super::parse_num(body) {
            add += sign * v;
            continue;
        }
        let e = parse_expr(body)?;
        match e.sym {
            Some(sy) => {
                if sign < 0 || sym.is_some() {
                    return Err(format!("bad mem expr {}", s));
                }
                sym = Some(sy);
                add += e.add;
            }
            None => add += sign * e.add,
        }
    }
    let disp = if let Some(sy) = sym {
        Disp::Sym(Expr { sym: Some(sy), add }, Kind::Abs32)
    } else {
        Disp::Num(add)
    };
    Ok(Op::Mem(Mem {
        seg: 0,
        base,
        index,
        scale,
        disp,
        rip: false,
    }))
}

impl Enc {
    fn new(mode64: bool) -> Enc {
        Enc {
            mode64,
            prefixes: Vec::new(),
            rex_w: false,
            rex_r: false,
            rex_x: false,
            rex_b: false,
            opcode: 0,
            opcode2: None,
            opcode3: None,
            reg_field: 0,
            rm: None,
            lock: false,
        }
    }
    fn rex_needed(&self) -> bool {
        self.mode64 && (self.rex_w || self.rex_r || self.rex_x || self.rex_b)
    }
    fn emit(&self, a: &mut Asm, rm_bytes: &[u8], disp_fix: Option<Fix>) -> u64 {
        let mut pre: Vec<u8> = Vec::new();
        if self.lock {
            pre.push(0xf0);
        }
        for p in &self.prefixes {
            pre.push(*p);
        }
        if self.rex_needed() {
            pre.push(
                0x40 | ((self.rex_w as u8) << 3)
                    | ((self.rex_r as u8) << 2)
                    | ((self.rex_x as u8) << 1)
                    | (self.rex_b as u8),
            );
        }
        if let Some(o2) = self.opcode2 {
            pre.push(0x0f);
            pre.push(o2);
            if let Some(o3) = self.opcode3 {
                pre.push(o3);
            }
        } else {
            pre.push(self.opcode);
        }
        pre.extend_from_slice(rm_bytes);
        // immediate bytes appended by separate step (imm_fix handled there)
        let start = a.off();
        // We need the disp fix offset: disp is at start + pre.len() - disp_len.
        // Caller computed disp alignment: rm_bytes ends with disp field.
        let _ = disp_fix;
        a.emit(&pre);
        start
    }
}

// Build ModRM (+ optional SIB) and displacement bytes for rm operand.
// `reg` is the /digit or reg field (already includes REX.R via enc.rex_r set by caller).
// Returns (modrm bytes, Option<(disp_bytes_len, Disp)>) and instruction-start-independent data.
fn build_rm(enc: &mut Enc, rm: &Op) -> Result<(Vec<u8>, Option<(Disp, u32)>), String> {
    match rm {
        Op::Reg(code, _) => {
            if *code >= 8 {
                enc.rex_b = true;
            }
            let m = 0xc0 | (((enc.reg_field & 7) as u8) << 3) | ((*code & 7) as u8);
            Ok((vec![m], None))
        }
        Op::Xmm(code) | Op::Ymm(code) | Op::Zmm(code) | Op::K(code) => {
            if *code >= 8 {
                enc.rex_b = true;
            }
            let m = 0xc0 | (((enc.reg_field & 7) as u8) << 3) | ((*code & 7) as u8);
            Ok((vec![m], None))
        }
        Op::St(code) => {
            let m = 0xc0 | (((enc.reg_field & 7) as u8) << 3) | ((*code & 7) as u8);
            Ok((vec![m], None))
        }
        Op::Mem(mem) => {
            let mut out: Vec<u8> = Vec::new();
            if mem.rip {
                // mod=00 reg rm=101 + disp32
                let m = (((enc.reg_field & 7) as u8) << 3) | 5;
                out.push(m);
                return Ok((out, Some((mem.disp.clone(), 4))));
            }
            if mem.seg != 0 {
                enc.prefixes.insert(0, mem.seg);
            }
            let base = mem.base;
            let index = mem.index;
            let need_sib = index.is_some() || base == Some(4);
            if !need_sib {
                match base {
                    None => {
                        // absolute disp32: mod=00 rm=101 (32-bit) / SIB no-base in 64-bit w/o rip?
                        // GNU: [disp32] in 64-bit: mod00 rm101 is RIP-relative; absolute uses SIB.
                        if enc.mode64 {
                            out.push((((enc.reg_field & 7) as u8) << 3) | 4);
                            out.push(0x25); // SIB scale0 index4(none) base5
                            Ok((out, Some((mem.disp.clone(), 4))))
                        } else {
                            out.push((((enc.reg_field & 7) as u8) << 3) | 5);
                            Ok((out, Some((mem.disp.clone(), 4))))
                        }
                    }
                    Some(b) => {
                        if b >= 8 {
                            enc.rex_b = true;
                        }
                        let (md, db, dl): (u8, i64, u32) = match &mem.disp {
                            Disp::Num(v) => {
                                if *v == 0 && (b & 7) != 5 {
                                    (0, 0, 0)
                                } else if (-128..=127).contains(v) {
                                    (1, *v, 1)
                                } else {
                                    (2, *v, 4)
                                }
                            }
                            Disp::Sym(_, _) => (2, 0, 4),
                        };
                        out.push((md << 6) | (((enc.reg_field & 7) as u8) << 3) | ((b & 7) as u8));
                        if (b & 7) == 4 {
                            out.push(0x24);
                        }
                        if dl == 1 {
                            out.push(db as i8 as u8);
                            Ok((out, None))
                        } else if dl == 4 {
                            match &mem.disp {
                                Disp::Num(v) => {
                                    out.extend_from_slice(&(*v as i32).to_le_bytes());
                                    Ok((out, None))
                                }
                                Disp::Sym(_, _) => Ok((out, Some((mem.disp.clone(), 4)))),
                            }
                        } else {
                            Ok((out, None))
                        }
                    }
                }
            } else {
                // SIB form
                let scale_bits: u8 = match mem.scale {
                    1 => 0,
                    2 => 1,
                    4 => 2,
                    8 => 3,
                    other => return Err(format!("bad scale {}", other)),
                };
                let idx_code = index.unwrap_or(4);
                if index.map(|i| i >= 8).unwrap_or(false) {
                    enc.rex_x = true;
                }
                let base_code = base.unwrap_or(5);
                if base.map(|b| b >= 8).unwrap_or(false) {
                    enc.rex_b = true;
                }
                let (md, dl): (u8, u32) = match base {
                    None => (0, 4),
                    Some(b) => match &mem.disp {
                        Disp::Num(v) => {
                            if *v == 0 && (b & 7) != 5 {
                                (0, 0)
                            } else if (-128..=127).contains(v) {
                                (1, 1)
                            } else {
                                (2, 4)
                            }
                        }
                        Disp::Sym(_, _) => (2, 4),
                    },
                };
                out.push((md << 6) | (((enc.reg_field & 7) as u8) << 3) | 4);
                out.push(
                    (scale_bits << 6) | (((idx_code & 7) as u8) << 3) | ((base_code & 7) as u8),
                );
                if dl == 1 {
                    if let Disp::Num(v) = &mem.disp {
                        out.push(*v as i8 as u8);
                    }
                    Ok((out, None))
                } else if dl == 4 {
                    match &mem.disp {
                        Disp::Num(v) => {
                            out.extend_from_slice(&(*v as i32).to_le_bytes());
                            Ok((out, None))
                        }
                        Disp::Sym(_, _) => Ok((out, Some((mem.disp.clone(), 4)))),
                    }
                } else {
                    Ok((out, None))
                }
            }
        }
        Op::Imm(_) => Err("immediate as rm operand".into()),
    }
}

fn finish_and_emit(
    a: &mut Asm,
    enc: &Enc,
    rm_bytes: &[u8],
    disp: Option<(Disp, u32)>,
    imm: &Option<ImmEnc>,
) -> Result<(), String> {
    // compute total prefix+opcode length to locate disp fixup
    let mut pre_len = 0usize;
    if enc.lock {
        pre_len += 1;
    }
    pre_len += enc.prefixes.len();
    if enc.rex_needed() {
        pre_len += 1;
    }
    pre_len += if enc.opcode2.is_some() {
        2 + enc.opcode3.is_some() as usize
    } else {
        1
    };
    let start = a.off();
    let mut buf: Vec<u8> = Vec::new();
    if enc.lock {
        buf.push(0xf0);
    }
    buf.extend_from_slice(&enc.prefixes);
    if enc.rex_needed() {
        buf.push(
            0x40 | ((enc.rex_w as u8) << 3)
                | ((enc.rex_r as u8) << 2)
                | ((enc.rex_x as u8) << 1)
                | (enc.rex_b as u8),
        );
    }
    if let Some(o2) = enc.opcode2 {
        buf.push(0x0f);
        buf.push(o2);
        if let Some(o3) = enc.opcode3 {
            buf.push(o3);
        }
    } else {
        buf.push(enc.opcode);
    }
    buf.extend_from_slice(rm_bytes);
    a.emit(&buf);
    // disp fixup: disp field is at end of rm_bytes (when present, caller appended no disp bytes)
    if let Some((d, dl)) = &disp {
        match d {
            Disp::Sym(e, kind) => {
                let field_off = start + pre_len as u64 + (rm_bytes.len() as u64);
                if dl == &4 {
                    // build_rm did NOT append disp bytes for Sym: append zeros + fixup.
                    a.emit(&[0, 0, 0, 0]);
                    let sym = e.sym.clone().unwrap_or_default();
                    let f = a.fix(field_off, field_off, 0, 32, *kind, sym, e.add, 0);
                    a.add_fix(f);
                }
            }
            Disp::Num(v) => {
                if *dl == 4 {
                    a.emit(&(*v as i32).to_le_bytes());
                }
            }
        }
    }
    // immediate
    if let Some(im) = imm {
        match im {
            ImmEnc::I8(v) => {
                a.emit(&[*v as u8]);
            }
            ImmEnc::I16(v) => {
                a.emit(&(*v as u16).to_le_bytes());
            }
            ImmEnc::I32(v) => {
                a.emit(&(*v as i32).to_le_bytes());
            }
            ImmEnc::I64(v) => {
                a.emit(&v.to_le_bytes());
            }
            ImmEnc::Sym(e, kind, w) => {
                let field_off = a.off();
                match *w {
                    8 => {
                        a.emit(&(e.add as u64).to_le_bytes());
                    }
                    2 => {
                        a.emit(&(e.add as u16).to_le_bytes());
                    }
                    1 => {
                        a.emit(&[e.add as u8]);
                    }
                    _ => {
                        a.emit(&(e.add as u32).to_le_bytes());
                    }
                }
                if let Some(sym) = &e.sym {
                    let mut f = a.fix(
                        field_off,
                        field_off,
                        0,
                        (*w) * 8,
                        *kind,
                        sym.clone(),
                        e.add,
                        0,
                    );
                    f.off = field_off;
                    a.add_fix(f);
                }
            }
        }
    }
    Ok(())
}

fn set_reg_field(enc: &mut Enc, code: u32) {
    enc.reg_field = code;
    if code >= 8 {
        enc.rex_r = true;
    }
}

fn alu_opcode(base: &str) -> (u8, u8) {
    // (reg/reg-to-rm opcode, rm/reg... ) returns (opcode_rm_reg, opcode_reg_rm) low bits
    match base {
        "add" => (0x01, 0x03),
        "or" => (0x09, 0x0b),
        "adc" => (0x11, 0x13),
        "sbb" => (0x19, 0x1b),
        "and" => (0x21, 0x23),
        "sub" => (0x29, 0x2b),
        "xor" => (0x31, 0x33),
        "cmp" => (0x39, 0x3b),
        _ => (0, 0),
    }
}
fn alu_digit(base: &str) -> u32 {
    match base {
        "add" => 0,
        "or" => 1,
        "adc" => 2,
        "sbb" => 3,
        "and" => 4,
        "sub" => 5,
        "xor" => 6,
        "cmp" => 7,
        _ => 0,
    }
}

fn size_suffix(mn: &str) -> Option<(String, u32)> {
    for (suf, sz) in [('q', 8u32), ('l', 4), ('w', 2), ('b', 1)] {
        if let Some(b) = mn.strip_suffix(suf) {
            if !b.is_empty() {
                return Some((b.to_string(), sz));
            }
        }
    }
    None
}

fn cond_code(mn: &str) -> Option<u32> {
    Some(match mn {
        "o" => 0,
        "no" => 1,
        "b" | "c" | "nae" => 2,
        "ae" | "nb" | "nc" => 3,
        "e" | "z" => 4,
        "ne" | "nz" => 5,
        "be" | "na" => 6,
        "a" | "nbe" => 7,
        "s" => 8,
        "ns" => 9,
        "p" | "pe" => 10,
        "np" | "po" => 11,
        "l" | "nge" => 12,
        "ge" | "nl" => 13,
        "le" | "ng" => 14,
        "g" | "nle" => 15,
        _ => return None,
    })
}

pub fn encode(a: &mut Asm, mn_in: &str, ops_in: &[String], line: &str) -> Result<(), String> {
    let mode64 = a.target == Target::X86_64;
    let mut mn = mn_in.to_string();
    let mut ops: Vec<String> = ops_in.to_vec();
    let mut lock = false;
    if mn == "lock" {
        lock = true;
        let rest = line[4..].trim();
        let sp = rest
            .find(|c: char| c.is_whitespace())
            .ok_or("bad lock line")?;
        mn = rest[..sp].to_string();
        ops = split_ops(rest[sp..].trim());
    }
    let parse = |s: &str| -> Result<Op, String> {
        if mode64 {
            parse_op_att(s)
        } else {
            parse_op_intel(s)
        }
    };
    let mut enc = Enc::new(mode64);
    enc.lock = lock;

    // ---- VEX / EVEX (AVX, AVX2, AVX-512, FMA3, F16C, BMI1/2, AES/PCLMUL VEX) ----
    #[cfg(all(feature = "vex", not(feature = "no-vex")))]
    if let Some(r) = super::x86_vex::encode_vex_evex(a, &mn, &ops, mode64, &parse) {
        return r;
    }

    // ---- SSE / x87 exact mnemonics first ----
    if let Some(r) = encode_sse(a, &mn, &ops, mode64, &parse) {
        return r;
    }
    if let Some(r) = encode_x87(a, &mn, &ops, mode64, &parse) {
        return r;
    }

    // ---- branches / calls ----
    if mn == "jmp" || mn == "call" {
        let target = ops[0].trim().trim_start_matches('*');
        let is_call = mn == "call";
        // indirect through reg/mem?
        let indirect = constrained_indirect(&ops[0]) || (!mode64 && int_reg(&ops[0]).is_some());
        if indirect {
            let op = parse(target)?;
            enc.reg_field = if is_call { 2 } else { 4 };
            if matches!(op, Op::Reg(c, _) if c >= 8) {
                enc.rex_b = true;
            }
            enc.opcode = 0xff;
            let (rmb, disp) = build_rm(&mut enc, &op)?;
            if !matches!(op, Op::Reg(..)) && disp.is_none() && matches!(&op, Op::Mem(_)) {
                // mem without disp fixup already encoded fully
            }
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
        enc.opcode = if is_call { 0xe8 } else { 0xe9 };
        let target_clean = target.strip_suffix("@PLT").unwrap_or(target);
        let e = parse_expr(target_clean)?;
        let sym = e.sym.ok_or_else(|| format!("{} needs label", mn))?;
        let field = enc.emit(a, &[], None);
        let _ = field;
        let foff = a.off();
        a.emit(&[0, 0, 0, 0]);
        let kind = if is_call || target.ends_with("@PLT") {
            Kind::Plt32
        } else {
            Kind::PcRel32
        };
        let mut f = a.fix(foff, foff, 0, 32, kind, sym, e.add, 0);
        f.off = foff;
        a.add_fix(f);
        return Ok(());
    }
    if let Some(cond_s) = mn.strip_prefix('j') {
        if let Some(cond) = cond_code(cond_s) {
            enc.opcode2 = Some(0x80 + cond as u8);
            enc.opcode = 0x0f;
            let e = parse_expr(&ops[0])?;
            let sym = e.sym.ok_or("jcc needs label")?;
            let foff = {
                // emit prefix (none here) + opcode bytes via finish path with empty rm
                let mut buf = vec![0x0f, 0x80 + cond as u8];
                let s0 = a.off();
                buf.extend_from_slice(&[0, 0, 0, 0]);
                a.emit(&buf);
                s0 + 2
            };
            let mut f = a.fix(foff, foff, 0, 32, Kind::PcRel32, sym, e.add, 0);
            f.off = foff;
            a.add_fix(f);
            return Ok(());
        }
    }
    if let Some(cond_s) = mn.strip_prefix("set") {
        if let Some(cond) = cond_code(cond_s) {
            let op = parse(&ops[0])?;
            enc.opcode = 0x0f;
            enc.opcode2 = Some(0x90 + cond as u8);
            enc.reg_field = 0;
            let (rmb, disp) = build_rm(&mut enc, &op)?;
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
    }
    // ---- ret / nop / push-pop reg ----
    match mn.as_str() {
        "ret" => {
            if ops.is_empty() {
                a.emit(&[0xc3]);
            } else {
                let v = super::parse_num(&ops[0]).ok_or("bad ret imm")?;
                a.emit(&[0xc2]);
                a.emit(&(v as u16).to_le_bytes());
            }
            return Ok(());
        }
        "nop" => {
            a.emit(&[0x90]);
            return Ok(());
        }
        "hlt" => {
            a.emit(&[0xf4]);
            return Ok(());
        }
        "mfence" => {
            a.emit(&[0x0f, 0xae, 0xf0]);
            return Ok(());
        }
        "lfence" => {
            a.emit(&[0x0f, 0xae, 0xe8]);
            return Ok(());
        }
        "sfence" => {
            a.emit(&[0x0f, 0xae, 0xf8]);
            return Ok(());
        }
        "pushq" | "pushl" | "pushw" | "push" => {
            let op = parse(&ops[0])?;
            match op {
                Op::Reg(c, _) => {
                    if mode64 {
                        if c >= 8 {
                            a.emit(&[0x41]);
                        }
                        a.emit(&[0x50 + (c & 7) as u8]);
                    } else {
                        a.emit(&[0x50 + (c & 7) as u8]);
                    }
                    return Ok(());
                }
                Op::Imm(e) => {
                    if e.is_num() {
                        if (-128..=127).contains(&e.add) {
                            a.emit(&[0x6a, e.add as u8]);
                        } else {
                            a.emit(&[0x68]);
                            a.emit(&(e.add as u32).to_le_bytes());
                        }
                    } else {
                        return Err("push symbol unsupported".into());
                    }
                    return Ok(());
                }
                Op::Mem(_) => {
                    enc.opcode = 0xff;
                    enc.reg_field = 6;
                    let (rmb, disp) = build_rm(&mut enc, &op)?;
                    return finish_and_emit(a, &enc, &rmb, disp, &None);
                }
                _ => return Err("bad push operand".into()),
            }
        }
        "popq" | "popl" | "popw" | "pop" => {
            let op = parse(&ops[0])?;
            match op {
                Op::Reg(c, _) => {
                    if mode64 && c >= 8 {
                        a.emit(&[0x41]);
                    }
                    a.emit(&[0x58 + (c & 7) as u8]);
                    return Ok(());
                }
                Op::Mem(_) => {
                    enc.opcode = 0x8f;
                    enc.reg_field = 0;
                    let (rmb, disp) = build_rm(&mut enc, &op)?;
                    return finish_and_emit(a, &enc, &rmb, disp, &None);
                }
                _ => return Err("bad pop operand".into()),
            }
        }
        _ => {}
    }
    // ---- cqo / cdq ----
    if mn == "cqo" || mn == "cqto" {
        if mode64 {
            a.emit(&[0x48, 0x99]);
        } else {
            a.emit(&[0x99]);
        }
        return Ok(());
    }
    if mn == "cdq" || mn == "cltd" {
        a.emit(&[0x99]);
        return Ok(());
    }
    if mn == "sahf" {
        a.emit(&[0x9e]);
        return Ok(());
    }

    // ---- generic ALU / mov with suffix (AT&T) or bare (Intel) ----
    let (base, explicit_size): (String, Option<u32>) = if mode64 {
        match size_suffix(&mn) {
            Some((b, sz)) => (b, Some(sz)),
            None => (mn.clone(), None),
        }
    } else {
        (mn.clone(), None)
    };
    let size = explicit_size.unwrap_or(4);
    let infer_sz = |src: &Op, dst: &Op| -> u32 {
        explicit_size.unwrap_or(match (src, dst) {
            (Op::Reg(_, s), _) | (_, Op::Reg(_, s)) => *s,
            _ => 4,
        })
    };
    let alu = is_alu_op(&base);
    if alu {
        // AT&T: op src, dst ; Intel: op dst, src
        let (src_s, dst_s) = if mode64 {
            (ops[0].as_str(), ops[1].as_str())
        } else {
            (ops[1].as_str(), ops[0].as_str())
        };
        let src = parse(src_s.trim().trim_start_matches('*'))?;
        let dst = parse(dst_s)?;
        return encode_alu(a, &mut enc, &base, infer_sz(&src, &dst), &src, &dst, mode64);
    }
    match base.as_str() {
        "mov" | "movabs" => {
            let (src_s, dst_s) = if mode64 {
                (ops[0].as_str(), ops[1].as_str())
            } else {
                (ops[1].as_str(), ops[0].as_str())
            };
            let src = parse(src_s.trim().trim_start_matches('*'))?;
            let dst = parse(dst_s)?;
            return encode_mov(
                a,
                &mut enc,
                infer_sz(&src, &dst),
                base == "movabs",
                &src,
                &dst,
                mode64,
            );
        }
        "movzb" | "movzw" | "movsb" | "movsw" | "movsl" | "movs" | "movz" | "movsx" | "movzx" => {
            return encode_mov_extend(a, &mut enc, &mn, &ops, mode64, &parse);
        }
        "lea" => {
            // AT&T: lea src(mem), dst(reg) ; Intel: lea dst, src
            let (dst_s, src_s) = if mode64 {
                (ops[1].as_str(), ops[0].as_str())
            } else {
                (ops[0].as_str(), ops[1].as_str())
            };
            let dst = parse(dst_s)?;
            let src = parse(src_s)?;
            let (dcode, dsz) = match &dst {
                Op::Reg(c, s) => (*c, *s),
                _ => return Err("lea dst must be register".into()),
            };
            if dsz == 8 {
                enc.rex_w = true;
            }
            set_reg_field(&mut enc, dcode);
            enc.opcode = 0x8d;
            let (rmb, disp) = build_rm(&mut enc, &src)?;
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
        "inc" | "dec" | "neg" | "not" => {
            let op = parse(&ops[0])?;
            let size = if mode64 {
                size
            } else if let Op::Reg(_, s) = op {
                s
            } else {
                size
            };
            let digit = match base.as_str() {
                "inc" => 0,
                "dec" => 1,
                "neg" => 3,
                _ => 2,
            };
            if size == 8 {
                enc.rex_w = true;
            } else if size == 2 {
                enc.prefixes.push(0x66);
            }
            enc.opcode = if matches!(base.as_str(), "inc" | "dec") {
                0xff
            } else if size == 1 {
                0xf6
            } else {
                0xf7
            };
            enc.reg_field = digit;
            let (rmb, disp) = build_rm(&mut enc, &op)?;
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
        "mul" | "div" | "idiv" | "imul" => {
            // one-operand or imul forms
            if ops.len() == 1 {
                let op = parse(&ops[0])?;
                let digit = match base.as_str() {
                    "mul" => 4,
                    "imul" => 5,
                    "div" => 6,
                    _ => 7,
                };
                if size == 8 {
                    enc.rex_w = true;
                } else if size == 2 {
                    enc.prefixes.push(0x66);
                }
                enc.opcode = if size == 1 { 0xf6 } else { 0xf7 };
                enc.reg_field = digit;
                let (rmb, disp) = build_rm(&mut enc, &op)?;
                return finish_and_emit(a, &enc, &rmb, disp, &None);
            }
            if base == "imul" && ops.len() >= 2 {
                return encode_imul(a, &mut enc, size, &ops, mode64, &parse);
            }
            return Err(format!("unsupported {} form", mn));
        }
        "shl" | "shr" | "sar" | "shld" | "shrd" => {
            return encode_shift(a, &mut enc, &base, size, &ops, mode64, &parse);
        }
        "test" => {
            let (src_s, dst_s) = if mode64 {
                (ops[0].as_str(), ops[1].as_str())
            } else {
                (ops[1].as_str(), ops[0].as_str())
            };
            let src = parse(src_s)?;
            let dst = parse(dst_s)?;
            return encode_test(a, &mut enc, size, &src, &dst, mode64);
        }
        "xchg" => {
            // xchgq %rax, %rcx forms via 0x87 or 0x90+r
            let o1 = parse(&ops[0])?;
            let o2 = parse(&ops[1])?;
            if let (Op::Reg(c1, _), Op::Reg(c2, _)) = (&o1, &o2) {
                if size == 8 {
                    enc.rex_w = true;
                }
                if *c1 == 0 && *c2 != 0 {
                    if *c2 >= 8 {
                        enc.rex_b = true;
                    }
                    if size == 2 {
                        enc.prefixes.push(0x66);
                    }
                    enc.opcode = 0x90 + (*c2 & 7) as u8;
                    enc.rm = None;
                    let (rmb, disp) = (Vec::new(), None);
                    return finish_and_emit(a, &enc, &rmb, disp, &None);
                }
                if *c2 == 0 && *c1 != 0 {
                    if *c1 >= 8 {
                        enc.rex_b = true;
                    }
                    if size == 2 {
                        enc.prefixes.push(0x66);
                    }
                    enc.opcode = 0x90 + (*c1 & 7) as u8;
                    let (rmb, disp) = (Vec::new(), None);
                    return finish_and_emit(a, &enc, &rmb, disp, &None);
                }
                enc.opcode = 0x87;
                set_reg_field(&mut enc, *c1);
                let (rmb, disp) = build_rm(&mut enc, &o2)?;
                return finish_and_emit(a, &enc, &rmb, disp, &None);
            }
            return Err("unsupported xchg form".into());
        }
        "bswap" => {
            let op = parse(&ops[0])?;
            if let Op::Reg(c, rsz) = op {
                let sz = if size != 0 { size } else { rsz };
                if sz == 8 {
                    enc.rex_w = true;
                }
                if c >= 8 {
                    enc.rex_b = true;
                }
                enc.opcode = 0x0f;
                enc.opcode2 = Some(0xc8 + (c & 7) as u8);
                enc.rm = None;
                return finish_and_emit(a, &enc, &[], None, &None);
            }
            return Err("bswap requires register".into());
        }
        "bsf" | "bsr" | "popcnt" | "lzcnt" | "tzcnt" => {
            let src = parse(&ops[0])?;
            let dst = parse(&ops[1])?;
            let Op::Reg(dreg, rsz) = dst else {
                return Err(format!("{} destination must be a register", base));
            };
            let sz = if size != 0 { size } else { rsz };
            if sz == 2 {
                enc.prefixes.push(0x66);
            }
            if matches!(base.as_str(), "popcnt" | "lzcnt" | "tzcnt") {
                enc.prefixes.push(0xf3);
            }
            if sz == 8 {
                enc.rex_w = true;
            }
            enc.opcode = 0x0f;
            enc.opcode2 = Some(match base.as_str() {
                "bsf" | "tzcnt" => 0xbc,
                "bsr" | "lzcnt" => 0xbd,
                _ => 0xb8, // popcnt
            });
            set_reg_field(&mut enc, dreg);
            let (rmb, disp) = build_rm(&mut enc, &src)?;
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
        "xadd" => {
            let src = parse(&ops[0])?;
            let dst = parse(&ops[1])?;
            if size == 8 {
                enc.rex_w = true;
            } else if size == 2 {
                enc.prefixes.push(0x66);
            }
            enc.opcode = 0x0f;
            enc.opcode2 = Some(0xc1);
            match &src {
                Op::Reg(c, _) => set_reg_field(&mut enc, *c),
                _ => return Err("xadd src must be reg".into()),
            }
            let (rmb, disp) = build_rm(&mut enc, &dst)?;
            return finish_and_emit(a, &enc, &rmb, disp, &None);
        }
        _ => {}
    }
    Err(format!("unsupported x86 instruction {}", mn))
}

fn constrained_indirect(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('*') || (t.starts_with('%') && !t.contains('('))
}

fn is_alu_op(base: &str) -> bool {
    matches!(
        base,
        "add" | "or" | "adc" | "sbb" | "and" | "sub" | "xor" | "cmp"
    )
}

fn encode_alu(
    a: &mut Asm,
    enc: &mut Enc,
    base: &str,
    size: u32,
    src: &Op,
    dst: &Op,
    mode64: bool,
) -> Result<(), String> {
    let size = if mode64 {
        size
    } else {
        match (src, dst) {
            (Op::Reg(_, s), _) => *s,
            (_, Op::Reg(_, s)) => *s,
            _ => size,
        }
    };
    if size == 8 {
        enc.rex_w = true;
    } else if size == 2 {
        enc.prefixes.push(0x66);
    }
    let (op_rm_reg, op_reg_rm) = alu_opcode(base);
    let adjust = |op: u8| -> u8 {
        if size == 1 {
            op - 1
        } else {
            op
        }
    };
    match (src, dst) {
        (Op::Imm(e), dst_op) => {
            enc.reg_field = alu_digit(base);
            let grp_op = match size {
                1 => 0x80u8,
                _ => 0x81u8,
            };
            enc.opcode = grp_op;
            let imm_enc = if e.is_num() {
                if size == 1 {
                    ImmEnc::I8(e.add)
                } else if size == 2 {
                    if (-128..=127).contains(&e.add) {
                        enc.opcode = 0x83;
                        ImmEnc::I8(e.add)
                    } else {
                        ImmEnc::I16(e.add)
                    }
                } else if (-128..=127).contains(&e.add) {
                    enc.opcode = 0x83;
                    ImmEnc::I8(e.add)
                } else {
                    ImmEnc::I32(e.add)
                }
            } else {
                ImmEnc::Sym(
                    e.clone(),
                    if mode64 { Kind::Abs32S } else { Kind::Abs32 },
                    if size == 2 { 2 } else { 4 },
                )
            };
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &Some(imm_enc))
        }
        (Op::Reg(sc, _), Op::Reg(_dc, _)) => {
            enc.opcode = adjust(op_rm_reg);
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (Op::Reg(sc, _), dst_op) => {
            enc.opcode = adjust(op_rm_reg);
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (src_op, Op::Reg(dc, _)) => {
            enc.opcode = adjust(op_reg_rm);
            match src_op {
                Op::Mem(_) | Op::Xmm(_) => {}
                _ => return Err("bad alu src".into()),
            }
            set_reg_field(enc, *dc);
            let (rmb, disp) = build_rm(enc, src_op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (src_op, dst_op) => {
            // mem, mem not encodable
            let _ = (src_op, dst_op);
            Err("alu mem,mem not encodable".into())
        }
    }
}

fn encode_mov(
    a: &mut Asm,
    enc: &mut Enc,
    size: u32,
    movabs: bool,
    src: &Op,
    dst: &Op,
    mode64: bool,
) -> Result<(), String> {
    let size = if mode64 {
        size
    } else {
        match (src, dst) {
            (Op::Reg(_, s), _) => *s,
            (_, Op::Reg(_, s)) => *s,
            _ => size,
        }
    };
    if size == 8 {
        enc.rex_w = true;
    } else if size == 2 {
        enc.prefixes.push(0x66);
    }
    match (src, dst) {
        (Op::Imm(e), Op::Reg(dc, dsz)) => {
            if movabs && *dsz == 8 && e.is_num() {
                if *dc >= 8 {
                    enc.rex_b = true;
                }
                enc.opcode = 0xb8 + (*dc & 7) as u8;
                let (rmb, disp) = (Vec::new(), None);
                return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I64(e.add as u64)));
            }
            if e.is_num() {
                let v = e.add;
                match size {
                    8 => {
                        enc.opcode = 0xc7;
                        enc.reg_field = 0;
                        let (rmb, disp) = build_rm(enc, dst)?;
                        return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I32(v)));
                    }
                    4 => {
                        if *dc >= 8 {
                            enc.rex_b = true;
                        }
                        enc.opcode = 0xb8 + (*dc & 7) as u8;
                        let (rmb, disp) = (Vec::new(), None);
                        return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I32(v)));
                    }
                    2 => {
                        if *dc >= 8 {
                            enc.rex_b = true;
                        }
                        enc.opcode = 0xb8 + (*dc & 7) as u8;
                        let (rmb, disp) = (Vec::new(), None);
                        return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I16(v)));
                    }
                    _ => {
                        if *dc >= 8 {
                            enc.rex_b = true;
                        }
                        enc.opcode = 0xb0 + (*dc & 7) as u8;
                        let (rmb, disp) = (Vec::new(), None);
                        return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I8(v)));
                    }
                }
            }
            // symbolic immediate to register: B8+r forms (movabs = imm64)
            if movabs && mode64 {
                if *dc >= 8 {
                    enc.rex_b = true;
                }
                enc.opcode = 0xb8 + (*dc & 7) as u8;
                let (rmb, disp) = (Vec::new(), None);
                return finish_and_emit(
                    a,
                    enc,
                    &rmb,
                    disp,
                    &Some(ImmEnc::Sym(e.clone(), Kind::Abs64, 8)),
                );
            }
            if *dc >= 8 {
                enc.rex_b = true;
            }
            let kind = if mode64 { Kind::Abs32S } else { Kind::Abs32 };
            match size {
                1 => {
                    enc.opcode = 0xb0 + (*dc & 7) as u8;
                    let (rmb, disp) = (Vec::new(), None);
                    finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::Sym(e.clone(), kind, 1)))
                }
                2 => {
                    enc.opcode = 0xb8 + (*dc & 7) as u8;
                    let (rmb, disp) = (Vec::new(), None);
                    finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::Sym(e.clone(), kind, 2)))
                }
                _ => {
                    enc.opcode = 0xb8 + (*dc & 7) as u8;
                    let (rmb, disp) = (Vec::new(), None);
                    finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::Sym(e.clone(), kind, 4)))
                }
            }
        }
        (Op::Imm(e), dst_op) => {
            enc.opcode = if size == 1 { 0xc6 } else { 0xc7 };
            enc.reg_field = 0;
            let imm_enc = if e.is_num() {
                match size {
                    1 => ImmEnc::I8(e.add),
                    2 => ImmEnc::I16(e.add),
                    _ => ImmEnc::I32(e.add),
                }
            } else {
                ImmEnc::Sym(
                    e.clone(),
                    if mode64 { Kind::Abs32S } else { Kind::Abs32 },
                    if size == 2 { 2 } else { 4 },
                )
            };
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &Some(imm_enc))
        }
        (Op::Reg(sc, _), Op::Reg(_dc, _)) => {
            enc.opcode = if size == 1 { 0x88 } else { 0x89 };
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (Op::Reg(sc, _), dst_op) => {
            enc.opcode = if size == 1 { 0x88 } else { 0x89 };
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (src_op, Op::Reg(dc, _)) => {
            enc.opcode = if size == 1 { 0x8a } else { 0x8b };
            set_reg_field(enc, *dc);
            let (rmb, disp) = build_rm(enc, src_op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        _ => Err("bad mov form".into()),
    }
}

fn encode_mov_extend(
    a: &mut Asm,
    enc: &mut Enc,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Result<(), String> {
    // forms: movzbq/movsbq/movzwq/movswq/movslq (AT&T src,dst), movsx/movzx (Intel dst,src)
    let _ = mode64;
    let (src_s, dst_s) =
        if mn.starts_with("movs") && mn != "movsx" || mn.starts_with("movz") && mn != "movzx" {
            // AT&T: src first
            (ops[0].as_str(), ops[1].as_str())
        } else if mn == "movsx" || mn == "movzx" {
            (ops[1].as_str(), ops[0].as_str())
        } else {
            (ops[0].as_str(), ops[1].as_str())
        };
    let src = parse(src_s)?;
    let dst = parse(dst_s)?;
    let (dc, dsz) = match &dst {
        Op::Reg(c, s) => (*c, *s),
        _ => return Err("mov-extend dst must be reg".into()),
    };
    let ssize = match &src {
        Op::Reg(_, s) => *s,
        Op::Mem(_) => {
            // infer from operand text (Intel ptr sizes) or mnemonic (AT&T)
            if src_s.contains("byte") || mn.contains('b') {
                1
            } else if src_s.contains("word") || mn.contains('w') {
                2
            } else {
                4
            }
        }
        _ => return Err("bad mov-extend src".into()),
    };
    if dsz == 8 {
        enc.rex_w = true;
    } else if dsz == 2 {
        enc.prefixes.push(0x66);
    }
    enc.opcode2 = Some(match (mn.starts_with("movs") || mn == "movsx", ssize) {
        (true, 1) => 0xbe,
        (true, 2) => 0xbf,
        (true, _) => 0xbf,
        (false, 1) => 0xb6,
        (false, _) => 0xb7,
    });
    if mn == "movslq" || mn.contains("movsl") {
        enc.opcode2 = Some(0x63);
        enc.opcode = 0x63;
        enc.opcode2 = None;
    }
    enc.opcode = 0x0f;
    if mn == "movslq" || mn.contains("movsl") {
        enc.opcode = 0x63;
        enc.opcode2 = None;
    }
    set_reg_field(enc, dc);
    let (rmb, disp) = build_rm(enc, &src)?;
    finish_and_emit(a, enc, &rmb, disp, &None)
}

fn encode_imul(
    a: &mut Asm,
    enc: &mut Enc,
    size: u32,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Result<(), String> {
    if ops.len() == 3 {
        // AT&T: imul imm, src, dst ; Intel: imul dst, src, imm
        let (dst_s, src_s, imm_s) = if mode64 {
            (ops[2].as_str(), ops[1].as_str(), ops[0].as_str())
        } else {
            (ops[0].as_str(), ops[1].as_str(), ops[2].as_str())
        };
        let dst = parse(dst_s)?;
        let src = parse(src_s)?;
        let imm = parse(imm_s)?;
        let (dc, _) = match &dst {
            Op::Reg(c, s) => (*c, *s),
            _ => return Err("imul dst reg".into()),
        };
        if size == 8 {
            enc.rex_w = true;
        } else if size == 2 {
            enc.prefixes.push(0x66);
        }
        let (ie, _) = match &imm {
            Op::Imm(e) => (e.clone(), ()),
            _ => return Err("imul imm".into()),
        };
        if ie.is_num() && (-128..=127).contains(&ie.add) {
            enc.opcode = 0x6b;
            set_reg_field(enc, dc);
            let (rmb, disp) = build_rm(enc, &src)?;
            return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I8(ie.add)));
        }
        enc.opcode = 0x69;
        set_reg_field(enc, dc);
        let (rmb, disp) = build_rm(enc, &src)?;
        return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I32(ie.add)));
    }
    if ops.len() == 2 {
        let o1 = parse(&ops[0])?;
        let o2 = parse(&ops[1])?;
        // AT&T: imul src, dst (reg) ; Intel: imul dst, src
        let (src, dst) = if mode64 { (&o1, &o2) } else { (&o2, &o1) };
        if let Op::Imm(ie) = src {
            // imul reg, imm  ==  imul reg, reg, imm
            let (dc, _) = match dst {
                Op::Reg(c, s) => (*c, *s),
                _ => return Err("imul dst reg".into()),
            };
            if size == 8 {
                enc.rex_w = true;
            } else if size == 2 {
                enc.prefixes.push(0x66);
            }
            if ie.is_num() && (-128..=127).contains(&ie.add) {
                enc.opcode = 0x6b;
                set_reg_field(enc, dc);
                let (rmb, disp) = build_rm(enc, dst)?;
                return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I8(ie.add)));
            }
            enc.opcode = 0x69;
            set_reg_field(enc, dc);
            let (rmb, disp) = build_rm(enc, dst)?;
            return finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I32(ie.add)));
        }
        let (dc, _) = match dst {
            Op::Reg(c, s) => (*c, *s),
            _ => return Err("imul dst reg".into()),
        };
        if size == 8 {
            enc.rex_w = true;
        } else if size == 2 {
            enc.prefixes.push(0x66);
        }
        enc.opcode = 0x0f;
        enc.opcode2 = Some(0xaf);
        set_reg_field(enc, dc);
        let (rmb, disp) = build_rm(enc, src)?;
        return finish_and_emit(a, enc, &rmb, disp, &None);
    }
    Err("bad imul".into())
}

fn encode_shift(
    a: &mut Asm,
    enc: &mut Enc,
    base: &str,
    size: u32,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Result<(), String> {
    let digit: u32 = match base {
        "shl" => 4,
        "shr" => 5,
        "sar" => 7,
        "shld" => 0,
        "shrd" => 0,
        _ => 0,
    };
    if size == 8 {
        enc.rex_w = true;
    } else if size == 2 {
        enc.prefixes.push(0x66);
    }
    if base == "shld" || base == "shrd" {
        // shld/shrd dst, src, count (Intel)
        enc.opcode = 0x0f;
        enc.opcode2 = Some(if base == "shld" { 0xa4 } else { 0xac });
        let dst = parse(&ops[0])?;
        let src = parse(&ops[1])?;
        let cnt = parse(&ops[2])?;
        let (sc, _) = match &src {
            Op::Reg(c, s) => (*c, *s),
            _ => return Err("shld src reg".into()),
        };
        set_reg_field(enc, sc);
        let imm_enc = match &cnt {
            Op::Imm(e) if e.is_num() => Some(ImmEnc::I8(e.add)),
            Op::Reg(c, _) if *c == 1 => None, // %cl form uses A5/AD
            _ => return Err("shld count".into()),
        };
        if imm_enc.is_none() {
            enc.opcode2 = Some(if base == "shld" { 0xa5 } else { 0xad });
        }
        let (rmb, disp) = build_rm(enc, &dst)?;
        return finish_and_emit(a, enc, &rmb, disp, &imm_enc);
    }
    // AT&T: shift count, dst ; Intel: dst, count
    let (cnt_s, dst_s) = if mode64 {
        (ops[0].as_str(), ops[1].as_str())
    } else {
        (ops[1].as_str(), ops[0].as_str())
    };
    let dst = parse(dst_s)?;
    let cnt = parse(cnt_s)?;
    enc.reg_field = digit;
    match &cnt {
        Op::Imm(e) if e.is_num() => {
            if e.add == 1 {
                enc.opcode = if size == 1 { 0xd0 } else { 0xd1 };
                let (rmb, disp) = build_rm(enc, &dst)?;
                finish_and_emit(a, enc, &rmb, disp, &None)
            } else {
                enc.opcode = if size == 1 { 0xc0 } else { 0xc1 };
                let (rmb, disp) = build_rm(enc, &dst)?;
                finish_and_emit(a, enc, &rmb, disp, &Some(ImmEnc::I8(e.add)))
            }
        }
        Op::Reg(1, _) => {
            enc.opcode = if size == 1 { 0xd2 } else { 0xd3 };
            let (rmb, disp) = build_rm(enc, &dst)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        _ => Err("bad shift count".into()),
    }
}

fn encode_test(
    a: &mut Asm,
    enc: &mut Enc,
    size: u32,
    src: &Op,
    dst: &Op,
    _mode64: bool,
) -> Result<(), String> {
    if size == 8 {
        enc.rex_w = true;
    } else if size == 2 {
        enc.prefixes.push(0x66);
    }
    match (src, dst) {
        (Op::Imm(e), dst_op) => {
            enc.reg_field = 0;
            enc.opcode = if size == 1 { 0xf6 } else { 0xf7 };
            let ie = if e.is_num() {
                match size {
                    1 => ImmEnc::I8(e.add),
                    2 => ImmEnc::I16(e.add),
                    _ => ImmEnc::I32(e.add),
                }
            } else {
                return Err("test with symbol imm unsupported".into());
            };
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &Some(ie))
        }
        (Op::Reg(sc, _), Op::Reg(_dc, _)) => {
            enc.opcode = if size == 1 { 0x84 } else { 0x85 };
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        (Op::Reg(sc, _), dst_op) => {
            enc.opcode = if size == 1 { 0x84 } else { 0x85 };
            set_reg_field(enc, *sc);
            let (rmb, disp) = build_rm(enc, dst_op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        }
        _ => Err("bad test form".into()),
    }
}

fn encode_sse(
    a: &mut Asm,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Option<Result<(), String>> {
    if !mode64 {
        return None;
    }
    let mut enc = Enc::new(mode64);
    let two = |a: &mut Asm,
               enc: &mut Enc,
               opc2: u8,
               prefix: u8,
               src: &Op,
               dst: &Op|
     -> Result<(), String> {
        if prefix != 0 {
            enc.prefixes.push(prefix);
        }
        enc.opcode = 0x0f;
        enc.opcode2 = Some(opc2);
        match (src, dst) {
            (Op::Xmm(_sc), Op::Xmm(dc)) => {
                set_reg_field(enc, *dc);
                let (rmb, disp) = build_rm(enc, src)?;
                finish_and_emit(a, enc, &rmb, disp, &None)
            }
            (Op::Mem(_), Op::Xmm(dc)) => {
                set_reg_field(enc, *dc);
                let (rmb, disp) = build_rm(enc, src)?;
                finish_and_emit(a, enc, &rmb, disp, &None)
            }
            (Op::Xmm(sc), dst_op) => {
                // store form: reg field = src xmm, rm = dst
                enc.opcode2 = Some(opc2 + 1);
                set_reg_field(enc, *sc);
                let (rmb, disp) = build_rm(enc, dst_op)?;
                finish_and_emit(a, enc, &rmb, disp, &None)
            }
            _ => Err("bad sse operand".into()),
        }
    };
    match mn {
        "movdqu" | "movdqa" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let prefix = if mn == "movdqu" { 0xf3 } else { 0x66 };
            enc.prefixes.push(prefix);
            enc.opcode = 0x0f;
            let (op2, reg_op, rm_op) = if let Op::Xmm(_) = &dst {
                (0x6f, &dst, &src)
            } else {
                (0x7f, &src, &dst)
            };
            enc.opcode2 = Some(op2);
            let Op::Xmm(rc) = reg_op else {
                return Some(Err("bad movdq operand".into()));
            };
            set_reg_field(&mut enc, *rc);
            let r = build_rm(&mut enc, rm_op)
                .and_then(|(rmb, disp)| finish_and_emit(a, &enc, &rmb, disp, &None));
            Some(r)
        }
        "pshufd" => {
            let (imm_op, src_op, dst_op) = if mode64 {
                (&ops[0], &ops[1], &ops[2])
            } else {
                (&ops[2], &ops[1], &ops[0])
            };
            let imm = match parse(imm_op) {
                Ok(Op::Imm(e)) if e.sym.is_none() => e.add,
                _ => return Some(Err("pshufd expects imm8".into())),
            };
            let src = match parse(src_op) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(dst_op) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Op::Xmm(dc) = dst else {
                return Some(Err("pshufd dst must be xmm".into()));
            };
            enc.prefixes.push(0x66);
            enc.opcode = 0x0f;
            enc.opcode2 = Some(0x70);
            set_reg_field(&mut enc, dc);
            let r = build_rm(&mut enc, &src).and_then(|(rmb, disp)| {
                finish_and_emit(a, &enc, &rmb, disp, &Some(ImmEnc::I8(imm)))
            });
            Some(r)
        }
        "pinsrw" | "pextrw" => {
            if ops.len() != 3 {
                return Some(Err(format!("{} expects 3 operands", mn)));
            }
            let (imm_op, src_op, dst_op) = if mode64 {
                (&ops[0], &ops[1], &ops[2])
            } else {
                (&ops[2], &ops[1], &ops[0])
            };
            let imm = match parse(imm_op) {
                Ok(Op::Imm(e)) if e.sym.is_none() => e.add,
                _ => return Some(Err(format!("{} expects imm8", mn))),
            };
            let src = match parse(src_op) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(dst_op) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            enc.prefixes.push(0x66);
            enc.opcode = 0x0f;
            if mn == "pinsrw" {
                let Op::Xmm(dc) = dst else {
                    return Some(Err("pinsrw dst must be xmm".into()));
                };
                enc.opcode2 = Some(0xc4);
                set_reg_field(&mut enc, dc);
                let r = build_rm(&mut enc, &src).and_then(|(rmb, disp)| {
                    finish_and_emit(a, &enc, &rmb, disp, &Some(ImmEnc::I8(imm)))
                });
                Some(r)
            } else {
                let Op::Xmm(sc) = src else {
                    return Some(Err("pextrw src must be xmm".into()));
                };
                let Op::Reg(dc, _) = dst else {
                    return Some(Err("pextrw dst must be reg".into()));
                };
                enc.opcode2 = Some(0xc5);
                set_reg_field(&mut enc, dc);
                let r = build_rm(&mut enc, &Op::Xmm(sc)).and_then(|(rmb, disp)| {
                    finish_and_emit(a, &enc, &rmb, disp, &Some(ImmEnc::I8(imm)))
                });
                Some(r)
            }
        }
        "movsd" | "movss" => {
            // AT&T movsd src, dst : load = F2 0F 10, store = F2 0F 11
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let prefix = if mn == "movsd" { 0xf2 } else { 0xf3 };
            let r = match (&src, &dst) {
                (Op::Xmm(_), Op::Xmm(_)) | (Op::Mem(_), Op::Xmm(_)) => {
                    two(a, &mut enc, 0x10, prefix, &src, &dst)
                }
                (Op::Xmm(_), Op::Mem(_)) => two(a, &mut enc, 0x10, prefix, &src, &dst),
                _ => Err("bad movs".into()),
            };
            Some(r)
        }
        "movaps" | "movups" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let r = two(a, &mut enc, 0x10, 0, &src, &dst);
            Some(r)
        }
        "movapd" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let r = two(a, &mut enc, 0x28, 0x66, &src, &dst);
            Some(r)
        }
        "pxor" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(two(a, &mut enc, 0xef, 0x66, &src, &dst))
        }
        // SSE/SSE2 reg-reg ops (0F escape, optional legacy prefix).
        "paddb" | "paddw" | "paddd" | "paddq" | "psubb" | "psubw" | "psubd" | "psubq"
        | "pmullw" | "pmuludq" | "pmulhuw" | "pmulhw" | "pmaddwd" | "pavgb" | "pavgw" | "pand"
        | "pandn" | "por" | "pcmpeqb" | "pcmpeqw" | "pcmpeqd" | "pcmpgtb" | "pcmpgtw"
        | "pcmpgtd" | "psadbw" | "packuswb" | "packsswb" | "packssdw" | "pminub" | "pmaxub"
        | "pminsw" | "pmaxsw" | "punpcklbw" | "punpckhbw" | "punpcklwd" | "punpckhwd"
        | "punpckldq" | "punpckhdq" | "punpcklqdq" | "punpckhqdq" | "addps" | "subps" | "mulps"
        | "divps" | "minps" | "maxps" | "addpd" | "subpd" | "mulpd" | "divpd" | "minpd"
        | "maxpd" | "sqrtps" | "sqrtpd" | "rsqrtps" | "rcpps" | "sqrtss" | "rsqrtss" | "rcpss"
        | "unpcklps" | "unpckhps" | "unpcklpd" | "unpckhpd" | "movhlps" | "movlhps" | "haddps"
        | "hsubps" | "haddpd" | "hsubpd" | "addsubps" | "addsubpd" | "psllw" | "pslld"
        | "psllq" | "psrlw" | "psrld" | "psrlq" | "psraw" | "psrad" | "pslldq" | "psrldq"
        | "cvtps2pd" | "cvtpd2ps" | "cvttps2dq" | "cvtps2dq" | "cvtdq2ps" | "cvtdq2pd"
        | "cvtpd2dq" | "cvttpd2dq" | "cvtss2sd" | "cvtsd2ss" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Op::Imm(e) = &src {
                if let (Op::Xmm(d), true) = (&dst, e.is_num()) {
                    let grp = match mn {
                        "psllw" => Some((0x71u8, 6u8)),
                        "pslld" => Some((0x72u8, 6u8)),
                        "psllq" => Some((0x73u8, 6u8)),
                        "psrlw" => Some((0x71u8, 2u8)),
                        "psrld" => Some((0x72u8, 2u8)),
                        "psrlq" => Some((0x73u8, 2u8)),
                        "psraw" => Some((0x71u8, 4u8)),
                        "psrad" => Some((0x72u8, 4u8)),
                        "pslldq" => Some((0x73u8, 7u8)),
                        "psrldq" => Some((0x73u8, 3u8)),
                        _ => None,
                    };
                    if let Some((opc, ext)) = grp {
                        let mut buf = Vec::with_capacity(6);
                        buf.push(0x66);
                        if *d >= 8 {
                            buf.push(0x41);
                        }
                        buf.push(0x0f);
                        buf.push(opc);
                        buf.push(0xc0 | (ext << 3) | (*d as u8 & 7));
                        buf.push(e.add as u8);
                        a.emit(&buf);
                        return Some(Ok(()));
                    }
                }
            }
            let (opc, prefix): (u8, u8) = match mn {
                "paddb" => (0xfc, 0x66),
                "paddw" => (0xfd, 0x66),
                "paddd" => (0xfe, 0x66),
                "paddq" => (0xd4, 0x66),
                "psubb" => (0xf8, 0x66),
                "psubw" => (0xf9, 0x66),
                "psubd" => (0xfa, 0x66),
                "psubq" => (0xfb, 0x66),
                "pmullw" => (0xd5, 0x66),
                "pmuludq" => (0xf4, 0x66),
                "pmulhuw" => (0xe4, 0x66),
                "pmulhw" => (0xe5, 0x66),
                "pmaddwd" => (0xf5, 0x66),
                "pavgb" => (0xe0, 0x66),
                "pavgw" => (0xe3, 0x66),
                "pand" => (0xdb, 0x66),
                "pandn" => (0xdf, 0x66),
                "por" => (0xeb, 0x66),
                "pcmpeqb" => (0x74, 0x66),
                "pcmpeqw" => (0x75, 0x66),
                "pcmpeqd" => (0x76, 0x66),
                "pcmpgtb" => (0x64, 0x66),
                "pcmpgtw" => (0x65, 0x66),
                "pcmpgtd" => (0x66, 0x66),
                "psadbw" => (0xf6, 0x66),
                "packuswb" => (0x67, 0x66),
                "packsswb" => (0x63, 0x66),
                "packssdw" => (0x6b, 0x66),
                "pminub" => (0xda, 0x66),
                "pmaxub" => (0xde, 0x66),
                "pminsw" => (0xea, 0x66),
                "pmaxsw" => (0xee, 0x66),
                "punpcklbw" => (0x60, 0x66),
                "punpckhbw" => (0x68, 0x66),
                "punpcklwd" => (0x61, 0x66),
                "punpckhwd" => (0x69, 0x66),
                "punpckldq" => (0x62, 0x66),
                "punpckhdq" => (0x6a, 0x66),
                "punpcklqdq" => (0x6c, 0x66),
                "punpckhqdq" => (0x6d, 0x66),
                "addps" => (0x58, 0),
                "subps" => (0x5c, 0),
                "mulps" => (0x59, 0),
                "divps" => (0x5e, 0),
                "minps" => (0x5d, 0),
                "maxps" => (0x5f, 0),
                "addpd" => (0x58, 0x66),
                "subpd" => (0x5c, 0x66),
                "mulpd" => (0x59, 0x66),
                "divpd" => (0x5e, 0x66),
                "minpd" => (0x5d, 0x66),
                "maxpd" => (0x5f, 0x66),
                "sqrtps" => (0x51, 0),
                "sqrtpd" => (0x51, 0x66),
                "rsqrtps" => (0x52, 0),
                "rcpps" => (0x53, 0),
                "sqrtss" => (0x51, 0xf3),
                "rsqrtss" => (0x52, 0xf3),
                "rcpss" => (0x53, 0xf3),
                "unpcklps" => (0x14, 0),
                "unpckhps" => (0x15, 0),
                "unpcklpd" => (0x14, 0x66),
                "unpckhpd" => (0x15, 0x66),
                "movhlps" => (0x12, 0),
                "movlhps" => (0x16, 0),
                "haddps" => (0x7c, 0xf2),
                "hsubps" => (0x7d, 0xf2),
                "haddpd" => (0x7c, 0x66),
                "hsubpd" => (0x7d, 0x66),
                "addsubps" => (0xd0, 0xf2),
                "addsubpd" => (0xd0, 0x66),
                "psllw" => (0xf1, 0x66),
                "pslld" => (0xf2, 0x66),
                "psllq" => (0xf3, 0x66),
                "psrlw" => (0xd1, 0x66),
                "psrld" => (0xd2, 0x66),
                "psrlq" => (0xd3, 0x66),
                "psraw" => (0xe1, 0x66),
                "psrad" => (0xe2, 0x66),
                "cvtps2pd" => (0x5a, 0),
                "cvtpd2ps" => (0x5a, 0x66),
                "cvttps2dq" => (0x5b, 0xf3),
                "cvtps2dq" => (0x5b, 0x66),
                "cvtdq2ps" => (0x5b, 0),
                "cvtdq2pd" => (0xe6, 0xf3),
                "cvtpd2dq" => (0xe6, 0xf2),
                "cvttpd2dq" => (0xe6, 0x66),
                "cvtss2sd" => (0x5a, 0xf3),
                "cvtsd2ss" => (0x5a, 0xf2),
                _ => unreachable!(),
            };
            Some(two(a, &mut enc, opc, prefix, &src, &dst))
        }
        "pause" => {
            a.emit(&[0xf3, 0x90]);
            Some(Ok(()))
        }
        "pshufb" | "pabsb" | "pabsw" | "pabsd" | "pmovsxbd" | "pmovzxbd" | "pmulld" | "pminsb"
        | "pmaxsb" | "pminsd" | "pmaxsd" | "pminuw" | "pmaxuw" | "pminud" | "pmaxud" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let opc3 = match mn {
                "pshufb" => 0x00,
                "pabsb" => 0x1c,
                "pabsw" => 0x1d,
                "pabsd" => 0x1e,
                "pmovsxbd" => 0x21,
                "pmovzxbd" => 0x31,
                "pmulld" => 0x40,
                "pminsb" => 0x38,
                "pmaxsb" => 0x3c,
                "pminsd" => 0x39,
                "pmaxsd" => 0x3d,
                "pminuw" => 0x3a,
                "pmaxuw" => 0x3e,
                "pminud" => 0x3b,
                "pmaxud" => 0x3f,
                _ => unreachable!(),
            };
            enc.prefixes.push(0x66);
            enc.opcode2 = Some(0x38);
            enc.opcode3 = Some(opc3);
            let dst_reg = match &dst {
                Op::Xmm(c) | Op::Reg(c, _) => *c,
                _ => return Some(Err("sse4 destination must be register".into())),
            };
            set_reg_field(&mut enc, dst_reg);
            Some(match build_rm(&mut enc, &src) {
                Ok((rmb, disp)) => finish_and_emit(a, &enc, &rmb, disp, &None),
                Err(e) => Err(e),
            })
        }
        "roundps" | "roundpd" | "roundss" | "roundsd" | "blendps" | "blendpd" | "pblendw"
        | "pextrd" | "pinsrd" => {
            if ops.len() < 3 {
                return Some(Err(format!("{} needs 3 operands", mn)));
            }
            let imm = match parse(&ops[0]) {
                Ok(Op::Imm(e)) => e.add as u8,
                _ => return Some(Err(format!("{} needs immediate operand", mn))),
            };
            let src = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[2]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let opc3 = match mn {
                "roundps" => 0x08,
                "roundpd" => 0x09,
                "roundss" => 0x0a,
                "roundsd" => 0x0b,
                "blendps" => 0x0c,
                "blendpd" => 0x0d,
                "pblendw" => 0x0e,
                "pextrd" => 0x16,
                "pinsrd" => 0x22,
                _ => unreachable!(),
            };
            enc.prefixes.push(0x66);
            enc.opcode2 = Some(0x3a);
            enc.opcode3 = Some(opc3);
            let (reg_op, rm_op) = if mn == "pextrd" {
                (&src, &dst)
            } else {
                (&dst, &src)
            };
            let rcode = match reg_op {
                Op::Xmm(c) | Op::Reg(c, _) => *c,
                _ => return Some(Err("sse4 register operand expected".into())),
            };
            set_reg_field(&mut enc, rcode);
            Some(match build_rm(&mut enc, rm_op) {
                Ok((rmb, disp)) => {
                    finish_and_emit(a, &enc, &rmb, disp, &Some(ImmEnc::I8(imm as i64)))
                }
                Err(e) => Err(e),
            })
        }
        "movntps" | "movntpd" | "movntdq" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Op::Xmm(sc) = src else {
                return Some(Err("movnt source must be xmm".into()));
            };
            if mn != "movntps" {
                enc.prefixes.push(0x66);
            }
            enc.opcode2 = Some(if mn == "movntdq" { 0xe7 } else { 0x2b });
            set_reg_field(&mut enc, sc);
            Some(match build_rm(&mut enc, &dst) {
                Ok((rmb, disp)) => finish_and_emit(a, &enc, &rmb, disp, &None),
                Err(e) => Err(e),
            })
        }
        "addsd" | "subsd" | "mulsd" | "divsd" | "addss" | "subss" | "mulss" | "divss" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (opc, prefix) = match mn {
                "addsd" => (0x58, 0xf2),
                "subsd" => (0x5c, 0xf2),
                "mulsd" => (0x59, 0xf2),
                "divsd" => (0x5e, 0xf2),
                "addss" => (0x58, 0xf3),
                "subss" => (0x5c, 0xf3),
                "mulss" => (0x59, 0xf3),
                _ => (0x5e, 0xf3),
            };
            Some(two(a, &mut enc, opc, prefix, &src, &dst))
        }
        "cvtsi2sd" | "cvtsi2sdq" | "cvtsi2sdl" | "cvtsi2ss" | "cvtsi2ssq" | "cvtsi2ssl" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let prefix = if mn.starts_with("cvtsi2sd") {
                0xf2
            } else {
                0xf3
            };
            enc.prefixes.push(prefix);
            if matches!(src, Op::Reg(_, 8)) {
                enc.rex_w = true;
            }
            enc.opcode = 0x0f;
            enc.opcode2 = Some(0x2a);
            match &dst {
                Op::Xmm(dc) => {
                    set_reg_field(&mut enc, *dc);
                    let (rmb, disp) = match build_rm(&mut enc, &src) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                _ => Some(Err("cvtsi2sd dst xmm".into())),
            }
        }
        "cvttsd2si" | "cvttsd2siq" | "cvttsd2sil" | "cvttss2si" | "cvttss2siq" | "cvttss2sil" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            enc.prefixes.push(0xf2);
            if matches!(dst, Op::Reg(_, 8)) {
                enc.rex_w = true;
            }
            enc.opcode = 0x0f;
            enc.opcode2 = Some(0x2c);
            match &dst {
                Op::Reg(dc, _) => {
                    set_reg_field(&mut enc, *dc);
                    let (rmb, disp) = match build_rm(&mut enc, &src) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                _ => Some(Err("cvttsd2si dst reg".into())),
            }
        }
        "ucomisd" | "ucomiss" => {
            let src = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match parse(&ops[1]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let prefix = if mn == "ucomisd" { 0x66 } else { 0 };
            Some(two(a, &mut enc, 0x2e, prefix, &src, &dst))
        }
        "movd" | "movq" => {
            // AT&T generic movq/movd (no xmm operand) falls through to the
            // generic mov handler.
            let src0 = parse(&ops[0]);
            let dst0 = parse(&ops[1]);
            let has_xmm = matches!(src0, Ok(Op::Xmm(_))) || matches!(dst0, Ok(Op::Xmm(_)));
            if !has_xmm {
                return None;
            }
            let src = match src0 {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dst = match dst0 {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            enc.prefixes.push(0x66);
            // to xmm: 0F 6E ; to gp: 0F 7E (movq xmm->reg also 0F D6? backend uses 0F 7E from probe)
            match (&src, &dst) {
                (Op::Reg(sc, sz), Op::Xmm(dc)) => {
                    if *sz == 8 {
                        enc.rex_w = true;
                    }
                    if *sc >= 8 {
                        enc.rex_b = true;
                    }
                    enc.opcode = 0x0f;
                    enc.opcode2 = Some(0x6e);
                    set_reg_field(&mut enc, *dc);
                    let (rmb, disp) = match build_rm(&mut enc, &src) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                (Op::Xmm(sc), Op::Reg(_dc, sz)) => {
                    if *sz == 8 {
                        enc.rex_w = true;
                    }
                    enc.opcode = 0x0f;
                    enc.opcode2 = Some(0x7e);
                    set_reg_field(&mut enc, *sc);
                    let (rmb, disp) = match build_rm(&mut enc, &dst) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                (Op::Xmm(sc), Op::Xmm(_dc)) => {
                    enc.opcode = 0x0f;
                    enc.opcode2 = Some(0x7e);
                    enc.rex_w = true;
                    set_reg_field(&mut enc, *sc);
                    let (rmb, disp) = match build_rm(&mut enc, &dst) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                (Op::Mem(_), Op::Xmm(dc)) => {
                    // movq mem -> xmm: F3 0F 7E (prefix was set to 0x66 above; no REX.W)
                    enc.prefixes = vec![0xf3];
                    enc.opcode = 0x0f;
                    enc.opcode2 = Some(0x7e);
                    set_reg_field(&mut enc, *dc);
                    let (rmb, disp) = match build_rm(&mut enc, &src) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                (Op::Xmm(sc), Op::Mem(_)) => {
                    enc.rex_w = true;
                    enc.opcode = 0x0f;
                    enc.opcode2 = Some(0xd6);
                    set_reg_field(&mut enc, *sc);
                    let (rmb, disp) = match build_rm(&mut enc, &dst) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    Some(finish_and_emit(a, &enc, &rmb, disp, &None))
                }
                _ => Some(Err("bad movd/movq sse form".into())),
            }
        }
        _ => None,
    }
}

fn encode_x87(
    a: &mut Asm,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Option<Result<(), String>> {
    let mut enc = Enc::new(mode64);
    let memop =
        |a: &mut Asm, enc: &mut Enc, opcode: u8, digit: u32, op: &Op| -> Result<(), String> {
            enc.opcode = opcode;
            enc.reg_field = digit;
            let (rmb, disp) = build_rm(enc, op)?;
            finish_and_emit(a, enc, &rmb, disp, &None)
        };
    match mn {
        "fld1" => {
            a.emit(&[0xd9, 0xe8]);
            Some(Ok(()))
        }
        "ud2" => {
            a.emit(&[0x0f, 0x0b]);
            Some(Ok(()))
        }
        "fchs" => {
            a.emit(&[0xd9, 0xe0]);
            Some(Ok(()))
        }
        "ftst" => {
            a.emit(&[0xd9, 0xe4]);
            Some(Ok(()))
        }
        "fnstsw" => {
            // fnstsw %ax (AT&T) / fnstsw ax (Intel)
            a.emit(&[0xdf, 0xe0]);
            Some(Ok(()))
        }
        "fldl" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdd, 0, &op))
        }
        "fldt" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdb, 5, &op))
        }
        "fstpl" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdd, 3, &op))
        }
        "fstpt" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdb, 7, &op))
        }
        "fildq" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdf, 5, &op))
        }
        "fisttpq" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(memop(a, &mut enc, 0xdd, 1, &op))
        }
        "fxch" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match &op {
                Op::St(n) => {
                    a.emit(&[0xd9, 0xc8 + (*n as u8)]);
                    Some(Ok(()))
                }
                _ => Some(Err("bad fxch".into())),
            }
        }
        "fstp" => {
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match &op {
                Op::St(n) => {
                    a.emit(&[0xdd, 0xd8 + (*n as u8)]);
                    Some(Ok(()))
                }
                Op::Mem(_) => {
                    let sz = mem_ptr_size(&ops[0]);
                    let (opc, dig) = if sz == 2 { (0xd9, 3) } else { (0xdd, 3) };
                    Some(memop(a, &mut enc, opc, dig, &op))
                }
                _ => Some(Err("bad fstp".into())),
            }
        }
        "fld" => {
            if mode64 {
                return None; // not emitted on x86_64 (fldl/fldt used)
            }
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match &op {
                Op::St(n) => {
                    a.emit(&[0xd9, 0xc0 + (*n as u8)]);
                    Some(Ok(()))
                }
                Op::Mem(_) => {
                    let sz = mem_ptr_size(&ops[0]);
                    let (opc, dig) = if sz == 2 { (0xd9, 0) } else { (0xdd, 0) };
                    Some(memop(a, &mut enc, opc, dig, &op))
                }
                _ => Some(Err("bad fld".into())),
            }
        }
        "fild" => {
            if mode64 {
                return None;
            }
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let sz = mem_ptr_size(&ops[0]);
            let (opc, dig) = if sz == 2 { (0xdb, 0) } else { (0xdf, 5) };
            Some(memop(a, &mut enc, opc, dig, &op))
        }
        "fistp" => {
            if mode64 {
                return None;
            }
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let sz = mem_ptr_size(&ops[0]);
            let (opc, dig) = if sz == 2 { (0xdb, 3) } else { (0xdf, 7) };
            Some(memop(a, &mut enc, opc, dig, &op))
        }
        "faddp" | "fmulp" | "fsubp" | "fdivp" | "fsubrp" | "fdivrp" => {
            // DE C0+ (faddp) C8+ (fmulp) E8+ (fsubp) F8+ (fdivp) E0+ (fsubrp) F0+ (fdivrp)
            // AT&T: fsubp %st, %st(i) = DE E0+i. Intel two-operand form
            // `fsubp st(i), st(0)` assembles (GAS) to the rp encoding DE E8+i.
            let base: u8 = match mn {
                "faddp" => 0xc0,
                "fmulp" => 0xc8,
                "fsubp" => {
                    if mode64 {
                        0xe0
                    } else {
                        0xe8
                    }
                }
                "fsubrp" => {
                    if mode64 {
                        0xe8
                    } else {
                        0xe0
                    }
                }
                "fdivp" => {
                    if mode64 {
                        0xf0
                    } else {
                        0xf8
                    }
                }
                _ => {
                    if mode64 {
                        0xf8
                    } else {
                        0xf0
                    }
                }
            };
            if mode64 {
                // AT&T: faddp %st, %st(1) -> DE C1
                let op = match parse(&ops[1]) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                match op {
                    Op::St(n) => {
                        a.emit(&[0xde, base + n as u8]);
                        Some(Ok(()))
                    }
                    _ => Some(Err("bad faddp".into())),
                }
            } else {
                // Intel: faddp st(1), st(0)
                let op = match parse(&ops[0]) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                match op {
                    Op::St(n) => {
                        a.emit(&[0xde, base + n as u8]);
                        Some(Ok(()))
                    }
                    _ => Some(Err("bad faddp".into())),
                }
            }
        }
        "fucomip" | "fcomip" => {
            if mode64 {
                let op = match parse(&ops[0]) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                match op {
                    Op::St(n) => {
                        a.emit(&[0xdf, 0xe8 + n as u8]);
                        Some(Ok(()))
                    }
                    _ => Some(Err("bad fucomip".into())),
                }
            } else {
                None
            }
        }
        "fadd" | "fsub" | "fmul" | "fdiv" => {
            if mode64 {
                return None;
            }
            // Intel mem forms: fadd dword ptr [x] (D8 /0..), fadd qword (DC /0..)
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Op::St(n) = &op {
                let base: u8 = match mn {
                    "fadd" => 0xc0,
                    "fmul" => 0xc8,
                    "fsub" => 0xe0,
                    _ => 0xf0,
                };
                a.emit(&[0xd8, base + (*n as u8)]);
                return Some(Ok(()));
            }
            let sz = mem_ptr_size(&ops[0]);
            let (opc, dig) = match (sz, mn) {
                (_, "fadd") => (if sz == 2 { 0xd8 } else { 0xdc }, 0),
                (_, "fmul") => (if sz == 2 { 0xd8 } else { 0xdc }, 1),
                (_, "fsub") => (if sz == 2 { 0xd8 } else { 0xdc }, 4),
                _ => (if sz == 2 { 0xd8 } else { 0xdc }, 6),
            };
            Some(memop(a, &mut enc, opc, dig, &op))
        }
        "fst" => {
            if mode64 {
                return None;
            }
            let op = match parse(&ops[0]) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match &op {
                Op::St(n) => {
                    a.emit(&[0xdd, 0xd0 + (*n as u8)]);
                    Some(Ok(()))
                }
                Op::Mem(_) => {
                    let sz = mem_ptr_size(&ops[0]);
                    let (opc, dig) = if sz == 2 { (0xd9, 2) } else { (0xdd, 2) };
                    Some(memop(a, &mut enc, opc, dig, &op))
                }
                _ => Some(Err("bad fst".into())),
            }
        }
        _ => None,
    }
}

fn _line_is_qword() -> bool {
    false
}

fn mem_ptr_size(s: &str) -> u32 {
    let t = s.trim();
    if t.starts_with("dword") {
        2
    } else if t.starts_with("qword") {
        8
    } else if t.starts_with("word") {
        1
    } else {
        4
    }
}

pub fn patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    match f.kind {
        Kind::PcRel32 | Kind::Plt32 => {
            let disp = ((target_off as i64) + f.add - (f.field_off as i64 + 4)) as u32;
            let data = &mut a.secs[f.sec].data;
            let o = f.field_off as usize;
            if o + 4 <= data.len() {
                data[o..o + 4].copy_from_slice(&disp.to_le_bytes());
            }
            Ok(true)
        }
        Kind::Abs32 | Kind::Abs32S => {
            let v = ((target_off as i64) + f.add) as u32;
            let data = &mut a.secs[f.sec].data;
            let o = f.field_off as usize;
            if o + 4 <= data.len() {
                data[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn reloc(f: &Fix, mode64: bool) -> (u32, i64) {
    // x86_64: PC32=2 PLT32=4 GOTPCREL=9 32=10 32S=11 64=1 GOTTPOFF=22 TPOFF32=23
    // i386:   PC32=2 PLT32=4 32=1
    match f.kind {
        Kind::PcRel32 => (2, -4),
        Kind::Plt32 => (4, -4),
        Kind::GotPcRel => (9, -4),
        Kind::GotTpOff => (22, -4),
        Kind::TlsGd => (19, -4),
        Kind::TpOff32 => (23, 0),
        Kind::Abs32 => (if mode64 { 10 } else { 1 }, 0),
        Kind::Abs32S => (if mode64 { 11 } else { 1 }, 0),
        Kind::Abs64 => (1, 0),
        _ => (0, 0),
    }
}
