// src/preproc.rs - minimal preprocessor (not full C preprocessor).
//
// Supported (line-based, `#` at line start):
//   #define NAME replacement-list        (object-like macros; recursive)
//   #undef NAME
//   #include "file"  /  #include <file>  (recursive; relative to including file, then include dirs)
//   #ifdef NAME / #ifndef NAME / #else / #endif
//   #ifdef/#ifndef, #elif/#elifdef/#elifndef, #if/#elif <int-const-expr> + `defined(NAME)`, #else, #endif
// `#if`/`#elif` support integer constant expressions + `defined`.
// `#include` search dirs: built-in, plus `-I DIR` / `-IDIR` CLI flags.
// Not yet: function-like macros, `#embed`, `#warning`, `__has_*`, stringize `#`, paste `##`.
//
// Macro names are replaced as whole identifiers, not inside string/char
// literals. Comments are left for the lexer. `#` inside strings is safe
// because we only treat `#` at the start of a line (after whitespace).
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct FnMacro {
    pub params: Vec<String>,
    pub body: String,
    pub varargs: bool,
}

pub struct Preproc {
    macros: HashMap<String, String>,
    fn_macros: HashMap<String, FnMacro>,
    include_dirs: Vec<PathBuf>,
    depth: usize,
}

struct Cond {
    active: bool,   // emitting?
    parent: bool,   // enclosing active?
    taken: bool,    // already took a true branch?
}

impl Preproc {
    pub fn new(include_dirs: Vec<PathBuf>) -> Self {
        let mut macros = HashMap::new();
        macros.insert("__STDC__".into(), "1".into());
        macros.insert("__STDC_VERSION__".into(), "202311L".into());
        macros.insert("__STDC_HOSTED__".into(), "1".into());
        Preproc { macros, fn_macros: HashMap::new(), include_dirs, depth: 0 }
    }

    pub fn run(&mut self, src: &str, this_file: Option<&Path>) -> Result<String, String> {
        let __r = crate::cpp::Cpp::new(self.include_dirs.clone()).run(src, this_file); if std::env::var("DUMP_CPP").is_ok() { if let Ok(ref t)=__r { eprintln!("=== CPP OUT ===\n{}", t); } } return __r;
        self.depth += 1;
        if self.depth > 64 { return Err("#include recursion too deep".into()); }
        let spliced = splice_and_strip_comments(src);
        let out = self.process(&spliced, this_file)?;
        self.depth -= 1;
        Ok(out)
    }

    fn is_active(stack: &[Cond]) -> bool {
        stack.iter().all(|c| c.active)
    }

    fn process(&mut self, src: &str, this_file: Option<&Path>) -> Result<String, String> {
        let mut out = String::new();
        let mut conds: Vec<Cond> = Vec::new();
        for raw_line in src.lines() {
            let trimmed = raw_line.trim_start();
            if let Some(rest) = trimmed.strip_prefix('#') {
                let directive = rest.trim();
                let (name, arg) = match directive.split_once(char::is_whitespace) {
                    Some((n, a)) => (n, a.trim().to_string()),
                    None => (directive, String::new()),
                };
                let active = Self::is_active(&conds);
                match name {
                    "define" if active => {
                        self.do_define(&arg);
                    }
                    "undef" if active => {
                        let name = arg.trim();
                        self.macros.remove(name);
                        self.fn_macros.remove(name);
                    }
                    "ifdef" => {
                        let parent = active;
                        let on = parent && self.macros.contains_key(arg.trim());
                        conds.push(Cond { active: on, parent, taken: on });
                    }
                    "ifndef" => {
                        let parent = active;
                        let on = parent && !self.macros.contains_key(arg.trim());
                        conds.push(Cond { active: on, parent, taken: on });
                    }
                    "if" => {
                        let parent = active;
                        let on = parent && self.eval_if(&arg);
                        conds.push(Cond { active: on, parent, taken: on });
                    }
                    "else" => {
                        if let Some(c) = conds.last_mut() {
                            let was = c.taken;
                            c.active = c.parent && !was;
                            c.taken = true;
                        }
                    }
                    "elif" => {
                        if let Some(c) = conds.last_mut() {
                            let can = c.parent && !c.taken;
                            let on = can && self.eval_if(&arg);
                            c.active = on;
                            if on { c.taken = true; }
                        }
                    }
                    "elifdef" => {
                        if let Some(c) = conds.last_mut() {
                            let can = c.parent && !c.taken;
                            let on = can && self.macros.contains_key(arg.trim());
                            c.active = on;
                            if on { c.taken = true; }
                        }
                    }
                    "elifndef" => {
                        if let Some(c) = conds.last_mut() {
                            let can = c.parent && !c.taken;
                            let on = can && !self.macros.contains_key(arg.trim());
                            c.active = on;
                            if on { c.taken = true; }
                        }
                    }
                    "endif" => { conds.pop(); }
                    "include" if active => {
                        let inc = self.read_include(&arg, this_file)?;
                        let inc_processed = self.run(&inc.0, Some(&inc.1))?;
                        out.push_str(&inc_processed);
                        out.push('\n');
                    }
                    "embed" if active => {
                        let bytes = self.read_embed(&arg, this_file)?;
                        let list = bytes.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
                        out.push_str(&list);
                        out.push('\n');
                    }
                    "warning" if active => { eprintln!("#warning {}", arg); }
                    "line" => { /* line tracking not fully implemented */ }
                    "pragma" => { /* pragmas ignored */ }
                    "error" if active => return Err(format!("#error {}", arg)),
                    _ => {}
                }
                out.push('\n');
                continue;
            }
            if Self::is_active(&conds) {
                out.push_str(&self.expand_line(raw_line));
                out.push('\n');
            } else {
                out.push('\n');
            }
        }
        Ok(out)
    }

    fn eval_if(&self, arg: &str) -> bool {
        // `defined X` must be resolved before X itself is macro-expanded.
        let arg = self.expand_defined(arg);
        let expanded = self.expand_line(&arg);
        let expanded = self.expand_has(&expanded);
        self.eval_const(&expanded).unwrap_or(0) != 0
    }

    /// Replace `defined(NAME)` / `defined NAME` with 1/0.
    fn expand_defined(&self, s: &str) -> String {
        let b = s.as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        let mut last = 0usize;
        while let Some(rel) = s[i..].find("defined") {
            let idx = i + rel;
            let before_ok = idx == 0 || !is_ident(b[idx - 1] as char);
            let after = idx + "defined".len();
            let after_ok = after >= b.len() || !is_ident(b[after] as char);
            if before_ok && after_ok {
                out.push_str(&s[last..idx]);
                let mut j = after;
                while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
                let paren = j < b.len() && b[j] == b'(';
                if paren {
                    j += 1;
                    while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
                }
                let start = j;
                while j < b.len() && is_ident(b[j] as char) { j += 1; }
                let name = &s[start..j];
                if paren {
                    while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
                    if j < b.len() && b[j] == b')' { j += 1; }
                }
                let yes = !name.is_empty()
                    && (self.macros.contains_key(name) || self.fn_macros.contains_key(name));
                out.push_str(if yes { "1" } else { "0" });
                i = j;
                last = j;
            } else {
                i = idx + "defined".len();
            }
        }
        out.push_str(&s[last..]);
        out
    }

    /// `__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`.
    fn expand_has(&self, s: &str) -> String {
        let mut out = s.to_string();
        out = self.expand_has_one(&out, "__has_include", |pp, inner| {
            // `__has_include(<h>)` / `__has_include("h")`
            let inner = inner.trim();
            let arg = if inner.starts_with('<') { format!("<{}>", inner.trim_start_matches('<').trim_end_matches('>')) } else { inner.to_string() };
            pp.read_include(&arg, None).is_ok()
        });
        out = self.expand_has_one(&out, "__has_attribute", |_pp, _| true);
        out = self.expand_has_one(&out, "__has_c_attribute", |_pp, _| true);
        out = self.expand_has_one(&out, "__has_builtin", |_pp, _| false);
        out = self.expand_has_one(&out, "__has_embed", |_pp, _| true);
        out
    }

    fn expand_has_one(&self, s: &str, name: &str, f: impl Fn(&Preproc, &str) -> bool) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(idx) = rest.find(name) {
            out.push_str(&rest[..idx]);
            let after = rest[idx + name.len()..].trim_start();
            if after.starts_with('(') {
                if let Some(close) = find_matching_paren(after, 0) {
                    let inner = &after[1..close];
                    out.push_str(if f(self, inner) { "1" } else { "0" });
                    rest = &after[close + 1..];
                    continue;
                }
            }
            out.push_str(name);
            rest = &rest[idx + name.len()..];
        }
        out.push_str(rest);
        out
    }

    /// Minimal integer constant-expression evaluator for `#if`.
    fn eval_const(&self, s: &str) -> Option<i64> {
        let toks = crate::lexer::Lexer::lex(s).ok()?;
        let mut p = CpToks { toks: &toks, pos: 0, pp: self };
        let v = p.expr_or()?;
        Some(v)
    }

    fn read_include(&self, arg: &str, this_file: Option<&Path>) -> Result<(String, PathBuf), String> {
        let (name, angle) = if let Some(rest) = arg.strip_prefix('<') {
            (rest.trim_end_matches('>').trim().to_string(), true)
        } else if let Some(rest) = arg.strip_prefix('"') {
            (rest.trim_matches('"').to_string(), false)
        } else {
            (arg.trim().to_string(), false)
        };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !angle {
            if let Some(dir) = this_file.and_then(|f| f.parent()) {
                candidates.push(dir.join(&name));
            }
        }
        for d in &self.include_dirs { candidates.push(d.join(&name)); }
        candidates.push(PathBuf::from(&name));
        // standard system include dirs
        candidates.push(PathBuf::from("/usr/include").join(&name));
        candidates.push(PathBuf::from("/usr/local/include").join(&name));
        candidates.push(PathBuf::from("/usr/include/x86_64-linux-gnu").join(&name));
        if let Ok(gcc) = std::fs::read_dir("/usr/lib/gcc") { for e in gcc.flatten() { let vers = e.path(); for sub in ["include","include-fixed"] { let d = vers.join(sub).join(&name); if d.exists() { candidates.push(d); } } if let Ok(vv) = std::fs::read_dir(&vers) { for v in vv.flatten() { for sub in ["include","include-fixed"] { let d = v.path().join(sub).join(&name); if d.exists() { candidates.push(d); } } } } } }
        for c in &candidates {
            if let Ok(text) = fs::read_to_string(c) {
                return Ok((text, c.clone()));
            }
        }
        Err(format!("#include: cannot open {}", name))
    }

    fn read_embed(&self, arg: &str, this_file: Option<&Path>) -> Result<Vec<u8>, String> {
        // `#embed "file"` / `#embed <file>`; extra params (prefix/suffix/limit) ignored.
        let arg = arg.trim();
        let name = if let Some(rest) = arg.strip_prefix('"') {
            rest.split('"').next().unwrap_or("").to_string()
        } else if let Some(rest) = arg.strip_prefix('<') {
            rest.split('>').next().unwrap_or("").to_string()
        } else {
            arg.split_whitespace().next().unwrap_or("").trim_matches('"').to_string()
        };
        let mut candidates: Vec<PathBuf> = vec![];
        if let Some(dir) = this_file.and_then(|p| p.parent()) { candidates.push(dir.join(&name)); }
        candidates.push(PathBuf::from(&name));
        for d in &self.include_dirs { candidates.push(d.join(&name)); }
        for c in candidates {
            if let Ok(bytes) = std::fs::read(&c) { return Ok(bytes); }
        }
        Err(format!("#embed: cannot open {}", name))
    }

    fn do_define(&mut self, arg: &str) {
        let arg = arg.trim_start();
        // object-like or function-like?
        // find name
        let name_end = arg.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(arg.len());
        let name = arg[..name_end].trim().to_string();
        if name.is_empty() { return; }
        let rest = &arg[name_end..];
        if rest.starts_with('(') {
            // function-like: name(params) body
            let close = match find_matching_paren(rest, 0) { Some(i) => i, None => return };
            let params_str = &rest[1..close];
            let body = rest[close + 1..].trim().to_string();
            let mut params = Vec::new();
            let mut varargs = false;
            for p in params_str.split(',') {
                let p = p.trim();
                if p.is_empty() { continue; }
                if p == "..." { varargs = true; continue; }
                // `NAME...` GNU varargs
                if let Some(n) = p.strip_suffix("...") { params.push(n.trim().to_string()); varargs = true; continue; }
                params.push(p.to_string());
            }
            self.fn_macros.insert(name, FnMacro { params, body, varargs });
        } else {
            let value = rest.trim().to_string();
            self.macros.insert(name, if value.is_empty() { "1".into() } else { value });
        }
    }

    /// Replace macros as whole identifiers; recurse to fixpoint.
    fn expand_line(&self, line: &str) -> String {
        let mut cur = line.to_string();
        for _ in 0..32 {
            let next = substitute_all(&cur, &self.macros, &self.fn_macros);
            if next == cur { break; }
            cur = next;
        }
        strip_pragma_op(&cur)
    }
}

fn split_define(arg: &str) -> Option<(String, String)> {
    let arg = arg.trim();
    if arg.is_empty() { return None; }
    match arg.split_once(char::is_whitespace) {
        Some((k, v)) => Some((k.trim().to_string(), v.trim().to_string())),
        None => Some((arg.to_string(), "1".to_string())),
    }
}

fn is_ident_start(c: char) -> bool { c.is_ascii_alphabetic() || c == '_' }
fn is_ident(c: char) -> bool { c.is_ascii_alphanumeric() || c == '_' }

/// Single pass: replace whole-identifier matches not inside string/char,
/// plus function-like macro invocation, `#` stringize, `##` paste.
fn substitute_all(s: &str, macros: &HashMap<String, String>, fn_macros: &HashMap<String, FnMacro>) -> String {
    substitute_all_depth(s, macros, fn_macros, 0)
}

fn substitute_all_depth(s: &str, macros: &HashMap<String, String>, fn_macros: &HashMap<String, FnMacro>, depth: usize) -> String {
    if depth > 64 { return s.to_string(); }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        // string literal
        if c == '"' {
            out.push(c); i += 1;
            while i < b.len() {
                let ch = b[i] as char;
                out.push(ch);
                if ch == '\\' && i + 1 < b.len() { i += 1; out.push(b[i] as char); }
                else if ch == '"' { i += 1; break; }
                i += 1;
            }
            continue;
        }
        // char literal
        if c == '\'' {
            out.push(c); i += 1;
            while i < b.len() {
                let ch = b[i] as char;
                out.push(ch);
                if ch == '\\' && i + 1 < b.len() { i += 1; out.push(b[i] as char); }
                else if ch == '\'' { i += 1; break; }
                i += 1;
            }
            continue;
        }
        // line comment
        if c == '/' && i + 1 < b.len() && b[i + 1] == b'/' {
            out.push_str(&s[i..]);
            return out;
        }
        // block comment
        if c == '/' && i + 1 < b.len() && b[i + 1] == b'*' {
            out.push_str("/*"); i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                out.push(b[i] as char); i += 1;
            }
            if i + 1 < b.len() { out.push_str("*/"); i += 2; }
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            while i < b.len() && is_ident(b[i] as char) { i += 1; }
            let word = &s[start..i];
            // function-like macro invocation?
            if let Some(fm) = fn_macros.get(word) {
                let mut j = i;
                while j < b.len() && (b[j] as char).is_whitespace() { j += 1; }
                if j < b.len() && b[j] == b'(' {
                    if let Some((args, end)) = collect_args(s, j) {
                        let expanded = expand_fn_macro_depth(fm, &args, macros, fn_macros, depth + 1);
                        out.push_str(&expanded);
                        i = end;
                        continue;
                    }
                }
            }
            match macros.get(word) {
                Some(repl) => out.push_str(repl),
                None => out.push_str(word),
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}


/// Recursive-descent integer constant evaluator for `#if`.
struct CpToks<'a> {
    toks: &'a [crate::lexer::Tok],
    pos: usize,
    pp: &'a Preproc,
}

impl<'a> CpToks<'a> {
    fn peek(&self) -> Option<&'a crate::lexer::Tok> { self.toks.get(self.pos) }
    fn eat(&mut self, p: &str) -> bool {
        if matches!(self.peek(), Some(crate::lexer::Tok::Punct(x)) if x == p) { self.pos += 1; true } else { false }
    }
    fn expr_or(&mut self) -> Option<i64> {
        let mut v = self.expr_and()?;
        while self.eat("||") { let r = self.expr_and()?; v = ((v != 0) || (r != 0)) as i64; }
        Some(v)
    }
    fn expr_and(&mut self) -> Option<i64> {
        let mut v = self.expr_bitor()?;
        while self.eat("&&") { let r = self.expr_bitor()?; v = ((v != 0) && (r != 0)) as i64; }
        Some(v)
    }
    fn expr_bitor(&mut self) -> Option<i64> {
        let mut v = self.expr_bitxor()?;
        while self.eat("|") { v |= self.expr_bitxor()?; }
        Some(v)
    }
    fn expr_bitxor(&mut self) -> Option<i64> {
        let mut v = self.expr_bitand()?;
        while self.eat("^") { v ^= self.expr_bitand()?; }
        Some(v)
    }
    fn expr_bitand(&mut self) -> Option<i64> {
        let mut v = self.expr_eq()?;
        while self.eat("&") { v &= self.expr_eq()?; }
        Some(v)
    }
    fn expr_eq(&mut self) -> Option<i64> {
        let mut v = self.expr_rel()?;
        loop {
            if self.eat("==") { v = (v == self.expr_rel()?) as i64; }
            else if self.eat("!=") { v = (v != self.expr_rel()?) as i64; }
            else { return Some(v); }
        }
    }
    fn expr_rel(&mut self) -> Option<i64> {
        let mut v = self.expr_shift()?;
        loop {
            if self.eat("<=") { v = (v <= self.expr_shift()?) as i64; }
            else if self.eat(">=") { v = (v >= self.expr_shift()?) as i64; }
            else if self.eat("<") { v = (v < self.expr_shift()?) as i64; }
            else if self.eat(">") { v = (v > self.expr_shift()?) as i64; }
            else { return Some(v); }
        }
    }
    fn expr_shift(&mut self) -> Option<i64> {
        let mut v = self.expr_add()?;
        loop {
            if self.eat("<<") { v = v.wrapping_shl(self.expr_add()? as u32); }
            else if self.eat(">>") { v = v.wrapping_shr(self.expr_add()? as u32); }
            else { return Some(v); }
        }
    }
    fn expr_add(&mut self) -> Option<i64> {
        let mut v = self.expr_mul()?;
        loop {
            if self.eat("+") { v = v.wrapping_add(self.expr_mul()?); }
            else if self.eat("-") { v = v.wrapping_sub(self.expr_mul()?); }
            else { return Some(v); }
        }
    }
    fn expr_mul(&mut self) -> Option<i64> {
        let mut v = self.expr_unary()?;
        loop {
            if self.eat("*") { v = v.wrapping_mul(self.expr_unary()?); }
            else if self.eat("/") { let d = self.expr_unary()?; if d == 0 { return None; } v = v.wrapping_div(d); }
            else if self.eat("%") { let d = self.expr_unary()?; if d == 0 { return None; } v = v.wrapping_rem(d); }
            else { return Some(v); }
        }
    }
    fn expr_unary(&mut self) -> Option<i64> {
        if self.eat("!") { return Some((self.expr_unary()? == 0) as i64); }
        if self.eat("~") { return Some(!self.expr_unary()?); }
        if self.eat("-") { return Some(self.expr_unary()?.wrapping_neg()); }
        if self.eat("+") { return self.expr_unary(); }
        self.expr_primary()
    }
    fn expr_primary(&mut self) -> Option<i64> {
        match self.peek()?.clone() {
            crate::lexer::Tok::Int(v) => { self.pos += 1; Some(v) }
            crate::lexer::Tok::UInt(v) => { self.pos += 1; Some(v as i64) }
            crate::lexer::Tok::Char(v) => { self.pos += 1; Some(v) }
            crate::lexer::Tok::Ident(name) => {
                self.pos += 1;
                // `defined(NAME)` / `defined NAME`
                if name == "defined" {
                    let paren = self.eat("(");
                    let n = match self.peek()?.clone() {
                        crate::lexer::Tok::Ident(n) => { self.pos += 1; n }
                        _ => return None,
                    };
                    if paren { self.eat(")"); }
                    return Some(self.pp.macros.contains_key(&n) as i64);
                }
                // unknown identifier in #if -> 0 (C rule); already macro-expanded
                Some(0)
            }
            crate::lexer::Tok::Punct(p) if p == "(" => {
                self.pos += 1;
                let v = self.expr_or()?;
                if !self.eat(")") { return None; }
                Some(v)
            }
            _ => None,
        }
    }
}


fn find_matching_paren(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    if open >= b.len() || b[open] != b'(' { return None; }
    let mut depth = 0i32;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => { depth -= 1; if depth == 0 { return Some(i); } }
            b'"' => { i += 1; while i < b.len() && b[i] != b'"' { if b[i] == b'\\' { i += 1; } i += 1; } }
            b'\'' => { i += 1; while i < b.len() && b[i] != b'\'' { if b[i] == b'\\' { i += 1; } i += 1; } }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Collect `(...)` arguments starting at `open`. Returns (args, end_index_after_close).
fn collect_args(s: &str, open: usize) -> Option<(Vec<String>, usize)> {
    let close = find_matching_paren(s, open)?;
    let inner = &s[open + 1..close];
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let b = inner.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        match c {
            '(' => { depth += 1; cur.push(c); }
            ')' => { depth -= 1; cur.push(c); }
            ',' if depth == 0 => { args.push(cur.trim().to_string()); cur.clear(); }
            '"' | '\'' => {
                let q = c; cur.push(c); i += 1;
                while i < b.len() {
                    let ch = b[i] as char; cur.push(ch);
                    if ch == '\\' && i + 1 < b.len() { i += 1; cur.push(b[i] as char); }
                    else if ch == q { i += 1; break; }
                    i += 1;
                }
                continue;
            }
            _ => cur.push(c),
        }
        i += 1;
    }
    if !cur.trim().is_empty() || !args.is_empty() { args.push(cur.trim().to_string()); }
    Some((args, close + 1))
}

fn stringize(s: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() { pending_space = true; continue; }
        if pending_space && !out.is_empty() { out.push(' '); }
        pending_space = false;
        if ch == '\\' || ch == '"' { out.push('\\'); }
        out.push(ch);
    }
    format!("\"{}\"", out)
}

/// Substitute macro params, handle `#` stringize and `##` paste, then recurse.
fn expand_fn_macro(fm: &FnMacro, args: &[String], macros: &HashMap<String, String>, fn_macros: &HashMap<String, FnMacro>) -> String {
    expand_fn_macro_depth(fm, args, macros, fn_macros, 0)
}

fn expand_fn_macro_depth(fm: &FnMacro, args: &[String], macros: &HashMap<String, String>, fn_macros: &HashMap<String, FnMacro>, depth: usize) -> String {
    if depth > 64 { return fm.body.clone(); }
    let mut body = fm.body.clone();
    // Build param -> arg map (varargs -> __VA_ARGS__)
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, name) in fm.params.iter().enumerate() {
        map.insert(name.clone(), args.get(k).cloned().unwrap_or_default());
    }
    if fm.varargs {
        let rest: Vec<String> = args.iter().skip(fm.params.len()).cloned().collect();
        let va = rest.join(", ");
        map.insert("__VA_ARGS__".into(), va.clone());
        // also a named vararg param (GNU `NAME...`) gets the rest
        if let Some(last) = fm.params.last() { if !rest.is_empty() || !args.is_empty() {
            // if last param is the vararg name, append rest
            let base = map.get(last).cloned().unwrap_or_default();
            let combined = if base.is_empty() { va.clone() } else if va.is_empty() { base } else { format!("{}, {}", base, va) };
            map.insert(last.clone(), combined);
        }}
    }
    // C23 __VA_OPT__(...): emit contents iff __VA_ARGS__ non-empty.
    let va_empty = map.get("__VA_ARGS__").map(|s| s.trim().is_empty()).unwrap_or(true);
    body = process_va_opt(&body, va_empty);
    // `##` paste first on raw body pieces, then stringize `#`, then param substitution.
    body = process_paste(&body, &map);
    body = process_stringize(&body, &map);
    // substitute params as whole identifiers
    let sub = substitute_params(&body, &map);
    // recurse into macro expansion
    let mut out = strip_pragma_op(&sub);
    for _ in 0..16 {
        let next = substitute_all_depth(&out, macros, fn_macros, depth + 1);
        if next == out { break; }
        out = next;
    }
    out
}

fn process_paste(body: &str, map: &HashMap<String, String>) -> String {
    // repeatedly reduce `X ## Y` -> `XY` with arg substitution
    let mut cur = body.to_string();
    loop {
        if let Some((pre, post, rest)) = split_paste(&cur) {
            let l = pre.trim_end().to_string();
            let r = post.trim_start().to_string();
            let lv = resolve_param(&l, map);
            let rv = resolve_param(&r, map);
            let merged = format!("{}{}", lv.trim_end(), rv.trim_start());
            cur = format!("{}{}", merged, rest);
        } else { return cur; }
    }
}

fn split_paste(s: &str) -> Option<(String, String, String)> {
    let idx = s.find("##")?;
    // left = token before, right = token after; `rest` = after right token
    let left = &s[..idx];
    let after = &s[idx + 2..];
    // extract right token
    let trimmed = after.trim_start();
    let rtok_len = trimmed.find(|c: char| c.is_whitespace() || c == ')' || c == ',' || c == '#' ).unwrap_or(trimmed.len());
    let right = &trimmed[..rtok_len];
    let rest = &trimmed[rtok_len..];
    let left_owned = left.to_string();
    Some((left_owned, right.to_string(), rest.to_string()))
}

fn process_stringize(body: &str, map: &HashMap<String, String>) -> String {
    let b = body.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'#' && i + 1 < b.len() && b[i + 1] != b'#' {
            // stringize next identifier
            let mut j = i + 1;
            while j < b.len() && (b[j] as char).is_whitespace() { j += 1; }
            let start = j;
            while j < b.len() && is_ident(b[j] as char) { j += 1; }
            let name = &body[start..j];
            let arg = map.get(name).cloned().unwrap_or_else(|| name.to_string());
            out.push_str(&stringize(&arg));
            i = j;
            continue;
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

fn resolve_param(tok: &str, map: &HashMap<String, String>) -> String {
    map.get(tok).cloned().unwrap_or_else(|| tok.to_string())
}

fn substitute_params(body: &str, map: &HashMap<String, String>) -> String {
    let b = body.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c == '"' {
            out.push(c); i += 1;
            while i < b.len() { let ch = b[i] as char; out.push(ch); if ch == '"' { i += 1; break; } i += 1; }
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            while i < b.len() && is_ident(b[i] as char) { i += 1; }
            let word = &body[start..i];
            match map.get(word) { Some(v) => out.push_str(v), None => out.push_str(word) }
            continue;
        }
        out.push(c); i += 1;
    }
    out
}


/// C23 `__VA_OPT__(x)` -> `x` if varargs non-empty, else nothing.
fn process_va_opt(body: &str, va_empty: bool) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(idx) = rest.find("__VA_OPT__") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "__VA_OPT__".len()..];
        let trimmed = after.trim_start();
        if trimmed.starts_with('(') {
            if let Some(close) = find_matching_paren(trimmed, 0) {
                if !va_empty { out.push_str(&trimmed[1..close]); }
                rest = &trimmed[close + 1..];
                continue;
            }
        }
        out.push_str("__VA_OPT__");
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Remove `_Pragma("...")` (no-op).
fn strip_pragma_op(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(idx) = rest.find("_Pragma") {
        out.push_str(&rest[..idx]);
        let after = rest[idx + 7..].trim_start();
        if after.starts_with('(') {
            if let Some(close) = find_matching_paren(after, 0) {
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push_str("_Pragma");
        rest = &rest[idx + 7..];
    }
    out.push_str(rest);
    out
}

/// Line splicing (backslash-newline) then comment removal, preserving newlines.
fn splice_and_strip_comments(src: &str) -> String {
    let mut spliced = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let mut j = i + 1;
            if j < bytes.len() && bytes[j] == b'\r' { j += 1; }
            if j < bytes.len() && bytes[j] == b'\n' { i = j + 1; continue; }
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' { i += 2; continue; }
        }
        spliced.push(bytes[i] as char);
        i += 1;
    }
    let b = spliced.as_bytes();
    let mut out = String::with_capacity(spliced.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c == '"' || c == '\'' {
            let q = c; out.push(c); i += 1;
            while i < b.len() {
                let ch = b[i] as char; out.push(ch);
                if ch == '\\' && i + 1 < b.len() { i += 1; out.push(b[i] as char); }
                else if ch == q { i += 1; break; }
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' { i += 1; }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' { out.push('\n'); }
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}
