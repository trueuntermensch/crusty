use super::*;
impl Parser {
    // ---------------- Extended SIMD intrinsic expansion ----------------
    // AVX/AVX2/AVX-512 (and a few missing 128-bit) intrinsics are lowered to
    // scalar lane operations over the compiler's native vector AST. This
    // keeps code generation portable across backends while preserving the
    // usual C/GNU vector semantics.

    pub(super) fn ix_vty(elem: Type, n: usize) -> Type {
        Type::Vector(Rc::new(elem), n)
    }

    pub(super) fn ix_lane_ty(name: &str) -> Option<Type> {
        let suffixes: &[(&str, Type)] = &[
            ("_epu8", Type::U8),
            ("_epi8", Type::I8),
            ("_epu16", Type::U16),
            ("_epi16", Type::I16),
            ("_epu32", Type::U32),
            ("_epi32", Type::I32),
            ("_epu64", Type::U64),
            ("_epi64x", Type::I64),
            ("_epi64", Type::I64),
            ("_ps", Type::F32),
            ("_pd", Type::F64),
            ("_ss", Type::F32),
            ("_sd", Type::F64),
        ];
        for (suf, ty) in suffixes {
            if name.ends_with(suf) {
                return Some(ty.clone());
            }
        }
        None
    }

    pub(super) fn ix_bytes_to_lanes(ty: &Type, bytes: usize) -> usize {
        let esz = crate::ast::type_size(ty).max(1);
        (bytes / esz).max(1)
    }

    pub(super) fn ix_mat(&mut self, e: Expr, want: Option<Type>) -> (SymId, Type, Stmt) {
        let actual = self.expr_type(&e);
        let ty = want.unwrap_or_else(|| actual.clone());
        let t = self.alloc_local("", ty.clone());
        let tid = self.intern_ty(ty.clone());
        let val = if actual == ty {
            e
        } else {
            Expr::Cast(tid, self.alloc_expr(e))
        };
        let st = Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(t)),
            self.alloc_expr(val),
        ));
        (t, ty, st)
    }

    pub(super) fn ix_mat_lane_vec(
        &mut self,
        args: &[Expr],
        lane: &Type,
        n: usize,
    ) -> (Vec<SymId>, Vec<bool>, Vec<Stmt>) {
        let want = Self::ix_vty(lane.clone(), n);
        let mut syms = Vec::new();
        let mut is_vec = Vec::new();
        let mut stmts = Vec::new();
        for a in args {
            let at = self.expr_type(a);
            let av = matches!(at, Type::Vector(..))
                || matches!(&at, Type::Atomic(i) if matches!(**i, Type::Vector(..)));
            if av {
                let (t, _, st) = self.ix_mat(a.clone(), Some(want.clone()));
                syms.push(t);
                is_vec.push(true);
                stmts.push(st);
            } else {
                let (t, _, st) = self.ix_mat(a.clone(), Some(at));
                syms.push(t);
                is_vec.push(false);
                stmts.push(st);
            }
        }
        (syms, is_vec, stmts)
    }

    pub(super) fn ix_lane_vals(&mut self, syms: &[SymId], is_vec: &[bool], i: usize) -> Vec<Expr> {
        syms.iter()
            .zip(is_vec.iter())
            .map(|(s, v)| {
                if *v {
                    Expr::Index(self.alloc_expr(Expr::Ident(*s)), {
                        self.alloc_expr(Expr::Int(i as i64))
                    })
                } else {
                    Expr::Ident(*s)
                }
            })
            .collect()
    }

    pub(super) fn ix_map_vec<F>(
        &mut self,
        ret_ty: Type,
        lane: Type,
        n: usize,
        args: &[Expr],
        mut f: F,
    ) -> Result<Expr, String>
    where
        F: FnMut(&mut Self, usize, &[Expr]) -> Result<Expr, String>,
    {
        let (syms, is_vec, stmts) = self.ix_mat_lane_vec(args, &lane, n);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let res = self.alloc_local("", lane_vec.clone());
        let mut entries = Vec::with_capacity(n);
        let lane_tid = self.intern_ty(lane.clone());
        for i in 0..n {
            let vals = self.ix_lane_vals(&syms, &is_vec, i);
            let v = f(self, i, &vals)?;
            let v = Expr::Cast(lane_tid, self.alloc_expr(v));
            entries.push(InitEntry {
                designator: vec![],
                value: v,
            });
        }
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(res)),
            self.alloc_expr(Expr::CompoundLit { sym: res, entries }),
        )));
        let result = Expr::Ident(res);
        let result = if ret_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, self.alloc_expr(result))
        };
        Ok(Expr::StmtExpr {
            stmts: all,
            value: self.alloc_expr(result),
        })
    }

    pub(super) fn ix_sqrt(&mut self, x: Expr, lane: &Type) -> Expr {
        let name = if matches!(lane, Type::F32) {
            "__crusty_sqrt_f32"
        } else {
            "__crusty_sqrt_f64"
        };
        let id = match self.lookup(name) {
            Some(id) => id,
            None => self.define(
                name,
                Type::Func {
                    ret: Rc::new(lane.clone()),
                    params: vec![Rc::new(lane.clone())],
                    varargs: false,
                },
                false,
            ),
        };
        Expr::Call {
            callee: { self.alloc_expr(Expr::Ident(id)) },
            args: vec![x],
            ret_buf: None,
        }
    }

    pub(super) fn ix_mat_ptr(&mut self, ptr: Expr, elem: &Type) -> (SymId, Stmt) {
        let pty = Type::Ptr(Rc::new(elem.clone()));
        let ptid = self.intern_ty(pty.clone());
        let cast = Expr::Cast(ptid, self.alloc_expr(ptr));
        let (t, _, st) = self.ix_mat(cast, Some(pty));
        (t, st)
    }

    pub(super) fn ix_load_vec(&mut self, ret_c_ty: Type, lane: Type, n: usize, ptr: Expr) -> Expr {
        let (pt, st) = self.ix_mat_ptr(ptr, &lane);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let res = self.alloc_local("", lane_vec.clone());
        let p = Expr::Ident(pt);
        let entries: Vec<InitEntry> = (0..n)
            .map(|i| InitEntry {
                designator: vec![],
                value: Expr::Index(self.alloc_expr(p.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                }),
            })
            .collect();
        let assign = Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(res)),
            self.alloc_expr(Expr::CompoundLit { sym: res, entries }),
        ));
        let result = Expr::Ident(res);
        let result = if ret_c_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_c_ty);
            Expr::Cast(ret_tid, self.alloc_expr(result))
        };
        Expr::StmtExpr {
            stmts: vec![st, assign],
            value: self.alloc_expr(result),
        }
    }

    pub(super) fn ix_store_vec(&mut self, lane: Type, n: usize, ptr: Expr, val: Expr) -> Expr {
        // Materialize ptr and value, then store each lane through ptr.
        let (pt, st1) = self.ix_mat_ptr(ptr, &lane);
        let lane_vec = Self::ix_vty(lane.clone(), n);
        let vty_actual = self.expr_type(&val);
        let (vt, _, st2) = self.ix_mat(val, Some(vty_actual));
        let vtid = self.intern_ty(lane_vec);
        let vcast = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(vt)));
        let p = Expr::Ident(pt);
        let mut stmts = vec![st1, st2];
        for i in 0..n {
            let lhs = Expr::Index(self.alloc_expr(p.clone()), {
                self.alloc_expr(Expr::Int(i as i64))
            });
            let rhs = Expr::Index(self.alloc_expr(vcast.clone()), {
                self.alloc_expr(Expr::Int(i as i64))
            });
            stmts.push(Stmt::Expr(Expr::Assign(
                AssignOp::Set,
                self.alloc_expr(lhs),
                self.alloc_expr(rhs),
            )));
        }
        Expr::StmtExpr {
            stmts,
            value: self.alloc_expr(Expr::Int(0)),
        }
    }

    pub(super) fn ix_extract_vec(
        &mut self,
        ret_ty: Type,
        lane: Type,
        n_out: usize,
        base: Expr,
        src_n: usize,
        offset: usize,
    ) -> Expr {
        let (t, _, st) = self.ix_mat(base, None);
        let src_ty = Self::ix_vty(lane.clone(), src_n);
        let src_tid = self.intern_ty(src_ty);
        let cast = Expr::Cast(src_tid, self.alloc_expr(Expr::Ident(t)));
        let res_ty = Self::ix_vty(lane.clone(), n_out);
        let res = self.alloc_local("", res_ty.clone());
        let entries: Vec<InitEntry> = (0..n_out)
            .map(|i| InitEntry {
                designator: vec![],
                value: Expr::Index(self.alloc_expr(cast.clone()), {
                    self.alloc_expr(Expr::Int((i + offset) as i64))
                }),
            })
            .collect();
        let assign = Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(res)),
            self.alloc_expr(Expr::CompoundLit { sym: res, entries }),
        ));
        let result = Expr::Ident(res);
        let result = if ret_ty == res_ty {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, self.alloc_expr(result))
        };
        Expr::StmtExpr {
            stmts: vec![st, assign],
            value: self.alloc_expr(result),
        }
    }

    pub(super) fn ix_build_vec_from_entries(
        &mut self,
        ret_c_ty: Type,
        lane: Type,
        entries: Vec<Expr>,
        stmts: Vec<Stmt>,
    ) -> Expr {
        let lane_vec = Self::ix_vty(lane.clone(), entries.len());
        let res = self.alloc_local("", lane_vec.clone());
        let lane_tid = self.intern_ty(lane);
        let ientries: Vec<InitEntry> = entries
            .into_iter()
            .map(|v| InitEntry {
                designator: vec![],
                value: Expr::Cast(lane_tid, self.alloc_expr(v)),
            })
            .collect();
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(res)),
            {
                self.alloc_expr(Expr::CompoundLit {
                    sym: res,
                    entries: ientries,
                })
            },
        )));
        let result = Expr::Ident(res);
        let result = if ret_c_ty == lane_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_c_ty);
            Expr::Cast(ret_tid, self.alloc_expr(result))
        };
        Expr::StmtExpr {
            stmts: all,
            value: self.alloc_expr(result),
        }
    }

    pub(super) fn ix_lane_vec_ret(lane_ty: &Type, bytes: usize) -> Type {
        Type::Vector(
            Rc::new(lane_ty.clone()),
            Self::ix_bytes_to_lanes(lane_ty, bytes),
        )
    }

    pub(super) fn ix_suffix_split(canon: &str) -> (&str, Option<&str>) {
        const SUF: &[&str] = &[
            "_epu8", "_epi8", "_epu16", "_epi16", "_epu32", "_epi32", "_epu64", "_epi64x",
            "_epi64", "_ps", "_pd", "_ss", "_sd",
        ];
        for s in SUF {
            if let Some(stem) = canon.strip_suffix(s) {
                return (stem, Some(s));
            }
        }
        (canon, None)
    }

    pub(super) fn ix_scalar_suffix(canon: &str) -> bool {
        canon.ends_with("_ss") || canon.ends_with("_sd")
    }

    pub(super) fn ix_sat(&mut self, a: Expr, b: Expr, ty: &Type, sub: bool) -> Expr {
        let signed = matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64);
        let bits = crate::ast::type_size(ty) * 8;
        let (minv, maxv) = if signed {
            if bits >= 64 {
                (i64::MIN, i64::MAX)
            } else {
                (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
            }
        } else if bits >= 64 {
            (0, i64::MAX)
        } else {
            (0, (1i64 << bits) - 1)
        };
        let op = if sub { BinOp::Sub } else { BinOp::Add };
        if signed && bits < 64 {
            let wide = Expr::Cast(TID_I64, self.alloc_expr(a));
            let wideb = Expr::Cast(TID_I64, self.alloc_expr(b));
            let r = Expr::BinOp(op, self.alloc_expr(wide), self.alloc_expr(wideb));
            let lo = Expr::Cond(
                {
                    let __e7 = self.alloc_expr(r.clone());
                    let __e8 = self.alloc_expr(Expr::Int(minv));

                    self.alloc_expr(Expr::BinOp(BinOp::Lt, __e7, __e8))
                },
                self.alloc_expr(Expr::Int(minv)),
                self.alloc_expr(r.clone()),
            );
            let hi = Expr::Cond(
                {
                    let __e12 = self.alloc_expr(r);
                    let __e13 = self.alloc_expr(Expr::Int(maxv));

                    self.alloc_expr(Expr::BinOp(BinOp::Gt, __e12, __e13))
                },
                self.alloc_expr(Expr::Int(maxv)),
                self.alloc_expr(lo),
            );
            Expr::Cast(TypeInterner::prim_id(ty).unwrap_or(TID_I32), {
                self.alloc_expr(hi)
            })
        } else if !signed && bits < 64 {
            let wide = Expr::Cast(TID_I64, self.alloc_expr(a));
            let wideb = Expr::Cast(TID_I64, self.alloc_expr(b));
            let r = Expr::BinOp(op, self.alloc_expr(wide), self.alloc_expr(wideb));
            let lo = Expr::Cond(
                {
                    let __e22 = self.alloc_expr(r.clone());
                    let __e23 = self.alloc_expr(Expr::Int(0));

                    self.alloc_expr(Expr::BinOp(BinOp::Lt, __e22, __e23))
                },
                self.alloc_expr(Expr::Int(0)),
                self.alloc_expr(r.clone()),
            );
            let hi = Expr::Cond(
                {
                    let __e27 = self.alloc_expr(r);
                    let __e28 = self.alloc_expr(Expr::Int(maxv));

                    self.alloc_expr(Expr::BinOp(BinOp::Gt, __e27, __e28))
                },
                self.alloc_expr(Expr::Int(maxv)),
                self.alloc_expr(lo),
            );
            Expr::Cast(TypeInterner::prim_id(ty).unwrap_or(TID_I32), {
                self.alloc_expr(hi)
            })
        } else {
            // 64-bit saturating: use comparisons that avoid overflow.
            let min_e = Expr::Int(minv);
            let max_e = Expr::Int(maxv);
            if signed {
                // Overflow add: b>0 && a>max-b, or b<0 && a<min-b.
                let (ov_hi, ov_lo) = if sub {
                    // a-b: b<0 && a>max+b; b>0 && a<min+b
                    (
                        Expr::Cond(
                            {
                                let __e33 = self.alloc_expr(b.clone());
                                let __e34 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Lt, __e33, __e34))
                            },
                            {
                                let __e36 = self.alloc_expr(a.clone());
                                let __e37 = self.alloc_expr(max_e.clone());
                                let __e38 = self.alloc_expr(b.clone());
                                let __e39 = self.alloc_expr(Expr::BinOp(BinOp::Add, __e37, __e38));
                                let __e40 = self.alloc_expr(Expr::BinOp(BinOp::Gt, __e36, __e39));
                                let __e41 = self.alloc_expr(Expr::Int(1));
                                let __e42 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cond(__e40, __e41, __e42))
                            },
                            self.alloc_expr(Expr::Int(0)),
                        ),
                        Expr::Cond(
                            {
                                let __e45 = self.alloc_expr(b.clone());
                                let __e46 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Gt, __e45, __e46))
                            },
                            {
                                let __e48 = self.alloc_expr(a.clone());
                                let __e49 = self.alloc_expr(min_e.clone());
                                let __e50 = self.alloc_expr(b.clone());
                                let __e51 = self.alloc_expr(Expr::BinOp(BinOp::Add, __e49, __e50));
                                let __e52 = self.alloc_expr(Expr::BinOp(BinOp::Lt, __e48, __e51));
                                let __e53 = self.alloc_expr(Expr::Int(1));
                                let __e54 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cond(__e52, __e53, __e54))
                            },
                            self.alloc_expr(Expr::Int(0)),
                        ),
                    )
                } else {
                    (
                        Expr::Cond(
                            {
                                let __e57 = self.alloc_expr(b.clone());
                                let __e58 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Gt, __e57, __e58))
                            },
                            {
                                let __e60 = self.alloc_expr(a.clone());
                                let __e61 = self.alloc_expr(max_e.clone());
                                let __e62 = self.alloc_expr(b.clone());
                                let __e63 = self.alloc_expr(Expr::BinOp(BinOp::Sub, __e61, __e62));
                                let __e64 = self.alloc_expr(Expr::BinOp(BinOp::Gt, __e60, __e63));
                                let __e65 = self.alloc_expr(Expr::Int(1));
                                let __e66 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cond(__e64, __e65, __e66))
                            },
                            self.alloc_expr(Expr::Int(0)),
                        ),
                        Expr::Cond(
                            {
                                let __e69 = self.alloc_expr(b.clone());
                                let __e70 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Lt, __e69, __e70))
                            },
                            {
                                let __e72 = self.alloc_expr(a.clone());
                                let __e73 = self.alloc_expr(min_e.clone());
                                let __e74 = self.alloc_expr(b.clone());
                                let __e75 = self.alloc_expr(Expr::BinOp(BinOp::Sub, __e73, __e74));
                                let __e76 = self.alloc_expr(Expr::BinOp(BinOp::Lt, __e72, __e75));
                                let __e77 = self.alloc_expr(Expr::Int(1));
                                let __e78 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cond(__e76, __e77, __e78))
                            },
                            self.alloc_expr(Expr::Int(0)),
                        ),
                    )
                };
                let normal = Expr::BinOp(op, self.alloc_expr(a), self.alloc_expr(b));
                Expr::Cond(
                    {
                        let __e83 = self.alloc_expr(ov_hi);
                        let __e84 = self.alloc_expr(Expr::Int(1));

                        self.alloc_expr(Expr::BinOp(BinOp::Eq, __e83, __e84))
                    },
                    self.alloc_expr(max_e),
                    {
                        let __e87 = self.alloc_expr(ov_lo);
                        let __e88 = self.alloc_expr(Expr::Int(1));
                        let __e89 = self.alloc_expr(Expr::BinOp(BinOp::Eq, __e87, __e88));
                        let __e90 = self.alloc_expr(min_e);
                        let __e91 = self.alloc_expr(normal);

                        self.alloc_expr(Expr::Cond(__e89, __e90, __e91))
                    },
                )
            } else {
                // Unsigned 64 saturating add/sub.
                let a64 = Expr::Cast(TID_U64, self.alloc_expr(a));
                let b64 = Expr::Cast(TID_U64, self.alloc_expr(b));
                let max_u = Expr::UInt(u64::MAX);
                if sub {
                    Expr::Cond(
                        {
                            let __e95 = self.alloc_expr(a64.clone());
                            let __e96 = self.alloc_expr(b64.clone());

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e95, __e96))
                        },
                        self.alloc_expr(Expr::Int(0)),
                        {
                            let __e99 = self.alloc_expr(a64);
                            let __e100 = self.alloc_expr(b64);

                            self.alloc_expr(Expr::BinOp(BinOp::Sub, __e99, __e100))
                        },
                    )
                } else {
                    let sum = Expr::BinOp(BinOp::Add, self.alloc_expr(a64.clone()), {
                        self.alloc_expr(b64.clone())
                    });
                    Expr::Cond(
                        {
                            let __e104 = self.alloc_expr(sum.clone());
                            let __e105 = self.alloc_expr(a64);

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e104, __e105))
                        },
                        {
                            let __e107 = self.alloc_expr(max_u);

                            self.alloc_expr(Expr::Cast(
                                TypeInterner::prim_id(ty).unwrap_or(TID_I32),
                                __e107,
                            ))
                        },
                        self.alloc_expr(sum),
                    )
                }
            }
        }
    }

    pub(super) fn ix_expand_x86(
        &mut self,
        orig: &str,
        bytes: usize,
        canon: &str,
        args: Vec<Expr>,
    ) -> Result<Expr, String> {
        let lane = Self::ix_lane_ty(canon).unwrap_or(Type::I64);
        let n = Self::ix_bytes_to_lanes(&lane, bytes);
        let ret_int = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
        let ret_lane = Self::ix_lane_vec_ret(&lane, bytes);
        let scalar_op = Self::ix_scalar_suffix(canon);
        let (stem, _suf) = Self::ix_suffix_split(canon);
        let bsize = crate::ast::type_size(&lane).max(1);

        // Zero / undefined
        if canon.starts_with("setzero") || canon.starts_with("undefined") || canon == "zeroall" {
            let lt = if canon.contains("_ps") {
                Type::F32
            } else if canon.contains("_pd") {
                Type::F64
            } else {
                Type::I64
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ret = if matches!(lt, Type::F32 | Type::F64) {
                Self::ix_vty(lt.clone(), nn)
            } else {
                ret_int
            };
            let lt_id = self.intern_ty(lt.clone());
            let entries = (0..nn)
                .map(|_| Expr::Cast(lt_id, self.alloc_expr(Expr::Int(0))))
                .collect::<Vec<_>>();
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![]));
        }
        // Broadcast a scalar to all lanes.
        if canon.starts_with("set1") {
            if args.len() != 1 {
                return Err(format!("{} expects 1 argument", orig));
            }
            return self.ix_map_vec(ret_lane, lane, n, &args, |_, _, v| Ok(v[0].clone()));
        }
        // Full set / setr constructors.
        if canon.starts_with("set_") || canon.starts_with("setr_") {
            let mut stmts = Vec::new();
            let mut vals = Vec::new();
            for a in args.into_iter() {
                let (t, _, st) = self.ix_mat(a, None);
                stmts.push(st);
                vals.push(Expr::Ident(t));
            }
            if !canon.starts_with("setr_") {
                vals.reverse();
            }
            while vals.len() < n {
                vals.push(Expr::Int(0));
            }
            vals.truncate(n);
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, vals, stmts));
        }
        // Load/store
        if canon.starts_with("load")
            || canon.starts_with("lddqu")
            || canon.starts_with("stream_load")
        {
            if args.is_empty() {
                return Err(format!("{} expects a pointer", orig));
            }
            let lt = if canon.contains("si") {
                Type::I64
            } else {
                lane.clone()
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let rt = if matches!(lt, Type::F32 | Type::F64) {
                Self::ix_vty(lt.clone(), nn)
            } else {
                Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1))
            };
            return Ok(self.ix_load_vec(
                rt,
                lt,
                nn,
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
            ));
        }
        if canon.starts_with("store") || canon.starts_with("stream_store") {
            if args.len() < 2 {
                return Err(format!("{} expects pointer and value", orig));
            }
            let mut it = args.into_iter();
            let ptr = it.next().ok_or("intrinsic: missing argument")?;
            let val = it.next().ok_or("intrinsic: missing argument")?;
            let lt = if canon.contains("si") {
                Type::I64
            } else {
                lane.clone()
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            return Ok(self.ix_store_vec(lt, nn, ptr, val));
        }
        // Reinterpret casts.
        if canon.starts_with("cast") {
            if args.len() != 1 {
                return Err(format!("{} expects 1 argument", orig));
            }
            let rt = if canon.ends_with("_ps") {
                Self::ix_vty(Type::F32, Self::ix_bytes_to_lanes(&Type::F32, bytes))
            } else if canon.ends_with("_pd") {
                Self::ix_vty(Type::F64, Self::ix_bytes_to_lanes(&Type::F64, bytes))
            } else if canon.contains("epi8") {
                Self::ix_vty(Type::I8, Self::ix_bytes_to_lanes(&Type::I8, bytes))
            } else if canon.contains("epi16") {
                Self::ix_vty(Type::I16, Self::ix_bytes_to_lanes(&Type::I16, bytes))
            } else if canon.contains("epi32") {
                Self::ix_vty(Type::I32, Self::ix_bytes_to_lanes(&Type::I32, bytes))
            } else {
                Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1))
            };
            let rt_id = self.intern_ty(rt);
            return Ok(Expr::Cast(rt_id, {
                self.alloc_expr(
                    args.into_iter()
                        .next()
                        .ok_or("intrinsic: missing argument")?,
                )
            }));
        }
        // Broadcast memory/register forms.
        if canon.starts_with("broadcast_ss") || canon.starts_with("broadcast_sd") {
            let lt = if canon.starts_with("broadcast_ss") {
                Type::F32
            } else {
                Type::F64
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args
                .into_iter()
                .next()
                .ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let ld = Expr::Index(self.alloc_expr(Expr::Ident(pt)), {
                self.alloc_expr(Expr::Int(0))
            });
            let entries = (0..nn).map(|_| ld.clone()).collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        if canon.starts_with("broadcast_ps") || canon.starts_with("broadcast_f32x4") {
            let lt = Type::F32;
            let srcn = 4usize;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args
                .into_iter()
                .next()
                .ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let p = Expr::Ident(pt);
            let entries = (0..nn)
                .map(|i| {
                    Expr::Index(self.alloc_expr(p.clone()), {
                        self.alloc_expr(Expr::Int((i % srcn) as i64))
                    })
                })
                .collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        if canon.starts_with("broadcast_pd") || canon.starts_with("broadcast_f64x2") {
            let lt = Type::F64;
            let srcn = 2usize;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let ptr = args
                .into_iter()
                .next()
                .ok_or_else(|| format!("{} expects 1 argument", orig))?;
            let (pt, st) = self.ix_mat_ptr(ptr, &lt);
            let p = Expr::Ident(pt);
            let entries = (0..nn)
                .map(|i| {
                    Expr::Index(self.alloc_expr(p.clone()), {
                        self.alloc_expr(Expr::Int((i % srcn) as i64))
                    })
                })
                .collect();
            let ret = Self::ix_vty(lt.clone(), nn);
            return Ok(self.ix_build_vec_from_entries(ret, lt, entries, vec![st]));
        }
        // 128-bit half insert/extract and permute2x128.
        if canon.starts_with("extractf128") || canon.starts_with("extracti128") {
            let lt = if canon.contains("pd") {
                Type::F64
            } else if canon.contains("ps") {
                Type::F32
            } else {
                Type::I64
            };
            let srcn = Self::ix_bytes_to_lanes(&lt, bytes);
            let out_bytes = 16;
            let outn = Self::ix_bytes_to_lanes(&lt, out_bytes);
            let imm = args
                .get(1)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0) as usize;
            let off = if imm & 1 != 0 { outn } else { 0 };
            let rt = Self::ix_vty(lt.clone(), outn);
            return Ok(self.ix_extract_vec(
                rt,
                lt,
                outn,
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                srcn,
                off,
            ));
        }
        if canon.starts_with("insertf128") || canon.starts_with("inserti128") {
            let lt = if canon.contains("pd") {
                Type::F64
            } else if canon.contains("ps") {
                Type::F32
            } else {
                Type::I64
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let half = nn / 2;
            let imm = args
                .get(2)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0) as usize;
            let off = if imm & 1 != 0 { half } else { 0 };
            let a = args[0].clone();
            let b = args[1].clone();
            let (ta, _, sa) = self.ix_mat(a, Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(b, Some(Self::ix_vty(lt.clone(), half)));
            let ca_tid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let cb_tid = self.intern_ty(Self::ix_vty(lt.clone(), half));
            let ca = Expr::Cast(ca_tid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(cb_tid, self.alloc_expr(Expr::Ident(tb)));
            let entries: Vec<Expr> = (0..nn)
                .map(|i| {
                    if i >= off && i < off + half {
                        Expr::Index(self.alloc_expr(cb.clone()), {
                            self.alloc_expr(Expr::Int((i - off) as i64))
                        })
                    } else {
                        Expr::Index(self.alloc_expr(ca.clone()), {
                            self.alloc_expr(Expr::Int(i as i64))
                        })
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(ret_lane, lt, entries, vec![sa, sb]));
        }
        if canon.starts_with("permute2f128") || canon.starts_with("permute2x128") {
            let lt = if canon.contains("pd") {
                Type::F64
            } else if canon.contains("ps") {
                Type::F32
            } else {
                Type::I64
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let half = nn / 2;
            let imm = args
                .get(2)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0);
            let a = args[0].clone();
            let b = args[1].clone();
            let (ta, _, sa) = self.ix_mat(a, Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(b, Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for lane_i in 0..nn {
                let sel = if lane_i < half {
                    imm & 0xf
                } else {
                    (imm >> 4) & 0xf
                };
                let val = if sel & 0x8 != 0 {
                    Expr::Int(0)
                } else {
                    let src = if sel & 0x2 != 0 {
                        cb.clone()
                    } else {
                        ca.clone()
                    };
                    let off = if sel & 0x1 != 0 { half } else { 0 };
                    Expr::Index(self.alloc_expr(src), {
                        self.alloc_expr(Expr::Int((off + (lane_i % half)) as i64))
                    })
                };
                entries.push(val);
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lt, entries, vec![sa, sb]));
        }
        // Extract lane (scalar result).
        if canon.starts_with("extract_epi")
            || (canon.starts_with("extract_") && canon.ends_with("_pd"))
        {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let imm = self.const_eval_ice(&args[1]).unwrap_or(0) as usize;
            let lt = if canon.ends_with("_pd") {
                Type::F64
            } else {
                lane.clone()
            };
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let val = Expr::Index(self.alloc_expr(cv), {
                self.alloc_expr(Expr::Int((imm % nn) as i64))
            });
            let ret = if matches!(
                lt,
                Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32
            ) {
                Type::I32
            } else if lt == Type::U32 {
                Type::U32
            } else if matches!(lt, Type::I64 | Type::U64) {
                lt.clone()
            } else {
                lt.clone()
            };
            let ret_tid = self.intern_ty(ret);
            let val_id = self.alloc_expr(val);
            let val_cast = self.alloc_expr(Expr::Cast(ret_tid, val_id));
            return Ok(Expr::StmtExpr {
                stmts: vec![st],
                value: val_cast,
            });
        }
        // Insert scalar into lane.
        if canon.starts_with("insert_epi") {
            if args.len() < 3 {
                return Err(format!("{} expects 3 arguments", orig));
            }
            let imm = self.const_eval_ice(&args[2]).unwrap_or(0) as usize % n;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tx, _, sx) = self.ix_mat(args[1].clone(), None);
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let lane_tid = self.intern_ty(lane.clone());
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let entries: Vec<Expr> = (0..n)
                .map(|i| {
                    if i == imm {
                        Expr::Cast(lane_tid, self.alloc_expr(Expr::Ident(tx)))
                    } else {
                        Expr::Index(self.alloc_expr(ca.clone()), {
                            self.alloc_expr(Expr::Int(i as i64))
                        })
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sx]));
        }
        // movemask (scalar)
        if canon.starts_with("movemask") {
            if args.len() != 1 {
                return Err(format!("{} expects 1 argument", orig));
            }
            let src_ty = if canon.contains("epi8") {
                Type::I8
            } else if canon.contains("epi32") {
                Type::I32
            } else if canon.contains("epi64") {
                Type::I64
            } else if canon.contains("_pd") {
                Type::F64
            } else {
                Type::F32
            };
            let sn = Self::ix_bytes_to_lanes(&src_ty, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(src_ty.clone(), sn)));
            let sv_tid = self.intern_ty(Self::ix_vty(src_ty.clone(), sn));
            let cv = Expr::Cast(sv_tid, self.alloc_expr(Expr::Ident(t)));
            let mut acc: Option<Expr> = None;
            for i in 0..sn.min(64) {
                let lane_v = Expr::Index(self.alloc_expr(cv.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                });
                let sign_cond = if matches!(src_ty, Type::F32 | Type::F64) {
                    let bits_t = if matches!(src_ty, Type::F32) {
                        Type::I32
                    } else {
                        Type::I64
                    };
                    let bn = Self::ix_bytes_to_lanes(&bits_t, bytes);
                    let bt_tid = self.intern_ty(Self::ix_vty(bits_t, bn));
                    let bt = Expr::Cast(bt_tid, self.alloc_expr(Expr::Ident(t)));
                    let bv = Expr::Index(self.alloc_expr(bt), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    Expr::BinOp(BinOp::Lt, self.alloc_expr(bv), {
                        self.alloc_expr(Expr::Int(0))
                    })
                } else {
                    Expr::BinOp(BinOp::Lt, self.alloc_expr(lane_v), {
                        self.alloc_expr(Expr::Int(0))
                    })
                };
                let bit = Expr::Cond(
                    self.alloc_expr(sign_cond),
                    self.alloc_expr(Expr::Int(1i64 << i)),
                    self.alloc_expr(Expr::Int(0)),
                );
                acc = Some(match acc {
                    Some(a) => Expr::BinOp(BinOp::BitOr, self.alloc_expr(a), self.alloc_expr(bit)),
                    None => bit,
                });
            }
            let v = acc.unwrap_or(Expr::Int(0));
            return Ok(Expr::StmtExpr {
                stmts: vec![st],
                value: self.alloc_expr(v),
            });
        }
        // testz / testc / test_*
        if canon.starts_with("testz")
            || canon.starts_with("testc")
            || canon.starts_with("test_")
            || canon.starts_with("testn")
        {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let nn = (bytes / 8).max(1);
            let it = Type::I64;
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(it.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(it.clone(), nn)));
            let it_tid = self.intern_ty(Self::ix_vty(it, nn));
            let ca = Expr::Cast(it_tid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(it_tid, self.alloc_expr(Expr::Ident(tb)));
            let complement = canon.starts_with("testc") || canon.starts_with("testn");
            let mut any: Option<Expr> = None;
            for i in 0..nn {
                let av = Expr::Index(self.alloc_expr(ca.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                });
                let bv = Expr::Index(self.alloc_expr(cb.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                });
                let aa = if complement {
                    Expr::UnaryOp(UnOp::BitNot, self.alloc_expr(av))
                } else {
                    av
                };
                let part = Expr::BinOp(BinOp::BitAnd, self.alloc_expr(aa), self.alloc_expr(bv));
                let nz = Expr::Cond(
                    {
                        let __e82 = self.alloc_expr(part);
                        let __e83 = self.alloc_expr(Expr::Int(0));

                        self.alloc_expr(Expr::BinOp(BinOp::Ne, __e82, __e83))
                    },
                    self.alloc_expr(Expr::Int(1)),
                    self.alloc_expr(Expr::Int(0)),
                );
                any = Some(match any {
                    Some(a) => Expr::BinOp(BinOp::BitOr, self.alloc_expr(a), self.alloc_expr(nz)),
                    None => nz,
                });
            }
            let nzv = any.unwrap_or(Expr::Int(0));
            let res = Expr::BinOp(BinOp::Eq, self.alloc_expr(nzv), {
                self.alloc_expr(Expr::Int(0))
            });
            let v = Expr::Cond(
                self.alloc_expr(res),
                self.alloc_expr(Expr::Int(1)),
                self.alloc_expr(Expr::Int(0)),
            );
            return Ok(Expr::StmtExpr {
                stmts: vec![sa, sb],
                value: self.alloc_expr(v),
            });
        }
        // Float compare mask intrinsics (produce all-ones bit mask lanes).
        if matches!(
            stem,
            "cmpeq" | "cmplt" | "cmple" | "cmpgt" | "cmpge" | "cmpneq" | "cmpnlt" | "cmpnle"
        ) && matches!(lane, Type::F32 | Type::F64)
        {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let (syms, is_vec, stmts) = self.ix_mat_lane_vec(&args, &lane, n);
            let mask_lane = if matches!(lane, Type::F32) {
                Type::I32
            } else {
                Type::I64
            };
            let mut entries = Vec::new();
            for i in 0..n {
                let v = self.ix_lane_vals(&syms, &is_vec, i);
                let cond = if stem == "cmpeq" {
                    BinOp::Eq
                } else if stem == "cmplt" || stem == "cmpnlt" {
                    BinOp::Lt
                } else if stem == "cmple" || stem == "cmpnle" {
                    BinOp::Le
                } else if stem == "cmpgt" {
                    BinOp::Gt
                } else if stem == "cmpge" {
                    BinOp::Ge
                } else {
                    BinOp::Ne
                };
                let mut c = Expr::BinOp(cond, self.alloc_expr(v[0].clone()), {
                    self.alloc_expr(v[1].clone())
                });
                if stem == "cmpnlt" {
                    c = Expr::BinOp(BinOp::Ge, self.alloc_expr(v[0].clone()), {
                        self.alloc_expr(v[1].clone())
                    });
                }
                if stem == "cmpnle" {
                    c = Expr::BinOp(BinOp::Gt, self.alloc_expr(v[0].clone()), {
                        self.alloc_expr(v[1].clone())
                    });
                }
                entries.push(Expr::Cond(
                    self.alloc_expr(c),
                    self.alloc_expr(Expr::Int(-1)),
                    self.alloc_expr(Expr::Int(0)),
                ));
            }
            let ret = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let res = self.ix_build_vec_from_entries(
                Self::ix_vty(mask_lane.clone(), n),
                mask_lane,
                entries,
                stmts,
            );
            return Ok(Expr::Cast(ret, self.alloc_expr(res)));
        }
        // cmp_ps/pd with predicate immediate.
        if stem == "cmp" && matches!(lane, Type::F32 | Type::F64) {
            if args.len() < 3 {
                return Err(format!("{} expects 3 arguments", orig));
            }
            let pred = self.const_eval_ice(&args[2]).unwrap_or(0);
            let (syms, is_vec, stmts) = self.ix_mat_lane_vec(&args[..2], &lane, n);
            let mask_lane = if matches!(lane, Type::F32) {
                Type::I32
            } else {
                Type::I64
            };
            let mut entries = Vec::new();
            for i in 0..n {
                let v = self.ix_lane_vals(&syms, &is_vec, i);
                let (op, inv) = match pred & 0xf {
                    0 => (BinOp::Eq, false),
                    1 => (BinOp::Lt, false),
                    2 => (BinOp::Le, false),
                    4 => (BinOp::Ne, false),
                    5 => (BinOp::Lt, true),
                    6 => (BinOp::Le, true),
                    8 => (BinOp::Eq, true),
                    9 => (BinOp::Lt, true),
                    10 => (BinOp::Le, true),
                    12 => (BinOp::Ne, false),
                    13 => (BinOp::Ge, false),
                    14 => (BinOp::Gt, false),
                    3 | 7 => (BinOp::Eq, false),
                    _ => (BinOp::Eq, true),
                };
                let mut c = Expr::BinOp(op, self.alloc_expr(v[0].clone()), {
                    self.alloc_expr(v[1].clone())
                });
                if pred & 0xf == 9 {
                    c = Expr::BinOp(BinOp::Ge, self.alloc_expr(v[0].clone()), {
                        self.alloc_expr(v[1].clone())
                    });
                }
                if pred & 0xf == 10 {
                    c = Expr::BinOp(BinOp::Gt, self.alloc_expr(v[0].clone()), {
                        self.alloc_expr(v[1].clone())
                    });
                }
                if matches!(pred & 0xf, 11) {
                    c = Expr::BinOp(BinOp::Eq, self.alloc_expr(Expr::Int(0)), {
                        self.alloc_expr(Expr::Int(1))
                    });
                }
                if matches!(pred & 0xf, 15) {
                    c = Expr::BinOp(BinOp::Eq, self.alloc_expr(Expr::Int(0)), {
                        self.alloc_expr(Expr::Int(0))
                    });
                }
                let val = if matches!(pred & 0xf, 11) {
                    Expr::Int(0)
                } else if matches!(pred & 0xf, 15) {
                    Expr::Int(-1)
                } else if inv {
                    Expr::Cond(self.alloc_expr(c), self.alloc_expr(Expr::Int(0)), {
                        self.alloc_expr(Expr::Int(-1))
                    })
                } else {
                    Expr::Cond(
                        self.alloc_expr(c),
                        self.alloc_expr(Expr::Int(-1)),
                        self.alloc_expr(Expr::Int(0)),
                    )
                };
                entries.push(val);
            }
            let ret = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let res = self.ix_build_vec_from_entries(
                Self::ix_vty(mask_lane.clone(), n),
                mask_lane,
                entries,
                stmts,
            );
            return Ok(Expr::Cast(ret, self.alloc_expr(res)));
        }
        // Integer comparisons.
        if matches!(stem, "cmpeq" | "cmpgt") && !matches!(lane, Type::F32 | Type::F64) {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, _, v| {
                let (a, b) = (v[0].clone(), v[1].clone());
                let cond = if stem == "cmpeq" {
                    Expr::BinOp(BinOp::Eq, p.alloc_expr(a), p.alloc_expr(b))
                } else if unsigned {
                    let ut = if matches!(lane, Type::U8) {
                        Type::U32
                    } else if matches!(lane, Type::U16) {
                        Type::U32
                    } else {
                        Type::U64
                    };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap_or(TID_U32);
                    let shift = if matches!(lane, Type::U8) {
                        24
                    } else if matches!(lane, Type::U16) {
                        16
                    } else {
                        0
                    };
                    let mut to_unsigned = |e: Expr| -> Expr {
                        let c = Expr::Cast(ut_tid, p.alloc_expr(e));
                        if shift > 0 {
                            let s = Expr::Cast(ut_tid, p.alloc_expr(c));
                            // convert signed narrow to unsigned by masking
                            let mask = if matches!(lane, Type::U8) {
                                0xffi64
                            } else {
                                0xffffi64
                            };
                            Expr::BinOp(BinOp::BitAnd, p.alloc_expr(s), {
                                p.alloc_expr(Expr::Int(mask))
                            })
                        } else {
                            c
                        }
                    };
                    let ua = to_unsigned(a);
                    let ub = to_unsigned(b);
                    Expr::BinOp(BinOp::Gt, p.alloc_expr(ua), p.alloc_expr(ub))
                } else {
                    Expr::BinOp(BinOp::Gt, p.alloc_expr(a), p.alloc_expr(b))
                };
                Ok(Expr::Cond(
                    p.alloc_expr(cond),
                    p.alloc_expr(Expr::Int(-1)),
                    p.alloc_expr(Expr::Int(0)),
                ))
            });
        }
        // Basic elementwise binary arithmetic.
        let binop = match stem {
            "add" => Some(BinOp::Add),
            "sub" => Some(BinOp::Sub),
            "mul" | "mullo" => Some(BinOp::Mul),
            "div" => {
                if matches!(lane, Type::F32 | Type::F64) {
                    Some(BinOp::Div)
                } else {
                    None
                }
            }
            "and" => Some(BinOp::BitAnd),
            "or" => Some(BinOp::BitOr),
            "xor" => Some(BinOp::BitXor),
            _ => None,
        };
        if let Some(op) = binop {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, _, v| {
                Ok(Expr::BinOp(op, p.alloc_expr(v[0].clone()), {
                    p.alloc_expr(v[1].clone())
                }))
            });
        }
        if stem == "andnot" {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, |p, _, v| {
                Ok(Expr::BinOp(
                    BinOp::BitAnd,
                    {
                        let __e136 = p.alloc_expr(v[0].clone());

                        p.alloc_expr(Expr::UnaryOp(UnOp::BitNot, __e136))
                    },
                    p.alloc_expr(v[1].clone()),
                ))
            });
        }
        if stem == "min" || stem == "max" {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |__p, _, v| {
                let (mut a, mut b) = (v[0].clone(), v[1].clone());
                if unsigned && matches!(lane, Type::U8 | Type::U16 | Type::U32) {
                    let ut = if matches!(lane, Type::U8) {
                        Type::U32
                    } else if matches!(lane, Type::U16) {
                        Type::U32
                    } else {
                        Type::U32
                    };
                    let mask = if matches!(lane, Type::U8) {
                        0xffi64
                    } else if matches!(lane, Type::U16) {
                        0xffffi64
                    } else {
                        0xffff_ffffi64
                    };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap_or(TID_U32);
                    a = Expr::BinOp(
                        BinOp::BitAnd,
                        {
                            let __e139 = __p.alloc_expr(a);

                            __p.alloc_expr(Expr::Cast(ut_tid, __e139))
                        },
                        __p.alloc_expr(Expr::Int(mask)),
                    );
                    b = Expr::BinOp(
                        BinOp::BitAnd,
                        {
                            let __e142 = __p.alloc_expr(b);

                            __p.alloc_expr(Expr::Cast(ut_tid, __e142))
                        },
                        __p.alloc_expr(Expr::Int(mask)),
                    );
                }
                let cmp = if stem == "min" { BinOp::Lt } else { BinOp::Gt };
                Ok(Expr::Cond(
                    {
                        let __e145 = __p.alloc_expr(a.clone());
                        let __e146 = __p.alloc_expr(b.clone());

                        __p.alloc_expr(Expr::BinOp(cmp, __e145, __e146))
                    },
                    __p.alloc_expr(a),
                    __p.alloc_expr(b),
                ))
            });
        }
        if stem == "sqrt" {
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, |p, _, v| {
                Ok(p.ix_sqrt(v[0].clone(), &lane))
            });
        }
        if stem == "rcp" || stem == "rsqrt" {
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, _, v| {
                let one = Expr::Cast(TypeInterner::prim_id(&lane).unwrap_or(TID_I32), {
                    p.alloc_expr(Expr::Int(1))
                });
                let x = if stem == "rsqrt" {
                    p.ix_sqrt(v[0].clone(), &lane)
                } else {
                    v[0].clone()
                };
                Ok(Expr::BinOp(BinOp::Div, p.alloc_expr(one), {
                    p.alloc_expr(x)
                }))
            });
        }
        if stem == "abs" || stem == "neg" {
            if args.is_empty() {
                return Err(format!("{} expects 1 argument", orig));
            }
            let is_float_abs = stem == "abs" && matches!(lane, Type::F32 | Type::F64);
            let unsigned = matches!(lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |__p, _, v| {
                let x = v[0].clone();
                if stem == "neg" {
                    return Ok(Expr::UnaryOp(UnOp::Neg, __p.alloc_expr(x)));
                }
                if unsigned {
                    return Ok(x);
                }
                let _ = is_float_abs;
                Ok(Expr::Cond(
                    {
                        let __e154 = __p.alloc_expr(x.clone());
                        let __e155 = __p.alloc_expr(Expr::Int(0));
                        let __e156 = __p.alloc_expr(Expr::Cast(
                            TypeInterner::prim_id(&lane).unwrap_or(TID_I32),
                            __e155,
                        ));

                        __p.alloc_expr(Expr::BinOp(BinOp::Lt, __e154, __e156))
                    },
                    {
                        let __e158 = __p.alloc_expr(x.clone());

                        __p.alloc_expr(Expr::UnaryOp(UnOp::Neg, __e158))
                    },
                    __p.alloc_expr(x),
                ))
            });
        }
        if stem == "adds" || stem == "subs" {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let sub = stem == "subs";
            let ty = lane.clone();
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |__p, _, v| {
                Ok(__p.ix_sat(v[0].clone(), v[1].clone(), &ty, sub))
            });
        }
        if stem == "avg" {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let ty = lane.clone();
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |__p, _, v| {
                let wide = if matches!(ty, Type::U8) {
                    Type::U32
                } else {
                    Type::U32
                };
                let wide_tid = TypeInterner::prim_id(&wide).unwrap_or(TID_I64);
                let a = Expr::Cast(wide_tid, __p.alloc_expr(v[0].clone()));
                let b = Expr::Cast(wide_tid, __p.alloc_expr(v[1].clone()));
                let s = Expr::BinOp(
                    BinOp::Add,
                    {
                        let __e163 = __p.alloc_expr(a);
                        let __e164 = __p.alloc_expr(b);

                        __p.alloc_expr(Expr::BinOp(BinOp::Add, __e163, __e164))
                    },
                    __p.alloc_expr(Expr::Int(1)),
                );
                Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap_or(TID_I32), {
                    let __e167 = __p.alloc_expr(s);
                    let __e168 = __p.alloc_expr(Expr::Int(1));

                    __p.alloc_expr(Expr::BinOp(BinOp::Shr, __e167, __e168))
                }))
            });
        }
        if stem == "mulhi" {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let ty = lane.clone();
            let bits = bsize * 8;
            let wide = if bits <= 16 {
                Type::I32
            } else if bits == 32 {
                Type::I64
            } else {
                Type::I64
            };
            let unsigned = matches!(ty, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, _, v| {
                let (a, b) = if unsigned {
                    let ut = if bits <= 16 { Type::U32 } else { Type::U64 };
                    let mask = if bits <= 16 {
                        0xffffi64
                    } else {
                        0xffff_ffffi64
                    };
                    let ut_tid = TypeInterner::prim_id(&ut).unwrap_or(TID_U32);
                    let ca = Expr::BinOp(
                        BinOp::BitAnd,
                        {
                            let __e170 = p.alloc_expr(v[0].clone());

                            p.alloc_expr(Expr::Cast(ut_tid, __e170))
                        },
                        p.alloc_expr(Expr::Int(mask)),
                    );
                    let cb = Expr::BinOp(
                        BinOp::BitAnd,
                        {
                            let __e173 = p.alloc_expr(v[1].clone());

                            p.alloc_expr(Expr::Cast(ut_tid, __e173))
                        },
                        p.alloc_expr(Expr::Int(mask)),
                    );
                    (ca, cb)
                } else {
                    let w_tid = TypeInterner::prim_id(&wide).unwrap_or(TID_I64);
                    (
                        Expr::Cast(w_tid, p.alloc_expr(v[0].clone())),
                        Expr::Cast(w_tid, p.alloc_expr(v[1].clone())),
                    )
                };
                let wt = if unsigned {
                    if bits <= 16 {
                        Type::U32
                    } else {
                        Type::U64
                    }
                } else {
                    wide.clone()
                };
                let wt_tid = TypeInterner::prim_id(&wt).unwrap_or(TID_I64);
                let prod = Expr::BinOp(
                    BinOp::Mul,
                    {
                        let __e178 = p.alloc_expr(a);

                        p.alloc_expr(Expr::Cast(wt_tid, __e178))
                    },
                    {
                        let __e180 = p.alloc_expr(b);

                        p.alloc_expr(Expr::Cast(wt_tid, __e180))
                    },
                );
                let sh = if bits == 16 {
                    16
                } else if bits == 32 {
                    32
                } else {
                    0
                };
                Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap_or(TID_I32), {
                    let __e182 = p.alloc_expr(prod);
                    let __e183 = p.alloc_expr(Expr::Int(sh));

                    p.alloc_expr(Expr::BinOp(BinOp::Shr, __e182, __e183))
                }))
            });
        }
        // Constant / variable shifts.
        if matches!(stem, "slli" | "srli" | "srai" | "sllv" | "srlv" | "srav") {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let ty = lane.clone();
            let bits = bsize * 8;
            let wide_u = if bits <= 8 {
                Type::U32
            } else if bits <= 16 {
                Type::U32
            } else if bits == 32 {
                Type::U32
            } else {
                Type::U64
            };
            let wide_s = if bits <= 32 { Type::I32 } else { Type::I64 };
            let is_left = stem == "slli" || stem == "sllv";
            let is_arith = stem == "srai" || stem == "srav";
            let is_var = stem.ends_with('v');
            if !is_var {
                let sh = self.const_eval_ice(&args[1]).unwrap_or(0);
                return self.ix_map_vec(ret_lane, lane.clone(), n, &args[..1], move |__p, _, v| {
                    let x = if is_left || !is_arith {
                        Expr::Cast(TypeInterner::prim_id(&wide_u).unwrap_or(TID_U64), {
                            __p.alloc_expr(v[0].clone())
                        })
                    } else {
                        Expr::Cast(TypeInterner::prim_id(&wide_s).unwrap_or(TID_I64), {
                            __p.alloc_expr(v[0].clone())
                        })
                    };
                    let op = if is_left { BinOp::Shl } else { BinOp::Shr };
                    Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap_or(TID_I32), {
                        let __e187 = __p.alloc_expr(x);
                        let __e188 = __p.alloc_expr(Expr::Int(sh));

                        __p.alloc_expr(Expr::BinOp(op, __e187, __e188))
                    }))
                });
            } else {
                // variable shift: second arg is vector of counts
                return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |__p, _, v| {
                    let mask = if bits == 64 {
                        63
                    } else if bits == 32 {
                        31
                    } else if bits == 16 {
                        15
                    } else {
                        7
                    };
                    let cnt = Expr::BinOp(
                        BinOp::BitAnd,
                        {
                            let __e190 = __p.alloc_expr(v[1].clone());

                            __p.alloc_expr(Expr::Cast(
                                TypeInterner::prim_id(&wide_s).unwrap_or(TID_I64),
                                __e190,
                            ))
                        },
                        __p.alloc_expr(Expr::Int(mask)),
                    );
                    let x = if is_left || !is_arith {
                        Expr::Cast(TypeInterner::prim_id(&wide_u).unwrap_or(TID_U64), {
                            __p.alloc_expr(v[0].clone())
                        })
                    } else {
                        Expr::Cast(TypeInterner::prim_id(&wide_s).unwrap_or(TID_I64), {
                            __p.alloc_expr(v[0].clone())
                        })
                    };
                    let op = if is_left { BinOp::Shl } else { BinOp::Shr };
                    Ok(Expr::Cast(TypeInterner::prim_id(&ty).unwrap_or(TID_I32), {
                        let __e195 = __p.alloc_expr(x);
                        let __e196 = __p.alloc_expr(cnt);

                        __p.alloc_expr(Expr::BinOp(op, __e195, __e196))
                    }))
                });
            }
        }
        // Shuffle / permute / blend family.
        if stem.starts_with("shuffle_epi32")
            || stem == "permute_ps"
            || stem == "permute_pd"
            || stem.starts_with("shuffle_ps")
            || stem.starts_with("shuffle_pd")
        {
            // stem is already suffix-stripped; handle canonical names below
        }
        if canon.starts_with("shuffle_epi32") {
            let imm = args
                .get(1)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0);
            let l = 4usize;
            let per = 16 / bsize;
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let sel = ((imm >> (2 * j)) & 3) as usize;
                entries.push(Expr::Index(self.alloc_expr(cv.clone()), {
                    self.alloc_expr(Expr::Int((block * per + sel) as i64))
                }));
            }
            let _ = l;
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![st]));
        }
        if canon.starts_with("shuffle_ps") || canon.starts_with("shuffle_pd") {
            let imm = args
                .get(2)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0);
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let per = 16 / bsize;
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let (src, li) = if matches!(lane, Type::F32) {
                    let sel = ((imm >> (2 * j)) & 3) as usize;
                    (
                        if sel >= 2 { cb.clone() } else { ca.clone() },
                        if sel >= 2 { sel - 2 } else { sel },
                    )
                } else {
                    let sel = ((imm >> j) & 1) as usize;
                    (if sel == 1 { cb.clone() } else { ca.clone() }, j)
                };
                entries.push(Expr::Index(self.alloc_expr(src), {
                    self.alloc_expr(Expr::Int((block * per + li) as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        if canon.starts_with("permute_ps") || canon.starts_with("permute_pd") {
            let imm = args
                .get(1)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let per = 16 / bsize;
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let j = i % per;
                let (base, sel) = if matches!(lane, Type::F32) {
                    (block * per, ((imm >> (2 * j)) & 3) as usize)
                } else {
                    // pd: one selector bit per lane inside each 128 pair
                    let bit_shift = if bytes == 16 { j } else { i };
                    (block * per, ((imm >> bit_shift) & 1) as usize)
                };
                entries.push(Expr::Index(self.alloc_expr(cv.clone()), {
                    self.alloc_expr(Expr::Int((base + sel).min(n - 1) as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![st]));
        }
        if canon.starts_with("shuffle_epi8") || canon.starts_with("pshufb") {
            let lt = Type::I8;
            let nn = Self::ix_bytes_to_lanes(&lt, bytes);
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lt.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(lt.clone(), nn));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..nn {
                let block = (i / 16) * 16;
                let idx = Expr::Cast(TID_I32, {
                    let __e210 = self.alloc_expr(cb.clone());
                    let __e211 = self.alloc_expr(Expr::Int(i as i64));

                    self.alloc_expr(Expr::Index(__e210, __e211))
                });
                let valid = Expr::BinOp(BinOp::Ge, self.alloc_expr(idx.clone()), {
                    self.alloc_expr(Expr::Int(0))
                });
                let li = Expr::BinOp(BinOp::BitAnd, self.alloc_expr(idx), {
                    self.alloc_expr(Expr::Int(15))
                });
                let lv = Expr::Index(self.alloc_expr(ca.clone()), {
                    let __e218 = self.alloc_expr(Expr::Int(block as i64));
                    let __e219 = self.alloc_expr(li);

                    self.alloc_expr(Expr::BinOp(BinOp::Add, __e218, __e219))
                });
                entries.push(Expr::Cond(
                    self.alloc_expr(valid),
                    {
                        let __e222 = self.alloc_expr(lv);

                        self.alloc_expr(Expr::Cast(TID_I8, __e222))
                    },
                    self.alloc_expr(Expr::Int(0)),
                ));
            }
            let rt = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(rt, lt, entries, vec![sa, sb]));
        }
        if canon.starts_with("blend_ps") || canon.starts_with("blend_pd") {
            let imm = args
                .get(2)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0);
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let sel = (imm >> (i % 8)) & 1;
                let src = if sel != 0 { cb.clone() } else { ca.clone() };
                entries.push(Expr::Index(self.alloc_expr(src), {
                    self.alloc_expr(Expr::Int(i as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        if canon.starts_with("blendv_ps")
            || canon.starts_with("blendv_pd")
            || canon.starts_with("blendv_epi8")
        {
            if args.len() < 3 {
                return Err(format!("{} expects 3 arguments", orig));
            }
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let mt = if canon.contains("epi8") {
                Type::I8
            } else {
                lane.clone()
            };
            let (tm, _, sm) = self.ix_mat(args[2].clone(), Some(Self::ix_vty(mt.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let mt_tid = self.intern_ty(Self::ix_vty(mt.clone(), n));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let cm = Expr::Cast(mt_tid, self.alloc_expr(Expr::Ident(tm)));
            let mut entries = Vec::new();
            for i in 0..n {
                let m = Expr::Index(self.alloc_expr(cm.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                });
                let cond = Expr::BinOp(
                    BinOp::Lt,
                    {
                        let __e234 = self.alloc_expr(m);

                        self.alloc_expr(Expr::Cast(TID_I64, __e234))
                    },
                    self.alloc_expr(Expr::Int(0)),
                );
                entries.push(Expr::Cond(
                    self.alloc_expr(cond),
                    {
                        let __e238 = self.alloc_expr(cb.clone());
                        let __e239 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e238, __e239))
                    },
                    {
                        let __e241 = self.alloc_expr(ca.clone());
                        let __e242 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e241, __e242))
                    },
                ));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb, sm]));
        }
        // Conversions.
        if canon.starts_with("cvtps_pd") {
            let out_lane = Type::F64;
            let in_n = 4usize;
            if args.is_empty() {
                return Err(format!("{} expects 1 argument", orig));
            }
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::F32, in_n)));
            let vtid = self.intern_ty(Self::ix_vty(Type::F32, in_n));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let out_tid = self.intern_ty(out_lane.clone());
            let entries: Vec<Expr> = (0..in_n)
                .map(|i| {
                    Expr::Cast(out_tid, {
                        let __e245 = self.alloc_expr(cv.clone());
                        let __e246 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e245, __e246))
                    })
                })
                .collect();
            let ret = Self::ix_vty(out_lane.clone(), in_n);
            return Ok(self.ix_build_vec_from_entries(ret, out_lane, entries, vec![st]));
        }
        if canon.starts_with("cvtpd_ps") {
            let out_lane = Type::F32;
            let in_n = Self::ix_bytes_to_lanes(&Type::F64, bytes);
            if args.is_empty() {
                return Err(format!("{} expects 1 argument", orig));
            }
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::F64, in_n)));
            let vtid = self.intern_ty(Self::ix_vty(Type::F64, in_n));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let out_tid = self.intern_ty(out_lane.clone());
            let entries: Vec<Expr> = (0..in_n)
                .map(|i| {
                    Expr::Cast(out_tid, {
                        let __e249 = self.alloc_expr(cv.clone());
                        let __e250 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e249, __e250))
                    })
                })
                .collect();
            let ret = Self::ix_vty(out_lane.clone(), in_n);
            return Ok(self.ix_build_vec_from_entries(ret, out_lane, entries, vec![st]));
        }
        if canon.starts_with("cvtepi32_ps") || canon.starts_with("cvtdq2ps") {
            let in_lane = Type::I32;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn)
                .map(|i| {
                    Expr::Cast(TID_F32, {
                        let __e253 = self.alloc_expr(cv.clone());
                        let __e254 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e253, __e254))
                    })
                })
                .collect();
            let ret = Self::ix_vty(Type::F32, nn);
            return Ok(self.ix_build_vec_from_entries(ret, Type::F32, entries, vec![st]));
        }
        if canon.starts_with("cvttps_epi32") || canon.starts_with("cvtps_epi32") {
            let in_lane = Type::F32;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn)
                .map(|i| {
                    Expr::Cast(TID_I32, {
                        let __e257 = self.alloc_expr(cv.clone());
                        let __e258 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e257, __e258))
                    })
                })
                .collect();
            let ret = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(ret, Type::I32, entries, vec![st]));
        }
        if canon.starts_with("cvttpd_epi32") || canon.starts_with("cvtpd_epi32") {
            let in_lane = Type::F64;
            let nn = Self::ix_bytes_to_lanes(&in_lane, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(in_lane.clone(), nn)));
            let vtid = self.intern_ty(Self::ix_vty(in_lane.clone(), nn));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn)
                .map(|i| {
                    Expr::Cast(TID_I32, {
                        let __e261 = self.alloc_expr(cv.clone());
                        let __e262 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e261, __e262))
                    })
                })
                .collect();
            let ret = Type::Vector(Rc::new(Type::I64), (bytes / 8).max(1));
            return Ok(self.ix_build_vec_from_entries(ret, Type::I32, entries, vec![st]));
        }
        if canon.starts_with("cvtdq2pd") {
            let nn = Self::ix_bytes_to_lanes(&Type::I32, bytes);
            let (t, _, st) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(Type::I32, nn)));
            let vtid = self.intern_ty(Self::ix_vty(Type::I32, nn));
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..nn)
                .map(|i| {
                    Expr::Cast(TID_F64, {
                        let __e265 = self.alloc_expr(cv.clone());
                        let __e266 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e265, __e266))
                    })
                })
                .collect();
            let ret = Self::ix_vty(Type::F64, nn);
            return Ok(self.ix_build_vec_from_entries(ret, Type::F64, entries, vec![st]));
        }
        // Sign/zero extension conversions: cvtepi8_epi32 etc.
        if canon.starts_with("cvtepi")
            || canon.starts_with("cvtepu")
            || canon.starts_with("cvtsepi")
            || canon.starts_with("cvtusepi")
        {
            let parts: Vec<&str> = canon.split('_').collect();
            if parts.len() >= 2 {
                let src_name = parts[0]
                    .trim_start_matches("cvt")
                    .trim_start_matches("s")
                    .trim_start_matches("us")
                    .trim_start_matches("e")
                    .trim_start_matches("p");
                // More robust: parse source/dest from known name patterns left in original canon.
                let unsigned_src =
                    parts[0].starts_with("cvtepu") || parts[0].starts_with("cvtusepi");
                let (src_bits, dst_bits) = if let Some(pos) = canon.find("epi") {
                    let rest = &canon[pos + 3..];
                    let mut it = rest.split("_epi");
                    let a = it.next().unwrap_or("32");
                    let b = it.next().unwrap_or("");
                    (
                        a.trim_matches(|c: char| !c.is_ascii_digit())
                            .parse::<usize>()
                            .unwrap_or(32),
                        b.trim_matches(|c: char| !c.is_ascii_digit())
                            .parse::<usize>()
                            .unwrap_or(32),
                    )
                } else {
                    (32, 32)
                };
                let _ = (src_name, dst_bits);
                let src_lane = match (src_bits, unsigned_src) {
                    (8, false) => Type::I8,
                    (8, true) => Type::U8,
                    (16, false) => Type::I16,
                    (16, true) => Type::U16,
                    (32, false) => Type::I32,
                    (32, true) => Type::U32,
                    _ => Type::I64,
                };
                let dst_lane = match dst_bits {
                    8 => Type::I8,
                    16 => Type::I16,
                    32 => Type::I32,
                    _ => Type::I64,
                };
                let out_n = dst_bits / 8;
                let out_n = out_n.min(bytes / (dst_bits / 8)).max(1);
                let src_n = src_bits / 8;
                let (t, _, st) =
                    self.ix_mat(args[0].clone(), Some(Self::ix_vty(src_lane.clone(), src_n)));
                let vtid = self.intern_ty(Self::ix_vty(src_lane.clone(), src_n));
                let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
                let dst_tid = self.intern_ty(dst_lane.clone());
                let entries: Vec<Expr> = (0..out_n)
                    .map(|i| {
                        Expr::Cast(dst_tid, {
                            let __e269 = self.alloc_expr(cv.clone());
                            let __e270 = self.alloc_expr(Expr::Int(i as i64));

                            self.alloc_expr(Expr::Index(__e269, __e270))
                        })
                    })
                    .collect();
                let ret = Self::ix_vty(dst_lane.clone(), out_n);
                return Ok(self.ix_build_vec_from_entries(ret, dst_lane, entries, vec![st]));
            }
        }
        // FMA family.
        if matches!(
            stem,
            "fmadd" | "fmsub" | "fnmadd" | "fnmsub" | "fmaddsub" | "fmsubadd"
        ) {
            if args.len() < 3 {
                return Err(format!("{} expects 3 arguments", orig));
            }
            let scalar = scalar_op;
            return self.ix_map_vec(ret_lane, lane.clone(), n, &args, move |p, i, v| {
                if scalar && i > 0 {
                    return Ok(v[0].clone());
                }
                let ab = Expr::BinOp(BinOp::Mul, p.alloc_expr(v[0].clone()), {
                    p.alloc_expr(v[1].clone())
                });
                let expr = match stem {
                    "fmadd" => {
                        Expr::BinOp(BinOp::Add, p.alloc_expr(ab), p.alloc_expr(v[2].clone()))
                    }
                    "fmsub" => {
                        Expr::BinOp(BinOp::Sub, p.alloc_expr(ab), p.alloc_expr(v[2].clone()))
                    }
                    "fnmadd" => {
                        Expr::BinOp(BinOp::Sub, p.alloc_expr(v[2].clone()), p.alloc_expr(ab))
                    }
                    "fnmsub" => Expr::UnaryOp(UnOp::Neg, {
                        let __e280 = p.alloc_expr(ab);
                        let __e281 = p.alloc_expr(v[2].clone());

                        p.alloc_expr(Expr::BinOp(BinOp::Add, __e280, __e281))
                    }),
                    "fmaddsub" => {
                        if i % 2 == 0 {
                            Expr::BinOp(BinOp::Add, p.alloc_expr(ab), {
                                p.alloc_expr(v[2].clone())
                            })
                        } else {
                            Expr::BinOp(BinOp::Sub, p.alloc_expr(ab), {
                                p.alloc_expr(v[2].clone())
                            })
                        }
                    }
                    _ => {
                        if i % 2 == 0 {
                            Expr::BinOp(BinOp::Sub, p.alloc_expr(ab), {
                                p.alloc_expr(v[2].clone())
                            })
                        } else {
                            Expr::BinOp(BinOp::Add, p.alloc_expr(ab), {
                                p.alloc_expr(v[2].clone())
                            })
                        }
                    }
                };
                Ok(expr)
            });
        }
        // Unpack (per 128-bit lane).
        if stem == "unpacklo" || stem == "unpackhi" {
            let per = 16 / bsize;
            let half = per / 2;
            let hi = stem == "unpackhi";
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let (tb, _, sb) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let vtid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let block = i / per;
                let within = i % per;
                let src_idx = block * per + if hi { half } else { 0 } + within / 2;
                let src = if within.is_multiple_of(2) {
                    ca.clone()
                } else {
                    cb.clone()
                };
                entries.push(Expr::Index(self.alloc_expr(src), {
                    self.alloc_expr(Expr::Int(src_idx as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, sb]));
        }
        // Variable integer permute / broadcast lane.
        if canon.starts_with("permutevar") {
            if args.len() < 2 {
                return Err(format!("{} expects 2 arguments", orig));
            }
            let (ta, _, sa) = self.ix_mat(args[0].clone(), Some(Self::ix_vty(lane.clone(), n)));
            let idx_lane = if canon.contains("8x32") || canon.contains("epi32") {
                Type::I32
            } else if canon.contains("epi64") {
                Type::I64
            } else {
                lane.clone()
            };
            let (ti, _, si) = self.ix_mat(args[1].clone(), Some(Self::ix_vty(idx_lane.clone(), n)));
            let ca_tid = self.intern_ty(Self::ix_vty(lane.clone(), n));
            let ci_tid = self.intern_ty(Self::ix_vty(idx_lane.clone(), n));
            let ca = Expr::Cast(ca_tid, self.alloc_expr(Expr::Ident(ta)));
            let ci = Expr::Cast(ci_tid, self.alloc_expr(Expr::Ident(ti)));
            let mut entries = Vec::new();
            for i in 0..n {
                let idx = Expr::Cast(TID_I64, {
                    let __e297 = self.alloc_expr(ci.clone());
                    let __e298 = self.alloc_expr(Expr::Int(i as i64));

                    self.alloc_expr(Expr::Index(__e297, __e298))
                });
                let mask = if n.is_power_of_two() {
                    (n - 1) as i64
                } else {
                    7
                };
                let li = Expr::BinOp(BinOp::BitAnd, self.alloc_expr(idx), {
                    self.alloc_expr(Expr::Int(mask))
                });
                entries.push(Expr::Index(self.alloc_expr(ca.clone()), {
                    self.alloc_expr(li)
                }));
            }
            return Ok(self.ix_build_vec_from_entries(ret_lane, lane, entries, vec![sa, si]));
        }
        let _ = (orig, ret_int, ret_lane, n, bsize, stem, args);
        Err(format!("unsupported intrinsic {}", orig))
    }

    // ---------------- NEON intrinsic expansion ----------------

    pub(super) fn ix_neon_lane(code: &str) -> Option<Type> {
        match code {
            "s8" => Some(Type::I8),
            "u8" | "p8" => Some(Type::U8),
            "s16" => Some(Type::I16),
            "u16" | "p16" => Some(Type::U16),
            "s32" => Some(Type::I32),
            "u32" => Some(Type::U32),
            "s64" => Some(Type::I64),
            "u64" => Some(Type::U64),
            "f32" => Some(Type::F32),
            "f64" => Some(Type::F64),
            _ => None,
        }
    }

    pub(super) fn ix_neon_is128(stem: &str) -> bool {
        stem.ends_with('q') || stem.contains("q_n") || stem.contains("q_lane")
    }

    pub(super) fn ix_unsigned_like(lane: &Type) -> Type {
        match lane {
            Type::I8 => Type::U8,
            Type::I16 => Type::U16,
            Type::I32 | Type::F32 => Type::U32,
            Type::I64 | Type::F64 => Type::U64,
            other => other.clone(),
        }
    }

    pub(super) fn ix_signed_like(lane: &Type) -> Type {
        match lane {
            Type::U8 => Type::I8,
            Type::U16 => Type::I16,
            Type::U32 | Type::F32 => Type::I32,
            Type::U64 | Type::F64 => Type::I64,
            other => other.clone(),
        }
    }

    pub(super) fn ix_wider_lane(lane: &Type) -> Option<Type> {
        match lane {
            Type::I8 => Some(Type::I16),
            Type::U8 => Some(Type::U16),
            Type::I16 => Some(Type::I32),
            Type::U16 => Some(Type::U32),
            Type::I32 => Some(Type::I64),
            Type::U32 => Some(Type::U64),
            _ => None,
        }
    }

    pub(super) fn ix_narrow_lane(lane: &Type) -> Option<Type> {
        match lane {
            Type::I16 => Some(Type::I8),
            Type::U16 => Some(Type::U8),
            Type::I32 => Some(Type::I16),
            Type::U32 => Some(Type::U16),
            Type::I64 => Some(Type::I32),
            Type::U64 => Some(Type::U32),
            _ => None,
        }
    }

    pub(super) fn ix_map_vec_out<F>(
        &mut self,
        ret_ty: Type,
        out_lane: Type,
        in_lane: Type,
        n: usize,
        args: &[Expr],
        mut f: F,
    ) -> Result<Expr, String>
    where
        F: FnMut(&mut Self, usize, &[Expr]) -> Result<Expr, String>,
    {
        let (syms, is_vec, stmts) = self.ix_mat_lane_vec(args, &in_lane, n);
        let out_vec = Self::ix_vty(out_lane.clone(), n);
        let res = self.alloc_local("", out_vec.clone());
        let mut entries = Vec::with_capacity(n);
        let out_tid = self.intern_ty(out_lane.clone());
        for i in 0..n {
            let vals = self.ix_lane_vals(&syms, &is_vec, i);
            let v = f(self, i, &vals)?;
            entries.push(InitEntry {
                designator: vec![],
                value: Expr::Cast(out_tid, self.alloc_expr(v)),
            });
        }
        let mut all = stmts;
        all.push(Stmt::Expr(Expr::Assign(
            AssignOp::Set,
            self.alloc_expr(Expr::Ident(res)),
            self.alloc_expr(Expr::CompoundLit { sym: res, entries }),
        )));
        let result = Expr::Ident(res);
        let result = if ret_ty == out_vec {
            result
        } else {
            let ret_tid = self.intern_ty(ret_ty);
            Expr::Cast(ret_tid, self.alloc_expr(result))
        };
        Ok(Expr::StmtExpr {
            stmts: all,
            value: self.alloc_expr(result),
        })
    }

    pub(super) fn ix_fold_scalar(&mut self, stmts: Vec<Stmt>, value: Expr, ty: &Type) -> Expr {
        let inner = self.alloc_expr(value);
        let value = self.alloc_expr(Expr::Cast(
            TypeInterner::prim_id(ty).unwrap_or(TID_I32),
            inner,
        ));
        Expr::StmtExpr { stmts, value }
    }

    pub(super) fn ix_clamp_narrow(
        &mut self,
        x: Expr,
        in_lane: &Type,
        out_lane: &Type,
        unsigned_out: bool,
    ) -> Expr {
        let signed_in = matches!(in_lane, Type::I8 | Type::I16 | Type::I32 | Type::I64);
        let out_bits = crate::ast::type_size(out_lane) * 8;
        let (minv, maxv): (i64, i64) = if unsigned_out {
            (
                0,
                if out_bits >= 64 {
                    i64::MAX
                } else {
                    (1i64 << out_bits) - 1
                },
            )
        } else {
            (-(1i64 << (out_bits - 1)), (1i64 << (out_bits - 1)) - 1)
        };
        let xw = Expr::Cast(TID_I64, self.alloc_expr(x));
        let clamped = Expr::Cond(
            {
                let __e111 = self.alloc_expr(xw.clone());
                let __e112 = self.alloc_expr(Expr::Int(minv));

                self.alloc_expr(Expr::BinOp(BinOp::Lt, __e111, __e112))
            },
            self.alloc_expr(Expr::Int(minv)),
            {
                let __e115 = self.alloc_expr(xw.clone());
                let __e116 = self.alloc_expr(Expr::Int(maxv));
                let __e117 = self.alloc_expr(Expr::BinOp(BinOp::Gt, __e115, __e116));
                let __e118 = self.alloc_expr(Expr::Int(maxv));
                let __e119 = self.alloc_expr(xw);

                self.alloc_expr(Expr::Cond(__e117, __e118, __e119))
            },
        );
        let _ = signed_in;
        Expr::Cast(TypeInterner::prim_id(out_lane).unwrap_or(TID_I32), {
            self.alloc_expr(clamped)
        })
    }

    pub(super) fn ix_expand_neon(&mut self, intr: &str, args: Vec<Expr>) -> Result<Expr, String> {
        // Conversions with two type suffixes: vcvt[q]_<out>_<in>.
        if let Some(rest) = intr.strip_prefix("vcvt") {
            let toks: Vec<&str> = rest.split('_').collect();
            let codes: Vec<usize> = toks
                .iter()
                .enumerate()
                .filter(|(_, t)| Self::ix_neon_lane(t).is_some())
                .map(|(i, _)| i)
                .collect();
            if codes.len() >= 2 {
                let oi = codes[codes.len() - 2];
                let ii = codes[codes.len() - 1];
                let out_lane = Self::ix_neon_lane(toks[oi]).ok_or("neon: invalid lane")?;
                let in_lane = Self::ix_neon_lane(toks[ii]).ok_or("neon: invalid lane")?;
                let is128 = toks[..oi].iter().any(|t| t.contains('q'));
                let bytes = if is128 { 16 } else { 8 };
                let in_n = (bytes / crate::ast::type_size(&in_lane)).max(1);
                let out_n = (bytes / crate::ast::type_size(&out_lane)).max(1);
                if args.len() != 1 {
                    return Err(format!("__builtin_neon_{} expects 1 argument", intr));
                }
                let in_vty = Self::ix_vty(in_lane.clone(), in_n);
                let (t, _, st) = self.ix_mat(
                    args.into_iter()
                        .next()
                        .ok_or("intrinsic: missing argument")?,
                    Some(in_vty.clone()),
                );
                let in_vtid = self.intern_ty(in_vty);
                let out_tid = self.intern_ty(out_lane.clone());
                let cv = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(t)));
                let entries: Vec<Expr> = (0..out_n)
                    .map(|i| {
                        if i < in_n {
                            Expr::Cast(out_tid, {
                                let __e310 = self.alloc_expr(cv.clone());
                                let __e311 = self.alloc_expr(Expr::Int(i as i64));

                                self.alloc_expr(Expr::Index(__e310, __e311))
                            })
                        } else {
                            Expr::Cast(out_tid, self.alloc_expr(Expr::Int(0)))
                        }
                    })
                    .collect();
                let rt = Self::ix_vty(out_lane.clone(), out_n);
                return Ok(self.ix_build_vec_from_entries(rt, out_lane, entries, vec![st]));
            }
        }
        let (stem, code) = intr
            .rsplit_once('_')
            .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
        let lane = Self::ix_neon_lane(code)
            .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
        let elem_size = crate::ast::type_size(&lane).max(1);
        let is128 = Self::ix_neon_is128(stem);
        let bytes = if is128 { 16 } else { 8 };
        let n = (bytes / elem_size).max(1);
        let vty = Self::ix_vty(lane.clone(), n);

        // Loads / stores.
        if stem == "vld1" || stem == "vld1q" {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects a pointer", intr));
            }
            return Ok(self.ix_load_vec(
                vty,
                lane,
                n,
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
            ));
        }
        if stem == "vst1" || stem == "vst1q" {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects pointer and value", intr));
            }
            let mut it = args.into_iter();
            let ptr = it.next().ok_or("intrinsic: missing argument")?;
            let val = it.next().ok_or("intrinsic: missing argument")?;
            return Ok(self.ix_store_vec(lane, n, ptr, val));
        }
        // Broadcasts.
        if matches!(stem, "vdup_n" | "vdupq_n" | "vmov_n" | "vmovq_n") {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects an argument", intr));
            }
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                None,
            );
            let entries: Vec<Expr> = (0..n).map(|_| Expr::Ident(t)).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        // Combine two half vectors / extract halves.
        if stem == "vcombine" {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let n_in = (8 / elem_size).max(1);
            let n_out = n_in * 2;
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            let out_vty = Self::ix_vty(lane.clone(), n_out);
            let mut it = args.into_iter();
            let (t0, _, s0) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(in_vty.clone()),
            );
            let (t1, _, s1) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(in_vty.clone()),
            );
            let in_vtid = self.intern_ty(in_vty);
            let c0 = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(t0)));
            let c1 = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(t1)));
            let mut entries = Vec::new();
            for i in 0..n_in {
                entries.push(Expr::Index(self.alloc_expr(c0.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                }));
            }
            for i in 0..n_in {
                entries.push(Expr::Index(self.alloc_expr(c1.clone()), {
                    self.alloc_expr(Expr::Int(i as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(out_vty, lane, entries, vec![s0, s1]));
        }
        if stem == "vget_low" || stem == "vget_high" {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects an argument", intr));
            }
            let n_in = (16 / elem_size).max(1);
            let n_out = (n_in / 2).max(1);
            let off = if stem == "vget_high" { n_out } else { 0 };
            let out_ty = Self::ix_vty(lane.clone(), n_out);
            return Ok(self.ix_extract_vec(
                out_ty,
                lane,
                n_out,
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                n_in,
                off,
            ));
        }
        if stem == "vext" || stem == "vextq" {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let imm = (args
                .get(2)
                .and_then(|e| self.const_eval_ice(e))
                .unwrap_or(0)
                .max(0) as usize)
                % n;
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let (tb, _, sb) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let vtid = self.intern_ty(vty.clone());
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let mut entries = Vec::new();
            for i in 0..n {
                let j = i + imm;
                let src = if j < n { ca.clone() } else { cb.clone() };
                let idx = if j < n { j } else { j - n };
                entries.push(Expr::Index(self.alloc_expr(src), {
                    self.alloc_expr(Expr::Int(idx as i64))
                }));
            }
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sa, sb]));
        }
        // Lane get/set and load/store lane.
        if stem == "vget_lane" || stem == "vgetq_lane" {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let ln = if stem == "vgetq_lane" {
                (16 / elem_size).max(1)
            } else {
                (8 / elem_size).max(1)
            };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[1]).unwrap_or(0).max(0) as usize) % ln;
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                Some(lvty.clone()),
            );
            let lvtid = self.intern_ty(lvty);
            let lane_tid = self.intern_ty(lane);
            let cv = Expr::Cast(lvtid, self.alloc_expr(Expr::Ident(t)));
            let idx = Expr::Index(self.alloc_expr(cv), {
                self.alloc_expr(Expr::Int(imm as i64))
            });
            let idx_id = self.alloc_expr(idx);
            let idx_cast = self.alloc_expr(Expr::Cast(lane_tid, idx_id));
            return Ok(Expr::StmtExpr {
                stmts: vec![st],
                value: idx_cast,
            });
        }
        if stem == "vset_lane" || stem == "vsetq_lane" {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let ln = if stem == "vsetq_lane" {
                (16 / elem_size).max(1)
            } else {
                (8 / elem_size).max(1)
            };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let (ts, _, ss) = self.ix_mat(it.next().ok_or("intrinsic: missing argument")?, None);
            let (tv, _, sv) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(lvty.clone()),
            );
            let lvtid = self.intern_ty(lvty.clone());
            let cv = Expr::Cast(lvtid, self.alloc_expr(Expr::Ident(tv)));
            let entries: Vec<Expr> = (0..ln)
                .map(|i| {
                    if i == imm {
                        Expr::Ident(ts)
                    } else {
                        Expr::Index(self.alloc_expr(cv.clone()), {
                            self.alloc_expr(Expr::Int(i as i64))
                        })
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(lvty, lane, entries, vec![ss, sv]));
        }
        if stem == "vld1_lane" || stem == "vld1q_lane" {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let ln = if stem == "vld1q_lane" {
                (16 / elem_size).max(1)
            } else {
                (8 / elem_size).max(1)
            };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let ptr = it.next().ok_or("intrinsic: missing argument")?;
            let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
            let (tv, _, sv) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(lvty.clone()),
            );
            let lvtid = self.intern_ty(lvty.clone());
            let cv = Expr::Cast(lvtid, self.alloc_expr(Expr::Ident(tv)));
            let p = Expr::Ident(pt);
            let mut entries = Vec::new();
            for i in 0..ln {
                if i == imm {
                    entries.push(Expr::Index(self.alloc_expr(p.clone()), {
                        self.alloc_expr(Expr::Int(0))
                    }));
                } else {
                    entries.push(Expr::Index(self.alloc_expr(cv.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    }));
                }
            }
            return Ok(self.ix_build_vec_from_entries(lvty, lane, entries, vec![sp, sv]));
        }
        if stem == "vst1_lane" || stem == "vst1q_lane" {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let ln = if stem == "vst1q_lane" {
                (16 / elem_size).max(1)
            } else {
                (8 / elem_size).max(1)
            };
            let lvty = Self::ix_vty(lane.clone(), ln);
            let imm = (self.const_eval_ice(&args[2]).unwrap_or(0).max(0) as usize) % ln;
            let mut it = args.into_iter();
            let ptr = it.next().ok_or("intrinsic: missing argument")?;
            let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
            let (tv, _, sv) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(lvty.clone()),
            );
            let lvtid = self.intern_ty(lvty);
            let cv = Expr::Cast(lvtid, self.alloc_expr(Expr::Ident(tv)));
            let lhs = Expr::Index(self.alloc_expr(Expr::Ident(pt)), {
                self.alloc_expr(Expr::Int(0))
            });
            let rhs = Expr::Index(self.alloc_expr(cv), {
                self.alloc_expr(Expr::Int(imm as i64))
            });
            let st = Stmt::Expr(Expr::Assign(AssignOp::Set, self.alloc_expr(lhs), {
                self.alloc_expr(rhs)
            }));
            return Ok(Expr::StmtExpr {
                stmts: vec![sp, sv, st],
                value: self.alloc_expr(Expr::Int(0)),
            });
        }
        // Horizontal reductions.
        let rbase = stem.strip_suffix('q').unwrap_or(stem);
        if matches!(rbase, "vaddv" | "vaddlv" | "vmaxv" | "vminv") {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects an argument", intr));
            }
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let vtid = self.intern_ty(vty);
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let out_lane = if rbase == "vaddlv" {
                Self::ix_wider_lane(&lane).unwrap_or_else(|| lane.clone())
            } else {
                lane.clone()
            };
            let out_tid = self.intern_ty(out_lane.clone());
            let mut acc: Option<Expr> = None;
            for i in 0..n {
                let x = Expr::Cast(out_tid, {
                    let __e344 = self.alloc_expr(cv.clone());
                    let __e345 = self.alloc_expr(Expr::Int(i as i64));

                    self.alloc_expr(Expr::Index(__e344, __e345))
                });
                acc = Some(match acc {
                    None => x,
                    Some(a) => match rbase {
                        "vmaxv" => Expr::Cond(
                            {
                                let __e347 = self.alloc_expr(a.clone());
                                let __e348 = self.alloc_expr(x.clone());

                                self.alloc_expr(Expr::BinOp(BinOp::Gt, __e347, __e348))
                            },
                            self.alloc_expr(a),
                            self.alloc_expr(x),
                        ),
                        "vminv" => Expr::Cond(
                            {
                                let __e352 = self.alloc_expr(a.clone());
                                let __e353 = self.alloc_expr(x.clone());

                                self.alloc_expr(Expr::BinOp(BinOp::Lt, __e352, __e353))
                            },
                            self.alloc_expr(a),
                            self.alloc_expr(x),
                        ),
                        _ => Expr::BinOp(BinOp::Add, self.alloc_expr(a), self.alloc_expr(x)),
                    },
                });
            }
            let res = acc.unwrap_or(Expr::Int(0));
            return Ok(self.ix_fold_scalar(vec![st], res, &out_lane));
        }
        // Shifts by immediate.
        if let Some(base_q) = stem.strip_suffix("_n") {
            let opn = base_q.strip_suffix('q').unwrap_or(base_q);
            if matches!(opn, "vshl" | "vshr" | "vqshl" | "vqrshl") {
                if args.is_empty() {
                    return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
                }
                let imm = (args
                    .get(1)
                    .and_then(|e| self.const_eval_ice(e))
                    .unwrap_or(0)
                    .max(0) as usize)
                    % 64;
                let left = opn == "vshl" || opn == "vqshl" || opn == "vqrshl";
                let op = if left { BinOp::Shl } else { BinOp::Shr };
                let arg0 = vec![args
                    .into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?];
                return self.ix_map_vec(vty, lane, n, &arg0, move |p, _, v| {
                    Ok(Expr::BinOp(op, p.alloc_expr(v[0].clone()), {
                        p.alloc_expr(Expr::Int(imm as i64))
                    }))
                });
            }
        }
        // Widening / narrowing moves and arithmetic.
        if stem == "vmovl" {
            let out_lane = Self::ix_wider_lane(&lane)
                .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let in_n = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), in_n);
            let in_vty = Self::ix_vty(lane.clone(), in_n);
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or_else(|| format!("__builtin_neon_{} expects 1 argument", intr))?,
                Some(in_vty.clone()),
            );
            let in_vtid = self.intern_ty(in_vty);
            let cv = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..in_n)
                .map(|i| {
                    Expr::Index(self.alloc_expr(cv.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    })
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![st]));
        }
        if matches!(stem, "vmovn" | "vqmovn" | "vqmovun") {
            let out_lane = Self::ix_narrow_lane(&lane)
                .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let in_n = (16 / elem_size).max(1);
            let in_vty = Self::ix_vty(lane.clone(), in_n);
            let out_vty = Self::ix_vty(out_lane.clone(), in_n);
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or_else(|| format!("__builtin_neon_{} expects 1 argument", intr))?,
                Some(in_vty.clone()),
            );
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let cv = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(t)));
            let unsigned_out = matches!(out_lane, Type::U8 | Type::U16 | Type::U32 | Type::U64);
            let entries: Vec<Expr> = (0..in_n)
                .map(|i| {
                    let x = Expr::Index(self.alloc_expr(cv.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    if stem == "vmovn" {
                        Expr::Cast(out_tid, self.alloc_expr(x))
                    } else {
                        self.ix_clamp_narrow(x, &lane, &out_lane, unsigned_out)
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![st]));
        }
        if stem == "vaddl" || stem == "vsubl" {
            let out_lane = Self::ix_wider_lane(&lane)
                .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let n_in = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), n_in);
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(in_vty.clone()),
            );
            let (tb, _, sb) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(in_vty.clone()),
            );
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let ca = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(tb)));
            let op = if stem == "vaddl" {
                BinOp::Add
            } else {
                BinOp::Sub
            };
            let entries: Vec<Expr> = (0..n_in)
                .map(|i| {
                    let a = Expr::Cast(out_tid, {
                        let __e370 = self.alloc_expr(ca.clone());
                        let __e371 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e370, __e371))
                    });
                    let b = Expr::Cast(out_tid, {
                        let __e373 = self.alloc_expr(cb.clone());
                        let __e374 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e373, __e374))
                    });
                    Expr::BinOp(op, self.alloc_expr(a), self.alloc_expr(b))
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![sa, sb]));
        }
        if stem == "vaddw" || stem == "vsubw" {
            let out_lane = Self::ix_wider_lane(&lane)
                .ok_or_else(|| format!("unsupported NEON intrinsic {}", intr))?;
            let n_in = (8 / elem_size).max(1);
            let out_vty = Self::ix_vty(out_lane.clone(), n_in);
            let in_vty = Self::ix_vty(lane.clone(), n_in);
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(out_vty.clone()),
            );
            let (tb, _, sb) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(in_vty.clone()),
            );
            let out_vtid = self.intern_ty(out_vty.clone());
            let in_vtid = self.intern_ty(in_vty);
            let out_tid = self.intern_ty(out_lane.clone());
            let ca = Expr::Cast(out_vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(in_vtid, self.alloc_expr(Expr::Ident(tb)));
            let op = if stem == "vaddw" {
                BinOp::Add
            } else {
                BinOp::Sub
            };
            let entries: Vec<Expr> = (0..n_in)
                .map(|i| {
                    let a = Expr::Index(self.alloc_expr(ca.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    let b = Expr::Cast(out_tid, {
                        let __e382 = self.alloc_expr(cb.clone());
                        let __e383 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e382, __e383))
                    });
                    Expr::BinOp(op, self.alloc_expr(a), self.alloc_expr(b))
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(out_vty, out_lane, entries, vec![sa, sb]));
        }
        // Normalise `vaddq_*` -> `vadd`, `vmulq_n_*` -> `vmul`.
        let opname_owned: String;
        let opname: &str = if let Some(base_q) = stem.strip_suffix("_n") {
            opname_owned = base_q.strip_suffix('q').unwrap_or(base_q).to_string();
            &opname_owned
        } else {
            opname_owned = stem.strip_suffix('q').unwrap_or(stem).to_string();
            &opname_owned
        };

        // Bit-select with possibly different mask type.
        if opname == "vbsl" {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let mask_lane = Self::ix_unsigned_like(&lane);
            let mask_vty = Self::ix_vty(mask_lane.clone(), n);
            let mut it = args.into_iter();
            let (tm, _, sm) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(mask_vty.clone()),
            );
            let (ta, _, sa) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let (tb, _, sb) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let mask_vtid = self.intern_ty(mask_vty);
            let vtid = self.intern_ty(vty.clone());
            let cm = Expr::Cast(mask_vtid, self.alloc_expr(Expr::Ident(tm)));
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tb)));
            let entries: Vec<Expr> = (0..n)
                .map(|i| {
                    let c = Expr::BinOp(
                        BinOp::Ne,
                        {
                            let __e390 = self.alloc_expr(cm.clone());
                            let __e391 = self.alloc_expr(Expr::Int(i as i64));

                            self.alloc_expr(Expr::Index(__e390, __e391))
                        },
                        self.alloc_expr(Expr::Int(0)),
                    );
                    Expr::Cond(
                        self.alloc_expr(c),
                        {
                            let __e395 = self.alloc_expr(ca.clone());
                            let __e396 = self.alloc_expr(Expr::Int(i as i64));

                            self.alloc_expr(Expr::Index(__e395, __e396))
                        },
                        {
                            let __e398 = self.alloc_expr(cb.clone());
                            let __e399 = self.alloc_expr(Expr::Int(i as i64));

                            self.alloc_expr(Expr::Index(__e398, __e399))
                        },
                    )
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sm, sa, sb]));
        }
        // Comparisons producing all-ones / zero masks.
        if matches!(opname, "vceq" | "vcge" | "vcgt" | "vcle" | "vclt" | "vtst") {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let ret_lane = Self::ix_unsigned_like(&lane);
            let ret_lane = match ret_lane {
                Type::U8 | Type::U16 | Type::U32 | Type::U64 => ret_lane,
                _ => Type::U32,
            };
            let ret_vty = Self::ix_vty(ret_lane.clone(), n);
            let ret_tid = self.intern_ty(ret_lane.clone());
            let ones = Expr::Cast(ret_tid, self.alloc_expr(Expr::UInt(u64::MAX)));
            let zero = Expr::Cast(ret_tid, self.alloc_expr(Expr::Int(0)));
            let opn = opname.to_string();
            return self.ix_map_vec_out(
                ret_vty,
                ret_lane,
                lane,
                n,
                &args[..2],
                move |__p, _, v| {
                    let a = v[0].clone();
                    let b = v[1].clone();
                    let cond = match opn.as_str() {
                        "vceq" => Expr::BinOp(BinOp::Eq, __p.alloc_expr(a), __p.alloc_expr(b)),
                        "vcge" => Expr::BinOp(BinOp::Ge, __p.alloc_expr(a), __p.alloc_expr(b)),
                        "vcgt" => Expr::BinOp(BinOp::Gt, __p.alloc_expr(a), __p.alloc_expr(b)),
                        "vcle" => Expr::BinOp(BinOp::Le, __p.alloc_expr(a), __p.alloc_expr(b)),
                        "vclt" => Expr::BinOp(BinOp::Lt, __p.alloc_expr(a), __p.alloc_expr(b)),
                        _ => Expr::BinOp(
                            BinOp::Ne,
                            {
                                let __e413 = __p.alloc_expr(a);
                                let __e414 = __p.alloc_expr(b);

                                __p.alloc_expr(Expr::BinOp(BinOp::BitAnd, __e413, __e414))
                            },
                            __p.alloc_expr(Expr::Int(0)),
                        ),
                    };
                    Ok(Expr::Cond(
                        __p.alloc_expr(cond),
                        __p.alloc_expr(ones.clone()),
                        __p.alloc_expr(zero.clone()),
                    ))
                },
            );
        }
        // Select / min / max / absolute difference.
        if matches!(opname, "vmax" | "vmin" | "vabd") {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let opn = opname.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |__p, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                Ok(match opn.as_str() {
                    "vmax" => Expr::Cond(
                        {
                            let __e420 = __p.alloc_expr(a.clone());
                            let __e421 = __p.alloc_expr(b.clone());

                            __p.alloc_expr(Expr::BinOp(BinOp::Gt, __e420, __e421))
                        },
                        __p.alloc_expr(a),
                        __p.alloc_expr(b),
                    ),
                    "vmin" => Expr::Cond(
                        {
                            let __e425 = __p.alloc_expr(a.clone());
                            let __e426 = __p.alloc_expr(b.clone());

                            __p.alloc_expr(Expr::BinOp(BinOp::Lt, __e425, __e426))
                        },
                        __p.alloc_expr(a),
                        __p.alloc_expr(b),
                    ),
                    _ => Expr::Cond(
                        {
                            let __e430 = __p.alloc_expr(a.clone());
                            let __e431 = __p.alloc_expr(b.clone());

                            __p.alloc_expr(Expr::BinOp(BinOp::Gt, __e430, __e431))
                        },
                        {
                            let __e433 = __p.alloc_expr(a.clone());
                            let __e434 = __p.alloc_expr(b.clone());

                            __p.alloc_expr(Expr::BinOp(BinOp::Sub, __e433, __e434))
                        },
                        {
                            let __e436 = __p.alloc_expr(b);
                            let __e437 = __p.alloc_expr(a);

                            __p.alloc_expr(Expr::BinOp(BinOp::Sub, __e436, __e437))
                        },
                    ),
                })
            });
        }
        if matches!(opname, "vmla" | "vmls" | "vfma" | "vfms") {
            if args.len() < 3 {
                return Err(format!("__builtin_neon_{} expects 3 arguments", intr));
            }
            let sub = opname == "vmls" || opname == "vfms";
            return self.ix_map_vec(vty, lane, n, &args[..3], move |p, _, v| {
                let prod = Expr::BinOp(BinOp::Mul, p.alloc_expr(v[1].clone()), {
                    p.alloc_expr(v[2].clone())
                });
                let op = if sub { BinOp::Sub } else { BinOp::Add };
                Ok(Expr::BinOp(op, p.alloc_expr(v[0].clone()), {
                    p.alloc_expr(prod)
                }))
            });
        }
        if opname == "vqadd" || opname == "vqsub" {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let sub = opname == "vqsub";
            let l = lane.clone();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |p, _, v| {
                Ok(p.ix_sat(v[0].clone(), v[1].clone(), &l, sub))
            });
        }
        // Vector shifts by lane-wise signed counts.
        if matches!(opname, "vshl" | "vshr" | "vashr") {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let scl = Self::ix_signed_like(&lane);
            let sc_vty = Self::ix_vty(scl.clone(), n);
            let mut it = args.into_iter();
            let (ta, _, sa) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let (tb, _, sb) = self.ix_mat(
                it.next().ok_or("intrinsic: missing argument")?,
                Some(sc_vty.clone()),
            );
            let vtid = self.intern_ty(vty.clone());
            let sc_vtid = self.intern_ty(sc_vty);
            let ca = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(ta)));
            let cb = Expr::Cast(sc_vtid, self.alloc_expr(Expr::Ident(tb)));
            let is_left = opname == "vshl";
            let entries: Vec<Expr> = (0..n)
                .map(|i| {
                    let a = Expr::Index(self.alloc_expr(ca.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    let c = Expr::Cast(TID_I64, {
                        let __e447 = self.alloc_expr(cb.clone());
                        let __e448 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e447, __e448))
                    });
                    let negc = Expr::UnaryOp(UnOp::Neg, self.alloc_expr(c.clone()));
                    let cond = Expr::BinOp(BinOp::Ge, self.alloc_expr(c.clone()), {
                        self.alloc_expr(Expr::Int(0))
                    });
                    let left = Expr::BinOp(BinOp::Shl, self.alloc_expr(a.clone()), {
                        self.alloc_expr(c)
                    });
                    let right = Expr::BinOp(BinOp::Shr, self.alloc_expr(a), self.alloc_expr(negc));
                    if is_left {
                        Expr::Cond(self.alloc_expr(cond), self.alloc_expr(left), {
                            self.alloc_expr(right)
                        })
                    } else {
                        Expr::Cond(self.alloc_expr(cond), self.alloc_expr(right), {
                            self.alloc_expr(left)
                        })
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sa, sb]));
        }
        if opname == "vbit" || opname == "vbif" || opname == "vbsl" {
            return Err(format!("unsupported NEON intrinsic {}", intr));
        }
        // Reversal within 64/32/16-bit blocks.
        if matches!(opname, "vrev64" | "vrev32" | "vrev16") {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects an argument", intr));
            }
            let unit_bytes = match opname {
                "vrev64" => 8,
                "vrev32" => 4,
                _ => 2,
            };
            let bl = (unit_bytes / elem_size).max(1);
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                Some(vty.clone()),
            );
            let vtid = self.intern_ty(vty.clone());
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let entries: Vec<Expr> = (0..n)
                .map(|i| {
                    let block = i / bl;
                    let within = i % bl;
                    let idx = block * bl + (bl - 1 - within);
                    Expr::Index(self.alloc_expr(cv.clone()), {
                        self.alloc_expr(Expr::Int(idx as i64))
                    })
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        // Unary vector operations.
        if matches!(
            opname,
            "vabs" | "vneg" | "vnot" | "vmvn" | "vsqrt" | "vrecpe" | "vrsqrte"
        ) {
            if args.is_empty() {
                return Err(format!("__builtin_neon_{} expects an argument", intr));
            }
            let opn = opname.to_string();
            let l = lane.clone();
            let arg0 = vec![args
                .into_iter()
                .next()
                .ok_or("intrinsic: missing argument")?];
            return self.ix_map_vec(vty, lane, n, &arg0, move |s, _, v| {
                let a = v[0].clone();
                Ok(match opn.as_str() {
                    "vabs" => Expr::Cond(
                        {
                            let __e466 = s.alloc_expr(a.clone());
                            let __e467 = s.alloc_expr(Expr::Int(0));

                            s.alloc_expr(Expr::BinOp(BinOp::Lt, __e466, __e467))
                        },
                        {
                            let __e469 = s.alloc_expr(a.clone());

                            s.alloc_expr(Expr::UnaryOp(UnOp::Neg, __e469))
                        },
                        s.alloc_expr(a),
                    ),
                    "vneg" => Expr::UnaryOp(UnOp::Neg, s.alloc_expr(a)),
                    "vnot" | "vmvn" => Expr::UnaryOp(UnOp::BitNot, s.alloc_expr(a)),
                    "vsqrt" => s.ix_sqrt(a, &l),
                    "vrecpe" => Expr::BinOp(BinOp::Div, s.alloc_expr(Expr::Float(1.0)), {
                        s.alloc_expr(a)
                    }),
                    _ => {
                        let one = s.alloc_expr(Expr::Float(1.0));
                        let sq = s.ix_sqrt(a, &l);
                        let sq_id = s.alloc_expr(sq);
                        Expr::BinOp(BinOp::Div, one, sq_id)
                    }
                })
            });
        }
        // Two-input bitwise helpers.
        if matches!(opname, "vand" | "vorr" | "veor" | "vbic" | "vorn") {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            let opn = opname.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..2], move |__p, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                Ok(match opn.as_str() {
                    "vand" => Expr::BinOp(BinOp::BitAnd, __p.alloc_expr(a), __p.alloc_expr(b)),
                    "vorr" => Expr::BinOp(BinOp::BitOr, __p.alloc_expr(a), __p.alloc_expr(b)),
                    "veor" => Expr::BinOp(BinOp::BitXor, __p.alloc_expr(a), __p.alloc_expr(b)),
                    "vbic" => Expr::BinOp(BinOp::BitAnd, __p.alloc_expr(a), {
                        let __e485 = __p.alloc_expr(b);

                        __p.alloc_expr(Expr::UnaryOp(UnOp::BitNot, __e485))
                    }),
                    _ => Expr::BinOp(BinOp::BitOr, __p.alloc_expr(a), {
                        let __e488 = __p.alloc_expr(b);

                        __p.alloc_expr(Expr::UnaryOp(UnOp::BitNot, __e488))
                    }),
                })
            });
        }
        // Simple binary arithmetic.
        let binop = match opname {
            "vadd" => Some(BinOp::Add),
            "vsub" => Some(BinOp::Sub),
            "vmul" => Some(BinOp::Mul),
            _ => None,
        };
        if let Some(op) = binop {
            if args.len() < 2 {
                return Err(format!("__builtin_neon_{} expects 2 arguments", intr));
            }
            return self.ix_map_vec(vty, lane, n, &args[..2], move |__p, _, v| {
                Ok(Expr::BinOp(op, __p.alloc_expr(v[0].clone()), {
                    __p.alloc_expr(v[1].clone())
                }))
            });
        }
        Err(format!("unsupported NEON intrinsic {}", intr))
    }

    // ---------------- RISC-V Vector (RVV) intrinsic expansion ----------------

    pub(super) fn ix_rvv_lane_lmul(code: &str) -> Option<(Type, usize)> {
        let lmuls = ["mf8", "mf4", "mf2", "m1", "m2", "m4", "m8"];
        let lm = lmuls.iter().find(|l| code.ends_with(*l))?;
        let base = &code[..code.len() - lm.len()];
        let lane = match base {
            "i8" => Type::I8,
            "u8" => Type::U8,
            "i16" => Type::I16,
            "u16" => Type::U16,
            "i32" => Type::I32,
            "u32" => Type::U32,
            "i64" => Type::I64,
            "u64" => Type::U64,
            "f32" => Type::F32,
            "f64" => Type::F64,
            _ => return None,
        };
        let bytes = match *lm {
            "mf8" => 2,
            "mf4" => 4,
            "mf2" => 8,
            "m1" => 16,
            "m2" => 32,
            "m4" => 64,
            _ => 128,
        };
        let esz = crate::ast::type_size(&lane);
        if bytes < esz {
            return None;
        }
        Some((lane, bytes / esz))
    }

    pub(super) fn ix_rvv_e_lmul(code: &str) -> Option<usize> {
        if !code.starts_with('e') {
            return None;
        }
        let end = code[1..].find(|c: char| !c.is_ascii_digit())? + 1;
        let bits: usize = code[1..end].parse().ok()?;
        let lm = &code[end..];
        let bytes = match lm {
            "mf8" => 2,
            "mf4" => 4,
            "mf2" => 8,
            "m1" => 16,
            "m2" => 32,
            "m4" => 64,
            "m8" => 128,
            _ => return None,
        };
        let esz = bits / 8;
        if esz == 0 || bytes < esz {
            return None;
        }
        Some(bytes / esz)
    }

    pub(super) fn ix_expand_rvv(&mut self, intr: &str, args: Vec<Expr>) -> Result<Expr, String> {
        if let Some(rest) = intr.strip_prefix("vsetvlmax_") {
            let n = Self::ix_rvv_e_lmul(rest)
                .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            return Ok(Expr::Cast(TID_U64, {
                self.alloc_expr(Expr::Int(n as i64))
            }));
        }
        if let Some(rest) = intr.strip_prefix("vsetvl_") {
            let n = Self::ix_rvv_e_lmul(rest)
                .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            let avl = args
                .into_iter()
                .next()
                .ok_or_else(|| format!("RVV intrinsic {} expects an argument", intr))?;
            let (t, _, st) = self.ix_mat(avl, Some(Type::U64));
            let cmp = Expr::BinOp(BinOp::Lt, self.alloc_expr(Expr::Ident(t)), {
                self.alloc_expr(Expr::UInt(n as u64))
            });
            let val = Expr::Cond(self.alloc_expr(cmp), self.alloc_expr(Expr::Ident(t)), {
                let __e497 = self.alloc_expr(Expr::Int(n as i64));

                self.alloc_expr(Expr::Cast(TID_U64, __e497))
            });
            return Ok(Expr::StmtExpr {
                stmts: vec![st],
                value: self.alloc_expr(val),
            });
        }
        // Scalar moves out of lane 0.
        if intr.starts_with("vmv_x_s_") || intr.starts_with("vfmv_f_s_") {
            let parts: Vec<&str> = intr.split('_').collect();
            let tytok = parts
                .iter()
                .skip(1)
                .find_map(|p| Self::ix_rvv_lane_lmul(p).map(|x| (*p, x)))
                .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
            let (lane, n) = tytok.1;
            let vty = Self::ix_vty(lane.clone(), n);
            let arg = args
                .into_iter()
                .next()
                .ok_or_else(|| format!("RVV intrinsic {} expects an argument", intr))?;
            let (t, _, st) = self.ix_mat(arg, Some(vty.clone()));
            let vtid = self.intern_ty(vty);
            let lane_tid = self.intern_ty(lane);
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(t)));
            let val = Expr::Cast(lane_tid, {
                let __e500 = self.alloc_expr(cv);
                let __e501 = self.alloc_expr(Expr::Int(0));

                self.alloc_expr(Expr::Index(__e500, __e501))
            });
            return Ok(Expr::StmtExpr {
                stmts: vec![st],
                value: self.alloc_expr(val),
            });
        }
        let parts: Vec<&str> = intr.split('_').collect();
        if parts.is_empty() {
            return Err(format!("unsupported RVV intrinsic {}", intr));
        }
        let op = parts[0];
        let last = parts.last().copied().unwrap_or("");
        let (lane, n) = Self::ix_rvv_lane_lmul(last)
            .ok_or_else(|| format!("unsupported RVV intrinsic {}", intr))?;
        let vty = Self::ix_vty(lane.clone(), n);
        let form = if parts.len() > 2 {
            parts[1..parts.len() - 1].join("_")
        } else {
            String::new()
        };

        // Vector loads and stores.
        if op.starts_with("vle") || op.starts_with("vse") {
            if op.starts_with("vle") {
                if args.is_empty() {
                    return Err(format!("RVV intrinsic {} expects a pointer", intr));
                }
                let mut it = args.into_iter();
                let ptr = it.next().ok_or("intrinsic: missing argument")?;
                let vl = it.next();
                let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
                let mut stmts = vec![sp];
                let vl_expr = if let Some(v) = vl {
                    let (tv, _, sv) = self.ix_mat(v, Some(Type::U64));
                    stmts.push(sv);
                    Expr::Ident(tv)
                } else {
                    Expr::UInt(n as u64)
                };
                let p = Expr::Ident(pt);
                let lane_tid = self.intern_ty(lane.clone());
                let entries: Vec<Expr> = (0..n)
                    .map(|i| {
                        let cond = Expr::BinOp(BinOp::Lt, self.alloc_expr(Expr::UInt(i as u64)), {
                            self.alloc_expr(vl_expr.clone())
                        });
                        Expr::Cond(
                            self.alloc_expr(cond),
                            {
                                let __e506 = self.alloc_expr(p.clone());
                                let __e507 = self.alloc_expr(Expr::Int(i as i64));

                                self.alloc_expr(Expr::Index(__e506, __e507))
                            },
                            {
                                let __e509 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cast(lane_tid, __e509))
                            },
                        )
                    })
                    .collect();
                return Ok(self.ix_build_vec_from_entries(vty, lane, entries, stmts));
            } else {
                if args.len() < 2 {
                    return Err(format!("RVV intrinsic {} expects pointer and value", intr));
                }
                let mut it = args.into_iter();
                let ptr = it.next().ok_or("intrinsic: missing argument")?;
                let val = it.next().ok_or("intrinsic: missing argument")?;
                let vl = it.next();
                let (pt, sp) = self.ix_mat_ptr(ptr, &lane);
                let (tv, _, sv) = self.ix_mat(val, Some(vty.clone()));
                let vtid = self.intern_ty(vty);
                let lane_tid = self.intern_ty(lane);
                let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tv)));
                let mut stmts = vec![sp, sv];
                let vl_expr = if let Some(v) = vl {
                    let (tv2, _, sv2) = self.ix_mat(v, Some(Type::U64));
                    stmts.push(sv2);
                    Expr::Ident(tv2)
                } else {
                    Expr::UInt(n as u64)
                };
                let p = Expr::Ident(pt);
                for i in 0..n {
                    let cond = Expr::BinOp(BinOp::Lt, self.alloc_expr(Expr::UInt(i as u64)), {
                        self.alloc_expr(vl_expr.clone())
                    });
                    let lhs = Expr::Index(self.alloc_expr(p.clone()), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    let rhs = Expr::Cast(lane_tid, {
                        let __e516 = self.alloc_expr(cv.clone());
                        let __e517 = self.alloc_expr(Expr::Int(i as i64));

                        self.alloc_expr(Expr::Index(__e516, __e517))
                    });
                    let lhs_id = self.alloc_expr(lhs);
                    let rhs_id = self.alloc_expr(rhs);
                    let assign_s =
                        self.alloc_stmt(Stmt::Expr(Expr::Assign(AssignOp::Set, lhs_id, rhs_id)));
                    stmts.push(Stmt::If {
                        cond,
                        then: assign_s,
                        els: None,
                    });
                }
                return Ok(Expr::StmtExpr {
                    stmts,
                    value: self.alloc_expr(Expr::Int(0)),
                });
            }
        }
        // Reductions: return a vector with the scalar result in lane 0.
        if op.starts_with("vred") || op.starts_with("vfred") {
            if args.len() < 2 {
                return Err(format!(
                    "RVV intrinsic {} expects a vector and scalar",
                    intr
                ));
            }
            let mut it = args.into_iter();
            let vec_arg = it.next().ok_or("intrinsic: missing argument")?;
            let init_arg = it.next().ok_or("intrinsic: missing argument")?;
            let (tv, _, sv) = self.ix_mat(vec_arg, Some(vty.clone()));
            let vtid = self.intern_ty(vty.clone());
            let lane_tid = self.intern_ty(lane.clone());
            let cv = Expr::Cast(vtid, self.alloc_expr(Expr::Ident(tv)));
            let init_ty = self.expr_type(&init_arg);
            let (ti, si) = if matches!(init_ty, Type::Vector(..)) {
                let (t, _, st) = self.ix_mat(init_arg, Some(vty.clone()));
                let lane0 = Expr::Index(
                    {
                        let __e522 = self.alloc_expr(Expr::Ident(t));

                        self.alloc_expr(Expr::Cast(vtid, __e522))
                    },
                    self.alloc_expr(Expr::Int(0)),
                );
                (lane0, st)
            } else {
                let (t, _, st) = self.ix_mat(init_arg, None);
                (Expr::Ident(t), st)
            };
            let mut acc = Expr::Cast(lane_tid, self.alloc_expr(ti));
            let is_max = op.starts_with("vredmax") || op.starts_with("vfredmax");
            let is_min = op.starts_with("vredmin") || op.starts_with("vfredmin");
            let is_and = op.starts_with("vredand");
            let is_or = op.starts_with("vredor");
            let is_xor = op.starts_with("vredxor");
            for i in 0..n {
                let x = Expr::Cast(lane_tid, {
                    let __e526 = self.alloc_expr(cv.clone());
                    let __e527 = self.alloc_expr(Expr::Int(i as i64));

                    self.alloc_expr(Expr::Index(__e526, __e527))
                });
                acc = if is_max {
                    Expr::Cond(
                        {
                            let __e529 = self.alloc_expr(acc.clone());
                            let __e530 = self.alloc_expr(x.clone());

                            self.alloc_expr(Expr::BinOp(BinOp::Gt, __e529, __e530))
                        },
                        self.alloc_expr(acc),
                        self.alloc_expr(x),
                    )
                } else if is_min {
                    Expr::Cond(
                        {
                            let __e534 = self.alloc_expr(acc.clone());
                            let __e535 = self.alloc_expr(x.clone());

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e534, __e535))
                        },
                        self.alloc_expr(acc),
                        self.alloc_expr(x),
                    )
                } else if is_and {
                    Expr::BinOp(BinOp::BitAnd, self.alloc_expr(acc), self.alloc_expr(x))
                } else if is_or {
                    Expr::BinOp(BinOp::BitOr, self.alloc_expr(acc), self.alloc_expr(x))
                } else if is_xor {
                    Expr::BinOp(BinOp::BitXor, self.alloc_expr(acc), self.alloc_expr(x))
                } else {
                    Expr::BinOp(BinOp::Add, self.alloc_expr(acc), self.alloc_expr(x))
                };
            }
            let entries: Vec<Expr> = (0..n)
                .map(|i| {
                    if i == 0 {
                        acc.clone()
                    } else {
                        Expr::Cast(lane_tid, self.alloc_expr(Expr::Int(0)))
                    }
                })
                .collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![sv, si]));
        }
        // Broadcast scalar to a vector.
        if (op == "vmv" || op == "vfmv") && (form == "v_x" || form == "v_i" || form == "v_f") {
            if args.is_empty() {
                return Err(format!("RVV intrinsic {} expects a scalar", intr));
            }
            let (t, _, st) = self.ix_mat(
                args.into_iter()
                    .next()
                    .ok_or("intrinsic: missing argument")?,
                None,
            );
            let entries: Vec<Expr> = (0..n).map(|_| Expr::Ident(t)).collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![st]));
        }
        if op == "vid" && form == "v" {
            let lane_tid = self.intern_ty(lane.clone());
            let entries: Vec<Expr> = (0..n)
                .map(|i| Expr::Cast(lane_tid, self.alloc_expr(Expr::Int(i as i64))))
                .collect();
            return Ok(self.ix_build_vec_from_entries(vty, lane, entries, vec![]));
        }
        // Fused multiply-accumulate forms.
        if matches!(
            op,
            "vfmacc" | "vfnmacc" | "vfmsac" | "vfnmsac" | "vmacc" | "vnmsac" | "vmsac"
        ) {
            if args.len() < 3 {
                return Err(format!("RVV intrinsic {} expects 3 arguments", intr));
            }
            let opn = op.to_string();
            return self.ix_map_vec(vty, lane, n, &args[..3], move |__p, _, v| {
                let prod = Expr::BinOp(BinOp::Mul, __p.alloc_expr(v[1].clone()), {
                    __p.alloc_expr(v[2].clone())
                });
                Ok(match opn.as_str() {
                    "vfmacc" | "vmacc" => Expr::BinOp(BinOp::Add, __p.alloc_expr(v[0].clone()), {
                        __p.alloc_expr(prod)
                    }),
                    "vfnmacc" | "vnmsac" => {
                        Expr::BinOp(BinOp::Sub, __p.alloc_expr(v[0].clone()), {
                            __p.alloc_expr(prod)
                        })
                    }
                    "vfmsac" | "vmsac" => Expr::BinOp(BinOp::Sub, __p.alloc_expr(prod), {
                        __p.alloc_expr(v[0].clone())
                    }),
                    _ => Expr::BinOp(
                        BinOp::Sub,
                        {
                            let __e557 = __p.alloc_expr(prod);

                            __p.alloc_expr(Expr::UnaryOp(UnOp::Neg, __e557))
                        },
                        __p.alloc_expr(v[0].clone()),
                    ),
                })
            });
        }
        // Unary vector operations.
        if form == "v" {
            if args.is_empty() {
                return Err(format!("RVV intrinsic {} expects an argument", intr));
            }
            let opn = op.to_string();
            let l = lane.clone();
            let arg0 = vec![args
                .into_iter()
                .next()
                .ok_or("intrinsic: missing argument")?];
            return self.ix_map_vec(vty, lane, n, &arg0, move |s, _, v| {
                let a = v[0].clone();
                Ok(match opn.as_str() {
                    "vfsqrt" => s.ix_sqrt(a, &l),
                    "vfsgnj" => a,
                    "vfabs" | "vabs" => Expr::Cond(
                        {
                            let __e560 = s.alloc_expr(a.clone());
                            let __e561 = s.alloc_expr(Expr::Int(0));

                            s.alloc_expr(Expr::BinOp(BinOp::Lt, __e560, __e561))
                        },
                        {
                            let __e563 = s.alloc_expr(a.clone());

                            s.alloc_expr(Expr::UnaryOp(UnOp::Neg, __e563))
                        },
                        s.alloc_expr(a),
                    ),
                    "vfneg" | "vneg" => Expr::UnaryOp(UnOp::Neg, s.alloc_expr(a)),
                    "vnot" => Expr::UnaryOp(UnOp::BitNot, s.alloc_expr(a)),
                    "vfrec7" => Expr::BinOp(BinOp::Div, s.alloc_expr(Expr::Float(1.0)), {
                        s.alloc_expr(a)
                    }),
                    "vfrsqrt7" => {
                        let one = s.alloc_expr(Expr::Float(1.0));
                        let sq = s.ix_sqrt(a, &l);
                        let sq_id = s.alloc_expr(sq);
                        Expr::BinOp(BinOp::Div, one, sq_id)
                    }
                    _ => return Err(format!("unsupported RVV intrinsic {}", opn)),
                })
            });
        }
        // Binary vector-vector / vector-scalar forms.
        if form == "vv" || form == "vx" || form == "vi" || form == "vf" || form == "vs" {
            if args.len() < 2 {
                return Err(format!("RVV intrinsic {} expects 2 arguments", intr));
            }
            let opn = op.to_string();
            let l = lane.clone();
            let reverse = matches!(op, "vrsub" | "vfrsub" | "vfrdiv");
            return self.ix_map_vec(vty, lane, n, &args[..2], move |p, _, v| {
                let a = v[0].clone();
                let b = v[1].clone();
                let (x, y) = if reverse { (b, a) } else { (a, b) };
                let is_int = matches!(
                    l,
                    Type::I8
                        | Type::I16
                        | Type::I32
                        | Type::I64
                        | Type::U8
                        | Type::U16
                        | Type::U32
                        | Type::U64
                );
                Ok(match opn.as_str() {
                    "vadd" | "vfadd" => Expr::BinOp(BinOp::Add, p.alloc_expr(x), p.alloc_expr(y)),
                    "vsub" | "vfsub" | "vrsub" | "vfrsub" => {
                        Expr::BinOp(BinOp::Sub, p.alloc_expr(x), p.alloc_expr(y))
                    }
                    "vmul" | "vfmul" => Expr::BinOp(BinOp::Mul, p.alloc_expr(x), p.alloc_expr(y)),
                    "vdiv" | "vfdiv" | "vfrdiv" => {
                        Expr::BinOp(BinOp::Div, p.alloc_expr(x), p.alloc_expr(y))
                    }
                    "vrem" => Expr::BinOp(BinOp::Mod, p.alloc_expr(x), p.alloc_expr(y)),
                    "vand" => Expr::BinOp(BinOp::BitAnd, p.alloc_expr(x), p.alloc_expr(y)),
                    "vor" => Expr::BinOp(BinOp::BitOr, p.alloc_expr(x), p.alloc_expr(y)),
                    "vxor" => Expr::BinOp(BinOp::BitXor, p.alloc_expr(x), p.alloc_expr(y)),
                    "vsll" => Expr::BinOp(BinOp::Shl, p.alloc_expr(x), p.alloc_expr(y)),
                    "vsrl" | "vsra" => Expr::BinOp(BinOp::Shr, p.alloc_expr(x), p.alloc_expr(y)),
                    "vmin" | "vfmin" => Expr::Cond(
                        {
                            let __e592 = p.alloc_expr(x.clone());
                            let __e593 = p.alloc_expr(y.clone());

                            p.alloc_expr(Expr::BinOp(BinOp::Lt, __e592, __e593))
                        },
                        p.alloc_expr(x),
                        p.alloc_expr(y),
                    ),
                    "vmax" | "vfmax" => Expr::Cond(
                        {
                            let __e597 = p.alloc_expr(x.clone());
                            let __e598 = p.alloc_expr(y.clone());

                            p.alloc_expr(Expr::BinOp(BinOp::Gt, __e597, __e598))
                        },
                        p.alloc_expr(x),
                        p.alloc_expr(y),
                    ),
                    "vsadd" if is_int => p.ix_sat(x, y, &l, false),
                    "vssub" if is_int => p.ix_sat(x, y, &l, true),
                    "vmseq" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap_or(TID_I32);
                        Expr::Cond(
                            {
                                let __e602 = p.alloc_expr(x);
                                let __e603 = p.alloc_expr(y);

                                p.alloc_expr(Expr::BinOp(BinOp::Eq, __e602, __e603))
                            },
                            {
                                let __e605 = p.alloc_expr(Expr::UInt(u64::MAX));

                                p.alloc_expr(Expr::Cast(l_tid, __e605))
                            },
                            {
                                let __e607 = p.alloc_expr(Expr::Int(0));

                                p.alloc_expr(Expr::Cast(l_tid, __e607))
                            },
                        )
                    }
                    "vmsne" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap_or(TID_I32);
                        Expr::Cond(
                            {
                                let __e609 = p.alloc_expr(x);
                                let __e610 = p.alloc_expr(y);

                                p.alloc_expr(Expr::BinOp(BinOp::Ne, __e609, __e610))
                            },
                            {
                                let __e612 = p.alloc_expr(Expr::UInt(u64::MAX));

                                p.alloc_expr(Expr::Cast(l_tid, __e612))
                            },
                            {
                                let __e614 = p.alloc_expr(Expr::Int(0));

                                p.alloc_expr(Expr::Cast(l_tid, __e614))
                            },
                        )
                    }
                    "vmslt" | "vmsltu" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap_or(TID_I32);
                        Expr::Cond(
                            {
                                let __e616 = p.alloc_expr(x);
                                let __e617 = p.alloc_expr(y);

                                p.alloc_expr(Expr::BinOp(BinOp::Lt, __e616, __e617))
                            },
                            {
                                let __e619 = p.alloc_expr(Expr::UInt(u64::MAX));

                                p.alloc_expr(Expr::Cast(l_tid, __e619))
                            },
                            {
                                let __e621 = p.alloc_expr(Expr::Int(0));

                                p.alloc_expr(Expr::Cast(l_tid, __e621))
                            },
                        )
                    }
                    "vmsgt" | "vmsgtu" => {
                        let l_tid = TypeInterner::prim_id(&l).unwrap_or(TID_I32);
                        Expr::Cond(
                            {
                                let __e623 = p.alloc_expr(x);
                                let __e624 = p.alloc_expr(y);

                                p.alloc_expr(Expr::BinOp(BinOp::Gt, __e623, __e624))
                            },
                            {
                                let __e626 = p.alloc_expr(Expr::UInt(u64::MAX));

                                p.alloc_expr(Expr::Cast(l_tid, __e626))
                            },
                            {
                                let __e628 = p.alloc_expr(Expr::Int(0));

                                p.alloc_expr(Expr::Cast(l_tid, __e628))
                            },
                        )
                    }
                    _ => return Err(format!("unsupported RVV intrinsic {}", opn)),
                })
            });
        }
        Err(format!("unsupported RVV intrinsic {}", intr))
    }

    pub(super) fn parse_builtin(&mut self, name: &str) -> Result<Option<Expr>, String> {
        if let Some(rest) = name.strip_prefix("__builtin_neon_") {
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(self.ix_expand_neon(rest, args)?));
        }
        if let Some(rest) = name.strip_prefix("__riscv_") {
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(self.ix_expand_rvv(rest, args)?));
        }
        // x86 intrinsics: _mm_* and __builtin_ia32_* become synthetic
        // calls intercepted in codegen.
        if name.starts_with("_mm_")
            || name.starts_with("_mm256_")
            || name.starts_with("_mm512_")
            || name.starts_with("__builtin_ia32_")
        {
            // Header-provided software intrinsics (AES/SHA/BMI) are ordinary
            // static inline functions, so let normal lookup resolve them.
            if matches!(
                name,
                "_mm_aesenc_si128"
                    | "_mm_aesenclast_si128"
                    | "_mm_aesdec_si128"
                    | "_mm_aesdeclast_si128"
                    | "_mm_aesimc_si128"
                    | "_mm_aeskeygenassist_si128"
                    | "_mm_sha1rnds4_epu32"
                    | "_mm_sha1nexte_epu32"
                    | "_mm_sha1msg1_epu32"
                    | "_mm_sha1msg2_epu32"
                    | "_mm_sha256rnds2_epu32"
                    | "_mm_sha256msg1_epu32"
                    | "_mm_sha256msg2_epu32"
                    | "_mm_crc32_u8"
                    | "_mm_crc32_u16"
                    | "_mm_crc32_u32"
                    | "_mm_crc32_u64"
            ) {
                return Ok(None);
            }
            if let Some(rest) = name.strip_prefix("_mm256_") {
                self.advance();
                let args = self.parse_call_args()?;
                return Ok(Some(self.ix_expand_x86(name, 32, rest, args)?));
            }
            if let Some(rest) = name.strip_prefix("_mm512_") {
                self.advance();
                let args = self.parse_call_args()?;
                return Ok(Some(self.ix_expand_x86(name, 64, rest, args)?));
            }
            let canon: String = if let Some(rest) = name.strip_prefix("__builtin_ia32_") {
                match rest {
                    "paddd128" => "add_epi32".to_string(),
                    "paddq128" => "add_epi64".to_string(),
                    "psubb128" => "sub_epi8".to_string(),
                    "psubw128" => "sub_epi16".to_string(),
                    "psubd128" => "sub_epi32".to_string(),
                    "psubq128" => "sub_epi64".to_string(),
                    "pmulld128" => "mullo_epi32".to_string(),
                    "movaps" => "load_ps".to_string(),
                    "movups" => "loadu_ps".to_string(),
                    "movapd" => "load_pd".to_string(),
                    "movupd" => "loadu_pd".to_string(),
                    "movdqa" => "load_si128".to_string(),
                    "movdqu" => "loadu_si128".to_string(),
                    "movhlps" => "movhl_ps".to_string(),
                    "movlhps" => "movlh_ps".to_string(),
                    "punpcklbw128" => "unpacklo_epi8".to_string(),
                    "punpckhbw128" => "unpackhi_epi8".to_string(),
                    "punpcklwd128" => "unpacklo_epi16".to_string(),
                    "punpckhwd128" => "unpackhi_epi16".to_string(),
                    "punpckldq128" => "unpacklo_epi32".to_string(),
                    "punpckhdq128" => "unpackhi_epi32".to_string(),
                    "punpcklqdq128" => "unpacklo_epi64".to_string(),
                    "punpckhqdq128" => "unpackhi_epi64".to_string(),
                    "pcmpeqb128" => "cmpeq_epi8".to_string(),
                    "pcmpeqw128" => "cmpeq_epi16".to_string(),
                    "pcmpeqd128" => "cmpeq_epi32".to_string(),
                    "pcmpgtb128" => "cmpgt_epi8".to_string(),
                    "pcmpgtw128" => "cmpgt_epi16".to_string(),
                    "pcmpgtd128" => "cmpgt_epi32".to_string(),
                    "pmovmskb128" => "movemask_epi8".to_string(),
                    "pshufd" => "shuffle_epi32".to_string(),
                    other => other.trim_end_matches("128").to_string(),
                }
            } else {
                name.strip_prefix("_mm_").unwrap_or(name).to_string()
            };
            let entry = crate::ast::IA32_TABLE.iter().find(|(n, _, _)| *n == canon);
            let Some((_, ret_code, param_codes)) = entry else {
                if name.starts_with("_mm_") {
                    self.advance();
                    let args = self.parse_call_args()?;
                    return Ok(Some(self.ix_expand_x86(name, 16, &canon, args)?));
                }
                return Err(format!("unsupported intrinsic {}", name));
            };
            let ret_ty = crate::ast::ia32_code_ty(ret_code);
            let param_tys: Vec<Type> = param_codes
                .iter()
                .map(|c| crate::ast::ia32_code_ty(c))
                .collect();
            let sym_name = format!("__crusty_ia32_{}", canon);
            let id = match self.lookup(&sym_name) {
                Some(id) => id,
                None => self.define(
                    &sym_name,
                    Type::Func {
                        ret: Rc::new(ret_ty),
                        params: param_tys.into_iter().map(Rc::new).collect(),
                        varargs: false,
                    },
                    false,
                ),
            };
            self.advance();
            let args = self.parse_call_args()?;
            return Ok(Some(Expr::Call {
                callee: { self.alloc_expr(Expr::Ident(id)) },
                args,
                ret_buf: None,
            }));
        }
        match name {
            "__builtin_expect"
            | "__builtin_expect_with_probability"
            | "__builtin_assume_aligned" => {
                self.advance();
                self.expect_punct("(")?;
                let e = self.parse_assign()?;
                while self.is_punct(",") {
                    self.advance();
                    let _ = self.parse_assign()?;
                }
                self.expect_punct(")")?;
                Ok(Some(e))
            }
            "__builtin_constant_p" => {
                self.advance();
                self.expect_punct("(")?;
                let e = self.parse_assign()?;
                self.expect_punct(")")?;
                if self.const_eval_ice(&e).is_some() || self.const_eval_f64(&e).is_some() {
                    Ok(Some(Expr::Int(1)))
                } else if !self.in_func {
                    Ok(Some(Expr::Int(0)))
                } else {
                    Ok(Some(Expr::BuiltinConstP(self.alloc_expr(e))))
                }
            }
            "__builtin_unreachable" | "__builtin_trap" | "__builtin_debugtrap" => {
                self.advance();
                self.skip_parens()?;
                // Synthetic callee intercepted in codegen (emits a trap
                // instruction; never returns).
                let sname = if name == "__builtin_trap" {
                    "__crusty_trap"
                } else {
                    "__crusty_unreachable"
                };
                let id = match self.lookup(sname) {
                    Some(id) => id,
                    None => self.define(
                        sname,
                        Type::Func {
                            ret: Rc::new(Type::Void),
                            params: vec![],
                            varargs: false,
                        },
                        false,
                    ),
                };
                Ok(Some(Expr::Call {
                    callee: { self.alloc_expr(Expr::Ident(id)) },
                    args: vec![],
                    ret_buf: None,
                }))
            }
            "__builtin_types_compatible_p" => {
                self.advance();
                self.expect_punct("(")?;
                let a = self.parse_type_name()?;
                self.expect_punct(",")?;
                let b = self.parse_type_name()?;
                self.expect_punct(")")?;
                fn compat(x: &Type, y: &Type) -> bool {
                    match (x, y) {
                        (Type::Atomic(ex), _) => compat(ex, y),
                        (_, Type::Atomic(ey)) => compat(x, ey),
                        (Type::Array(ex, sx), Type::Array(ey, sy)) => {
                            compat(ex, ey) && (sx == sy || sx.is_none() || sy.is_none())
                        }
                        (Type::Ptr(px), Type::Ptr(py)) => compat(px, py),
                        (
                            Type::Struct {
                                name: Some(nx),
                                is_union: ux,
                                fields: fx,
                                ..
                            },
                            Type::Struct {
                                name: Some(ny),
                                is_union: uy,
                                fields: fy,
                                ..
                            },
                        ) => ux == uy && nx == ny && (fx.is_none() || fy.is_none() || fx == fy),
                        _ => x == y,
                    }
                }
                Ok(Some(Expr::Int(if compat(&a, &b) { 1 } else { 0 })))
            }
            "__builtin_offsetof" => {
                self.advance();
                self.expect_punct("(")?;
                let mut ty = self.parse_type_name()?;
                self.expect_punct(",")?;
                let mut off = 0usize;
                let mut dyn_terms: Vec<Expr> = Vec::new();
                loop {
                    if matches!(self.cur(), Some(Tok::Ident(_))) {
                        let m = self.expect_ident()?;
                        if let Some((o, l)) = self.find_field(&ty, &m) {
                            off += o;
                            ty = l.ty.clone();
                        }
                    } else if self.is_punct("[") {
                        self.advance();
                        let idx = self.parse_assign()?;
                        let elem = match &ty {
                            Type::Array(e, _) | Type::Ptr(e) => e.as_ref().clone(),
                            _ => ty.clone(),
                        };
                        let esz = self.type_size(&elem);
                        if let Some(n) = self.const_eval_ice(&idx) {
                            off = off.wrapping_add((n as usize).wrapping_mul(esz));
                        } else if esz > 0 {
                            let sz_tid = self.intern_ty(Type::U64);
                            let cast_idx = Expr::Cast(sz_tid, self.alloc_expr(idx));
                            let term = if esz == 1 {
                                cast_idx
                            } else {
                                Expr::BinOp(BinOp::Mul, self.alloc_expr(cast_idx), {
                                    self.alloc_expr(Expr::Int(esz as i64))
                                })
                            };
                            dyn_terms.push(term);
                        }
                        ty = elem;
                        self.expect_punct("]")?;
                    } else {
                        break;
                    }
                    if self.is_punct(".") {
                        self.advance();
                        continue;
                    }
                    if self.is_punct("[") {
                        continue;
                    }
                    break;
                }
                self.expect_punct(")")?;
                let mut res = Expr::Int(off as i64);
                for term in dyn_terms {
                    res = Expr::BinOp(BinOp::Add, self.alloc_expr(res), self.alloc_expr(term));
                }
                Ok(Some(res))
            }
            "__builtin_inf"
            | "__builtin_inff"
            | "__builtin_infl"
            | "__builtin_huge_val"
            | "__builtin_huge_valf"
            | "__builtin_huge_vall" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::Float(f64::INFINITY)))
            }
            "__builtin_nan" | "__builtin_nanf" | "__builtin_nanl" | "__builtin_nans"
            | "__builtin_nansf" | "__builtin_nansl" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::Float(f64::NAN)))
            }
            "__builtin_va_start" | "__builtin_c23_va_start" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                if self.is_punct(",") {
                    self.advance();
                    let _last = self.parse_assign()?;
                }
                self.expect_punct(")")?;
                Ok(Some(Expr::VaStart {
                    ap: self.alloc_expr(ap),
                    state: 0,
                }))
            }
            "__builtin_va_arg" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                self.expect_punct(",")?;
                let ty = self.parse_type_name()?;
                self.expect_punct(")")?;
                let ty_id = self.intern_ty(ty);
                Ok(Some(Expr::VaArg(self.alloc_expr(ap), ty_id)))
            }
            "__builtin_va_end" => {
                self.advance();
                self.expect_punct("(")?;
                let ap = self.parse_assign()?;
                self.expect_punct(")")?;
                Ok(Some(Expr::VaEnd(self.alloc_expr(ap))))
            }
            "__builtin_va_copy" => {
                self.advance();
                self.expect_punct("(")?;
                let dst = self.parse_assign()?;
                self.expect_punct(",")?;
                let src = self.parse_assign()?;
                self.expect_punct(")")?;
                Ok(Some(Expr::VaCopy {
                    dst: self.alloc_expr(dst),
                    src: self.alloc_expr(src),
                    state: 0,
                }))
            }
            "__builtin_tgmath" => {
                // `__builtin_tgmath(f, d, l, cf, c, cl, arg)`: dispatch to
                // the function matching arg's (complex) floating type.
                self.advance();
                let args = self.parse_call_args()?;
                // Two GCC forms: (f, d, l, cf, c, cl, arg) and the
                // real-only (f, d, l, arg) used for creal/cimag.
                let complex_form = match args.len() {
                    7 => true,
                    4 => false,
                    _ => return Ok(None),
                };
                let mut it = args.into_iter();
                let nfunc = if complex_form { 6 } else { 3 };
                let mut names: Vec<Expr> = Vec::with_capacity(nfunc);
                for _ in 0..nfunc {
                    names.push(it.next().ok_or("intrinsic: missing argument")?);
                }
                let arg = it.next().ok_or("intrinsic: missing argument")?;
                let idx = match self.expr_type(&arg) {
                    Type::Complex(el) => match el.as_ref() {
                        Type::F32 => {
                            if complex_form {
                                3
                            } else {
                                0
                            }
                        }
                        Type::F80 => {
                            if complex_form {
                                5
                            } else {
                                2
                            }
                        }
                        _ => {
                            if complex_form {
                                4
                            } else {
                                1
                            }
                        }
                    },
                    Type::F32 => 0,
                    Type::F80 => 2,
                    _ => 1,
                };
                let callee = names
                    .into_iter()
                    .nth(idx)
                    .ok_or("__builtin_choose_expr: index out of range")?;
                let arg = if let Type::Complex(el) = self.expr_type(&arg) {
                    let (t, stmt) = self.cx_materialize(arg, &el);
                    Expr::StmtExpr {
                        stmts: vec![stmt],
                        value: self.alloc_expr(Expr::Ident(t)),
                    }
                } else {
                    arg
                };
                Ok(Some(Expr::Call {
                    callee: { self.alloc_expr(callee) },
                    args: vec![arg],
                    ret_buf: None,
                }))
            }
            "__builtin_bswap16" | "__builtin_bswap32" | "__builtin_bswap64" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(a) => a,
                    None => return Ok(None),
                };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let res = match name {
                        "__builtin_bswap16" => (v as u16).swap_bytes() as u64,
                        "__builtin_bswap32" => (v as u32).swap_bytes() as u64,
                        _ => (v as u64).swap_bytes(),
                    };
                    return Ok(Some(match name {
                        "__builtin_bswap16" => {
                            Expr::Cast(TID_U16, self.alloc_expr(Expr::UInt(res)))
                        }
                        "__builtin_bswap32" => {
                            Expr::Cast(TID_U32, self.alloc_expr(Expr::UInt(res)))
                        }
                        _ => Expr::UInt(res),
                    }));
                }
                if self.target == Target::X86_64 && name != "__builtin_bswap16" {
                    let (sname, rty) = if name == "__builtin_bswap32" {
                        ("__crusty_bswap32", Type::U32)
                    } else {
                        ("__crusty_bswap64", Type::U64)
                    };
                    let id = self.ensure_synthetic_fn(sname, rty.clone(), vec![rty]);
                    return Ok(Some(Expr::Call {
                        callee: { self.alloc_expr(Expr::Ident(id)) },
                        args: vec![arg],
                        ret_buf: None,
                    }));
                }
                let (nbytes, work_ty, result_ty): (usize, Type, Type) = match name {
                    "__builtin_bswap16" => (2, Type::U32, Type::U16),
                    "__builtin_bswap32" => (4, Type::U32, Type::U32),
                    _ => (8, Type::U64, Type::U64),
                };
                let t = self.alloc_local("", work_ty.clone());
                let work_tid = self.intern_ty(work_ty.clone());
                let mut acc: Option<Expr> = None;
                for i in 0..nbytes {
                    let src_shift = (i * 8) as i64;
                    let dst_shift = ((nbytes - 1 - i) * 8) as i64;
                    let ident_id = self.alloc_expr(Expr::Ident(t));
                    let cast_expr = Expr::Cast(work_tid, ident_id);
                    let __e642 = self.alloc_expr(cast_expr);
                    let __e643 = self.alloc_expr(Expr::Int(src_shift));
                    let __e644 = self.alloc_expr(Expr::BinOp(BinOp::Shr, __e642, __e643));
                    let __e645 = self.alloc_expr(Expr::Int(0xff));
                    let byte = Expr::BinOp(BinOp::BitAnd, __e644, __e645);
                    let term = if dst_shift > 0 {
                        Expr::BinOp(BinOp::Shl, self.alloc_expr(byte), {
                            self.alloc_expr(Expr::Int(dst_shift))
                        })
                    } else {
                        byte
                    };
                    acc = Some(match acc {
                        None => term,
                        Some(a) => {
                            Expr::BinOp(BinOp::BitOr, self.alloc_expr(a), self.alloc_expr(term))
                        }
                    });
                }
                let value = match acc {
                    Some(v) if result_ty != work_ty => {
                        let rtid = self.intern_ty(result_ty);
                        Expr::Cast(rtid, self.alloc_expr(v))
                    }
                    Some(v) => v,
                    None => Expr::Int(0),
                };
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef {
                        sym: t,
                        init: Some(arg),
                    }])],
                    value: self.alloc_expr(value),
                }))
            }
            "__builtin_choose_expr" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let (c, x, y) = (it.next(), it.next(), it.next());
                match (c, x, y) {
                    (Some(c), Some(x), Some(y)) => Ok(Some(match self.const_eval(&c) {
                        Some(v) if v != 0 => x,
                        Some(_) => y,
                        None => Expr::Cond(self.alloc_expr(c), self.alloc_expr(x), {
                            self.alloc_expr(y)
                        }),
                    })),
                    _ => Ok(None),
                }
            }
            "__atomic_is_lock_free" | "__atomic_always_lock_free" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let elem = match self.expr_type(&a0) {
                    Type::Ptr(el) => el.as_ref().clone(),
                    t => t,
                };
                let elem = if let Type::Atomic(inner) = &elem {
                    (**inner).clone()
                } else {
                    elem
                };
                Ok(Some(Expr::Int((type_size(&elem) <= 8) as i64)))
            }
            "__atomic_load_n"
            | "__atomic_load"
            | "__atomic_store_n"
            | "__atomic_store"
            | "__atomic_exchange_n"
            | "__atomic_exchange"
            | "__atomic_fetch_add"
            | "__atomic_fetch_add_n"
            | "__atomic_fetch_sub"
            | "__atomic_fetch_sub_n"
            | "__atomic_fetch_and"
            | "__atomic_fetch_and_n"
            | "__atomic_fetch_or"
            | "__atomic_fetch_or_n"
            | "__atomic_fetch_xor"
            | "__atomic_fetch_xor_n"
            | "__atomic_test_and_set"
            | "__atomic_clear"
            | "__atomic_compare_exchange_n"
            | "__atomic_compare_exchange" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = it.next();
                let a1 = it.next();
                let a2 = it.next();
                let a3 = it.next();
                let (a0, a1) = match (a0, a1) {
                    (Some(x), Some(y)) => (x, y),
                    _ => return Ok(None),
                };
                let aop = |p_self: &mut Parser, kind: AtomicKind, ptr: Expr, val: Option<Expr>| {
                    let ptr = p_self.alloc_expr(ptr);
                    let val = val.map(|v| p_self.alloc_expr(v));
                    Expr::AtomicOp {
                        kind,
                        ptr,
                        val,
                        expected: None,
                    }
                };
                let out = match name {
                    "__atomic_load_n" => aop(self, AtomicKind::Load, a0, None),
                    "__atomic_load" => {
                        let load = aop(self, AtomicKind::Load, a0, None);
                        let d = Expr::UnaryOp(UnOp::Deref, self.alloc_expr(a1));
                        let __e655 = self.alloc_expr(d);
                        let __e656 = self.alloc_expr(load);
                        Expr::Assign(AssignOp::Set, __e655, __e656)
                    }
                    "__atomic_store_n" => aop(self, AtomicKind::Store, a0, Some(a1)),
                    "__atomic_store" => {
                        let d = Expr::UnaryOp(UnOp::Deref, self.alloc_expr(a1));
                        aop(self, AtomicKind::Store, a0, Some(d))
                    }
                    "__atomic_test_and_set" => {
                        aop(self, AtomicKind::Exchange, a0, Some(Expr::Int(1)))
                    }
                    "__atomic_clear" => aop(self, AtomicKind::Store, a0, Some(Expr::Int(0))),
                    "__atomic_exchange_n" => aop(self, AtomicKind::Exchange, a0, Some(a1)),
                    "__atomic_exchange" => {
                        let a2 = match a2 {
                            Some(x) => x,
                            None => return Ok(None),
                        };
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            _ => Type::I64,
                        };
                        let tmp = self.alloc_local("", elem);
                        let d1 = Expr::UnaryOp(UnOp::Deref, self.alloc_expr(a1));
                        let ex = aop(self, AtomicKind::Exchange, a0, Some(d1));
                        let d2 = Expr::UnaryOp(UnOp::Deref, self.alloc_expr(a2));
                        Expr::Comma(vec![
                            Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(tmp)), {
                                self.alloc_expr(ex)
                            }),
                            Expr::Assign(AssignOp::Set, self.alloc_expr(d2), {
                                self.alloc_expr(Expr::Ident(tmp))
                            }),
                            Expr::Ident(tmp),
                        ])
                    }
                    "__atomic_compare_exchange_n" => {
                        let a2 = match a2 {
                            Some(x) => x,
                            None => return Ok(None),
                        };
                        Expr::AtomicOp {
                            kind: AtomicKind::Cas,
                            ptr: self.alloc_expr(a0),
                            val: Some(self.alloc_expr(a2)),
                            expected: Some(self.alloc_expr(a1)),
                        }
                    }
                    "__atomic_compare_exchange" => {
                        let a2 = match a2 {
                            Some(x) => x,
                            None => return Ok(None),
                        };
                        let _ = a3;
                        let d2 = Expr::UnaryOp(UnOp::Deref, self.alloc_expr(a2));
                        let d2_id = self.alloc_expr(d2);
                        Expr::AtomicOp {
                            kind: AtomicKind::Cas,
                            ptr: self.alloc_expr(a0),
                            val: Some(d2_id),
                            expected: Some(self.alloc_expr(a1)),
                        }
                    }
                    _ => {
                        let kind = match name {
                            "__atomic_fetch_add" | "__atomic_fetch_add_n" => AtomicKind::FetchAdd,
                            "__atomic_fetch_sub" | "__atomic_fetch_sub_n" => AtomicKind::FetchSub,
                            "__atomic_fetch_and" | "__atomic_fetch_and_n" => AtomicKind::FetchAnd,
                            "__atomic_fetch_or" | "__atomic_fetch_or_n" => AtomicKind::FetchOr,
                            _ => AtomicKind::FetchXor,
                        };
                        // GCC rejects fetch-ops on floating-point types.
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            t => t,
                        };
                        let elem = if let Type::Atomic(inner) = &elem {
                            (**inner).clone()
                        } else {
                            elem
                        };
                        if matches!(elem, Type::F32 | Type::F64 | Type::F80 | Type::Complex(_)) {
                            return Err(format!(
                                "{} is not supported for floating-point types",
                                name
                            ));
                        }
                        aop(self, kind, a0, Some(a1))
                    }
                };
                Ok(Some(out))
            }
            "__atomic_thread_fence" | "__atomic_signal_fence" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::AtomicOp {
                    kind: AtomicKind::Fence,
                    ptr: self.alloc_expr(Expr::Int(0)),
                    val: None,
                    expected: None,
                }))
            }
            "__sync_synchronize" => {
                self.advance();
                self.skip_parens()?;
                Ok(Some(Expr::AtomicOp {
                    kind: AtomicKind::Fence,
                    ptr: self.alloc_expr(Expr::Int(0)),
                    val: None,
                    expected: None,
                }))
            }
            "__builtin_clz"
            | "__builtin_clzl"
            | "__builtin_clzll"
            | "__builtin_ctz"
            | "__builtin_ctzl"
            | "__builtin_ctzll"
            | "__builtin_popcount"
            | "__builtin_popcountl"
            | "__builtin_popcountll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let wide = if name.ends_with("ll") {
                    true
                } else if name.ends_with('l') {
                    self.long_size == 8
                } else {
                    false
                };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if name.contains("popcount") {
                        if wide {
                            (v as u64).count_ones()
                        } else {
                            (v as u32).count_ones()
                        }
                    } else if name.contains("ctz") {
                        if wide {
                            (v as u64).trailing_zeros()
                        } else {
                            (v as u32).trailing_zeros()
                        }
                    } else {
                        if wide {
                            (v as u64).leading_zeros()
                        } else {
                            (v as u32).leading_zeros()
                        }
                    };
                    return Ok(Some(Expr::Int(ans as i64)));
                }
                let (tt, width): (Type, i64) = if wide {
                    (Type::U64, 64)
                } else {
                    (Type::U32, 32)
                };
                if self.target == Target::X86_64 {
                    let sname = if name.contains("popcount") {
                        if wide {
                            "__crusty_popcnt64"
                        } else {
                            "__crusty_popcnt32"
                        }
                    } else if name.contains("ctz") {
                        if wide {
                            "__crusty_ctz64"
                        } else {
                            "__crusty_ctz32"
                        }
                    } else {
                        if wide {
                            "__crusty_clz64"
                        } else {
                            "__crusty_clz32"
                        }
                    };
                    let id = self.ensure_synthetic_fn(sname, Type::I32, vec![tt]);
                    return Ok(Some(Expr::Call {
                        callee: { self.alloc_expr(Expr::Ident(id)) },
                        args: vec![arg],
                        ret_buf: None,
                    }));
                }
                let t = self.alloc_local("", tt.clone());
                let n = self.alloc_local("", Type::I32);
                let id = |s: SymId| Expr::Ident(s);
                let shift1 = Expr::Assign(AssignOp::Set, self.alloc_expr(id(t)), {
                    let __e663 = self.alloc_expr(id(t));
                    let __e664 = self.alloc_expr(Expr::Int(1));

                    self.alloc_expr(Expr::BinOp(BinOp::Shr, __e663, __e664))
                });
                let incn = Expr::IncDec {
                    inc: true,
                    pre: false,
                    e: { self.alloc_expr(id(n)) },
                };
                let (cond, body, value): (Expr, Vec<Stmt>, Expr) = if name.contains("popcount") {
                    (
                        Expr::BinOp(BinOp::Ne, self.alloc_expr(id(t)), {
                            self.alloc_expr(Expr::Int(0))
                        }),
                        vec![
                            Stmt::Expr(Expr::Assign(AssignOp::Add, self.alloc_expr(id(n)), {
                                let __e670 = self.alloc_expr(id(t));
                                let __e671 = self.alloc_expr(Expr::Int(1));

                                self.alloc_expr(Expr::BinOp(BinOp::BitAnd, __e670, __e671))
                            })),
                            Stmt::Expr(shift1),
                        ],
                        id(n),
                    )
                } else if name.contains("ctz") {
                    (
                        Expr::BinOp(
                            BinOp::LogAnd,
                            {
                                let __e673 = self.alloc_expr(id(t));
                                let __e674 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Ne, __e673, __e674))
                            },
                            {
                                let __e676 = self.alloc_expr(id(t));
                                let __e677 = self.alloc_expr(Expr::Int(1));
                                let __e678 =
                                    self.alloc_expr(Expr::BinOp(BinOp::BitAnd, __e676, __e677));
                                let __e679 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::BinOp(BinOp::Eq, __e678, __e679))
                            },
                        ),
                        vec![Stmt::Expr(shift1), Stmt::Expr(incn)],
                        id(n),
                    )
                } else {
                    // clz: count shifts to zero, answer is width - count.
                    (
                        Expr::BinOp(BinOp::Ne, self.alloc_expr(id(t)), {
                            self.alloc_expr(Expr::Int(0))
                        }),
                        vec![Stmt::Expr(shift1), Stmt::Expr(incn)],
                        Expr::BinOp(BinOp::Sub, self.alloc_expr(Expr::Int(width)), {
                            self.alloc_expr(id(n))
                        }),
                    )
                };
                let tt_id = self.intern_ty(tt);
                let body_id = self.alloc_stmt(Stmt::Block(body));
                let stmts = vec![
                    Stmt::Decl(vec![VarDef {
                        sym: t,
                        init: Some(Expr::Cast(tt_id, self.alloc_expr(arg))),
                    }]),
                    Stmt::Decl(vec![VarDef {
                        sym: n,
                        init: Some(Expr::Int(0)),
                    }]),
                    Stmt::While {
                        cond,
                        body: body_id,
                    },
                ];
                Ok(Some(Expr::StmtExpr {
                    stmts,
                    value: self.alloc_expr(value),
                }))
            }
            "__builtin_add_overflow"
            | "__builtin_sub_overflow"
            | "__builtin_mul_overflow"
            | "__builtin_uadd_overflow"
            | "__builtin_usub_overflow"
            | "__builtin_umul_overflow" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let (a, b, res) = match (it.next(), it.next(), it.next()) {
                    (Some(x), Some(y), Some(z)) => (x, y, z),
                    _ => return Ok(None),
                };
                let elem = match self.expr_type(&res) {
                    Type::Ptr(el) => (*el).clone(),
                    _ => return Ok(None),
                };
                let op = if name.contains("add") {
                    BinOp::Add
                } else if name.contains("sub") {
                    BinOp::Sub
                } else {
                    BinOp::Mul
                };
                let is_wide_128 = matches!(elem, Type::I128 | Type::U128)
                    || matches!(elem, Type::BitInt(b, _) if b > 64);
                if is_wide_128 {
                    let signed = matches!(elem, Type::I128 | Type::BitInt(_, true));
                    let wty = if signed { Type::I128 } else { Type::U128 };
                    let va = self.alloc_local("", wty.clone());
                    let vb = self.alloc_local("", wty.clone());
                    let vr = self.alloc_local("", wty.clone());
                    let id = |s: SymId| Expr::Ident(s);
                    let sum_e = Expr::BinOp(op, self.alloc_expr(id(va)), self.alloc_expr(id(vb)));
                    let wty_id = self.intern_ty(wty.clone());
                    let cond = match (&op, signed) {
                        (BinOp::Add, false) => Expr::BinOp(BinOp::Lt, self.alloc_expr(id(vr)), {
                            self.alloc_expr(id(va))
                        }),
                        (BinOp::Sub, false) => Expr::BinOp(BinOp::Lt, self.alloc_expr(id(va)), {
                            self.alloc_expr(id(vb))
                        }),
                        (BinOp::Add, true) => {
                            let x1 = Expr::BinOp(BinOp::BitXor, self.alloc_expr(id(va)), {
                                self.alloc_expr(id(vr))
                            });
                            let x2 = Expr::BinOp(BinOp::BitXor, self.alloc_expr(id(vb)), {
                                self.alloc_expr(id(vr))
                            });
                            let both = Expr::BinOp(BinOp::BitAnd, self.alloc_expr(x1), {
                                self.alloc_expr(x2)
                            });
                            Expr::BinOp(BinOp::Lt, self.alloc_expr(both), {
                                let __e699 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cast(wty_id, __e699))
                            })
                        }
                        (BinOp::Sub, true) => {
                            let x1 = Expr::BinOp(BinOp::BitXor, self.alloc_expr(id(va)), {
                                self.alloc_expr(id(vb))
                            });
                            let x2 = Expr::BinOp(BinOp::BitXor, self.alloc_expr(id(va)), {
                                self.alloc_expr(id(vr))
                            });
                            let both = Expr::BinOp(BinOp::BitAnd, self.alloc_expr(x1), {
                                self.alloc_expr(x2)
                            });
                            Expr::BinOp(BinOp::Lt, self.alloc_expr(both), {
                                let __e708 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cast(wty_id, __e708))
                            })
                        }
                        _ => {
                            // mul: b != 0 && (res / b != a)
                            let nz = Expr::BinOp(BinOp::Ne, self.alloc_expr(id(vb)), {
                                let __e711 = self.alloc_expr(Expr::Int(0));

                                self.alloc_expr(Expr::Cast(wty_id, __e711))
                            });
                            let div = Expr::BinOp(BinOp::Div, self.alloc_expr(id(vr)), {
                                self.alloc_expr(id(vb))
                            });
                            let neq = Expr::BinOp(BinOp::Ne, self.alloc_expr(div), {
                                self.alloc_expr(id(va))
                            });
                            Expr::BinOp(BinOp::LogAnd, self.alloc_expr(nz), {
                                self.alloc_expr(neq)
                            })
                        }
                    };
                    let elem_id = self.intern_ty(elem.clone());
                    return Ok(Some(Expr::Comma(vec![
                        Expr::Assign(AssignOp::Set, self.alloc_expr(id(va)), {
                            let __e720 = self.alloc_expr(a);

                            self.alloc_expr(Expr::Cast(wty_id, __e720))
                        }),
                        Expr::Assign(AssignOp::Set, self.alloc_expr(id(vb)), {
                            let __e723 = self.alloc_expr(b);

                            self.alloc_expr(Expr::Cast(wty_id, __e723))
                        }),
                        Expr::Assign(AssignOp::Set, self.alloc_expr(id(vr)), {
                            self.alloc_expr(sum_e)
                        }),
                        Expr::Assign(
                            AssignOp::Set,
                            {
                                let __e727 = self.alloc_expr(res);

                                self.alloc_expr(Expr::UnaryOp(UnOp::Deref, __e727))
                            },
                            {
                                let __e729 = self.alloc_expr(id(vr));

                                self.alloc_expr(Expr::Cast(elem_id, __e729))
                            },
                        ),
                        cond,
                    ])));
                }
                let wide = self.alloc_local("", Type::I128);
                let tmp = self.alloc_local("", elem.clone());
                let wide_expr = Expr::BinOp(
                    op,
                    {
                        let __e731 = self.alloc_expr(a);

                        self.alloc_expr(Expr::Cast(TID_I128, __e731))
                    },
                    {
                        let __e733 = self.alloc_expr(b);

                        self.alloc_expr(Expr::Cast(TID_I128, __e733))
                    },
                );
                let (bits, signed) = match &elem {
                    Type::BitInt(b, s) => ((*b as u32).clamp(1, 64), *s),
                    _ => (
                        (type_size(&elem) * 8).min(64) as u32,
                        matches!(elem, Type::I8 | Type::I16 | Type::I32 | Type::I64),
                    ),
                };
                let cond = if signed {
                    let maxv = ((1i128 << (bits - 1)) - 1) as i64;
                    let minv = (-(1i128 << (bits - 1))) as i64;
                    Expr::BinOp(
                        BinOp::LogOr,
                        {
                            let __e735 = self.alloc_expr(Expr::Ident(wide));
                            let __e736 = self.alloc_expr(Expr::Int(maxv));

                            self.alloc_expr(Expr::BinOp(BinOp::Gt, __e735, __e736))
                        },
                        {
                            let __e738 = self.alloc_expr(Expr::Ident(wide));
                            let __e739 = self.alloc_expr(Expr::Int(minv));

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e738, __e739))
                        },
                    )
                } else if bits >= 64 {
                    Expr::BinOp(
                        BinOp::LogOr,
                        {
                            let __e741 = self.alloc_expr(Expr::Ident(wide));
                            let __e742 = self.alloc_expr(Expr::Int(0));

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e741, __e742))
                        },
                        {
                            let __e744 = self.alloc_expr(Expr::Ident(wide));
                            let __e745 = self.alloc_expr(Expr::Cast(TID_U128, __e744));
                            let __e746 = self.alloc_expr(Expr::UInt(u64::MAX));
                            let __e747 = self.alloc_expr(Expr::Cast(TID_U128, __e746));

                            self.alloc_expr(Expr::BinOp(BinOp::Gt, __e745, __e747))
                        },
                    )
                } else {
                    let maxv = (((1u128 << bits) - 1) as u64) as i64;
                    Expr::BinOp(
                        BinOp::LogOr,
                        {
                            let __e749 = self.alloc_expr(Expr::Ident(wide));
                            let __e750 = self.alloc_expr(Expr::Int(0));

                            self.alloc_expr(Expr::BinOp(BinOp::Lt, __e749, __e750))
                        },
                        {
                            let __e752 = self.alloc_expr(Expr::Ident(wide));
                            let __e753 = self.alloc_expr(Expr::Int(maxv));

                            self.alloc_expr(Expr::BinOp(BinOp::Gt, __e752, __e753))
                        },
                    )
                };
                let elem_id = self.intern_ty(elem);
                Ok(Some(Expr::Comma(vec![
                    Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(wide)), {
                        self.alloc_expr(wide_expr)
                    }),
                    Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(tmp)), {
                        let __e758 = self.alloc_expr(Expr::Ident(wide));

                        self.alloc_expr(Expr::Cast(elem_id, __e758))
                    }),
                    Expr::Assign(
                        AssignOp::Set,
                        {
                            let __e760 = self.alloc_expr(res);

                            self.alloc_expr(Expr::UnaryOp(UnOp::Deref, __e760))
                        },
                        self.alloc_expr(Expr::Ident(tmp)),
                    ),
                    cond,
                ])))
            }
            "__sync_val_compare_and_swap"
            | "__sync_bool_compare_and_swap"
            | "__sync_lock_test_and_set"
            | "__sync_fetch_and_add"
            | "__sync_fetch_and_sub"
            | "__sync_fetch_and_and"
            | "__sync_fetch_and_or"
            | "__sync_fetch_and_xor" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let a0 = it.next();
                let a1 = it.next();
                let a2 = it.next();
                let (a0, a1) = match (a0, a1) {
                    (Some(x), Some(y)) => (x, y),
                    _ => return Ok(None),
                };
                let aop = |p_self: &mut Parser, kind: AtomicKind, ptr: Expr, val: Option<Expr>| {
                    let ptr = p_self.alloc_expr(ptr);
                    let val = val.map(|v| p_self.alloc_expr(v));
                    Expr::AtomicOp {
                        kind,
                        ptr,
                        val,
                        expected: None,
                    }
                };
                let out = match name {
                    "__sync_lock_test_and_set" => aop(self, AtomicKind::Exchange, a0, Some(a1)),
                    "__sync_fetch_and_add" => aop(self, AtomicKind::FetchAdd, a0, Some(a1)),
                    "__sync_fetch_and_sub" => aop(self, AtomicKind::FetchSub, a0, Some(a1)),
                    "__sync_fetch_and_and" => aop(self, AtomicKind::FetchAnd, a0, Some(a1)),
                    "__sync_fetch_and_or" => aop(self, AtomicKind::FetchOr, a0, Some(a1)),
                    "__sync_fetch_and_xor" => aop(self, AtomicKind::FetchXor, a0, Some(a1)),
                    _ => {
                        // val/bool compare-and-swap via a temporary expected slot.
                        let a2 = match a2 {
                            Some(x) => x,
                            None => return Ok(None),
                        };
                        let elem = match self.expr_type(&a0) {
                            Type::Ptr(el) => el.as_ref().clone(),
                            _ => Type::I64,
                        };
                        let tmp = self.alloc_local("", elem);
                        let tmp_ident = self.alloc_expr(Expr::Ident(tmp));
                        let tmp_addr = self.alloc_expr(Expr::UnaryOp(UnOp::Addr, tmp_ident));
                        let cas = Expr::AtomicOp {
                            kind: AtomicKind::Cas,
                            ptr: self.alloc_expr(a0),
                            val: Some(self.alloc_expr(a2)),
                            expected: Some(tmp_addr),
                        };
                        let mut seq = vec![
                            Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(tmp)), {
                                self.alloc_expr(a1)
                            }),
                            cas,
                        ];
                        if name == "__sync_val_compare_and_swap" {
                            seq.push(Expr::Ident(tmp));
                        }
                        Expr::Comma(seq)
                    }
                };
                Ok(Some(out))
            }
            "__builtin_ffs" | "__builtin_ffsl" | "__builtin_ffsll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let wide = if name.ends_with("ll") {
                    true
                } else if name.ends_with('l') {
                    self.long_size == 8
                } else {
                    false
                };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if wide {
                        if v == 0 {
                            0
                        } else {
                            (v as u64).trailing_zeros() as i64 + 1
                        }
                    } else {
                        let v32 = v as u32;
                        if v32 == 0 {
                            0
                        } else {
                            v32.trailing_zeros() as i64 + 1
                        }
                    };
                    return Ok(Some(Expr::Int(ans)));
                }
                let tt = if wide { Type::U64 } else { Type::U32 };
                let t = self.alloc_local("", tt.clone());
                let ctz_fn = if wide {
                    "__crusty_ctz64"
                } else {
                    "__crusty_ctz32"
                };
                let ctz_expr = if self.target == Target::X86_64 {
                    let id = self.ensure_synthetic_fn(ctz_fn, Type::I32, vec![tt.clone()]);
                    Expr::Call {
                        callee: { self.alloc_expr(Expr::Ident(id)) },
                        args: vec![Expr::Ident(t)],
                        ret_buf: None,
                    }
                } else {
                    let n = self.alloc_local("", Type::I32);
                    let shift1 = Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(t)), {
                        let __e768 = self.alloc_expr(Expr::Ident(t));
                        let __e769 = self.alloc_expr(Expr::Int(1));

                        self.alloc_expr(Expr::BinOp(BinOp::Shr, __e768, __e769))
                    });
                    let incn = Expr::IncDec {
                        inc: true,
                        pre: false,
                        e: { self.alloc_expr(Expr::Ident(n)) },
                    };
                    let cond = Expr::BinOp(
                        BinOp::Eq,
                        {
                            let __e772 = self.alloc_expr(Expr::Ident(t));
                            let __e773 = self.alloc_expr(Expr::Int(1));

                            self.alloc_expr(Expr::BinOp(BinOp::BitAnd, __e772, __e773))
                        },
                        self.alloc_expr(Expr::Int(0)),
                    );
                    let body_id =
                        self.alloc_stmt(Stmt::Block(vec![Stmt::Expr(shift1), Stmt::Expr(incn)]));
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef {
                                sym: n,
                                init: Some(Expr::Int(0)),
                            }]),
                            Stmt::While {
                                cond,
                                body: body_id,
                            },
                        ],
                        value: self.alloc_expr(Expr::Ident(n)),
                    }
                };
                let cond_zero = Expr::BinOp(BinOp::Eq, self.alloc_expr(Expr::Ident(t)), {
                    self.alloc_expr(Expr::Int(0))
                });
                let plus1 = Expr::BinOp(BinOp::Add, self.alloc_expr(ctz_expr), {
                    self.alloc_expr(Expr::Int(1))
                });
                let tt_id = self.intern_ty(tt.clone());
                let __e781 = self.alloc_expr(cond_zero);
                let __e782 = self.alloc_expr(Expr::Int(0));
                let __e783 = self.alloc_expr(plus1);
                let cond_value = self.alloc_expr(Expr::Cond(__e781, __e782, __e783));
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef {
                        sym: t,
                        init: Some(Expr::Cast(tt_id, self.alloc_expr(arg))),
                    }])],
                    value: cond_value,
                }))
            }
            "__builtin_parity" | "__builtin_parityl" | "__builtin_parityll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let wide = if name.ends_with("ll") {
                    true
                } else if name.ends_with('l') {
                    self.long_size == 8
                } else {
                    false
                };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ones = if wide {
                        (v as u64).count_ones()
                    } else {
                        (v as u32).count_ones()
                    };
                    return Ok(Some(Expr::Int((ones & 1) as i64)));
                }
                let tt = if wide { Type::U64 } else { Type::U32 };
                let tt_id = self.intern_ty(tt.clone());
                let pop_expr = if self.target == Target::X86_64 {
                    let sname = if wide {
                        "__crusty_popcnt64"
                    } else {
                        "__crusty_popcnt32"
                    };
                    let id = self.ensure_synthetic_fn(sname, Type::I32, vec![tt]);
                    Expr::Call {
                        callee: { self.alloc_expr(Expr::Ident(id)) },
                        args: vec![Expr::Cast(tt_id, self.alloc_expr(arg))],
                        ret_buf: None,
                    }
                } else {
                    let t = self.alloc_local("", tt);
                    let n = self.alloc_local("", Type::I32);
                    let shift1 = Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(t)), {
                        let __e787 = self.alloc_expr(Expr::Ident(t));
                        let __e788 = self.alloc_expr(Expr::Int(1));

                        self.alloc_expr(Expr::BinOp(BinOp::Shr, __e787, __e788))
                    });
                    let cond = Expr::BinOp(BinOp::Ne, self.alloc_expr(Expr::Ident(t)), {
                        self.alloc_expr(Expr::Int(0))
                    });
                    let body = vec![
                        Stmt::Expr(Expr::Assign(
                            AssignOp::Add,
                            self.alloc_expr(Expr::Ident(n)),
                            {
                                let __e793 = self.alloc_expr(Expr::Ident(t));
                                let __e794 = self.alloc_expr(Expr::Int(1));

                                self.alloc_expr(Expr::BinOp(BinOp::BitAnd, __e793, __e794))
                            },
                        )),
                        Stmt::Expr(shift1),
                    ];
                    let body_id = self.alloc_stmt(Stmt::Block(body));
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef {
                                sym: t,
                                init: Some(Expr::Cast(tt_id, self.alloc_expr(arg))),
                            }]),
                            Stmt::Decl(vec![VarDef {
                                sym: n,
                                init: Some(Expr::Int(0)),
                            }]),
                            Stmt::While {
                                cond,
                                body: body_id,
                            },
                        ],
                        value: self.alloc_expr(Expr::Ident(n)),
                    }
                };
                Ok(Some(Expr::BinOp(
                    BinOp::BitAnd,
                    self.alloc_expr(pop_expr),
                    self.alloc_expr(Expr::Int(1)),
                )))
            }
            "__builtin_clrsb" | "__builtin_clrsbl" | "__builtin_clrsbll" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let arg = match it.next() {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let wide = if name.ends_with("ll") {
                    true
                } else if name.ends_with('l') {
                    self.long_size == 8
                } else {
                    false
                };
                let width = if wide { 64i64 } else { 32i64 };
                if let Some(v) = self.const_eval_ice(&arg) {
                    let ans = if wide {
                        let u = if v < 0 { !(v as u64) } else { v as u64 };
                        if u == 0 {
                            63
                        } else {
                            u.leading_zeros() as i64 - 1
                        }
                    } else {
                        let v32 = v as i32;
                        let u = if v32 < 0 { !(v32 as u32) } else { v32 as u32 };
                        if u == 0 {
                            31
                        } else {
                            u.leading_zeros() as i64 - 1
                        }
                    };
                    return Ok(Some(Expr::Int(ans)));
                }
                let stype = if wide { Type::I64 } else { Type::I32 };
                let utype = if wide { Type::U64 } else { Type::U32 };
                let s = self.alloc_local("", stype.clone());
                let u = self.alloc_local("", utype.clone());
                let cond_neg = Expr::BinOp(BinOp::Lt, self.alloc_expr(Expr::Ident(s)), {
                    self.alloc_expr(Expr::Int(0))
                });
                let inv = Expr::UnaryOp(UnOp::BitNot, self.alloc_expr(Expr::Ident(s)));
                let utype_id = self.intern_ty(utype.clone());
                let abs_u = Expr::Cast(utype_id, {
                    let __e802 = self.alloc_expr(cond_neg);
                    let __e803 = self.alloc_expr(inv);
                    let __e804 = self.alloc_expr(Expr::Ident(s));

                    self.alloc_expr(Expr::Cond(__e802, __e803, __e804))
                });
                let clz_e = if self.target == Target::X86_64 {
                    let id = self.ensure_synthetic_fn(
                        if wide {
                            "__crusty_clz64"
                        } else {
                            "__crusty_clz32"
                        },
                        Type::I32,
                        vec![utype.clone()],
                    );
                    Expr::Call {
                        callee: { self.alloc_expr(Expr::Ident(id)) },
                        args: vec![Expr::Ident(u)],
                        ret_buf: None,
                    }
                } else {
                    let n = self.alloc_local("", Type::I32);
                    let t = self.alloc_local("", utype.clone());
                    let shift1 = Expr::Assign(AssignOp::Set, self.alloc_expr(Expr::Ident(t)), {
                        let __e808 = self.alloc_expr(Expr::Ident(t));
                        let __e809 = self.alloc_expr(Expr::Int(1));

                        self.alloc_expr(Expr::BinOp(BinOp::Shr, __e808, __e809))
                    });
                    let incn = Expr::IncDec {
                        inc: true,
                        pre: false,
                        e: { self.alloc_expr(Expr::Ident(n)) },
                    };
                    let cond = Expr::BinOp(BinOp::Ne, self.alloc_expr(Expr::Ident(t)), {
                        self.alloc_expr(Expr::Int(0))
                    });
                    let body_id =
                        self.alloc_stmt(Stmt::Block(vec![Stmt::Expr(shift1), Stmt::Expr(incn)]));
                    let __e814 = self.alloc_expr(Expr::Int(width));
                    let __e815 = self.alloc_expr(Expr::Ident(n));
                    let sub_value = self.alloc_expr(Expr::BinOp(BinOp::Sub, __e814, __e815));
                    Expr::StmtExpr {
                        stmts: vec![
                            Stmt::Decl(vec![VarDef {
                                sym: t,
                                init: Some(Expr::Ident(u)),
                            }]),
                            Stmt::Decl(vec![VarDef {
                                sym: n,
                                init: Some(Expr::Int(0)),
                            }]),
                            Stmt::While {
                                cond,
                                body: body_id,
                            },
                        ],
                        value: sub_value,
                    }
                };
                let is_z = Expr::BinOp(BinOp::Eq, self.alloc_expr(Expr::Ident(u)), {
                    self.alloc_expr(Expr::Int(0))
                });
                let res = Expr::Cond(
                    self.alloc_expr(is_z),
                    self.alloc_expr(Expr::Int(width - 1)),
                    {
                        let __e820 = self.alloc_expr(clz_e);
                        let __e821 = self.alloc_expr(Expr::Int(1));

                        self.alloc_expr(Expr::BinOp(BinOp::Sub, __e820, __e821))
                    },
                );
                let stype_id = self.intern_ty(stype);
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![
                        Stmt::Decl(vec![VarDef {
                            sym: s,
                            init: Some(Expr::Cast(stype_id, self.alloc_expr(arg))),
                        }]),
                        Stmt::Decl(vec![VarDef {
                            sym: u,
                            init: Some(abs_u),
                        }]),
                    ],
                    value: self.alloc_expr(res),
                }))
            }
            "__builtin_object_size" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let ptr = it.next();
                let kind = it.next().and_then(|e| self.const_eval_ice(&e)).unwrap_or(0);
                let sz_ty = if self.long_size == 4 {
                    Type::U32
                } else {
                    Type::U64
                };
                let known = ptr.and_then(|p| {
                    let mut cur: &Expr = &p;
                    while let Expr::Cast(_, inner) | Expr::Qual(_, inner) = cur {
                        cur = self.expr_ref(*inner);
                    }
                    match cur {
                        Expr::Ident(s) => {
                            let t = self.resolve_ty(self.sym_ty(*s));
                            if matches!(t, Type::Array(_, Some(_))) {
                                Some(self.type_size(&t))
                            } else {
                                None
                            }
                        }
                        Expr::Field(..) | Expr::PtrField(..) => {
                            let t = self.resolve_ty(&self.expr_type(cur));
                            if matches!(t, Type::Array(_, Some(_))) {
                                Some(self.type_size(&t))
                            } else {
                                None
                            }
                        }
                        Expr::UnaryOp(UnOp::Addr, inner) => {
                            let mut cur = self.expr_ref(*inner);
                            while let Expr::Qual(_, x) = cur {
                                cur = self.expr_ref(*x);
                            }
                            match cur {
                                Expr::Ident(s) => {
                                    let t = self.resolve_ty(self.sym_ty(*s));
                                    if !crate::ast::type_has_vla(&t) {
                                        Some(self.type_size(&t))
                                    } else {
                                        None
                                    }
                                }
                                Expr::Field(..) | Expr::PtrField(..) | Expr::Index(..) => {
                                    let t = self.resolve_ty(&self.expr_type(cur));
                                    if !crate::ast::type_has_vla(&t) {
                                        Some(self.type_size(&t))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                });
                let val = if let Some(sz) = known {
                    sz as u64
                } else if (kind & 2) != 0 {
                    0
                } else if self.long_size == 4 {
                    u32::MAX as u64
                } else {
                    u64::MAX
                };
                let sz_tid = self.intern_ty(sz_ty);
                Ok(Some(Expr::Cast(sz_tid, {
                    self.alloc_expr(Expr::UInt(val))
                })))
            }
            "__builtin___memcpy_chk"
            | "__builtin___memmove_chk"
            | "__builtin___memset_chk"
            | "__builtin___strcpy_chk"
            | "__builtin___strncpy_chk"
            | "__builtin___strcat_chk"
            | "__builtin___strncat_chk" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                if args.len() >= 2 {
                    args.pop();
                } // drop object_size arg
                let real = name
                    .trim_start_matches("__builtin___")
                    .trim_end_matches("_chk");
                let vp = Type::Ptr(Rc::new(Type::Void));
                let cp = Type::Ptr(Rc::new(Type::I8));
                let sz = if self.long_size == 4 {
                    Type::U32
                } else {
                    Type::U64
                };
                if (name == "__builtin_strlen" && args.len() == 1)
                    || (name == "__builtin_strcmp" && args.len() == 2)
                    || (name == "__builtin_strncmp" && args.len() == 3)
                {
                    fn str_lit_bytes<'a>(ea: &'a AstArena<Expr>, e: &'a Expr) -> Option<&'a [u8]> {
                        match e {
                            Expr::Str(b) => Some(b),
                            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                                str_lit_bytes(ea, ea.get(*inner))
                            }
                            _ => None,
                        }
                    }
                    if name == "__builtin_strlen" {
                        if let Some(bytes) = str_lit_bytes(&self.expr_arena, &args[0]) {
                            let len =
                                bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()) as u64;
                            let sz_id = self.intern_ty(sz);
                            return Ok(Some(Expr::Cast(sz_id, {
                                self.alloc_expr(Expr::UInt(len))
                            })));
                        }
                    } else if let (Some(b1), Some(b2)) = (
                        str_lit_bytes(&self.expr_arena, &args[0]),
                        str_lit_bytes(&self.expr_arena, &args[1]),
                    ) {
                        let s1 = &b1[..b1.iter().position(|&b| b == 0).unwrap_or(b1.len())];
                        let s2 = &b2[..b2.iter().position(|&b| b == 0).unwrap_or(b2.len())];
                        let limit = if name == "__builtin_strncmp" {
                            self.const_eval_ice(&args[2]).map(|v| v.max(0) as usize)
                        } else {
                            Some(usize::MAX)
                        };
                        if let Some(lim) = limit {
                            let a = &s1[..s1.len().min(lim)];
                            let b = &s2[..s2.len().min(lim)];
                            let cmp = match a.cmp(b) {
                                std::cmp::Ordering::Less => -1i64,
                                std::cmp::Ordering::Equal => 0i64,
                                std::cmp::Ordering::Greater => 1i64,
                            };
                            return Ok(Some(Expr::Int(cmp)));
                        }
                    }
                }
                if name == "__builtin_memcpy" && args.len() == 3 && self.in_func {
                    if let Some(n) = self.const_eval_ice(&args[2]) {
                        if matches!(n, 0 | 1 | 2 | 4 | 8 | 16) {
                            let d_sym = self.define(
                                &format!("__mc_d_{}", self.syms.len()),
                                vp.clone(),
                                false,
                            );
                            self.frame_size = (self.frame_size + 7) & !7;
                            self.frame_size += 8;
                            self.syms[d_sym].slot = Some(self.frame_size);
                            let s_sym = self.define(
                                &format!("__mc_s_{}", self.syms.len()),
                                vp.clone(),
                                false,
                            );
                            self.frame_size += 8;
                            self.syms[s_sym].slot = Some(self.frame_size);
                            let mut args = args;
                            let src_e = args.remove(1);
                            let dst_e = args.remove(0);
                            let mut stmts = vec![Stmt::Decl(vec![
                                VarDef {
                                    sym: d_sym,
                                    init: Some(dst_e),
                                },
                                VarDef {
                                    sym: s_sym,
                                    init: Some(src_e),
                                },
                            ])];
                            if n == 16 {
                                let u64p = self.intern_ty(Type::Ptr(Rc::new(Type::U64)));
                                for idx in 0..2i64 {
                                    let lhs = Expr::Index(
                                        {
                                            let __e826 = self.alloc_expr(Expr::Ident(d_sym));

                                            self.alloc_expr(Expr::Cast(u64p, __e826))
                                        },
                                        self.alloc_expr(Expr::Int(idx)),
                                    );
                                    let rhs = Expr::Index(
                                        {
                                            let __e829 = self.alloc_expr(Expr::Ident(s_sym));

                                            self.alloc_expr(Expr::Cast(u64p, __e829))
                                        },
                                        self.alloc_expr(Expr::Int(idx)),
                                    );
                                    stmts.push(Stmt::Expr(Expr::Assign(
                                        AssignOp::Set,
                                        self.alloc_expr(lhs),
                                        self.alloc_expr(rhs),
                                    )));
                                }
                            } else if n > 0 {
                                let elem = match n {
                                    1 => Type::U8,
                                    2 => Type::U16,
                                    4 => Type::U32,
                                    _ => Type::U64,
                                };
                                let ep = self.intern_ty(Type::Ptr(Rc::new(elem)));
                                let lhs = Expr::UnaryOp(UnOp::Deref, {
                                    let __e834 = self.alloc_expr(Expr::Ident(d_sym));

                                    self.alloc_expr(Expr::Cast(ep, __e834))
                                });
                                let rhs = Expr::UnaryOp(UnOp::Deref, {
                                    let __e836 = self.alloc_expr(Expr::Ident(s_sym));

                                    self.alloc_expr(Expr::Cast(ep, __e836))
                                });
                                stmts.push(Stmt::Expr(Expr::Assign(
                                    AssignOp::Set,
                                    self.alloc_expr(lhs),
                                    self.alloc_expr(rhs),
                                )));
                            }
                            return Ok(Some(Expr::StmtExpr {
                                stmts,
                                value: self.alloc_expr(Expr::Ident(d_sym)),
                            }));
                        }
                    }
                }
                let (ret, params) = match real {
                    "memcpy" | "memmove" => (vp.clone(), vec![vp.clone(), vp, sz]),
                    "memset" => (vp.clone(), vec![vp, Type::I32, sz]),
                    "strcpy" | "strcat" => (cp.clone(), vec![cp.clone(), cp]),
                    _ => (cp.clone(), vec![cp.clone(), cp, sz]),
                };
                let id = self.ensure_synthetic_fn(real, ret, params);
                Ok(Some(Expr::Call {
                    callee: { self.alloc_expr(Expr::Ident(id)) },
                    args,
                    ret_buf: None,
                }))
            }
            "__builtin_memcpy" | "__builtin_memmove" | "__builtin_memset" | "__builtin_memcmp"
            | "__builtin_memchr" | "__builtin_strlen" | "__builtin_strcmp" | "__builtin_strcpy"
            | "__builtin_strncpy" | "__builtin_strcat" | "__builtin_strncat"
            | "__builtin_strchr" | "__builtin_strrchr" | "__builtin_index" | "__builtin_rindex"
            | "__builtin_strstr" | "__builtin_strpbrk" | "__builtin_abort" | "__builtin_exit"
            | "__builtin_malloc" | "__builtin_calloc" | "__builtin_realloc" | "__builtin_free"
            | "__builtin_alloca" => {
                self.advance();
                let args = self.parse_call_args()?;
                if name == "__builtin_alloca" && args.len() == 1 {
                    let vp = Type::Ptr(Rc::new(Type::Void));
                    self.static_counter += 1;
                    let tmp = format!("__alloca_{}", self.static_counter);
                    let sym = self.define(&tmp, vp, false);
                    let align = self.type_align(&Type::I64).max(8);
                    self.frame_size = (self.frame_size + align - 1) & !(align - 1);
                    self.frame_size += 8;
                    self.syms[sym].slot = Some(self.frame_size);
                    let sz_arg = args.into_iter().next().unwrap();
                    return Ok(Some(Expr::StmtExpr {
                        stmts: vec![Stmt::Vla {
                            sym,
                            size: sz_arg,
                            elem_size: 1,
                        }],
                        value: self.alloc_expr(Expr::Ident(sym)),
                    }));
                }
                let real = if name == "__builtin_alloca" {
                    "alloca"
                } else if name == "__builtin_index" {
                    "strchr"
                } else if name == "__builtin_rindex" {
                    "strrchr"
                } else {
                    name.trim_start_matches("__builtin_")
                };
                let vp = Type::Ptr(Rc::new(Type::Void));
                let cp = Type::Ptr(Rc::new(Type::I8));
                let sz = if self.long_size == 4 {
                    Type::U32
                } else {
                    Type::U64
                };
                if (name == "__builtin_strlen" && args.len() == 1)
                    || (name == "__builtin_strcmp" && args.len() == 2)
                    || (name == "__builtin_strncmp" && args.len() == 3)
                {
                    fn str_lit_bytes<'a>(ea: &'a AstArena<Expr>, e: &'a Expr) -> Option<&'a [u8]> {
                        match e {
                            Expr::Str(b) => Some(b),
                            Expr::Cast(_, inner) | Expr::Qual(_, inner) => {
                                str_lit_bytes(ea, ea.get(*inner))
                            }
                            _ => None,
                        }
                    }
                    if name == "__builtin_strlen" {
                        if let Some(bytes) = str_lit_bytes(&self.expr_arena, &args[0]) {
                            let len =
                                bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()) as u64;
                            let sz_id = self.intern_ty(sz);
                            return Ok(Some(Expr::Cast(sz_id, {
                                self.alloc_expr(Expr::UInt(len))
                            })));
                        }
                    } else if let (Some(b1), Some(b2)) = (
                        str_lit_bytes(&self.expr_arena, &args[0]),
                        str_lit_bytes(&self.expr_arena, &args[1]),
                    ) {
                        let s1 = &b1[..b1.iter().position(|&b| b == 0).unwrap_or(b1.len())];
                        let s2 = &b2[..b2.iter().position(|&b| b == 0).unwrap_or(b2.len())];
                        let limit = if name == "__builtin_strncmp" {
                            self.const_eval_ice(&args[2]).map(|v| v.max(0) as usize)
                        } else {
                            Some(usize::MAX)
                        };
                        if let Some(lim) = limit {
                            let a = &s1[..s1.len().min(lim)];
                            let b = &s2[..s2.len().min(lim)];
                            let cmp = match a.cmp(b) {
                                std::cmp::Ordering::Less => -1i64,
                                std::cmp::Ordering::Equal => 0i64,
                                std::cmp::Ordering::Greater => 1i64,
                            };
                            return Ok(Some(Expr::Int(cmp)));
                        }
                    }
                }
                if name == "__builtin_memcpy" && args.len() == 3 && self.in_func {
                    if let Some(n) = self.const_eval_ice(&args[2]) {
                        if matches!(n, 0 | 1 | 2 | 4 | 8 | 16) {
                            let d_sym = self.define(
                                &format!("__mc_d_{}", self.syms.len()),
                                vp.clone(),
                                false,
                            );
                            self.frame_size = (self.frame_size + 7) & !7;
                            self.frame_size += 8;
                            self.syms[d_sym].slot = Some(self.frame_size);
                            let s_sym = self.define(
                                &format!("__mc_s_{}", self.syms.len()),
                                vp.clone(),
                                false,
                            );
                            self.frame_size += 8;
                            self.syms[s_sym].slot = Some(self.frame_size);
                            let mut args = args;
                            let src_e = args.remove(1);
                            let dst_e = args.remove(0);
                            let mut stmts = vec![Stmt::Decl(vec![
                                VarDef {
                                    sym: d_sym,
                                    init: Some(dst_e),
                                },
                                VarDef {
                                    sym: s_sym,
                                    init: Some(src_e),
                                },
                            ])];
                            if n == 16 {
                                let u64p = self.intern_ty(Type::Ptr(Rc::new(Type::U64)));
                                for idx in 0..2i64 {
                                    let lhs = Expr::Index(
                                        {
                                            let __e842 = self.alloc_expr(Expr::Ident(d_sym));

                                            self.alloc_expr(Expr::Cast(u64p, __e842))
                                        },
                                        self.alloc_expr(Expr::Int(idx)),
                                    );
                                    let rhs = Expr::Index(
                                        {
                                            let __e845 = self.alloc_expr(Expr::Ident(s_sym));

                                            self.alloc_expr(Expr::Cast(u64p, __e845))
                                        },
                                        self.alloc_expr(Expr::Int(idx)),
                                    );
                                    stmts.push(Stmt::Expr(Expr::Assign(
                                        AssignOp::Set,
                                        self.alloc_expr(lhs),
                                        self.alloc_expr(rhs),
                                    )));
                                }
                            } else if n > 0 {
                                let elem = match n {
                                    1 => Type::U8,
                                    2 => Type::U16,
                                    4 => Type::U32,
                                    _ => Type::U64,
                                };
                                let ep = self.intern_ty(Type::Ptr(Rc::new(elem)));
                                let lhs = Expr::UnaryOp(UnOp::Deref, {
                                    let __e850 = self.alloc_expr(Expr::Ident(d_sym));

                                    self.alloc_expr(Expr::Cast(ep, __e850))
                                });
                                let rhs = Expr::UnaryOp(UnOp::Deref, {
                                    let __e852 = self.alloc_expr(Expr::Ident(s_sym));

                                    self.alloc_expr(Expr::Cast(ep, __e852))
                                });
                                stmts.push(Stmt::Expr(Expr::Assign(
                                    AssignOp::Set,
                                    self.alloc_expr(lhs),
                                    self.alloc_expr(rhs),
                                )));
                            }
                            return Ok(Some(Expr::StmtExpr {
                                stmts,
                                value: self.alloc_expr(Expr::Ident(d_sym)),
                            }));
                        }
                    }
                }
                let (ret, params) = match real {
                    "memcpy" | "memmove" => (vp.clone(), vec![vp.clone(), vp, sz]),
                    "memset" => (vp.clone(), vec![vp, Type::I32, sz]),
                    "memcmp" => (Type::I32, vec![vp.clone(), vp, sz]),
                    "memchr" => (vp.clone(), vec![vp, Type::I32, sz]),
                    "strlen" => (sz, vec![cp]),
                    "strcmp" => (Type::I32, vec![cp.clone(), cp]),
                    "strcpy" | "strcat" | "strstr" | "strpbrk" => {
                        (cp.clone(), vec![cp.clone(), cp])
                    }
                    "strncpy" | "strncat" => (cp.clone(), vec![cp.clone(), cp, sz]),
                    "strchr" | "strrchr" => (cp.clone(), vec![cp, Type::I32]),
                    "abort" => (Type::Void, vec![]),
                    "exit" => (Type::Void, vec![Type::I32]),
                    "malloc" | "alloca" => (vp, vec![sz]),
                    "calloc" => (vp, vec![sz.clone(), sz]),
                    "realloc" => (vp.clone(), vec![vp, sz]),
                    "free" => (Type::Void, vec![vp]),
                    _ => (Type::I32, vec![]),
                };
                let id = self.ensure_synthetic_fn(real, ret, params);
                Ok(Some(Expr::Call {
                    callee: { self.alloc_expr(Expr::Ident(id)) },
                    args,
                    ret_buf: None,
                }))
            }
            "__builtin_extract_return_addr" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                let vp = Type::Ptr(Rc::new(Type::Void));
                if let Some(a) = args.drain(..).next() {
                    return Ok(Some(a));
                }
                let vp_id = self.intern_ty(vp);
                Ok(Some(Expr::Cast(vp_id, self.alloc_expr(Expr::Int(0)))))
            }
            "__builtin_return_address" | "__builtin_frame_address" => {
                self.advance();
                let mut it = self.parse_call_args()?.into_iter();
                let lvl = it.next().and_then(|e| self.const_eval_ice(&e)).unwrap_or(0);
                let vp = Type::Ptr(Rc::new(Type::Void));
                let vp_id = self.intern_ty(vp.clone());
                if lvl != 0 {
                    return Ok(Some(Expr::Cast(vp_id, self.alloc_expr(Expr::Int(0)))));
                }
                let out = self.alloc_local("", vp.clone());
                let asm_tmpl = match (name, self.target) {
                    ("__builtin_frame_address", Target::X86_64) => "movq %%rbp, %0",
                    ("__builtin_return_address", Target::X86_64) => "movq 8(%%rbp), %0",
                    ("__builtin_frame_address", Target::Aarch64) => "mov %0, x29",
                    ("__builtin_return_address", Target::Aarch64) => "ldr %0, [x29, #8]",
                    ("__builtin_frame_address", Target::RiscV64) => "mv %0, s0",
                    ("__builtin_return_address", Target::RiscV64) => "ld %0, -8(s0)",
                    ("__builtin_frame_address", Target::LoongArch64) => "move %0, $fp",
                    ("__builtin_return_address", Target::LoongArch64) => "ld.d %0, $fp, -8",
                    ("__builtin_frame_address", Target::Ppc64) => "mr %0, 31",
                    ("__builtin_return_address", Target::Ppc64) => "ld %0, 32(31)",
                    _ => return Ok(Some(Expr::Cast(vp_id, self.alloc_expr(Expr::Int(0))))),
                };
                let asm_stmt = Stmt::InlineAsmExt {
                    template: asm_tmpl.into(),
                    outputs: vec![AsmOperand {
                        constraint: "=r".into(),
                        name: None,
                        expr: self.alloc_expr(Expr::Ident(out)),
                    }],
                    inputs: vec![],
                    clobbers: vec![],
                    labels: vec![],
                };
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![asm_stmt],
                    value: self.alloc_expr(Expr::Ident(out)),
                }))
            }
            "__builtin_prefetch" | "__builtin_assume" => {
                self.advance();
                let args = self.parse_call_args()?;
                let mut seq: Vec<Expr> = args;
                seq.push(Expr::Cast(TID_VOID, self.alloc_expr(Expr::Int(0))));
                Ok(Some(Expr::Comma(seq)))
            }
            "__builtin_convertvector" => {
                self.advance();
                self.expect_punct("(")?;
                let src = self.parse_assign()?;
                self.expect_punct(",")?;
                let dst_ty = self.parse_type_name()?;
                self.expect_punct(")")?;
                let (dst_elem, dst_len) = match self.resolve_ty(&dst_ty) {
                    Type::Vector(el, n) => ((*el).clone(), n),
                    _ => return Err("__builtin_convertvector requires a vector target type".into()),
                };
                let src_ty = self.resolve_ty(&self.expr_type(&src));
                let tmp = self.alloc_local("", src_ty);
                let mut entries = Vec::with_capacity(dst_len);
                let dst_elem_id = self.intern_ty(dst_elem);
                for i in 0..dst_len {
                    let elem_e = Expr::Index(self.alloc_expr(Expr::Ident(tmp)), {
                        self.alloc_expr(Expr::Int(i as i64))
                    });
                    entries.push(InitEntry {
                        designator: vec![],
                        value: Expr::Cast(dst_elem_id, self.alloc_expr(elem_e)),
                    });
                }
                let csym = self.alloc_local("", dst_ty);
                let value = self.alloc_expr(Expr::CompoundLit { sym: csym, entries });
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![VarDef {
                        sym: tmp,
                        init: Some(src),
                    }])],
                    value,
                }))
            }
            "__builtin_shufflevector" => {
                self.advance();
                let mut args = self.parse_call_args()?;
                if args.len() < 3 {
                    return Err("__builtin_shufflevector requires at least 3 arguments".into());
                }
                let v1 = args.remove(0);
                let v2 = args.remove(0);
                let v1_ty = self.resolve_ty(&self.expr_type(&v1));
                let v2_ty = self.resolve_ty(&self.expr_type(&v2));
                let (elem_ty, n1) = match &v1_ty {
                    Type::Vector(el, n) => ((**el).clone(), *n),
                    _ => return Err("__builtin_shufflevector requires vector operands".into()),
                };
                let t1 = self.alloc_local("", v1_ty);
                let t2 = self.alloc_local("", v2_ty);
                let elem_id = self.intern_ty(elem_ty.clone());
                let mut entries = Vec::with_capacity(args.len());
                for idx_e in &args {
                    let idx = self.const_eval_ice(idx_e).unwrap_or(0);
                    let val = if idx < 0 {
                        Expr::Cast(elem_id, self.alloc_expr(Expr::Int(0)))
                    } else if (idx as usize) < n1 {
                        Expr::Index(self.alloc_expr(Expr::Ident(t1)), {
                            self.alloc_expr(Expr::Int(idx))
                        })
                    } else {
                        Expr::Index(self.alloc_expr(Expr::Ident(t2)), {
                            self.alloc_expr(Expr::Int(idx - n1 as i64))
                        })
                    };
                    entries.push(InitEntry {
                        designator: vec![],
                        value: val,
                    });
                }
                let res_ty = Type::Vector(Rc::new(elem_ty), entries.len());
                let csym = self.alloc_local("", res_ty);
                let value = self.alloc_expr(Expr::CompoundLit { sym: csym, entries });
                Ok(Some(Expr::StmtExpr {
                    stmts: vec![Stmt::Decl(vec![
                        VarDef {
                            sym: t1,
                            init: Some(v1),
                        },
                        VarDef {
                            sym: t2,
                            init: Some(v2),
                        },
                    ])],
                    value,
                }))
            }
            _ => Ok(None),
        }
    }
}
