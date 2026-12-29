//! Full token-stream C preprocessor (C99/C11/C23 core).
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String), // raw, including quotes
    Chr(String), // raw, including quotes
    Punct(String),
    FuncParen, // '(' immediately after identifier (function-like #define)
    NL,        // newline (directive boundary)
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
    fn is_ident(&self, name: &str) -> bool {
        matches!(self, Tok::Ident(s) if s == name)
    }
}

#[derive(Clone, Debug)]
struct Macro {
    func: bool,
    params: Vec<String>,
    varargs: bool, // `...` or GNU NAME...
    vararg_name: Option<String>,
    body: Vec<Tok>, // tokens (no NL inside body)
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
    pub fn default_permissive() -> Self {
        StdMode { rank: 5, gnu: true }
    }
    pub fn rank(&self) -> u8 {
        self.rank
    }
    pub fn is_gnu(&self) -> bool {
        self.gnu
    }
    /// True if a feature requiring standard rank `min` may be used:
    /// always in GNU modes, otherwise only at or above its standard.
    pub fn allows(&self, min_rank: u8) -> bool {
        self.gnu || self.rank >= min_rank
    }
    pub fn from_name(name: &str) -> Option<StdMode> {
        // GCC spellings: `c11`, `gnu11`, `iso9899:2011`.
        let owned;
        let (gnu, base) = match name.strip_prefix("gnu") {
            Some(rest) => {
                owned = format!("c{}", rest);
                (true, owned.as_str())
            }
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
        let base = match self.rank {
            1 => "c89",
            2 => "c99",
            3 => "c11",
            4 => "c17",
            _ => "c23",
        };
        if self.gnu {
            format!("gnu{}", &base[1..])
        } else {
            base.to_string()
        }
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
    /// Canonical path -> classic include-guard macro name (`#ifndef G / #define G ... #endif`).
    guard_cache: HashMap<PathBuf, String>,
    /// Files from `-include`, prepended to the main source in `run`.
    forced_includes: Vec<PathBuf>,
    /// Disable standard system include paths (`-nostdinc`).
    no_stdinc: bool,
    /// Disable compiler-builtin include paths (`-nobuiltininc`).
    no_builtininc: bool,
    /// Optional `--sysroot` prefix for system headers.
    sysroot: Option<PathBuf>,
    /// Enable basic C++ preprocessing (e.g. `<cstdio>` -> `<stdio.h>`).
    cxx_mode: bool,
    /// Top-level input filename for `__BASE_FILE__`.
    base_file: Option<String>,
    /// Headers opened while preprocessing, in discovery order. The `bool` is
    /// true for system headers (searched after the `-I` directories).
    deps: Vec<(PathBuf, bool)>,
    deps_set: std::collections::HashSet<PathBuf>,
    depth: usize,
    counter: u64,
    continue_on_error: bool,
    pub had_error: bool,
}

fn is_id_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}
fn is_num(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'.' || c == b'_'
}

/// Translation phase 1 trigraph replacement (`??=`→`#`, `??(`→`[`, …),
/// applied everywhere including string literals, as the standard requires.
pub fn replace_trigraphs(src: &str) -> String {
    if !src.contains("??") {
        return src.to_string();
    }
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'?' && i + 2 < b.len() && b[i + 1] == b'?' {
            let rep = match b[i + 2] {
                b'=' => Some('#'),
                b'/' => Some('\\'),
                b'\'' => Some('^'),
                b'(' => Some('['),
                b')' => Some(']'),
                b'!' => Some('|'),
                b'<' => Some('{'),
                b'>' => Some('}'),
                b'-' => Some('~'),
                _ => None,
            };
            if let Some(r) = rep {
                out.push(r);
                i += 3;
                continue;
            }
        }
        // copy one UTF-8 char verbatim
        let ch_len = utf8_len(b[i]);
        out.push_str(&src[i..(i + ch_len).min(src.len())]);
        i += ch_len;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else if first >= 0xC0 {
        2
    } else {
        1
    }
}

/// Decode a `\uXXXX`/`\UXXXXXXXX` at `b[*i..]` (i at the backslash);
/// on success returns the char and advances past the sequence.
fn decode_ucn(b: &[u8], i: &mut usize) -> Option<char> {
    if *i + 1 >= b.len() || b[*i] != b'\\' || !matches!(b[*i + 1], b'u' | b'U') {
        return None;
    }
    let ndig = if b[*i + 1] == b'u' { 4 } else { 8 };
    let mut v: u32 = 0;
    for k in 0..ndig {
        let pos = *i + 2 + k;
        if pos >= b.len() {
            return None;
        }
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
    } else {
        src_in
    };
    let b = src.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    let n = b.len();
    let mut adjacent = false;
    while i < n {
        let c = b[i];
        // line continuation
        if c == b'\\' && i + 1 < n && b[i + 1] == b'\n' {
            i += 2;
            adjacent = false;
            continue;
        }
        if c == b'\\' && i + 1 < n && b[i + 1] == b'\r' {
            i += 1;
            if i + 1 < n && b[i + 1] == b'\n' {
                i += 1;
            }
            i += 1;
            continue;
        }
        // comments
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < n {
                i += 2;
            }
            out.push(Tok::Punct(" ".into())); // a space marker (dropped later)
            adjacent = false;
            continue;
        }
        // newline
        if c == b'\n' {
            out.push(Tok::NL);
            i += 1;
            adjacent = false;
            continue;
        }
        if c == b'\r' {
            i += 1;
            continue;
        }
        // whitespace
        if c == b' ' || c == b'\t' || c == 0x0b || c == 0x0c {
            i += 1;
            adjacent = false;
            continue;
        }
        // prefixed string / char (L"...", u"...", U"...", u8"...", and
        // the char forms): one raw token including the prefix, so the
        // serialized output re-lexes as a single prefixed literal.
        {
            let plen = if c == b'u'
                && i + 2 < n
                && b[i + 1] == b'8'
                && (b[i + 2] == b'"' || b[i + 2] == b'\'')
            {
                Some(2)
            } else if (c == b'u' || c == b'U' || c == b'L')
                && i + 1 < n
                && (b[i + 1] == b'"' || b[i + 1] == b'\'')
            {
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
                    if b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == quote {
                        i += 1;
                        break;
                    }
                    if b[i] == b'\n' {
                        break;
                    }
                    i += 1;
                }
                let raw = String::from_utf8_lossy(&b[start..i.min(n)]).to_string();
                out.push(if quote == b'"' {
                    Tok::Str(raw)
                } else {
                    Tok::Chr(raw)
                });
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
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == quote {
                    i += 1;
                    break;
                }
                if b[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            let raw = String::from_utf8_lossy(&b[start..i.min(n)]).to_string();
            out.push(if quote == b'"' {
                Tok::Str(raw)
            } else {
                Tok::Chr(raw)
            });
            adjacent = true;
            continue;
        }
        // pp-number
        if c.is_ascii_digit() || (c == b'.' && i + 1 < n && b[i + 1].is_ascii_digit()) {
            let start = i;
            let mut prev = 0u8;
            while i < n {
                let ch = b[i];
                // C23 digit separator `'`: keep inside pp-number if followed by alnum.
                if ch == b'\'' && i + 1 < n && b[i + 1].is_ascii_alphanumeric() {
                    prev = b[i + 1];
                    i += 2;
                    continue;
                }
                // `+`/`-` belong to a pp-number only after an exponent marker.
                if is_num(ch)
                    || ((ch == b'+' || ch == b'-') && matches!(prev, b'e' | b'E' | b'p' | b'P'))
                {
                    prev = ch;
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Num(String::from_utf8_lossy(&b[start..i]).to_string()));
            adjacent = true;
            continue;
        }
        // identifier (+ string literal prefixes); `\uXXXX`/`\UXXXXXXXX`
        // universal character names may appear in identifiers too.
        if is_id_start(c)
            || c >= 0x80
            || (c == b'\\' && i + 1 < n && matches!(b[i + 1], b'u' | b'U') && {
                let mut tmp = i;
                decode_ucn(b, &mut tmp).is_some()
            })
        {
            let start = i;
            let mut word = String::new();
            let mut saw_ucn = false;
            while i < n {
                if b[i] == b'\\' {
                    let save = i;
                    if let Some(ch) = decode_ucn(b, &mut i) {
                        word.push(ch);
                        saw_ucn = true;
                        continue;
                    }
                    i = save;
                    break;
                }
                if is_id(b[i]) {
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
            if !saw_ucn {
                word = String::from_utf8_lossy(&b[start..i]).to_string();
            }
            // string prefix L"..." u8"..." u"..." U"..." R"..."
            if (word == "L" || word == "u8" || word == "u" || word == "U" || word == "R")
                && i < n
                && (b[i] == b'"' || b[i] == b'\'')
            {
                // re-process; simplest: backtrack and let next iteration handle quote, mark prefix by merging
                out.push(Tok::Ident(word));
                continue;
            }
            out.push(Tok::Ident(word));
            adjacent = true;
            continue;
        }
        // punctuator (greedy multi-char)
        let three = if i + 2 < n { Some(&b[i..i + 3]) } else { None };
        let two = if i + 1 < n { Some(&b[i..i + 2]) } else { None };
        let punct = match three {
            Some(b"...") => {
                i += 3;
                "...".to_string()
            }
            Some(b"<<=") | Some(b">>=") | Some(b"###") => {
                let s = String::from_utf8_lossy(three.unwrap_or_default()).to_string();
                i += 3;
                s
            }
            _ => match two {
                Some(b"<<") | Some(b">>") | Some(b"<=") | Some(b">=") | Some(b"==")
                | Some(b"!=") | Some(b"&&") | Some(b"||") | Some(b"++") | Some(b"--")
                | Some(b"+=") | Some(b"-=") | Some(b"*=") | Some(b"/=") | Some(b"%=")
                | Some(b"&=") | Some(b"|=") | Some(b"^=") | Some(b"->") | Some(b"::")
                | Some(b"##") | Some(b"<:") | Some(b":>") | Some(b"<%") | Some(b"%>")
                | Some(b"%:") => {
                    let s = String::from_utf8_lossy(two.unwrap_or_default()).to_string();
                    i += 2;
                    s
                }
                _ => {
                    i += 1;
                    (c as char).to_string()
                }
            },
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
        .map(|t| {
            if matches!(t, Tok::FuncParen) {
                Tok::Punct("(".into())
            } else {
                t
            }
        })
        .collect()
}

// ---------- hide-set expansion ----------
#[derive(Clone)]
struct HTok {
    tok: Tok,
    hide: Vec<String>,
}

fn expand(pp: &mut Cpp, toks: &[Tok], hidden: &[String]) -> Vec<Tok> {
    let htoks: Vec<HTok> = toks
        .iter()
        .cloned()
        .map(|tok| HTok {
            tok,
            hide: hidden.to_vec(),
        })
        .collect();
    expand_h(pp, &htoks).into_iter().map(|h| h.tok).collect()
}

fn with_hide(mut v: Vec<HTok>, add: &str) -> Vec<HTok> {
    for h in &mut v {
        if !h.hide.iter().any(|s| s == add) {
            h.hide.push(add.to_string());
        }
    }
    v
}

fn expand_h(pp: &mut Cpp, toks: &[HTok]) -> Vec<HTok> {
    let mut out: Vec<HTok> = vec![];
    let mut i = 0;
    let n = toks.len();
    while i < n {
        let ht = toks[i].clone();
        if let Tok::Ident(name) = &ht.tok {
            if !ht.hide.iter().any(|h| h == name) {
                if name == "__COUNTER__" && !pp.macros.contains_key("__COUNTER__") {
                    let c = pp.counter;
                    pp.counter += 1;
                    out.push(HTok {
                        tok: Tok::Num(c.to_string()),
                        hide: ht.hide,
                    });
                    i += 1;
                    continue;
                }
                if let Some(m) = pp.macros.get(name).cloned() {
                    if m.func {
                        let j = i + 1;
                        if j < n && toks[j].tok == Tok::Punct("(".into()) {
                            if let Some((args, end)) = collect_args_h(toks, j) {
                                let mut h2 = ht.hide.clone();
                                h2.push(name.clone());
                                let raw_args: Vec<Vec<Tok>> = args
                                    .iter()
                                    .map(|a| a.iter().map(|x| x.tok.clone()).collect())
                                    .collect();
                                let pargs: Vec<Vec<HTok>> =
                                    args.iter().map(|a| expand_h(pp, a)).collect();
                                let repl = substitute_h(pp, &m, &raw_args, &pargs, &h2, name);
                                let mut repl = expand_h(pp, &repl);
                                let mut next_i = end;
                                loop {
                                    let mut merged = false;
                                    if let Some(last_ht) = repl.last().cloned() {
                                        if let Tok::Ident(last) = &last_ht.tok {
                                            if !last_ht.hide.iter().any(|h| h == last) {
                                                if let Some(m2) =
                                                    pp.macros.get(last).filter(|m| m.func).cloned()
                                                {
                                                    if next_i < n
                                                        && toks[next_i].tok
                                                            == Tok::Punct("(".into())
                                                    {
                                                        if let Some((args2, end2)) =
                                                            collect_args_h(toks, next_i)
                                                        {
                                                            let mut h3 = last_ht.hide.clone();
                                                            h3.push(last.clone());
                                                            let raw2: Vec<Vec<Tok>> = args2
                                                                .iter()
                                                                .map(|a| {
                                                                    a.iter()
                                                                        .map(|x| x.tok.clone())
                                                                        .collect()
                                                                })
                                                                .collect();
                                                            let pargs2: Vec<Vec<HTok>> = args2
                                                                .iter()
                                                                .map(|a| expand_h(pp, a))
                                                                .collect();
                                                            let sub = substitute_h(
                                                                pp, &m2, &raw2, &pargs2, &h3, last,
                                                            );
                                                            let mut combined =
                                                                repl[..repl.len() - 1].to_vec();
                                                            combined.extend(expand_h(pp, &sub));
                                                            repl = combined;
                                                            next_i = end2;
                                                            merged = true;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if !merged {
                                        break;
                                    }
                                }
                                out.extend(repl);
                                i = next_i;
                                continue;
                            }
                        }
                        out.push(ht);
                        i += 1;
                        continue;
                    } else {
                        let mut h2 = ht.hide.clone();
                        h2.push(name.clone());
                        let mut repl = substitute_h(pp, &m, &[], &[], &h2, name);
                        let mut next_i = i + 1;
                        loop {
                            let r = expand_h(pp, &repl);
                            let mut merged = false;
                            if let Some(last_ht) = r.last().cloned() {
                                if let Tok::Ident(last) = &last_ht.tok {
                                    if !last_ht.hide.iter().any(|h| h == last) {
                                        if let Some(m2) =
                                            pp.macros.get(last).filter(|m| m.func).cloned()
                                        {
                                            if next_i < n
                                                && toks[next_i].tok == Tok::Punct("(".into())
                                            {
                                                if let Some((args, end)) =
                                                    collect_args_h(toks, next_i)
                                                {
                                                    let mut h3 = last_ht.hide.clone();
                                                    h3.push(last.clone());
                                                    let raw_args: Vec<Vec<Tok>> = args
                                                        .iter()
                                                        .map(|a| {
                                                            a.iter()
                                                                .map(|x| x.tok.clone())
                                                                .collect()
                                                        })
                                                        .collect();
                                                    let pargs: Vec<Vec<HTok>> = args
                                                        .iter()
                                                        .map(|a| expand_h(pp, a))
                                                        .collect();
                                                    let sub = substitute_h(
                                                        pp, &m2, &raw_args, &pargs, &h3, last,
                                                    );
                                                    let mut combined = r[..r.len() - 1].to_vec();
                                                    combined.extend(expand_h(pp, &sub));
                                                    repl = combined;
                                                    next_i = end;
                                                    merged = true;
                                                }
                                            }
                                        }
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
        out.push(ht);
        i += 1;
    }
    out
}

fn collect_args(toks: &[Tok], open: usize) -> Option<(Vec<Vec<Tok>>, usize)> {
    let mut depth = 0i32;
    let mut args: Vec<Vec<Tok>> = vec![vec![]];
    let mut i = open;
    let n = toks.len();
    while i < n {
        match &toks[i] {
            Tok::EOF => return None,
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                if depth > 1 {
                    if let Some(last) = args.last_mut() {
                        last.push(toks[i].clone());
                    }
                }
            }
            Tok::Punct(p) if p == ")" => {
                depth -= 1;
                if depth == 0 {
                    if args.len() == 1 && args[0].is_empty() {
                        args.clear();
                    }
                    return Some((args, i + 1));
                }
                if let Some(last) = args.last_mut() {
                    last.push(toks[i].clone());
                }
            }
            Tok::Punct(p) if p == "," && depth == 1 => {
                args.push(vec![]);
            }
            _ => {
                if let Some(last) = args.last_mut() {
                    last.push(toks[i].clone());
                }
            }
        }
        i += 1;
    }
    None
}

fn collect_args_h(toks: &[HTok], open: usize) -> Option<(Vec<Vec<HTok>>, usize)> {
    let mut depth = 0i32;
    let mut args: Vec<Vec<HTok>> = vec![vec![]];
    let mut i = open;
    let n = toks.len();
    while i < n {
        match &toks[i].tok {
            Tok::EOF => return None,
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                if depth > 1 {
                    if let Some(last) = args.last_mut() {
                        last.push(toks[i].clone());
                    }
                }
            }
            Tok::Punct(p) if p == ")" => {
                depth -= 1;
                if depth == 0 {
                    if args.len() == 1 && args[0].is_empty() {
                        args.clear();
                    }
                    return Some((args, i + 1));
                }
                if let Some(last) = args.last_mut() {
                    last.push(toks[i].clone());
                }
            }
            Tok::Punct(p) if p == "," && depth == 1 => {
                args.push(vec![]);
            }
            _ => {
                if let Some(last) = args.last_mut() {
                    last.push(toks[i].clone());
                }
            }
        }
        i += 1;
    }
    None
}

fn join_commas_h(parts: &[Vec<HTok>], hide: &[String]) -> Vec<HTok> {
    let mut out = vec![];
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(HTok {
                tok: Tok::Punct(",".into()),
                hide: hide.to_vec(),
            });
        }
        out.extend(p.clone());
    }
    out
}

fn substitute_h(
    pp: &mut Cpp,
    m: &Macro,
    raw_args: &[Vec<Tok>],
    pargs: &[Vec<HTok>],
    hidden: &[String],
    macro_name: &str,
) -> Vec<HTok> {
    let mut map: HashMap<String, Vec<HTok>> = HashMap::new();
    let mut rawmap: HashMap<String, Vec<Tok>> = HashMap::new();
    for (k, name) in m.params.iter().enumerate() {
        let raw = raw_args.get(k).cloned().unwrap_or_default();
        let exp = with_hide(pargs.get(k).cloned().unwrap_or_default(), macro_name);
        map.insert(name.clone(), exp);
        rawmap.insert(name.clone(), raw);
    }
    let extra_raw = if m.varargs && raw_args.len() > m.params.len() {
        raw_args[m.params.len()..].to_vec()
    } else {
        vec![]
    };
    let va_raw: Vec<Tok> = join_commas(&extra_raw);
    let va_exp: Vec<HTok> = with_hide(
        join_commas_h(
            &if pargs.len() > m.params.len() {
                pargs[m.params.len()..].to_vec()
            } else {
                vec![]
            },
            hidden,
        ),
        macro_name,
    );
    map.insert("__VA_ARGS__".into(), va_exp.clone());
    rawmap.insert("__VA_ARGS__".into(), va_raw.clone());
    if let Some(vn) = &m.vararg_name {
        map.insert(vn.clone(), va_exp.clone());
        rawmap.insert(vn.clone(), va_raw.clone());
    }
    let va_empty = va_raw.is_empty();

    let body = process_va_opt(pp, &m.body, va_empty);
    let body = stringize(&body, &rawmap);
    let body = paste(pp, &body, &rawmap);

    let mut out: Vec<HTok> = vec![];
    for (t, from_paste) in body {
        match &t {
            Tok::Ident(name) if !from_paste && map.contains_key(name) => {
                out.extend(map.get(name).cloned().unwrap_or_default());
            }
            Tok::Ident(name) if !from_paste && name == "__COUNTER__" => {
                let c = pp.counter;
                pp.counter += 1;
                out.push(HTok {
                    tok: Tok::Num(c.to_string()),
                    hide: hidden.to_vec(),
                });
            }
            _ => out.push(HTok {
                tok: t,
                hide: hidden.to_vec(),
            }),
        }
    }
    out
}

fn join_commas(parts: &[Vec<Tok>]) -> Vec<Tok> {
    let mut out = vec![];
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(Tok::Punct(",".into()));
        }
        out.extend(p.clone());
    }
    out
}

fn toks_to_string(toks: &[Tok]) -> String {
    toks_to_string_opts(toks, false, false)
}

fn toks_to_string_opts(toks: &[Tok], asm_eq: bool, is_lds: bool) -> String {
    let mut s = String::new();
    let mut first = true;
    let mut prev_no_space_after = false;
    let mut prev_text = String::new();
    let mut in_sec_name = false;
    let mut paren_depth: usize = 0;
    let mut stmt_pos: usize = 0;
    for (idx, t) in toks.iter().enumerate() {
        match t {
            Tok::EOF => {}
            Tok::NL => {
                if !s.is_empty() && !s.ends_with('\n') {
                    s.push('\n');
                }
                first = true;
                prev_no_space_after = false;
                prev_text.clear();
                in_sec_name = false;
                paren_depth = 0;
                stmt_pos = 0;
            }
            _ => {
                let txt = t.text();
                if !txt.is_empty() {
                    if matches!(txt.as_str(), "," | ";") {
                        in_sec_name = false;
                    }
                    let next_txt = toks.get(idx + 1).map(|nt| nt.text());
                    let next_is_at = next_txt.as_deref() == Some("@");
                    let after_gas_empty = prev_text == ")"
                        && idx >= 3
                        && toks[idx - 2].text() == "("
                        && toks[idx - 3].text() == "\\";
                    let next_is_sec_body = txt == ":"
                        && toks[idx + 1..]
                            .iter()
                            .find(|nt| !matches!(nt, Tok::NL | Tok::EOF))
                            .is_some_and(|nt| {
                                matches!(nt.text().as_str(), "{" | "AT" | "SUBALIGN")
                            });
                    let eq_no_space = asm_eq
                        && txt == "="
                        && prev_text != "."
                        && !prev_text.is_empty()
                        && prev_text
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_')
                        && !matches!(next_txt.as_deref(), Some("=" | "."));
                    let lds_arch_dash = is_lds
                        && ((prev_text == "x86"
                            && txt == "-"
                            && next_txt.as_deref() == Some("64"))
                            || (paren_depth > 0
                                && matches!(txt.as_str(), "+" | "-")
                                && !prev_text.is_empty()
                                && prev_text
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                                && next_txt.as_deref().is_some_and(|nt| {
                                    nt == "*"
                                        || nt.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                                })));
                    let dollar_sign =
                        asm_eq && prev_text == "$" && matches!(txt.as_str(), "-" | "+");
                    let in_arith_op = dollar_sign
                        || lds_arch_dash
                        || (paren_depth == 0
                            && matches!(txt.as_str(), "+" | "-" | "*")
                            && ((prev_text.ends_with(|c: char| {
                                c.is_ascii_digit() || c == 'b' || c == 'f' || c == ')'
                            }) && next_txt.as_deref().is_some_and(|nt| {
                                nt.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '(')
                            })) || (asm_eq
                                && stmt_pos >= 2
                                && prev_text.ends_with(|c: char| {
                                    c.is_ascii_alphanumeric() || c == '_' || c == ')'
                                })
                                && next_txt.as_deref().is_some_and(|nt| {
                                    nt.starts_with(|c: char| {
                                        c.is_ascii_alphanumeric()
                                            || c == '_'
                                            || c == '.'
                                            || c == '('
                                            || c == '\\'
                                    })
                                }))));
                    let disp_paren = txt == "("
                        && !prev_text.is_empty()
                        && (prev_text == ")"
                            || prev_text
                                .bytes()
                                .all(|b| b.is_ascii_digit() || b == b'x' || b == b'X')
                            || (asm_eq
                                && stmt_pos >= 2
                                && !matches!(
                                    prev_text.as_str(),
                                    "movb"
                                        | "movw"
                                        | "movl"
                                        | "movq"
                                        | "movzbl"
                                        | "movzwl"
                                        | "movzbq"
                                        | "movzwq"
                                        | "movsbl"
                                        | "movswl"
                                        | "movsbq"
                                        | "movswq"
                                        | "movslq"
                                        | "leaq"
                                        | "leal"
                                )
                                && prev_text
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '_')));
                    let dot_member = (is_lds || paren_depth > 0)
                        && ((txt == "."
                            && !prev_text.is_empty()
                            && prev_text
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_')
                            && !matches!(
                                prev_text.as_str(),
                                "section" | "pushsection" | "subsection"
                            )
                            && next_txt.as_deref().is_some_and(|nt| {
                                let after_subsec = idx >= 3
                                    && toks[idx - 2].text() == "."
                                    && matches!(
                                        toks[idx - 3].text().as_str(),
                                        "text" | "rodata" | "data" | "init" | "exit"
                                    );
                                let new_lds_sec = is_lds
                                    && (nt == prev_text
                                        || (after_subsec
                                            && matches!(
                                                nt,
                                                "text"
                                                    | "rodata"
                                                    | "data"
                                                    | "init"
                                                    | "exit"
                                                    | "discard"
                                            ))
                                        || (prev_text == "data" && nt == "exit")
                                        || (matches!(nt, "text" | "rodata" | "data" | "discard")
                                            && !matches!(
                                                prev_text.as_str(),
                                                "init"
                                                    | "exit"
                                                    | "ref"
                                                    | "entry"
                                                    | "sched"
                                                    | "spinlock"
                                                    | "kprobes"
                                                    | "softirqentry"
                                                    | "static_call"
                                                    | "cpuidle"
                                                    | "noinstr"
                                                    | "rel"
                                            )));
                                !new_lds_sec
                                    && nt.starts_with(|c: char| {
                                        c.is_ascii_alphabetic()
                                            || c == '_'
                                            || c == '*'
                                            || c == '.'
                                            || c == '['
                                    })
                            }))
                            || (txt.starts_with('.')
                                && txt.len() > 1
                                && txt.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit())
                                && !prev_text.is_empty()
                                && prev_text
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '_')));
                    let avoid_paste = (prev_text == "-" && txt == "-")
                        || (prev_text == "+" && txt == "+")
                        || (prev_text == "."
                            && (matches!(txt.as_str(), "=" | "+=" | "-=" | "+" | "-" | "/")
                                || (txt == "*" && paren_depth == 0)))
                        || (prev_text == "=" && txt == "=")
                        || (is_lds && txt == ":" && paren_depth == 0)
                        || (is_lds && prev_text == "}" && txt == "/")
                        || next_is_sec_body;
                    let no_space_before = !avoid_paste
                        && (matches!(txt.as_str(), "[" | "]" | ":" | "," | ";" | "/" | ")")
                            || (is_lds
                                && paren_depth > 0
                                && txt == "*"
                                && (prev_text == "]"
                                    || (!prev_text.is_empty()
                                        && prev_text
                                            .chars()
                                            .all(|c| c.is_ascii_alphanumeric() || c == '_'))))
                            || eq_no_space
                            || in_arith_op
                            || disp_paren
                            || dot_member
                            || after_gas_empty
                            || (txt == "."
                                && in_sec_name
                                && prev_text != "section"
                                && prev_text != "pushsection")
                            || (txt.starts_with('.') && prev_text.ends_with('_'))
                            || (txt == "\\"
                                && (next_is_at
                                    || prev_text.ends_with('_')
                                    || next_txt.as_deref() == Some("(")
                                    || (asm_eq
                                        && !prev_text.starts_with('.')
                                        && (idx < 2
                                            || (toks[idx - 2].text() != "."
                                                && toks[idx - 2].text() != "\\"))
                                        && (stmt_pos >= 2
                                            || prev_text.eq_ignore_ascii_case("v"))))));
                    if !first && (avoid_paste || (!prev_no_space_after && !no_space_before)) {
                        s.push(' ');
                    }
                    s.push_str(&txt);
                    if txt == "(" {
                        paren_depth += 1;
                    } else if txt == ")" {
                        paren_depth = paren_depth.saturating_sub(1);
                    }
                    first = false;
                    prev_no_space_after =
                        matches!(txt.as_str(), "[" | "%" | "." | "/" | "\\" | "(" | "@")
                            || eq_no_space
                            || in_arith_op
                            || (is_lds && paren_depth > 0 && txt == ":")
                            || ((is_lds && paren_depth > 0 || asm_eq)
                                && txt == "$"
                                && next_txt.as_deref().is_some_and(|nt| {
                                    nt.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                                }))
                            || (is_lds
                                && paren_depth > 0
                                && txt == "*"
                                && next_txt.as_deref().is_some_and(|nt| {
                                    nt.starts_with(|c: char| {
                                        c == '.'
                                            || c == '$'
                                            || c.is_ascii_alphanumeric()
                                            || c == '_'
                                    })
                                }));
                    if prev_text == "." && matches!(txt.as_str(), "section" | "pushsection") {
                        in_sec_name = true;
                    }
                    if matches!(txt.as_str(), ";" | ":") {
                        stmt_pos = 0;
                    } else {
                        stmt_pos += 1;
                    }
                    prev_text = txt;
                }
            }
        }
    }
    s
}

fn toks_to_string_tight(toks: &[Tok]) -> String {
    let mut s = String::new();
    let mut first = true;
    let mut prev_no_space_after = false;
    for t in toks {
        match t {
            Tok::EOF => {}
            Tok::NL => {
                if !s.is_empty() && !s.ends_with('\n') {
                    s.push('\n');
                }
                first = true;
                prev_no_space_after = false;
            }
            _ => {
                let txt = t.text();
                if !txt.is_empty() {
                    let mut no_space_before =
                        matches!(txt.as_str(), "[" | "]" | ":" | "," | ";" | "/" | "-" | ".");
                    if txt == "."
                        && (s.ends_with(".pushsection")
                            || s.ends_with(".section")
                            || s.ends_with(".subsection"))
                    {
                        no_space_before = false;
                    }
                    if !first && !prev_no_space_after && !no_space_before {
                        s.push(' ');
                    }
                    s.push_str(&txt);
                    first = false;
                    prev_no_space_after =
                        matches!(txt.as_str(), "[" | "%" | "." | "/" | "-" | "\\");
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
                let s = rawmap
                    .get(name)
                    .map(|toks| {
                        let mut parts: Vec<Tok> = Vec::with_capacity(toks.len());
                        for tok in toks {
                            match tok {
                                Tok::Str(lit) | Tok::Chr(lit) => {
                                    let esc = lit.replace('\\', "\\\\").replace('"', "\\\"");
                                    parts.push(Tok::Ident(esc));
                                }
                                _ => parts.push(tok.clone()),
                            }
                        }
                        toks_to_string_tight(&parts)
                    })
                    .unwrap_or_default();
                out.push(Tok::Str(format!("\"{}\"", s)));
                i += 2;
                continue;
            }
        }
        out.push(body[i].clone());
        i += 1;
    }
    out
}

// `a ## b` token paste; returns `(Tok, from_paste)` so pasted tokens are not re-substituted as macro params.
fn paste(pp: &Cpp, body: &[Tok], rawmap: &HashMap<String, Vec<Tok>>) -> Vec<(Tok, bool)> {
    let mut out: Vec<(Tok, bool)> = vec![];
    let mut i = 0;
    while i < body.len() {
        if body[i] == Tok::Punct("##".into()) {
            let left = out.pop().map(|(t, _)| t);
            let right_toks = match body.get(i + 1) {
                Some(Tok::Ident(name)) if rawmap.contains_key(name) => {
                    rawmap.get(name).cloned().unwrap_or_default()
                }
                Some(Tok::Ident(name)) if name == "__VA_ARGS__" => {
                    rawmap.get("__VA_ARGS__").cloned().unwrap_or_default()
                }
                Some(other) => vec![other.clone()],
                None => vec![],
            };
            // expand left name if it's a param
            let left_toks = match &left {
                Some(Tok::Ident(name)) if rawmap.contains_key(name) => {
                    rawmap.get(name).cloned().unwrap_or_default()
                }
                Some(Tok::Ident(name)) if name == "__VA_ARGS__" => {
                    rawmap.get("__VA_ARGS__").cloned().unwrap_or_default()
                }
                Some(t) => vec![t.clone()],
                None => vec![],
            };
            // handle `, ## __VA_ARGS__` empty-removal
            let left_is_comma = matches!(left, Some(Tok::Punct(p)) if p == ",");
            if left_is_comma
                && right_toks.is_empty()
                && (matches!(body.get(i + 1), Some(Tok::Ident(n)) if n == "__VA_ARGS__")
                    || right_is_vararg(body, i, rawmap))
            {
                // drop comma
                i += 2;
                continue;
            }
            let ls = toks_to_string(&left_toks);
            let rs = toks_to_string(&right_toks);
            let joined = format!("{}{}", ls, rs);
            let retoks = clean(tokenize(&joined));
            // remove trailing EOF
            for t in retoks {
                if !matches!(t, Tok::EOF) {
                    out.push((t, true));
                }
            }
            i += 2;
            continue;
        }
        out.push((body[i].clone(), false));
        i += 1;
    }
    let _ = pp;
    out
}

fn right_is_vararg(body: &[Tok], i: usize, rawmap: &HashMap<String, Vec<Tok>>) -> bool {
    match body.get(i + 1) {
        Some(Tok::Ident(name)) => {
            name == "__VA_ARGS__" || rawmap.get(name).map(|v| v.is_empty()).unwrap_or(false)
        }
        _ => false,
    }
}

fn process_va_opt(pp: &Cpp, body: &[Tok], va_empty: bool) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    let _ = pp;
    while i < body.len() {
        if matches!(&body[i], Tok::Ident(s) if s == "__VA_OPT__")
            && body.get(i + 1) == Some(&Tok::Punct("(".into()))
        {
            if let Some((inner, end)) = collect_args(body, i + 1) {
                let content = join_commas(&inner);
                if !va_empty {
                    out.extend(content);
                }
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
#[derive(Clone, Copy, Debug)]
struct PpVal {
    v: u64,
    u: bool,
}

fn eval_if(pp: &mut Cpp, toks: &[Tok], this_file: Option<&Path>) -> bool {
    eval_pp_expr(pp, toks, this_file)
        .map(|val| val.v != 0)
        .unwrap_or(false)
}

fn eval_pp_expr(pp: &mut Cpp, toks: &[Tok], this_file: Option<&Path>) -> Result<PpVal, String> {
    let cleaned = clean(toks.to_vec());
    let t1 = expand_defined_toks(pp, &cleaned);
    let t2 = expand_has_toks(pp, &t1, this_file);
    let t3 = expand(pp, &t2, &[]);
    let t4 = expand_defined_toks(pp, &t3);
    let t5 = expand_has_toks(pp, &t4, this_file);
    eval_pp_tokens(&t5, pp.std_mode.allows(5))
}

fn expand_defined_toks(pp: &Cpp, toks: &[Tok]) -> Vec<Tok> {
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        if toks[i].is_ident("defined") {
            let is_lp = matches!(toks.get(i + 1), Some(Tok::Punct(p)) if p == "(")
                || matches!(toks.get(i + 1), Some(Tok::FuncParen));
            if is_lp {
                if let Some(Tok::Ident(name)) = toks.get(i + 2) {
                    if matches!(toks.get(i + 3), Some(Tok::Punct(p)) if p == ")") {
                        out.push(Tok::Num(
                            if pp.macros.contains_key(name) {
                                "1"
                            } else {
                                "0"
                            }
                            .into(),
                        ));
                        i += 4;
                        continue;
                    }
                }
            } else if let Some(Tok::Ident(name)) = toks.get(i + 1) {
                out.push(Tok::Num(
                    if pp.macros.contains_key(name) {
                        "1"
                    } else {
                        "0"
                    }
                    .into(),
                ));
                i += 2;
                continue;
            }
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

fn collect_paren_toks(toks: &[Tok], open: usize) -> Option<(Vec<Tok>, usize)> {
    let is_lp = matches!(toks.get(open), Some(Tok::Punct(p)) if p == "(")
        || matches!(toks.get(open), Some(Tok::FuncParen));
    if !is_lp {
        return None;
    }
    let mut depth = 0usize;
    let mut inner = Vec::new();
    let mut i = open;
    while i < toks.len() {
        match &toks[i] {
            Tok::EOF => return None,
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                if depth > 1 {
                    inner.push(toks[i].clone());
                }
            }
            Tok::FuncParen => {
                depth += 1;
                if depth > 1 {
                    inner.push(Tok::Punct("(".into()));
                }
            }
            Tok::Punct(p) if p == ")" => {
                depth -= 1;
                if depth == 0 {
                    return Some((inner, i + 1));
                }
                inner.push(toks[i].clone());
            }
            other => inner.push(other.clone()),
        }
        i += 1;
    }
    None
}

fn expand_has_toks(pp: &mut Cpp, toks: &[Tok], this_file: Option<&Path>) -> Vec<Tok> {
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        if let Tok::Ident(op) = &toks[i] {
            let is_has = matches!(
                op.as_str(),
                "__has_c_attribute"
                    | "__has_attribute"
                    | "__has_builtin"
                    | "__has_extension"
                    | "__has_include"
                    | "__has_embed"
                    | "__has_feature"
                    | "__has_warning"
            );
            if is_has {
                if let Some((inner, next_i)) = collect_paren_toks(toks, i + 1) {
                    let val: String = match op.as_str() {
                        "__has_c_attribute" | "__has_attribute" => {
                            let s = toks_to_string(&inner);
                            attr_value(&s).to_string()
                        }
                        "__has_builtin" => {
                            let s = toks_to_string(&inner);
                            if is_known_builtin(s.trim()) {
                                "1".into()
                            } else {
                                "0".into()
                            }
                        }
                        "__has_extension" => {
                            if pp.std_mode.is_gnu() {
                                "1".into()
                            } else {
                                "0".into()
                            }
                        }
                        "__has_include" | "__has_embed" => {
                            let is_lit = matches!(inner.first(), Some(Tok::Str(_)))
                                || matches!(inner.first(), Some(Tok::Punct(p)) if p == "<");
                            let probed = if is_lit {
                                inner
                            } else {
                                expand(pp, &clean(inner), &[])
                            };
                            let s = toks_to_string(&probed);
                            if file_probe(pp, &s, this_file) {
                                "1".into()
                            } else {
                                "0".into()
                            }
                        }
                        "__has_feature" => {
                            let s = toks_to_string(&inner);
                            match s.trim() {
                                "c_alignas"
                                | "c_alignof"
                                | "c_atomic"
                                | "c_generic_selections"
                                | "c_static_assert"
                                | "c_thread_local"
                                | "c_auto"
                                | "c_constexpr"
                                | "c_typeof"
                                | "c_attributes" => "1".into(),
                                _ => "0".into(),
                            }
                        }
                        "__has_warning" => "1".into(),
                        _ => "0".into(),
                    };
                    out.push(Tok::Num(val));
                    i = next_i;
                    continue;
                }
            }
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

/// Existence test for `__has_include(...)` / `__has_embed(...)`: the
/// argument arrives token-joined with spaces (`< stdio . h >`), so all
/// whitespace is stripped before the candidate search.
fn file_probe(pp: &Cpp, inner: &str, this_file: Option<&Path>) -> bool {
    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let quoted = compact.starts_with('"');
    let header = compact.trim_matches(|c| c == '<' || c == '>' || c == '"');
    pp.include_candidates(header, this_file, quoted)
        .iter()
        .any(|(p, _)| p.is_file())
}

/// `__has_c_attribute` value: standard C23 attributes report the
/// C23 date (202311) in GCC at every -std level; other known
/// attributes report 1; unknown names report 0.
pub(crate) fn attr_value(inner: &str) -> i64 {
    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let last = compact.rsplit("::").next().unwrap_or(&compact);
    let name = last
        .split('(')
        .next()
        .unwrap_or(last)
        .trim_matches('"')
        .trim_matches('_');
    const STD23: &[&str] = &[
        "noreturn",
        "deprecated",
        "fallthrough",
        "maybe_unused",
        "unsequenced",
        "reproducible",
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
    let name = last
        .split('(')
        .next()
        .unwrap_or(last)
        .trim_matches('"')
        .trim_matches('_');
    const KNOWN: &[&str] = &[
        // Standard C23 attributes.
        "noreturn",
        "fallthrough",
        "unused",
        "deprecated",
        "maybe_unused",
        "unsequenced",
        "reproducible",
        "experimental",
        "fatal",
        // Common GNU attributes accepted by the parser.
        "aligned",
        "packed",
        "always_inline",
        "format",
        "visibility",
        "nonnull",
        "wur",
        "warn_unused_result",
        "pure",
        "const",
        "malloc",
        "used",
        "noinline",
        "hot",
        "cold",
        "weak",
        "alias",
        "constructor",
        "destructor",
        "section",
        "transparent_union",
    ];
    KNOWN.contains(&name)
}

pub(crate) fn is_known_builtin(name: &str) -> bool {
    const KNOWN: &[&str] = &[
        "__builtin_expect",
        "__builtin_expect_with_probability",
        "__builtin_assume_aligned",
        "__builtin_constant_p",
        "__builtin_unreachable",
        "__builtin_trap",
        "__builtin_debugtrap",
        "__builtin_types_compatible_p",
        "__builtin_offsetof",
        "__builtin_inf",
        "__builtin_inff",
        "__builtin_infl",
        "__builtin_huge_val",
        "__builtin_huge_valf",
        "__builtin_huge_vall",
        "__builtin_nan",
        "__builtin_nanf",
        "__builtin_nanl",
        "__builtin_nans",
        "__builtin_nansf",
        "__builtin_nansl",
        "__builtin_va_start",
        "__builtin_c23_va_start",
        "__builtin_va_arg",
        "__builtin_va_end",
        "__builtin_va_copy",
        "__builtin_va_list",
        "__builtin_choose_expr",
        "__builtin_tgmath",
        "__builtin_bswap16",
        "__builtin_bswap32",
        "__builtin_bswap64",
        "__builtin_clz",
        "__builtin_clzl",
        "__builtin_clzll",
        "__builtin_ctz",
        "__builtin_ctzl",
        "__builtin_ctzll",
        "__builtin_popcount",
        "__builtin_popcountl",
        "__builtin_popcountll",
        "__builtin_ffs",
        "__builtin_ffsl",
        "__builtin_ffsll",
        "__builtin_parity",
        "__builtin_parityl",
        "__builtin_parityll",
        "__builtin_clrsb",
        "__builtin_clrsbl",
        "__builtin_clrsbll",
        "__builtin_object_size",
        "__builtin___memcpy_chk",
        "__builtin___memmove_chk",
        "__builtin___memset_chk",
        "__builtin___strcpy_chk",
        "__builtin___strncpy_chk",
        "__builtin___strcat_chk",
        "__builtin___strncat_chk",
        "__builtin_memcpy",
        "__builtin_memmove",
        "__builtin_memset",
        "__builtin_memcmp",
        "__builtin_strlen",
        "__builtin_strcmp",
        "__builtin_strcpy",
        "__builtin_strncpy",
        "__builtin_strcat",
        "__builtin_strncat",
        "__builtin_strchr",
        "__builtin_strrchr",
        "__builtin_strstr",
        "__builtin_abort",
        "__builtin_exit",
        "__builtin_malloc",
        "__builtin_calloc",
        "__builtin_realloc",
        "__builtin_free",
        "__builtin_alloca",
        "__builtin_return_address",
        "__builtin_frame_address",
        "__builtin_prefetch",
        "__builtin_assume",
        "__builtin_shufflevector",
        "__builtin_convertvector",
        "__builtin_add_overflow",
        "__builtin_sub_overflow",
        "__builtin_mul_overflow",
        "__builtin_uadd_overflow",
        "__builtin_usub_overflow",
        "__builtin_umul_overflow",
        "__atomic_load",
        "__atomic_load_n",
        "__atomic_store",
        "__atomic_store_n",
        "__atomic_exchange",
        "__atomic_exchange_n",
        "__atomic_fetch_add",
        "__atomic_fetch_add_n",
        "__atomic_fetch_sub",
        "__atomic_fetch_sub_n",
        "__atomic_fetch_and",
        "__atomic_fetch_and_n",
        "__atomic_fetch_or",
        "__atomic_fetch_or_n",
        "__atomic_fetch_xor",
        "__atomic_fetch_xor_n",
        "__atomic_compare_exchange",
        "__atomic_compare_exchange_n",
        "__atomic_test_and_set",
        "__atomic_clear",
        "__atomic_is_lock_free",
        "__atomic_always_lock_free",
    ];
    KNOWN.contains(&name)
}

fn eval_pp_tokens(raw_ts: &[Tok], allow_c23_bool: bool) -> Result<PpVal, String> {
    let mut ts: Vec<Tok> = Vec::with_capacity(raw_ts.len());
    for t in raw_ts {
        match t {
            Tok::EOF | Tok::NL => {}
            Tok::Chr(raw) => ts.push(Tok::Num(char_value_u64(raw).to_string())),
            Tok::Ident(s) if allow_c23_bool && s == "true" => ts.push(Tok::Num("1".into())),
            Tok::Ident(_) => ts.push(Tok::Num("0".into())),
            Tok::FuncParen => ts.push(Tok::Punct("(".into())),
            other => ts.push(other.clone()),
        }
    }
    if ts.is_empty() {
        return Ok(PpVal { v: 0, u: false });
    }
    let mut pos = 0;
    let v = pp_cond(&ts, &mut pos, true)?;
    if pos != ts.len() {
        return Err("trailing tokens in #if expression".into());
    }
    Ok(v)
}

fn char_value_u64(raw: &str) -> u64 {
    let inner = raw
        .trim_start_matches("u8")
        .trim_start_matches('L')
        .trim_start_matches('u')
        .trim_start_matches('U')
        .trim_matches('\'');
    let b = inner.as_bytes();
    if b.is_empty() {
        return 0;
    }
    if b[0] == b'\\' && b.len() >= 2 {
        return match b[1] {
            b'n' => 10,
            b't' => 9,
            b'r' => 13,
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'v' => 11,
            b'\\' => 92,
            b'\'' => 39,
            b'"' => 34,
            b'?' => 63,
            b'x' => {
                let mut v = 0u64;
                for &x in &b[2..] {
                    if let Some(d) = (x as char).to_digit(16) {
                        v = (v << 4) | d as u64;
                    } else {
                        break;
                    }
                }
                v
            }
            b'u' | b'U' => {
                let mut idx = 0;
                match decode_ucn(b, &mut idx) {
                    Some(ch) => {
                        let mut buf = [0u8; 4];
                        ch.encode_utf8(&mut buf)
                            .as_bytes()
                            .iter()
                            .fold(0u64, |a, &x| (a << 8) | x as u64)
                    }
                    None => 0,
                }
            }
            d if (b'0'..=b'7').contains(&d) => {
                let mut v = 0u64;
                for &x in b[1..].iter().take(3) {
                    if (b'0'..=b'7').contains(&x) {
                        v = (v << 3) | (x - b'0') as u64;
                    } else {
                        break;
                    }
                }
                v
            }
            _ => b[1] as u64,
        };
    }
    if b.len() == 1 {
        return (b[0] as i8) as i64 as u64;
    }
    b.iter().take(4).fold(0u64, |a, &x| (a << 8) | x as u64)
}

fn parse_pp_num(t: &str) -> PpVal {
    let clean_s: String = t.chars().filter(|&c| c != '\'').collect();
    let has_u = clean_s
        .bytes()
        .rev()
        .take_while(|c| matches!(c, b'u' | b'U' | b'l' | b'L'))
        .any(|c| matches!(c, b'u' | b'U'));
    let s = clean_s.trim_end_matches(['u', 'U', 'l', 'L']);
    let (v, _radix) = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (u64::from_str_radix(hex, 16).unwrap_or(0), 16u32)
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        (u64::from_str_radix(bin, 2).unwrap_or(0), 2u32)
    } else if s.starts_with('0')
        && s.len() > 1
        && s[1..].bytes().all(|c| (b'0'..=b'7').contains(&c))
    {
        (u64::from_str_radix(&s[1..], 8).unwrap_or(0), 8u32)
    } else {
        (s.parse::<u64>().unwrap_or(0), 10u32)
    };
    let u = has_u || v > i64::MAX as u64;
    PpVal { v, u }
}

// recursive descent on token stream for C preprocessor constant expressions (intmax_t / uintmax_t)
fn peek_p(ts: &[Tok], pos: usize, p: &str) -> bool {
    ts.get(pos) == Some(&Tok::Punct(p.into()))
}

fn pp_cond(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let c = pp_or(ts, pos, eval)?;
    if peek_p(ts, *pos, "?") {
        *pos += 1;
        let a = pp_cond(ts, pos, eval && c.v != 0)?;
        if peek_p(ts, *pos, ":") {
            *pos += 1;
        } else {
            return Err("expected ':' in #if".into());
        }
        let b = pp_cond(ts, pos, eval && c.v == 0)?;
        let cu = a.u || b.u;
        return Ok(PpVal {
            v: if c.v != 0 { a.v } else { b.v },
            u: cu,
        });
    }
    Ok(c)
}

fn pp_or(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_and(ts, pos, eval)?;
    while peek_p(ts, *pos, "||") {
        *pos += 1;
        let r = pp_and(ts, pos, eval && cur.v == 0)?;
        cur = PpVal {
            v: ((cur.v != 0) || (r.v != 0)) as u64,
            u: false,
        };
    }
    Ok(cur)
}

fn pp_and(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_bor(ts, pos, eval)?;
    while peek_p(ts, *pos, "&&") {
        *pos += 1;
        let r = pp_bor(ts, pos, eval && cur.v != 0)?;
        cur = PpVal {
            v: ((cur.v != 0) && (r.v != 0)) as u64,
            u: false,
        };
    }
    Ok(cur)
}

fn pp_bor(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_bxor(ts, pos, eval)?;
    while peek_p(ts, *pos, "|") {
        *pos += 1;
        let r = pp_bxor(ts, pos, eval)?;
        cur = PpVal {
            v: cur.v | r.v,
            u: cur.u || r.u,
        };
    }
    Ok(cur)
}

fn pp_bxor(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_band(ts, pos, eval)?;
    while peek_p(ts, *pos, "^") {
        *pos += 1;
        let r = pp_band(ts, pos, eval)?;
        cur = PpVal {
            v: cur.v ^ r.v,
            u: cur.u || r.u,
        };
    }
    Ok(cur)
}

fn pp_band(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_eq(ts, pos, eval)?;
    while peek_p(ts, *pos, "&") {
        *pos += 1;
        let r = pp_eq(ts, pos, eval)?;
        cur = PpVal {
            v: cur.v & r.v,
            u: cur.u || r.u,
        };
    }
    Ok(cur)
}

fn pp_eq(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_rel(ts, pos, eval)?;
    loop {
        if peek_p(ts, *pos, "==") {
            *pos += 1;
            let r = pp_rel(ts, pos, eval)?;
            cur = PpVal {
                v: (cur.v == r.v) as u64,
                u: false,
            };
        } else if peek_p(ts, *pos, "!=") {
            *pos += 1;
            let r = pp_rel(ts, pos, eval)?;
            cur = PpVal {
                v: (cur.v != r.v) as u64,
                u: false,
            };
        } else {
            break;
        }
    }
    Ok(cur)
}

fn pp_rel(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_shift(ts, pos, eval)?;
    loop {
        let op = if peek_p(ts, *pos, "<") {
            0
        } else if peek_p(ts, *pos, "<=") {
            1
        } else if peek_p(ts, *pos, ">") {
            2
        } else if peek_p(ts, *pos, ">=") {
            3
        } else {
            break;
        };
        *pos += 1;
        let r = pp_shift(ts, pos, eval)?;
        let cu = cur.u || r.u;
        let b = if cu {
            match op {
                0 => cur.v < r.v,
                1 => cur.v <= r.v,
                2 => cur.v > r.v,
                _ => cur.v >= r.v,
            }
        } else {
            let (a, b) = (cur.v as i64, r.v as i64);
            match op {
                0 => a < b,
                1 => a <= b,
                2 => a > b,
                _ => a >= b,
            }
        };
        cur = PpVal {
            v: b as u64,
            u: false,
        };
    }
    Ok(cur)
}

fn pp_shift(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_add(ts, pos, eval)?;
    loop {
        let is_shl = if peek_p(ts, *pos, "<<") {
            true
        } else if peek_p(ts, *pos, ">>") {
            false
        } else {
            break;
        };
        *pos += 1;
        let r = pp_add(ts, pos, eval)?;
        let neg_shift = !r.u && (r.v as i64) < 0;
        let v = if neg_shift || r.v >= 64 {
            if !is_shl && !cur.u && (cur.v as i64) < 0 && !neg_shift {
                u64::MAX
            } else {
                0
            }
        } else if is_shl {
            cur.v << r.v
        } else if cur.u {
            cur.v >> r.v
        } else {
            ((cur.v as i64) >> r.v) as u64
        };
        cur = PpVal { v, u: cur.u };
    }
    Ok(cur)
}

fn pp_add(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_mul(ts, pos, eval)?;
    loop {
        if peek_p(ts, *pos, "+") {
            *pos += 1;
            let r = pp_mul(ts, pos, eval)?;
            cur = PpVal {
                v: cur.v.wrapping_add(r.v),
                u: cur.u || r.u,
            };
        } else if peek_p(ts, *pos, "-") {
            *pos += 1;
            let r = pp_mul(ts, pos, eval)?;
            cur = PpVal {
                v: cur.v.wrapping_sub(r.v),
                u: cur.u || r.u,
            };
        } else {
            break;
        }
    }
    Ok(cur)
}

fn pp_mul(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    let mut cur = pp_unary(ts, pos, eval)?;
    loop {
        if peek_p(ts, *pos, "*") {
            *pos += 1;
            let r = pp_unary(ts, pos, eval)?;
            cur = PpVal {
                v: cur.v.wrapping_mul(r.v),
                u: cur.u || r.u,
            };
        } else if peek_p(ts, *pos, "/") || peek_p(ts, *pos, "%") {
            let is_div = peek_p(ts, *pos, "/");
            *pos += 1;
            let r = pp_unary(ts, pos, eval)?;
            let cu = cur.u || r.u;
            if !eval {
                cur = PpVal { v: 0, u: cu };
                continue;
            }
            if r.v == 0 {
                return Err("division by zero in #if".into());
            }
            let v = if cu {
                if is_div {
                    cur.v / r.v
                } else {
                    cur.v % r.v
                }
            } else {
                let (a, b) = (cur.v as i64, r.v as i64);
                if a == i64::MIN && b == -1 {
                    if is_div {
                        i64::MIN as u64
                    } else {
                        0
                    }
                } else if is_div {
                    (a / b) as u64
                } else {
                    (a % b) as u64
                }
            };
            cur = PpVal { v, u: cu };
        } else {
            break;
        }
    }
    Ok(cur)
}

fn pp_unary(ts: &[Tok], pos: &mut usize, eval: bool) -> Result<PpVal, String> {
    if peek_p(ts, *pos, "!") {
        *pos += 1;
        let x = pp_unary(ts, pos, eval)?;
        return Ok(PpVal {
            v: (x.v == 0) as u64,
            u: false,
        });
    }
    if peek_p(ts, *pos, "~") {
        *pos += 1;
        let x = pp_unary(ts, pos, eval)?;
        return Ok(PpVal { v: !x.v, u: x.u });
    }
    if peek_p(ts, *pos, "-") {
        *pos += 1;
        let x = pp_unary(ts, pos, eval)?;
        return Ok(PpVal {
            v: x.v.wrapping_neg(),
            u: x.u,
        });
    }
    if peek_p(ts, *pos, "+") {
        *pos += 1;
        return pp_unary(ts, pos, eval);
    }
    if peek_p(ts, *pos, "(") {
        *pos += 1;
        let v = pp_cond(ts, pos, eval)?;
        if peek_p(ts, *pos, ")") {
            *pos += 1;
        } else {
            return Err("expected ')' in #if".into());
        }
        return Ok(v);
    }
    match ts.get(*pos) {
        Some(Tok::Num(s)) => {
            *pos += 1;
            Ok(parse_pp_num(s))
        }
        _ => Err("expected constant expression in #if".into()),
    }
}

struct Cond {
    parent_active: bool,
    taken: bool,
    active: bool,
    seen_else: bool,
}

// Target width/architecture are passed explicitly to `Cpp::with_target`
// (no process-global state).

fn date_time_strings() -> (String, String) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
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
    if m <= 2 {
        y += 1;
    }
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    (
        format!("{} {:2} {}", MON[(m - 1) as usize], d, y),
        format!("{:02}:{:02}:{:02}", sod / 3600, (sod / 60) % 60, sod % 60),
    )
}

impl Cpp {
    pub fn new(include_dirs: Vec<PathBuf>) -> Cpp {
        Self::with_target(include_dirs, crate::backend::Target::X86_64)
    }

    pub fn with_target(include_dirs: Vec<PathBuf>, target: crate::backend::Target) -> Cpp {
        Self::with_target_and_std(include_dirs, target, StdMode::default_permissive())
    }

    pub fn with_target_and_std(
        include_dirs: Vec<PathBuf>,
        target: crate::backend::Target,
        std_mode: StdMode,
    ) -> Cpp {
        let (arch, long_size) = match target {
            crate::backend::Target::Arm => (2usize, 4usize),
            crate::backend::Target::Aarch64 => (1usize, 8usize),
            crate::backend::Target::X86_64 => (0usize, 8usize),
            crate::backend::Target::X86 => (3usize, 4usize),
            crate::backend::Target::RiscV64 => (4usize, 8usize),
            crate::backend::Target::LoongArch64 => (5usize, 8usize),
            crate::backend::Target::Ppc64 => (6usize, 8usize),
        };
        let mut macros = HashMap::new();
        let mut put = |name: &str, body: &str| {
            macros.insert(
                name.into(),
                Macro {
                    func: false,
                    params: vec![],
                    varargs: false,
                    vararg_name: None,
                    body: clean(tokenize(body))
                        .into_iter()
                        .filter(|t| !matches!(t, Tok::EOF))
                        .collect(),
                },
            );
        };
        put("__STDC__", "1");
        if let Some(v) = std_mode.version_macro() {
            put("__STDC_VERSION__", v);
        }
        put("__STDC_HOSTED__", "1");
        put("__STDC_UTF_16__", "1");
        put("__STDC_UTF_32__", "1");
        if target.char_is_unsigned() {
            put("__CHAR_UNSIGNED__", "1");
        }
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
        put(
            "__FLT_NORM_MAX__",
            "3.40282346638528859811704183484516925e+38F",
        );
        put("__FLT_MIN__", "1.17549435082228750796873653722224568e-38F");
        put(
            "__FLT_EPSILON__",
            "1.19209289550781250000000000000000000e-7F",
        );
        put(
            "__FLT_DENORM_MIN__",
            "1.40129846432481707092372958328991613e-45F",
        );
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
        put(
            "__DBL_MAX__",
            "((double)1.79769313486231570814527423731704357e+308L)",
        );
        put(
            "__DBL_NORM_MAX__",
            "((double)1.79769313486231570814527423731704357e+308L)",
        );
        put(
            "__DBL_MIN__",
            "((double)2.22507385850720138309023271733240406e-308L)",
        );
        put(
            "__DBL_EPSILON__",
            "((double)2.22044604925031308084726333618164062e-16L)",
        );
        put(
            "__DBL_DENORM_MIN__",
            "((double)4.94065645841246544176568792868221372e-324L)",
        );
        put("__DBL_HAS_DENORM__", "1");
        put("__DBL_HAS_INFINITY__", "1");
        put("__DBL_HAS_QUIET_NAN__", "1");
        put("__DBL_IS_IEC_60559__", "2");
        if target == crate::backend::Target::X86_64 {
            put("__LDBL_MANT_DIG__", "64");
            put("__LDBL_DIG__", "18");
            put("__LDBL_MIN_EXP__", "(-16381)");
            put("__LDBL_MIN_10_EXP__", "(-4931)");
            put("__LDBL_MAX_EXP__", "16384");
            put("__LDBL_MAX_10_EXP__", "4932");
            put("__LDBL_DECIMAL_DIG__", "21");
            put("__DECIMAL_DIG__", "21");
            put(
                "__LDBL_MAX__",
                "1.18973149535723176502126385303097021e+4932L",
            );
            put(
                "__LDBL_NORM_MAX__",
                "1.18973149535723176502126385303097021e+4932L",
            );
            put(
                "__LDBL_MIN__",
                "3.36210314311209350626267781732175260e-4932L",
            );
            put(
                "__LDBL_EPSILON__",
                "1.08420217248550443400745280086994171e-19L",
            );
            put(
                "__LDBL_DENORM_MIN__",
                "3.64519953188247460252840593361941982e-4951L",
            );
            put("__LDBL_IS_IEC_60559__", "1");
        } else {
            put("__LDBL_MANT_DIG__", "53");
            put("__LDBL_DIG__", "15");
            put("__LDBL_MIN_EXP__", "(-1021)");
            put("__LDBL_MIN_10_EXP__", "(-307)");
            put("__LDBL_MAX_EXP__", "1024");
            put("__LDBL_MAX_10_EXP__", "308");
            put("__LDBL_DECIMAL_DIG__", "17");
            put("__DECIMAL_DIG__", "17");
            put(
                "__LDBL_MAX__",
                "1.79769313486231570814527423731704357e+308L",
            );
            put(
                "__LDBL_NORM_MAX__",
                "1.79769313486231570814527423731704357e+308L",
            );
            put(
                "__LDBL_MIN__",
                "2.22507385850720138309023271733240406e-308L",
            );
            put(
                "__LDBL_EPSILON__",
                "2.22044604925031308084726333618164062e-16L",
            );
            put(
                "__LDBL_DENORM_MIN__",
                "4.94065645841246544176568792868221372e-324L",
            );
            put("__LDBL_IS_IEC_60559__", "2");
        }
        put("__LDBL_HAS_DENORM__", "1");
        put("__LDBL_HAS_INFINITY__", "1");
        put("__LDBL_HAS_QUIET_NAN__", "1");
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
            put(
                "__SIZEOF_LONG_DOUBLE__",
                if target == crate::backend::Target::X86 {
                    "12"
                } else {
                    "8"
                },
            );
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
        put("__USER_LABEL_PREFIX__", "");
        put("__REGISTER_PREFIX__", "");
        put("__WCHAR_TYPE__", "int");
        put("__VERSION__", "\"12.2.0 (crusty)\"");
        put("__GNUC_PATCHLEVEL__", "0");
        put("__BIGGEST_ALIGNMENT__", "16");
        put("__STDC_IEC_559__", "1");
        if !std_mode.is_gnu() {
            put("__STRICT_ANSI__", "1");
        }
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
        put("__GNUC_STDC_INLINE__", "1");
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
            1 => {
                put("__aarch64__", "1");
                put("__ARM_64BIT_STATE", "1");
                put("__ARM_ARCH", "8");
            }
            2 => {
                put("__arm__", "1");
                put("__ARM_ARCH", "7");
                put("__ARM_EABI__", "1");
                put("__ILP32__", "1");
                put("__ARM_PCS_VFP", "1");
                put("__ARM_PCS", "1");
            }
            3 => {
                put("__i386__", "1");
                put("__i386", "1");
                put("__ILP32__", "1");
            }
            4 => {
                put("__riscv", "1");
                put("__riscv_xlen", "64");
                put("__LP64__", "1");
                put("__riscv_float_abi_double", "1");
                put("__riscv_flen", "64");
            }
            5 => {
                put("__loongarch__", "1");
                put("__loongarch64", "1");
                put("__loongarch_lp64", "1");
                put("__loongarch_grlen", "64");
                put("__loongarch_frlen", "64");
                put("__loongarch_hard_float", "1");
                put("__loongarch_double_float", "1");
            }
            6 => {
                put("__powerpc__", "1");
                put("__powerpc64__", "1");
                put("__ppc__", "1");
                put("__ppc64__", "1");
                put("__PPC__", "1");
                put("__PPC64__", "1");
                put("__LP64__", "1");
                put("__LITTLE_ENDIAN__", "1");
                put("_CALL_ELF", "2");
                put("_ARCH_PPC64", "1");
            }
            _ => {
                put("__x86_64__", "1");
                put("__x86_64", "1");
                put("__amd64__", "1");
                put("__amd64", "1");
            }
        }
        match arch {
            1 => {
                put("__ARM_NEON", "1");
                put("__ARM_NEON__", "1");
                put("__ARM_FEATURE_FMA", "1");
                put("__ARM_FEATURE_SIMD32", "1");
                put("__ARM_FP", "14");
            }
            2 => {
                put("__ARM_NEON", "1");
                put("__ARM_NEON__", "1");
                put("__ARM_FEATURE_FMA", "1");
                put("__ARM_FP", "14");
            }
            3 => {}
            4 => {
                put("__riscv_vector", "1");
                put("__riscv_v", "1");
                put("__riscv_v_min_vlen", "128");
                put("__riscv_v_elen", "64");
            }
            5 => {}
            _ => {
                put("__SSE__", "1");
                put("__SSE2__", "1");
                put("__SSE2_MATH__", "1");
                put("__SSE_MATH__", "1");
                put("__SSE3__", "1");
                put("__SSSE3__", "1");
                put("__SSE4_1__", "1");
                put("__SSE4_2__", "1");
                put("__AVX__", "1");
                put("__AVX2__", "1");
                put("__FMA__", "1");
                put("__AVX512F__", "1");
                put("__AVX512BW__", "1");
                put("__AVX512DQ__", "1");
                put("__AES__", "1");
                put("__SHA__", "1");
                put("__BMI__", "1");
                put("__BMI2__", "1");
            }
        }
        drop(put);
        Cpp {
            macros,
            include_dirs,
            target,
            std_mode,
            once_files: std::collections::HashSet::new(),
            guard_cache: HashMap::new(),
            forced_includes: Vec::new(),
            no_stdinc: false,
            no_builtininc: false,
            sysroot: None,
            cxx_mode: false,
            base_file: None,
            deps: Vec::new(),
            deps_set: std::collections::HashSet::new(),
            depth: 0,
            counter: 0,
            continue_on_error: false,
            had_error: false,
        }
    }

    pub fn set_continue_on_error(&mut self, v: bool) {
        self.continue_on_error = v;
    }

    pub fn set_no_stdinc(&mut self, v: bool) {
        self.no_stdinc = v;
    }
    pub fn set_no_builtininc(&mut self, v: bool) {
        self.no_builtininc = v;
    }
    pub fn set_sysroot(&mut self, sr: Option<PathBuf>) {
        self.sysroot = sr;
    }
    pub fn set_cxx_mode(&mut self, v: bool) {
        self.cxx_mode = v;
    }

    pub fn undef_all(&mut self) {
        self.macros.retain(|k, _| {
            matches!(
                k.as_str(),
                "__STDC__"
                    | "__STDC_VERSION__"
                    | "__STDC_HOSTED__"
                    | "__DATE__"
                    | "__TIME__"
                    | "__FILE__"
                    | "__LINE__"
            )
        });
    }

    pub fn dump_macros(&self) -> String {
        let mut keys: Vec<&String> = self.macros.keys().collect();
        keys.sort();
        let mut out = String::new();
        for k in keys {
            let m = &self.macros[k];
            out.push_str("#define ");
            out.push_str(k);
            if m.func {
                out.push('(');
                for (idx, p) in m.params.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    out.push_str(p);
                }
                if m.varargs {
                    if !m.params.is_empty() {
                        out.push(',');
                    }
                    out.push_str("...");
                }
                out.push(')');
            }
            if !m.body.is_empty() {
                out.push(' ');
                out.push_str(&toks_to_string(&m.body));
            }
            out.push('\n');
        }
        out
    }

    /// Define an object-like macro (used for command-line `-D`).
    /// Headers encountered so far, with a flag marking system headers.
    pub fn deps(&self) -> &[(PathBuf, bool)] {
        &self.deps
    }

    pub fn define(&mut self, name: &str, body: &str) {
        self.macros.insert(
            name.into(),
            Macro {
                func: false,
                params: vec![],
                varargs: false,
                vararg_name: None,
                body: clean(tokenize(body))
                    .into_iter()
                    .filter(|t| !matches!(t, Tok::EOF))
                    .collect(),
            },
        );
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
        crate::codegen::catch_panics(|| self.run_inner(src, this_file))?
    }

    fn run_inner(&mut self, src: &str, this_file: Option<&Path>) -> Result<String, String> {
        if self.base_file.is_none() {
            self.base_file = Some(
                this_file
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "<stdin>".to_string()),
            );
        }
        if !self.forced_includes.is_empty() {
            // Take the list so recursive runs (via #include processing)
            // do not re-apply the forced includes.
            let incs = std::mem::take(&mut self.forced_includes);
            let mut combined = String::new();
            for f in &incs {
                let name = f
                    .to_string_lossy()
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                combined.push_str(&format!("#include \"{}\"\n", name));
            }
            combined.push_str(src);
            return self.run_inner(&combined, this_file);
        }
        let toks = tokenize(src);
        let out = self.process(toks, this_file)?;
        let is_lds = self.macros.contains_key("LINKER_SCRIPT");
        let asm_eq = self.macros.contains_key("__ASSEMBLER__") && !is_lds;
        Ok(toks_to_string_opts(&out, asm_eq, is_lds))
    }

    fn process(&mut self, toks: Vec<Tok>, this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        // split into lines (NL separated); directives start with '#'
        let mut lines: Vec<Vec<Tok>> = vec![vec![]];
        for t in toks {
            if t == Tok::NL {
                lines.push(vec![]);
            } else if let Some(last) = lines.last_mut() {
                last.push(t);
            }
        }
        let mut conds: Vec<Cond> = vec![];
        let mut out: Vec<Tok> = vec![];
        let mut pending: Vec<Tok> = vec![];
        let mut pending_nls: usize = 0;
        let mut logical_offset: isize = 0;
        let mut cur_file = this_file
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut last_line: usize = 1;
        let mut last_file = cur_file.clone();
        let active = |conds: &Vec<Cond>| conds.iter().all(|c| c.active);

        let mut i = 0;
        while i < lines.len() {
            let cur_line = (i as isize + 1 + logical_offset).max(1) as usize;
            let line = &lines[i];
            let is_directive = line.first() == Some(&Tok::Punct("#".into()))
                || line.first() == Some(&Tok::Punct("%:".into()));
            if is_directive {
                if !pending.is_empty() && paren_balance(&pending) == 0 {
                    let p = clean(std::mem::take(&mut pending));
                    let mut ex = expand(self, &p, &[]);
                    let bf = self.base_file.as_deref().unwrap_or(&last_file);
                    substitute_builtin(&mut ex, last_line, &last_file, bf);
                    out.extend(ex);
                    for _ in 0..pending_nls {
                        out.push(Tok::NL);
                    }
                    pending_nls = 0;
                }
                let rest = &line[1..];
                let dir = match rest.first() {
                    Some(Tok::Ident(d)) => d.clone(),
                    _ => String::new(),
                };
                let arg = rest.get(1..).unwrap_or(&[]);
                let act = active(&conds);
                match dir.as_str() {
                    "ifdef" => {
                        let name = ident_of(arg);
                        let cond =
                            act && name.map(|n| self.macros.contains_key(&n)).unwrap_or(false);
                        conds.push(Cond {
                            parent_active: act,
                            taken: cond,
                            active: cond,
                            seen_else: false,
                        });
                    }
                    "ifndef" => {
                        let name = ident_of(arg);
                        let cond =
                            act && !name.map(|n| self.macros.contains_key(&n)).unwrap_or(true);
                        conds.push(Cond {
                            parent_active: act,
                            taken: cond,
                            active: cond,
                            seen_else: false,
                        });
                    }
                    "if" => {
                        let cond = act && eval_if(self, arg, this_file);
                        conds.push(Cond {
                            parent_active: act,
                            taken: cond,
                            active: cond,
                            seen_else: false,
                        });
                    }
                    "elif" => {
                        let c = conds
                            .last_mut()
                            .ok_or_else(|| "#elif without #if".to_string())?;
                        if c.seen_else {
                            return Err("#elif after #else".into());
                        }
                        let cond = c.parent_active && !c.taken && eval_if(self, arg, this_file);
                        c.active = cond;
                        c.taken = c.taken || cond;
                    }
                    "elifdef" => {
                        let c = conds
                            .last_mut()
                            .ok_or_else(|| "#elifdef without #if".to_string())?;
                        if c.seen_else {
                            return Err("#elifdef after #else".into());
                        }
                        let cond = c.parent_active
                            && !c.taken
                            && ident_of(arg)
                                .map(|n| self.macros.contains_key(&n))
                                .unwrap_or(false);
                        c.active = cond;
                        c.taken = c.taken || cond;
                    }
                    "elifndef" => {
                        let c = conds
                            .last_mut()
                            .ok_or_else(|| "#elifndef without #if".to_string())?;
                        if c.seen_else {
                            return Err("#elifndef after #else".into());
                        }
                        let cond = c.parent_active
                            && !c.taken
                            && !ident_of(arg)
                                .map(|n| self.macros.contains_key(&n))
                                .unwrap_or(true);
                        c.active = cond;
                        c.taken = c.taken || cond;
                    }
                    "else" => {
                        let c = conds
                            .last_mut()
                            .ok_or_else(|| "#else without #if".to_string())?;
                        if c.seen_else {
                            return Err("duplicate #else".into());
                        }
                        c.active = c.parent_active && !c.taken;
                        c.taken = true;
                        c.seen_else = true;
                    }
                    "endif" => {
                        if conds.pop().is_none() {
                            return Err("#endif without #if".into());
                        }
                    }
                    "define" if act => self.do_define(arg)?,
                    "undef" if act => {
                        if let Some(Tok::Ident(name)) = arg.first() {
                            self.macros.remove(name);
                        }
                    }
                    "include" if act => {
                        let inc = self.do_include(&clean(arg.to_vec()), this_file)?;
                        out.extend(inc);
                    }
                    "include_next" if act => {
                        let inc = self.do_include_next(&clean(arg.to_vec()), this_file)?;
                        out.extend(inc);
                    }
                    "embed" if act => {
                        let toks = self.read_embed(arg, this_file)?;
                        out.extend(toks);
                    }
                    "error" if act => {
                        let msg = format!("#error {}", toks_to_string(arg));
                        if self.continue_on_error {
                            eprintln!("crusty: preprocessor error: {}", msg);
                            self.had_error = true;
                        } else {
                            return Err(msg);
                        }
                    }
                    "warning" if act => {
                        eprintln!("#warning {}", toks_to_string(arg));
                    }
                    "line" if act => {
                        let mut expanded = expand(self, &clean(arg.to_vec()), &[]);
                        let bf = self.base_file.as_deref().unwrap_or(&cur_file);
                        substitute_builtin(&mut expanded, cur_line, &cur_file, bf);
                        if let Some(Tok::Num(nstr)) = expanded.first() {
                            if let Ok(n) = nstr.parse::<isize>() {
                                logical_offset = n - (i as isize + 2);
                            }
                        }
                        if let Some(Tok::Str(fstr)) = expanded.get(1) {
                            let s = fstr.trim_matches('"');
                            cur_file = s.replace("\\\\", "\\").replace("\\\"", "\"");
                        }
                    }
                    "pragma" if act => {
                        let pt = self.handle_pragma(arg, this_file);
                        out.extend(pt);
                    }
                    _ => {}
                }
                out.push(Tok::NL);
                i += 1;
                continue;
            }
            if active(&conds) {
                let mut t = line.clone();
                if self.macros.contains_key("__ASSEMBLER__")
                    && !self.macros.contains_key("__arm__")
                    && !self.macros.contains_key("__aarch64__")
                {
                    if let Some(pos) = t
                        .iter()
                        .position(|tok| matches!(tok, Tok::Punct(p) if p == "#" || p == "##"))
                    {
                        t.truncate(pos);
                    }
                }
                let bf = self.base_file.as_deref().unwrap_or(&cur_file);
                substitute_builtin(&mut t, cur_line, &cur_file, bf);
                pending.extend(t);
                pending_nls += 1;
                last_line = cur_line;
                last_file = cur_file.clone();
                if paren_balance(&pending) == 0 && !ends_with_macro(self, &pending) {
                    let p = clean(std::mem::take(&mut pending));
                    let mut ex = expand(self, &p, &[]);
                    let bf = self.base_file.as_deref().unwrap_or(&last_file);
                    substitute_builtin(&mut ex, last_line, &last_file, bf);
                    out.extend(ex);
                    for _ in 0..pending_nls {
                        out.push(Tok::NL);
                    }
                    pending_nls = 0;
                }
            } else {
                out.push(Tok::NL);
            }
            i += 1;
        }
        if !pending.is_empty() {
            let p = clean(std::mem::take(&mut pending));
            let mut ex = expand(self, &p, &[]);
            let bf = self.base_file.as_deref().unwrap_or(&last_file);
            substitute_builtin(&mut ex, last_line, &last_file, bf);
            out.extend(ex);
            for _ in 0..pending_nls {
                out.push(Tok::NL);
            }
        }
        if !conds.is_empty() {
            return Err("unterminated #if conditional directive".into());
        }
        // _Pragma operator: un-stringize and dispatch through `handle_pragma`.
        Ok(self.expand_pragma_ops(out, this_file))
    }

    fn handle_pragma(&mut self, arg: &[Tok], this_file: Option<&Path>) -> Vec<Tok> {
        if matches!(arg.first(), Some(Tok::Ident(s)) if s == "once") {
            if let Some(f) = this_file {
                let canon = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
                self.once_files.insert(canon);
            }
            return vec![];
        }
        if matches!(arg.first(), Some(Tok::Ident(s)) if s == "pack") {
            let mut out = vec![Tok::Ident("__crusty_pragma_pack".into())];
            out.extend(arg[1..].iter().cloned());
            out.push(Tok::NL);
            return out;
        }
        if matches!(arg.first(), Some(Tok::Ident(s)) if s == "weak") {
            let mut out = vec![
                Tok::Ident("__crusty_pragma_weak".into()),
                Tok::Punct("(".into()),
            ];
            out.extend(arg[1..].iter().cloned());
            out.push(Tok::Punct(")".into()));
            out.push(Tok::NL);
            return out;
        }
        if matches!(arg.first(), Some(Tok::Ident(s)) if s == "GCC" || s == "STDC") {
            let mut out = vec![
                Tok::Ident("__crusty_pragma_ctrl".into()),
                Tok::Punct("(".into()),
            ];
            out.extend(arg.iter().cloned());
            out.push(Tok::Punct(")".into()));
            out.push(Tok::NL);
            return out;
        }
        vec![]
    }

    fn expand_pragma_ops(&mut self, toks: Vec<Tok>, this_file: Option<&Path>) -> Vec<Tok> {
        let mut out = vec![];
        let mut i = 0;
        while i < toks.len() {
            if toks[i].is_ident("_Pragma") && toks.get(i + 1) == Some(&Tok::Punct("(".into())) {
                let mut j = i + 2;
                let mut depth = 1;
                let mut raw = String::new();
                while j < toks.len() && depth > 0 {
                    if toks[j] == Tok::Punct("(".into()) {
                        depth += 1;
                    } else if toks[j] == Tok::Punct(")".into()) {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    } else if depth == 1 {
                        if let Tok::Str(s) = &toks[j] {
                            let s0 = s.trim_start_matches('L');
                            let inner = s0
                                .strip_prefix('"')
                                .and_then(|x| x.strip_suffix('"'))
                                .unwrap_or(s0);
                            let unesc = inner.replace("\\\"", "\"").replace("\\\\", "\\");
                            raw.push_str(&unesc);
                        }
                    }
                    j += 1;
                }
                if !raw.is_empty() {
                    let ptoks = tokenize(&raw);
                    out.extend(self.handle_pragma(&ptoks, this_file));
                }
                i = j;
                continue;
            }
            out.push(toks[i].clone());
            i += 1;
        }
        out
    }

    fn do_define(&mut self, arg: &[Tok]) -> Result<(), String> {
        let mut arg = arg.to_vec();
        if arg.is_empty() {
            return Err("#define without name".into());
        }
        let name = match arg.remove(0) {
            Tok::Ident(n) => n,
            other => return Err(format!("#define name expected, got {:?}", other)),
        };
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
                    Tok::Ident(p) if p == "..." => {
                        varargs = true;
                    }
                    Tok::Punct(p) if p == "..." => {
                        varargs = true;
                    }
                    Tok::Ident(p) => {
                        // GNU NAME...
                        if arg.get(k + 1) == Some(&Tok::Punct("...".into())) {
                            varargs = true;
                            vararg_name = Some(p.clone());
                            k += 1;
                        } else {
                            params.push(p.clone());
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            let body_start = k + 1;
            let body = if body_start <= arg.len() {
                clean(arg[body_start.min(arg.len())..].to_vec())
            } else {
                vec![]
            };
            self.macros.insert(
                name.clone(),
                Macro {
                    func: true,
                    params,
                    varargs,
                    vararg_name,
                    body,
                },
            );
        } else {
            self.macros.insert(
                name.clone(),
                Macro {
                    func: false,
                    params: vec![],
                    varargs: false,
                    vararg_name: None,
                    body: clean(arg),
                },
            );
        }
        Ok(())
    }

    fn do_include(&mut self, arg: &[Tok], this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        self.do_include_inner(arg, this_file, true)
    }

    fn do_include_inner(
        &mut self,
        arg: &[Tok],
        this_file: Option<&Path>,
        allow_expand: bool,
    ) -> Result<Vec<Tok>, String> {
        // header name; `quoted` selects whether the including file's directory
        // is searched (for <...> it must not be: <signal.h> inside
        // sys/wait.h resolves to /usr/include/signal.h, not sys/signal.h).
        let (name, quoted) = match arg {
            [Tok::Str(s), ..] => (s.trim_matches('"').to_string(), true),
            [Tok::Punct(p), ..] if p == "<" => {
                let mut s = String::new();
                for t in &arg[1..] {
                    if t == &Tok::Punct(">".into()) {
                        break;
                    }
                    s.push_str(&t.text());
                }
                (s, false)
            }
            _ => {
                if !allow_expand {
                    return Err(format!(
                        "invalid computed #include: '{}'",
                        toks_to_string(arg)
                    ));
                }
                // computed include: expand then re-read
                let expanded = expand(self, arg, &[]);
                return self.do_include_inner(&expanded, this_file, false);
            }
        };
        if self.depth > 128 {
            return Err("#include recursion too deep".into());
        }
        let (text, path, sys) = self.read_include(&name, this_file, quoted)?;
        // `#pragma once` or classic include-guard hit (read_include skips I/O).
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if self.once_files.contains(&canon) {
            return Ok(vec![]);
        }
        if let Some(g) = self.guard_cache.get(&canon) {
            if self.macros.contains_key(g) {
                return Ok(vec![]);
            }
        }
        if self.deps_set.insert(path.clone()) {
            self.deps.push((path.clone(), sys));
        }
        self.depth += 1;
        let toks = tokenize(&text);
        if let std::collections::hash_map::Entry::Vacant(e) = self.guard_cache.entry(canon) {
            if let Some(g) = detect_include_guard(&toks) {
                e.insert(g);
            }
        }
        let res = self.process(toks, Some(&path));
        self.depth -= 1;
        res
    }

    /// GNU `#include_next`: keep searching after the directory that provided
    /// the current file (used by FFmpeg's `compat/float/limits.h`).
    fn do_include_next(
        &mut self,
        arg: &[Tok],
        this_file: Option<&Path>,
    ) -> Result<Vec<Tok>, String> {
        self.do_include_next_inner(arg, this_file, true)
    }

    fn do_include_next_inner(
        &mut self,
        arg: &[Tok],
        this_file: Option<&Path>,
        allow_expand: bool,
    ) -> Result<Vec<Tok>, String> {
        let (name, quoted) = match arg {
            [Tok::Str(s), ..] => (s.trim_matches('"').to_string(), true),
            [Tok::Punct(p), ..] if p == "<" => {
                let mut s = String::new();
                for t in &arg[1..] {
                    if t == &Tok::Punct(">".into()) {
                        break;
                    }
                    s.push_str(&t.text());
                }
                (s, false)
            }
            _ => {
                if !allow_expand {
                    return Err(format!(
                        "invalid computed #include_next: '{}'",
                        toks_to_string(arg)
                    ));
                }
                let expanded = expand(self, arg, &[]);
                return self.do_include_next_inner(&expanded, this_file, false);
            }
        };
        if self.depth > 128 {
            return Err("#include recursion too deep".into());
        }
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

    fn include_candidates(
        &self,
        name: &str,
        this_file: Option<&Path>,
        quoted: bool,
    ) -> Vec<(PathBuf, bool)> {
        let mut candidates: Vec<(PathBuf, bool)> = vec![];
        if quoted {
            if let Some(dir) = this_file.and_then(|f| f.parent()) {
                candidates.push((dir.join(name), false));
            }
        }
        for d in &self.include_dirs {
            candidates.push((d.join(name), false));
        }
        candidates.push((PathBuf::from(name), false));
        if !self.no_stdinc {
            if let Some(sr) = &self.sysroot {
                candidates.push((sr.join("usr/include").join(name), true));
                candidates.push((sr.join("usr/local/include").join(name), true));
            } else {
                candidates.push((PathBuf::from("/usr/include").join(name), true));
                candidates.push((PathBuf::from("/usr/local/include").join(name), true));
                if self.target == crate::backend::Target::X86_64 {
                    candidates.push((
                        PathBuf::from("/usr/include/x86_64-linux-gnu").join(name),
                        true,
                    ));
                }
            }
            if !self.no_builtininc {
                if let Ok(gcc) = std::fs::read_dir("/usr/lib/gcc") {
                    for e in gcc.flatten() {
                        let v = e.path();
                        for sub in ["include", "include-fixed"] {
                            let d = v.join(sub).join(name);
                            if d.exists() {
                                candidates.push((d, true));
                            }
                        }
                        if let Ok(vv) = std::fs::read_dir(&v) {
                            for v2 in vv.flatten() {
                                for sub in ["include", "include-fixed"] {
                                    let d = v2.path().join(sub).join(name);
                                    if d.exists() {
                                        candidates.push((d, true));
                                    }
                                }
                            }
                        }
                    }
                }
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
        s.push_str("typedef float __m256 __attribute__((vector_size(32)));\n");
        s.push_str("typedef double __m256d __attribute__((vector_size(32)));\n");
        s.push_str("typedef long long __m256i __attribute__((vector_size(32)));\n");
        s.push_str("typedef float __m512 __attribute__((vector_size(64)));\n");
        s.push_str("typedef double __m512d __attribute__((vector_size(64)));\n");
        s.push_str("typedef long long __m512i __attribute__((vector_size(64)));\n");
        s.push_str("typedef unsigned char __mmask8;\ntypedef unsigned short __mmask16;\ntypedef unsigned int __mmask32;\ntypedef unsigned long long __mmask64;\n");
        s.push_str("typedef int __v4si __attribute__((vector_size(16)));\ntypedef unsigned int __v4su __attribute__((vector_size(16)));\n");
        s.push_str("#define _CMP_EQ_OQ 0x00\n#define _CMP_LT_OS 0x01\n#define _CMP_LE_OS 0x02\n#define _CMP_UNORD_Q 0x03\n#define _CMP_NEQ_UQ 0x04\n#define _CMP_NLT_US 0x05\n#define _CMP_NLE_US 0x06\n#define _CMP_ORD_Q 0x07\n#define _CMP_EQ_UQ 0x08\n#define _CMP_NGE_US 0x09\n#define _CMP_NGT_US 0x0a\n#define _CMP_FALSE_OQ 0x0b\n#define _CMP_NEQ_OQ 0x0c\n#define _CMP_GE_OS 0x0d\n#define _CMP_GT_OS 0x0e\n#define _CMP_TRUE_UQ 0x0f\n#define _CMP_EQ_OS 0x10\n#define _CMP_LT_OQ 0x11\n#define _CMP_LE_OQ 0x12\n#define _CMP_UNORD_S 0x13\n#define _CMP_NEQ_US 0x14\n#define _CMP_NLT_UQ 0x15\n#define _CMP_NLE_UQ 0x16\n#define _CMP_ORD_S 0x17\n#define _CMP_EQ_US 0x18\n#define _CMP_NGE_UQ 0x19\n#define _CMP_NGT_UQ 0x1a\n#define _CMP_FALSE_OS 0x1b\n#define _CMP_NEQ_OS 0x1c\n#define _CMP_GE_OQ 0x1d\n#define _CMP_GT_OQ 0x1e\n#define _CMP_TRUE_US 0x1f\n");
        s.push_str("typedef long long __v2di __attribute__((vector_size(16)));\n");
        for (name, ret, params) in crate::ast::IA32_TABLE {
            let ps: Vec<String> = params
                .iter()
                .map(|c| crate::ast::ia32_code_spelling(c).to_string())
                .collect();
            s.push_str(&format!(
                "extern {} _mm_{}({});\n",
                crate::ast::ia32_code_spelling(ret),
                name,
                ps.join(", ")
            ));
        }
        s.push_str(r#"
static const unsigned char __crusty_aes_sbox[256] = {99,124,119,123,242,107,111,197,48,1,103,43,254,215,171,118,202,130,201,125,250,89,71,240,173,212,162,175,156,164,114,192,183,253,147,38,54,63,247,204,52,165,229,241,113,216,49,21,4,199,35,195,24,150,5,154,7,18,128,226,235,39,178,117,9,131,44,26,27,110,90,160,82,59,214,179,41,227,47,132,83,209,0,237,32,252,177,91,106,203,190,57,74,76,88,207,208,239,170,251,67,77,51,133,69,249,2,127,80,60,159,168,81,163,64,143,146,157,56,245,188,182,218,33,16,255,243,210,205,12,19,236,95,151,68,23,196,167,126,61,100,93,25,115,96,129,79,220,34,42,144,136,70,238,184,20,222,94,11,219,224,50,58,10,73,6,36,92,194,211,172,98,145,149,228,121,231,200,55,109,141,213,78,169,108,86,244,234,101,122,174,8,186,120,37,46,28,166,180,198,232,221,116,31,75,189,139,138,112,62,181,102,72,3,246,14,97,53,87,185,134,193,29,158,225,248,152,17,105,217,142,148,155,30,135,233,206,85,40,223,140,161,137,13,191,230,66,104,65,153,45,15,176,84,187,22};
static const unsigned char __crusty_aes_inv_sbox[256] = {82,9,106,213,48,54,165,56,191,64,163,158,129,243,215,251,124,227,57,130,155,47,255,135,52,142,67,68,196,222,233,203,84,123,148,50,166,194,35,61,238,76,149,11,66,250,195,78,8,46,161,102,40,217,36,178,118,91,162,73,109,139,209,37,114,248,246,100,134,104,152,22,212,164,92,204,93,101,182,146,108,112,72,80,253,237,185,218,94,21,70,87,167,141,157,132,144,216,171,0,140,188,211,10,247,228,88,5,184,179,69,6,208,44,30,143,202,63,15,2,193,175,189,3,1,19,138,107,58,145,17,65,79,103,220,234,151,242,207,206,240,180,230,115,150,172,116,34,231,173,53,133,226,249,55,232,28,117,223,110,71,241,26,113,29,41,197,137,111,183,98,14,170,24,190,27,252,86,62,75,198,210,121,32,154,219,192,254,120,205,90,244,31,221,168,51,136,7,199,49,177,18,16,89,39,128,236,95,96,81,127,169,25,181,74,13,45,229,122,159,147,201,156,239,160,224,59,77,174,42,245,176,200,235,187,60,131,83,153,97,23,43,4,126,186,119,214,38,225,105,20,99,85,33,12,125};
static inline unsigned char __crusty_xt(unsigned char x) {
    return (unsigned char)((x << 1) ^ ((x >> 7) * 0x1b));
}
static inline unsigned char __crusty_gf_mul(unsigned char a, unsigned char b) {
    unsigned char r = 0;
    for (int i = 0; i < 8; i++) {
        if (b & 1) r ^= a;
        unsigned char hi = a & 0x80;
        a = (unsigned char)(a << 1);
        if (hi) a ^= 0x1b;
        b >>= 1;
    }
    return r;
}
typedef union { __m128i v; unsigned char b[16]; } __crusty_m128b;
static inline __m128i _mm_aesenc_si128(__m128i a, __m128i k) {
    __crusty_m128b ua, uk, ur;
    ua.v = a; uk.v = k;
    unsigned char t[16];
    for (int i = 0; i < 16; i++) t[i] = __crusty_aes_sbox[ua.b[i]];
    for (int c = 0; c < 4; c++) {
        unsigned char a0 = t[((c + 0) & 3) * 4 + 0];
        unsigned char a1 = t[((c + 1) & 3) * 4 + 1];
        unsigned char a2 = t[((c + 2) & 3) * 4 + 2];
        unsigned char a3 = t[((c + 3) & 3) * 4 + 3];
        unsigned char b0 = __crusty_xt(a0) ^ __crusty_xt(a1) ^ a1 ^ a2 ^ a3;
        unsigned char b1 = a0 ^ __crusty_xt(a1) ^ __crusty_xt(a2) ^ a2 ^ a3;
        unsigned char b2 = a0 ^ a1 ^ __crusty_xt(a2) ^ __crusty_xt(a3) ^ a3;
        unsigned char b3 = __crusty_xt(a0) ^ a0 ^ a1 ^ a2 ^ __crusty_xt(a3);
        ur.b[c * 4 + 0] = b0 ^ uk.b[c * 4 + 0];
        ur.b[c * 4 + 1] = b1 ^ uk.b[c * 4 + 1];
        ur.b[c * 4 + 2] = b2 ^ uk.b[c * 4 + 2];
        ur.b[c * 4 + 3] = b3 ^ uk.b[c * 4 + 3];
    }
    return ur.v;
}
static inline __m128i _mm_aesenclast_si128(__m128i a, __m128i k) {
    __crusty_m128b ua, uk, ur;
    ua.v = a; uk.v = k;
    unsigned char t[16];
    for (int i = 0; i < 16; i++) t[i] = __crusty_aes_sbox[ua.b[i]];
    for (int c = 0; c < 4; c++) {
        ur.b[c * 4 + 0] = t[((c + 0) & 3) * 4 + 0] ^ uk.b[c * 4 + 0];
        ur.b[c * 4 + 1] = t[((c + 1) & 3) * 4 + 1] ^ uk.b[c * 4 + 1];
        ur.b[c * 4 + 2] = t[((c + 2) & 3) * 4 + 2] ^ uk.b[c * 4 + 2];
        ur.b[c * 4 + 3] = t[((c + 3) & 3) * 4 + 3] ^ uk.b[c * 4 + 3];
    }
    return ur.v;
}
static inline __m128i _mm_aesdec_si128(__m128i a, __m128i k) {
    __crusty_m128b ua, uk, ur;
    ua.v = a; uk.v = k;
    unsigned char t[16];
    for (int c = 0; c < 4; c++) {
        for (int r = 0; r < 4; r++) {
            t[c * 4 + r] = __crusty_aes_inv_sbox[ua.b[((c - r) & 3) * 4 + r]];
        }
    }
    for (int c = 0; c < 4; c++) {
        unsigned char a0 = t[c * 4 + 0], a1 = t[c * 4 + 1], a2 = t[c * 4 + 2], a3 = t[c * 4 + 3];
        ur.b[c * 4 + 0] = (__crusty_gf_mul(a0, 14) ^ __crusty_gf_mul(a1, 11) ^ __crusty_gf_mul(a2, 13) ^ __crusty_gf_mul(a3, 9)) ^ uk.b[c * 4 + 0];
        ur.b[c * 4 + 1] = (__crusty_gf_mul(a0, 9) ^ __crusty_gf_mul(a1, 14) ^ __crusty_gf_mul(a2, 11) ^ __crusty_gf_mul(a3, 13)) ^ uk.b[c * 4 + 1];
        ur.b[c * 4 + 2] = (__crusty_gf_mul(a0, 13) ^ __crusty_gf_mul(a1, 9) ^ __crusty_gf_mul(a2, 14) ^ __crusty_gf_mul(a3, 11)) ^ uk.b[c * 4 + 2];
        ur.b[c * 4 + 3] = (__crusty_gf_mul(a0, 11) ^ __crusty_gf_mul(a1, 13) ^ __crusty_gf_mul(a2, 9) ^ __crusty_gf_mul(a3, 14)) ^ uk.b[c * 4 + 3];
    }
    return ur.v;
}
static inline __m128i _mm_aesdeclast_si128(__m128i a, __m128i k) {
    __crusty_m128b ua, uk, ur;
    ua.v = a; uk.v = k;
    for (int c = 0; c < 4; c++) {
        for (int r = 0; r < 4; r++) {
            ur.b[c * 4 + r] = __crusty_aes_inv_sbox[ua.b[((c - r) & 3) * 4 + r]] ^ uk.b[c * 4 + r];
        }
    }
    return ur.v;
}
static inline __m128i _mm_aesimc_si128(__m128i a) {
    __crusty_m128b ua, ur;
    ua.v = a;
    for (int c = 0; c < 4; c++) {
        unsigned char a0 = ua.b[c * 4 + 0], a1 = ua.b[c * 4 + 1], a2 = ua.b[c * 4 + 2], a3 = ua.b[c * 4 + 3];
        ur.b[c * 4 + 0] = __crusty_gf_mul(a0, 14) ^ __crusty_gf_mul(a1, 11) ^ __crusty_gf_mul(a2, 13) ^ __crusty_gf_mul(a3, 9);
        ur.b[c * 4 + 1] = __crusty_gf_mul(a0, 9) ^ __crusty_gf_mul(a1, 14) ^ __crusty_gf_mul(a2, 11) ^ __crusty_gf_mul(a3, 13);
        ur.b[c * 4 + 2] = __crusty_gf_mul(a0, 13) ^ __crusty_gf_mul(a1, 9) ^ __crusty_gf_mul(a2, 14) ^ __crusty_gf_mul(a3, 11);
        ur.b[c * 4 + 3] = __crusty_gf_mul(a0, 11) ^ __crusty_gf_mul(a1, 13) ^ __crusty_gf_mul(a2, 9) ^ __crusty_gf_mul(a3, 14);
    }
    return ur.v;
}
static inline unsigned int __crusty_subword(unsigned int x) {
    unsigned int r = 0;
    for (int i = 0; i < 4; i++) r |= ((unsigned int)__crusty_aes_sbox[(x >> (8 * i)) & 255]) << (8 * i);
    return r;
}
static inline __m128i _mm_aeskeygenassist_si128(__m128i a, const int imm8) {
    __crusty_m128b ua;
    ua.v = a;
    unsigned int x1 = (unsigned int)ua.b[4] | ((unsigned int)ua.b[5] << 8) | ((unsigned int)ua.b[6] << 16) | ((unsigned int)ua.b[7] << 24);
    unsigned int x3 = (unsigned int)ua.b[12] | ((unsigned int)ua.b[13] << 8) | ((unsigned int)ua.b[14] << 16) | ((unsigned int)ua.b[15] << 24);
    unsigned int s1 = __crusty_subword(x1);
    unsigned int s3 = __crusty_subword(x3);
    unsigned int r1 = ((s1 >> 8) | (s1 << 24)) ^ (unsigned int)(imm8 & 255);
    unsigned int r3 = ((s3 >> 8) | (s3 << 24)) ^ (unsigned int)(imm8 & 255);
    __crusty_m128b ur;
    ur.b[0] = (unsigned char)s1; ur.b[1] = (unsigned char)(s1 >> 8); ur.b[2] = (unsigned char)(s1 >> 16); ur.b[3] = (unsigned char)(s1 >> 24);
    ur.b[4] = (unsigned char)r1; ur.b[5] = (unsigned char)(r1 >> 8); ur.b[6] = (unsigned char)(r1 >> 16); ur.b[7] = (unsigned char)(r1 >> 24);
    ur.b[8] = (unsigned char)s3; ur.b[9] = (unsigned char)(s3 >> 8); ur.b[10] = (unsigned char)(s3 >> 16); ur.b[11] = (unsigned char)(s3 >> 24);
    ur.b[12] = (unsigned char)r3; ur.b[13] = (unsigned char)(r3 >> 8); ur.b[14] = (unsigned char)(r3 >> 16); ur.b[15] = (unsigned char)(r3 >> 24);
    return ur.v;
}
typedef union { __m128i v; unsigned int w[4]; } __crusty_m128u;
static inline unsigned int __crusty_sha_ror(unsigned int x, int n) {
    return (x >> n) | (x << (32 - n));
}
static inline unsigned int __crusty_sha_rol(unsigned int x, int n) {
    return (x << n) | (x >> (32 - n));
}
static inline unsigned int __crusty_sha_s0(unsigned int x) {
    return __crusty_sha_ror(x, 7) ^ __crusty_sha_ror(x, 18) ^ (x >> 3);
}
static inline unsigned int __crusty_sha_s1(unsigned int x) {
    return __crusty_sha_ror(x, 17) ^ __crusty_sha_ror(x, 19) ^ (x >> 10);
}
static inline unsigned int __crusty_sha_S0(unsigned int x) {
    return __crusty_sha_ror(x, 2) ^ __crusty_sha_ror(x, 13) ^ __crusty_sha_ror(x, 22);
}
static inline unsigned int __crusty_sha_S1(unsigned int x) {
    return __crusty_sha_ror(x, 6) ^ __crusty_sha_ror(x, 11) ^ __crusty_sha_ror(x, 25);
}
static inline __m128i _mm_sha256msg1_epu32(__m128i a, __m128i b) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    ur.w[0] = ua.w[0] + __crusty_sha_s0(ua.w[1]);
    ur.w[1] = ua.w[1] + __crusty_sha_s0(ua.w[2]);
    ur.w[2] = ua.w[2] + __crusty_sha_s0(ua.w[3]);
    ur.w[3] = ua.w[3] + __crusty_sha_s0(ub.w[0]);
    return ur.v;
}
static inline __m128i _mm_sha256msg2_epu32(__m128i a, __m128i b) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    unsigned int t0 = ua.w[0] + __crusty_sha_s1(ub.w[2]);
    unsigned int t1 = ua.w[1] + __crusty_sha_s1(ub.w[3]);
    ur.w[0] = t0;
    ur.w[1] = t1;
    ur.w[2] = ua.w[2] + __crusty_sha_s1(t0);
    ur.w[3] = ua.w[3] + __crusty_sha_s1(t1);
    return ur.v;
}
static inline __m128i _mm_sha256rnds2_epu32(__m128i a, __m128i b, __m128i k) {
    __crusty_m128u ua, ub, uk, ur;
    ua.v = a; ub.v = b; uk.v = k;
    unsigned int A = ub.w[3], B = ub.w[2], E = ub.w[1], F = ub.w[0];
    unsigned int C = ua.w[3], D = ua.w[2], G = ua.w[1], H = ua.w[0];
    for (int i = 0; i < 2; i++) {
        unsigned int kk = (i == 0) ? uk.w[0] : uk.w[1];
        unsigned int t1 = H + __crusty_sha_S1(E) + ((E & F) ^ ((~E) & G)) + kk;
        unsigned int t2 = __crusty_sha_S0(A) + ((A & B) ^ (A & C) ^ (B & C));
        H = G; G = F; F = E; E = D + t1; D = C; C = B; B = A; A = t1 + t2;
    }
    ur.w[0] = F; ur.w[1] = E; ur.w[2] = B; ur.w[3] = A;
    return ur.v;
}
static inline __m128i _mm_sha1msg1_epu32(__m128i a, __m128i b) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    ur.w[0] = ua.w[0] ^ ub.w[2];
    ur.w[1] = ua.w[1] ^ ub.w[3];
    ur.w[2] = ua.w[0] ^ ua.w[2];
    ur.w[3] = ua.w[1] ^ ua.w[3];
    return ur.v;
}
static inline __m128i _mm_sha1msg2_epu32(__m128i a, __m128i b) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    unsigned int t = __crusty_sha_rol(ua.w[3] ^ ub.w[2], 1);
    ur.w[0] = __crusty_sha_rol(ua.w[0] ^ t, 1);
    ur.w[1] = __crusty_sha_rol(ua.w[1] ^ ub.w[0], 1);
    ur.w[2] = __crusty_sha_rol(ua.w[2] ^ ub.w[1], 1);
    ur.w[3] = t;
    return ur.v;
}
static inline __m128i _mm_sha1nexte_epu32(__m128i a, __m128i b) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    ur.w[0] = ub.w[0];
    ur.w[1] = ub.w[1];
    ur.w[2] = ub.w[2];
    ur.w[3] = ub.w[3] + __crusty_sha_rol(ua.w[3], 30);
    return ur.v;
}
static inline __m128i _mm_sha1rnds4_epu32(__m128i a, __m128i b, const int imm8) {
    __crusty_m128u ua, ub, ur;
    ua.v = a; ub.v = b;
    unsigned int A = ua.w[3], B = ua.w[2], C = ua.w[1], D = ua.w[0], E = 0;
    int rnd = imm8 & 3;
    unsigned int k = rnd == 0 ? 0x5A827999u : (rnd == 1 ? 0x6ED9EBA1u : (rnd == 2 ? 0x8F1BBCDCu : 0xCA62C1D6u));
    for (int i = 0; i < 4; i++) {
        unsigned int f;
        if (rnd == 0) f = (B & C) | ((~B) & D);
        else if (rnd == 2) f = (B & C) ^ (B & D) ^ (C & D);
        else f = B ^ C ^ D;
        unsigned int t = __crusty_sha_rol(A, 5) + f + E + ub.w[3 - i] + k;
        E = D; D = C; C = __crusty_sha_rol(B, 30); B = A; A = t;
    }
    ur.w[0] = D; ur.w[1] = C; ur.w[2] = B; ur.w[3] = A;
    return ur.v;
}
static inline unsigned int _andn_u32(unsigned int a, unsigned int b) { return ~a & b; }
static inline unsigned long long _andn_u64(unsigned long long a, unsigned long long b) { return ~a & b; }
static inline unsigned int _bextr2_u32(unsigned int a, unsigned int control) {
    unsigned int start = control & 255, len = (control >> 8) & 255;
    if (len == 0) return 0;
    return (a >> start) & (len >= 32 ? 0xffffffffu : ((1u << len) - 1u));
}
static inline unsigned int _bextr_u32(unsigned int a, unsigned int start, unsigned int len) {
    return _bextr2_u32(a, start | (len << 8));
}
static inline unsigned long long _bextr2_u64(unsigned long long a, unsigned long long control) {
    unsigned int start = (unsigned int)(control & 255), len = (unsigned int)((control >> 8) & 255);
    if (len == 0) return 0;
    return (a >> start) & (len >= 64 ? ~0ull : ((1ull << len) - 1ull));
}
static inline unsigned long long _bextr_u64(unsigned long long a, unsigned int start, unsigned int len) {
    return _bextr2_u64(a, (unsigned long long)start | ((unsigned long long)len << 8));
}
static inline unsigned int _bzhi_u32(unsigned int a, unsigned int index) {
    if (index >= 32) return a;
    return a & ((1u << index) - 1u);
}
static inline unsigned long long _bzhi_u64(unsigned long long a, unsigned int index) {
    if (index >= 64) return a;
    return a & ((1ull << index) - 1ull);
}
static inline unsigned int _blsi_u32(unsigned int a) { return a & (0u - a); }
static inline unsigned long long _blsi_u64(unsigned long long a) { return a & (0ull - a); }
static inline unsigned int _blsmsk_u32(unsigned int a) { return a ^ (a - 1u); }
static inline unsigned long long _blsmsk_u64(unsigned long long a) { return a ^ (a - 1ull); }
static inline unsigned int _blsr_u32(unsigned int a) { return a & (a - 1u); }
static inline unsigned long long _blsr_u64(unsigned long long a) { return a & (a - 1ull); }
static inline unsigned int _pdep_u32(unsigned int a, unsigned int mask) {
    unsigned int r = 0, bit = 1;
    for (int i = 0; i < 32; i++) {
        if (mask & 1u) { if (a & 1u) r |= bit; a >>= 1; }
        mask >>= 1; bit <<= 1;
    }
    return r;
}
static inline unsigned long long _pdep_u64(unsigned long long a, unsigned long long mask) {
    unsigned long long r = 0, bit = 1;
    for (int i = 0; i < 64; i++) {
        if (mask & 1ull) { if (a & 1ull) r |= bit; a >>= 1; }
        mask >>= 1; bit <<= 1;
    }
    return r;
}
static inline unsigned int _pext_u32(unsigned int a, unsigned int mask) {
    unsigned int r = 0, bit = 1;
    for (int i = 0; i < 32; i++) {
        if (mask & 1u) { if (a & 1u) r |= bit; bit <<= 1; }
        a >>= 1; mask >>= 1;
    }
    return r;
}
static inline unsigned long long _pext_u64(unsigned long long a, unsigned long long mask) {
    unsigned long long r = 0, bit = 1;
    for (int i = 0; i < 64; i++) {
        if (mask & 1ull) { if (a & 1ull) r |= bit; bit <<= 1; }
        a >>= 1; mask >>= 1;
    }
    return r;
}
static inline unsigned int _tzcnt_u32(unsigned int a) { return a ? (unsigned int)__builtin_ctz(a) : 32u; }
static inline unsigned long long _tzcnt_u64(unsigned long long a) { return a ? (unsigned long long)__builtin_ctzll(a) : 64ull; }
static inline unsigned int _lzcnt_u32(unsigned int a) { return a ? (unsigned int)__builtin_clz(a) : 32u; }
static inline unsigned long long _lzcnt_u64(unsigned long long a) { return a ? (unsigned long long)__builtin_clzll(a) : 64ull; }
static inline unsigned int _mulx_u32(unsigned int a, unsigned int b, unsigned int *hi) {
    unsigned long long p = (unsigned long long)a * (unsigned long long)b;
    *hi = (unsigned int)(p >> 32);
    return (unsigned int)p;
}
static inline unsigned long long _mulx_u64(unsigned long long a, unsigned long long b, unsigned long long *hi) {
    unsigned long long al = a & 0xffffffffull, ah = a >> 32, bl = b & 0xffffffffull, bh = b >> 32;
    unsigned long long p0 = al * bl, p1 = al * bh, p2 = ah * bl, p3 = ah * bh;
    unsigned long long mid = (p0 >> 32) + (p1 & 0xffffffffull) + (p2 & 0xffffffffull);
    *hi = p3 + (p1 >> 32) + (p2 >> 32) + (mid >> 32);
    return (p0 & 0xffffffffull) | (mid << 32);
}
static inline unsigned int __crusty_crc32c_byte(unsigned int crc, unsigned char v) {
    for (int i = 0; i < 8; i++) {
        unsigned int bit = (crc ^ (unsigned int)v) & 1u;
        crc >>= 1;
        if (bit) crc ^= 0x82f63b78u;
        v >>= 1;
    }
    return crc;
}
static inline unsigned int _mm_crc32_u8(unsigned int crc, unsigned char v) {
    return __crusty_crc32c_byte(crc, v);
}
static inline unsigned int _mm_crc32_u16(unsigned int crc, unsigned short v) {
    crc = __crusty_crc32c_byte(crc, (unsigned char)v);
    return __crusty_crc32c_byte(crc, (unsigned char)(v >> 8));
}
static inline unsigned int _mm_crc32_u32(unsigned int crc, unsigned int v) {
    for (int i = 0; i < 4; i++) crc = __crusty_crc32c_byte(crc, (unsigned char)(v >> (8 * i)));
    return crc;
}
static inline unsigned long long _mm_crc32_u64(unsigned long long crc, unsigned long long v) {
    for (int i = 0; i < 8; i++) crc = __crusty_crc32c_byte((unsigned int)crc, (unsigned char)(v >> (8 * i)));
    return crc;
}
static inline unsigned int _mm_crc32_u32(unsigned int crc, unsigned int v);
"#);
        s
    }

    fn neon_header_text() -> String {
        let mut s = String::new();
        s.push_str("#include <stdint.h>\n");
        let defs: &[(&str, &str, usize)] = &[
            ("int8x8_t", "int8_t", 8),
            ("int8x16_t", "int8_t", 16),
            ("int16x4_t", "int16_t", 8),
            ("int16x8_t", "int16_t", 16),
            ("int32x2_t", "int32_t", 8),
            ("int32x4_t", "int32_t", 16),
            ("int64x1_t", "int64_t", 8),
            ("int64x2_t", "int64_t", 16),
            ("uint8x8_t", "uint8_t", 8),
            ("uint8x16_t", "uint8_t", 16),
            ("uint16x4_t", "uint16_t", 8),
            ("uint16x8_t", "uint16_t", 16),
            ("uint32x2_t", "uint32_t", 8),
            ("uint32x4_t", "uint32_t", 16),
            ("uint64x1_t", "uint64_t", 8),
            ("uint64x2_t", "uint64_t", 16),
            ("float32x2_t", "float", 8),
            ("float32x4_t", "float", 16),
            ("float64x1_t", "double", 8),
            ("float64x2_t", "double", 16),
            ("poly8x8_t", "uint8_t", 8),
            ("poly8x16_t", "uint8_t", 16),
            ("poly16x4_t", "uint16_t", 8),
            ("poly16x8_t", "uint16_t", 16),
            ("poly64x1_t", "uint64_t", 8),
            ("poly64x2_t", "uint64_t", 16),
        ];
        for (name, cty, sz) in defs {
            s.push_str(&format!(
                "typedef {} {} __attribute__((vector_size({})));\n",
                cty, name, sz
            ));
        }
        let suffixes = [
            "s8", "u8", "p8", "s16", "u16", "p16", "s32", "u32", "s64", "u64", "f32", "f64",
        ];
        let stems: &[(&str, bool)] = &[
            ("vadd", true),
            ("vsub", true),
            ("vmul", true),
            ("vmla", true),
            ("vmls", true),
            ("vabd", true),
            ("vmax", true),
            ("vmin", true),
            ("vceq", true),
            ("vcge", true),
            ("vcgt", true),
            ("vcle", true),
            ("vclt", true),
            ("vtst", true),
            ("vand", true),
            ("vorr", true),
            ("veor", true),
            ("vbic", true),
            ("vorn", true),
            ("vbsl", true),
            ("vabs", true),
            ("vneg", true),
            ("vnot", true),
            ("vmvn", true),
            ("vsqrt", true),
            ("vrecpe", true),
            ("vrsqrte", true),
            ("vqadd", true),
            ("vqsub", true),
            ("vqabs", true),
            ("vqneg", true),
            ("vqshl", true),
            ("vqrshl", true),
            ("vfma", true),
            ("vfms", true),
            ("vshl_n", true),
            ("vshr_n", true),
            ("vqshl_n", true),
            ("vqrshl_n", true),
            ("vdup_n", true),
            ("vmov_n", true),
            ("vmul_n", true),
            ("vmla_n", true),
            ("vmls_n", true),
            ("vqdmulh_n", true),
            ("vqrdmulh_n", true),
            ("vld1", true),
            ("vst1", true),
            ("vext", true),
            ("vrev64", true),
            ("vrev32", true),
            ("vrev16", true),
            ("vget_low", false),
            ("vget_high", false),
            ("vcombine", false),
            ("vget_lane", true),
            ("vset_lane", true),
            ("vld1_lane", true),
            ("vst1_lane", true),
            ("vaddv", true),
            ("vaddlv", true),
            ("vmaxv", true),
            ("vminv", true),
            ("vmovl", false),
            ("vmovn", false),
            ("vqmovn", false),
            ("vqmovun", false),
            ("vaddl", false),
            ("vsubl", false),
            ("vaddw", false),
            ("vsubw", false),
        ];
        let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let qname = |n: &str| -> String {
            if let Some(b) = n.strip_suffix("_n") {
                format!("{}q_n", b)
            } else if let Some(b) = n.strip_suffix("_lane") {
                format!("{}q_lane", b)
            } else {
                format!("{}q", n)
            }
        };
        for (stem, has_q) in stems {
            for suf in suffixes {
                names.insert(format!("{}_{}", stem, suf));
                if *has_q {
                    names.insert(format!("{}_{}", qname(stem), suf));
                }
            }
        }
        // Narrow/widening and load/store lane forms also appear with a
        // trailing type pair for conversions.
        for out in ["f32", "s32", "u32", "f64", "s64", "u64"] {
            for inn in ["f32", "s32", "u32", "f64", "s64", "u64"] {
                if out != inn {
                    names.insert(format!("vcvt_{}_{}", out, inn));
                    names.insert(format!("vcvtq_{}_{}", out, inn));
                }
            }
        }
        for name in names {
            s.push_str(&format!("#define {} __builtin_neon_{}\n", name, name));
        }
        s
    }

    fn rvv_header_text() -> String {
        let mut s = String::new();
        s.push_str("#include <stdint.h>\n#include <stddef.h>\n");
        let lanes: &[(&str, &str)] = &[
            ("int8", "int8_t"),
            ("uint8", "uint8_t"),
            ("int16", "int16_t"),
            ("uint16", "uint16_t"),
            ("int32", "int32_t"),
            ("uint32", "uint32_t"),
            ("int64", "int64_t"),
            ("uint64", "uint64_t"),
            ("float32", "float"),
            ("float64", "double"),
        ];
        let lmuls: &[(&str, usize)] = &[
            ("mf8", 2),
            ("mf4", 4),
            ("mf2", 8),
            ("m1", 16),
            ("m2", 32),
            ("m4", 64),
            ("m8", 128),
        ];
        for (base, cty) in lanes {
            let esz = if base.ends_with("8") && !base.ends_with("16") && !base.ends_with("64") {
                1
            } else if base.ends_with("16") {
                2
            } else if base.ends_with("32") {
                4
            } else if base.ends_with("64") {
                8
            } else if *base == "float64" {
                8
            } else {
                4
            };
            for (lm, bytes) in lmuls {
                if *bytes < esz {
                    continue;
                }
                s.push_str(&format!(
                    "typedef {} v{}{}_t __attribute__((vector_size({})));\n",
                    cty, base, lm, bytes
                ));
            }
        }
        for bits in [1, 2, 4, 8, 16, 32, 64] {
            s.push_str(&format!("typedef uint8_t vbool{}_t;\n", bits));
        }
        s
    }

    fn read_include(
        &self,
        name: &str,
        this_file: Option<&Path>,
        quoted: bool,
    ) -> Result<(String, PathBuf, bool), String> {
        #[cfg(feature = "cxx")]
        if self.cxx_mode && !quoted {
            if let Some(txt) = crusty_cxx::builtin_cxx_header(name) {
                return Ok((txt.to_string(), PathBuf::from(name), true));
            }
        }
        #[cfg(feature = "cxx")]
        let mapped_name = if self.cxx_mode && !quoted {
            crusty_cxx::map_cxx_std_header(name).unwrap_or(name)
        } else {
            name
        };
        #[cfg(not(feature = "cxx"))]
        let mapped_name = name;
        let name = mapped_name;
        if self.target == crate::backend::Target::X86_64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if matches!(
                base,
                "immintrin.h"
                    | "emmintrin.h"
                    | "xmmintrin.h"
                    | "x86intrin.h"
                    | "smmintrin.h"
                    | "tmmintrin.h"
                    | "pmmintrin.h"
                    | "nmmintrin.h"
                    | "wmmintrin.h"
                    | "amxintrin.h"
                    | "ia32intrin.h"
            ) {
                return Ok((Self::ia32_header_text(), PathBuf::from(base), true));
            }
        }
        if matches!(
            self.target,
            crate::backend::Target::Aarch64 | crate::backend::Target::Arm
        ) {
            let base = name.rsplit('/').next().unwrap_or(name);
            if base == "arm_neon.h" {
                return Ok((Self::neon_header_text(), PathBuf::from(base), true));
            }
        }
        if self.target == crate::backend::Target::RiscV64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if base == "riscv_vector.h" {
                return Ok((Self::rvv_header_text(), PathBuf::from(base), true));
            }
        }
        for (c, sys) in self.include_candidates(name, this_file, quoted) {
            if c.exists() {
                if let Ok(canon) = std::fs::canonicalize(&c) {
                    if self.once_files.contains(&canon) {
                        return Ok((String::new(), c, sys));
                    }
                    if let Some(g) = self.guard_cache.get(&canon) {
                        if self.macros.contains_key(g) {
                            return Ok((String::new(), c, sys));
                        }
                    }
                }
                if let Ok(text) = std::fs::read_to_string(&c) {
                    return Ok((text, c, sys));
                }
            }
        }
        Err(format!("#include: cannot open {}", name))
    }
}

fn detect_include_guard(toks: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < toks.len() && matches!(toks[i], Tok::NL) {
        i += 1;
    }
    // Expect: `#` `ifndef` GUARD `\n`
    if i + 3 >= toks.len() {
        return None;
    }
    if !matches!(&toks[i], Tok::Punct(p) if p == "#") {
        return None;
    }
    if !toks[i + 1].is_ident("ifndef") {
        return None;
    }
    let guard = match &toks[i + 2] {
        Tok::Ident(s) => s.clone(),
        _ => return None,
    };
    if !matches!(toks[i + 3], Tok::NL) {
        return None;
    }
    i += 4;
    while i < toks.len() && matches!(toks[i], Tok::NL) {
        i += 1;
    }
    // Expect: `#` `define` GUARD
    if i + 2 >= toks.len() {
        return None;
    }
    if !matches!(&toks[i], Tok::Punct(p) if p == "#") {
        return None;
    }
    if !toks[i + 1].is_ident("define") {
        return None;
    }
    if !matches!(&toks[i + 2], Tok::Ident(s) if s == &guard) {
        return None;
    }
    // Walk to matching closing `#endif`; must be the last directive in the file.
    let mut depth = 1usize;
    let mut at_bol = false;
    let mut j = i + 3;
    let mut end_idx = None;
    while j < toks.len() {
        match &toks[j] {
            Tok::NL => {
                at_bol = true;
            }
            Tok::EOF => break,
            Tok::Punct(p) if p == "#" && at_bol => {
                at_bol = false;
                if j + 1 < toks.len() {
                    if let Tok::Ident(d) = &toks[j + 1] {
                        match d.as_str() {
                            "if" | "ifdef" | "ifndef" => depth += 1,
                            "endif" => {
                                depth -= 1;
                                if depth == 0 {
                                    end_idx = Some(j + 2);
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {
                at_bol = false;
            }
        }
        j += 1;
    }
    let after = end_idx?;
    for t in &toks[after..] {
        if !matches!(t, Tok::NL | Tok::EOF) {
            return None;
        }
    }
    Some(guard)
}

impl Cpp {
    fn read_include_next(
        &self,
        name: &str,
        this_file: Option<&Path>,
        quoted: bool,
    ) -> Result<(String, PathBuf, bool), String> {
        if self.target == crate::backend::Target::X86_64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if matches!(
                base,
                "immintrin.h"
                    | "emmintrin.h"
                    | "xmmintrin.h"
                    | "x86intrin.h"
                    | "smmintrin.h"
                    | "tmmintrin.h"
                    | "pmmintrin.h"
                    | "nmmintrin.h"
                    | "wmmintrin.h"
                    | "amxintrin.h"
                    | "ia32intrin.h"
            ) {
                return Ok((Self::ia32_header_text(), PathBuf::from(base), true));
            }
        }
        if matches!(
            self.target,
            crate::backend::Target::Aarch64 | crate::backend::Target::Arm
        ) {
            let base = name.rsplit('/').next().unwrap_or(name);
            if base == "arm_neon.h" {
                return Ok((Self::neon_header_text(), PathBuf::from(base), true));
            }
        }
        if self.target == crate::backend::Target::RiscV64 {
            let base = name.rsplit('/').next().unwrap_or(name);
            if base == "riscv_vector.h" {
                return Ok((Self::rvv_header_text(), PathBuf::from(base), true));
            }
        }
        let candidates = self.include_candidates(name, this_file, quoted);
        let cur = this_file.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let mut start = 0usize;
        if let Some(cur) = &cur {
            for (i, (c, _)) in candidates.iter().enumerate() {
                let cc = std::fs::canonicalize(c).unwrap_or_else(|_| c.clone());
                if &cc == cur {
                    start = i + 1;
                    break;
                }
            }
        }
        for (c, sys) in candidates.iter().skip(start) {
            if let Ok(text) = std::fs::read_to_string(c) {
                return Ok((text, c.clone(), *sys));
            }
        }
        Err(format!("#include_next: cannot open {}", name))
    }

    /// `#embed "file"|<file> [prefix(toks)] [suffix(toks)] [if_empty(toks)] [limit(N)]`
    /// (C23). Returns the full replacement token stream.
    fn read_embed(&mut self, arg: &[Tok], this_file: Option<&Path>) -> Result<Vec<Tok>, String> {
        if !self.std_mode.allows(5) {
            return Err("#embed requires C23 or later".into());
        }
        let (name, quoted, mut j) = match arg {
            [Tok::Str(s), ..] => (s.trim_matches('"').to_string(), true, 1usize),
            [Tok::Punct(p), ..] if p == "<" => {
                let mut s = String::new();
                let mut end_idx = arg.len();
                for (idx, t) in arg.iter().enumerate().skip(1) {
                    if *t == Tok::Punct(">".into()) {
                        end_idx = idx;
                        break;
                    }
                    s.push_str(&t.text());
                }
                if end_idx >= arg.len() || s.is_empty() {
                    return Err("#embed: malformed <...> header name".into());
                }
                (s, false, end_idx + 1)
            }
            _ => {
                let expanded = expand(self, &clean(arg.to_vec()), &[]);
                if matches!(expanded.first(), Some(Tok::Str(_)) | Some(Tok::Punct(_)))
                    && expanded != arg
                {
                    return self.read_embed(&expanded, this_file);
                }
                return Err("#embed: expected resource name".into());
            }
        };
        let mut limit: Option<usize> = None;
        let mut prefix: Vec<Tok> = vec![];
        let mut suffix: Vec<Tok> = vec![];
        let mut if_empty: Vec<Tok> = vec![];
        while j < arg.len() {
            let pname = match &arg[j] {
                Tok::Ident(s) => s.clone(),
                _ => {
                    j += 1;
                    continue;
                }
            };
            if !matches!(pname.as_str(), "prefix" | "suffix" | "limit" | "if_empty") {
                return Err(format!("#embed: unknown parameter {}", pname));
            }
            let Some((inner, next_j)) = collect_paren_toks(arg, j + 1) else {
                return Err(format!("#embed: malformed {}(...)", pname));
            };
            match pname.as_str() {
                "prefix" => prefix = clean(inner),
                "suffix" => suffix = clean(inner),
                "if_empty" => if_empty = clean(inner),
                "limit" => {
                    let v = eval_pp_expr(self, &inner, this_file)?;
                    if !v.u && (v.v as i64) < 0 {
                        return Err("#embed: limit must be non-negative".into());
                    }
                    limit = Some(
                        usize::try_from(v.v).map_err(|_| "#embed: limit too large".to_string())?,
                    );
                }
                _ => unreachable!(),
            }
            j = next_j;
        }
        for (c, _) in self.include_candidates(&name, this_file, quoted) {
            if let Ok(mut b) = std::fs::read(&c) {
                if let Some(n) = limit {
                    b.truncate(n);
                }
                if b.is_empty() {
                    return Ok(if_empty);
                }
                let list = b
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let mut out = prefix;
                out.extend(
                    clean(tokenize(&list))
                        .into_iter()
                        .filter(|t| !matches!(t, Tok::EOF)),
                );
                out.extend(suffix);
                return Ok(out);
            }
        }
        Err(format!("#embed: cannot open {}", name))
    }
}

fn paren_balance(toks: &[Tok]) -> i32 {
    let mut d = 0i32;
    for t in toks {
        match t {
            Tok::Punct(p) if p == "(" => d += 1,
            Tok::FuncParen => d += 1,
            Tok::Punct(p) if p == ")" => d = (d - 1).max(0),
            _ => {}
        }
    }
    d
}

fn ends_with_macro(pp: &Cpp, toks: &[Tok]) -> bool {
    for t in toks.iter().rev() {
        match t {
            Tok::Punct(p) if p == " " => continue,
            Tok::Ident(name) => return pp.macros.get(name).is_some_and(|m| m.func),
            _ => return false,
        }
    }
    false
}

/// Replace `__LINE__` / `__FILE__` / `__BASE_FILE__` in a token stream.
fn substitute_builtin(toks: &mut [Tok], line: usize, file: &str, base_file: &str) {
    for t in toks.iter_mut() {
        if let Tok::Ident(n) = t {
            if n == "__LINE__" {
                *t = Tok::Num(line.to_string());
            } else if n == "__FILE__" {
                let esc = file.replace('\\', "\\\\").replace('"', "\\\"");
                *t = Tok::Str(format!("\"{}\"", esc));
            } else if n == "__BASE_FILE__" {
                let esc = base_file.replace('\\', "\\\\").replace('"', "\\\"");
                *t = Tok::Str(format!("\"{}\"", esc));
            }
        }
    }
}

fn ident_of(toks: &[Tok]) -> Option<String> {
    match toks.first() {
        Some(Tok::Ident(s)) => Some(s.clone()),
        _ => None,
    }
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
        let out = pp
            .run("#ifdef FEAT\nyes\n#else\nno\n#endif\n", None)
            .unwrap();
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

    #[test]
    fn audit_cpp_fixes() {
        let mut pp = Cpp::new(vec![]);
        let out = pp.run(
            "#if 0xffffffffffffffffULL > 0 && 0b101 == 5 && 1'000 == 1000 && __has_attribute(__aligned__(16))\nok_if\n#endif\n\
             #if (-9223372036854775807LL - 1) / -1 && (1 << 64) == 0 && !(0 && (1/0))\nok_ovf\n#endif\n\
             #define my_defined 1\n#if my_defined && !defined(my_missing)\nok_def\n#endif\n\
             int c0 = __COUNTER__; int c1 = __COUNTER__;\n\
             #line 77 \"virt.c\"\nint ln = __LINE__; const char *fn = __FILE__;\n",
            None,
        ).unwrap();
        assert!(out.contains("ok_if"), "{}", out);
        assert!(out.contains("ok_ovf"), "{}", out);
        assert!(out.contains("ok_def"), "{}", out);
        assert!(out.contains("0") && out.contains("1"), "{}", out);
        assert!(out.contains("77") && out.contains("\"virt.c\""), "{}", out);

        let mut pp2 = Cpp::new(vec![]);
        assert!(pp2.run("#if 1\nint x;\n", None).is_err());
    }
}
