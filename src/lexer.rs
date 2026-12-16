// src/lexer.rs - C tokenizer
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    UInt(u64),
    /// `l`/`ll`-suffixed literals (typed long / long long by the parser).
    Long(i64),
    /// `ul`/`ull`-suffixed literals.
    ULong(u64),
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
    Str(String),
    Char(i64),
    Punct(String),
}

/// `(bin_exp, mantissa64, guard, sticky)` for `num * 2^exp2`.
fn big_round_top64(num: &Big, exp2: i32) -> (i32, u64, bool, bool) {
    let l = num.bitlen();
    if l == 0 { return (0, 0, false, false); }
    let bin_exp = l as i32 - 1 + exp2;
    if l <= 64 {
        (bin_exp, num.low64() << (64 - l), false, false)
    } else {
        (bin_exp, num.top64(), num.bit(l - 65), num.any_below(l - 64))
    }
}

/// Decimal literal (digits × 10^exp10) → x87 bytes, correctly rounded.
fn decimal_to_f80(digits: &[u8], exp10: i32) -> [u8; 16] {
    let mut n = Big(vec![]);
    for &d in digits {
        n.mul_small(10);
        n.add_small(d as u32);
    }
    let (bin_exp, mant, guard, mut sticky) = if exp10 >= 0 {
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
            if shifted.bit(i) { rem.add_small(1); }
            if rem.cmp_big(&den) != std::cmp::Ordering::Less {
                rem.sub_assign(&den);
                q.set_bit(i);
            }
        }
        let (be, m, g, s) = big_round_top64(&q, -(t as i32));
        let sticky2 = s || !rem.is_zero();
        (be, m, g, sticky2)
    };
    crate::ast::encode_f80(false, bin_exp, mant, guard, sticky)
}

/// Split a decimal literal into (digit values, decimal exponent)
/// such that value = digits × 10^exp10. Suffix letters are ignored.
fn decimal_parts(text: &str) -> (Vec<u8>, i32) {
    let (mant, exp10) = match text.find(['e', 'E']) {
        Some(p) => (&text[..p], text[p + 1..].trim_end_matches(|c: char| matches!(c, 'f' | 'F' | 'l' | 'L' | 'd' | 'D' | 'i' | 'I' | 'j' | 'J')).parse::<i32>().unwrap_or(0)),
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
            if seen_dot { frac += 1; }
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

/// Hex literal mantissa (digits × 2^exp2) → x87 bytes, correctly rounded.
fn hex_to_f80(digits: &[u8], exp2: i32) -> [u8; 16] {
    let mut n = Big(vec![]);
    for &d in digits {
        n.mul_small(16);
        n.add_small(d as u32);
    }
    let (bin_exp, mant, guard, sticky) = big_round_top64(&n, exp2);
    crate::ast::encode_f80(false, bin_exp, mant, guard, sticky)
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
        if b == b'\n' { line += 1; last = idx + 1; }
    }
    (line, pos.saturating_sub(last) + 1)
}

fn spans_for(src: &str, starts: &[usize]) -> Vec<Span> {
    let mut spans = Vec::with_capacity(starts.len());
    let bytes = src.as_bytes();
    let (mut line, mut col) = (1usize, 1usize);
    let mut p = 0usize;
    for pos in 0..=bytes.len() {
        while p < starts.len() && starts[p] == pos {
            spans.push(Span { line, col });
            p += 1;
        }
        if pos < bytes.len() {
            if bytes[pos] == b'\n' { line += 1; col = 1; } else { col += 1; }
        }
    }
    while p < starts.len() {
        spans.push(Span { line, col });
        p += 1;
    }
    spans
}

fn is_ident_start(c: u8) -> bool { c.is_ascii_alphabetic() || c == b'_' }
fn is_ident_char(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' }

fn radix_int(digits: &str, radix: u32, text: &str) -> Result<Tok, String> {
    match i64::from_str_radix(digits, radix) {
        // Hex/octal literals that fit unsigned int but not int are
        // unsigned int (C11 6.4.4.1), e.g. 0x80000000.
        Ok(v) if radix != 10 && v > i32::MAX as i64 && v <= u32::MAX as i64 => {
            Ok(Tok::UInt(v as u64))
        }
        Ok(v) => Ok(Tok::Int(v)),
        // Values above i64::MAX but within u64 (e.g. 0x8000000000000000)
        // keep their unsigned type instead of collapsing to zero.
        Err(_) => match u64::from_str_radix(digits, radix) {
            Ok(v) => Ok(Tok::UInt(v)),
            Err(_) => Err(format!("invalid integer literal: {}", text)),
        },
    }
}

fn parse_int(text: &str) -> Result<Tok, String> {
    // Suffix class drives the literal's C type: u -> unsigned int,
    // l/ll -> long/long long, ul/ull -> unsigned long/long long
    // (e.g. `2u` is unsigned int, `1ul` is unsigned long).
    let (mut has_u, mut has_l) = (false, false);
    for c in text.bytes().rev() {
        match c {
            b'u' | b'U' => has_u = true,
            b'l' | b'L' => has_l = true,
            _ => break,
        }
    }
    parse_int_inner(text).map(|tok| match tok {
        Tok::Int(v) if has_u && has_l => Tok::ULong(v as u64),
        Tok::Int(v) if has_u => Tok::UInt(v as u64),
        Tok::Int(v) if has_l => Tok::Long(v),
        t => t,
    })
}

fn parse_int_inner(text: &str) -> Result<Tok, String> {
    let t = text.trim_end_matches(|c: char| matches!(c, 'u' | 'U' | 'l' | 'L'));
    if t.starts_with("0x") || t.starts_with("0X") {
        return radix_int(&t[2..], 16, text);
    }
    if t.starts_with("0b") || t.starts_with("0B") {
        return radix_int(&t[2..], 2, text);
    }
    if t.len() > 1 && t.starts_with('0') && t.chars().all(|c| c.is_ascii_digit()) {
        return radix_int(t, 8, text);
    }
    match t.parse::<i64>() {
        Ok(v) => Ok(Tok::Int(v)),
        Err(_) => match t.parse::<u64>() {
            Ok(v) => Ok(Tok::UInt(v)),
            Err(_) => Err(format!("invalid integer literal: {}", text)),
        },
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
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
                b'a' => out.push('\x07'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0c'),
                b'v' => out.push('\x0b'),
                b'x' => {
                    let mut v: u32 = 0;
                    while i < b.len() && b[i].is_ascii_hexdigit() {
                        v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                        i += 1;
                    }
                    if let Some(c) = char::from_u32(v) { out.push(c); }
                }
                // Universal character names: \uXXXX / \UXXXXXXXX (UTF-8 out).
                b'u' | b'U' => {
                    let ndig = if e == b'u' { 4 } else { 8 };
                    let mut v: u32 = 0;
                    let mut ok = true;
                    for _ in 0..ndig {
                        if i < b.len() && b[i].is_ascii_hexdigit() {
                            v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                            i += 1;
                        } else { ok = false; break; }
                    }
                    if ok {
                        if let Some(c) = char::from_u32(v) { out.push(c); }
                    }
                }
                _ if b'0' <= e && e <= b'7' => {
                    i -= 1;
                    let mut v: u32 = 0;
                    let mut cnt = 0;
                    while i < b.len() && b[i] >= b'0' && b[i] <= b'7' && cnt < 3 {
                        v = v * 8 + (b[i] - b'0') as u32;
                        i += 1;
                        cnt += 1;
                    }
                    if let Some(c) = char::from_u32(v) { out.push(c); }
                }
                other => out.push(other as char),
            }
        } else {
            out.push(b[i] as char);
            i += 1;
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
        } else { src_in };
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
                while i < n && b[i] != b'\n' { i += 1; }
                continue;
            }
            if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
                i += 2;
                let mut closed = false;
                while i < n {
                    if i + 1 < n && b[i] == b'*' && b[i + 1] == b'/' { i += 2; closed = true; break; }
                    i += 1;
                }
                if !closed { let (l, c2) = line_col(src, i); return Err(format!("unterminated comment (line {}, column {})", l, c2)); }
                continue;
            }
            // Prefixed literals: L/u/U/u8 followed immediately by ' or ".
            {
                let plen_kind: (u8, usize) = if c == b'u' && i + 2 < n && b[i + 1] == b'8' && (b[i + 2] == b'"' || b[i + 2] == b'\'') {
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
                    let mut s = String::new();
                    loop {
                        if i >= n { let (l, c2) = line_col(src, start); return Err(format!("unterminated literal (line {}, column {})", l, c2)); }
                        if b[i] == quote { i += 1; break; }
                        if b[i] == b'\\' && i + 1 < n {
                            s.push(b[i] as char);
                            s.push(b[i + 1] as char);
                            i += 2;
                            continue;
                        }
                        s.push(b[i] as char);
                        i += 1;
                    }
                    starts.push(start);
                    let text = unescape(&s);
                    if quote == b'"' {
                        if kind == 4 {
                            out.push(Tok::Str(text));
                        } else {
                            out.push(Tok::WStr(text, kind));
                        }
                    } else {
                        let v = text.chars().next().map(|ch| ch as i64).unwrap_or(0);
                        out.push(Tok::WChar(v, kind));
                    }
                    continue;
                }
            }
            if c == b'"' {
                let start = i;
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= n { let (l, c2) = line_col(src, start); return Err(format!("unterminated string literal (line {}, column {})", l, c2)); }
                    if b[i] == b'"' { i += 1; break; }
                    if b[i] == b'\\' && i + 1 < n {
                        s.push(b[i] as char);
                        s.push(b[i + 1] as char);
                        i += 2;
                        continue;
                    }
                    s.push(b[i] as char);
                    i += 1;
                }
                starts.push(start);
                out.push(Tok::Str(unescape(&s)));
                continue;
            }
            if c == b'\'' {
                let start = i;
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= n { let (l, c2) = line_col(src, start); return Err(format!("unterminated char literal (line {}, column {})", l, c2)); }
                    if b[i] == b'\'' { i += 1; break; }
                    if b[i] == b'\\' && i + 1 < n {
                        s.push(b[i] as char);
                        s.push(b[i + 1] as char);
                        i += 2;
                        continue;
                    }
                    s.push(b[i] as char);
                    i += 1;
                }
                starts.push(start);
                // Narrow char literal value: UTF-8 bytes packed big-endian
                // (gcc/clang semantics for multi-char and UCN literals,
                // e.g. '\u00e9' == 0xC3A9; single ASCII char unchanged).
                let text = unescape(&s);
                let mut v: i64 = 0;
                for &bb in text.as_bytes().iter().take(4) { v = (v << 8) | bb as i64; }
                out.push(Tok::Char(v));
                continue;
            }
            if is_ident_start(c) || c >= 0x80 || (c == b'\\' && i + 1 < n && matches!(b[i + 1], b'u' | b'U')) {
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
                                v = v * 16 + (b[pos] as char).to_digit(16).unwrap();
                            } else { ok = false; break; }
                        }
                        if ok {
                            if let Some(ch) = char::from_u32(v) { word.push(ch); }
                            i += 2 + ndig;
                            continue;
                        }
                        break;
                    }
                    if is_ident_char(b[i]) { word.push(b[i] as char); i += 1; continue; }
                    if b[i] >= 0x80 {
                        if let Some(ch) = src[i..].chars().next() { word.push(ch); i += ch.len_utf8(); continue; }
                    }
                    break;
                }
                starts.push(start);
                out.push(Tok::Ident(word));
                continue;
            }
            if c.is_ascii_digit()
                || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit())
            {
                let start = i;
                let mut imag = false;
                let mut dec_width: u8 = 0;
                let mut hex_int = false;
                if c == b'0' && i + 1 < n && matches!(b[i + 1], b'x' | b'X' | b'b' | b'B') {
                    if matches!(b[i + 1], b'b' | b'B') {
                        // C23 binary literal: 0b1010[uuLL]
                        i += 2;
                        while i < n && matches!(b[i], b'0' | b'1') { i += 1; }
                        while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') { i += 1; }
                        hex_int = true;
                    } else {
                    i += 2;
                    let int_start = i;
                    while i < n && b[i].is_ascii_hexdigit() { i += 1; }
                    let int_end = i;
                    let mut frac_start = i;
                    let mut frac_end = i;
                    let mut has_dot = false;
                    if i < n && b[i] == b'.' {
                        has_dot = true;
                        i += 1;
                        frac_start = i;
                        while i < n && b[i].is_ascii_hexdigit() { i += 1; }
                        frac_end = i;
                    }
                    let mut has_p = false;
                    let mut exp: i64 = 0;
                    if i < n && (b[i] == b'p' || b[i] == b'P') {
                        has_p = true;
                        i += 1;
                        let mut eneg = false;
                        if i < n && (b[i] == b'+' || b[i] == b'-') { eneg = b[i] == b'-'; i += 1; }
                        let es = i;
                        let mut ev: i64 = 0;
                        while i < n && b[i].is_ascii_digit() {
                            ev = ev.saturating_mul(10).saturating_add((b[i] - b'0') as i64);
                            i += 1;
                        }
                        if es == i {
                            let (l, c2) = line_col(src, start);
                            return Err(format!("invalid floating literal: {} (line {}, column {})", &src[start..i], l, c2));
                        }
                        exp = if eneg { -ev } else { ev };
                    }
                    if has_dot || has_p {
                        // Hexadecimal floating constant: exponent required.
                        if (frac_end - frac_start) + (int_end - int_start) == 0 || (has_dot && !has_p) {
                            let (l, c2) = line_col(src, start);
                            return Err(format!("invalid floating literal: {} (line {}, column {})", &src[start..i], l, c2));
                        }
                        let mut hsuf: u8 = 0;
                        // Decimal suffix (df/dd/dl) after the exponent.
                        let mut hdec: u8 = 0;
                        if i + 1 < n && (b[i] == b'd' || b[i] == b'D') && matches!(b[i + 1], b'f' | b'F' | b'd' | b'D' | b'l' | b'L') {
                            // GCC: decimal suffixes are not allowed on
                            // hexadecimal floating constants.
                            let (l, c2) = line_col(src, start);
                            return Err(format!("invalid suffix '{}' with hexadecimal floating constant (line {}, column {})", &src[i..i + 2], l, c2));
                        } else {
                            while i < n && matches!(b[i], b'f' | b'F' | b'l' | b'L') {
                                hsuf = match b[i] { b'f' | b'F' => 1, _ => 2 };
                                i += 1;
                            }
                        }
                        let fsuf = hsuf;
                        let mut himag = false;
                        if i < n && matches!(b[i], b'i' | b'I' | b'j' | b'J') {
                            himag = true;
                            i += 1;
                            if i < n && (b[i] == b'f' || b[i] == b'F') { hsuf = 1; i += 1; }
                        }
                        // Accumulate the top 128 mantissa bits; bits beyond
                        // go to guard/sticky for round-to-nearest-even
                        // (adj counts dropped bits for the exponent).
                        let mut mant: u128 = 0;
                        let mut adj: i64 = 0;
                        let mut guard = false;
                        let mut sticky = false;
                        for &bb in b[int_start..int_end].iter().chain(b[frac_start..frac_end].iter()) {
                            let d = (bb as char).to_digit(16).unwrap() as u32;
                            for k in (0..4).rev() {
                                let bit = (d >> k) & 1 == 1;
                                if mant < (1u128 << 127) {
                                    mant = (mant << 1) | (bit as u128);
                                } else if !guard {
                                    guard = bit;
                                    adj += 1;
                                } else {
                                    sticky |= bit;
                                    adj += 1;
                                }
                            }
                        }
                        if guard && (sticky || mant & 1 == 1) {
                            mant = mant.wrapping_add(1);
                            if mant == 0 { mant = 1u128 << 127; adj += 1; }
                        }
                        let e2 = exp - 4 * ((frac_end - frac_start) as i64) + adj;
                        let v = mant as f64 * 2f64.powi(e2.clamp(-100000, 100000) as i32);
                        starts.push(start);
                        if hdec > 0 {
                            let digits: Vec<u8> = b[int_start..int_end].iter().chain(b[frac_start..frac_end].iter())
                                .map(|&bb| (bb as char).to_digit(16).unwrap() as u8).collect();
                            let e2 = (exp - 4 * ((frac_end - frac_start) as i64)) as i32;
                            out.push(Tok::Decimal(hex_decimal_bits(&digits, e2, hdec), hdec));
                        } else if hsuf == 2 {
                            let digits: Vec<u8> = b[int_start..int_end].iter().chain(b[frac_start..frac_end].iter())
                                .map(|&bb| (bb as char).to_digit(16).unwrap() as u8).collect();
                            let e2f = (exp - 4 * ((frac_end - frac_start) as i64)) as i32;
                            let bytes = hex_to_f80(&digits, e2f);
                            out.push(if himag { Tok::ImagF80(bytes) } else { Tok::F80(bytes) });
                        } else {
                            out.push(if himag { Tok::Imag(v, hsuf) } else { Tok::Float(v, fsuf) });
                        }
                        continue;
                    }
                    hex_int = true;
                    while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') { i += 1; }
                    }
                } else {
                    while i < n && b[i].is_ascii_digit() { i += 1; }
                    if i < n && b[i] == b'.' {
                        i += 1;
                        while i < n && b[i].is_ascii_digit() { i += 1; }
                    }
                    if i < n && (b[i] == b'e' || b[i] == b'E') {
                        i += 1;
                        if i < n && (b[i] == b'+' || b[i] == b'-') { i += 1; }
                        while i < n && b[i].is_ascii_digit() { i += 1; }
                    }
                    if i + 1 < n && (b[i] == b'd' || b[i] == b'D') && matches!(b[i + 1], b'f' | b'F' | b'd' | b'D' | b'l' | b'L') {
                        dec_width = dec_width_of(b[i + 1]);
                        i += 2;
                    } else if i < n && (b[i] == b'f' || b[i] == b'F') {
                        i += 1;
                    } else {
                        while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') { i += 1; }
                    }
                    // Imaginary suffix (`2.0i`, `1.0fi`, `1.0iF`): handled below.
                    if i < n && matches!(b[i], b'i' | b'I' | b'j' | b'J') {
                        imag = true; i += 1;
                        if i < n && matches!(b[i], b'f' | b'F') { i += 1; }
                    }
                }
                let text = &src[start..i];
                    let has_dot = !hex_int && text.contains('.');
                    let has_exp = !hex_int && (text.contains('e') || text.contains('E'));
                    starts.push(start);
                    if dec_width > 0 && !imag {
                        let (digits, e10) = decimal_parts(text);
                        out.push(Tok::Decimal(crate::ast::encode_bid_digits(false, &digits, e10, dec_width), dec_width));
                    } else if has_dot || has_exp || imag {
                        if imag {
                        let v: f64 = text.trim_end_matches(|c: char| matches!(c, 'u' | 'U' | 'l' | 'L' | 'f' | 'F' | 'i' | 'I' | 'j' | 'J')).parse()
                            .map_err(|_| { let (l, c2) = line_col(src, start); format!("invalid floating literal: {} (line {}, column {})", text, l, c2) })?;
                        let tb = text.as_bytes();
                        let mpos = tb.iter().position(|&c| matches!(c, b'i' | b'I' | b'j' | b'J')).unwrap_or(0);
                        let kind: u8 = if mpos > 0 && matches!(tb[mpos - 1], b'f' | b'F') { 1 }
                            else if mpos > 0 && matches!(tb[mpos - 1], b'l' | b'L') { 2 }
                            else if mpos + 1 < tb.len() && matches!(tb[mpos + 1], b'f' | b'F') { 1 }
                            else { 0 };
                        if kind == 2 {
                            let (digits, e10) = decimal_parts(text);
                            out.push(Tok::ImagF80(decimal_to_f80(&digits, e10)));
                        } else {
                            out.push(Tok::Imag(v, kind));
                        }
                        } else {
                        let v: f64 = text.trim_end_matches(|c: char| matches!(c, 'u' | 'U' | 'l' | 'L' | 'f' | 'F')).parse()
                            .map_err(|_| { let (l, c2) = line_col(src, start); format!("invalid floating literal: {} (line {}, column {})", text, l, c2) })?;
                        let kind: u8 = match text.chars().last() {
                            Some('f' | 'F') => 1,
                            Some('l' | 'L') => 2,
                            _ => 0,
                        };
                        if kind == 2 {
                            let (digits, e10) = decimal_parts(text);
                            out.push(Tok::F80(decimal_to_f80(&digits, e10)));
                        } else {
                            out.push(Tok::Float(v, kind));
                        }
                        }
                    } else {
                    out.push(parse_int(text).map_err(|e| { let (l, c2) = line_col(src, start); format!("{} (line {}, column {})", e, l, c2) })?);
                }
                continue;
            }
            if c == b'#' {
                // preprocessor directive: skip to end of line
                while i < n && b[i] != b'\n' { i += 1; }
                continue;
            }
            // punctuators (longest match first)
            let two: &[&str] = &[
                "%:%:", "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
                "->", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "...",
                "<:", ":>", "<%", "%>", "%:",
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
            if matched { continue; }
            if i < n && "+-*/%=<>!~&|^?:;,.(){}[]#".contains(c as char) {
                starts.push(i);
                out.push(Tok::Punct((c as char).to_string()));
                i += 1;
                continue;
            }
            let (l, c2) = line_col(src, i);
            return Err(format!("unexpected character: {} (line {}, column {})", c as char, l, c2));
        }
        // C string-literal concatenation: adjacent `"..." "..."` -> one.
        let mut merged: Vec<Tok> = Vec::with_capacity(out.len());
        let mut merged_starts: Vec<usize> = Vec::with_capacity(starts.len());
        for (t, st) in out.into_iter().zip(starts) {
            if let Tok::Str(b) = &t {
                if let Some(Tok::Str(prev)) = merged.last_mut() {
                    prev.push_str(b);
                    continue;
                }
                // Plain literal after a wide one: its chars join as units.
                if let Some(Tok::WStr(prev, _)) = merged.last_mut() {
                    prev.push_str(b);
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
                    let prev_s = std::mem::take(prev);
                    *merged.last_mut().unwrap() = Tok::WStr(format!("{}{}", prev_s, b), *kind);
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
        let ret = toks.iter().position(|t| matches!(t, Tok::Ident(s) if s == "return")).unwrap();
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
}
