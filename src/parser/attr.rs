use super::*;
#[derive(Clone, Default)]
pub(super) struct GnuAttrs {
    pub(super) vector_size: Option<usize>,
    pub(super) packed: bool,
    pub(super) aligned: Option<usize>,
    pub(super) asm_name: Option<String>,
    pub gnu_inline: bool,
    pub weak: bool,
    pub alias: Option<String>,
    pub visibility: Option<String>,
    pub section: Option<String>,
    pub constructor: Option<Option<u32>>,
    pub destructor: Option<Option<u32>>,
    pub always_inline: bool,
    pub noinline: bool,
    pub noreturn: bool,
    pub used: bool,
    pub unused: bool,
    pub deprecated: bool,
    pub warn_unused_result: bool,
    pub transparent_union: bool,
    pub may_alias: bool,
    pub mode: Option<String>,
    pub cleanup: Option<String>,
}

impl GnuAttrs {
    pub(super) fn merge(&mut self, other: GnuAttrs) {
        if let Some(v) = other.vector_size {
            self.vector_size = Some(v);
        }
        self.packed |= other.packed;
        self.gnu_inline |= other.gnu_inline;
        self.weak |= other.weak;
        self.always_inline |= other.always_inline;
        self.noinline |= other.noinline;
        self.noreturn |= other.noreturn;
        self.used |= other.used;
        self.unused |= other.unused;
        self.deprecated |= other.deprecated;
        self.warn_unused_result |= other.warn_unused_result;
        self.transparent_union |= other.transparent_union;
        self.may_alias |= other.may_alias;
        if let Some(a) = other.alias {
            self.alias = Some(a);
        }
        if let Some(v) = other.visibility {
            self.visibility = Some(v);
        }
        if let Some(s) = other.section {
            self.section = Some(s);
        }
        if let Some(c) = other.constructor {
            self.constructor = Some(c);
        }
        if let Some(d) = other.destructor {
            self.destructor = Some(d);
        }
        if let Some(m) = other.mode {
            self.mode = Some(m);
        }
        if let Some(c) = other.cleanup {
            self.cleanup = Some(c);
        }
        if let Some(a) = other.aligned {
            self.aligned = Some(self.aligned.map_or(a, |x| x.max(a)));
        }
        if let Some(s) = other.asm_name {
            self.asm_name = Some(s);
        }
    }
}

impl Parser {
    pub(super) fn parse_attr_str_arg(&mut self) -> Option<String> {
        if !self.is_punct("(") {
            return None;
        }
        self.advance();
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(Tok::Str(b)) = self.cur().cloned() {
            bytes.extend_from_slice(&b);
            self.advance();
        }
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") {
                d2 += 1;
            }
            if self.is_punct(")") {
                d2 -= 1;
            }
            self.advance();
        }
        let s = String::from_utf8_lossy(&bytes).into_owned();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub(super) fn parse_attr_int_arg(&mut self) -> Option<i64> {
        if !self.is_punct("(") {
            return None;
        }
        self.advance();
        let val = if !self.is_punct(")") {
            self.parse_assign()
                .ok()
                .and_then(|e| self.const_eval_ice(&e))
        } else {
            None
        };
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") {
                d2 += 1;
            }
            if self.is_punct(")") {
                d2 -= 1;
            }
            self.advance();
        }
        val
    }

    pub(super) fn skip_attr_parens(&mut self) {
        if !self.is_punct("(") {
            return;
        }
        self.advance();
        let mut d2 = 1i32;
        while !self.at_end() && d2 > 0 {
            if self.is_punct("(") {
                d2 += 1;
            }
            if self.is_punct(")") {
                d2 -= 1;
            }
            self.advance();
        }
    }

    pub(super) fn parse_single_attr_item(&mut self, cname: &str, out: &mut GnuAttrs) -> bool {
        match cname {
            "packed" => {
                out.packed = true;
                self.advance();
                true
            }
            "gnu_inline" => {
                out.gnu_inline = true;
                self.advance();
                true
            }
            "weak" => {
                out.weak = true;
                self.advance();
                true
            }
            "always_inline" => {
                out.always_inline = true;
                self.advance();
                true
            }
            "noinline" => {
                out.noinline = true;
                self.advance();
                true
            }
            "noreturn" | "Noreturn" => {
                out.noreturn = true;
                self.advance();
                true
            }
            "used" => {
                out.used = true;
                self.advance();
                true
            }
            "unused" | "maybe_unused" => {
                out.unused = true;
                self.advance();
                true
            }
            "deprecated" => {
                out.deprecated = true;
                self.advance();
                self.skip_attr_parens();
                true
            }
            "warn_unused_result" | "nodiscard" => {
                out.warn_unused_result = true;
                self.advance();
                self.skip_attr_parens();
                true
            }
            "transparent_union" => {
                out.transparent_union = true;
                self.advance();
                true
            }
            "may_alias" => {
                out.may_alias = true;
                self.advance();
                true
            }
            "fallthrough" => {
                self.advance();
                true
            }
            "alias" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() {
                    out.alias = Some(s);
                }
                true
            }
            "visibility" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() {
                    out.visibility = Some(s);
                }
                true
            }
            "section" => {
                self.advance();
                if let Some(s) = self.parse_attr_str_arg() {
                    out.section = Some(s);
                }
                true
            }
            "constructor" => {
                self.advance();
                let prio = if self.is_punct("(") {
                    self.parse_attr_int_arg().map(|v| v.max(0) as u32)
                } else {
                    None
                };
                out.constructor = Some(prio);
                true
            }
            "destructor" => {
                self.advance();
                let prio = if self.is_punct("(") {
                    self.parse_attr_int_arg().map(|v| v.max(0) as u32)
                } else {
                    None
                };
                out.destructor = Some(prio);
                true
            }
            "mode" => {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    if let Some(Tok::Ident(m)) = self.cur().cloned() {
                        out.mode = Some(m.trim_matches('_').to_string());
                    }
                    let mut d2 = 1i32;
                    while !self.at_end() && d2 > 0 {
                        if self.is_punct("(") {
                            d2 += 1;
                        }
                        if self.is_punct(")") {
                            d2 -= 1;
                        }
                        self.advance();
                    }
                }
                true
            }
            "cleanup" => {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    if let Some(Tok::Ident(f)) = self.cur().cloned() {
                        out.cleanup = Some(f);
                    }
                    let mut d2 = 1i32;
                    while !self.at_end() && d2 > 0 {
                        if self.is_punct("(") {
                            d2 += 1;
                        }
                        if self.is_punct(")") {
                            d2 -= 1;
                        }
                        self.advance();
                    }
                }
                true
            }
            "aligned" => {
                self.advance();
                if self.is_punct("(") {
                    if let Some(v) = self.parse_attr_int_arg() {
                        let a = v.max(0) as usize;
                        if a.is_power_of_two() && a > 0 {
                            out.aligned = Some(out.aligned.map_or(a, |x| x.max(a)));
                        }
                    }
                } else {
                    out.aligned = Some(out.aligned.map_or(16, |x| x.max(16)));
                }
                true
            }
            "vector_size" => {
                self.advance();
                if let Some(v) = self.parse_attr_int_arg() {
                    out.vector_size = Some(v.max(0) as usize);
                    self.pending_vector = out.vector_size;
                }
                true
            }
            "format" | "nonnull" | "malloc" | "pure" | "const" | "cold" | "hot"
            | "returns_twice" | "nothrow" | "leaf" | "artificial" | "format_arg" | "alloc_size"
            | "sentinel" | "flatten" => {
                self.advance();
                self.skip_attr_parens();
                true
            }
            _ => false,
        }
    }

    pub(super) fn parse_gnu_attrs(&mut self) -> Result<GnuAttrs, String> {
        let mut out = GnuAttrs::default();
        loop {
            if self.is_kw("__attribute__") || self.is_kw("__attribute") {
                self.advance();
                if self.is_punct("(") {
                    let mut depth = 0i32;
                    while !self.at_end() {
                        if depth == 2 {
                            if let Some(Tok::Ident(id)) = self.cur().cloned() {
                                let cname = id.trim_matches('_');
                                if self.parse_single_attr_item(cname, &mut out) {
                                    continue;
                                }
                            }
                        }
                        if self.is_punct("(") {
                            depth += 1;
                        }
                        if self.is_punct(")") {
                            depth -= 1;
                            self.advance();
                            if depth == 0 {
                                break;
                            }
                            continue;
                        }
                        self.advance();
                    }
                } else {
                    self.skip_parens()?;
                }
            } else if self.parse_c23_attr_into(&mut out)? {
                continue;
            } else if self.is_kw("__asm__") || self.is_kw("__asm") || self.is_kw("asm") {
                self.advance();
                if self.is_punct("(") {
                    self.advance();
                    let mut bytes: Vec<u8> = Vec::new();
                    let mut saw_str = false;
                    while let Some(Tok::Str(b)) = self.cur().cloned() {
                        saw_str = true;
                        bytes.extend_from_slice(&b);
                        self.advance();
                    }
                    let mut d = 1i32;
                    while !self.at_end() && d > 0 {
                        if self.is_punct("(") {
                            d += 1;
                        }
                        if self.is_punct(")") {
                            d -= 1;
                        }
                        self.advance();
                    }
                    if saw_str {
                        let s = String::from_utf8_lossy(&bytes).into_owned();
                        if !s.is_empty() {
                            out.asm_name = Some(s);
                        }
                    }
                }
            } else if self.is_kw("__extension__") {
                self.advance();
            } else {
                break;
            }
        }
        Ok(out)
    }

    pub(super) fn wrap_vector(&mut self, ty: Type) -> Result<Type, String> {
        if let Some(bytes) = self.pending_vector.take() {
            let esz = self.type_size(&ty);
            if esz == 0 || bytes == 0 || bytes % esz != 0 {
                return Err(format!(
                    "vector_size({}) is not a multiple of the element size",
                    bytes
                ));
            }
            return Ok(Type::Vector(Rc::new(ty), bytes / esz));
        }
        Ok(ty)
    }

    pub(super) fn parse_c23_attr_into(&mut self, out: &mut GnuAttrs) -> Result<bool, String> {
        if self.is_punct("[")
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "[")
        {
            self.require_std(5, "[[...]] attributes")?;
            self.advance();
            self.advance();
            while !self.at_end() {
                if self.is_punct("]")
                    && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "]")
                {
                    self.advance();
                    self.advance();
                    break;
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                if let Some(Tok::Ident(id)) = self.cur().cloned() {
                    if self.toks.get(self.pos + 1) == Some(&Tok::Punct("::".into())) {
                        let ns = id.trim_matches('_');
                        self.advance(); // ns
                        self.advance(); // ::
                        if let Some(Tok::Ident(attr)) = self.cur().cloned() {
                            if ns == "gnu" {
                                let cname = attr.trim_matches('_');
                                if !self.parse_single_attr_item(cname, out) {
                                    self.advance();
                                    self.skip_attr_parens();
                                }
                            } else {
                                self.advance();
                                self.skip_attr_parens();
                            }
                        }
                        continue;
                    }
                    let cname = id.trim_matches('_');
                    if !self.parse_single_attr_item(cname, out) {
                        self.advance();
                        self.skip_attr_parens();
                    }
                    continue;
                }
                if self.is_punct("[") {
                    self.advance();
                    continue;
                }
                self.advance();
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
