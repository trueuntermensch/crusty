// src/lexer.rs - C tokenizer
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Char(i64),
    Punct(String),
}

pub struct Lexer;

fn is_ident_start(c: u8) -> bool { c.is_ascii_alphabetic() || c == b'_' }
fn is_ident_char(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' }

fn radix_int(digits: &str, radix: u32) -> Tok {
    match i64::from_str_radix(digits, radix) {
        Ok(v) => Tok::Int(v),
        // Values above i64::MAX but within u64 (e.g. 0x8000000000000000)
        // keep their unsigned type instead of collapsing to zero.
        Err(_) => match u64::from_str_radix(digits, radix) {
            Ok(v) => Tok::UInt(v),
            Err(_) => Tok::Int(0),
        },
    }
}

fn parse_int(text: &str) -> Tok {
    let t = text.trim_end_matches(|c: char| matches!(c, 'u' | 'U' | 'l' | 'L'));
    if t.starts_with("0x") || t.starts_with("0X") {
        return radix_int(&t[2..], 16);
    }
    if t.len() > 1 && t.starts_with('0') && t.chars().all(|c| c.is_ascii_digit()) {
        return radix_int(t, 8);
    }
    match t.parse::<i64>() {
        Ok(v) => Tok::Int(v),
        Err(_) => Tok::UInt(t.parse::<u64>().unwrap_or(0)),
    }
}

fn parse_char(body: &[u8]) -> i64 {
    // body without surrounding quotes, after escape handling
    if body.len() == 1 {
        return body[0] as i64;
    }
    0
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
                b'0' => out.push('\0'),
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
        let b = src.as_bytes();
        let n = b.len();
        let mut i = 0usize;
        let mut out: Vec<Tok> = Vec::new();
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
                if !closed { return Err("unterminated comment".into()); }
                continue;
            }
            if c == b'"' {
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= n { return Err("unterminated string literal".into()); }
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
                out.push(Tok::Str(unescape(&s)));
                continue;
            }
            if c == b'\'' {
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= n { return Err("unterminated char literal".into()); }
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
                out.push(Tok::Char(unescape(&s).chars().next().unwrap_or('\0') as i64));
                continue;
            }
            if is_ident_start(c) {
                let start = i;
                while i < n && is_ident_char(b[i]) { i += 1; }
                out.push(Tok::Ident(src[start..i].to_string()));
                continue;
            }
            if c.is_ascii_digit()
                || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit())
            {
                let start = i;
                if c == b'0' && i + 1 < n && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                    i += 2;
                    while i < n && b[i].is_ascii_hexdigit() { i += 1; }
                    while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') { i += 1; }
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
                    if i < n && (b[i] == b'f' || b[i] == b'F') {
                        i += 1;
                    } else {
                        while i < n && matches!(b[i], b'u' | b'U' | b'l' | b'L') { i += 1; }
                    }
                }
                let text = &src[start..i];
                let has_dot = text.contains('.');
                let has_exp = text.contains('e') || text.contains('E');
                if has_dot || has_exp {
                    let v: f64 = text.trim_end_matches(|c: char| matches!(c, 'u' | 'U' | 'l' | 'L' | 'f' | 'F')).parse().unwrap_or(0.0);
                    out.push(Tok::Float(v));
                } else {
                    out.push(parse_int(text));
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
                "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
                "->", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "...",
            ];
            let mut matched = false;
            for p in two {
                if src[i..].starts_with(p) {
                    out.push(Tok::Punct(p.to_string()));
                    i += p.len();
                    matched = true;
                    break;
                }
            }
            if matched { continue; }
            if i < n && "+-*/%=<>!~&|^?:;,.(){}[]#".contains(c as char) {
                out.push(Tok::Punct((c as char).to_string()));
                i += 1;
                continue;
            }
            return Err(format!("unexpected character: {}", c as char));
        }
        // C string-literal concatenation: adjacent `"..." "..."` -> one.
        let mut merged: Vec<Tok> = Vec::with_capacity(out.len());
        for t in out {
            if let Tok::Str(b) = &t {
                if let Some(Tok::Str(prev)) = merged.last_mut() {
                    prev.push_str(b);
                    continue;
                }
            }
            merged.push(t);
        }
        Ok(merged)
    }
}
