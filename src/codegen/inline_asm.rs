use super::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum AsmKind {
    Reg,
    RegPair,
    XmmReg,
    X87,
    Mem,
    Imm,
}

#[derive(Clone)]
pub(super) struct AsmConstr {
    early: bool,
    inout: bool,
    letters: Vec<char>,
    matching: Option<usize>,
    cc: Option<String>,
}

#[derive(Clone)]
pub(super) struct AsmOpnd {
    kind: AsmKind,
    reg: Option<String>,
    text: String,
    imm: Option<i128>,
    ty: Type,
    ty_size: usize,
    early: bool,
    inout: bool,
    matching: Option<usize>,
}

pub(super) fn parse_asm_constr(s: &str) -> AsmConstr {
    let mut early = false;
    let mut inout = false;
    let mut letters = Vec::new();
    let mut digits = String::new();
    let mut cc = None;
    let rest = if let Some(idx) = s.find("@cc") {
        let cond = s[idx + 3..].trim();
        if !cond.is_empty() {
            cc = Some(cond.to_string());
        }
        &s[..idx]
    } else {
        s
    };
    for ch in rest.chars() {
        match ch {
            '&' => early = true,
            '+' => inout = true,
            '=' | '%' | '~' | ' ' | '\t' => {}
            c if c.is_ascii_digit() => digits.push(c),
            c => letters.push(c),
        }
    }
    let matching = if digits.is_empty() {
        None
    } else {
        digits.parse::<usize>().ok()
    };
    AsmConstr {
        early,
        inout,
        letters,
        matching,
        cc,
    }
}

pub(super) fn asm_pool_take(
    pool: &mut Vec<String>,
    used: &mut HashSet<String>,
) -> Result<String, String> {
    while !pool.is_empty() {
        let r = pool.remove(0);
        if used.contains(&r) {
            continue;
        }
        used.insert(r.clone());
        return Ok(r);
    }
    Err("inline asm: not enough registers for operands".into())
}

pub(super) fn asm_sym_lvalue(target: Target, parser: &Parser, e: &Expr) -> Option<(String, i64)> {
    match e {
        Expr::Ident(sym) => {
            let s = &parser.syms[*sym];
            if s.is_global || s.is_func {
                let name = s.asm_name.clone().unwrap_or_else(|| s.name.clone());
                Some((name, 0))
            } else {
                None
            }
        }
        Expr::Field(base, fname) => {
            let base = parser.expr_ref(*base);
            let (name, off) = asm_sym_lvalue(target, parser, base)?;
            let bty = parser.expr_type(base);
            let foff = parser.field_offset(&bty, fname) as i64;
            Some((name, off + foff))
        }
        Expr::PtrField(base, fname) => {
            let base = parser.expr_ref(*base);
            let (name, off) = asm_sym_imm_pair(target, parser, base)?;
            let bty = match parser.expr_type(base) {
                Type::Ptr(inner) => (*inner).clone(),
                other => other,
            };
            let foff = parser.field_offset(&bty, fname) as i64;
            Some((name, off + foff))
        }
        Expr::Index(arr, idx) => {
            let arr = parser.expr_ref(*arr);
            let idx = parser.expr_ref(*idx);
            let (name, off) = asm_sym_lvalue(target, parser, arr)?;
            let i = parser.const_eval_ice(idx)?;
            let aty = parser.expr_type(arr);
            let esz = match aty {
                Type::Array(elem, _) | Type::Ptr(elem) => {
                    crate::ast::type_size_for(target, &elem) as i64
                }
                _ => return None,
            };
            Some((name, off + i * esz))
        }
        Expr::UnaryOp(UnOp::Deref, inner) => {
            asm_sym_imm_pair(target, parser, parser.expr_ref(*inner))
        }
        Expr::Qual(_, inner) => asm_sym_lvalue(target, parser, parser.expr_ref(*inner)),
        Expr::Cast(to, inner) if matches!(parser.ty(*to), Type::Ptr(_)) => {
            asm_sym_lvalue(target, parser, parser.expr_ref(*inner))
        }
        _ => None,
    }
}

pub(super) fn asm_sym_imm_pair(target: Target, parser: &Parser, e: &Expr) -> Option<(String, i64)> {
    match e {
        Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
            asm_sym_imm_pair(target, parser, parser.expr_ref(*inner))
        }
        Expr::UnaryOp(UnOp::Addr, inner) => asm_sym_lvalue(target, parser, parser.expr_ref(*inner)),
        Expr::Ident(sym) => {
            let s = &parser.syms[*sym];
            if (s.is_global || s.is_func)
                && matches!(parser.ty(s.ty), Type::Array(..) | Type::Func { .. })
            {
                let name = s.asm_name.clone().unwrap_or_else(|| s.name.clone());
                Some((name, 0))
            } else {
                None
            }
        }
        Expr::Field(base, fname) => {
            let base = parser.expr_ref(*base);
            if matches!(parser.expr_type(e), Type::Array(..)) {
                let (name, off) = asm_sym_lvalue(target, parser, base)?;
                let bty = parser.expr_type(base);
                let foff = parser.field_offset(&bty, fname) as i64;
                Some((name, off + foff))
            } else {
                None
            }
        }
        Expr::BinOp(BinOp::Add, l, r) => {
            let l = parser.expr_ref(*l);
            let r = parser.expr_ref(*r);
            if let Some((n, off)) = asm_sym_imm_pair(target, parser, l) {
                if let Some(d) = parser.const_eval_ice(r) {
                    return Some((n, off + d));
                }
            }
            if let Some((n, off)) = asm_sym_imm_pair(target, parser, r) {
                if let Some(d) = parser.const_eval_ice(l) {
                    return Some((n, off + d));
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) fn asm_sym_imm(target: Target, parser: &Parser, e: &Expr) -> Option<String> {
    let (name, off) = asm_sym_imm_pair(target, parser, e)?;
    if off == 0 {
        Some(name)
    } else if off > 0 {
        Some(format!("{}+{}", name, off))
    } else {
        Some(format!("{}{}", name, off))
    }
}

fn unwrap_asm_str_lit(parser: &Parser, e: &Expr) -> Option<Vec<u8>> {
    match e {
        Expr::Str(s) => Some(s.clone()),
        Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
            unwrap_asm_str_lit(parser, parser.expr_ref(*inner))
        }
        _ => None,
    }
}

impl<'a> CodeGen<'a> {
    pub(super) fn asm_choose_opnd(
        &mut self,
        op: &AsmOperand,
        is_output: bool,
        c: &AsmConstr,
        gp_pool: &mut Vec<String>,
        xmm_pool: &mut Vec<String>,
        used: &mut HashSet<String>,
        scratch_pool: &mut Vec<String>,
    ) -> Result<AsmOpnd, String> {
        let target = self.target;
        let parser = self.parser;
        let b = self.b.as_ref();
        let ty = parser.expr_type(parser.expr_ref(op.expr));
        let ty_size = crate::ast::type_size_for(target, &ty);
        let imm_val = if is_output {
            None
        } else {
            parser
                .const_eval_ice(parser.expr_ref(op.expr))
                .map(|v| v as i128)
        };
        if c.cc.is_some() {
            let reg = if target == Target::X86 { "eax" } else { "rax" }.to_string();
            let text = b.asm_gp_name(&reg, ty_size, None);
            return Ok(AsmOpnd {
                kind: AsmKind::Reg,
                reg: Some(reg),
                text,
                imm: None,
                ty,
                ty_size,
                early: c.early,
                inout: false,
                matching: None,
            });
        }
        if c.matching.is_some() {
            return Err("inline asm: matching constraint cannot be used for this operand".into());
        }
        if let Expr::Ident(sym) = parser.expr_ref(op.expr) {
            if let Some(reg_name) = parser.syms[*sym].asm_name.as_deref() {
                if c.letters
                    .iter()
                    .any(|ch| matches!(ch, 'r' | 'q' | 'l' | 'g'))
                {
                    let root = b.asm_canonical_reg(reg_name);
                    gp_pool.retain(|r| b.asm_canonical_reg(r) != root);
                    scratch_pool.retain(|r| b.asm_canonical_reg(r) != root);
                    used.insert(root.clone());
                    let text = b.asm_gp_name(&root, ty_size, None);
                    return Ok(AsmOpnd {
                        kind: AsmKind::Reg,
                        reg: Some(root),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
            }
        }
        for &ch in &c.letters {
            match ch {
                'r' | 'l' | 'R' | 'X' | 'q' | 'p' => {
                    let r = asm_pool_take(gp_pool, used)?;
                    let text = b.asm_gp_name(&r, ty_size, None);
                    return Ok(AsmOpnd {
                        kind: AsmKind::Reg,
                        reg: Some(r),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                'a' | 'b' | 'c' | 'd' | 'S' | 'D'
                    if matches!(target, Target::X86_64 | Target::X86) =>
                {
                    let root = match (target, ch) {
                        (Target::X86_64, 'a') => "rax",
                        (Target::X86_64, 'b') => "rbx",
                        (Target::X86_64, 'c') => "rcx",
                        (Target::X86_64, 'd') => "rdx",
                        (Target::X86_64, 'S') => "rsi",
                        (Target::X86_64, 'D') => "rdi",
                        (Target::X86, 'a') => "eax",
                        (Target::X86, 'b') => "ebx",
                        (Target::X86, 'c') => "ecx",
                        (Target::X86, 'd') => "edx",
                        (Target::X86, 'S') => "esi",
                        (Target::X86, 'D') => "edi",
                        _ => unreachable!(),
                    }
                    .to_string();
                    if is_output && used.contains(&root) {
                        return Err(format!(
                            "inline asm: register constraint \"{}\" conflicts with another operand",
                            ch
                        ));
                    }
                    gp_pool.retain(|r| b.asm_canonical_reg(r) != root);
                    used.insert(root.clone());
                    let text = b.asm_gp_name(&root, ty_size, None);
                    return Ok(AsmOpnd {
                        kind: AsmKind::Reg,
                        reg: Some(root),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                't' | 'u' | 'f' if target == Target::X86_64 => {
                    let r = if ch == 'u' { "st(1)" } else { "st(0)" };
                    return Ok(AsmOpnd {
                        kind: AsmKind::X87,
                        reg: Some(r.to_string()),
                        text: if ch == 'u' { "%st(1)" } else { "%st" }.to_string(),
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                'x' | 'y' | 'Y' | 'w' | 'v' | 'f' => {
                    if xmm_pool.is_empty() {
                        return Err(
                            "inline asm: SSE/FP register constraint unsupported on this target"
                                .into(),
                        );
                    }
                    let r = asm_pool_take(xmm_pool, used)?;
                    let text = if target == Target::X86_64 {
                        format!("%{}", r)
                    } else {
                        r.clone()
                    };
                    return Ok(AsmOpnd {
                        kind: AsmKind::XmmReg,
                        reg: Some(r),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                'm' | 'o' | 'V' => {
                    let scr = if !scratch_pool.is_empty() {
                        scratch_pool.remove(0)
                    } else {
                        gp_pool
                            .pop()
                            .ok_or_else(|| "inline asm: too many memory operands".to_string())?
                    };
                    used.insert(b.asm_canonical_reg(&scr));
                    let text = b.asm_mem_text(&scr);
                    return Ok(AsmOpnd {
                        kind: AsmKind::Mem,
                        reg: Some(scr),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                cc @ ('i' | 'n' | 'I' | 'J' | 'K' | 'L' | 'M' | 'N' | 'O' | 'P') => {
                    if is_output {
                        continue;
                    }
                    match imm_val {
                        Some(v) => {
                            let in_range = match cc {
                                'I' => (0..=31).contains(&v),
                                'J' => (0..=63).contains(&v),
                                'K' | 'O' => (-128..=127).contains(&v),
                                'M' => (0..=3).contains(&v),
                                'N' => (0..=255).contains(&v),
                                _ => true,
                            };
                            if !in_range {
                                continue;
                            }
                            let text = b.asm_imm_text(v);
                            return Ok(AsmOpnd {
                                kind: AsmKind::Imm,
                                reg: None,
                                text,
                                imm: Some(v),
                                ty,
                                ty_size,
                                early: c.early,
                                inout: c.inout,
                                matching: None,
                            });
                        }
                        None => {
                            if let Some(sym_text) =
                                asm_sym_imm(target, parser, parser.expr_ref(op.expr))
                            {
                                return Ok(AsmOpnd {
                                    kind: AsmKind::Imm,
                                    reg: None,
                                    text: format!("${}", sym_text),
                                    imm: None,
                                    ty,
                                    ty_size,
                                    early: c.early,
                                    inout: c.inout,
                                    matching: None,
                                });
                            }
                            if let Some(bytes) =
                                unwrap_asm_str_lit(parser, parser.expr_ref(op.expr))
                            {
                                let label = self.gen_str(&bytes);
                                return Ok(AsmOpnd {
                                    kind: AsmKind::Imm,
                                    reg: None,
                                    text: format!("${}", label),
                                    imm: None,
                                    ty,
                                    ty_size,
                                    early: c.early,
                                    inout: c.inout,
                                    matching: None,
                                });
                            }
                            if op.constraint.chars().any(|x| {
                                matches!(
                                    x,
                                    'r' | 'l'
                                        | 'q'
                                        | 'm'
                                        | 'o'
                                        | 'V'
                                        | 'g'
                                        | 'G'
                                        | 'a'
                                        | 'b'
                                        | 'c'
                                        | 'd'
                                        | 'S'
                                        | 'D'
                                        | 'x'
                                        | 'v'
                                        | 'y'
                                        | 'w'
                                        | 'f'
                                        | 'p'
                                )
                            }) {
                                continue;
                            }
                            let extra = match parser.expr_ref(op.expr) {
                                Expr::Ident(id) => format!("sym={}", parser.syms[*id].name),
                                other => format!("{:?}", other),
                            };
                            return Err(format!(
                                "inline asm: constraint \"{}\" requires a constant expression ({})",
                                op.constraint, extra
                            ));
                        }
                    }
                }
                'g' | 'G' => {
                    if !is_output {
                        if let Some(v) = imm_val {
                            let text = b.asm_imm_text(v);
                            return Ok(AsmOpnd {
                                kind: AsmKind::Imm,
                                reg: None,
                                text,
                                imm: Some(v),
                                ty,
                                ty_size,
                                early: c.early,
                                inout: c.inout,
                                matching: None,
                            });
                        }
                    }
                    let r = asm_pool_take(gp_pool, used)?;
                    let text = b.asm_gp_name(&r, ty_size, None);
                    return Ok(AsmOpnd {
                        kind: AsmKind::Reg,
                        reg: Some(r),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                'A' if matches!(target, Target::X86_64 | Target::X86) => {
                    if target == Target::X86 && ty_size > 8 {
                        return Err(
                            "inline asm: 'A' constraint supports at most 64-bit operands on x86"
                                .into(),
                        );
                    }
                    let (lo, hi) = if target == Target::X86_64 {
                        ("rax", "rdx")
                    } else {
                        ("eax", "edx")
                    };
                    let lo_s = lo.to_string();
                    let hi_s = hi.to_string();
                    if is_output && (used.contains(&lo_s) || used.contains(&hi_s)) {
                        return Err(
                            "inline asm: 'A' (register pair) conflict with another operand".into(),
                        );
                    }
                    for r in [&lo_s, &hi_s] {
                        gp_pool.retain(|x| b.asm_canonical_reg(x) != b.asm_canonical_reg(r));
                        scratch_pool.retain(|x| b.asm_canonical_reg(x) != b.asm_canonical_reg(r));
                        used.insert(r.clone());
                    }
                    let text = b.asm_gp_name(lo, ty_size, None);
                    return Ok(AsmOpnd {
                        kind: AsmKind::RegPair,
                        reg: Some(lo_s),
                        text,
                        imm: None,
                        ty,
                        ty_size,
                        early: c.early,
                        inout: c.inout,
                        matching: None,
                    });
                }
                _ => continue,
            }
        }
        Err(format!(
            "inline asm: no usable constraint in \"{}\"",
            op.constraint
        ))
    }
}

pub(super) fn asm_render_operand(
    target: Target,
    b: &dyn Backend,
    o: &AsmOpnd,
    modc: Option<char>,
) -> Result<String, String> {
    match modc {
        Some('c') => match o.imm {
            Some(v) => Ok(v.to_string()),
            None if o.kind == AsmKind::Imm => {
                Ok(o.text.strip_prefix('$').unwrap_or(&o.text).to_string())
            }
            None => Err("inline asm: '%c' modifier requires an immediate operand".into()),
        },
        Some('n') => match o.imm {
            Some(v) => Ok((-v).to_string()),
            None => Err("inline asm: '%n' modifier requires an immediate operand".into()),
        },
        Some('z') => {
            let suffix = match o.ty_size {
                1 => 'b',
                2 => 'w',
                4 => 'l',
                _ => 'q',
            };
            Ok(suffix.to_string())
        }
        Some('a') if o.kind == AsmKind::Mem => Ok(o.text.clone()),
        Some('a') if o.kind == AsmKind::Reg => Ok(format!("({})", o.text)),
        Some('a') if o.kind == AsmKind::Imm => {
            let s = o.text.strip_prefix('$').unwrap_or(&o.text);
            if target == Target::X86_64 {
                Ok(format!("{}(%rip)", s))
            } else {
                Ok(s.to_string())
            }
        }
        Some(m @ ('b' | 'h' | 'w' | 'k' | 'q'))
            if matches!(o.kind, AsmKind::Reg | AsmKind::RegPair) =>
        {
            Ok(b.asm_gp_name(o.reg.as_deref().unwrap_or_default(), o.ty_size, Some(m)))
        }
        Some('w') | Some('x') if target == Target::Aarch64 && o.kind == AsmKind::Reg => {
            Ok(b.asm_gp_name(o.reg.as_deref().unwrap_or_default(), o.ty_size, modc))
        }
        _ => Ok(o.text.clone()),
    }
}

impl<'a> CodeGen<'a> {
    pub(super) fn gen_asm_temp(&mut self, kind: AsmKind, e: &Expr, ty: &Type) -> usize {
        match kind {
            AsmKind::Imm => unreachable!(),
            AsmKind::Mem => {
                self.eval_lvalue(e);
                self.push();
                self.sp_off
            }
            AsmKind::Reg | AsmKind::X87 => {
                self.eval(e);
                self.push();
                self.sp_off
            }
            AsmKind::RegPair => {
                if self.target == Target::X86_64 && is_wide_type(ty) {
                    // Wide values are addressed by acc; copy both halves to
                    // a contiguous 16-byte stack temp.
                    self.eval(e);
                    self.b.emit("subq $16, %rsp".into());
                    self.b.emit("movq %rax, %r11".into());
                    self.b.emit("movq (%r11), %r10".into());
                    self.b.emit("movq %r10, (%rsp)".into());
                    self.b.emit("movq 8(%r11), %r10".into());
                    self.b.emit("movq %r10, 8(%rsp)".into());
                    self.sp_off += 16;
                    self.sp_off
                } else {
                    self.eval(e);
                    self.push();
                    self.sp_off
                }
            }
            AsmKind::XmmReg => {
                if matches!(ty, Type::Vector(..)) {
                    if self.target != Target::X86_64 {
                        self.error = Some("inline asm: vector register constraint is not supported on this target".into());
                        return self.sp_off;
                    }
                    self.eval(e);
                    self.b.emit("subq $16, %rsp".into());
                    self.sp_off += 16;
                    self.b.emit("movups %xmm0, (%rsp)".into());
                    self.sp_off
                } else {
                    self.eval(e);
                    self.push();
                    self.sp_off
                }
            }
        }
    }

    /// Store the value in acc to an inline-asm output lvalue.
    pub(super) fn gen_asm_store_output(&mut self, op: &AsmOperand, ety: &Type) {
        if let Expr::Ident(sym) = self.parser.expr_ref(op.expr) {
            self.store_var(*sym, ety);
        } else {
            self.push();
            self.eval_lvalue(self.parser.expr_ref(op.expr));
            self.pop_second();
            self.b.store_ind(ety);
        }
    }

    /// Extended inline asm: allocate registers/memory/immediates for
    /// operands per their constraints, emit the template with operand
    /// substitution, store register outputs back to their lvalues.
    pub(super) fn gen_inline_asm_ext(
        &mut self,
        template: &str,
        outputs: &[AsmOperand],
        inputs: &[AsmOperand],
        clobbers: &[String],
        labels: &[String],
    ) {
        if let Err(e) = self.gen_inline_asm_ext_inner(template, outputs, inputs, clobbers, labels) {
            self.error = Some(e);
        }
    }

    pub(super) fn gen_inline_asm_ext_inner(
        &mut self,
        template: &str,
        outputs: &[AsmOperand],
        inputs: &[AsmOperand],
        clobbers: &[String],
        labels: &[String],
    ) -> Result<(), String> {
        let sp_before = self.sp_off;
        let (gp_pool_all, xmm_pool_all, scratch_all): (Vec<&str>, Vec<&str>, Vec<&str>) =
            match self.target {
                Target::X86_64 => (
                    vec![
                        "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
                        "r15", "rbx",
                    ],
                    vec![
                        "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
                    ],
                    vec!["r10"],
                ),
                Target::Aarch64 => (
                    vec![
                        "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x9", "x10", "x11", "x12", "x13",
                        "x14", "x15",
                    ],
                    vec!["v0", "v1", "v2", "v3", "v4", "v5", "v6", "v7"],
                    vec!["x16", "x17"],
                ),
                Target::X86 => (vec!["ecx", "edx", "esi", "edi"], vec![], vec!["esi", "edi"]),
                Target::Arm => (vec!["r1", "r2", "r3"], vec![], vec!["r12"]),
                Target::RiscV64 => (
                    vec!["a1", "a2", "a3", "a4", "a5", "t0", "t2"],
                    vec!["fa0", "fa1", "fa2", "fa3", "fa4", "fa5", "fa6", "fa7"],
                    vec!["t1"],
                ),
                Target::LoongArch64 => (
                    vec!["$a1", "$a2", "$a3", "$a4", "$a5", "$t0", "$t2"],
                    vec![
                        "$fa0", "$fa1", "$fa2", "$fa3", "$fa4", "$fa5", "$fa6", "$fa7",
                    ],
                    vec!["$t1"],
                ),
                Target::Ppc64 => (
                    vec!["4", "5", "6", "7", "8", "9", "10"],
                    vec!["1", "2", "3", "4", "5", "6", "7", "8"],
                    vec!["12"],
                ),
            };
        let clobber_set: HashSet<String> = clobbers
            .iter()
            .map(|c| self.b.asm_canonical_reg(c))
            .collect();
        let mut gp_pool: Vec<String> = gp_pool_all
            .iter()
            .map(|s| s.to_string())
            .filter(|r| !clobber_set.contains(&self.b.asm_canonical_reg(r)))
            .collect();
        let mut xmm_pool: Vec<String> = xmm_pool_all
            .iter()
            .map(|s| s.to_string())
            .filter(|r| !clobber_set.contains(&self.b.asm_canonical_reg(r)))
            .collect();
        let mut scratch_pool: Vec<String> = scratch_all.iter().map(|s| s.to_string()).collect();
        let mut used_regs: HashSet<String> = HashSet::new();
        let out_constrs: Vec<AsmConstr> = outputs
            .iter()
            .map(|o| parse_asm_constr(&o.constraint))
            .collect();
        let in_constrs: Vec<AsmConstr> = inputs
            .iter()
            .map(|o| parse_asm_constr(&o.constraint))
            .collect();

        // Allocate outputs first (early-clobber ones first), then inputs.
        let mut out_slots: Vec<Option<AsmOpnd>> = vec![None; outputs.len()];
        let mut order: Vec<usize> = (0..outputs.len())
            .filter(|&i| out_constrs[i].early)
            .collect();
        order.extend((0..outputs.len()).filter(|&i| !out_constrs[i].early));
        for i in order {
            let o = self.asm_choose_opnd(
                &outputs[i],
                true,
                &out_constrs[i],
                &mut gp_pool,
                &mut xmm_pool,
                &mut used_regs,
                &mut scratch_pool,
            )?;
            out_slots[i] = Some(o);
        }
        let out_opnds: Vec<AsmOpnd> = out_slots.into_iter().map(|o| o.unwrap()).collect();
        let mut in_opnds: Vec<AsmOpnd> = Vec::new();
        for (j, op) in inputs.iter().enumerate() {
            let c = &in_constrs[j];
            if let Some(mi) = c.matching {
                let target_opnd = if mi < out_opnds.len() {
                    out_opnds.get(mi)
                } else {
                    in_opnds.get(mi - out_opnds.len())
                };
                let t = match target_opnd {
                    Some(t) => t,
                    None => {
                        return Err(format!(
                        "inline asm: matching constraint \"{}\" refers to unavailable operand {}",
                        op.constraint, mi
                    ))
                    }
                };
                let mut o = t.clone();
                o.ty = self.parser.expr_type(self.parser.expr_ref(op.expr));
                o.ty_size = self.type_size(&o.ty);
                o.early = c.early;
                o.inout = c.inout;
                o.matching = Some(mi);
                in_opnds.push(o);
            } else {
                let o = self.asm_choose_opnd(
                    op,
                    false,
                    c,
                    &mut gp_pool,
                    &mut xmm_pool,
                    &mut used_regs,
                    &mut scratch_pool,
                )?;
                in_opnds.push(o);
            }
        }

        // Evaluate all input values and memory addresses before loading any
        // operand register, so expression evaluation (calls, division, ...)
        // cannot clobber already-loaded operands.
        let mut out_temps: Vec<Option<usize>> = vec![None; outputs.len()];
        let mut in_temps: Vec<Option<usize>> = vec![None; inputs.len()];
        for (i, (op, o)) in outputs.iter().zip(out_opnds.iter()).enumerate() {
            let is_reg_var = matches!(self.parser.expr_ref(op.expr), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some());
            if (o.inout || o.kind == AsmKind::Mem) && !is_reg_var {
                let k = if o.kind == AsmKind::X87 {
                    AsmKind::Reg
                } else {
                    o.kind
                };
                out_temps[i] = Some(self.gen_asm_temp(k, self.parser.expr_ref(op.expr), &o.ty));
            }
        }
        for (j, (op, o)) in inputs.iter().zip(in_opnds.iter()).enumerate() {
            let is_reg_var = matches!(self.parser.expr_ref(op.expr), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some());
            if o.kind == AsmKind::Imm || is_reg_var {
                continue;
            }
            if o.kind == AsmKind::Mem && o.matching.is_some() {
                continue;
            }
            let k = if o.kind == AsmKind::X87 {
                AsmKind::Reg
            } else {
                o.kind
            };
            in_temps[j] = Some(self.gen_asm_temp(k, self.parser.expr_ref(op.expr), &o.ty));
        }

        // Save ABI callee-saved registers that the asm may clobber or use
        // through fixed-register constraints. Saved values stay in stack
        // slots and are restored by address before storing outputs.
        enum SaveAct {
            Gp(String, usize),
            Xmm(String, usize),
        }
        let mut saves: Vec<SaveAct> = Vec::new();
        if self.target == Target::X86_64 {
            for r in ["rbx", "r12", "r13", "r14", "r15"] {
                if clobber_set.contains(r) || used_regs.contains(r) {
                    self.b.emit(format!("pushq %{}", r));
                    self.sp_off += 8;
                    saves.push(SaveAct::Gp(r.to_string(), self.sp_off));
                }
            }
            for n in 8..=11 {
                let reg = format!("xmm{}", n);
                if clobber_set.contains(&reg) {
                    self.b.emit("subq $16, %rsp".into());
                    self.sp_off += 16;
                    self.b.emit(format!("movups %{}, (%rsp)", reg));
                    saves.push(SaveAct::Xmm(reg, self.sp_off));
                }
            }
        } else {
            let callee_regs: &[&str] = match self.target {
                Target::X86 => &["ebx", "esi", "edi"],
                Target::Aarch64 => &[
                    "x19", "x20", "x21", "x22", "x23", "x24", "x25", "x26", "x27", "x28",
                ],
                Target::Arm => &["r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11"],
                Target::RiscV64 => &[
                    "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11",
                ],
                Target::LoongArch64 => &[
                    "$s0", "$s1", "$s2", "$s3", "$s4", "$s5", "$s6", "$s7", "$s8",
                ],
                Target::Ppc64 => &["14", "15", "16", "17", "18", "19", "20", "21", "22", "23"],
                Target::X86_64 => &[],
            };
            for &r in callee_regs {
                let canon = self.b.asm_canonical_reg(r);
                if clobber_set.contains(&canon) || used_regs.contains(&canon) {
                    let ins = self.b.asm_move_reg_to_acc(r);
                    self.b.emit(ins);
                    self.push();
                    saves.push(SaveAct::Gp(r.to_string(), self.sp_off));
                }
            }
        }

        enum LoadAct {
            Gp(String, usize),
            Pair(usize, bool),
            Xmm(String, usize, Type),
            X87(String, usize, Type),
            Vec(String, usize),
            Mem(String, usize),
        }
        let mut loads: Vec<LoadAct> = Vec::new();
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind == AsmKind::Mem {
                let mark = out_temps[i].expect("memory output address");
                loads.push(LoadAct::Mem(o.reg.clone().unwrap(), mark));
            } else if o.inout {
                if let Some(mark) = out_temps[i] {
                    match o.kind {
                        AsmKind::Reg => loads.push(LoadAct::Gp(o.reg.clone().unwrap(), mark)),
                        AsmKind::RegPair => loads.push(LoadAct::Pair(mark, is_wide_type(&o.ty))),
                        AsmKind::XmmReg if matches!(o.ty, Type::Vector(..)) => {
                            loads.push(LoadAct::Vec(o.reg.clone().unwrap(), mark));
                        }
                        AsmKind::XmmReg => {
                            loads.push(LoadAct::Xmm(o.reg.clone().unwrap(), mark, o.ty.clone()))
                        }
                        AsmKind::X87 => {
                            loads.push(LoadAct::X87(o.reg.clone().unwrap(), mark, o.ty.clone()))
                        }
                        _ => {}
                    }
                }
            }
        }
        for (j, o) in in_opnds.iter().enumerate() {
            match o.kind {
                AsmKind::Mem => {
                    if o.matching.is_none() {
                        let mark = in_temps[j].expect("memory input address");
                        loads.push(LoadAct::Mem(o.reg.clone().unwrap(), mark));
                    }
                }
                AsmKind::Reg => {
                    if let Some(mark) = in_temps[j] {
                        loads.push(LoadAct::Gp(o.reg.clone().unwrap(), mark));
                    }
                }
                AsmKind::RegPair => {
                    let mark = in_temps[j].expect("register pair input temp");
                    loads.push(LoadAct::Pair(mark, is_wide_type(&o.ty)));
                }
                AsmKind::XmmReg if matches!(o.ty, Type::Vector(..)) => {
                    let mark = in_temps[j].expect("vector input temp");
                    loads.push(LoadAct::Vec(o.reg.clone().unwrap(), mark));
                }
                AsmKind::XmmReg => {
                    let mark = in_temps[j].expect("xmm input temp");
                    loads.push(LoadAct::Xmm(o.reg.clone().unwrap(), mark, o.ty.clone()));
                }
                AsmKind::X87 => {
                    let mark = in_temps[j].expect("x87 input temp");
                    loads.push(LoadAct::X87(o.reg.clone().unwrap(), mark, o.ty.clone()));
                }
                AsmKind::Imm => {}
            }
        }
        // Loading through the accumulator clobbers it, so fixed-rax
        // operands (x86-64 "a") must be loaded last.
        let mut x87_u: Vec<LoadAct> = Vec::new();
        let mut x87_t: Vec<LoadAct> = Vec::new();
        let mut late_loads: Vec<LoadAct> = Vec::new();
        let mut early_loads: Vec<LoadAct> = Vec::new();
        for act in loads {
            match act {
                LoadAct::X87(ref r, _, _) if r == "st(1)" => {
                    x87_u.push(act);
                    continue;
                }
                LoadAct::X87(..) => {
                    x87_t.push(act);
                    continue;
                }
                LoadAct::Gp(ref dest, _) if self.target == Target::X86_64 && dest == "rax" => {
                    late_loads.push(act);
                    continue;
                }
                LoadAct::Pair(..) => {
                    late_loads.push(act);
                    continue;
                }
                _ => early_loads.push(act),
            }
        }
        for act in early_loads
            .into_iter()
            .chain(x87_u)
            .chain(x87_t)
            .chain(late_loads)
        {
            match act {
                LoadAct::Gp(dest, mark) => {
                    self.cx_load_part(mark, 0, &Type::I64);
                    if let Some(ins) = self.b.asm_move_acc_to_reg(&dest) {
                        self.b.emit(ins);
                    }
                }
                LoadAct::Pair(mark, wide) => {
                    self.cx_temp_addr(mark);
                    if self.target == Target::X86_64 {
                        if wide {
                            self.b.emit("movq 8(%rax), %rdx".into());
                            self.b.emit("movq (%rax), %rax".into());
                        } else {
                            self.b.emit("movq (%rax), %rax".into());
                            self.b.emit("xorl %edx, %edx".into());
                        }
                    } else {
                        self.b.emit("mov edx, [eax+4]".into());
                        self.b.emit("mov eax, [eax]".into());
                    }
                }
                LoadAct::Xmm(dest, mark, ty) => {
                    self.cx_load_part(mark, 0, &Type::I64);
                    self.b.emit(format!("movq %rax, %{}", dest));
                    if matches!(ty, Type::F32) {
                        self.b.emit(format!("cvtsd2ss %{}, %{}", dest, dest));
                    }
                }
                LoadAct::X87(_, mark, ty) => {
                    self.cx_load_part(mark, 0, &Type::I64);
                    if self.is_f80(&ty) {
                        self.b.emit("fldt (%rax)".into());
                    } else if matches!(ty, Type::F32) {
                        self.b.emit("movq %rax, %xmm0".into());
                        self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                        self.b.emit("subq $8, %rsp".into());
                        self.b.emit("movss %xmm0, (%rsp)".into());
                        self.b.emit("flds (%rsp)".into());
                        self.b.emit("addq $8, %rsp".into());
                    } else {
                        self.b.emit("pushq %rax".into());
                        self.b.emit("fldl (%rsp)".into());
                        self.b.emit("addq $8, %rsp".into());
                    }
                }
                LoadAct::Vec(dest, mark) => {
                    self.cx_temp_addr(mark);
                    self.b.emit(format!("movups (%rax), %{}", dest));
                }
                LoadAct::Mem(scratch, mark) => {
                    self.cx_load_part(mark, 0, &Type::I64);
                    if let Some(ins) = self.b.asm_move_acc_to_reg(&scratch) {
                        self.b.emit(ins);
                    }
                }
            }
        }

        // Emit template with operand substitutions.
        let all: Vec<&AsmOpnd> = out_opnds.iter().chain(in_opnds.iter()).collect();
        let find_index = |name: &str| -> Option<usize> {
            outputs
                .iter()
                .chain(inputs.iter())
                .position(|op| op.name.as_deref() == Some(name))
        };
        let uid = ASM_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut rendered = String::new();
        let chars: Vec<char> = template.chars().collect();
        let mut bi = 0usize;
        while bi < chars.len() {
            let ch = chars[bi];
            if ch != '%' || bi + 1 >= chars.len() {
                rendered.push(ch);
                bi += 1;
                continue;
            }
            let nx = chars[bi + 1];
            if nx == '%' {
                rendered.push('%');
                bi += 2;
                continue;
            }
            if nx == '=' {
                rendered.push_str(&uid.to_string());
                bi += 2;
                continue;
            }
            let mut pos = bi + 1;
            let mut modc: Option<char> = None;
            if chars[pos].is_ascii_alphabetic()
                && pos + 1 < chars.len()
                && (chars[pos + 1].is_ascii_digit() || chars[pos + 1] == '[')
            {
                modc = Some(chars[pos]);
                pos += 1;
            }
            if pos < chars.len() && chars[pos] == '[' {
                let mut name = String::new();
                let mut j = pos + 1;
                while j < chars.len() && chars[j] != ']' {
                    name.push(chars[j]);
                    j += 1;
                }
                if j < chars.len() {
                    let name = name.trim();
                    if modc == Some('l') {
                        if let Some(lbl) = labels
                            .iter()
                            .find(|l| l.as_str() == name || l.ends_with(&format!("_{}", name)))
                        {
                            rendered.push_str(&self.lgt_name(lbl));
                        } else {
                            rendered.push_str(&self.lgt_name(name));
                        }
                    } else {
                        match find_index(name) {
                            Some(idx) => rendered.push_str(&asm_render_operand(
                                self.target,
                                self.b.as_ref(),
                                all[idx],
                                modc,
                            )?),
                            None => panic!("inline asm: unknown operand name [{}]", name),
                        }
                    }
                    bi = j + 1;
                    continue;
                }
            } else if pos < chars.len() && chars[pos].is_ascii_digit() {
                let mut j = pos;
                let mut num = 0usize;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    num = num * 10 + (chars[j] as usize - '0' as usize);
                    j += 1;
                }
                if modc == Some('l') && num >= all.len() && (num - all.len()) < labels.len() {
                    rendered.push_str(&self.lgt_name(&labels[num - all.len()]));
                    bi = j;
                    continue;
                }
                if num < all.len() {
                    rendered.push_str(&asm_render_operand(
                        self.target,
                        self.b.as_ref(),
                        all[num],
                        modc,
                    )?);
                    bi = j;
                    continue;
                }
                panic!("inline asm: operand number {} out of range", num);
            }
            // Not a valid operand reference: keep the '%' literal.
            rendered.push('%');
            bi += 1;
        }
        // Align the stack as at a normal call; templates may call helpers.
        self.align_stack_for_call();
        if self.target == Target::X86 {
            self.b.emit(".att_syntax prefix".to_string());
        }
        for line in rendered.lines() {
            for part in line.split(';') {
                let part = part.trim();
                if !part.is_empty() {
                    self.b.emit(part.to_string());
                }
            }
        }
        if self.target == Target::X86 {
            self.b.emit(".intel_syntax noprefix".to_string());
        }
        for c in &out_constrs {
            if let Some(ref cc) = c.cc {
                if matches!(self.target, Target::X86_64 | Target::X86) {
                    self.b.emit(format!("set{} %al", cc));
                    self.b.emit("movzbl %al, %eax".into());
                }
            }
        }

        // Save all register output values to stack temps before any store
        // back (stores may clobber operand registers / rax / xmm0).
        let mut out_save: Vec<Option<usize>> = vec![None; outputs.len()];
        let mut out_save_vec: Vec<bool> = vec![false; outputs.len()];
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind == AsmKind::RegPair {
                if self.target == Target::X86_64 && is_wide_type(&o.ty) {
                    self.b.emit("subq $16, %rsp".into());
                    self.sp_off += 16;
                    self.b.emit("movq %rax, (%rsp)".into());
                    self.b.emit("movq %rdx, 8(%rsp)".into());
                    out_save[i] = Some(self.sp_off);
                } else if self.target == Target::X86 {
                    self.push();
                    out_save[i] = Some(self.sp_off);
                } else {
                    self.b.emit("pushq %rax".into());
                    self.sp_off += 8;
                    out_save[i] = Some(self.sp_off);
                }
                continue;
            }
            if o.kind != AsmKind::Reg {
                continue;
            }
            if matches!(self.parser.expr_ref(outputs[i].expr), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some())
            {
                continue;
            }
            let root = o.reg.as_ref().unwrap();
            if self.target == Target::X86_64 {
                self.b.emit(format!("pushq %{}", root));
                self.sp_off += 8;
                out_save[i] = Some(self.sp_off);
            } else {
                let ins = self.b.asm_move_reg_to_acc(root);
                self.b.emit(ins);
                self.push();
                out_save[i] = Some(self.sp_off);
            }
        }
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind != AsmKind::X87 {
                continue;
            }
            if self.is_f80(&o.ty) {
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("fstpt (%rsp)".into());
                out_save[i] = Some(self.sp_off);
            } else {
                self.b.emit("subq $8, %rsp".into());
                self.sp_off += 8;
                self.b.emit("fstpl (%rsp)".into());
                out_save[i] = Some(self.sp_off);
            }
        }
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind != AsmKind::XmmReg {
                continue;
            }
            let reg = o.reg.as_ref().unwrap();
            if matches!(o.ty, Type::Vector(..)) {
                if self.target != Target::X86_64 {
                    return Err(
                        "inline asm: vector register constraint is not supported on this target"
                            .into(),
                    );
                }
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit(format!("movups %{}, (%rsp)", reg));
                out_save[i] = Some(self.sp_off);
                out_save_vec[i] = true;
            } else if self.target == Target::X86_64 {
                self.b.emit(format!("movq %{}, %rax", reg));
                self.b.emit("pushq %rax".into());
                self.sp_off += 8;
                out_save[i] = Some(self.sp_off);
            } else {
                let ins = self.b.asm_move_reg_to_acc(reg);
                self.b.emit(ins);
                self.push();
                out_save[i] = Some(self.sp_off);
            }
        }
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind != AsmKind::X87 {
                continue;
            }
            if self.is_f80(&o.ty) {
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("fstpt (%rsp)".into());
                out_save[i] = Some(self.sp_off);
            } else {
                self.b.emit("subq $8, %rsp".into());
                self.sp_off += 8;
                self.b.emit("fstpl (%rsp)".into());
                out_save[i] = Some(self.sp_off);
            }
        }

        // Restore saved callee-saved registers before storing outputs (a
        // register-allocated variable written by an output must win over
        // its saved pre-asm value).
        for save in saves.iter().rev() {
            match save {
                SaveAct::Gp(reg, mark) => {
                    self.cx_load_part(*mark, 0, &Type::I64);
                    if self.target == Target::X86_64 && reg != "rax" {
                        self.b.emit(format!("movq %rax, %{}", reg));
                    } else if self.target != Target::X86_64 {
                        if let Some(ins) = self.b.asm_move_acc_to_reg(reg) {
                            self.b.emit(ins);
                        }
                    }
                }
                SaveAct::Xmm(reg, mark) => {
                    self.cx_temp_addr(*mark);
                    self.b.emit(format!("movups (%rax), %{}", reg));
                }
            }
        }

        // Store register outputs back through their saved temps.
        for (i, (op, o)) in outputs.iter().zip(out_opnds.iter()).enumerate() {
            let ety = self.parser.expr_type(self.parser.expr_ref(op.expr));
            if o.kind == AsmKind::RegPair {
                let mark = out_save[i].expect("register pair output temp");
                if self.target == Target::X86_64 && is_wide_type(&ety) {
                    self.cx_temp_addr(mark);
                    if let Expr::Ident(sym) = self.parser.expr_ref(op.expr) {
                        self.store_var(*sym, &ety);
                    } else {
                        self.push();
                        self.eval_lvalue(self.parser.expr_ref(op.expr));
                        self.pop_second();
                        self.b.copy_ind(&ety);
                    }
                } else {
                    self.cx_load_part(mark, 0, &Type::I64);
                    self.gen_asm_store_output(op, &ety);
                }
            } else if o.kind == AsmKind::Reg {
                if let Some(mark) = out_save[i] {
                    self.cx_load_part(mark, 0, &Type::I64);
                    self.gen_asm_store_output(op, &ety);
                }
            } else if o.kind == AsmKind::XmmReg {
                let mark = out_save[i].expect("xmm output temp");
                if out_save_vec[i] {
                    self.cx_temp_addr(mark);
                    self.b.emit("movups (%rax), %xmm0".into());
                    if let Expr::Ident(sym) = self.parser.expr_ref(op.expr) {
                        self.store_var(*sym, &ety);
                    } else {
                        panic!("inline asm: vector output must be a simple variable");
                    }
                } else {
                    self.cx_load_part(mark, 0, &Type::I64);
                    if matches!(ety, Type::F32) {
                        self.b.emit("movd %eax, %xmm0".into());
                        self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                        self.b.emit("movq %xmm0, %rax".into());
                    }
                    self.gen_asm_store_output(op, &ety);
                }
            } else if o.kind == AsmKind::X87 {
                let mark = out_save[i].expect("x87 output temp");
                if self.is_f80(&ety) {
                    self.cx_temp_addr(mark);
                    if let Expr::Ident(sym) = self.parser.expr_ref(op.expr) {
                        self.store_var(*sym, &ety);
                    } else {
                        self.push();
                        self.eval_lvalue(self.parser.expr_ref(op.expr));
                        self.pop_second();
                        self.b.f80_store_ind();
                    }
                } else {
                    self.cx_load_part(mark, 0, &Type::I64);
                    self.gen_asm_store_output(op, &ety);
                }
            }
        }

        // Drop all temps, saved values and alignment padding pushed above
        // the entry stack height.
        let leaked = self.sp_off.saturating_sub(sp_before);
        if leaked > 0 {
            self.drop_slots(leaked / self.b.slot());
        }
        self.sp_off = sp_before;
        Ok(())
    }
}
