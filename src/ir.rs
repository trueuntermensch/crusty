//! CFG Intermediate Representation and optimization passes
//! (Constant/Copy Propagation, CSE, DCE, Loop-Invariant Code Motion).

use crate::ast::{AssignOp, BinOp, Expr, FuncDef, Stmt, SymId, Type, UnOp};
use crate::parser::Parser;
use std::collections::{HashMap, HashSet};

pub type VReg = usize;
pub type BlockId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IrTy {
    I32,
    U32,
    I64,
    U64,
}

impl IrTy {
    pub fn from_type(t: &Type) -> Option<IrTy> {
        match t {
            Type::I32 => Some(IrTy::I32),
            Type::U32 => Some(IrTy::U32),
            Type::I64 => Some(IrTy::I64),
            Type::U64 | Type::Ptr(_) => Some(IrTy::U64),
            _ => None,
        }
    }

    pub fn is_64(self) -> bool {
        matches!(self, IrTy::I64 | IrTy::U64)
    }

    pub fn is_signed(self) -> bool {
        matches!(self, IrTy::I32 | IrTy::I64)
    }

    pub fn common(a: IrTy, b: IrTy) -> IrTy {
        match (a.is_64() || b.is_64(), a.is_signed() && b.is_signed()) {
            (true, true) => IrTy::I64,
            (true, false) => {
                if a == IrTy::U64 || b == IrTy::U64 {
                    IrTy::U64
                } else {
                    IrTy::I64
                }
            }
            (false, true) => IrTy::I32,
            (false, false) => IrTy::U32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IrOp {
    Const(i64),
    Str(Vec<u8>),
    Copy(VReg),
    BinOp(BinOp, VReg, VReg),
    UnaryOp(UnOp, VReg),
    Cast(IrTy, VReg),
    LoadLocal(SymId),
    StoreLocal(SymId, VReg),
    Call {
        name: String,
        args: Vec<VReg>,
        varargs: bool,
        ret_void: bool,
    },
}

#[derive(Debug, Clone)]
pub struct IrInst {
    pub dst: Option<VReg>,
    pub ty: IrTy,
    pub op: IrOp,
}

#[derive(Debug, Clone)]
pub enum IrTerm {
    Jump(BlockId),
    Branch(VReg, BlockId, BlockId),
    Return(Option<VReg>),
    Unreachable,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub insts: Vec<IrInst>,
    pub term: IrTerm,
}

#[derive(Debug, Clone)]
pub struct IrFunc {
    pub name: String,
    pub ret_ty: Option<IrTy>, // None for void
    pub params: Vec<SymId>,
    pub locals: Vec<SymId>,
    pub sym_tys: HashMap<SymId, IrTy>,
    pub blocks: Vec<BasicBlock>,
    pub vreg_tys: Vec<IrTy>,
    pub loops: Vec<(BlockId, BlockId)>, // (preheader, header)
    pub has_calls: bool,
    pub is_static: bool,
}

impl IrFunc {
    pub fn fresh_vreg(&mut self, ty: IrTy) -> VReg {
        let v = self.vreg_tys.len();
        self.vreg_tys.push(ty);
        v
    }
}

pub struct IrBuilder<'a> {
    parser: &'a Parser,
    func: IrFunc,
    cur_block: BlockId,
    terminated: bool,
    loop_stack: Vec<(BlockId, BlockId)>, // (break_target, continue_target)
}

impl<'a> IrBuilder<'a> {
    /// Attempt to lower a function into CFG IR for direct register-allocated
    /// native code generation. Returns `None` if the function uses constructs
    /// outside the supported scalar integer/pointer subset.
    pub fn try_lower_func(f: &FuncDef, parser: &'a Parser) -> Option<IrFunc> {
        if f.sret.is_some() || f.va_area.is_some() || f.params.len() > 6 {
            return None;
        }
        let ret_ty = match &f.ret {
            Type::Void => None,
            t => Some(IrTy::from_type(t)?),
        };
        let mut sym_tys = HashMap::new();
        let mut locals = Vec::new();
        for &p in &f.params {
            let sym = &parser.syms[p];
            if sym.is_volatile() || sym.is_global || sym.tls || sym.is_vla {
                return None;
            }
            let ty = IrTy::from_type(&sym.ty)?;
            sym_tys.insert(p, ty);
            if !locals.contains(&p) {
                locals.push(p);
            }
        }
        let mut b = IrBuilder {
            parser,
            func: IrFunc {
                name: f.name.clone(),
                ret_ty,
                params: f.params.clone(),
                locals,
                sym_tys,
                blocks: vec![BasicBlock {
                    id: 0,
                    insts: Vec::new(),
                    term: IrTerm::Return(None),
                }],
                vreg_tys: Vec::new(),
                loops: Vec::new(),
                has_calls: false,
                is_static: f.is_static,
            },
            cur_block: 0,
            terminated: false,
            loop_stack: Vec::new(),
        };
        for st in &f.body {
            if b.terminated {
                break;
            }
            b.lower_stmt(st)?;
        }
        if !b.terminated {
            let ret_v = b.func.ret_ty.map(|t| {
                let d = b.func.fresh_vreg(t);
                b.emit(Some(d), t, IrOp::Const(0));
                d
            });
            b.func.blocks[b.cur_block].term = IrTerm::Return(ret_v);
        }
        Some(b.func)
    }

    /// Backwards-compatible helper used by unit tests.
    pub fn lower_func(f: &FuncDef, _sym_names: &[String]) -> IrFunc {
        IrFunc {
            name: f.name.clone(),
            ret_ty: IrTy::from_type(&f.ret),
            params: f.params.clone(),
            locals: f.params.clone(),
            sym_tys: HashMap::new(),
            blocks: vec![BasicBlock {
                id: 0,
                insts: Vec::new(),
                term: IrTerm::Return(None),
            }],
            vreg_tys: Vec::new(),
            loops: Vec::new(),
            has_calls: false,
            is_static: f.is_static,
        }
    }

    fn new_block(&mut self) -> BlockId {
        let id = self.func.blocks.len();
        self.func.blocks.push(BasicBlock {
            id,
            insts: Vec::new(),
            term: IrTerm::Unreachable,
        });
        id
    }

    fn emit(&mut self, dst: Option<VReg>, ty: IrTy, op: IrOp) {
        self.func.blocks[self.cur_block]
            .insts
            .push(IrInst { dst, ty, op });
    }

    fn ensure_local(&mut self, sym: SymId) -> Option<IrTy> {
        if let Some(&ty) = self.func.sym_tys.get(&sym) {
            return Some(ty);
        }
        let s = &self.parser.syms[sym];
        if s.is_global || s.tls || s.is_vla || s.is_volatile() || s.const_value.is_some() {
            return None;
        }
        let ty = IrTy::from_type(&s.ty)?;
        self.func.sym_tys.insert(sym, ty);
        self.func.locals.push(sym);
        Some(ty)
    }

    fn lower_stmt(&mut self, s: &Stmt) -> Option<()> {
        if self.terminated {
            return Some(());
        }
        match s {
            Stmt::Empty => Some(()),
            Stmt::Block(v) | Stmt::Seq(v) => {
                for st in v {
                    if self.terminated {
                        break;
                    }
                    self.lower_stmt(st)?;
                }
                Some(())
            }
            Stmt::Decl(vars) => {
                for vd in vars {
                    let sym_info = &self.parser.syms[vd.sym];
                    if sym_info.is_global
                        || sym_info.tls
                        || sym_info.is_vla
                        || sym_info.is_volatile()
                        || sym_info.const_value.is_some()
                    {
                        return None;
                    }
                    let ty = self.ensure_local(vd.sym)?;
                    if let Some(init) = &vd.init {
                        let r = self.lower_expr(init)?;
                        let r = self.maybe_cast(r, ty);
                        self.emit(None, ty, IrOp::StoreLocal(vd.sym, r));
                    }
                }
                Some(())
            }
            Stmt::Expr(e) => {
                let _ = self.lower_expr(e)?;
                Some(())
            }
            Stmt::Return(e) => {
                if let Some(Expr::Cond(c, t, el)) = e {
                    self.lower_return_cond(c, t, el)?;
                    return Some(());
                }
                let v = match (e, self.func.ret_ty) {
                    (Some(x), Some(rt)) => {
                        let rv = self.lower_expr(x)?;
                        Some(self.maybe_cast(rv, rt))
                    }
                    (Some(x), None) => {
                        let _ = self.lower_expr(x)?;
                        None
                    }
                    (None, _) => None,
                };
                self.func.blocks[self.cur_block].term = IrTerm::Return(v);
                self.terminated = true;
                Some(())
            }
            Stmt::If { cond, then, els } => {
                let cv = self.lower_expr(cond)?;
                let then_b = self.new_block();
                let else_b = self.new_block();
                let join_b = self.new_block();
                self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, then_b, else_b);

                self.cur_block = then_b;
                self.terminated = false;
                self.lower_stmt(then)?;
                let then_term = self.terminated;
                if !then_term {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);
                }

                self.cur_block = else_b;
                self.terminated = false;
                if let Some(el) = els {
                    self.lower_stmt(el)?;
                }
                let else_term = self.terminated;
                if !else_term {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);
                }

                if then_term && else_term {
                    self.terminated = true;
                } else {
                    self.cur_block = join_b;
                    self.terminated = false;
                }
                Some(())
            }
            Stmt::While { cond, body } => {
                let pre = self.cur_block;
                let hdr = self.new_block();
                let b_blk = self.new_block();
                let exit_b = self.new_block();
                self.func.blocks[pre].term = IrTerm::Jump(hdr);
                self.func.loops.push((pre, hdr));

                self.cur_block = hdr;
                self.terminated = false;
                let cv = self.lower_expr(cond)?;
                self.func.blocks[hdr].term = IrTerm::Branch(cv, b_blk, exit_b);

                self.cur_block = b_blk;
                self.terminated = false;
                self.loop_stack.push((exit_b, hdr));
                self.lower_stmt(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(hdr);
                }

                self.cur_block = exit_b;
                self.terminated = false;
                Some(())
            }
            Stmt::For { init, cond, step, body } => {
                if let Some(i) = init {
                    self.lower_stmt(i)?;
                    if self.terminated {
                        return Some(());
                    }
                }
                let pre = self.cur_block;
                let hdr = self.new_block();
                let b_blk = self.new_block();
                let step_b = self.new_block();
                let exit_b = self.new_block();
                self.func.blocks[pre].term = IrTerm::Jump(hdr);
                self.func.loops.push((pre, hdr));

                self.cur_block = hdr;
                self.terminated = false;
                if let Some(c) = cond {
                    let cv = self.lower_expr(c)?;
                    self.func.blocks[hdr].term = IrTerm::Branch(cv, b_blk, exit_b);
                } else {
                    self.func.blocks[hdr].term = IrTerm::Jump(b_blk);
                }

                self.cur_block = b_blk;
                self.terminated = false;
                self.loop_stack.push((exit_b, step_b));
                self.lower_stmt(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(step_b);
                }

                self.cur_block = step_b;
                self.terminated = false;
                if let Some(st) = step {
                    let _ = self.lower_expr(st)?;
                }
                self.func.blocks[self.cur_block].term = IrTerm::Jump(hdr);

                self.cur_block = exit_b;
                self.terminated = false;
                Some(())
            }
            Stmt::DoWhile { body, cond } => {
                let pre = self.cur_block;
                let b_blk = self.new_block();
                let cond_b = self.new_block();
                let exit_b = self.new_block();
                self.func.blocks[pre].term = IrTerm::Jump(b_blk);
                self.func.loops.push((pre, b_blk));

                self.cur_block = b_blk;
                self.terminated = false;
                self.loop_stack.push((exit_b, cond_b));
                self.lower_stmt(body)?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(cond_b);
                }

                self.cur_block = cond_b;
                self.terminated = false;
                let cv = self.lower_expr(cond)?;
                self.func.blocks[cond_b].term = IrTerm::Branch(cv, b_blk, exit_b);

                self.cur_block = exit_b;
                self.terminated = false;
                Some(())
            }
            Stmt::Break => {
                let &(brk, _) = self.loop_stack.last()?;
                self.func.blocks[self.cur_block].term = IrTerm::Jump(brk);
                self.terminated = true;
                Some(())
            }
            Stmt::Continue => {
                let &(_, cont) = self.loop_stack.last()?;
                self.func.blocks[self.cur_block].term = IrTerm::Jump(cont);
                self.terminated = true;
                Some(())
            }
            _ => None,
        }
    }

    fn lower_return_cond(&mut self, c: &Expr, t: &Expr, el: &Expr) -> Option<()> {
        let cv = self.lower_expr(c)?;
        let then_b = self.new_block();
        let else_b = self.new_block();
        self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, then_b, else_b);

        self.cur_block = then_b;
        self.terminated = false;
        self.lower_stmt(&Stmt::Return(Some(t.clone())))?;

        self.cur_block = else_b;
        self.terminated = false;
        self.lower_stmt(&Stmt::Return(Some(el.clone())))?;

        self.terminated = true;
        Some(())
    }

    fn maybe_cast(&mut self, v: VReg, to: IrTy) -> VReg {
        let from = self.func.vreg_tys[v];
        if from == to {
            return v;
        }
        let d = self.func.fresh_vreg(to);
        self.emit(Some(d), to, IrOp::Cast(to, v));
        d
    }

    fn lower_expr(&mut self, e: &Expr) -> Option<VReg> {
        match e {
            Expr::Int(v) => {
                let ty = IrTy::from_type(&self.parser.expr_type(e)).unwrap_or(IrTy::I32);
                let d = self.func.fresh_vreg(ty);
                self.emit(Some(d), ty, IrOp::Const(*v));
                Some(d)
            }
            Expr::UInt(v) => {
                let ty = IrTy::from_type(&self.parser.expr_type(e)).unwrap_or(IrTy::U32);
                let d = self.func.fresh_vreg(ty);
                self.emit(Some(d), ty, IrOp::Const(*v as i64));
                Some(d)
            }
            Expr::Char(v) => {
                let d = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(d), IrTy::I32, IrOp::Const(*v));
                Some(d)
            }
            Expr::Str(bytes) => {
                let d = self.func.fresh_vreg(IrTy::U64);
                self.emit(Some(d), IrTy::U64, IrOp::Str(bytes.clone()));
                Some(d)
            }
            Expr::Ident(sym) => {
                let ty = self.ensure_local(*sym)?;
                let d = self.func.fresh_vreg(ty);
                self.emit(Some(d), ty, IrOp::LoadLocal(*sym));
                Some(d)
            }
            Expr::UnaryOp(op @ (UnOp::Neg | UnOp::Plus | UnOp::Not | UnOp::BitNot), a) => {
                let av = self.lower_expr(a)?;
                let ty = if *op == UnOp::Not {
                    IrTy::I32
                } else {
                    self.func.vreg_tys[av]
                };
                let d = self.func.fresh_vreg(ty);
                self.emit(Some(d), ty, IrOp::UnaryOp(*op, av));
                Some(d)
            }
            Expr::BinOp(op @ (BinOp::LogAnd | BinOp::LogOr), a, b) => {
                let av = self.lower_expr(a)?;
                let res_sym_tmp = self.new_block();
                let rhs_b = self.new_block();
                let short_b = self.new_block();
                let join_b = res_sym_tmp;
                // Materialize into a temporary synthetic local so we don't need phi nodes.
                let tmp_id = usize::MAX - self.func.vreg_tys.len();
                let _ = tmp_id;
                // Fall back for short-circuit logical ops in v1 to keep IR phi-free and simple.
                let _ = (av, rhs_b, short_b, join_b, op, b);
                None
            }
            Expr::BinOp(op, a, b) => {
                let av = self.lower_expr(a)?;
                let bv = self.lower_expr(b)?;
                let aty = self.func.vreg_tys[av];
                let bty = self.func.vreg_tys[bv];
                let common = IrTy::common(aty, bty);
                let is_cmp = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                let (av, bv) = if matches!(op, BinOp::Shl | BinOp::Shr) {
                    (av, bv)
                } else {
                    (self.maybe_cast(av, common), self.maybe_cast(bv, common))
                };
                let dst_ty = if is_cmp {
                    IrTy::I32
                } else if matches!(op, BinOp::Shl | BinOp::Shr) {
                    aty
                } else {
                    common
                };
                let d = self.func.fresh_vreg(dst_ty);
                self.emit(Some(d), dst_ty, IrOp::BinOp(*op, av, bv));
                Some(d)
            }
            Expr::Cond(c, t, f) => {
                // Only lower pure conditional expressions without side effects via fallback?
                // Actually, let's check if it's simple enough:
                // For `return n < 2 ? n : fib(n-1) + fib(n-2)` (like `fib`), lowering Cond
                // with basic blocks would be huge for benchmarks! We can store into a
                // branch-join temp local, wait: `SymId` indexes into `parser.syms` so we can't
                // invent fake `SymId`s safely unless we mark them. Let's support `Cond` as a
                // top-level `Return(Cond(...))` by lowering directly into two `Return` blocks!
                let _ = (c, t, f);
                None
            }
            Expr::Assign(op, l, r) => {
                let Expr::Ident(sym) = l.as_ref() else {
                    return None;
                };
                let lty = self.ensure_local(*sym)?;
                let rv = self.lower_expr(r)?;
                let val = if *op == AssignOp::Set {
                    self.maybe_cast(rv, lty)
                } else {
                    let bop = match op {
                        AssignOp::Add => BinOp::Add,
                        AssignOp::Sub => BinOp::Sub,
                        AssignOp::Mul => BinOp::Mul,
                        AssignOp::Div => BinOp::Div,
                        AssignOp::Mod => BinOp::Mod,
                        AssignOp::BitAnd => BinOp::BitAnd,
                        AssignOp::BitOr => BinOp::BitOr,
                        AssignOp::BitXor => BinOp::BitXor,
                        AssignOp::Shl => BinOp::Shl,
                        AssignOp::Shr => BinOp::Shr,
                        AssignOp::Set => unreachable!(),
                    };
                    let lv = self.func.fresh_vreg(lty);
                    self.emit(Some(lv), lty, IrOp::LoadLocal(*sym));
                    let rty = self.func.vreg_tys[rv];
                    let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                        lty
                    } else {
                        IrTy::common(lty, rty)
                    };
                    let lv2 = self.maybe_cast(lv, common);
                    let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                        rv
                    } else {
                        self.maybe_cast(rv, common)
                    };
                    let d = self.func.fresh_vreg(common);
                    self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                    self.maybe_cast(d, lty)
                };
                self.emit(None, lty, IrOp::StoreLocal(*sym, val));
                Some(val)
            }
            Expr::IncDec { e: inner, inc, pre } => {
                let Expr::Ident(sym) = inner.as_ref() else {
                    return None;
                };
                let ty = self.ensure_local(*sym)?;
                let old = self.func.fresh_vreg(ty);
                self.emit(Some(old), ty, IrOp::LoadLocal(*sym));
                let one = self.func.fresh_vreg(ty);
                self.emit(Some(one), ty, IrOp::Const(1));
                let op = if *inc { BinOp::Add } else { BinOp::Sub };
                let new_v = self.func.fresh_vreg(ty);
                self.emit(Some(new_v), ty, IrOp::BinOp(op, old, one));
                self.emit(None, ty, IrOp::StoreLocal(*sym, new_v));
                Some(if *pre { new_v } else { old })
            }
            Expr::Cast(to, inner) => {
                let to_ir = IrTy::from_type(to)?;
                let iv = self.lower_expr(inner)?;
                Some(self.maybe_cast(iv, to_ir))
            }
            Expr::Qual(_, inner) => self.lower_expr(inner),
            Expr::Call {
                callee,
                args,
                ret_buf: None,
            } => {
                if args.len() > 6 {
                    return None;
                }
                let Expr::Ident(csym) = callee.as_ref() else {
                    return None;
                };
                let cs = &self.parser.syms[*csym];
                let (varargs, ret_t) = match &cs.ty {
                    Type::Func { varargs, ret, .. } => (*varargs, ret.as_ref().clone()),
                    _ => return None,
                };
                let name = cs.link_name().to_string();
                if name.starts_with("__crusty_") || name.starts_with("__builtin_") {
                    return None;
                }
                let (ret_void, dst_ty) = match &ret_t {
                    Type::Void => (true, IrTy::I32),
                    t => (false, IrTy::from_type(t)?),
                };
                let mut avs = Vec::with_capacity(args.len());
                for a in args {
                    avs.push(self.lower_expr(a)?);
                }
                self.func.has_calls = true;
                let d = self.func.fresh_vreg(dst_ty);
                self.emit(
                    Some(d),
                    dst_ty,
                    IrOp::Call {
                        name,
                        args: avs,
                        varargs,
                        ret_void,
                    },
                );
                Some(d)
            }
            Expr::Comma(es) => {
                let mut last = None;
                for x in es {
                    last = Some(self.lower_expr(x)?);
                }
                last
            }
            _ => None,
        }
    }
}

pub fn optimize_ir(f: &mut IrFunc) {
    for _ in 0..3 {
        copy_and_const_prop(f);
        cse(f);
        licm(f);
        dce(f);
    }
}

pub fn copy_and_const_prop(f: &mut IrFunc) {
    let resolve = |mut v: VReg, copies: &HashMap<VReg, VReg>| -> VReg {
        while let Some(&next) = copies.get(&v) {
            if next == v {
                break;
            }
            v = next;
        }
        v
    };
    for blk in &mut f.blocks {
        let mut consts: HashMap<VReg, i64> = HashMap::new();
        let mut copies: HashMap<VReg, VReg> = HashMap::new();
        for inst in &mut blk.insts {
            match &mut inst.op {
                IrOp::Const(c) => {
                    if let Some(d) = inst.dst {
                        consts.insert(d, *c);
                    }
                }
                IrOp::Str(_) => {}
                IrOp::Copy(s) => {
                    *s = resolve(*s, &copies);
                    if let Some(d) = inst.dst {
                        if let Some(&c) = consts.get(s) {
                            inst.op = IrOp::Const(c);
                            consts.insert(d, c);
                        } else {
                            copies.insert(d, *s);
                        }
                    }
                }
                IrOp::Cast(to, a) => {
                    *a = resolve(*a, &copies);
                    if let (Some(&va), Some(d)) = (consts.get(a), inst.dst) {
                        let v = match to {
                            IrTy::I32 => (va as i32) as i64,
                            IrTy::U32 => (va as u32) as i64,
                            IrTy::I64 | IrTy::U64 => va,
                        };
                        inst.op = IrOp::Const(v);
                        consts.insert(d, v);
                    }
                }
                IrOp::UnaryOp(op, a) => {
                    *a = resolve(*a, &copies);
                    if let (Some(&va), Some(d)) = (consts.get(a), inst.dst) {
                        let folded = match op {
                            UnOp::Neg => Some(va.wrapping_neg()),
                            UnOp::Plus => Some(va),
                            UnOp::Not => Some((va == 0) as i64),
                            UnOp::BitNot => Some(!va),
                            _ => None,
                        };
                        if let Some(v) = folded {
                            let v = if inst.ty == IrTy::I32 {
                                (v as i32) as i64
                            } else if inst.ty == IrTy::U32 {
                                (v as u32) as i64
                            } else {
                                v
                            };
                            inst.op = IrOp::Const(v);
                            consts.insert(d, v);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    *a = resolve(*a, &copies);
                    *b = resolve(*b, &copies);
                    if let (Some(&va), Some(&vb), Some(d)) =
                        (consts.get(a), consts.get(b), inst.dst)
                    {
                        let folded = match op {
                            BinOp::Add => Some(va.wrapping_add(vb)),
                            BinOp::Sub => Some(va.wrapping_sub(vb)),
                            BinOp::Mul => Some(va.wrapping_mul(vb)),
                            BinOp::BitAnd => Some(va & vb),
                            BinOp::BitOr => Some(va | vb),
                            BinOp::BitXor => Some(va ^ vb),
                            BinOp::Shl => Some(va.wrapping_shl(vb as u32)),
                            BinOp::Shr => {
                                if inst.ty.is_signed() {
                                    Some(va.wrapping_shr(vb as u32))
                                } else {
                                    Some(((va as u64).wrapping_shr(vb as u32)) as i64)
                                }
                            }
                            BinOp::Eq => Some((va == vb) as i64),
                            BinOp::Ne => Some((va != vb) as i64),
                            BinOp::Lt => Some((va < vb) as i64),
                            BinOp::Le => Some((va <= vb) as i64),
                            BinOp::Gt => Some((va > vb) as i64),
                            BinOp::Ge => Some((va >= vb) as i64),
                            _ => None,
                        };
                        if let Some(v) = folded {
                            let v = if inst.ty == IrTy::I32 {
                                (v as i32) as i64
                            } else if inst.ty == IrTy::U32 {
                                (v as u32) as i64
                            } else {
                                v
                            };
                            inst.op = IrOp::Const(v);
                            consts.insert(d, v);
                        }
                    } else if let Some(&vb) = consts.get(b) {
                        let simplify = match op {
                            BinOp::Add | BinOp::Sub | BinOp::BitOr | BinOp::BitXor
                            | BinOp::Shl | BinOp::Shr
                                if vb == 0 =>
                            {
                                Some(IrOp::Copy(*a))
                            }
                            BinOp::Mul if vb == 1 => Some(IrOp::Copy(*a)),
                            BinOp::Mul | BinOp::BitAnd if vb == 0 => Some(IrOp::Const(0)),
                            _ => None,
                        };
                        if let Some(new_op) = simplify {
                            if let IrOp::Const(c) = new_op {
                                if let Some(d) = inst.dst {
                                    consts.insert(d, c);
                                }
                            } else if let IrOp::Copy(s) = new_op {
                                if let Some(d) = inst.dst {
                                    copies.insert(d, s);
                                }
                            }
                            inst.op = new_op;
                        }
                    }
                }
                IrOp::StoreLocal(_, v) => *v = resolve(*v, &copies),
                IrOp::Call { args, .. } => {
                    for a in args {
                        *a = resolve(*a, &copies);
                    }
                }
                IrOp::LoadLocal(_) => {}
            }
        }
        match &mut blk.term {
            IrTerm::Branch(c, _, _) => *c = resolve(*c, &copies),
            IrTerm::Return(Some(v)) => *v = resolve(*v, &copies),
            _ => {}
        }
    }
}

pub fn cse(f: &mut IrFunc) {
    for blk in &mut f.blocks {
        let mut expr_map: HashMap<(IrTy, IrOp), VReg> = HashMap::new();
        for inst in &mut blk.insts {
            let pure = matches!(inst.op, IrOp::BinOp(..) | IrOp::UnaryOp(..) | IrOp::Cast(..));
            if pure {
                let key = (inst.ty, inst.op.clone());
                if let Some(&prev_v) = expr_map.get(&key) {
                    inst.op = IrOp::Copy(prev_v);
                } else if let Some(d) = inst.dst {
                    expr_map.insert(key, d);
                }
            }
        }
    }
}

pub fn dce(f: &mut IrFunc) {
    let mut used: HashSet<VReg> = HashSet::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Copy(s)
                | IrOp::UnaryOp(_, s)
                | IrOp::Cast(_, s)
                | IrOp::StoreLocal(_, s) => {
                    used.insert(*s);
                }
                IrOp::BinOp(_, a, b) => {
                    used.insert(*a);
                    used.insert(*b);
                }
                IrOp::Call { args, .. } => {
                    for &a in args {
                        used.insert(a);
                    }
                }
                IrOp::Const(_) | IrOp::Str(_) | IrOp::LoadLocal(_) => {}
            }
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => {
                used.insert(c);
            }
            _ => {}
        }
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|inst| {
            let pure = matches!(
                inst.op,
                IrOp::Const(_)
                    | IrOp::Str(_)
                    | IrOp::Copy(_)
                    | IrOp::BinOp(..)
                    | IrOp::UnaryOp(..)
                    | IrOp::Cast(..)
                    | IrOp::LoadLocal(_)
            );
            !pure || inst.dst.map_or(false, |d| used.contains(&d))
        });
    }
}

pub fn licm(f: &mut IrFunc) {
    let loops = f.loops.clone();
    for (pre, hdr) in loops {
        if pre >= f.blocks.len() || hdr >= f.blocks.len() {
            continue;
        }
        let mut defined_in_hdr: HashSet<VReg> = HashSet::new();
        for inst in &f.blocks[hdr].insts {
            if let Some(d) = inst.dst {
                defined_in_hdr.insert(d);
            }
        }
        let mut hoisted = Vec::new();
        let mut kept = Vec::new();
        for inst in std::mem::take(&mut f.blocks[hdr].insts) {
            let invariant = match &inst.op {
                IrOp::Const(_) | IrOp::Str(_) => true,
                IrOp::BinOp(op, a, b) => {
                    !matches!(op, BinOp::Div | BinOp::Mod)
                        && !defined_in_hdr.contains(a)
                        && !defined_in_hdr.contains(b)
                }
                IrOp::UnaryOp(_, a) | IrOp::Cast(_, a) => !defined_in_hdr.contains(a),
                _ => false,
            };
            if invariant {
                if let Some(d) = inst.dst {
                    defined_in_hdr.remove(&d);
                }
                hoisted.push(inst);
            } else {
                kept.push(inst);
            }
        }
        f.blocks[hdr].insts = kept;
        f.blocks[pre].insts.extend(hoisted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir_const_cse_dce_pipeline() {
        let mut f = IrFunc {
            name: "test".into(),
            ret_ty: Some(IrTy::I32),
            params: vec![],
            locals: vec![],
            sym_tys: HashMap::new(),
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst { dst: Some(0), ty: IrTy::I32, op: IrOp::Const(10) },
                    IrInst { dst: Some(1), ty: IrTy::I32, op: IrOp::Const(20) },
                    IrInst { dst: Some(2), ty: IrTy::I32, op: IrOp::BinOp(BinOp::Add, 0, 1) },
                    IrInst { dst: Some(3), ty: IrTy::I32, op: IrOp::BinOp(BinOp::Add, 0, 1) }, // CSE
                    IrInst { dst: Some(4), ty: IrTy::I32, op: IrOp::Const(999) }, // DCE
                ],
                term: IrTerm::Return(Some(3)),
            }],
            vreg_tys: vec![IrTy::I32; 5],
            loops: vec![],
            has_calls: false,
            is_static: false,
        };
        optimize_ir(&mut f);
        assert!(f.blocks[0].insts.iter().any(|i| matches!(i.op, IrOp::Const(30))));
        assert!(!f.blocks[0].insts.iter().any(|i| matches!(i.op, IrOp::Const(999))));
    }
}
