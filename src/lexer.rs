// src/lexer.rs - C tokenizer
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    UInt(u64),
    /// `l`-suffixed signed literal (`long`, 32-bit on ILP32 / 64-bit on LP64).
    Long(i64),
    /// `ul`-suffixed unsigned literal (`unsigned long`).
    ULong(u64),
    /// `ll`-suffixed signed literal (`long long`, 64-bit).
    LLong(i64),
    /// `ull`-suffixed unsigned literal (`unsigned long long`, 64-bit).
    ULLong(u64),
    /// Non-decimal `l`-suffixed literal in `(i32::MAX as u64 + 1)..=(u32::MAX as u64)`:
    /// `unsigned long` (`U32`) on ILP32, `long` (`I64`) on LP64.
    HexLong(u64),
    /// C23 `_BitInt` literal (`123wb`, `255uwb`): `(value, signed, min_bits)`.
    BitInt(u128, bool, u16),
    /// Suffix kind: 0 = double, 1 = float (`f`), 2 = long double (`l`).
    Float(f64, u8),
    /// Imaginary literal (`2.0i`, GNU/C11 Annex G spelling).
    /// Suffix kind: 0 = double, 1 = float (`f`), 2 = long double (`l`).
    Imag(f64, u8),
    /// Decimal float literal: BID bits (low `width` bits), width 32/64/128.
    Decimal(u128, u8),
    /// Prefixed char literal: kind 1=`L`, 2=`u`, 3=`U`, 4=`u8`.
    WChar(i64, u8),
    /// Prefixed string literal: kind 1=`L`, 2=`u`, 3=`U` (u8 strings are
    /// plain `Str`, as in C they have type `char` array).
    WStr(String, u8),
    /// Long double literal (`1.5L`), x87 tbyte bytes.
    F80([u8; 16]),
    /// Long double imaginary literal (`2.0Li`), x87 tbyte bytes.
    ImagF80([u8; 16]),
    Str(Vec<u8>),
    Char(i64),
    Punct(String),
}

/// `(bin_exp, mantissa64, guard, sticky)` for `num * 2^exp2`.
fn big_round_top64(num: &Big, exp2: i32) -> (i32, u64, bool, bool) {
    let l = num.bitlen();
    if l == 0 {
        return (0, 0, false, false);
    }
    let bin_exp = l as i32 - 1 + exp2;
    if l <= 64 {
        (bin_exp, num.low64() << (64 - l), false, false)
    } else {
        (bin_exp, num.top64(), num.bit(l - 65), num.any_below(l - 64))
    }
}

fn round_ieee_parts(
    bin_exp: i32,
    mant64: u64,
    guard: bool,
    sticky: bool,
    prec: u32,
    emin: i32,
    emax: i32,
    bias: i32,
) -> (u64, u64) {
    if mant64 == 0 {
        return (0, 0);
    }
    if bin_exp > emax {
        return ((emax + bias + 1) as u64, 0);
    }
    let drop = 64 - prec;
    if bin_exp >= emin {
        let mut sig = mant64 >> drop;
        let g = ((mant64 >> (drop - 1)) & 1) != 0;
        let rem_mask = (1u64 << (drop - 1)) - 1;
        let s = (mant64 & rem_mask) != 0 || guard || sticky;
        let mut exp = bin_exp;
        if g && (s || (sig & 1) != 0) {
            sig += 1;
            if sig == (1u64 << prec) {
                sig >>= 1;
                exp += 1;
                if exp > emax {
                    return ((emax + bias + 1) as u64, 0);
                }
            }
        }
        ((exp + bias) as u64, sig & ((1u64 << (prec - 1)) - 1))
    } else {
        let sub_shift = (emin - bin_exp) as u32;
        let total_shift = drop + sub_shift;
        if total_shift > 64 {
            return (0, 0);
        }
        let (mut sig, g, s) = if total_shift == 64 {
            (
                0u64,
                (mant64 >> 63) != 0,
                (mant64 & ((1u64 << 63) - 1)) != 0 || guard || sticky,
            )
        } else {
            let g = ((mant64 >> (total_shift - 1)) & 1) != 0;
            let rem_mask = (1u64 << (total_shift - 1)) - 1;
            let s = (mant64 & rem_mask) != 0 || guard || sticky;
            (mant64 >> total_shift, g, s)
        };
        if g && (s || (sig & 1) != 0) {
            sig += 1;
        }
        if sig >= (1u64 << (prec - 1)) {
            (1, 0)
        } else {
            (0, sig)
        }
    }
}

fn round_ieee_f64(bin_exp: i32, mant64: u64, guard: bool, sticky: bool) -> f64 {
    let (exp, frac) = round_ieee_parts(bin_exp, mant64, guard, sticky, 53, -1022, 1023, 1023);
    f64::from_bits((exp << 52) | frac)
}

fn round_ieee_f32(bin_exp: i32, mant64: u64, guard: bool, sticky: bool) -> f32 {
    let (exp, frac) = round_ieee_parts(bin_exp, mant64, guard, sticky, 24, -126, 127, 127);
    f32::from_bits(((exp as u32) << 23) | (frac as u32))
}

fn decimal_to_top64(digits: &[u8], exp10: i32) -> (i32, u64, bool, bool) {
    let mut n = Big(vec![]);
    for &d in digits {
        n.mul_small(10);
        n.add_small(d as u32);
    }
    if n.is_zero() {
        return (0, 0, false, false);
    }
    if exp10 >= 0 {
        n.mul_pow10(exp10 as u32);
        big_round_top64(&n, 0)
    } else {
        let den = Big::pow10((-exp10) as u32);
        // Shift so the quotient has ~66 bits, then long-divide bit by bit.
        let diff = den.bitlen() as i32 - n.bitlen() as i32;
        let t: u32 = (66 + diff).max(0) as u32;
        let shifted = n.shl(t);
        let total = shifted.bitlen();
        let mut q = Big(vec![]);
        let mut rem = Big(vec![]);
        for i in (0..total).rev() {
            rem = rem.shl(1);
            if shifted.bit(i) {
                rem.add_small(1);
            }
            if rem.cmp_big(&den) != std::cmp::Ordering::Less {
                rem.sub_assign(&den);
                q.set_bit(i);
            }
        }
        let (be, m, g, s) = big_round_top64(&q, -(t as i32));
        let sticky2 = s || !rem.is_zero();
        (be, m, g, sticky2)
    }
}

/// Decimal literal (digits × 10^exp10) → x87 bytes, correctly rounded.
fn decimal_to_f80(digits: &[u8], exp10: i32) -> [u8; 16] {
    let first_nz = digits.iter().position(|&d| d != 0);
    let Some(pos) = first_nz else {
        return [0u8; 16];
    };
    let sig_digits = &digits[pos..];
    let mag10 = exp10.saturating_add(sig_digits.len() as i32);
    if mag10 > 4940 {
        return crate::ast::encode_f80(false, 16384, 0, false, false);
    }
    if mag10 < -4960 {
        return [0u8; 16];
    }
    let (bin_exp, mant, guard, sticky) = decimal_to_top64(sig_digits, exp10);
    crate::ast::encode_f80(false, bin_exp, mant, guard, sticky)
}

fn decimal_to_f32(digits: &[u8], exp10: i32) -> f32 {
    let first_nz = digits.iter().position(|&d| d != 0);
    let Some(pos) = first_nz else {
        return 0.0f32;
    };
    let sig_digits = &digits[pos..];
    let mag10 = exp10.saturating_add(sig_digits.len() as i32);
    if mag10 > 45 {
        return f32::INFINITY;
    }
    if mag10 < -50 {
        return 0.0f32;
    }
    let (bin_exp, mant, guard, sticky) = decimal_to_top64(sig_digits, exp10);
    round_ieee_f32(bin_exp, mant, guard, sticky)
}

/// Split a decimal literal into (digit values, decimal exponent)
/// such that value = digits × 10^exp10. Suffix letters are ignored.
fn decimal_parts(text: &str) -> (Vec<u8>, i32) {
    let (mant, exp10) = match text.find(['e', 'E']) {
        Some(p) => (
            &text[..p],
            text[p + 1..]
                .trim_end_matches(|c: char| {
                    matches!(c, 'f' | 'F' | 'l' | 'L' | 'd' | 'D' | 'i' | 'I' | 'j' | 'J')
                })
                .parse::<i32>()
                .unwrap_or(0),
        ),
        None => (text, 0),
    };
    let mut digits: Vec<u8> = vec![];
    let mut frac: i32 = 0;
    let mut seen_dot = false;
    for ch in mant.chars() {
        if ch == '.' {
            seen_dot = true;
        } else if let Some(d) = ch.to_digit(10) {
            digits.push(d as u8);
            if seen_dot {
                frac += 1;
            }
        }
    }
    (digits, exp10 - frac)
}

fn dec_width_of(c: u8) -> u8 {
    match c {
        b'f' | b'F' => 32,
        b'd' | b'D' => 64,
        _ => 128,
    }
}

/// Hex mantissa (digits × 2^e2) → BID bits via exact decimal digits.
fn hex_decimal_bits(digits: &[u8], e2: i32, width: u8) -> u128 {
    let mut n = Big(vec![]);
    for &d in digits {
        n.mul_small(16);
        n.add_small(d as u32);
    }
    let (digits10, e10) = if e2 >= 0 {
        let n = n.shl(e2 as u32);
        (crate::ast::big_to_decimal_digits(&n), 0)
    } else {
        let mut m = n;
        m.mul_pow5((-e2) as u32);
        (crate::ast::big_to_decimal_digits(&m), e2)
    };
    crate::ast::encode_bid_digits(false, &digits10, e10, width)
}

fn hex_to_top64(digits: &[u8], exp2: i32) -> (i32, u64, bool, bool) {
    let mut n = Big(vec![]);
    for &d in digits {
        n.mul_small(16);
        n.add_small(d as u32);
    }
    big_round_top64(&n, exp2)
}

/// Hex literal mantissa (digits × 2^exp2) → x87 bytes, correctly rounded.
fn hex_to_f80(digits: &[u8], exp2: i32) -> [u8; 16] {
    let (bin_exp, mant, guard, sticky) = hex_to_top64(digits, exp2);
    crate::ast::encode_f80(false, bin_exp, mant, guard, sticky)
}

fn hex_to_f64(digits: &[u8], exp2: i32) -> f64 {
    let (bin_exp, mant, guard, sticky) = hex_to_top64(digits, exp2);
    round_ieee_f64(bin_exp, mant, guard, sticky)
}

fn hex_to_f32(digits: &[u8], exp2: i32) -> f32 {
    let (bin_exp, mant, guard, sticky) = hex_to_top64(digits, exp2);
    round_ieee_f32(bin_exp, mant, guard, sticky)
}

use crate::ast::Big;

pub struct Lexer;

/// Source position (1-based line and column) of a token.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub line: usize,
    pub col: usize,
}

fn line_col(src: &str, pos: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut last = 0usize;
    for (idx, b) in src.bytes().enumerate().take(pos.min(src.len())) {
        if b == b'\n' {
            line += 1;
            last = idx + 1;
        }
    }
    (line, pos.saturating_sub(last) + 1)
}

fn parse_line_marker(line_bytes: &[u8]) -> Option<usize> {
    let s = std::str::from_utf8(line_bytes).ok()?.trim_start();
    let rest = s.strip_prefix('#')?.trim_start();
    let rest = rest
        .strip_prefix("line")
        .map(|r| r.trim_start())
        .unwrap_or(rest);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<usize>().ok()
    }
}

fn spans_for(src: &str, starts: &[usize]) -> Vec<Span> {
    let mut spans = Vec::with_capacity(starts.len());
    let bytes = src.as_bytes();
    let (mut line, mut col) = (1usize, 1usize);
    let mut line_start = 0usize;
    let mut p = 0usize;
    for pos in 0..=bytes.len() {
        while p < starts.len() && starts[p] == pos {
            spans.push(Span { line, col });
            p += 1;
        }
        if pos < bytes.len() {
            if bytes[pos] == b'\n' {
                if let Some(new_ln) = parse_line_marker(&bytes[line_start..pos]) {
                    line = new_ln;
                } else {
                    line += 1;
                }
                col = 1;
                line_start = pos + 1;
            } else {
                col += 1;
            }
        }
    }
    while p < starts.len() {
        spans.push(Span { line, col });
        p += 1;
    }
    spans
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn parse_int(text: &str) -> Result<Tok, String> {
    let clean: String = text.chars().filter(|&c| c != '\'').collect();
    let b = clean.as_bytes();
    let lower = clean.to_ascii_lowercase();
    let wb_suf = if lower.ends_with("uwb") || lower.ends_with("wbu") {
        Some((false, clean.len() - 3))
    } else if lower.ends_with("wb") {
        Some((true, clean.len() - 2))
    } else {
        None
    };
    if let Some((signed, num_end)) = wb_suf {
        let num_str = &clean[..num_end];
        let (digits, radix) = if let Some(h) = num_str
            .strip_prefix("0x")
            .or_else(|| num_str.strip_prefix("0X"))
        {
            (h, 16u32)
        } else if let Some(bin) = num_str
            .strip_prefix("0b")
            .or_else(|| num_str.strip_prefix("0B"))
        {
            (bin, 2u32)
        } else if num_str.len() > 1 && num_str.starts_with('0') {
            (&num_str[1..], 8u32)
        } else {
            (num_str, 10u32)
        };
        if digits.is_empty() {
            return Err(format!("invalid integer literal: {}", text));
        }
        let v = u128::from_str_radix(digits, radix)
            .map_err(|_| format!("invalid integer literal: {}", text))?;
        let used = 128 - v.leading_zeros() as u16;
        let bits = if signed {
            (used + 1).max(2)
        } else {
            used.max(1)
        };
        if bits > 128 {
            return Err(format!("_BitInt literal exceeds 128 bits: {}", text));
        }
        return Ok(Tok::BitInt(v, signed, bits));
    }
    let mut end = b.len();
    while end > 0 && matches!(b[end - 1], b'u' | b'U' | b'l' | b'L') {
        end -= 1;
    }
    let suf = &clean[end..];
    let (has_u, l_count) = match suf {
        "" => (false, 0u8),
        "u" | "U" => (true, 0),
        "l" | "L" => (false, 1),
        "ll" | "LL" => (false, 2),
        "ul" | "uL" | "Ul" | "UL" | "lu" | "lU" | "Lu" | "LU" => (true, 1),
        "ull" | "uLL" | "Ull" | "ULL" | "llu" | "LLu" | "llU" | "LLU" => (true, 2),
        _ => return Err(format!("invalid integer suffix '{}': {}", suf, text)),
    };
    let num_str = &clean[..end];
    let (digits, radix) = if let Some(h) = num_str
        .strip_prefix("0x")
        .or_else(|| num_str.strip_prefix("0X"))
    {
        (h, 16u32)
    } else if let Some(bin) = num_str
        .strip_prefix("0b")
        .or_else(|| num_str.strip_prefix("0B"))
    {
        (bin, 2u32)
    } else if num_str.len() > 1 && num_str.starts_with('0') {
        (&num_str[1..], 8u32)
    } else {
        (num_str, 10u32)
    };
    if digits.is_empty() {
        return Err(format!("invalid integer literal: {}", text));
    }
    let v = u64::from_str_radix(digits, radix)
        .map_err(|_| format!("invalid integer literal: {}", text))?;
    let decimal = radix == 10;
    Ok(match (has_u, l_count) {
        (true, 2..) => Tok::ULLong(v),
        (false, 2) => {
            if v <= i64::MAX as u64 {
                Tok::LLong(v as i64)
            } else {
                Tok::ULLong(v)
            }
        }
        (true, 1) => Tok::ULong(v),
        (false, 1) => {
            if v <= i32::MAX as u64 {
                Tok::Long(v as i64)
            } else if v <= u32::MAX as u64 {
                if decimal {
                    Tok::Long(v as i64)
                } else {
                    Tok::HexLong(v)
                }
            } else if v <= i64::MAX as u64 {
                Tok::Long(v as i64)
            } else {
                Tok::ULLong(v)
            }
        }
        (true, 0) => {
            if v <= u32::MAX as u64 {
                Tok::UInt(v)
            } else {
                Tok::ULLong(v)
            }
        }
        (false, _) => {
            if v <= i32::MAX as u64 {
                Tok::Int(v as i64)
            } else if v <= u32::MAX as u64 {
                if decimal {
                    Tok::Int(v as i64)
                } else {
                    Tok::UInt(v)
                }
            } else if v <= i64::MAX as u64 {
                Tok::Int(v as i64)
            } else {
                Tok::UInt(v)
            }
        }
    })
}

fn unescape_bytes(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            let e = b[i];
            i += 1;
            match e {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'\'' => out.push(b'\''),
                b'?' => out.push(b'?'),
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'v' => out.push(0x0b),
                b'x' => {
                    let mut v: u32 = 0;
                    while i < b.len() && b[i].is_ascii_hexdigit() {
                        v = v.wrapping_mul(16) + (b[i] as char).to_digit(16).unwrap_or(0);
                        i += 1;
                    }
                    out.push(v as u8);
                }
                b'u' | b'U' => {
                    let ndig = if e == b'u' { 4 } else { 8 };
                    let mut v: u32 = 0;
                    let mut ok = true;
                    for _ in 0..ndig {
                        if i < b.len() && b[i].is_ascii_hexdigit() {
                            v = v.wrapping_mul(16) + (b[i] as char).to_digit(16).unwrap_or(0);
                            i += 1;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        if let Some(c) = char::from_u32(v) {
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                        }
                    }
                }
                _ if (b'0'..=b'7').contains(&e) => {
                    i -= 1;
                    let mut v: u32 = 0;
                    let mut cnt = 0;
                    while i < b.len() && (b'0'..=b'7').contains(&b[i]) && cnt < 3 {
                        v = v * 8 + (b[i] - b'0') as u32;
                        i += 1;
                        cnt += 1;
                    }
                    out.push(v as u8);
                }
                other => out.push(other),
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn unescape_wide(b: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            let e = b[i];
            i += 1;
            match e {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'\\' => out.push('\\'),
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'?' => out.push('?'),
                b'a' => out.push('\x07'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0c'),
                b'v' => out.push('\x0b'),
                b'x' => {
                    let mut v: u32 = 0;
                    while i < b.len() && b[i].is_ascii_hexdigit() {
                        v = v.wrapping_mul(16) + (b[i] as char).to_digit(16).unwrap_or(0);
                        i += 1;
                    }
                    if let Some(c) = char::from_u32(v) {
                        out.push(c);
                    }
                }
                b'u' | b'U' => {
                    let ndig = if e == b'u' { 4 } else { 8 };
                    let mut v: u32 = 0;
                    let mut ok = true;
                    for _ in 0..ndig {
                        if i < b.len() && b[i].is_ascii_hexdigit() {
                            v = v.wrapping_mul(16) + (b[i] as char).to_digit(16).unwrap_or(0);
                            i += 1;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        if let Some(c) = char::from_u32(v) {
                            out.push(c);
                        }
                    }
                }
                _ if (b'0'..=b'7').contains(&e) => {
                    i -= 1;
                    let mut v: u32 = 0;
                    let mut cnt = 0;
                    while i < b.len() && (b'0'..=b'7').contains(&b[i]) && cnt < 3 {
                        v = v * 8 + (b[i] - b'0') as u32;
                        i += 1;
                        cnt += 1;
                    }
                    if let Some(c) = char::from_u32(v) {
                        out.push(c);
                    }
                }
                other => out.push(other as char),
            }
        } else if b[i] < 0x80 {
            out.push(b[i] as char);
            i += 1;
        } else {
            let s = std::str::from_utf8(&b[i..]).ok();
            if let Some(ch) = s.and_then(|st| st.chars().next()) {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                out.push(b[i] as char);
                i += 1;
            }
        }
    }
    out
}

impl Lexer {
    pub fn lex(src: &str) -> Result<Vec<Tok>, String> {
        Ok(Self::lex_with_spans(src)?.0)
    }

    /// Like `lex`, but also returns the source span of every token
    /// (parallel vectors, same length).
    pub fn lex_with_spans(src_in: &str) -> Result<(Vec<Tok>, Vec<Span>), String> {
        // Trigraphs are translation phase 1 (the preprocessor normally
        // already replaced them; do it here too for direct lexer users).
        let owned;
        let src: &str = if src_in.contains("??") {
            owned = crate::cpp::replace_trigraphs(src_in);
            &owned
        } else {
            src_in
        };
        let b = src.as_bytes();
        let n = b.len();
        let mut i = 0usize;
        let mut out: Vec<Tok> = Vec::new();
        let mut starts: Vec<usize> = Vec::new();
        while i < n {
            let c = b[i];
            if c.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
                i += 2;
                let mut closed = false;
                while i < n {
                    if i + 1 < n && b[i] == b'*' && b[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    let (l, c2) = line_col(src, i);
                    return Err(format!("unterminated comment (line {}, column {})", l, c2));
                }
                continue;
            }
            // Prefixed literals: L/u/U/u8 followed immediately by ' or ".
            {
                let plen_kind: (u8, usize) = if c == b'u'
                    && i + 2 < n
                    && b[i + 1] == b'8'
                    && (b[i + 2] == b'"' || b[i + 2] == b'\'')
                {
                    (4, 2)
                } else if c == b'u' && i + 1 < n && (b[i + 1] == b'"' || b[i + 1] == b'\'') {
                    (2, 1)
                } else if c == b'U' && i + 1 < n && (b[i + 1] == b'"' || b[i + 1] == b'\'') {
                    (3, 1)
                } else if c == b'L' && i + 1 < n && (b[i + 1] == b'"' || b[i + 1] == b'\'') {
                    (1, 1)
                } else {
                    (0, 0)
                };
                if plen_kind.0 > 0 {
                    let (kind, plen) = plen_kind;
                    let start = i;
                    i += plen;
                    let quote = b[i];
                    i += 1;
                    let mut raw: Vec<u8> = Vec::new();
                    loop {
                        if i >= n {
                            let (l, c2) = line_col(src, start);
                            return Err(format!(
                                "unterminated literal (line {}, column {})",
                                l, c2
                            ));
                        }
                        if b[i] == quote {
                            i += 1;
                            break;
                        }
                        if b[i] == b'\\' && i + 1 < n {
                            raw.push(b[i]);
                            raw.push(b[i + 1]);
                            i += 2;
                            continue;
                        }
                        raw.push(b[i]);
                        i += 1;
                    }
                    starts.push(start);
                    if quote == b'"' {
                        if kind == 4 {
                            out.push(Tok::Str(unescape_bytes(&raw)));
                        } else {
                            out.push(Tok::WStr(unescape_wide(&raw), kind));
                        }
                    } else if kind == 4 {
                        let bytes = unescape_bytes(&raw);
                        let v = bytes.first().copied().unwrap_or(0) as i64;
                        out.push(Tok::WChar(v, kind));
                    } else {
                        let text = unescape_wide(&raw);
                        let v = text.chars().next().map(|ch| ch as i64).unwrap_or(0);
                        out.push(Tok::WChar(v, kind));
                    }
                    continue;
                }
            }
            if c == b'"' {
                let start = i;
                i += 1;
                let mut raw: Vec<u8> = Vec::new();
                loop {
                    if i >= n {
                        let (l, c2) = line_col(src, start);
                        return Err(format!(
                            "unterminated string literal (line {}, column {})",
                            l, c2
                        ));
                    }
                    if b[i] == b'"' {
                        i += 1;
                        break;
                    }
                    if b[i] == b'\\' && i + 1 < n {
                        raw.push(b[i]);
                        raw.push(b[i + 1]);
                        i += 2;
                        continue;
                    }
                    raw.push(b[i]);
                    i += 1;
                }
                starts.push(start);
                out.push(Tok::Str(unescape_bytes(&raw)));
                continue;
            }
            if c == b'\'' {
                let start = i;
                i += 1;
                let mut raw: Vec<u8> = Vec::new();
                loop {
                    if i >= n {
                        let (l, c2) = line_col(src, start);
                        return Err(format!(
                            "unterminated char literal (line {}, column {})",
                            l, c2
                        ));
                    }
                    if b[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    if b[i] == b'\\' && i + 1 < n {
                        raw.push(b[i]);
                        raw.push(b[i + 1]);
                        i += 2;
                        continue;
                    }
                    raw.push(b[i]);
                    i += 1;
                }
                starts.push(start);
                let bytes = unescape_bytes(&raw);
                let v = if bytes.len() == 1 {
                    (bytes[0] as i8) as i64
                } else {
                    let mut v: i64 = 0;
                    for &bb in bytes.iter().take(4) {
                        v = (v << 8) | bb as i64;
                    }
                    v
                };
                out.push(Tok::Char(v));
                continue;
            }
            if is_ident_start(c)
                || c >= 0x80
                || (c == b'\\' && i + 1 < n && matches!(b[i + 1], b'u' | b'U'))
            {
                let start = i;
                let mut word = String::new();
                while i < n {
                    if b[i] == b'\\' && i + 1 < n && matches!(b[i + 1], b'u' | b'U') {
                        let ndig = if b[i + 1] == b'u' { 4 } else { 8 };
                        let mut v: u32 = 0;
                        let mut ok = true;
                        for k in 0..ndig {
                            let pos = i + 2 + k;
                            if pos < n && b[pos].is_ascii_hexdigit() {
                                v = v * 16 + (b[pos] as char).to_digit(16).unwrap_or(0);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            if let Some(ch) = char::from_u32(v) {
                                word.push(ch);
                            }
                            i += 2 + ndig;
                            continue;
                        }
                        break;
                    }
                    if is_ident_char(b[i]) {
                        word.push(b[i] as char);
                        i += 1;
                        continue;
                    }
                    if b[i] >= 0x80 {
                        if let Some(ch) = src[i..].chars().next() {
                            word.push(ch);
                            i += ch.len_utf8();
                            continue;
                        }
                    }
                    break;
                }
                starts.push(start);
                out.push(Tok::Ident(word));
                continue;
            }
            if c.is_ascii_digit() || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit()) {
                let start = i;
                let mut imag = false;
                let mut dec_width: u8 = 0;
                let mut hex_int = false;
                if c == b'0' && i + 1 < n && matches!(b[i + 1], b'x' | b'X' | b'b' | b'B') {
                    if matches!(b[i + 1], b'b' | b'B') {
                        // C23 binary literal: 0b1010[uuLL]
                        i += 2;
                        while i < n
                            && (matches!(b[i], b'0' | b'1')
                                || (b[i] == b'\'' && i + 1 < n && matches!(b[i + 1], b'0' | b'1')))
                        {
                            if b[i] == b'\'' {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                        while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') {
                            i += 1;
                        }
                        hex_int = true;
                    } else {
                        i += 2;
                        let int_start = i;
                        while i < n
                            && (b[i].is_ascii_hexdigit()
                                || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_hexdigit()))
                        {
                            if b[i] == b'\'' {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                        let int_end = i;
                        let mut frac_start = i;
                        let mut frac_end = i;
                        let mut has_dot = false;
                        if i < n && b[i] == b'.' {
                            has_dot = true;
                            i += 1;
                            frac_start = i;
                            while i < n
                                && (b[i].is_ascii_hexdigit()
                                    || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_hexdigit()))
                            {
                                if b[i] == b'\'' {
                                    i += 2;
                                } else {
                                    i += 1;
                                }
                            }
                            frac_end = i;
                        }
                        let mut has_p = false;
                        let mut exp: i64 = 0;
                        if i < n && (b[i] == b'p' || b[i] == b'P') {
                            has_p = true;
                            i += 1;
                            let mut eneg = false;
                            if i < n && (b[i] == b'+' || b[i] == b'-') {
                                eneg = b[i] == b'-';
                                i += 1;
                            }
                            let es = i;
                            let mut ev: i64 = 0;
                            while i < n
                                && (b[i].is_ascii_digit()
                                    || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_digit()))
                            {
                                if b[i] == b'\'' {
                                    i += 1;
                                    continue;
                                }
                                ev = ev.saturating_mul(10).saturating_add((b[i] - b'0') as i64);
                                i += 1;
                            }
                            if es == i {
                                let (l, c2) = line_col(src, start);
                                return Err(format!(
                                    "invalid floating literal: {} (line {}, column {})",
                                    &src[start..i],
                                    l,
                                    c2
                                ));
                            }
                            exp = if eneg { -ev } else { ev };
                        }
                        if has_dot || has_p {
                            let int_digs: Vec<u8> = b[int_start..int_end]
                                .iter()
                                .copied()
                                .filter(|&x| x != b'\'')
                                .collect();
                            let frac_digs: Vec<u8> = b[frac_start..frac_end]
                                .iter()
                                .copied()
                                .filter(|&x| x != b'\'')
                                .collect();
                            // Hexadecimal floating constant: exponent required.
                            if int_digs.len() + frac_digs.len() == 0 || (has_dot && !has_p) {
                                let (l, c2) = line_col(src, start);
                                return Err(format!(
                                    "invalid floating literal: {} (line {}, column {})",
                                    &src[start..i],
                                    l,
                                    c2
                                ));
                            }
                            let mut hsuf: u8 = 0;
                            let hdec: u8 = 0;
                            if i + 1 < n
                                && (b[i] == b'd' || b[i] == b'D')
                                && matches!(b[i + 1], b'f' | b'F' | b'd' | b'D' | b'l' | b'L')
                            {
                                let (l, c2) = line_col(src, start);
                                return Err(format!("invalid suffix '{}' with hexadecimal floating constant (line {}, column {})", &src[i..i + 2], l, c2));
                            } else {
                                while i < n && matches!(b[i], b'f' | b'F' | b'l' | b'L') {
                                    hsuf = match b[i] {
                                        b'f' | b'F' => 1,
                                        _ => 2,
                                    };
                                    i += 1;
                                }
                            }
                            let fsuf = hsuf;
                            let mut himag = false;
                            if i < n && matches!(b[i], b'i' | b'I' | b'j' | b'J') {
                                himag = true;
                                i += 1;
                                if i < n && (b[i] == b'f' || b[i] == b'F') {
                                    hsuf = 1;
                                    i += 1;
                                }
                            }
                            let digits: Vec<u8> = int_digs
                                .iter()
                                .chain(frac_digs.iter())
                                .map(|&bb| (bb as char).to_digit(16).unwrap_or(0) as u8)
                                .collect();
                            let e2 = exp
                                .saturating_sub(4 * (frac_digs.len() as i64))
                                .clamp(-1_000_000, 1_000_000)
                                as i32;
                            starts.push(start);
                            if hdec > 0 {
                                out.push(Tok::Decimal(hex_decimal_bits(&digits, e2, hdec), hdec));
                            } else if hsuf == 2 {
                                let bytes = hex_to_f80(&digits, e2);
                                out.push(if himag {
                                    Tok::ImagF80(bytes)
                                } else {
                                    Tok::F80(bytes)
                                });
                            } else {
                                let kind = if himag { hsuf } else { fsuf };
                                let v = if kind == 1 {
                                    hex_to_f32(&digits, e2) as f64
                                } else {
                                    hex_to_f64(&digits, e2)
                                };
                                out.push(if himag {
                                    Tok::Imag(v, kind)
                                } else {
                                    Tok::Float(v, kind)
                                });
                            }
                            continue;
                        }
                        hex_int = true;
                        while i < n && b[i].is_ascii_alphanumeric() {
                            i += 1;
                        }
                    }
                } else {
                    while i < n
                        && (b[i].is_ascii_digit()
                            || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_digit()))
                    {
                        if b[i] == b'\'' {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    if i < n && b[i] == b'.' {
                        i += 1;
                        while i < n
                            && (b[i].is_ascii_digit()
                                || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_digit()))
                        {
                            if b[i] == b'\'' {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                    }
                    if i < n && (b[i] == b'e' || b[i] == b'E') {
                        i += 1;
                        if i < n && (b[i] == b'+' || b[i] == b'-') {
                            i += 1;
                        }
                        while i < n
                            && (b[i].is_ascii_digit()
                                || (b[i] == b'\'' && i + 1 < n && b[i + 1].is_ascii_digit()))
                        {
                            if b[i] == b'\'' {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                    }
                    if i + 1 < n
                        && (b[i] == b'd' || b[i] == b'D')
                        && matches!(b[i + 1], b'f' | b'F' | b'd' | b'D' | b'l' | b'L')
                    {
                        dec_width = dec_width_of(b[i + 1]);
                        i += 2;
                    } else if i < n && (b[i] == b'f' || b[i] == b'F') {
                        i += 1;
                    } else {
                        while i < n
                            && (matches!(b[i], b'u' | b'U' | b'l' | b'L' | b'w' | b'W')
                                || (matches!(b[i], b'b' | b'B')
                                    && i > start
                                    && matches!(b[i - 1], b'w' | b'W')))
                        {
                            i += 1;
                        }
                    }
                    // Imaginary suffix (`2.0i`, `1.0fi`, `1.0iF`): handled below.
                    if i < n && matches!(b[i], b'i' | b'I' | b'j' | b'J') {
                        imag = true;
                        i += 1;
                        if i < n && matches!(b[i], b'f' | b'F') {
                            i += 1;
                        }
                    }
                }
                let text = &src[start..i];
                let has_dot = !hex_int && text.contains('.');
                let has_exp = !hex_int && (text.contains('e') || text.contains('E'));
                starts.push(start);
                if dec_width > 0 && !imag {
                    let (digits, e10) = decimal_parts(text);
                    out.push(Tok::Decimal(
                        crate::ast::encode_bid_digits(false, &digits, e10, dec_width),
                        dec_width,
                    ));
                } else if has_dot || has_exp || imag {
                    let clean_num: String = text.chars().filter(|&c| c != '\'').collect();
                    if imag {
                        let tb = clean_num.as_bytes();
                        let mpos = tb
                            .iter()
                            .position(|&c| matches!(c, b'i' | b'I' | b'j' | b'J'))
                            .unwrap_or(0);
                        let kind: u8 = if mpos > 0 && matches!(tb[mpos - 1], b'f' | b'F') {
                            1
                        } else if mpos > 0 && matches!(tb[mpos - 1], b'l' | b'L') {
                            2
                        } else if mpos + 1 < tb.len() && matches!(tb[mpos + 1], b'f' | b'F') {
                            1
                        } else {
                            0
                        };
                        if kind == 2 {
                            let (digits, e10) = decimal_parts(&clean_num);
                            out.push(Tok::ImagF80(decimal_to_f80(&digits, e10)));
                        } else if kind == 1 {
                            let (digits, e10) = decimal_parts(&clean_num);
                            out.push(Tok::Imag(decimal_to_f32(&digits, e10) as f64, 1));
                        } else {
                            let v: f64 = clean_num
                                .trim_end_matches(|c: char| {
                                    matches!(
                                        c,
                                        'u' | 'U' | 'l' | 'L' | 'f' | 'F' | 'i' | 'I' | 'j' | 'J'
                                    )
                                })
                                .parse()
                                .map_err(|_| {
                                    let (l, c2) = line_col(src, start);
                                    format!(
                                        "invalid floating literal: {} (line {}, column {})",
                                        text, l, c2
                                    )
                                })?;
                            out.push(Tok::Imag(v, kind));
                        }
                    } else {
                        let kind: u8 = match clean_num.chars().last() {
                            Some('f' | 'F') => 1,
                            Some('l' | 'L') => 2,
                            _ => 0,
                        };
                        if kind == 2 {
                            let (digits, e10) = decimal_parts(&clean_num);
                            out.push(Tok::F80(decimal_to_f80(&digits, e10)));
                        } else if kind == 1 {
                            let (digits, e10) = decimal_parts(&clean_num);
                            out.push(Tok::Float(decimal_to_f32(&digits, e10) as f64, 1));
                        } else {
                            let v: f64 = clean_num
                                .trim_end_matches(|c: char| {
                                    matches!(c, 'u' | 'U' | 'l' | 'L' | 'f' | 'F')
                                })
                                .parse()
                                .map_err(|_| {
                                    let (l, c2) = line_col(src, start);
                                    format!(
                                        "invalid floating literal: {} (line {}, column {})",
                                        text, l, c2
                                    )
                                })?;
                            out.push(Tok::Float(v, kind));
                        }
                    }
                } else {
                    out.push(parse_int(text).map_err(|e| {
                        let (l, c2) = line_col(src, start);
                        format!("{} (line {}, column {})", e, l, c2)
                    })?);
                }
                continue;
            }
            if c == b'#' {
                // preprocessor directive: skip to end of line
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // punctuators (longest match first)
            let two: &[&str] = &[
                "%:%:", "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "->", "++",
                "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "...", "<:", ":>", "<%",
                "%>", "%:",
            ];
            let mut matched = false;
            for p in two {
                if src[i..].starts_with(p) {
                    starts.push(i);
                    // Digraphs are alternative punctuator spellings.
                    let emit = match *p {
                        "<:" => "[",
                        ":>" => "]",
                        "<%" => "{",
                        "%>" => "}",
                        "%:" => "#",
                        "%:%:" => "##",
                        other => other,
                    };
                    out.push(Tok::Punct(emit.to_string()));
                    i += p.len();
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
            if i < n && "+-*/%=<>!~&|^?:;,.(){}[]#".contains(c as char) {
                starts.push(i);
                out.push(Tok::Punct((c as char).to_string()));
                i += 1;
                continue;
            }
            let (l, c2) = line_col(src, i);
            return Err(format!(
                "unexpected character: {} (line {}, column {})",
                c as char, l, c2
            ));
        }
        // C string-literal concatenation: adjacent `"..." "..."` -> one.
        let mut merged: Vec<Tok> = Vec::with_capacity(out.len());
        let mut merged_starts: Vec<usize> = Vec::with_capacity(starts.len());
        for (t, st) in out.into_iter().zip(starts) {
            if let Tok::Str(b) = &t {
                if let Some(Tok::Str(prev)) = merged.last_mut() {
                    prev.extend_from_slice(b);
                    continue;
                }
                // Plain literal after a wide one: its chars join as units.
                if let Some(Tok::WStr(prev, _)) = merged.last_mut() {
                    prev.push_str(&String::from_utf8_lossy(b));
                    continue;
                }
            }
            if let Tok::WStr(b, kind) = &t {
                if let Some(Tok::WStr(prev, pk)) = merged.last_mut() {
                    if pk == kind {
                        prev.push_str(b);
                        continue;
                    }
                }
                // Wide literal after a plain one: whole becomes wide.
                if let Some(Tok::Str(prev)) = merged.last_mut() {
                    let prev_b = std::mem::take(prev);
                    if let Some(last) = merged.last_mut() {
                        *last =
                            Tok::WStr(format!("{}{}", String::from_utf8_lossy(&prev_b), b), *kind);
                    };
                    continue;
                }
            }
            merged_starts.push(st);
            merged.push(t);
        }
        Ok((merged, spans_for(src, &merged_starts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_track_line_and_column() {
        let (toks, spans) = Lexer::lex_with_spans("int x;\n  return 1;").unwrap();
        assert_eq!(toks.len(), spans.len());
        // "return" starts on line 2, column 3; "1" at column 10.
        let ret = toks
            .iter()
            .position(|t| matches!(t, Tok::Ident(s) if s == "return"))
            .unwrap();
        assert_eq!((spans[ret].line, spans[ret].col), (2, 3));
        let one = toks.iter().position(|t| matches!(t, Tok::Int(1))).unwrap();
        assert_eq!((spans[one].line, spans[one].col), (2, 10));
    }

    #[test]
    fn invalid_octal_literal_is_an_error_with_position() {
        let err = Lexer::lex("int x = 08;").unwrap_err();
        assert!(err.contains("invalid integer literal: 08"), "{}", err);
        assert!(err.contains("column"), "{}", err);
    }

    #[test]
    fn hex_literal_above_i64_stays_unsigned() {
        let toks = Lexer::lex("0x8000000000000000").unwrap();
        assert_eq!(toks, vec![Tok::UInt(0x8000_0000_0000_0000)]);
    }

    #[test]
    fn audit_lexer_fixes() {
        assert_eq!(Lexer::lex("\"\\xff\"").unwrap(), vec![Tok::Str(vec![0xff])]);
        assert_eq!(
            Lexer::lex("\"é\"").unwrap(),
            vec![Tok::Str(vec![0xc3, 0xa9])]
        );
        assert_eq!(
            Lexer::lex("0x80000000UL").unwrap(),
            vec![Tok::ULong(0x8000_0000)]
        );
        assert_eq!(
            Lexer::lex("1L 1LL").unwrap(),
            vec![Tok::Long(1), Tok::LLong(1)]
        );
        let toks = Lexer::lex("0x1.00000000000000000000000000000001p-950").unwrap();
        assert!(matches!(toks[0], Tok::Float(v, 0) if v > 1.0e-286 && v < 1.1e-286));
    }
}
