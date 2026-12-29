use super::types::*;
use super::*;
impl Parser {
    // ---------- expressions ----------
    pub(super) fn parse_expr(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err("expression nesting too deep".into());
        }
        let r = self.parse_expr_inner();
        self.depth -= 1;
        r
    }

    pub(super) fn parse_expr_inner(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_assign()?;
        while self.is_punct(",") {
            self.advance();
            let rhs = self.parse_assign()?;
            e = match e {
                Expr::Comma(mut v) => {
                    v.push(rhs);
                    Expr::Comma(v)
                }
                other => Expr::Comma(vec![other, rhs]),
            };
        }
        Ok(e)
    }

    pub(super) fn parse_assign(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err("expression nesting too deep".into());
        }
        let r = self.parse_assign_inner();
        self.depth -= 1;
        r
    }

    pub(super) fn parse_assign_inner(&mut self) -> Result<Expr, String> {
        let l = self.parse_cond()?;
        let ops = [
            "=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=",
        ];
        if let Some(op) = ops.iter().find(|op| self.is_punct(op)) {
            self.advance();
            self.check_constexpr_target(&l, "assignment")?;
            let r = self.parse_assign()?;
            // Vector compound assignment: `v += w` -> `v = v + w`.
            if *op != "=" && matches!(self.expr_type(&l), Type::Vector(..)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => {
                        return Err(format!(
                            "operator {} is not defined for vector operands",
                            op
                        ))
                    }
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.vec_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Wide integer compound assignment (`__int128`, `_BitInt>64`):
            // `w -= 7` -> `w = w - 7` so codegen sees a plain wide binop.
            if *op != "=" && crate::codegen::is_wide_type(&self.expr_type(&l)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    "%=" => BinOp::Mod,
                    "&=" => BinOp::BitAnd,
                    "|=" => BinOp::BitOr,
                    "^=" => BinOp::BitXor,
                    "<<=" => BinOp::Shl,
                    ">>=" => BinOp::Shr,
                    _ => {
                        return Err(format!(
                            "operator {} is not defined for wide integer operands",
                            op
                        ))
                    }
                };
                return Ok(Expr::Assign(
                    AssignOp::Set,
                    Box::new(l.clone()),
                    Box::new(Expr::BinOp(bop, Box::new(l), Box::new(r))),
                ));
            }
            // Decimal compound assignment: `d += w` -> `d = d + w`.
            if *op != "=" && crate::ast::decimal_width(&self.expr_type(&l)).is_some() {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => {
                        return Err(format!(
                            "operator {} is not defined for decimal operands",
                            op
                        ))
                    }
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.dec_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Complex compound assignment: rewrite `z += w` as
            // `z = z + w` through the complex binop desugaring.
            if *op != "=" && matches!(self.expr_type(&l), Type::Complex(_)) {
                let bop = match *op {
                    "+=" => BinOp::Add,
                    "-=" => BinOp::Sub,
                    "*=" => BinOp::Mul,
                    "/=" => BinOp::Div,
                    _ => {
                        return Err(format!(
                            "operator {} is not defined for _Complex operands",
                            op
                        ))
                    }
                };
                let lt = self.expr_type(&l);
                let rt = self.expr_type(&r);
                let v = self.cx_desugar_binop(bop, l.clone(), r, &lt, &rt)?;
                return Ok(Expr::Assign(AssignOp::Set, Box::new(l), Box::new(v)));
            }
            // Atomic compound assignment via an atomic fetch-op:
            // the fetch itself performs the update atomically.
            if *op != "=" {
                if let Type::Atomic(inner) = self.expr_type(&l) {
                    let (kind, bop) = match *op {
                        "+=" => (AtomicKind::FetchAdd, BinOp::Add),
                        "-=" => (AtomicKind::FetchSub, BinOp::Sub),
                        "&=" => (AtomicKind::FetchAnd, BinOp::BitAnd),
                        "|=" => (AtomicKind::FetchOr, BinOp::BitOr),
                        "^=" => (AtomicKind::FetchXor, BinOp::BitXor),
                        _ => (AtomicKind::Load, BinOp::Add),
                    };
                    if !matches!(kind, AtomicKind::Load) {
                        let tr = self.alloc_local("", self.expr_type(&r));
                        let told = self.alloc_local("", inner.as_ref().clone());
                        let stmts = vec![
                            Stmt::Expr(Expr::Assign(
                                AssignOp::Set,
                                Box::new(Expr::Ident(tr)),
                                Box::new(r),
                            )),
                            Stmt::Expr(Expr::Assign(
                                AssignOp::Set,
                                Box::new(Expr::Ident(told)),
                                Box::new(Expr::AtomicOp {
                                    kind,
                                    ptr: Box::new(Expr::UnaryOp(UnOp::Addr, Box::new(l.clone()))),
                                    val: Some(Box::new(Expr::Ident(tr))),
                                    expected: None,
                                }),
                            )),
                        ];
                        return Ok(Expr::StmtExpr {
                            stmts,
                            value: Box::new(Expr::BinOp(
                                bop,
                                Box::new(Expr::Ident(told)),
                                Box::new(Expr::Ident(tr)),
                            )),
                        });
                    }
                }
            }
            let aop = match *op {
                "=" => AssignOp::Set,
                "+=" => AssignOp::Add,
                "-=" => AssignOp::Sub,
                "*=" => AssignOp::Mul,
                "/=" => AssignOp::Div,
                "%=" => AssignOp::Mod,
                "&=" => AssignOp::BitAnd,
                "|=" => AssignOp::BitOr,
                "^=" => AssignOp::BitXor,
                "<<=" => AssignOp::Shl,
                _ => AssignOp::Shr,
            };
            return Ok(Expr::Assign(aop, Box::new(l), Box::new(r)));
        }
        Ok(l)
    }

    pub(super) fn parse_cond(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err("expression nesting too deep".into());
        }
        let r = self.parse_cond_inner();
        self.depth -= 1;
        r
    }

    pub(super) fn parse_cond_inner(&mut self) -> Result<Expr, String> {
        let cond = self.parse_binary(0)?;
        if self.is_punct("?") {
            self.advance();
            if self.is_punct(":") {
                self.advance();
                let els = self.parse_cond()?;
                let cty = self.expr_type(&cond);
                let tmp = self.alloc_local("", cty);
                return Ok(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef {
                        sym: tmp,
                        init: Some(cond),
                    }])],
                    value: Box::new(Expr::Cond(
                        Box::new(Expr::Ident(tmp)),
                        Box::new(Expr::Ident(tmp)),
                        Box::new(els),
                    )),
                });
            }
            let then = self.parse_expr()?;
            self.expect_punct(":")?;
            let els = self.parse_cond()?;
            return Ok(Expr::Cond(Box::new(cond), Box::new(then), Box::new(els)));
        }
        Ok(cond)
    }

    pub(super) fn cur_binary_op(&self) -> Option<(BinOp, u8)> {
        let s = match self.cur() {
            Some(Tok::Punct(p)) => p.clone(),
            _ => return None,
        };
        Some(match s.as_str() {
            "||" => (BinOp::LogOr, 2),
            "&&" => (BinOp::LogAnd, 3),
            "|" => (BinOp::BitOr, 4),
            "^" => (BinOp::BitXor, 5),
            "&" => (BinOp::BitAnd, 6),
            "==" => (BinOp::Eq, 7),
            "!=" => (BinOp::Ne, 7),
            "<" => (BinOp::Lt, 8),
            "<=" => (BinOp::Le, 8),
            ">" => (BinOp::Gt, 8),
            ">=" => (BinOp::Ge, 8),
            "<<" => (BinOp::Shl, 9),
            ">>" => (BinOp::Shr, 9),
            "+" => (BinOp::Add, 10),
            "-" => (BinOp::Sub, 10),
            "*" => (BinOp::Mul, 11),
            "/" => (BinOp::Div, 11),
            "%" => (BinOp::Mod, 11),
            _ => return None,
        })
    }

    /// Materialize a complex operand into a fresh temp variable;
    /// returns the temp sym and the assignment statement.
    pub(super) fn cx_materialize(&mut self, e: Expr, elem: &Type) -> (SymId, Stmt) {
        self.cx_materialize_ty(e, Type::Complex(Rc::new(elem.clone())))
    }

    /// Does evaluating `e` leave stack temps behind (complex/wide/F80
    /// subexpressions)? Such call arguments are materialized into named
    /// temps so outgoing argument slots stay contiguous.
    pub(super) fn expr_contains_leaky(&self, e: &Expr) -> bool {
        let t = self.expr_type(e);
        if matches!(t, Type::Complex(_) | Type::F80) || crate::codegen::is_wide_type(&t) {
            return true;
        }
        match e {
            Expr::BinOp(_, l, r) => self.expr_contains_leaky(l) || self.expr_contains_leaky(r),
            Expr::UnaryOp(_, a) | Expr::Cast(_, a) => self.expr_contains_leaky(a),
            Expr::IncDec { e: a, .. } => self.expr_contains_leaky(a),
            Expr::Cond(a, b, c) => {
                self.expr_contains_leaky(a)
                    || self.expr_contains_leaky(b)
                    || self.expr_contains_leaky(c)
            }
            Expr::Comma(v) => v.iter().any(|x| self.expr_contains_leaky(x)),
            Expr::Assign(_, l, r) => self.expr_contains_leaky(l) || self.expr_contains_leaky(r),
            Expr::Index(a, b) => self.expr_contains_leaky(a) || self.expr_contains_leaky(b),
            Expr::Field(a, _) | Expr::PtrField(a, _) => self.expr_contains_leaky(a),
            Expr::Call { callee, args, .. } => {
                self.expr_contains_leaky(callee) || args.iter().any(|a| self.expr_contains_leaky(a))
            }
            Expr::StmtExpr { value, .. } => self.expr_contains_leaky(value),
            Expr::ComplexPart { e: a, .. } => self.expr_contains_leaky(a),
            _ => false,
        }
    }

    pub(super) fn cx_materialize_ty(&mut self, e: Expr, ty: Type) -> (SymId, Stmt) {
        let t = self.alloc_local("", ty);
        let stmt = Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            Box::new(Expr::Ident(t)),
            Box::new(e),
        ));
        (t, stmt)
    }

    pub(super) fn cx_part_ident(sym: SymId, imag: bool) -> Expr {
        Expr::ComplexPart {
            imag,
            e: Box::new(Expr::Ident(sym)),
        }
    }

    /// `__real__ e` / `__imag__ e`, materializing non-variable operands
    /// once (their parts are then pure loads).
    pub(super) fn cx_part_expr(&mut self, imag: bool, e: Expr) -> Expr {
        if matches!(e, Expr::Ident(_)) {
            return Expr::ComplexPart {
                imag,
                e: Box::new(e),
            };
        }
        let elem = match self.expr_type(&e) {
            Type::Complex(el) => el.as_ref().clone(),
            _ => Type::F64,
        };
        let (t, stmt) = self.cx_materialize(e, &elem);
        Expr::StmtExpr {
            stmts: vec![stmt],
            value: Box::new(Self::cx_part_ident(t, imag)),
        }
    }

    pub(super) fn cx_desugar_neg(&mut self, e: Expr) -> Result<Expr, String> {
        self.cx_desugar_sign(e, true, true)
    }

    /// Materialize a complex operand and rebuild it with optional part
    /// negations: `-z` = (-re, -im), `~z` = (re, -im) (GCC's complex
    /// `~` is the conjugate).
    pub(super) fn cx_desugar_sign(
        &mut self,
        e: Expr,
        neg_re: bool,
        neg_im: bool,
    ) -> Result<Expr, String> {
        let elem = match self.expr_type(&e) {
            Type::Complex(el) => el.as_ref().clone(),
            _ => Type::F64,
        };
        let (t, stmt) = self.cx_materialize(e, &elem);
        let part = |imag: bool, neg: bool| {
            let p = Self::cx_part_ident(t, imag);
            if neg {
                Expr::UnaryOp(UnOp::Neg, Box::new(p))
            } else {
                p
            }
        };
        let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
        Ok(Expr::StmtExpr {
            stmts: vec![stmt],
            value: Box::new(Expr::ComplexLit {
                ty: cx_tid,
                re: Box::new(part(false, neg_re)),
                im: Box::new(part(true, neg_im)),
            }),
        })
    }

    /// Declare (or reuse) a BID helper function symbol for `_Decimal*`.
    pub(super) fn dec_libcall(&mut self, name: &str, ret: Type, params: Vec<Type>) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        self.define(
            name,
            Type::Func {
                ret: Rc::new(ret),
                params: params.into_iter().map(Rc::new).collect(),
                varargs: false,
            },
            false,
        )
    }

    /// Desugar decimal arithmetic/comparison into a self-contained BID call
    /// over materialized operands converted to the result width.
    pub(super) fn dec_desugar_binop(
        &mut self,
        op: BinOp,
        l: Expr,
        r: Expr,
        lt: &Type,
        rt: &Type,
    ) -> Result<Expr, String> {
        self.uses_decimal = true;
        let width = crate::ast::decimal_width(lt)
            .unwrap_or(0)
            .max(crate::ast::decimal_width(rt).unwrap_or(0));
        let (res_ty, code) = match width {
            128 => (Type::Decimal128, "td"),
            64 => (Type::Decimal64, "dd"),
            _ => (Type::Decimal32, "sd"),
        };
        let (tl, sl) = self.cx_materialize_ty(l, res_ty.clone());
        let (tr, sr) = self.cx_materialize_ty(r, res_ty.clone());
        let mut stmts = vec![sl, sr];
        let call = |p: &mut Self, name: String, ret: Type| Expr::Call {
            callee: Box::new(Expr::Ident(p.dec_libcall(
                &name,
                ret,
                vec![res_ty.clone(), res_ty.clone()],
            ))),
            args: vec![Expr::Ident(tl), Expr::Ident(tr)],
            ret_buf: None,
        };
        let value = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let opn = match op {
                    BinOp::Add => "add",
                    BinOp::Sub => "sub",
                    BinOp::Mul => "mul",
                    _ => "div",
                };
                let tres = self.alloc_local("", res_ty.clone());
                let c = call(
                    self,
                    format!("__crusty_bid_{}{}3", opn, code),
                    res_ty.clone(),
                );
                stmts.push(Stmt::Expr(Expr::Assign(
                    AssignOp::Set,
                    Box::new(Expr::Ident(tres)),
                    Box::new(c),
                )));
                Expr::Ident(tres)
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // BID compare helpers return -1/0/1 (three-way),
                // not a boolean: map through a comparison with 0.
                let opn = match op {
                    BinOp::Eq => "eq",
                    BinOp::Ne => "ne",
                    BinOp::Lt => "lt",
                    BinOp::Le => "le",
                    BinOp::Gt => "gt",
                    _ => "ge",
                };
                let c = call(self, format!("__crusty_bid_{}{}2", opn, code), Type::I32);
                Expr::BinOp(op, Box::new(c), Box::new(Expr::Int(0)))
            }
            _ => {
                return Err(format!(
                    "invalid operands to binary {:?} (decimal float)",
                    op
                ))
            }
        };
        Ok(Expr::StmtExpr {
            stmts,
            value: Box::new(value),
        })
    }

    /// Desugar a vector binary operation elementwise over materialized
    /// operands (scalar operands broadcast). Float comparisons go
    /// through the SSE compare intrinsics.
    pub(super) fn vec_desugar_binop(
        &mut self,
        op: BinOp,
        l: Expr,
        r: Expr,
        lt: &Type,
        rt: &Type,
    ) -> Result<Expr, String> {
        let vec_parts = |t: &Type| -> Option<(Type, usize)> {
            match t {
                Type::Vector(e, n) => Some(((**e).clone(), *n)),
                Type::Atomic(inner) => match inner.as_ref() {
                    Type::Vector(e, n) => Some(((**e).clone(), *n)),
                    _ => None,
                },
                _ => None,
            }
        };
        let (le, _ln) = vec_parts(lt).unwrap_or((Type::Void, 0));
        let (re_, _rn) = vec_parts(rt).unwrap_or((Type::Void, 0));
        let lvec = vec_parts(lt);
        let rvec = vec_parts(rt);
        // Result element type via a fake scalar binop (usual conversions).
        let res_elem = if matches!(op, BinOp::Shl | BinOp::Shr) {
            if lvec.is_none() {
                return Err("vector shift requires a vector left operand".into());
            }
            le.clone()
        } else {
            let le2 = self.intern_ty(if lvec.is_some() {
                le.clone()
            } else {
                lt.clone()
            });
            let re2 = self.intern_ty(if rvec.is_some() {
                re_.clone()
            } else {
                rt.clone()
            });
            let fake = Expr::BinOp(
                BinOp::Add,
                Box::new(Expr::Cast(le2, Box::new(Expr::Int(0)))),
                Box::new(Expr::Cast(re2, Box::new(Expr::Int(0)))),
            );
            self.expr_type(&fake)
        };
        let is_cmp = matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        );
        if is_cmp
            && matches!(res_elem, Type::F32 | Type::F64)
            && type_size(lt) == 16
            && type_size(rt) == 16
        {
            // Route through the SSE compare intrinsics (correct masks).
            let (nm, vt) = if matches!(res_elem, Type::F32) {
                let m = match op {
                    BinOp::Eq => "_mm_cmpeq_ps",
                    BinOp::Ne => "_mm_cmpneq_ps",
                    BinOp::Lt => "_mm_cmplt_ps",
                    BinOp::Le => "_mm_cmple_ps",
                    BinOp::Gt => "_mm_cmpgt_ps",
                    _ => "_mm_cmpge_ps",
                };
                (m, Type::Vector(Rc::new(Type::F32), 4))
            } else {
                let m = match op {
                    BinOp::Eq => "_mm_cmpeq_pd",
                    BinOp::Ne => "_mm_cmpneq_pd",
                    BinOp::Lt => "_mm_cmplt_pd",
                    BinOp::Le => "_mm_cmple_pd",
                    BinOp::Gt => "_mm_cmpgt_pd",
                    _ => "_mm_cmpge_pd",
                };
                (m, Type::Vector(Rc::new(Type::F64), 2))
            };
            let (tl, sl) = self.vec_materialize(l, lt, &vt);
            let (tr, sr) = self.vec_materialize(r, rt, &vt);
            let f = self.vec_libcall(nm, vt.clone(), vec![vt.clone(), vt]);
            return Ok(Expr::StmtExpr {
                stmts: vec![sl, sr],
                value: Box::new(Expr::Call {
                    callee: Box::new(Expr::Ident(f)),
                    args: vec![Expr::Ident(tl), Expr::Ident(tr)],
                    ret_buf: None,
                }),
            });
        }
        let count = match (&lvec, &rvec) {
            (Some((_, n)), _) => *n,
            (_, Some((_, n))) => *n,
            _ => 0,
        };
        if lvec.is_some() && rvec.is_some() && type_size(lt) != type_size(rt) {
            return Err("vector operands must have the same size".into());
        }
        let res_ty = Type::Vector(Rc::new(res_elem.clone()), count);
        let (tl, sl) = self.vec_materialize(l, lt, &res_ty);
        let (tr, sr) = self.vec_materialize(r, rt, &res_ty);
        let mut stmts = vec![sl, sr];
        let elem_at = |t: SymId, i: usize, is_vec: bool, elem: &Type| -> Expr {
            if is_vec {
                Expr::Index(Box::new(Expr::Ident(t)), Box::new(Expr::Int(i as i64)))
            } else {
                let _ = elem;
                Expr::Ident(t)
            }
        };
        let res_elem_tid = self.intern_ty(res_elem.clone());
        let entries: Vec<InitEntry> = (0..count)
            .map(|i| {
                let lv = Expr::Cast(
                    res_elem_tid,
                    Box::new(elem_at(tl, i, vec_parts(lt).is_some(), &res_elem)),
                );
                let value = if is_cmp {
                    let rv = Expr::Cast(
                        res_elem_tid,
                        Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)),
                    );
                    Expr::Cond(
                        Box::new(Expr::BinOp(op, Box::new(lv), Box::new(rv))),
                        Box::new(Expr::Cast(res_elem_tid, Box::new(Expr::Int(-1)))),
                        Box::new(Expr::Cast(res_elem_tid, Box::new(Expr::Int(0)))),
                    )
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    let rv = Expr::Cast(
                        TID_I32,
                        Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)),
                    );
                    Expr::BinOp(op, Box::new(lv), Box::new(rv))
                } else {
                    let rv = Expr::Cast(
                        res_elem_tid,
                        Box::new(elem_at(tr, i, vec_parts(rt).is_some(), &res_elem)),
                    );
                    Expr::BinOp(op, Box::new(lv), Box::new(rv))
                };
                InitEntry {
                    designator: vec![],
                    value,
                }
            })
            .collect();
        let tres = self.alloc_local("", res_ty.clone());
        stmts.push(Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            Box::new(Expr::Ident(tres)),
            Box::new(Expr::CompoundLit { sym: tres, entries }),
        )));
        Ok(Expr::StmtExpr {
            stmts,
            value: Box::new(Expr::Ident(tres)),
        })
    }

    /// Materialize a vector/scalar operand into a named temp of type
    /// `want_ty` (scalars broadcast into every lane).
    pub(super) fn vec_materialize(&mut self, e: Expr, ety: &Type, want_ty: &Type) -> (SymId, Stmt) {
        let is_vec = matches!(want_ty, Type::Vector(..)) && matches!(ety, Type::Vector(..));
        if !is_vec && !matches!(ety, Type::Vector(..)) {
            // Keep a scalar operand as a scalar temp: callers broadcast it
            // lane-by-lane through the scalar expression path.
            let st = self.alloc_local("", ety.clone());
            let etid = self.intern_ty(ety.clone());
            let stmt = Stmt::Expr(Expr::Assign(
                AssignOp::Set,
                Box::new(Expr::Ident(st)),
                Box::new(Expr::Cast(etid, Box::new(e))),
            ));
            return (st, stmt);
        }
        let t = self.alloc_local("", want_ty.clone());
        let stmt = Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            Box::new(Expr::Ident(t)),
            Box::new(e),
        ));
        (t, stmt)
    }

    pub(super) fn vec_libcall(&mut self, name: &str, ret: Type, params: Vec<Type>) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        self.define(
            name,
            Type::Func {
                ret: Rc::new(ret),
                params: params.into_iter().map(Rc::new).collect(),
                varargs: false,
            },
            false,
        )
    }

    pub(super) fn vec_desugar_neg(&mut self, e: Expr) -> Result<Expr, String> {
        let et = self.expr_type(&e);
        let (tl, sl) = self.vec_materialize(e, &et.clone(), &et);
        let (elem, count) = match &et {
            Type::Vector(el, n) => ((**el).clone(), *n),
            _ => (Type::F64, 0),
        };
        let tres = self.alloc_local("", et.clone());
        let entries: Vec<InitEntry> = (0..count)
            .map(|i| InitEntry {
                designator: vec![],
                value: Expr::UnaryOp(
                    UnOp::Neg,
                    Box::new(Expr::Index(
                        Box::new(Expr::Ident(tl)),
                        Box::new(Expr::Int(i as i64)),
                    )),
                ),
            })
            .collect();
        let _ = elem;
        Ok(Expr::StmtExpr {
            stmts: vec![
                sl,
                Stmt::Expr(Expr::Assign(
                    AssignOp::Set,
                    Box::new(Expr::Ident(tres)),
                    Box::new(Expr::CompoundLit { sym: tres, entries }),
                )),
            ],
            value: Box::new(Expr::Ident(tres)),
        })
    }

    /// Desugar complex binary arithmetic/equality into scalar ops on
    /// __real__/__imag__ parts over materialized temps (GNU statement
    /// expression form). `lt`/`rt` are the operand types.
    pub(super) fn cx_desugar_binop(
        &mut self,
        op: BinOp,
        l: Expr,
        r: Expr,
        lt: &Type,
        rt: &Type,
    ) -> Result<Expr, String> {
        let elem = match (lt, rt) {
            (Type::Complex(el), _) => el.as_ref().clone(),
            (_, Type::Complex(el)) => el.as_ref().clone(),
            _ => unreachable!(),
        };
        let (tl, sl) = self.cx_materialize(l, &elem);
        let (tr, sr) = self.cx_materialize(r, &elem);
        let mut stmts = vec![sl, sr];
        let lr = Self::cx_part_ident(tl, false);
        let li = Self::cx_part_ident(tl, true);
        let rr = Self::cx_part_ident(tr, false);
        let ri = Self::cx_part_ident(tr, true);
        let bop = |o: BinOp, a: Expr, b: Expr| Expr::BinOp(o, Box::new(a), Box::new(b));
        let value = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let tres = self.alloc_local("", Type::Complex(Rc::new(elem.clone())));
                if matches!(op, BinOp::Div) {
                    // Self-contained complex division (no libgcc __div*c3 dependency):
                    // (a + bi) / (c + di) = ((ac + bd) / d, (bc - ad) / d), d = c*c + d*d.
                    let tden = self.alloc_local("", elem.clone());
                    let den = bop(
                        BinOp::Add,
                        bop(BinOp::Mul, rr.clone(), rr.clone()),
                        bop(BinOp::Mul, ri.clone(), ri.clone()),
                    );
                    stmts.push(Stmt::Expr(Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(tden)),
                        Box::new(den),
                    )));
                    let re = bop(
                        BinOp::Div,
                        bop(
                            BinOp::Add,
                            bop(BinOp::Mul, lr.clone(), rr.clone()),
                            bop(BinOp::Mul, li.clone(), ri.clone()),
                        ),
                        Expr::Ident(tden),
                    );
                    let im = bop(
                        BinOp::Div,
                        bop(
                            BinOp::Sub,
                            bop(BinOp::Mul, li.clone(), rr.clone()),
                            bop(BinOp::Mul, lr.clone(), ri.clone()),
                        ),
                        Expr::Ident(tden),
                    );
                    let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                    stmts.push(Stmt::Expr(Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(tres)),
                        Box::new(Expr::ComplexLit {
                            ty: cx_tid,
                            re: Box::new(re),
                            im: Box::new(im),
                        }),
                    )));
                    Expr::Ident(tres)
                } else {
                    let (re, im) = match op {
                        BinOp::Add => (
                            bop(BinOp::Add, lr.clone(), rr.clone()),
                            bop(BinOp::Add, li.clone(), ri.clone()),
                        ),
                        BinOp::Sub => (
                            bop(BinOp::Sub, lr.clone(), rr.clone()),
                            bop(BinOp::Sub, li.clone(), ri.clone()),
                        ),
                        _ => (
                            bop(
                                BinOp::Sub,
                                bop(BinOp::Mul, lr.clone(), rr.clone()),
                                bop(BinOp::Mul, li.clone(), ri.clone()),
                            ),
                            bop(
                                BinOp::Add,
                                bop(BinOp::Mul, lr.clone(), ri.clone()),
                                bop(BinOp::Mul, li.clone(), rr.clone()),
                            ),
                        ),
                    };
                    let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                    stmts.push(Stmt::Expr(Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(tres)),
                        Box::new(Expr::ComplexLit {
                            ty: cx_tid,
                            re: Box::new(re),
                            im: Box::new(im),
                        }),
                    )));
                    Expr::Ident(tres)
                }
            }
            BinOp::Eq => bop(
                BinOp::LogAnd,
                bop(BinOp::Eq, lr, rr),
                bop(BinOp::Eq, li, ri),
            ),
            BinOp::Ne => bop(BinOp::LogOr, bop(BinOp::Ne, lr, rr), bop(BinOp::Ne, li, ri)),
            _ => {
                return Err(format!(
                    "operator {:?} is not defined for _Complex operands",
                    op
                ))
            }
        };
        Ok(Expr::StmtExpr {
            stmts,
            value: Box::new(value),
        })
    }

    pub(super) fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = self.cur_binary_op() {
            if prec < min_prec {
                break;
            }
            self.advance();
            let rhs = self.parse_binary(prec + 1)?;
            let lt = self.expr_type(&lhs);
            let rt = self.expr_type(&rhs);
            // `&&`/`||` are ordinary boolean operators on any scalar
            // (complex/decimal/vector included): no operand desugaring.
            if matches!(op, BinOp::LogAnd | BinOp::LogOr) {
                lhs = Expr::BinOp(op, Box::new(lhs), Box::new(rhs));
            } else if crate::ast::is_decimal_ty(&lt) || crate::ast::is_decimal_ty(&rt) {
                lhs = self.dec_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else if matches!(lt, Type::Vector(..)) || matches!(rt, Type::Vector(..)) {
                lhs = self.vec_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else if matches!(lt, Type::Complex(_)) || matches!(rt, Type::Complex(_)) {
                lhs = self.cx_desugar_binop(op, lhs, rhs, &lt, &rt)?;
            } else {
                lhs = Expr::BinOp(op, Box::new(lhs), Box::new(rhs));
            }
        }
        Ok(lhs)
    }

    pub(super) fn parse_unary(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err("expression nesting too deep".into());
        }
        let r = self.parse_unary_inner();
        self.depth -= 1;
        r
    }

    pub(super) fn parse_unary_inner(&mut self) -> Result<Expr, String> {
        // GNU `__extension__` prefix: accepted and ignored.
        if self.is_kw("__extension__") {
            self.advance();
            return self.parse_unary();
        }
        if self.cxx_mode && self.is_kw("new") {
            self.advance();
            let base_ty = self.parse_type_name()?;
            let mut count_expr = None;
            if self.is_punct("[") {
                self.advance();
                count_expr = Some(self.parse_expr()?);
                self.expect_punct("]")?;
            }
            let sz = self.type_size(&base_ty).max(1) as i64;
            let calloc_sym = self.ensure_synthetic_fn(
                "calloc",
                Type::Ptr(Rc::new(Type::Void)),
                vec![Type::U64, Type::U64],
            );
            let ptr_ty = self.intern_ty(Type::Ptr(Rc::new(base_ty)));
            let call = Expr::Call {
                callee: Box::new(Expr::Ident(calloc_sym)),
                args: vec![count_expr.unwrap_or(Expr::Int(1)), Expr::Int(sz)],
                ret_buf: None,
            };
            return Ok(Expr::Cast(ptr_ty, Box::new(call)));
        }
        if self.cxx_mode && self.is_kw("delete") {
            self.advance();
            if self.is_punct("[") {
                self.advance();
                self.expect_punct("]")?;
            }
            let arg = self.parse_unary()?;
            let free_sym =
                self.ensure_synthetic_fn("free", Type::Void, vec![Type::Ptr(Rc::new(Type::Void))]);
            return Ok(Expr::Call {
                callee: Box::new(Expr::Ident(free_sym)),
                args: vec![arg],
                ret_buf: None,
            });
        }
        // GNU statement expression `({ stmts; expr; })`.
        if self.is_punct("(")
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "{")
        {
            self.advance();
            let (mut stmts, cleanups) = self.parse_block_raw()?;
            self.expect_punct(")")?;
            let mut value = if matches!(stmts.last(), Some(Stmt::Expr(_))) {
                match stmts.pop() {
                    Some(Stmt::Expr(e)) => e,
                    _ => Expr::Int(0),
                }
            } else {
                Expr::Int(0)
            };
            if !cleanups.is_empty()
                && !matches!(
                    stmts.last(),
                    Some(Stmt::Return(_) | Stmt::Break | Stmt::Continue | Stmt::Goto { .. })
                )
            {
                let vty = self.expr_type(&value);
                if !matches!(vty, Type::Void) {
                    let tmp = self.alloc_local("", vty);
                    stmts.push(Stmt::Expr(Expr::Assign(
                        AssignOp::Set,
                        Box::new(Expr::Ident(tmp)),
                        Box::new(value),
                    )));
                    stmts.extend(self.emit_cleanup_calls(&cleanups));
                    value = Expr::Ident(tmp);
                } else {
                    stmts.push(Stmt::Expr(value));
                    stmts.extend(self.emit_cleanup_calls(&cleanups));
                    value = Expr::Int(0);
                }
            }
            return self.parse_postfix_from(Expr::StmtExpr {
                stmts,
                value: Box::new(value),
            });
        }
        if self.is_punct("(") {
            let save = self.pos;
            self.advance();
            if let Ok((ty, q, _)) = self.parse_type_name_q() {
                if self.is_punct(")") {
                    self.advance();
                    if self.is_punct("{") {
                        let init = self.parse_initializer()?;
                        let entries = match init {
                            Expr::InitList(v) => v,
                            other => vec![InitEntry {
                                designator: vec![],
                                value: other,
                            }],
                        };
                        let ty = self.complete_array(ty, &Expr::InitList(entries.clone()));
                        let sym = if !self.in_func {
                            self.alloc_static_compound(ty.clone(), entries.clone())
                        } else {
                            self.alloc_local("", ty.clone())
                        };
                        self.syms[sym].qnode = q.clone();
                        let lit = Expr::CompoundLit { sym, entries };
                        let wrapped = if q.has_any() {
                            Expr::Qual(q, Box::new(lit))
                        } else {
                            lit
                        };
                        return self.parse_postfix_from(wrapped);
                    }
                    let e = self.parse_unary()?;
                    let tid = self.intern_ty(ty);
                    let c = Expr::Cast(tid, Box::new(e));
                    return Ok(if q.has_any() {
                        Expr::Qual(q, Box::new(c))
                    } else {
                        c
                    });
                }
            }
            self.pos = save;
        }
        if self.is_punct("++") {
            self.advance();
            let e = self.parse_unary()?;
            self.check_constexpr_target(&e, "increment")?;
            return Ok(Expr::IncDec {
                inc: true,
                pre: true,
                e: Box::new(e),
            });
        }
        if self.is_punct("--") {
            self.advance();
            let e = self.parse_unary()?;
            self.check_constexpr_target(&e, "decrement")?;
            return Ok(Expr::IncDec {
                inc: false,
                pre: true,
                e: Box::new(e),
            });
        }
        // GNU `__real__` / `__imag__` operators.
        if self.is_kw("__real__") || self.is_kw("__imag__") {
            let imag = self.is_kw("__imag__");
            self.advance();
            let e = self.parse_unary()?;
            return Ok(self.cx_part_expr(imag, e));
        }
        if self.is_punct("&&") {
            self.advance();
            let lname = self.expect_ident()?;
            let mangled = self.resolve_label(&lname);
            return Ok(Expr::LabelAddr {
                func: self.cur_func.clone(),
                label: mangled,
            });
        }
        let op = match self.cur() {
            Some(Tok::Punct(p)) => match p.as_str() {
                "-" => Some(UnOp::Neg),
                "+" => Some(UnOp::Plus),
                "!" => Some(UnOp::Not),
                "~" => Some(UnOp::BitNot),
                "*" => Some(UnOp::Deref),
                "&" => Some(UnOp::Addr),
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let e = self.parse_unary()?;
            if op == UnOp::Neg && matches!(self.expr_type(&e), Type::Complex(_)) {
                return self.cx_desugar_neg(e);
            }
            if op == UnOp::BitNot && matches!(self.expr_type(&e), Type::Complex(_)) {
                // GCC's `~` on a complex value conjugates it.
                return self.cx_desugar_sign(e, false, true);
            }
            if op == UnOp::Neg && matches!(self.expr_type(&e), Type::Vector(..)) {
                return self.vec_desugar_neg(e);
            }
            if op == UnOp::Neg && crate::ast::decimal_width(&self.expr_type(&e)).is_some() {
                let dt = match crate::ast::decimal_width(&self.expr_type(&e)).unwrap_or(64) {
                    128 => Type::Decimal128,
                    64 => Type::Decimal64,
                    _ => Type::Decimal32,
                };
                let dt_tid = self.intern_ty(dt.clone());
                let zero = Expr::Cast(dt_tid, Box::new(Expr::Int(0)));
                let et = self.expr_type(&e);
                return self.dec_desugar_binop(BinOp::Sub, zero, e, &dt, &et);
            }
            return Ok(Expr::UnaryOp(op, Box::new(e)));
        }
        if self.is_kw("sizeof") {
            self.advance();
            if self.is_punct("(") {
                let save = self.pos;
                let pv_len = self.pending_vla.len();
                self.advance();
                if self.is_kw("struct") || self.is_kw("union") || self.is_kw("enum") {
                    let ty = self.parse_type_name()?;
                    self.expect_punct(")")?;
                    let tid = self.intern_ty(ty);
                    return Ok(Expr::Sizeof {
                        ty: Some(tid),
                        e: None,
                    });
                }
                if let Ok(ty) = self.parse_type_name() {
                    if self.is_punct(")") {
                        self.advance();
                        let vla_dims: Vec<(SymId, Expr)> =
                            self.pending_vla.drain(pv_len..).collect();
                        let tid = self.intern_ty(ty);
                        if !vla_dims.is_empty() {
                            let defs = vla_dims
                                .into_iter()
                                .map(|(sym, e)| VarDef { sym, init: Some(e) })
                                .collect();
                            return Ok(Expr::StmtExpr {
                                stmts: vec![Stmt::Decl(defs)],
                                value: Box::new(Expr::Sizeof {
                                    ty: Some(tid),
                                    e: None,
                                }),
                            });
                        }
                        return Ok(Expr::Sizeof {
                            ty: Some(tid),
                            e: None,
                        });
                    }
                }
                self.pending_vla.truncate(pv_len);
                self.pos = save;
            }
            let e = self.parse_unary()?;
            return Ok(Expr::Sizeof {
                ty: None,
                e: Some(Box::new(e)),
            });
        }
        // C11 `_Alignof` / C23 `alignof`.
        if self.is_kw("_Alignof")
            || self.is_kw("alignof")
            || self.is_kw("__alignof__")
            || self.is_kw("__alignof")
        {
            if self.is_kw("alignof") {
                self.require_std(5, "alignof")?;
            } else if self.is_kw("_Alignof") {
                self.require_std(3, "_Alignof")?;
            }
            self.advance();
            self.expect_punct("(")?;
            let save = self.pos;
            let align = if let Ok(ty) = self.parse_type_name() {
                if self.is_punct(")") {
                    // C11: _Alignof applied to an incomplete type is a
                    // constraint violation.
                    let incomplete = matches!(
                        ty,
                        Type::Struct { fields: None, .. }
                            | Type::Array(_, None)
                            | Type::Func { .. }
                            | Type::Void
                    );
                    if incomplete {
                        return Err("_Alignof applied to an incomplete type".into());
                    }
                    self.type_align(&ty)
                } else {
                    self.pos = save;
                    0
                }
            } else {
                self.pos = save;
                0
            };
            let align = if align == 0 {
                // fall back to expression form
                let e = self.parse_unary()?;
                super::sema::collect_used_syms_expr(
                    &self.stmt_arena,
                    &e,
                    &mut self.pre_opt_used_syms,
                );
                let mut al = self.type_align(&self.expr_type(&e));
                // _Alignof(x) reflects an _Alignas on x's declaration.
                if let Expr::Ident(sym) = &e {
                    if let Some(a) = self.syms[*sym].align {
                        al = al.max(a);
                    }
                }
                al
            } else {
                align
            };
            self.expect_punct(")")?;
            return Ok(Expr::Int(align as i64));
        }
        // C11 `_Generic` (exact-type match preserving pointee qualifiers; controlling expr strips top-level).
        if self.is_kw("_Generic") {
            self.require_std(3, "_Generic")?;
            self.advance();
            self.expect_punct("(")?;
            let controlling = self.parse_assign()?;
            let ctrl_ty = self.expr_type(&controlling);
            let ctrl_q = self.expr_qnode(&controlling);
            let ctrl_key = match_q_ctrl(&ctrl_ty, &ctrl_q);
            self.expect_punct(",")?;
            let mut chosen: Option<Expr> = None;
            let mut default: Option<Expr> = None;
            loop {
                if self.is_kw("default") {
                    self.advance();
                    self.expect_punct(":")?;
                    let e = self.parse_assign()?;
                    super::sema::collect_used_syms_expr(
                        &self.stmt_arena,
                        &e,
                        &mut self.pre_opt_used_syms,
                    );
                    if default.is_none() {
                        default = Some(e);
                    }
                } else {
                    let (ty, q, _) = self.parse_type_name_q()?;
                    self.expect_punct(":")?;
                    let e = self.parse_assign()?;
                    super::sema::collect_used_syms_expr(
                        &self.stmt_arena,
                        &e,
                        &mut self.pre_opt_used_syms,
                    );
                    if chosen.is_none() && match_q_assoc(&ty, &q) == ctrl_key {
                        chosen = Some(e);
                    }
                }
                if self.is_punct(",") {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_punct(")")?;
            return self.parse_postfix_from(chosen.or(default).unwrap_or(Expr::Int(0)));
        }
        self.parse_postfix()
    }

    pub(super) fn parse_postfix(&mut self) -> Result<Expr, String> {
        let e = self.parse_primary()?;
        self.parse_postfix_from(e)
    }

    pub(super) fn parse_postfix_from(&mut self, mut e: Expr) -> Result<Expr, String> {
        loop {
            if self.is_punct("[") {
                self.advance();
                let idx = self.parse_expr()?;
                self.expect_punct("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else if self.is_punct("(") {
                self.advance();
                let mut args = vec![];
                while !self.is_punct(")") && !self.at_end() {
                    if !args.is_empty() {
                        self.expect_punct(",")?;
                    }
                    if self.is_punct(")") {
                        break;
                    }
                    args.push(self.parse_assign()?);
                }
                self.expect_punct(")")?;
                // Reject calls with the wrong number of arguments when the
                // callee's prototype is known. An empty parameter list is
                // left unchecked: it may be an old-style `int f()` declaration
                // with unspecified parameters rather than `(void)`.
                {
                    let fty = match &e {
                        Expr::Ident(sym) => match self.sym_ty(*sym) {
                            Type::Func {
                                params, varargs, ..
                            } => Some((params.len(), *varargs)),
                            Type::Ptr(inner) => match inner.as_ref() {
                                Type::Func {
                                    params, varargs, ..
                                } => Some((params.len(), *varargs)),
                                _ => None,
                            },
                            _ => None,
                        },
                        other => match self.expr_type(other) {
                            Type::Ptr(inner) => match inner.as_ref() {
                                Type::Func {
                                    params, varargs, ..
                                } => Some((params.len(), *varargs)),
                                _ => None,
                            },
                            _ => None,
                        },
                    };
                    if let Some((nparams, varargs)) = fty {
                        if nparams > 0 && args.len() < nparams {
                            return Err(format!(
                                "too few arguments to function call: expected {}, got {}",
                                nparams,
                                args.len()
                            ));
                        }
                        if nparams > 0 && !varargs && args.len() > nparams {
                            return Err(format!(
                                "too many arguments to function call: expected {}, got {}",
                                nparams,
                                args.len()
                            ));
                        }
                    }
                }
                if self.cxx_mode {
                    if let Expr::Ident(fsym) = &e {
                        let prks = self.syms[*fsym].param_ref_kinds.clone();
                        let ptys = match self.sym_ty(*fsym) {
                            Type::Func { params, .. } => params.clone(),
                            _ => Vec::new(),
                        };
                        for (i, arg) in args.iter_mut().enumerate() {
                            if prks.get(i).copied().unwrap_or(RefKind::None) != RefKind::None {
                                let pty = ptys
                                    .get(i)
                                    .map(|tr| tr.as_ref().clone())
                                    .unwrap_or(Type::Ptr(Rc::new(Type::I64)));
                                let cur = std::mem::replace(arg, Expr::Int(0));
                                *arg = self.cxx_bind_ref_expr(&pty, cur);
                            }
                        }
                    }
                }
                // Materialize complex arguments into temp variables so
                // the caller can load their halves from a stable slot
                // (no stack temps interleaved with outgoing arg slots).
                for arg in args.iter_mut() {
                    let aty = self.expr_type(arg);
                    if (matches!(aty, Type::Complex(_))
                        || crate::codegen::is_wide_type(&aty)
                        || self.expr_contains_leaky(arg))
                        && !matches!(aty, Type::Struct { .. } | Type::Array(..))
                    {
                        let (t, stmt) =
                            self.cx_materialize_ty(std::mem::replace(arg, Expr::Int(0)), aty);
                        *arg = Expr::StmtExpr {
                            stmts: vec![stmt],
                            value: Box::new(Expr::Ident(t)),
                        };
                    }
                }
                let ret = match &e {
                    Expr::Ident(sym) => match self.sym_ty(*sym) {
                        Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                        Type::Ptr(inner) => match inner.as_ref() {
                            Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                            _ => None,
                        },
                        _ => None,
                    },
                    other => match self.expr_type(other) {
                        Type::Ptr(inner) => match inner.as_ref() {
                            Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                            _ => None,
                        },
                        _ => None,
                    },
                };
                let ret_buf = match ret {
                    Some(t) if self.struct_return_mem(&t) => Some(self.alloc_local("", t)),
                    _ => None,
                };
                e = Expr::Call {
                    callee: Box::new(e),
                    args,
                    ret_buf,
                };
            } else if self.is_punct(".") {
                self.advance();
                let name = self.expect_ident()?;
                e = Expr::Field(Box::new(e), name);
            } else if self.is_punct("->") {
                self.advance();
                let name = self.expect_ident()?;
                e = Expr::PtrField(Box::new(e), name);
            } else if self.is_punct("++") || self.is_punct("--") {
                let inc = self.is_punct("++");
                self.advance();
                self.check_constexpr_target(&e, if inc { "increment" } else { "decrement" })?;
                e = Expr::IncDec {
                    inc,
                    pre: false,
                    e: Box::new(e),
                };
            } else {
                break;
            }
        }
        Ok(e)
    }

    /// Parse `(expr, expr, ...)` call arguments (all must be expressions).
    pub(super) fn parse_call_args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect_punct("(")?;
        let mut args = vec![];
        if !self.is_punct(")") {
            loop {
                args.push(self.parse_assign()?);
                if !self.is_punct(",") {
                    break;
                }
                self.advance();
            }
        }
        self.expect_punct(")")?;
        Ok(args)
    }

    pub(super) fn ensure_synthetic_fn(
        &mut self,
        name: &str,
        ret: Type,
        params: Vec<Type>,
    ) -> SymId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        let id = self.define(
            name,
            Type::Func {
                ret: Rc::new(ret),
                params: params.into_iter().map(Rc::new).collect(),
                varargs: false,
            },
            true,
        );
        self.syms[id].is_func = true;
        id
    }

    /// Handle the handful of `__builtin_*` calls that real code relies on.
    /// Returns `None` for unknown builtins so normal lookup can report them.
    pub(super) fn parse_primary(&mut self) -> Result<Expr, String> {
        if let Some((is_root, segs, end_pos)) = self.cxx_peek_qual_path(self.pos) {
            if let Some((val, tid)) = self.cxx_lookup_scoped_enum_val(is_root, &segs) {
                self.pos = end_pos;
                return Ok(Expr::Cast(tid, Box::new(Expr::Int(val))));
            }
            if let Some(id) = self.cxx_lookup_qualified(is_root, &segs) {
                self.pos = end_pos;
                return Ok(self.cxx_wrap_ref_ident(id));
            }
        }
        self.skip_std_qualifier();
        // `__has_*` feature-test macros are also accepted in expressions
        // by GCC (extension); mirror the preprocessor's answers.
        if let Some(Tok::Ident(name)) = self.cur().cloned() {
            if matches!(
                name.as_str(),
                "__has_c_attribute"
                    | "__has_attribute"
                    | "__has_builtin"
                    | "__has_feature"
                    | "__has_extension"
                    | "__has_warning"
            ) {
                self.advance();
                self.expect_punct("(")?;
                let mut inner = String::new();
                let mut depth = 0i32;
                while !self.at_end() {
                    if self.is_punct("(") {
                        depth += 1;
                    }
                    if self.is_punct(")") {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    }
                    match self.advance() {
                        Some(Tok::Ident(s)) | Some(Tok::Punct(s)) => inner.push_str(&s),
                        Some(Tok::Int(v)) => inner.push_str(&v.to_string()),
                        _ => {}
                    }
                }
                self.expect_punct(")")?;
                let v = match name.as_str() {
                    "__has_c_attribute" | "__has_attribute" => {
                        return Ok(Expr::Int(crate::cpp::attr_value(&inner)))
                    }
                    "__has_builtin" => crate::cpp::is_known_builtin(inner.trim()),
                    "__has_feature" => false,
                    "__has_extension" => self.std_mode.is_gnu(),
                    _ => true, // __has_warning
                };
                return Ok(Expr::Int(v as i64));
            }
        }
        if let Some(Tok::Ident(name)) = self.cur().cloned() {
            if name.starts_with("__builtin_")
                || name.starts_with("__atomic_")
                || name.starts_with("__sync_")
                || name.starts_with("_mm_")
                || name.starts_with("_mm256_")
                || name.starts_with("_mm512_")
                || name.starts_with("__riscv_")
            {
                if let Some(e) = self.parse_builtin(&name)? {
                    return Ok(e);
                }
            }
        }
        if self.is_kw("true") {
            self.advance();
            return Ok(Expr::Int(1));
        }
        if self.is_kw("false") {
            self.advance();
            return Ok(Expr::Int(0));
        }
        if self.is_kw("nullptr") {
            self.require_std(5, "nullptr")?;
            self.advance();
            // C23: nullptr has type void* (sizeof(nullptr) == sizeof(void*)).
            let vp = self.intern_ty(Type::Ptr(Rc::new(Type::Void)));
            return Ok(Expr::Cast(vp, Box::new(Expr::Int(0))));
        }
        let t = self.cur().cloned();
        match t {
            Some(Tok::Int(v)) => {
                self.advance();
                Ok(Expr::Int(v))
            }
            Some(Tok::UInt(v)) => {
                self.advance();
                Ok(Expr::UInt(v))
            }
            Some(Tok::Long(v)) => {
                self.advance();
                if self.long_size == 8 || v > i32::MAX as i64 || v < i32::MIN as i64 {
                    Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v))))
                } else {
                    Ok(Expr::Cast(TID_I32, Box::new(Expr::Int(v))))
                }
            }
            Some(Tok::ULong(v)) => {
                self.advance();
                if self.long_size == 8 || v > u32::MAX as u64 {
                    Ok(Expr::Cast(TID_U64, Box::new(Expr::UInt(v))))
                } else {
                    Ok(Expr::Cast(TID_U32, Box::new(Expr::UInt(v))))
                }
            }
            Some(Tok::HexLong(v)) => {
                self.advance();
                if self.long_size == 8 {
                    Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v as i64))))
                } else {
                    Ok(Expr::Cast(TID_U32, Box::new(Expr::UInt(v))))
                }
            }
            Some(Tok::LLong(v)) => {
                self.advance();
                Ok(Expr::Cast(TID_I64, Box::new(Expr::Int(v))))
            }
            Some(Tok::ULLong(v)) => {
                self.advance();
                Ok(Expr::Cast(TID_U64, Box::new(Expr::UInt(v))))
            }
            Some(Tok::BitInt(v, signed, bits)) => {
                self.advance();
                self.require_std(5, "_BitInt literal suffix")?;
                let ty = Type::BitInt(bits, signed);
                let val_expr = if v <= u64::MAX as u128 {
                    if signed && v <= i64::MAX as u128 {
                        Expr::Int(v as i64)
                    } else {
                        Expr::UInt(v as u64)
                    }
                } else {
                    let hi = (v >> 64) as u64;
                    let lo = v as u64;
                    let t128 = self.intern_ty(Type::BitInt(128, signed));
                    Expr::BinOp(
                        BinOp::BitOr,
                        Box::new(Expr::BinOp(
                            BinOp::Shl,
                            Box::new(Expr::Cast(t128, Box::new(Expr::UInt(hi)))),
                            Box::new(Expr::Int(64)),
                        )),
                        Box::new(Expr::Cast(t128, Box::new(Expr::UInt(lo)))),
                    )
                };
                let tid = self.intern_ty(ty);
                Ok(Expr::Cast(tid, Box::new(val_expr)))
            }
            Some(Tok::Float(v, kind)) => {
                self.advance();
                Ok(match kind {
                    1 => Expr::Cast(TID_F32, Box::new(Expr::Float(v))),
                    2 => Expr::Cast(TID_F80, Box::new(Expr::Float(v))),
                    _ => Expr::Float(v),
                })
            }
            Some(Tok::Decimal(bits, width)) => {
                self.uses_decimal = true;
                self.advance();
                Ok(Expr::DecimalLit { bits, width })
            }
            Some(Tok::WChar(v, kind)) => {
                self.advance();
                if kind == 4 {
                    // u8'x' is a C23 addition.
                    self.require_std(5, "u8 character literal")?;
                    Ok(Expr::Cast(TID_U8, Box::new(Expr::Char(v))))
                } else {
                    let wt = self.intern_ty(crate::ast::wide_elem(kind));
                    Ok(Expr::Cast(wt, Box::new(Expr::Char(v))))
                }
            }
            Some(Tok::WStr(s, kind)) => {
                self.advance();
                Ok(Expr::WStr(s, kind))
            }
            Some(Tok::F80(bytes)) => {
                self.advance();
                if self.target.has_ieee_f128() {
                    self.uses_f128 = true;
                }
                Ok(Expr::F80Lit(bytes))
            }
            Some(Tok::ImagF80(bytes)) => {
                self.advance();
                let cx_tid = self.intern_ty(Type::Complex(Rc::new(Type::F80)));
                Ok(Expr::ComplexLit {
                    ty: cx_tid,
                    re: Box::new(Expr::F80Lit([0u8; 16])),
                    im: Box::new(Expr::F80Lit(bytes)),
                })
            }
            Some(Tok::Imag(v, kind)) => {
                self.advance();
                let elem = match kind {
                    1 => Type::F32,
                    2 => Type::F80,
                    _ => Type::F64,
                };
                let cx_tid = self.intern_ty(Type::Complex(Rc::new(elem)));
                Ok(Expr::ComplexLit {
                    ty: cx_tid,
                    re: Box::new(Expr::Float(0.0)),
                    im: Box::new(Expr::Float(v)),
                })
            }
            Some(Tok::Char(v)) => {
                self.advance();
                Ok(Expr::Char(v))
            }
            Some(Tok::Str(s)) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            Some(Tok::Ident(name)) => {
                if self.in_func
                    && (name == "__func__"
                        || name == "__FUNCTION__"
                        || name == "__PRETTY_FUNCTION__")
                {
                    self.advance();
                    return Ok(Expr::Str(self.cur_func.as_bytes().to_vec()));
                }
                let id = match self.lookup(&name) {
                    Some(id) => id,
                    None => {
                        // C++ Argument-Dependent Lookup (ADL) for unqualified calls `fn(args...)`.
                        if self.cxx_mode
                            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "(")
                        {
                            self.advance(); // ident
                            self.advance(); // (
                            let mut args = Vec::new();
                            while !self.is_punct(")") && !self.at_end() {
                                args.push(self.parse_assign()?);
                                if self.is_punct(",") {
                                    self.advance();
                                } else {
                                    break;
                                }
                            }
                            self.expect_punct(")")?;
                            if let Some(adl_id) = self.cxx_lookup_adl(&name, &args) {
                                let prks = self.syms[adl_id].param_ref_kinds.clone();
                                let ptys = match self.sym_ty(adl_id) {
                                    Type::Func { params, .. } => params.clone(),
                                    _ => Vec::new(),
                                };
                                for (i, arg) in args.iter_mut().enumerate() {
                                    if prks.get(i).copied().unwrap_or(RefKind::None)
                                        != RefKind::None
                                    {
                                        let pty = ptys
                                            .get(i)
                                            .map(|tr| tr.as_ref().clone())
                                            .unwrap_or(Type::Ptr(Rc::new(Type::I64)));
                                        let cur = std::mem::replace(arg, Expr::Int(0));
                                        *arg = self.cxx_bind_ref_expr(&pty, cur);
                                    }
                                }
                                let ret = match self.sym_ty(adl_id) {
                                    Type::Func { ret, .. } => Some(ret.as_ref().clone()),
                                    _ => None,
                                };
                                let ret_buf = match ret {
                                    Some(t) if self.struct_return_mem(&t) => {
                                        Some(self.alloc_local("", t))
                                    }
                                    _ => None,
                                };
                                return Ok(Expr::Call {
                                    callee: Box::new(Expr::Ident(adl_id)),
                                    args,
                                    ret_buf,
                                });
                            }
                            return Err(format!("undefined identifier: {}", name));
                        }
                        if std::env::var_os("CRUSTY_DEBUG").is_some() {
                            let lo = self.pos.saturating_sub(30);
                            let hi = (self.pos + 25).min(self.toks.len());
                            eprintln!(
                                "undefined {} at {}: {:?}",
                                name,
                                self.pos,
                                &self.toks[lo..hi]
                            );
                            for sc in self.scopes.iter().rev() {
                                let keys: Vec<&String> = sc.keys().collect();
                                eprintln!("scope({}): {:?}", sc.len(), keys);
                            }
                        }
                        return Err(format!("undefined identifier: {}", name));
                    }
                };
                self.advance();
                Ok(self.cxx_wrap_ref_ident(id))
            }
            Some(Tok::Punct(_)) if self.is_punct("(") => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            other => Err(format!("unexpected token in expression: {:?}", other)),
        }
    }
}
