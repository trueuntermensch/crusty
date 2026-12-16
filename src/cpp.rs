//! Full token-stream C preprocessor (C99/C11/C23 core).
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String),   // raw, including quotes
    Chr(String),   // raw, including quotes
    Punct(String),
    FuncParen, // '(' immediately after identifier (function-like #define)
    NL,            // newline (directive boundary)
    EOF,
}

impl Tok {
    fn text(&self) -> String {
        match self {
            Tok::Ident(s) | Tok::Num(s) | Tok::Punct(s) => s.clone(),
            Tok::FuncParen => "(".into(),
            Tok::Str(s) | Tok::Chr(s) => s.clone(),
            Tok::NL => "\n".into(),
            Tok::EOF => String::new(),
        }
    }
    fn is_ident(&self, name: &str) -> bool { matches!(self, Tok::Ident(s) if s == name) }
}

#[derive(Clone, Debug)]
struct Macro {
    func: bool,
    params: Vec<String>,
    varargs: bool,            // `...` or GNU NAME...
    vararg_name: Option<String>,
    body: Vec<Tok>,           // tokens (no NL inside body)
}

/// C standard dialect selected by `-std`.
/// `rank`: 1=c89, 2=c99, 3=c11, 4=c17, 5=c23. GNU spellings (`gnu11`…)
/// accept extensions at any level; the no-flag default is permissive
/// C23+GNU so existing inputs keep compiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StdMode {
    rank: u8,
    gnu: bool,
}

impl StdMode {
    pub fn default_permissive() -> Self { StdMode { rank: 5, gnu: true } }
    pub fn rank(&self) -> u8 { self.rank }
    pub fn is_gnu(&self) -> bool { self.gnu }
    /// True if a feature requiring standard rank `min` may be used:
    /// always in GNU modes, otherwise only at or above its standard.
    pub fn allows(&self, min_rank: u8) -> bool { self.gnu || self.rank >= min_rank }
    pub fn from_name(name: &str) -> Option<StdMode> {
        // GCC spellings: `c11`, `gnu11`, `iso9899:2011`.
        let owned;
        let (gnu, base) = match name.strip_prefix("gnu") {
            Some(rest) => { owned = format!("c{}", rest); (true, owned.as_str()) }
            None => (false, name),
        };
        let rank = match base {
            "c89" | "c90" | "iso9899:1990" => 1,
            "c99" | "c9x" | "iso9899:1999" => 2,
            "c11" | "c1x" | "iso9899:2011" => 3,
            "c17" | "c18" | "iso9899:2017" => 4,
            "c23" | "c2x" | "iso9899:2024" | "c2y" => 5,
            _ => return None,
        };
        Some(StdMode { rank, gnu })
    }
    /// `__STDC_VERSION__` body for this mode (absent before C99).
    pub fn version_macro(&self) -> Option<&'static str> {
        match self.rank {
            1 => None,
            2 => Some("199901L"),
            3 => Some("201112L"),
            4 => Some("201710L"),
            _ => Some("202311L"),
        }
    }
    pub fn label(&self) -> String {
        let base = match self.rank { 1 => "c89", 2 => "c99", 3 => "c11", 4 => "c17", _ => "c23" };
        if self.gnu { format!("gnu{}", &base[1..]) } else { base.to_string() }
    }
}

pub struct Cpp {
    macros: HashMap<String, Macro>,
    include_dirs: Vec<PathBuf>,
    target: crate::backend::Target,
    /// Standard dialect for gating (#embed, feature macros).
    std_mode: StdMode,
    /// Canonical paths of files already seen via `#pragma once`.
    once_files: std::collections::HashSet<PathBuf>,
    /// Files from `-include`, prepended to the main source in `run`.
    forced_includes: Vec<PathBuf>,
    /// Headers opened while preprocessing, in discovery order. The `bool` is
    /// true for system headers (searched after the `-I` directories).
    deps: Vec<(PathBuf, bool)>,
    depth: usize,
    counter: u64,
}

fn is_id_start(c: u8) -> bool { c.is_ascii_alphabetic() || c == b'_' }
fn is_id(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' }
fn is_num(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'.' || c == b'_' }

/// Translation phase 1 trigraph replacement (`??=`→`#`, `??(`→`[`, …),
/// applied everywhere including string literals, as the standard requires.
pub fn replace_trigraphs(src: &str) -> String {
    if !src.contains("??") { return src.to_string(); }
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'?' && i + 2 < b.len() && b[i + 1] == b'?' {
            let rep = match b[i + 2] {
                b'=' => Some('#'), b'/' => Some('\\'), b'\'' => Some('^'),
                b'(' => Some('['), b')' => Some(']'), b'!' => Some('|'),
                b'<' => Some('{'), b'>' => Some('}'), b'-' => Some('~'),
                _ => None,
            };
            if let Some(r) = rep { out.push(r); i += 3; continue; }
        }
        // copy one UTF-8 char verbatim
        let ch_len = utf8_len(b[i]);
        out.push_str(&src[i..(i + ch_len).min(src.len())]);
        i += ch_len;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 { 1 } else if first >= 0xF0 { 4 } else if first >= 0xE0 { 3 } else if first >= 0xC0 { 2 } else { 1 }
}

/// Decode a `\uXXXX`/`\UXXXXXXXX` at `b[*i..]` (i at the backslash);
/// on success returns the char and advances past the sequence.
fn decode_ucn(b: &[u8], i: &mut usize) -> Option<char> {
    if *i + 1 >= b.len() || b[*i] != b'\\' || !matches!(b[*i + 1], b'u' | b'U') { return None; }
    let ndig = if b[*i + 1] == b'u' { 4 } else { 8 };
    let mut v: u32 = 0;
    for k in 0..ndig {
        let pos = *i + 2 + k;
        if pos >= b.len() { return None; }
        let d = (b[pos] as char).to_digit(16)?;
        v = v * 16 + d;
    }
    let ch = char::from_u32(v)?;
    *i += 2 + ndig;
    Some(ch)
}

// ---------- tokenizer ----------
fn tokenize(src_in: &str) -> Vec<Tok> {
    let owned;
    let src: &str = if src_in.contains("??") {
        owned = replace_trigraphs(src_in);
        &owned
    } else { src_in };
    let b = src.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    let n = b.len();
    let mut adjacent = false;
    while i < n {
        let c = b[i];
        // line continuation
        if c == b'\\' && i + 1 < n && b[i + 1] == b'\n' { i += 2; adjacent = false; continue; }
        if c == b'\\' && i + 1 < n && b[i + 1] == b'\r' { i += 1; if i + 1 < n && b[i + 1] == b'\n' { i += 1; } i += 1; continue; }
        // comments
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' { i += 1; }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            if i + 1 < n { i += 2; }
            out.push(Tok::Punct(" ".into())); // a space marker (dropped later)
            adjacent = false; continue;
        }
        // newline
        if c == b'\n' { out.push(Tok::NL); i += 1; adjacent = false; continue; }
        if c == b'\r' { i += 1; continue; }
        // whitespace
        if c == b' ' || c == b'\t' || c == 0x0b || c == 0x0c { i += 1; adjacent = false; continue; }
        // prefixed string / char (L"...", u"...", U"...", u8"...", and
        // the char forms): one raw token including the prefix, so the
        // serialized output re-lexes as a single prefixed literal.
        {
            let plen = if c == b'u' && i + 2 < n && b[i + 1] == b'8' && (b[i + 2] == b'"' || b[i + 2] == b'\'') {
                Some(2)
            } else if (c == b'u' || c == b'U' || c == b'L') && i + 1 < n && (b[i + 1] == b'"' || b[i + 1] == b'\'') {
                Some(1)
            } else {
                None
            };
            if let Some(plen) = plen {
                let start = i;
                i += plen;
                let quote = b[i];
                i += 1;
                while i < n {
                    if b[i] == b'\\' { i += 2; continue; }
                    if b[i] == quote { i += 1; break; }
                    if b[i] == b'\n' { break; }
                    i += 1;
                }
                let raw = String::from_utf8_lossy(&b[start..i.min(n)]).to_string();
                out.push(if quote == b'"' { Tok::Str(raw) } else { Tok::Chr(raw) });
                adjacent = true;
                continue;
            }
        }
        // string / char
        if c == b'"' || c == b'\'' {
            let quote = c;
            let start = i;
            i += 1;
            while i < n {
                if b[i] == b'\\' { i += 2; continue; }
                if b[i] == quote { i += 1; break; }
                if b[i] == b'\n' { break; }
                i += 1;
            }
            let raw = String::from_utf8_lossy(&b[start..i.min(n)]).to_string();
            out.push(if quote == b'"' { Tok::Str(raw) } else { Tok::Chr(raw) });
            adjacent = true; continue;
        }
        // pp-number
        if c.is_ascii_digit() || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit()) {
            let start = i;
            let mut prev = 0u8;
            while i < n {
                let ch = b[i];
                // `+`/`-` belong to a pp-number only after an exponent marker.
                if is_num(ch) || ((ch == b'+' || ch == b'-') && matches!(prev, b'e' | b'E' | b'p' | b'P')) {
                    prev = ch;
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Num(String::from_utf8_lossy(&b[start..i]).to_string()));
            adjacent = true; continue;
        }
        // identifier (+ string literal prefixes); `\uXXXX`/`\UXXXXXXXX`
        // universal character names may appear in identifiers too.
        if is_id_start(c) || c >= 0x80 || (c == b'\\' && i + 1 < n && matches!(b[i + 1], b'u' | b'U')) {
            let start = i;
            let mut word = String::new();
            let mut saw_ucn = false;
            while i < n {
                if b[i] == b'\\' {
                    let save = i;
                    if let Some(ch) = decode_ucn(b, &mut i) { word.push(ch); saw_ucn = true; continue; }
                    i = save;
                    break;
                }
                if is_id(b[i]) { word.push(b[i] as char); i += 1; continue; }
                if b[i] >= 0x80 {
                    if let Some(ch) = src[i..].chars().next() { word.push(ch); i += ch.len_utf8(); continue; }
                }
                break;
            }
            if !saw_ucn {
                word = String::from_utf8_lossy(&b[start..i]).to_string();
            }
            // string prefix L"..." u8"..." u"..." U"..." R"..."
            if (word == "L" || word == "u8" || word == "u" || word == "U" || word == "R") && i < n && (b[i] == b'"' || b[i] == b'\'') {
                // re-process; simplest: backtrack and let next iteration handle quote, mark prefix by merging
                out.push(Tok::Ident(word));
                continue;
            }
            out.push(Tok::Ident(word));
            adjacent = true; continue;
        }
        // punctuator (greedy multi-char)
        let three = if i + 2 < n { Some(&b[i..i + 3]) } else { None };
        let two = if i + 1 < n { Some(&b[i..i + 2]) } else { None };
        let punct = match three {
            Some(b"...") => { i += 3; "...".to_string() }
            Some(b"<<=") | Some(b">>=") | Some(b"###") => { let s = String::from_utf8_lossy(three.unwrap()).to_string(); i += 3; s }
            _ => match two {
                Some(b"<<") | Some(b">>") | Some(b"<=") | Some(b">=") | Some(b"==") | Some(b"!=")
                | Some(b"&&") | Some(b"||") | Some(b"++") | Some(b"--") | Some(b"+=") | Some(b"-=")
                | Some(b"*=") | Some(b"/=") | Some(b"%=") | Some(b"&=") | Some(b"|=") | Some(b"^=")
                | Some(b"->") | Some(b"::") | Some(b"##") | Some(b"<:") | Some(b":>") | Some(b"<%")
                | Some(b"%>") | Some(b"%:") => { let s = String::from_utf8_lossy(two.unwrap()).to_string(); i += 2; s }
                _ => { i += 1; (c as char).to_string() }
            }
        };
        if punct == "(" && adjacent && matches!(out.last(), Some(Tok::Ident(_))) {
            out.push(Tok::FuncParen);
        } else {
            out.push(Tok::Punct(punct));
        }
        adjacent = true;
    }
    out.push(Tok::EOF);
    out
}

// drop the space markers used for comments
fn clean(toks: Vec<Tok>) -> Vec<Tok> {
    toks.into_iter()
        .filter(|t| !matches!(t, Tok::Punct(p) if p == " "))
        .map(|t| if matches!(t, Tok::FuncParen) { Tok::Punct("(".into()) } else { t })
        .collect()
}

// ---------- hide-set expansion ----------
fn expand(pp: &Cpp, toks: &[Tok], hidden: &[String]) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    let n = toks.len();
    while i < n {
        let t = toks[i].clone();
        if let Tok::Ident(name) = &t {
            // not hidden and is a macro?
            if !hidden.iter().any(|h| h == name) && !is_active_hidden(pp, &out, name) {
                if let Some(m) = pp.macros.get(name) {
                    if m.func {
                        // find '(' allowing nothing between
                        let j = i + 1;
                        // skip no whitespace (already removed)
                        if j < n && toks[j] == Tok::Punct("(".into()) {
                            if let Some((args, end)) = collect_args(toks, j) {
                                let mut h2 = hidden.to_vec();
                                h2.push(name.clone());
                                // prescan args (before substitution); hide-set NOT including this macro
                                let pargs: Vec<Vec<Tok>> = args.iter().map(|a| expand(pp, a, hidden)).collect();
                                let repl = substitute(pp, m, &args, &pargs, &h2);
                                let mut repl = expand(pp, &repl, &h2);
                                let mut next_i = end;
                                // The expansion may end with a function-like
                                // macro name whose `(` comes from the
                                // surrounding token stream (this happens when
                                // `##` builds a macro name, e.g. FFmpeg's
                                // SWS_GLUE3(SWS_FOR, TYPE, UOP)(...)).
                                loop {
                                    let mut merged = false;
                                    if let Some(Tok::Ident(last)) = repl.last() {
                                        if pp.macros.get(last).map(|m| m.func).unwrap_or(false)
                                            && next_i < n
                                            && toks[next_i] == Tok::Punct("(".into())
                                        {
                                            if let Some((args2, end2)) = collect_args(toks, next_i) {
                                                let m2 = pp.macros.get(last).unwrap().clone();
                                                let mut h3 = h2.clone();
                                                h3.push(last.clone());
                                                let pargs2: Vec<Vec<Tok>> =
                                                    args2.iter().map(|a| expand(pp, a, &h2)).collect();
                                                let sub = substitute(pp, &m2, &args2, &pargs2, &h3);
                                                let mut combined = repl[..repl.len() - 1].to_vec();
                                                combined.extend(expand(pp, &sub, &h3));
                                                repl = combined;
                                                next_i = end2;
                                                merged = true;
                                            }
                                        }
                                    }
                                    if !merged { break; }
                                }
                                out.extend(repl);
                                i = next_i;
                                continue;
                            }
                        }
                        // not followed by '(' -> output name
                        out.push(t);
                        i += 1;
                        continue;
                    } else {
                        let mut h2 = hidden.to_vec();
                        h2.push(name.clone());
                        let mut repl = substitute(pp, m, &[], &[], &h2);
                        let mut next_i = i + 1;
                        loop {
                            let r = expand(pp, &repl, &h2);
                            // An object-like macro can end with the name of a
                            // function-like macro whose `(` lives in the
                            // surrounding stream (`#define A F`, then `A(x)`).
                            // Rescan the two parts together.
                            let mut merged = false;
                            if let Some(Tok::Ident(last)) = r.last() {
                                if pp.macros.get(last).map(|m| m.func).unwrap_or(false)
                                    && next_i < n
                                    && toks[next_i] == Tok::Punct("(".into())
                                {
                                    if let Some((args, end)) = collect_args(toks, next_i) {
                                        let m2 = pp.macros.get(last).unwrap().clone();
                                        let mut h3 = h2.clone();
                                        h3.push(last.clone());
                                        let pargs: Vec<Vec<Tok>> =
                                            args.iter().map(|a| expand(pp, a, &h2)).collect();
                                        let sub = substitute(pp, &m2, &args, &pargs, &h3);
                                        let mut combined = r[..r.len() - 1].to_vec();
                                        combined.extend(expand(pp, &sub, &h3));
                                        repl = combined;
                                        next_i = end;
                                        merged = true;
                                    }
                                }
                            }
                            if !merged {
                                out.extend(r);
                                i = next_i;
                                break;
                            }
                        }
                        continue;
                    }
                }
            }
        }
        out.push(t);
        i += 1;
    }
    out
}

fn is_active_hidden(_pp: &Cpp, _out: &[Tok], _name: &str) -> bool { false }

fn collect_args(toks: &[Tok], open: usize) -> Option<(Vec<Vec<Tok>>, usize)> {
    let mut depth = 0i32;
    let mut args: Vec<Vec<Tok>> = vec![vec![]];
    let mut i = open;
    let n = toks.len();
    while i < n {
        match &toks[i] {
            Tok::EOF => return None,
            Tok::Punct(p) if p == "(" => { depth += 1; if depth > 1 { args.last_mut().unwrap().push(toks[i].clone()); } }
            Tok::Punct(p) if p == ")" => {
                depth -= 1;
                if depth == 0 {
                    // trailing empty arg for `()`
                    if args.len() == 1 && args[0].is_empty() { args.clear(); }
                    return Some((args, i + 1));
                }
                args.last_mut().unwrap().push(toks[i].clone());
            }
            Tok::Punct(p) if p == "," && depth == 1 => { args.push(vec![]); }
            other => args.last_mut().unwrap().push(other.clone()),
        }
        i += 1;
    }
    None
}

// substitute params, `#`, `##`, __VA_ARGS__/__VA_OPT__
fn substitute(pp: &Cpp, m: &Macro, raw_args: &[Vec<Tok>], pargs: &[Vec<Tok>], hidden: &[String]) -> Vec<Tok> {
    let mut map: HashMap<String, Vec<Tok>> = HashMap::new();
    let mut rawmap: HashMap<String, Vec<Tok>> = HashMap::new();
    for (k, name) in m.params.iter().enumerate() {
        let raw = raw_args.get(k).cloned().unwrap_or_default();
        let exp = pargs.get(k).cloned().unwrap_or_default();
        map.insert(name.clone(), exp);
        rawmap.insert(name.clone(), raw);
    }
    // varargs
    let extra_raw = if m.varargs && raw_args.len() > m.params.len() { raw_args[m.params.len()..].to_vec() } else { vec![] };
    let va_raw: Vec<Tok> = join_commas(&extra_raw);
    let va_exp: Vec<Tok> = join_commas(&if pargs.len() > m.params.len() { pargs[m.params.len()..].to_vec() } else { vec![] });
    map.insert("__VA_ARGS__".into(), va_exp.clone());
    rawmap.insert("__VA_ARGS__".into(), va_raw.clone());
    if let Some(vn) = &m.vararg_name {
        map.insert(vn.clone(), va_exp.clone());
        rawmap.insert(vn.clone(), va_raw.clone());
    }
    let va_empty = va_raw.is_empty();

    let body = process_va_opt(pp, &m.body, va_empty);
    // `##` paste + `#` stringize operate on raw replacement + raw args
    let body = paste(pp, &body, &rawmap);
    let body = stringize(&body, &rawmap);

    // param substitution (expanded form unless adjacent to ## / # handled already)
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < body.len() {
        match &body[i] {
            Tok::Ident(name) if map.contains_key(name) => {
                out.extend(map.get(name).cloned().unwrap_or_default());
            }
            Tok::Ident(name) if name == "__COUNTER__" => { out.push(Tok::Num(pp.counter.to_string())); }
            other => out.push(other.clone()),
        }
        i += 1;
    }
    let _ = hidden;
    out
}

fn join_commas(parts: &[Vec<Tok>]) -> Vec<Tok> {
    let mut out = vec![];
    for (i, p) in parts.iter().enumerate() {
        if i > 0 { out.push(Tok::Punct(",".into())); }
        out.extend(p.clone());
    }
    out
}

fn toks_to_string(toks: &[Tok]) -> String {
    let mut s = String::new();
    let mut first = true;
    for t in toks {
        match t {
            Tok::NL | Tok::EOF => {}
            _ => {
                let txt = t.text();
                if !txt.is_empty() {
                    if !first { s.push(' '); }
                    s.push_str(&txt);
                    first = false;
                }
            }
        }
    }
    s
}

// `#x` -> stringize, using raw arg
fn stringize(body: &[Tok], rawmap: &HashMap<String, Vec<Tok>>) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < body.len() {
        if body[i] == Tok::Punct("#".into()) {
            if let Some(Tok::Ident(name)) = body.get(i + 1) {
                let s = rawmap.get(name).map(|t| toks_to_string(t)).unwrap_or_default();
                let esc = s.replace('\\', "\\\\").replace('"', "\\\"");
                out.push(Tok::Str(format!("\"{}\"", esc)));
                i += 2;
                continue;
            }
        }
        out.push(body[i].clone());
        i += 1;
    }
    out
}

// `a ## b` token paste
fn paste(pp: &Cpp, body: &[Tok], rawmap: &HashMap<String, Vec<Tok>>) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < body.len() {
        if body[i] == Tok::Punct("##".into()) {
            let left = out.pop();
            let right_toks = match body.get(i + 1) {
                Some(Tok::Ident(name)) if rawmap.contains_key(name) => rawmap.get(name).cloned().unwrap_or_default(),
                Some(Tok::Ident(name)) if name == "__VA_ARGS__" => rawmap.get("__VA_ARGS__").cloned().unwrap_or_default(),
                Some(other) => vec![other.clone()],
                None => vec![],
            };
            // expand left name if it's a param
            let left_toks = match &left {
                Some(Tok::Ident(name)) if rawmap.contains_key(name) => rawmap.get(name).cloned().unwrap_or_default(),
                Some(Tok::Ident(name)) if name == "__VA_ARGS__" => rawmap.get("__VA_ARGS__").cloned().unwrap_or_default(),
                Some(t) => vec![t.clone()],
                None => vec![],
            };
            // handle `, ## __VA_ARGS__` empty-removal
            let left_is_comma = matches!(left, Some(Tok::Punct(p)) if p == ",");
            if left_is_comma && right_toks.is_empty() && (matches!(body.get(i + 1), Some(Tok::Ident(n)) if n == "__VA_ARGS__") || right_is_vararg(body, i, rawmap)) {
                // drop comma
                i += 2;
                continue;
            }
            let ls = toks_to_string(&left_toks);
            let rs = toks_to_string(&right_toks);
            let joined = format!("{}{}", ls, rs);
            let retoks = clean(tokenize(&joined));
            // remove trailing EOF
            let retoks: Vec<Tok> = retoks.into_iter().filter(|t| !matches!(t, Tok::EOF)).collect();
            out.extend(retoks);
            i += 2;
            continue;
        }
        out.push(body[i].clone());
        i += 1;
    }
    let _ = pp;
    out
}

fn right_is_vararg(body: &[Tok], i: usize, rawmap: &HashMap<String, Vec<Tok>>) -> bool {
    match body.get(i + 1) {
        Some(Tok::Ident(name)) => name == "__VA_ARGS__" || rawmap.get(name).map(|v| v.is_empty()).unwrap_or(false),
        _ => false,
    }
}

fn process_va_opt(pp: &Cpp, body: &[Tok], va_empty: bool) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    let _ = pp;
    while i < body.len() {
        if matches!(&body[i], Tok::Ident(s) if s == "__VA_OPT__") && body.get(i + 1) == Some(&Tok::Punct("(".into())) {
            if let Some((inner, end)) = collect_args(body, i + 1) {
                let content = join_commas(&inner);
                if !va_empty { out.extend(content); }
                i = end;
                continue;
            }
        }
        out.push(body[i].clone());
        i += 1;
    }
    out
}

// ---------- conditionals: evaluate integer constant expr ----------
fn eval_if(pp: &Cpp, toks: &[Tok], this_file: Option<&Path>) -> bool {
    // expand `defined X` / `defined(X)`, `__has_*`, then macros, then evaluate
    let s = toks_to_string(toks);
    let s = expand_defined(pp, &s);
    let s = expand_has(pp, &s, this_file);
    // expand macros in remaining text
    let ts = clean(tokenize(&s));
    let expanded = expand(pp, &ts, &[]);
    let expr = toks_to_string(&expanded);
    eval_const(&expr).map(|v| v != 0).unwrap_or(false)
}

fn expand_defined(pp: &Cpp, s: &str) -> String {
    let mut out = s.to_string();
    // `defined(X)`
    let mut guard = 0;
    loop {
        guard += 1; if guard > 100 { break; }
        if let Some(start) = out.find("defined") {
            let rest = out[start + 7..].trim_start();
            let (name, after_len) = if rest.starts_with('(') {
                let close = rest.find(')').unwrap_or(rest.len());
                let inner = rest[1..close].trim();
                (inner.to_string(), close + 1)
            } else {
                let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
                (rest[..end].to_string(), end)
            };
            let val = if pp.macros.contains_key(name.trim()) { "1" } else { "0" };
            let before = &out[..start];
            // compute after index in `out`
            let prefix_len = out.len() - rest.len() + after_len;
            let after = &out[prefix_len.min(out.len())..];
            out = format!("{}{}{}", before, val, after);
        } else { break; }
    }
    out
}

fn expand_has(pp: &Cpp, s: &str, this_file: Option<&Path>) -> String {
    let mut out = s.to_string();
    out = replace_call(&out, "__has_c_attribute", |inner| attr_value(inner).to_string());
    out = replace_call(&out, "__has_attribute", |inner| attr_value(inner).to_string());
    out = replace_call(&out, "__has_builtin", |inner| if is_known_builtin(inner.trim()) { "1".to_string() } else { "0".to_string() });
    out = replace_call(&out, "__has_extension", |_| if pp.std_mode.is_gnu() { "1".to_string() } else { "0".to_string() });
    out = replace_call(&out, "__has_include", |inner| {
        if file_probe(pp, inner, this_file) { "1".to_string() } else { "0".to_string() }
    });
    out = replace_call(&out, "__has_embed", |inner| {
        if file_probe(pp, inner, this_file) { "1".to_string() } else { "0".to_string() }
    });
    out = replace_call(&out, "__has_feature", |_| "0".to_string());
    out = replace_call(&out, "__has_warning", |_| "1".to_string());
    out
}

/// Existence test for `__has_include(...)` / `__has_embed(...)`: the
/// argument arrives token-joined with spaces (`< stdio . h >`), so all
/// whitespace is stripped before the candidate search.
fn file_probe(pp: &Cpp, inner: &str, this_file: Option<&Path>) -> bool {
    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let quoted = compact.starts_with('"');
    let header = compact.trim_matches(|c| c == '<' || c == '>' || c == '"');
    pp.include_candidates(header, this_file, quoted).iter().any(|(p, _)| p.is_file())
}

/// `__has_c_attribute` value: standard C23 attributes report the
/// C23 date (202311) in GCC at every -std level; other known
/// attributes report 1; unknown names report 0.
pub(crate) fn attr_value(inner: &str) -> i64 {
    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let last = compact.rsplit("::").next().unwrap_or(&compact);
    let name = last.split('(').next().unwrap_or(last).trim_matches('"');
    const STD23: &[&str] = &[
        "noreturn", "deprecated", "fallthrough", "maybe_unused",
        "unsequenced", "reproducible",
    ];
    if STD23.contains(&name) {
        202311
    } else if attr_known(inner) {
        1
    } else {
        0
    }
}

pub(crate) fn attr_known(inner: &str) -> bool {
    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let last = compact.rsplit("::").next().unwrap_or(&compact);
    let name = last.split('(').next().unwrap_or(last).trim_matches('"');
    const KNOWN: &[&str] = &[
        // Standard C23 attributes.
        "noreturn", "fallthrough", "unused", "deprecated", "maybe_unused",
        "unsequenced", "reproducible", "experimental", "fatal",
        // Common GNU attributes accepted by the parser.
        "aligned", "packed", "always_inline", "format", "visibility",
        "nonnull", "wur", "warn_unused_result", "pure", "const", "malloc",
        "used", "noinline", "hot", "cold", "weak", "alias", "constructor",
        "destructor", "section", "transparent_union",
    ];
    KNOWN.contains(&name)
}

pub(crate) fn is_known_builtin(name: &str) -> bool {
    const KNOWN: &[&str] = &[
        "__builtin_expect", "__builtin_expect_with_probability",
        "__builtin_assume_aligned", "__builtin_constant_p",
        "__builtin_unreachable", "__builtin_trap", "__builtin_debugtrap",
        "__builtin_types_compatible_p", "__builtin_offsetof",
        "__builtin_inf", "__builtin_inff", "__builtin_infl",
        "__builtin_huge_val", "__builtin_huge_valf", "__builtin_huge_vall",
        "__builtin_nan", "__builtin_nanf", "__builtin_nanl",
        "__builtin_nans", "__builtin_nansf", "__builtin_nansl",
        "__builtin_va_start", "__builtin_c23_va_start", "__builtin_va_arg",
        "__builtin_va_end", "__builtin_va_copy", "__builtin_va_list",
        "__builtin_choose_expr", "__builtin_tgmath",
        "__atomic_load", "__atomic_load_n", "__atomic_store", "__atomic_store_n",
        "__atomic_exchange", "__atomic_exchange_n", "__atomic_fetch_add",
        "__atomic_fetch_add_n", "__atomic_fetch_sub", "__atomic_fetch_sub_n",
        "__atomic_fetch_and", "__atomic_fetch_and_n", "__atomic_fetch_or",
        "__atomic_fetch_or_n", "__atomic_fetch_xor", "__atomic_fetch_xor_n",
        "__atomic_compare_exchange", "__atomic_compare_exchange_n",
        "__atomic_test_and_set", "__atomic_clear",
        "__atomic_is_lock_free", "__atomic_always_lock_free",
    ];
    KNOWN.contains(&name)
}

fn replace_call(s: &str, name: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = s.to_string();
    let mut guard = 0;
    loop {
        guard += 1; if guard > 100 { break; }
        let Some(start) = out.find(name) else { break };
        let rest = &out[start + name.len()..];
        let rest_trim = rest.trim_start();
        if !rest_trim.starts_with('(') { break; }
        let lead = rest.len() - rest_trim.len();
        let close = match rest_trim.find(')') { Some(c) => c, None => break };
        let inner = &rest_trim[1..close];
        let prefix_len = start + name.len() + lead;
        let after = &out[(prefix_len + close + 1).min(out.len())..];
        out = format!("{}{}{}", &out[..start], f(inner), after);
    }
    out
}

fn eval_const(expr: &str) -> Option<i64> {
    let ts = clean(tokenize(expr));
    let mut ts: Vec<Tok> = ts.into_iter().filter(|t| !matches!(t, Tok::EOF)).collect();
    // char literals -> numeric, `L'x'` etc. minimal
    for t in ts.iter_mut() {
        if let Tok::Chr(raw) = t {
            let v = char_value(raw);
            *t = Tok::Num(v.to_string());
        }
    }
    let mut pos = 0;
    let v = cexpr(&ts, &mut pos)?;
    Some(v)
}

fn char_value(raw: &str) -> i64 {
    let inner = raw.trim_start_matches('L').trim_start_matches('u').trim_start_matches('U').trim_matches('\'');
    let b = inner.as_bytes();
    if b.is_empty() { return 0; }
    if b[0] == b'\\' && b.len() >= 2 {
        return match b[1] {
            b'n' => 10, b't' => 9, b'r' => 13, b'0' => 0, b'\\' => 92, b'\'' => 39, b'"' => 34,
            b'x' => i64::from_str_radix(&inner[2..], 16).unwrap_or(0),
            b'u' | b'U' => {
                let mut idx = 0;
                match decode_ucn(b, &mut idx) {
                    Some(ch) => {
                        let mut buf = [0u8; 4];
                        ch.encode_utf8(&mut buf).as_bytes().iter().fold(0i64, |a, &x| (a << 8) | x as i64)
                    }
                    None => 0,
                }
            }
            d if d.is_ascii_digit() => i64::from_str_radix(&inner[1..], 8).unwrap_or(0),
            _ => b[1] as i64,
        };
    }
    // Narrow literal: pack up to 4 execution-charset bytes big-endian.
    b.iter().take(4).fold(0i64, |a, &x| (a << 8) | x as i64)
}

fn parse_num(t: &str) -> i64 {
    let s = t.trim_end_matches(['u', 'U', 'l', 'L'].as_ref());
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).unwrap_or(0) as i64
    } else if s.starts_with('0') && s.len() > 1 && s[1..].chars().all(|c| ('0'..='7').contains(&c)) {
        u64::from_str_radix(&s[1..], 8).unwrap_or(0) as i64
    } else {
        s.parse::<i64>().unwrap_or(0)
    }
}

// recursive descent on token stream for C preprocessor constant expressions
fn cexpr(ts: &[Tok], pos: &mut usize) -> Option<i64> { cond_expr(ts, pos) }
fn peek_p(ts: &[Tok], pos: usize, p: &str) -> bool { ts.get(pos) == Some(&Tok::Punct(p.into())) }

fn cond_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> {
    let c = or_expr(ts, pos)?;
    if peek_p(ts, *pos, "?") {
        *pos += 1;
        let a = cond_expr(ts, pos)?;
        if peek_p(ts, *pos, ":") { *pos += 1; } else { return None; }
        let b = cond_expr(ts, pos)?;
        return Some(if c != 0 { a } else { b });
    }
    Some(c)
}
fn or_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = and_expr(ts, pos)?; while peek_p(ts, *pos, "||") { *pos += 1; let r = and_expr(ts, pos)?; v = ((v != 0) || (r != 0)) as i64; } Some(v) }
fn and_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = bor_expr(ts, pos)?; while peek_p(ts, *pos, "&&") { *pos += 1; let r = bor_expr(ts, pos)?; v = ((v != 0) && (r != 0)) as i64; } Some(v) }
fn bor_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = bxor_expr(ts, pos)?; while peek_p(ts, *pos, "|") { *pos += 1; let r = bxor_expr(ts, pos)?; v |= r; } Some(v) }
fn bxor_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = band_expr(ts, pos)?; while peek_p(ts, *pos, "^") { *pos += 1; let r = band_expr(ts, pos)?; v ^= r; } Some(v) }
fn band_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = eq_expr(ts, pos)?; while peek_p(ts, *pos, "&") { *pos += 1; let r = eq_expr(ts, pos)?; v &= r; } Some(v) }
fn eq_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = rel_expr(ts, pos)?; loop { if peek_p(ts, *pos, "==") { *pos += 1; let r = rel_expr(ts, pos)?; v = (v == r) as i64; } else if peek_p(ts, *pos, "!=") { *pos += 1; let r = rel_expr(ts, pos)?; v = (v != r) as i64; } else { break; } } Some(v) }
fn rel_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = shift_expr(ts, pos)?; loop { if peek_p(ts, *pos, "<") { *pos += 1; let r = shift_expr(ts, pos)?; v = (v < r) as i64; } else if peek_p(ts, *pos, "<=") { *pos += 1; let r = shift_expr(ts, pos)?; v = (v <= r) as i64; } else if peek_p(ts, *pos, ">") { *pos += 1; let r = shift_expr(ts, pos)?; v = (v > r) as i64; } else if peek_p(ts, *pos, ">=") { *pos += 1; let r = shift_expr(ts, pos)?; v = (v >= r) as i64; } else { break; } } Some(v) }
fn shift_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = add_expr(ts, pos)?; loop { if peek_p(ts, *pos, "<<") { *pos += 1; let r = add_expr(ts, pos)?; v <<= r; } else if peek_p(ts, *pos, ">>") { *pos += 1; let r = add_expr(ts, pos)?; v >>= r; } else { break; } } Some(v) }
fn add_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = mul_expr(ts, pos)?; loop { if peek_p(ts, *pos, "+") { *pos += 1; let r = mul_expr(ts, pos)?; v += r; } else if peek_p(ts, *pos, "-") { *pos += 1; let r = mul_expr(ts, pos)?; v -= r; } else { break; } } Some(v) }
fn mul_expr(ts: &[Tok], pos: &mut usize) -> Option<i64> { let mut v = unary(ts, pos)?; loop { if peek_p(ts, *pos, "*") { *pos += 1; let r = unary(ts, pos)?; v *= r; } else if peek_p(ts, *pos, "/") { *pos += 1; let r = unary(ts, pos)?; if r == 0 { return None; } v /= r; } else if peek_p(ts, *pos, "%") { *pos += 1; let r = unary(ts, pos)?; if r == 0 { return None; } v %= r; } else { break; } } Some(v) }
fn unary(ts: &[Tok], pos: &mut usize) -> Option<i64> {
    if peek_p(ts, *pos, "!") { *pos += 1; let v = unary(ts, pos)?; return Some((v == 0) as i64); }
    if peek_p(ts, *pos, "~") { *pos += 1; let v = unary(ts, pos)?; return Some(!v); }
    if peek_p(ts, *pos, "-") { *pos += 1; let v = unary(ts, pos)?; return Some(-v); }
    if peek_p(ts, *pos, "+") { *pos += 1; return unary(ts, pos); }
    if peek_p(ts, *pos, "(") { *pos += 1; let v = cond_expr(ts, pos)?; if peek_p(ts, *pos, ")") { *pos += 1; } return Some(v); }
    match ts.get(*pos) {
        Some(Tok::Num(s)) => { *pos += 1; Some(parse_num(s)) }
        Some(Tok::Chr(s)) => { *pos += 1; Some(char_value(s)) }
        // `defined` already handled; unknown idents -> 0
        Some(Tok::Ident(_)) => { *pos += 1; Some(0) }
        _ => None,
    }
}

// ---------- directives / processing ----------
struct Cond { parent_active: bool, taken: bool, active: bool }

// Target width/architecture are passed explicitly to `Cpp::with_target`
// (no process-global state).

fn date_time_strings() -> (String, String) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y += 1; }
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    (format!("{} {:2} {}", MON[(m - 1) as usize], d, y),
     format!("{:02}:{:02}:{:02}", sod / 3600, (sod / 60) % 60, sod % 60))
}

impl Cpp {
    pub fn new(include_dirs: Vec<PathBuf>) -> Cpp {
        Self::with_target(include_dirs, crate::backend::Target::X86_64)
    }

    pub fn with_target(include_dirs: Vec<PathBuf>, target: crate::backend::Target) -> Cpp {
        Self::with_target_and_std(include_dirs, target, StdMode::default_permissive())
    }

    pub fn with_target_and_std(include_dirs: Vec<PathBuf>, target: crate::backend::Target, std_mode: StdMode) -> Cpp {
        let (arch, long_size) = match target {
            crate::backend::Target::Arm => (2usize, 4usize),
            crate::backend::Target::Aarch64 => (1usize, 8usize),
            crate::backend::Target::X86_64 => (0usize, 8usize),
            crate::backend::Target::X86 => (3usize, 4usize),
            crate::backend::Target::RiscV64 => (4usize, 8usize),
        };
        let mut macros = HashMap::new();
        let mut put = |name: &str, body: &str| { macros.insert(name.into(), Macro { func: false, params: vec![], varargs: false, vararg_name: None, body: clean(tokenize(body)).into_iter().filter(|t| !matches!(t, Tok::EOF)).collect() }); };
        put("__STDC__", "1");
        if let Some(v) = std_mode.version_macro() { put("__STDC_VERSION__", v); }
        put("__STDC_HOSTED__", "1");
        put("__STDC_UTF_16__", "1");
        put("__STDC_UTF_32__", "1");
        // Truthful feature macros for what is not (yet) supported:
        // _Imaginary types are not parsed, _Atomic has no RMW semantics,
        // and <complex.h> from glibc does not parse. _Thread_local has
        // no TLS model either, but it is governed by __STDC_NO_ATOMICS__
        // style rules in practice; threads.h works via libc, so
        // __STDC_NO_THREADS__ is deliberately not defined.
        put("__STDC_NO_IMAGINARY__", "1");
        // __atomic_* builtins are implemented (scalar types); the
        // <stdatomic.h> generic macros can now expand. The order
        // constants below are the compiler-provided ones system
        // headers expect (`memory_order_relaxed = __ATOMIC_RELAXED`).
        put("__ATOMIC_RELAXED", "0");
        put("__ATOMIC_CONSUME", "1");
        put("__ATOMIC_ACQUIRE", "2");
        put("__ATOMIC_RELEASE", "3");
        put("__ATOMIC_ACQ_REL", "4");
        put("__ATOMIC_SEQ_CST", "5");
        // Integer limits used by GCC's <limits.h> and <stdint.h>.
        put("__SCHAR_MAX__", "127");
        put("__SHRT_MAX__", "32767");
        put("__INT_MAX__", "2147483647");
        put("__WCHAR_MAX__", "2147483647");
        put("__WCHAR_MIN__", "(-__WCHAR_MAX__ - 1)");
        put("__WINT_MAX__", "4294967295U");
        put("__WINT_MIN__", "0U");
        put("__SIG_ATOMIC_MAX__", "2147483647");
        put("__SIG_ATOMIC_MIN__", "(-2147483647 - 1)");
        put("__UINT_MAX__", "4294967295U");
        put("__LONG_LONG_MAX__", "9223372036854775807LL");
        put("__ULONG_LONG_MAX__", "18446744073709551615ULL");
        // Hardware floating-point characteristics (x86-64 doubles).
        put("__FLT_RADIX__", "2");
        put("__FLT_EVAL_METHOD__", "0");
        put("__FLT_MANT_DIG__", "24");
        put("__FLT_DIG__", "6");
        put("__FLT_MIN_EXP__", "(-125)");
        put("__FLT_MIN_10_EXP__", "(-37)");
        put("__FLT_MAX_EXP__", "128");
        put("__FLT_MAX_10_EXP__", "38");
        put("__FLT_DECIMAL_DIG__", "9");
        put("__FLT_MAX__", "3.40282346638528859811704183484516925e+38F");
        put("__FLT_NORM_MAX__", "3.40282346638528859811704183484516925e+38F");
        put("__FLT_MIN__", "1.17549435082228750796873653722224568e-38F");
        put("__FLT_EPSILON__", "1.19209289550781250000000000000000000e-7F");
        put("__FLT_DENORM_MIN__", "1.40129846432481707092372958328991613e-45F");
        put("__FLT_HAS_DENORM__", "1");
        put("__FLT_HAS_INFINITY__", "1");
        put("__FLT_HAS_QUIET_NAN__", "1");
        put("__FLT_IS_IEC_60559__", "2");
        put("__DBL_MANT_DIG__", "53");
        put("__DBL_DIG__", "15");
        put("__DBL_MIN_EXP__", "(-1021)");
        put("__DBL_MIN_10_EXP__", "(-307)");
        put("__DBL_MAX_EXP__", "1024");
        put("__DBL_MAX_10_EXP__", "308");
        put("__DBL_DECIMAL_DIG__", "17");
        put("__DBL_MAX__", "((double)1.79769313486231570814527423731704357e+308L)");
        put("__DBL_NORM_MAX__", "((double)1.79769313486231570814527423731704357e+308L)");
        put("__DBL_MIN__", "((double)2.22507385850720138309023271733240406e-308L)");
        put("__DBL_EPSILON__", "((double)2.22044604925031308084726333618164062e-16L)");
        put("__DBL_DENORM_MIN__", "((double)4.94065645841246544176568792868221372e-324L)");
        put("__DBL_HAS_DENORM__", "1");
        put("__DBL_HAS_INFINITY__", "1");
        put("__DBL_HAS_QUIET_NAN__", "1");
        put("__DBL_IS_IEC_60559__", "2");
        put("__LDBL_MANT_DIG__", "53");
        put("__LDBL_DIG__", "15");
        put("__LDBL_MIN_EXP__", "(-1021)");
        put("__LDBL_MIN_10_EXP__", "(-307)");
        put("__LDBL_MAX_EXP__", "1024");
        put("__LDBL_MAX_10_EXP__", "308");
        put("__LDBL_DECIMAL_DIG__", "17");
        put("__DECIMAL_DIG__", "17");
        put("__LDBL_MAX__", "1.79769313486231570814527423731704357e+308L");
        put("__LDBL_NORM_MAX__", "1.79769313486231570814527423731704357e+308L");
        put("__LDBL_MIN__", "2.22507385850720138309023271733240406e-308L");
        put("__LDBL_EPSILON__", "2.22044604925031308084726333618164062e-16L");
        put("__LDBL_DENORM_MIN__", "4.94065645841246544176568792868221372e-324L");
        put("__LDBL_HAS_DENORM__", "1");
        put("__LDBL_HAS_INFINITY__", "1");
        put("__LDBL_HAS_QUIET_NAN__", "1");
        put("__LDBL_IS_IEC_60559__", "2");
        let lp64 = long_size == 8;
        if lp64 {
            put("__SIZE_TYPE__", "long unsigned int");
            put("__PTRDIFF_TYPE__", "long int");
            put("__INTPTR_TYPE__", "long int");
            put("__UINTPTR_TYPE__", "long unsigned int");
            put("__INTMAX_TYPE__", "long int");
            put("__UINTMAX_TYPE__", "long unsigned int");
            put("__INT64_TYPE__", "long int");
            put("__UINT64_TYPE__", "long unsigned int");
            put("__INT_LEAST64_TYPE__", "long int");
            put("__UINT_LEAST64_TYPE__", "long unsigned int");
            put("__INT_FAST64_TYPE__", "long int");
            put("__UINT_FAST64_TYPE__", "long unsigned int");
            put("__SIZEOF_LONG__", "8");
            put("__SIZEOF_POINTER__", "8");
            put("__SIZEOF_SIZE_T__", "8");
            put("__SIZEOF_PTRDIFF_T__", "8");
            put("__LP64__", "1");
            put("_LP64", "1");
            put("__SIZEOF_LONG_DOUBLE__", "16");
            put("__SIZEOF_INT128__", "16");
            put("__LONG_MAX__", "9223372036854775807L");
            put("__ULONG_MAX__", "18446744073709551615UL");
            put("__INTMAX_MAX__", "9223372036854775807L");
            put("__UINTMAX_MAX__", "18446744073709551615UL");
            put("__SIZE_MAX__", "18446744073709551615UL");
            put("__PTRDIFF_MAX__", "9223372036854775807L");
        } else {
            put("__SIZE_TYPE__", "unsigned int");
            put("__PTRDIFF_TYPE__", "int");
            put("__INTPTR_TYPE__", "int");
            put("__UINTPTR_TYPE__", "unsigned int");
            put("__INTMAX_TYPE__", "long long int");
            put("__UINTMAX_TYPE__", "long long unsigned int");
            put("__INT64_TYPE__", "long long int");
            put("__UINT64_TYPE__", "long long unsigned int");
            put("__INT_LEAST64_TYPE__", "long long int");
            put("__UINT_LEAST64_TYPE__", "long long unsigned int");
            put("__INT_FAST64_TYPE__", "long long int");
            put("__UINT_FAST64_TYPE__", "long long unsigned int");
            put("__SIZEOF_LONG__", "4");
            put("__SIZEOF_POINTER__", "4");
            put("__SIZEOF_SIZE_T__", "4");
            put("__SIZEOF_PTRDIFF_T__", "4");
            put("__SIZEOF_LONG_DOUBLE__", "8");
            put("__LONG_MAX__", "2147483647L");
            put("__ULONG_MAX__", "4294967295UL");
            put("__INTMAX_MAX__", "9223372036854775807LL");
            put("__UINTMAX_MAX__", "18446744073709551615ULL");
            put("__SIZE_MAX__", "4294967295U");
            put("__PTRDIFF_MAX__", "2147483647");
        }
        let (date, time) = date_time_strings();
        put("__DATE__", &format!("\"{}\"", date));
        put("__TIME__", &format!("\"{}\"", time));
        put("__WCHAR_TYPE__", "int");
        // Builtin type-name macros system headers spell typedefs with
        // (`typedef __CHAR16_TYPE__ char16_t;`), resp. the GNU version
        // markers glibc's <tgmath.h> et al. gate feature selection on.
        put("__CHAR16_TYPE__", "unsigned short");
        put("__CHAR32_TYPE__", "unsigned int");
        put("__INT_LEAST8_TYPE__", "signed char");
        put("__UINT_LEAST8_TYPE__", "unsigned char");
        put("__INT_LEAST16_TYPE__", "short int");
        put("__UINT_LEAST16_TYPE__", "unsigned short int");
        put("__INT_LEAST32_TYPE__", "int");
        put("__UINT_LEAST32_TYPE__", "unsigned int");
        put("__INT_FAST8_TYPE__", "signed char");
        put("__UINT_FAST8_TYPE__", "unsigned char");
        put("__INT_FAST16_TYPE__", "short int");
        put("__UINT_FAST16_TYPE__", "unsigned short int");
        put("__INT_FAST32_TYPE__", "int");
        put("__UINT_FAST32_TYPE__", "unsigned int");
        put("__GNUC__", "11");
        put("__GNUC_MINOR__", "4");
        put("__WINT_TYPE__", "unsigned int");
        put("__INT8_TYPE__", "signed char");
        put("__INT16_TYPE__", "short int");
        put("__INT32_TYPE__", "int");
        put("__UINT8_TYPE__", "unsigned char");
        put("__UINT16_TYPE__", "unsigned short int");
        put("__UINT32_TYPE__", "unsigned int");
        put("__CHAR_BIT__", "8");
        put("__SIZEOF_SHORT__", "2");
        put("__SIZEOF_INT__", "4");
        put("__SIZEOF_LONG_LONG__", "8");
        put("__SIZEOF_WCHAR_T__", "4");
        put("__SIZEOF_WINT_T__", "4");
        put("__SIZEOF_FLOAT__", "4");
        put("__SIZEOF_DOUBLE__", "8");
        put("__ORDER_LITTLE_ENDIAN__", "1234");
        put("__ORDER_BIG_ENDIAN__", "4321");
        put("__ORDER_PDP_ENDIAN__", "3412");
        put("__BYTE_ORDER__", "__ORDER_LITTLE_ENDIAN__");
        put("__FLOAT_WORD_ORDER__", "__ORDER_LITTLE_ENDIAN__");
        put("__linux__", "1");
        put("__linux", "1");
        put("linux", "1");
        put("__unix__", "1");
        put("__unix", "1");
        put("unix", "1");
        put("__ELF__", "1");
        match arch {
            1 => { put("__aarch64__", "1"); put("__ARM_64BIT_STATE", "1"); put("__ARM_ARCH", "8"); }
            2 => { put("__arm__", "1"); put("__ARM_ARCH", "7"); put("__ARM_EABI__", "1"); put("__ILP32__", "1"); put("__ARM_PCS_VFP", "1"); put("__ARM_PCS", "1"); }
            3 => { put("__i386__", "1"); put("__i386", "1"); put("__ILP32__", "1"); }
            4 => { put("__riscv", "1"); put("__riscv_xlen", "64"); put("__LP64__", "1"); put("__riscv_float_abi_double", "1"); put("__riscv_flen", "64"); }
            _ => { put("__x86_64__", "1"); put("__x86_64", "1"); put("__amd64__", "1"); put("__amd64", "1"); }
        }
        drop(put);
        Cpp { macros, include_dirs, target, std_mode, once_files: std::collections::HashSet::new(), forced_includes: Vec::new(), deps: Vec::new(), depth: 0, counter: 0 }
    }

    /// Define an object-like macro (used for command-line `-D`).
    /// Headers encountered so far, with a flag marking system headers.
    pub fn deps(&self) -> &[(PathBuf, bool)] {
        &self.deps
    }

    pub fn define(&mut self, name: &str, body: &str) {
        self.macros.insert(name.into(), Macro {
            func: false, params: vec![], varargs: false, vararg_name: None,
            body: clean(tokenize(body)).into_iter().filter(|t| !matches!(t, Tok::EOF)).collect(),
        });
    }

    /// Remove a macro (used for command-line `-U`).
    pub fn undef(&mut self, name: &str) {
        self.macros.remove(name);
    }

    /// Files named by `-include`: processed before the main source.
    pub fn set_forced_includes(&mut self, incs: Vec<PathBuf>) {
        self.forced_includes = incs;
    }

    pub fn run(&mut self, src: &str, this_file: Option<&Path>) -> Result<String, String> {
        if !self.forced_includes.is_empty() {
            // Take the list so recursive runs (via #include processing)
            // do not re-apply the forced includes.
            let incs = std::mem::take(&mut self.forced_includes);
            let mut combined = String::new();
            for f in &incs {
                let name = f.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
                combined.push_str(&format!("#include \"{}\"\n", name));
            }
            combined.push_str(src);
            return self.run(&combined, this_file);
        }
        let toks = tokenize(src);
        let out = self.process(toks, this_file)?;
        Ok(toks_to_string(&out))
    }

    fn process(&mut self, toks: Vec<Tok>, this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        // split into lines (NL separated); directives start with '#'
        let mut lines: Vec<Vec<Tok>> = vec![vec![]];
        for t in toks {
            if t == Tok::NL { lines.push(vec![]); } else { lines.last_mut().unwrap().push(t); }
        }
        let mut conds: Vec<Cond> = vec![];
        let mut out: Vec<Tok> = vec![];
        let mut pending: Vec<Tok> = vec![];
        let mut i = 0;
        let active = |conds: &Vec<Cond>| conds.iter().all(|c| c.active);

        while i < lines.len() {
            let line = lines[i].clone();
            let is_directive = line.first() == Some(&Tok::Punct("#".into()))
                || line.first() == Some(&Tok::Punct("%:".into()));
            if is_directive {
                if !pending.is_empty() {
                    let p = clean(std::mem::take(&mut pending));
                    let mut ex = expand(self, &p, &[]);
                    substitute_builtin(&mut ex, i + 1, this_file);
                    out.extend(ex);
                }
                let rest = &line[1..];
                let dir = match rest.first() { Some(Tok::Ident(d)) => d.clone(), _ => String::new() };
                let arg = rest.get(1..).unwrap_or(&[]);
                let act = active(&conds);
                match dir.as_str() {
                    "ifdef" => { let name = ident_of(arg); let cond = name.map(|n| self.macros.contains_key(&n)).unwrap_or(false); conds.push(Cond { parent_active: act, taken: cond, active: act && cond }); }
                    "ifndef" => { let name = ident_of(arg); let cond = !name.map(|n| self.macros.contains_key(&n)).unwrap_or(true); conds.push(Cond { parent_active: act, taken: cond, active: act && cond }); }
                    "if" => { let cond = act && eval_if(self, arg, this_file); conds.push(Cond { parent_active: act, taken: cond, active: cond }); }
                    "elif" => { if let Some(c) = conds.last_mut() { let cond = c.parent_active && !c.taken && eval_if(self, arg, this_file); c.active = cond; c.taken = c.taken || cond; } }
                    "elifdef" => { if let Some(c) = conds.last_mut() { let cond = c.parent_active && !c.taken && ident_of(arg).map(|n| self.macros.contains_key(&n)).unwrap_or(false); c.active = cond; c.taken = c.taken || cond; } }
                    "elifndef" => { if let Some(c) = conds.last_mut() { let cond = c.parent_active && !c.taken && !ident_of(arg).map(|n| self.macros.contains_key(&n)).unwrap_or(true); c.active = cond; c.taken = c.taken || cond; } }
                    "else" => { if let Some(c) = conds.last_mut() { c.active = c.parent_active && !c.taken; c.taken = true; } }
                    "endif" => { conds.pop(); }
                    "define" if act => self.do_define(arg)?,
                    "undef" if act => { if let Some(Tok::Ident(name)) = arg.first() { self.macros.remove(name); } }
                    "include" if act => { let inc = self.do_include(arg, this_file)?; out.extend(inc); out.push(Tok::Punct(";".into())); out.push(Tok::Punct(";".into())); }
                    "include_next" if act => { let inc = self.do_include_next(arg, this_file)?; out.extend(inc); out.push(Tok::Punct(";".into())); out.push(Tok::Punct(";".into())); }
                    "embed" if act => { let toks = self.read_embed(arg, this_file)?; out.extend(toks); }
                    "error" if act => return Err(format!("#error {}", toks_to_string(arg))),
                    "warning" if act => { eprintln!("#warning {}", toks_to_string(arg)); }
                    "line" => {}
                    "pragma" => {
                        if matches!(arg.first(), Some(Tok::Ident(s)) if s == "once") {
                            if let Some(f) = this_file {
                                let canon = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
                                self.once_files.insert(canon);
                            }
                        }
                    }
                    _ => {}
                }
                out.push(Tok::NL);
                i += 1;
                continue;
            }
            if active(&conds) {
                let mut t = line.clone();
                substitute_builtin(&mut t, i + 1, this_file);
                pending.extend(t);
            }
            i += 1;
        }
        if !pending.is_empty() {
            let mut p = clean(std::mem::take(&mut pending));
            let mut ex = expand(self, &p, &[]);
            substitute_builtin(&mut ex, i + 1, this_file);
            p.clear();
            out.extend(ex);
        }
        // _Pragma operator: remove `_Pragma ( "..." )`
        Ok(strip_pragma_op(out))
    }

    fn do_define(&mut self, arg: &[Tok]) -> Result<(), String> {
        let mut arg = arg.to_vec();
        if arg.is_empty() { return Err("#define without name".into()); }
        let name = match arg.remove(0) { Tok::Ident(n) => n, other => return Err(format!("#define name expected, got {:?}", other)) };
        // function-like iff `(` immediately after name in source (FuncParen marker).
        let func_like = matches!(arg.first(), Some(Tok::FuncParen));
        if func_like {
            arg.remove(0);
            let mut params = vec![];
            let mut varargs = false;
            let mut vararg_name = None;
            // parse params until ')'
            let mut k = 0;
            while k < arg.len() && arg[k] != Tok::Punct(")".into()) {
                match &arg[k] {
                    Tok::Ident(p) if p == "..." => { varargs = true; }
                    Tok::Punct(p) if p == "..." => { varargs = true; }
                    Tok::Ident(p) => {
                        params.push(p.clone());
                        // GNU NAME...
                        if arg.get(k + 1) == Some(&Tok::Punct("...".into())) { varargs = true; vararg_name = Some(p.clone()); k += 1; }
                    }
                    _ => {}
                }
                k += 1;
            }
            let body_start = k + 1;
            let body = if body_start <= arg.len() { clean(arg[body_start.min(arg.len())..].to_vec()) } else { vec![] };
            self.macros.insert(name.clone(), Macro { func: true, params, varargs, vararg_name, body });
        } else {
            self.macros.insert(name.clone(), Macro { func: false, params: vec![], varargs: false, vararg_name: None, body: clean(arg) });
        }
        Ok(())
    }

    fn do_include(&mut self, arg: &[Tok], this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        // header name; `quoted` selects whether the including file's directory
        // is searched (for <...> it must not be: <signal.h> inside
        // sys/wait.h resolves to /usr/include/signal.h, not sys/signal.h).
        let (name, quoted) = match arg {
            [Tok::Str(s), ..] => (s.trim_matches('"').to_string(), true),
            [Tok::Punct(p), Tok::Ident(..), ..] if p == "<" => {
                let mut s = String::new();
                for t in &arg[1..] { if t == &Tok::Punct(">".into()) { break; } s.push_str(&t.text()); }
                (s, false)
            }
            _ => {
                // computed include: expand then re-read
                let expanded = expand(self, arg, &[]);
                return self.do_include(&expanded, this_file);
            }
        };
        if self.depth > 128 { return Err("#include recursion too deep".into()); }
        let (text, path, sys) = self.read_include(&name, this_file, quoted)?;
        // `#pragma once`: a file that declared it is processed only once.
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if self.once_files.contains(&canon) { return Ok(vec![]); }
        if !self.deps.iter().any(|(p, _)| p == &path) {
            self.deps.push((path.clone(), sys));
        }
        self.depth += 1;
        let toks = tokenize(&text);
        let res = self.process(toks, Some(&path));
        self.depth -= 1;
        res
    }

    /// GNU `#include_next`: keep searching after the directory that provided
    /// the current file (used by FFmpeg's `compat/float/limits.h`).
    fn do_include_next(&mut self, arg: &[Tok], this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        let (name, quoted) = match arg {
            [Tok::Str(s), ..] => (s.trim_matches('"').to_string(), true),
            [Tok::Punct(p), Tok::Ident(..), ..] if p == "<" => {
                let mut s = String::new();
                for t in &arg[1..] { if t == &Tok::Punct(">".into()) { break; } s.push_str(&t.text()); }
                (s, false)
            }
            _ => {
                let expanded = expand(self, arg, &[]);
                return self.do_include_next(&expanded, this_file);
            }
        };
        if self.depth > 128 { return Err("#include recursion too deep".into()); }
        let (text, path, sys) = self.read_include_next(&name, this_file, quoted)?;
        if !self.deps.iter().any(|(p, _)| p == &path) {
            self.deps.push((path.clone(), sys));
        }
        self.depth += 1;
        let toks = tokenize(&text);
        let res = self.process(toks, Some(&path));
        self.depth -= 1;
        res
    }

    fn include_candidates(&self, name: &str, this_file: Option<&Path>, quoted: bool) -> Vec<(PathBuf, bool)> {
        let mut candidates: Vec<(PathBuf, bool)> = vec![];
        if quoted { if let Some(dir) = this_file.and_then(|f| f.parent()) { candidates.push((dir.join(name), false)); } }
        for d in &self.include_dirs { candidates.push((d.join(name), false)); }
        candidates.push((PathBuf::from(name), false));
        candidates.push((PathBuf::from("/usr/include").join(name), true));
        candidates.push((PathBuf::from("/usr/local/include").join(name), true));
        candidates.push((PathBuf::from("/usr/include/x86_64-linux-gnu").join(name), true));
        if let Ok(gcc) = std::fs::read_dir("/usr/lib/gcc") {
            for e in gcc.flatten() {
                let v = e.path();
                for sub in ["include", "include-fixed"] { let d = v.join(sub).join(name); if d.exists() { candidates.push((d, true)); } }
                if let Ok(vv) = std::fs::read_dir(&v) { for v2 in vv.flatten() { for sub in ["include", "include-fixed"] { let d = v2.path().join(sub).join(name); if d.exists() { candidates.push((d, true)); } } } }
            }
        }
        candidates
    }

    /// Built-in declarations for the x86 intrinsics headers: the real
    /// GCC headers use features (target attributes, __builtin_ia32_*
    /// everywhere) that this parser intentionally does not need.
    fn ia32_header_text() -> String {
        let mut s = String::new();
        s.push_str("typedef float __m128 __attribute__((vector_size(16)));\n");
        s.push_str("typedef double __m128d __attribute__((vector_size(16)));\n");
        s.push_str("typedef long long __m128i __attribute__((vector_size(16)));\n");
        for (name, ret, params) in crate::ast::IA32_TABLE {
            let ps: Vec<String> = params.iter().map(|c| crate::ast::ia32_code_spelling(c).to_string()).collect();
            s.push_str(&format!("extern {} _mm_{}({});\n", crate::ast::ia32_code_spelling(ret), name, ps.join(", ")));
        }
        s
    }

    fn read_include(&self, name: &str, this_file: Option<&Path>, quoted: bool) -> Result<(String, PathBuf, bool), String> {
        if self.target == crate::backend::Target::X86_64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if matches!(base,
                "immintrin.h" | "emmintrin.h" | "xmmintrin.h" | "x86intrin.h"
                | "smmintrin.h" | "tmmintrin.h" | "pmmintrin.h" | "nmmintrin.h"
                | "wmmintrin.h" | "amxintrin.h" | "ia32intrin.h")
            {
                return Ok((Self::ia32_header_text(), PathBuf::from(base), true));
            }
        }
        for (c, sys) in self.include_candidates(name, this_file, quoted) {
            if let Ok(text) = std::fs::read_to_string(&c) { return Ok((text, c, sys)); }
        }
        Err(format!("#include: cannot open {}", name))
    }

    fn read_include_next(&self, name: &str, this_file: Option<&Path>, quoted: bool) -> Result<(String, PathBuf, bool), String> {
        if self.target == crate::backend::Target::X86_64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if matches!(base,
                "immintrin.h" | "emmintrin.h" | "xmmintrin.h" | "x86intrin.h"
                | "smmintrin.h" | "tmmintrin.h" | "pmmintrin.h" | "nmmintrin.h"
                | "wmmintrin.h" | "amxintrin.h" | "ia32intrin.h")
            {
                return Ok((Self::ia32_header_text(), PathBuf::from(base), true));
            }
        }
        let candidates = self.include_candidates(name, this_file, quoted);
        let cur = this_file.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let mut start = 0usize;
        if let Some(cur) = &cur {
            for (i, (c, _)) in candidates.iter().enumerate() {
                let cc = std::fs::canonicalize(c).unwrap_or_else(|_| c.clone());
                if &cc == cur { start = i + 1; break; }
            }
        }
        for (c, sys) in candidates.iter().skip(start) {
            if let Ok(text) = std::fs::read_to_string(c) { return Ok((text, c.clone(), *sys)); }
        }
        Err(format!("#include_next: cannot open {}", name))
    }

    /// `#embed "file" [prefix(toks)] [suffix(toks)] [limit(N)]`
    /// (C23). Returns the full replacement token stream.
    fn read_embed(&self, arg: &[Tok], this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        if !self.std_mode.allows(5) {
            return Err("#embed requires C23 or later".into());
        }
        let name = match arg { [Tok::Str(s), ..] => s.trim_matches('"').to_string(), _ => return Ok(vec![]) };
        let mut limit: Option<usize> = None;
        let mut prefix: Vec<Tok> = vec![];
        let mut suffix: Vec<Tok> = vec![];
        let mut j = 1usize;
        while j < arg.len() {
            let pname = match &arg[j] { Tok::Ident(s) => s.clone(), _ => { j += 1; continue; } };
            if !matches!(pname.as_str(), "prefix" | "suffix" | "limit") {
                return Err(format!("#embed: unknown parameter {}", pname));
            }
            let is_paren = matches!(arg.get(j + 1), Some(Tok::Punct(p)) if p == "(") || matches!(arg.get(j + 1), Some(Tok::FuncParen));
            if !is_paren { return Err(format!("#embed: parameter {} requires (...)", pname)); }
            let mut depth = 0usize;
            let mut close = arg.len();
            for k in (j + 1)..arg.len() {
                match &arg[k] {
                    Tok::Punct(p) if p == "(" => depth += 1,
                    Tok::FuncParen => depth += 1,
                    Tok::Punct(p) if p == ")" => { depth -= 1; if depth == 0 { close = k; break; } }
                    _ => {}
                }
            }
            if close == arg.len() { return Err(format!("#embed: unterminated {}(...)", pname)); }
            let inner = &arg[j + 2..close];
            match pname.as_str() {
                "prefix" => { prefix = clean(tokenize(&toks_to_string(inner))).into_iter().filter(|t| !matches!(t, Tok::EOF)).collect(); }
                "suffix" => { suffix = clean(tokenize(&toks_to_string(inner))).into_iter().filter(|t| !matches!(t, Tok::EOF)).collect(); }
                "limit" => {
                    let txt = toks_to_string(inner);
                    let v = parse_num(txt.trim());
                    if v < 0 { return Err("#embed: limit must be non-negative".into()); }
                    limit = Some(v as usize);
                }
                _ => unreachable!(),
            }
            j = close + 1;
        }
        let mut candidates = vec![];
        if let Some(dir) = this_file.and_then(|f| f.parent()) { candidates.push(dir.join(&name)); }
        candidates.push(PathBuf::from(&name));
        for d in &self.include_dirs { candidates.push(d.join(&name)); }
        for c in candidates {
            if let Ok(mut b) = std::fs::read(&c) {
                if let Some(n) = limit { b.truncate(n); }
                let list = b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
                let mut out = prefix;
                if !list.is_empty() {
                    out.extend(clean(tokenize(&list)).into_iter().filter(|t| !matches!(t, Tok::EOF)));
                }
                out.extend(suffix);
                return Ok(out);
            }
        }
        Err(format!("#embed: cannot open {}", name))
    }
}

/// Replace `__LINE__` / `__FILE__` in a token stream. Line numbers are
/// approximate inside macro bodies (the invocation line is used).
fn substitute_builtin(toks: &mut [Tok], line: usize, file: Option<&Path>) {
    for t in toks.iter_mut() {
        if let Tok::Ident(n) = t {
            if n == "__LINE__" {
                *t = Tok::Num(line.to_string());
            } else if n == "__FILE__" {
                *t = Tok::Str(format!("\"{}\"", file.map(|f| f.to_string_lossy().to_string()).unwrap_or_default()));
            }
        }
    }
}

fn ident_of(toks: &[Tok]) -> Option<String> { match toks.first() { Some(Tok::Ident(s)) => Some(s.clone()), _ => None } }

fn strip_pragma_op(toks: Vec<Tok>) -> Vec<Tok> {
    let mut out = vec![];
    let mut i = 0;
    while i < toks.len() {
        if toks[i].is_ident("_Pragma") && toks.get(i + 1) == Some(&Tok::Punct("(".into())) {
            // skip _Pragma ( string )
            let mut j = i + 2;
            let mut depth = 1;
            while j < toks.len() && depth > 0 { if toks[j] == Tok::Punct("(".into()) { depth += 1; } if toks[j] == Tok::Punct(")".into()) { depth -= 1; } j += 1; }
            i = j;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_like_macro_expands() {
        let mut pp = Cpp::new(vec![]);
        let out = pp.run("#define VAL 42\nint x = VAL;\n", None).unwrap();
        assert!(out.contains("42"), "{}", out);
        assert!(!out.contains("VAL"), "{}", out);
    }

    #[test]
    fn conditional_branches_follow_defines() {
        let mut pp = Cpp::new(vec![]);
        pp.define("FEAT", "1");
        let out = pp.run("#ifdef FEAT\nyes\n#else\nno\n#endif\n", None).unwrap();
        assert!(out.contains("yes"), "{}", out);
        assert!(!out.contains("no"), "{}", out);
    }

    #[test]
    fn target_selects_predefined_macros() {
        let mut pp = Cpp::with_target(vec![], crate::backend::Target::Arm);
        let out = pp.run("#ifdef __arm__\narm\n#endif\n", None).unwrap();
        assert!(out.contains("arm"), "{}", out);
        let mut pp = Cpp::with_target(vec![], crate::backend::Target::X86_64);
        let out = pp.run("#ifdef __x86_64__\nx64\n#endif\n", None).unwrap();
        assert!(out.contains("x64"), "{}", out);
    }
}
