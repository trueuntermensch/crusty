use super::*;
impl Parser {
    /// Skip GNU declaration attributes/asm labels that may sit between the
    /// type specifier and the declarator, e.g.
    /// `struct S { ... } __attribute__((packed)) var;`.
    /// Parse an inline-asm body: `__asm__ [volatile] ("template"
    /// [: outputs] [: inputs] [: clobbers])`. Returns
    /// (template, outputs, inputs, clobbers).
    /// Assumes the current token is `__asm__`/`__asm`/`asm`.
    pub(super) fn parse_asm_body_full(
        &mut self,
    ) -> Result<
        (
            String,
            Vec<AsmOperand>,
            Vec<AsmOperand>,
            Vec<String>,
            Vec<String>,
        ),
        String,
    > {
        self.advance(); // __asm__/__asm/asm
        let mut is_goto = false;
        while self.is_kw("volatile")
            || self.is_kw("__volatile")
            || self.is_kw("__volatile__")
            || self.is_kw("goto")
            || self.is_kw("inline")
            || self.is_kw("__inline")
            || self.is_kw("__inline__")
        {
            if self.is_kw("goto") {
                is_goto = true;
            }
            self.advance();
        }
        self.expect_punct("(")?;
        let template = match self.advance() {
            Some(Tok::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
            other => {
                return Err(format!(
                    "inline asm: expected string literal template, found {:?}",
                    other
                ))
            }
        };
        let mut outputs: Vec<AsmOperand> = vec![];
        let mut inputs: Vec<AsmOperand> = vec![];
        let mut clobbers: Vec<String> = vec![];
        let mut labels: Vec<String> = vec![];
        let mut section = 0usize;
        while self.is_punct(":") {
            self.advance();
            section += 1;
            let max_sec = if is_goto { 4 } else { 3 };
            if section > max_sec {
                return Err("inline asm: too many ':' sections".into());
            }
            if section == 4 {
                if !self.is_punct(")") {
                    loop {
                        let raw = self.expect_ident()?;
                        labels.push(self.resolve_label(&raw));
                        if self.is_punct(",") {
                            self.advance();
                            continue;
                        }
                        break;
                    }
                }
            } else if section == 3 {
                // clobber list: string literals separated by commas
                while let Some(Tok::Str(_)) = self.cur() {
                    if let Some(Tok::Str(s)) = self.advance() {
                        clobbers.push(String::from_utf8_lossy(&s).into_owned());
                    }
                    if self.is_punct(",") {
                        self.advance();
                        continue;
                    }
                    break;
                }
            } else {
                let list = if section == 1 {
                    &mut outputs
                } else {
                    &mut inputs
                };
                if self.is_punct(":") || self.is_punct(")") {
                    continue;
                }
                loop {
                    let name = if self.is_punct("[") {
                        self.advance();
                        let n = self.expect_ident()?;
                        self.expect_punct("]")?;
                        Some(n)
                    } else {
                        None
                    };
                    let constraint = match self.advance() {
                        Some(Tok::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
                        other => {
                            return Err(format!(
                                "inline asm: expected constraint string, found {:?}",
                                other
                            ))
                        }
                    };
                    self.expect_punct("(")?;
                    let e = self.parse_assign()?;
                    self.expect_punct(")")?;
                    let expr = self.alloc_expr(e);
                    list.push(AsmOperand {
                        constraint,
                        name,
                        expr,
                    });
                    if self.is_punct(",") {
                        self.advance();
                        continue;
                    }
                    break;
                }
            }
        }
        self.expect_punct(")")?;
        Ok((template, outputs, inputs, clobbers, labels))
    }

    pub(super) fn parse_asm_body(&mut self) -> Result<String, String> {
        let (template, outputs, inputs, clobbers, labels) = self.parse_asm_body_full()?;
        if !outputs.is_empty() || !inputs.is_empty() || !clobbers.is_empty() || !labels.is_empty() {
            return Err("inline asm with operands is only allowed inside function bodies".into());
        }
        Ok(template)
    }

    pub(super) fn at_asm_keyword(&self) -> bool {
        if self.is_kw("__asm__") || self.is_kw("__asm") {
            return true;
        }
        if !self.is_kw("asm") {
            return false;
        }
        let mut i = self.pos + 1;
        while let Some(Tok::Ident(q)) = self.toks.get(i) {
            if matches!(
                q.as_str(),
                "volatile"
                    | "__volatile"
                    | "__volatile__"
                    | "inline"
                    | "__inline"
                    | "__inline__"
                    | "goto"
            ) {
                i += 1;
            } else {
                return false;
            }
        }
        matches!(self.toks.get(i), Some(Tok::Punct(p)) if p == "(")
    }
}
