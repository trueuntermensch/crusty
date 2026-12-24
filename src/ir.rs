//! CFG Intermediate Representation and optimization passes
//! (Constant/Copy Propagation, CSE, DCE, Loop-Invariant Code Motion).

use crate::ast::{AssignOp, BinOp, Expr, FuncDef, Stmt, SymId, Type, UnOp};
use crate::parser::Parser;
use std::collections::{HashMap, HashSet};

pub type VReg = usize;
pub type BlockId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IrTy {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
}

impl IrTy {
    pub fn from_type(t: &Type) -> Option<IrTy> {
        match t {
            Type::I8 => Some(IrTy::I8),
            Type::U8 | Type::Bool => Some(IrTy::U8),
            Type::I16 => Some(IrTy::I16),
            Type::U16 => Some(IrTy::U16),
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
        matches!(self, IrTy::I8 | IrTy::I16 | IrTy::I32 | IrTy::I64)
    }

    pub fn promote(self) -> IrTy {
        match self {
            IrTy::I8 | IrTy::U8 | IrTy::I16 | IrTy::U16 => IrTy::I32,
            other => other,
        }
    }

    pub fn common(a: IrTy, b: IrTy) -> IrTy {
        let a = a.promote();
        let b = b.promote();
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
    LoadPtr(IrTy, VReg),
    StorePtr(IrTy, VReg, VReg),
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
    next_synth: usize,
    reject_reason: Option<&'static str>,
}

impl<'a> IrBuilder<'a> {
    /// Attempt to lower a function into CFG IR for direct register-allocated
    /// native code generation. Returns `None` if the function uses constructs
    /// outside the supported scalar integer/pointer subset.
    pub fn try_lower_func(f: &FuncDef, parser: &'a Parser) -> Option<IrFunc> {
        Self::try_lower_func_with_reason(f, parser).ok()
    }

    /// Same as `try_lower_func`, returning a short reason string on fallback
    /// for `CRUSTY_IR_STATS=1` diagnostics.
    pub fn try_lower_func_with_reason(f: &FuncDef, parser: &'a Parser) -> Result<IrFunc, &'static str> {
        if f.sret.is_some() {
            return Err("sret");
        }
        if f.va_area.is_some() {
            return Err("varargs");
        }
        if f.params.len() > 6 {
            return Err("params>6");
        }
        let ret_ty = match &f.ret {
            Type::Void => None,
            t => Some(IrTy::from_type(t).ok_or("ret_ty")?),
        };
        let mut sym_tys = HashMap::new();
        let mut locals = Vec::new();
        for &p in &f.params {
            let sym = &parser.syms[p];
            if sym.is_volatile() || sym.is_global || sym.tls || sym.is_vla {
                return Err("param_attr");
            }
            let ty = IrTy::from_type(&sym.ty).ok_or("param_ty")?;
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
            next_synth: 0,
            reject_reason: None,
        };
        for st in &f.body {
            if b.terminated {
                break;
            }
            if b.lower_stmt(st).is_none() {
                return Err(b.reject_reason.unwrap_or("stmt"));
            }
        }
        if !b.terminated {
            let ret_v = b.func.ret_ty.map(|t| {
                let d = b.func.fresh_vreg(t);
                b.emit(Some(d), t, IrOp::Const(0));
                d
            });
            b.func.blocks[b.cur_block].term = IrTerm::Return(ret_v);
        }
        Ok(b.func)
    }

    fn reject(&mut self, reason: &'static str) -> Option<()> {
        if self.reject_reason.is_none() {
            self.reject_reason = Some(reason);
        }
        None
    }

    fn reject_v(&mut self, reason: &'static str) -> Option<VReg> {
        if self.reject_reason.is_none() {
            self.reject_reason = Some(reason);
        }
        None
    }

    fn fresh_synth_local(&mut self, ty: IrTy) -> SymId {
        let id = usize::MAX - self.next_synth;
        self.next_synth += 1;
        self.func.sym_tys.insert(id, ty);
        self.func.locals.push(id);
        id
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
            Stmt::Empty | Stmt::Loc { .. } => Some(()),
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
            Stmt::Switch { tag, cases } => {
                let tv = self.lower_expr(tag)?;
                let tty = self.func.vreg_tys[tv].promote();
                let tv = self.maybe_cast(tv, tty);
                let tag_sym = self.fresh_synth_local(tty);
                self.emit(None, tty, IrOp::StoreLocal(tag_sym, tv));
                let exit_b = self.new_block();
                let mut case_blocks = Vec::with_capacity(cases.len());
                let mut default_b = None;
                for c in cases {
                    let cb = self.new_block();
                    if c.is_default {
                        default_b = Some(cb);
                    }
                    case_blocks.push(cb);
                }
                let fallback_b = default_b.unwrap_or(exit_b);

                // Emit linear comparison chain: tag == case_expr -> case_block.
                for (i, c) in cases.iter().enumerate() {
                    if c.is_default {
                        continue;
                    }
                    let target_b = case_blocks[i];
                    for ce in &c.exprs {
                        let cv = self.lower_expr(ce)?;
                        let cv = self.maybe_cast(cv, tty);
                        let lv = self.func.fresh_vreg(tty);
                        self.emit(Some(lv), tty, IrOp::LoadLocal(tag_sym));
                        let cmp = self.func.fresh_vreg(IrTy::I32);
                        self.emit(Some(cmp), IrTy::I32, IrOp::BinOp(BinOp::Eq, lv, cv));
                        let next_b = self.new_block();
                        self.func.blocks[self.cur_block].term = IrTerm::Branch(cmp, target_b, next_b);
                        self.cur_block = next_b;
                        self.terminated = false;
                    }
                }
                self.func.blocks[self.cur_block].term = IrTerm::Jump(fallback_b);

                // Lower case bodies in order with C fallthrough semantics.
                let encl_cont = self.loop_stack.last().map(|&(_, cont)| cont).unwrap_or(exit_b);
                self.loop_stack.push((exit_b, encl_cont));
                for (i, c) in cases.iter().enumerate() {
                    self.cur_block = case_blocks[i];
                    self.terminated = false;
                    if self.lower_stmt(&c.body).is_none() {
                        self.loop_stack.pop();
                        return None;
                    }
                    if !self.terminated {
                        let next = case_blocks.get(i + 1).copied().unwrap_or(exit_b);
                        self.func.blocks[self.cur_block].term = IrTerm::Jump(next);
                    }
                }
                self.loop_stack.pop();

                self.cur_block = exit_b;
                self.terminated = false;
                Some(())
            }
            _ => self.reject(match s {
                Stmt::Goto { .. } => "goto",
                Stmt::Label { .. } => "label",
                Stmt::InlineAsmExt { .. } => "asm",
                _ => "stmt_other",
            }),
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
            Expr::UnaryOp(UnOp::Deref, ptr) => {
                let pty = self.parser.expr_type(ptr);
                let elem = match &pty {
                    Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                    _ => return self.reject_v("deref"),
                };
                let ir_elem = IrTy::from_type(elem).ok_or_else(|| self.reject_v("deref_ty")).ok()?;
                let pv = self.lower_expr(ptr)?;
                let d = self.func.fresh_vreg(ir_elem);
                self.emit(Some(d), ir_elem, IrOp::LoadPtr(ir_elem, pv));
                Some(d)
            }
            Expr::Index(base, idx) => {
                let bty = self.parser.expr_type(base);
                let elem = match &bty {
                    Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                    _ => return self.reject_v("index"),
                };
                let ir_elem = IrTy::from_type(elem).ok_or_else(|| self.reject_v("index_ty")).ok()?;
                let esz = crate::ast::type_size_for(crate::backend::Target::X86_64, elem) as i64;
                let bv = self.lower_expr(base)?;
                let iv = self.lower_expr(idx)?;
                let iv64 = self.maybe_cast(iv, IrTy::I64);
                let off = if esz == 1 {
                    iv64
                } else {
                    let sc = self.func.fresh_vreg(IrTy::I64);
                    self.emit(Some(sc), IrTy::I64, IrOp::Const(esz));
                    let m = self.func.fresh_vreg(IrTy::I64);
                    self.emit(Some(m), IrTy::I64, IrOp::BinOp(BinOp::Mul, iv64, sc));
                    m
                };
                let addr = self.func.fresh_vreg(IrTy::U64);
                let bv64 = self.maybe_cast(bv, IrTy::U64);
                let off64 = self.maybe_cast(off, IrTy::U64);
                self.emit(Some(addr), IrTy::U64, IrOp::BinOp(BinOp::Add, bv64, off64));
                let d = self.func.fresh_vreg(ir_elem);
                self.emit(Some(d), ir_elem, IrOp::LoadPtr(ir_elem, addr));
                Some(d)
            }
            Expr::PtrField(base, fname) => {
                let bty = self.parser.expr_type(base);
                let sty = match &bty {
                    Type::Ptr(s) => s.as_ref(),
                    _ => return self.reject_v("field"),
                };
                let (off, lay) = self.parser.find_field(sty, fname).ok_or_else(|| self.reject_v("field")).ok()?;
                if lay.bit.is_some() {
                    return self.reject_v("bitfield");
                }
                let ir_ft = IrTy::from_type(&lay.ty).ok_or_else(|| self.reject_v("field_ty")).ok()?;
                let bv = self.lower_expr(base)?;
                let bv64 = self.maybe_cast(bv, IrTy::U64);
                let addr = if off == 0 {
                    bv64
                } else {
                    let oc = self.func.fresh_vreg(IrTy::U64);
                    self.emit(Some(oc), IrTy::U64, IrOp::Const(off as i64));
                    let a = self.func.fresh_vreg(IrTy::U64);
                    self.emit(Some(a), IrTy::U64, IrOp::BinOp(BinOp::Add, bv64, oc));
                    a
                };
                let d = self.func.fresh_vreg(ir_ft);
                self.emit(Some(d), ir_ft, IrOp::LoadPtr(ir_ft, addr));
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
                let tmp = self.fresh_synth_local(IrTy::I32);
                let rhs_b = self.new_block();
                let short_b = self.new_block();
                let join_b = self.new_block();
                if *op == BinOp::LogAnd {
                    self.func.blocks[self.cur_block].term = IrTerm::Branch(av, rhs_b, short_b);
                } else {
                    self.func.blocks[self.cur_block].term = IrTerm::Branch(av, short_b, rhs_b);
                }

                self.cur_block = short_b;
                self.terminated = false;
                let sc = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(sc), IrTy::I32, IrOp::Const(if *op == BinOp::LogAnd { 0 } else { 1 }));
                self.emit(None, IrTy::I32, IrOp::StoreLocal(tmp, sc));
                self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);

                self.cur_block = rhs_b;
                self.terminated = false;
                let bv = self.lower_expr(b)?;
                let bty = self.func.vreg_tys[bv];
                let zero = self.func.fresh_vreg(bty);
                self.emit(Some(zero), bty, IrOp::Const(0));
                let bn = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(bn), IrTy::I32, IrOp::BinOp(BinOp::Ne, bv, zero));
                self.emit(None, IrTy::I32, IrOp::StoreLocal(tmp, bn));
                self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);

                self.cur_block = join_b;
                self.terminated = false;
                let d = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(d), IrTy::I32, IrOp::LoadLocal(tmp));
                Some(d)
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
                let cv = self.lower_expr(c)?;
                let then_ty = IrTy::from_type(&self.parser.expr_type(t))?;
                let else_ty = IrTy::from_type(&self.parser.expr_type(f))?;
                let res_ty = IrTy::common(then_ty, else_ty);
                let tmp = self.fresh_synth_local(res_ty);
                let then_b = self.new_block();
                let else_b = self.new_block();
                let join_b = self.new_block();
                self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, then_b, else_b);

                self.cur_block = then_b;
                self.terminated = false;
                let tv = self.lower_expr(t)?;
                let tv = self.maybe_cast(tv, res_ty);
                self.emit(None, res_ty, IrOp::StoreLocal(tmp, tv));
                self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);

                self.cur_block = else_b;
                self.terminated = false;
                let fv = self.lower_expr(f)?;
                let fv = self.maybe_cast(fv, res_ty);
                self.emit(None, res_ty, IrOp::StoreLocal(tmp, fv));
                self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);

                self.cur_block = join_b;
                self.terminated = false;
                let d = self.func.fresh_vreg(res_ty);
                self.emit(Some(d), res_ty, IrOp::LoadLocal(tmp));
                Some(d)
            }
            Expr::Assign(op, l, r) => {
                if *op == AssignOp::Set {
                    if let Expr::UnaryOp(UnOp::Deref, ptr) = l.as_ref() {
                        let pty = self.parser.expr_type(ptr);
                        let elem = match &pty {
                            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                            _ => return self.reject_v("deref_store"),
                        };
                        let ir_elem = IrTy::from_type(elem).ok_or_else(|| self.reject_v("deref_store_ty")).ok()?;
                        let pv = self.lower_expr(ptr)?;
                        let rv = self.lower_expr(r)?;
                        let val = self.maybe_cast(rv, ir_elem);
                        self.emit(None, ir_elem, IrOp::StorePtr(ir_elem, pv, val));
                        return Some(val);
                    }
                    if let Expr::Index(base, idx) = l.as_ref() {
                        let bty = self.parser.expr_type(base);
                        let elem = match &bty {
                            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                            _ => return self.reject_v("index_store"),
                        };
                        let ir_elem = IrTy::from_type(elem).ok_or_else(|| self.reject_v("index_store_ty")).ok()?;
                        let esz = crate::ast::type_size_for(crate::backend::Target::X86_64, elem) as i64;
                        let bv = self.lower_expr(base)?;
                        let iv = self.lower_expr(idx)?;
                        let iv64 = self.maybe_cast(iv, IrTy::I64);
                        let off = if esz == 1 {
                            iv64
                        } else {
                            let sc = self.func.fresh_vreg(IrTy::I64);
                            self.emit(Some(sc), IrTy::I64, IrOp::Const(esz));
                            let m = self.func.fresh_vreg(IrTy::I64);
                            self.emit(Some(m), IrTy::I64, IrOp::BinOp(BinOp::Mul, iv64, sc));
                            m
                        };
                        let addr = self.func.fresh_vreg(IrTy::U64);
                        let bv64 = self.maybe_cast(bv, IrTy::U64);
                        let off64 = self.maybe_cast(off, IrTy::U64);
                        self.emit(Some(addr), IrTy::U64, IrOp::BinOp(BinOp::Add, bv64, off64));
                        let rv = self.lower_expr(r)?;
                        let val = self.maybe_cast(rv, ir_elem);
                        self.emit(None, ir_elem, IrOp::StorePtr(ir_elem, addr, val));
                        return Some(val);
                    }
                    if let Expr::PtrField(base, fname) = l.as_ref() {
                        let bty = self.parser.expr_type(base);
                        let sty = match &bty {
                            Type::Ptr(s) => s.as_ref(),
                            _ => return self.reject_v("field_store"),
                        };
                        let (off, lay) = self.parser.find_field(sty, fname).ok_or_else(|| self.reject_v("field_store")).ok()?;
                        if lay.bit.is_some() {
                            return self.reject_v("bitfield");
                        }
                        let ir_ft = IrTy::from_type(&lay.ty).ok_or_else(|| self.reject_v("field_store_ty")).ok()?;
                        let bv = self.lower_expr(base)?;
                        let bv64 = self.maybe_cast(bv, IrTy::U64);
                        let addr = if off == 0 {
                            bv64
                        } else {
                            let oc = self.func.fresh_vreg(IrTy::U64);
                            self.emit(Some(oc), IrTy::U64, IrOp::Const(off as i64));
                            let a = self.func.fresh_vreg(IrTy::U64);
                            self.emit(Some(a), IrTy::U64, IrOp::BinOp(BinOp::Add, bv64, oc));
                            a
                        };
                        let rv = self.lower_expr(r)?;
                        let val = self.maybe_cast(rv, ir_ft);
                        self.emit(None, ir_ft, IrOp::StorePtr(ir_ft, addr, val));
                        return Some(val);
                    }
                }
                let Expr::Ident(sym) = l.as_ref() else {
                    return self.reject_v("assign_lhs");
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
                    let sym_ty = self.parser.resolve_ty(&self.parser.syms[*sym].ty);
                    if let (BinOp::Add | BinOp::Sub, Type::Ptr(elem)) = (bop, &sym_ty) {
                        let elem_resolved = self.parser.resolve_ty(elem);
                        let step = crate::ast::type_size(&elem_resolved).max(1) as i64;
                        let mut scaled = self.maybe_cast(rv, IrTy::I64);
                        if step != 1 {
                            let sv = self.func.fresh_vreg(IrTy::I64);
                            self.emit(Some(sv), IrTy::I64, IrOp::Const(step));
                            let mulv = self.func.fresh_vreg(IrTy::U64);
                            self.emit(Some(mulv), IrTy::U64, IrOp::BinOp(BinOp::Mul, scaled, sv));
                            scaled = mulv;
                        } else {
                            scaled = self.maybe_cast(scaled, IrTy::U64);
                        }
                        let d = self.func.fresh_vreg(IrTy::U64);
                        self.emit(Some(d), IrTy::U64, IrOp::BinOp(bop, lv, scaled));
                        d
                    } else {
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
                    }
                };
                self.emit(None, lty, IrOp::StoreLocal(*sym, val));
                Some(val)
            }
            Expr::IncDec { e: inner, inc, pre } => {
                let Expr::Ident(sym) = inner.as_ref() else {
                    return None;
                };
                let ty = self.ensure_local(*sym)?;
                let sym_ty = self.parser.resolve_ty(&self.parser.syms[*sym].ty);
                let step = if let Type::Ptr(elem) = &sym_ty {
                    let elem_resolved = self.parser.resolve_ty(elem);
                    crate::ast::type_size(&elem_resolved).max(1) as i64
                } else {
                    1
                };
                let old = self.func.fresh_vreg(ty);
                self.emit(Some(old), ty, IrOp::LoadLocal(*sym));
                let one = self.func.fresh_vreg(ty);
                self.emit(Some(one), ty, IrOp::Const(step));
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
            Expr::StmtExpr { stmts, value } => {
                for st in stmts {
                    self.lower_stmt(st)?;
                    if self.terminated {
                        return self.reject_v("stmt_expr_term");
                    }
                }
                self.lower_expr(value)
            }
            _ => self.reject_v(match e {
                Expr::UnaryOp(UnOp::Deref, _) => "deref",
                Expr::UnaryOp(UnOp::Addr, _) => "addr_of",
                Expr::Index(..) => "index",
                Expr::Field(..) | Expr::PtrField(..) => "field",
                Expr::Float(_) => "float",
                Expr::Sizeof { .. } => "sizeof",
                Expr::Call { .. } => "call_other",
                Expr::StmtExpr { .. } => "stmt_expr",
                _ => "expr_other",
            }),
        }
    }
}

pub fn optimize_ir(f: &mut IrFunc) {
    for _ in 0..3 {
        mem2reg_local(f);
        copy_and_const_prop(f);
        strength_reduce(f);
        gvn(f);
        cse(f);
        licm(f);
        dse(f);
        dce(f);
    }
    prune_unreachable_blocks(f);
}

/// Local (per-block) load-to-value forwarding: because IR locals never have
/// their address taken, a `StoreLocal(sym, v)` guarantees any subsequent
/// `LoadLocal(sym)` in the same block yields `v`.
pub fn mem2reg_local(f: &mut IrFunc) {
    for blk in &mut f.blocks {
        let mut cur: HashMap<SymId, VReg> = HashMap::new();
        for inst in &mut blk.insts {
            match inst.op {
                IrOp::StoreLocal(sym, v) => {
                    cur.insert(sym, v);
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(&v) = cur.get(&sym) {
                        inst.op = IrOp::Copy(v);
                    } else if let Some(d) = inst.dst {
                        cur.insert(sym, d);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Local (per-block) Dead-Store Elimination: drops `StoreLocal(sym, _)`
/// overwritten by a later `StoreLocal(sym, _)` with no intervening read.
pub fn dse(f: &mut IrFunc) {
    for blk in &mut f.blocks {
        let mut killed: HashSet<SymId> = HashSet::new();
        let mut keep = vec![true; blk.insts.len()];
        for i in (0..blk.insts.len()).rev() {
            match blk.insts[i].op {
                IrOp::StoreLocal(sym, _) => {
                    if killed.contains(&sym) {
                        keep[i] = false;
                    } else {
                        killed.insert(sym);
                    }
                }
                IrOp::LoadLocal(sym) => {
                    killed.remove(&sym);
                }
                _ => {}
            }
        }
        let mut idx = 0;
        blk.insts.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
    }
}

/// Strength reduction for constant power-of-two multiply / unsigned div / mod.
pub fn strength_reduce(f: &mut IrFunc) {
    for bi in 0..f.blocks.len() {
        let mut consts: HashMap<VReg, i64> = HashMap::new();
        for i in 0..f.blocks[bi].insts.len() {
            let op = f.blocks[bi].insts[i].op.clone();
            let ty = f.blocks[bi].insts[i].ty;
            match op {
                IrOp::Const(c) => {
                    if let Some(d) = f.blocks[bi].insts[i].dst {
                        consts.insert(d, c);
                    }
                }
                IrOp::BinOp(BinOp::Mul, a, b) => {
                    if let Some(&vb) = consts.get(&b) {
                        if vb > 1 && (vb as u64).is_power_of_two() {
                            let sh = (vb as u64).trailing_zeros() as i64;
                            let sv = f.fresh_vreg(ty);
                            f.blocks[bi].insts[i].op = IrOp::BinOp(BinOp::Shl, a, sv);
                            f.blocks[bi].insts.insert(
                                i,
                                IrInst {
                                    dst: Some(sv),
                                    ty,
                                    op: IrOp::Const(sh),
                                },
                            );
                        }
                    }
                }
                IrOp::BinOp(BinOp::Div, a, b) if !ty.is_signed() => {
                    if let Some(&vb) = consts.get(&b) {
                        if vb > 1 && (vb as u64).is_power_of_two() {
                            let sh = (vb as u64).trailing_zeros() as i64;
                            let sv = f.fresh_vreg(ty);
                            f.blocks[bi].insts[i].op = IrOp::BinOp(BinOp::Shr, a, sv);
                            f.blocks[bi].insts.insert(
                                i,
                                IrInst {
                                    dst: Some(sv),
                                    ty,
                                    op: IrOp::Const(sh),
                                },
                            );
                        }
                    }
                }
                IrOp::BinOp(BinOp::Mod, a, b) if !ty.is_signed() => {
                    if let Some(&vb) = consts.get(&b) {
                        if vb > 1 && (vb as u64).is_power_of_two() {
                            let mv = f.fresh_vreg(ty);
                            f.blocks[bi].insts[i].op = IrOp::BinOp(BinOp::BitAnd, a, mv);
                            f.blocks[bi].insts.insert(
                                i,
                                IrInst {
                                    dst: Some(mv),
                                    ty,
                                    op: IrOp::Const(vb - 1),
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Remove instructions from CFG blocks unreachable from entry block 0.
pub fn prune_unreachable_blocks(f: &mut IrFunc) {
    let n = f.blocks.len();
    if n == 0 {
        return;
    }
    let mut reach = vec![false; n];
    let mut stack = vec![0usize];
    reach[0] = true;
    while let Some(id) = stack.pop() {
        match f.blocks[id].term {
            IrTerm::Jump(t) => {
                if t < n && !reach[t] {
                    reach[t] = true;
                    stack.push(t);
                }
            }
            IrTerm::Branch(_, t, e) => {
                if t < n && !reach[t] {
                    reach[t] = true;
                    stack.push(t);
                }
                if e < n && !reach[e] {
                    reach[e] = true;
                    stack.push(e);
                }
            }
            IrTerm::Return(_) | IrTerm::Unreachable => {}
        }
    }
    for (i, blk) in f.blocks.iter_mut().enumerate() {
        if !reach[i] {
            blk.insts.clear();
            blk.term = IrTerm::Unreachable;
        }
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
                            IrTy::I8 => (va as i8) as i64,
                            IrTy::U8 => (va as u8) as i64,
                            IrTy::I16 => (va as i16) as i64,
                            IrTy::U16 => (va as u16) as i64,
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
                            BinOp::Div if vb != 0 && !(va == i64::MIN && vb == -1) => {
                                if inst.ty.is_signed() {
                                    Some(va.wrapping_div(vb))
                                } else {
                                    Some(((va as u64).wrapping_div(vb as u64)) as i64)
                                }
                            }
                            BinOp::Mod if vb != 0 && !(va == i64::MIN && vb == -1) => {
                                if inst.ty.is_signed() {
                                    Some(va.wrapping_rem(vb))
                                } else {
                                    Some(((va as u64).wrapping_rem(vb as u64)) as i64)
                                }
                            }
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
                            BinOp::Div if vb == 1 => Some(IrOp::Copy(*a)),
                            BinOp::Mod if vb == 1 => Some(IrOp::Const(0)),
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
                    } else if let Some(&va) = consts.get(a) {
                        let simplify = match op {
                            BinOp::Add | BinOp::BitOr | BinOp::BitXor if va == 0 => Some(IrOp::Copy(*b)),
                            BinOp::Mul if va == 1 => Some(IrOp::Copy(*b)),
                            BinOp::Mul | BinOp::BitAnd if va == 0 => Some(IrOp::Const(0)),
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
                    } else if a == b {
                        let simplify = match op {
                            BinOp::Sub | BinOp::BitXor => Some(IrOp::Const(0)),
                            BinOp::BitAnd | BinOp::BitOr => Some(IrOp::Copy(*a)),
                            BinOp::Eq | BinOp::Le | BinOp::Ge => Some(IrOp::Const(1)),
                            BinOp::Ne | BinOp::Lt | BinOp::Gt => Some(IrOp::Const(0)),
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
                IrOp::LoadPtr(_, p) => *p = resolve(*p, &copies),
                IrOp::StorePtr(_, p, v) => {
                    *p = resolve(*p, &copies);
                    *v = resolve(*v, &copies);
                }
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
                | IrOp::StoreLocal(_, s)
                | IrOp::LoadPtr(_, s) => {
                    used.insert(*s);
                }
                IrOp::StorePtr(_, p, v) => {
                    used.insert(*p);
                    used.insert(*v);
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

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
enum GvnKey {
    Bin(BinOp, VReg, VReg, IrTy),
    Un(UnOp, VReg, IrTy),
    Cast(IrTy, VReg),
}

#[inline]
fn is_commutative(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Add
            | BinOp::Mul
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::Eq
            | BinOp::Ne
    )
}

/// Compute CFG predecessors, reverse-postorder from block 0, and Cooper-Harvey-Kennedy
/// immediate dominators (`idom[b]`, with `idom[0] = 0`).
fn compute_rpo_and_doms(f: &IrFunc) -> (Vec<Vec<BlockId>>, Vec<BlockId>, Vec<Option<BlockId>>) {
    let n = f.blocks.len();
    let mut preds = vec![Vec::new(); n];
    let mut succs = vec![Vec::new(); n];
    for (bi, blk) in f.blocks.iter().enumerate() {
        match blk.term {
            IrTerm::Jump(t) if t < n => {
                succs[bi].push(t);
                preds[t].push(bi);
            }
            IrTerm::Branch(_, t, e) => {
                if t < n {
                    succs[bi].push(t);
                    preds[t].push(bi);
                }
                if e < n && e != t {
                    succs[bi].push(e);
                    preds[e].push(bi);
                }
            }
            _ => {}
        }
    }
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    fn dfs(b: usize, succs: &[Vec<usize>], vis: &mut [bool], po: &mut Vec<usize>) {
        vis[b] = true;
        for &s in &succs[b] {
            if !vis[s] {
                dfs(s, succs, vis, po);
            }
        }
        po.push(b);
    }
    if n > 0 {
        dfs(0, &succs, &mut visited, &mut postorder);
    }
    postorder.reverse();
    let rpo = postorder;
    let mut rpo_idx = vec![usize::MAX; n];
    for (idx, &b) in rpo.iter().enumerate() {
        rpo_idx[b] = idx;
    }
    let mut idom: Vec<Option<usize>> = vec![None; n];
    if n > 0 {
        idom[0] = Some(0);
    }
    let intersect = |mut b1: usize, mut b2: usize, idom: &[Option<usize>]| -> usize {
        while b1 != b2 {
            while rpo_idx[b1] > rpo_idx[b2] {
                b1 = idom[b1].unwrap_or(0);
            }
            while rpo_idx[b2] > rpo_idx[b1] {
                b2 = idom[b2].unwrap_or(0);
            }
        }
        b1
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in rpo.iter().skip(1) {
            let mut new_idom: Option<usize> = None;
            for &p in &preds[b] {
                if idom[p].is_some() {
                    new_idom = Some(match new_idom {
                        None => p,
                        Some(cur) => intersect(p, cur, &idom),
                    });
                }
            }
            if new_idom.is_some() && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    (preds, rpo, idom)
}

/// Global Value Numbering over the dominator tree with commutative canonicalization.
pub fn gvn(f: &mut IrFunc) {
    if f.blocks.is_empty() {
        return;
    }
    let (preds, rpo, idom) = compute_rpo_and_doms(f);
    let n = f.blocks.len();
    let mut dom_children = vec![Vec::new(); n];
    for &b in rpo.iter().skip(1) {
        if let Some(p) = idom[b] {
            if p != b {
                dom_children[p].push(b);
            }
        }
    }
    fn walk(
        b: usize,
        f: &mut IrFunc,
        dom_children: &[Vec<usize>],
        preds: &[Vec<usize>],
        table: &mut HashMap<GvnKey, VReg>,
        local_vals: &mut HashMap<SymId, VReg>,
    ) {
        let mut added_keys: Vec<GvnKey> = Vec::new();
        let saved_locals = if preds[b].len() > 1 {
            local_vals.clear();
            None
        } else {
            Some(local_vals.clone())
        };
        for inst in &mut f.blocks[b].insts {
            match &inst.op {
                IrOp::StoreLocal(sym, v) => {
                    local_vals.insert(*sym, *v);
                }
                IrOp::LoadLocal(sym) => {
                    if let Some(&v) = local_vals.get(sym) {
                        inst.op = IrOp::Copy(v);
                    } else if let Some(d) = inst.dst {
                        local_vals.insert(*sym, d);
                    }
                }
                IrOp::BinOp(op, a, c) if !matches!(op, BinOp::Div | BinOp::Mod) => {
                    let (lhs, rhs) = if is_commutative(*op) && a > c {
                        (*c, *a)
                    } else {
                        (*a, *c)
                    };
                    let key = GvnKey::Bin(*op, lhs, rhs, inst.ty);
                    if let Some(&prev) = table.get(&key) {
                        inst.op = IrOp::Copy(prev);
                    } else if let Some(d) = inst.dst {
                        table.insert(key.clone(), d);
                        added_keys.push(key);
                    }
                }
                IrOp::UnaryOp(op, a) => {
                    let key = GvnKey::Un(*op, *a, inst.ty);
                    if let Some(&prev) = table.get(&key) {
                        inst.op = IrOp::Copy(prev);
                    } else if let Some(d) = inst.dst {
                        table.insert(key.clone(), d);
                        added_keys.push(key);
                    }
                }
                IrOp::Cast(to, a) => {
                    let key = GvnKey::Cast(*to, *a);
                    if let Some(&prev) = table.get(&key) {
                        inst.op = IrOp::Copy(prev);
                    } else if let Some(d) = inst.dst {
                        table.insert(key.clone(), d);
                        added_keys.push(key);
                    }
                }
                _ => {}
            }
        }
        for &child in &dom_children[b] {
            walk(child, f, dom_children, preds, table, local_vals);
        }
        for k in added_keys {
            table.remove(&k);
        }
        if let Some(prev) = saved_locals {
            *local_vals = prev;
        }
    }
    let mut table = HashMap::new();
    let mut local_vals = HashMap::new();
    walk(0, f, &dom_children, &preds, &mut table, &mut local_vals);
}

/// Basic TBAA check: two pointer accesses of distinct scalar widths/signedness
/// (neither being char/u8/i8) cannot alias under strict C aliasing.
#[inline]
fn tbaa_may_alias(a: IrTy, b: IrTy) -> bool {
    if matches!(a, IrTy::I8 | IrTy::U8) || matches!(b, IrTy::I8 | IrTy::U8) {
        return true;
    }
    matches!(
        (a, b),
        (IrTy::I16 | IrTy::U16, IrTy::I16 | IrTy::U16)
            | (IrTy::I32 | IrTy::U32, IrTy::I32 | IrTy::U32)
            | (IrTy::I64 | IrTy::U64, IrTy::I64 | IrTy::U64)
    )
}

pub fn licm(f: &mut IrFunc) {
    let n = f.blocks.len();
    let (preds, _, idom) = compute_rpo_and_doms(f);
    let dominates = |a: usize, mut b: usize| -> bool {
        loop {
            if a == b {
                return true;
            }
            match idom[b] {
                Some(p) if p != b => b = p,
                _ => return false,
            }
        }
    };
    let loops = f.loops.clone();
    for (pre, hdr) in loops {
        if pre >= n || hdr >= n {
            continue;
        }
        // Collect natural loop body blocks: all blocks dominated by `hdr`
        // that can reach a backedge into `hdr`.
        let mut loop_blocks: HashSet<usize> = HashSet::new();
        loop_blocks.insert(hdr);
        let mut work: Vec<usize> = preds[hdr]
            .iter()
            .copied()
            .filter(|&p| dominates(hdr, p))
            .collect();
        while let Some(b) = work.pop() {
            if loop_blocks.insert(b) {
                for &p in &preds[b] {
                    if !loop_blocks.contains(&p) && dominates(hdr, p) {
                        work.push(p);
                    }
                }
            }
        }
        let mut defined_in_loop: HashSet<VReg> = HashSet::new();
        let mut modified_syms: HashSet<SymId> = HashSet::new();
        let mut has_calls = false;
        let mut stored_tys: Vec<IrTy> = Vec::new();
        for &b in &loop_blocks {
            for inst in &f.blocks[b].insts {
                if let Some(d) = inst.dst {
                    defined_in_loop.insert(d);
                }
                match &inst.op {
                    IrOp::StoreLocal(sym, _) => {
                        modified_syms.insert(*sym);
                    }
                    IrOp::StorePtr(ty, _, _) => {
                        stored_tys.push(*ty);
                    }
                    IrOp::Call { .. } => {
                        has_calls = true;
                    }
                    _ => {}
                }
            }
        }
        // Iterate hoisting to fixed point from loop header so chains of
        // invariant computations hoist together into `pre`.
        let mut hoisted = Vec::new();
        loop {
            let mut changed = false;
            let mut kept = Vec::new();
            for inst in std::mem::take(&mut f.blocks[hdr].insts) {
                let invariant = match &inst.op {
                    IrOp::Const(_) | IrOp::Str(_) => true,
                    IrOp::Copy(a) => !defined_in_loop.contains(a),
                    IrOp::BinOp(op, a, b) => {
                        !matches!(op, BinOp::Div | BinOp::Mod)
                            && !defined_in_loop.contains(a)
                            && !defined_in_loop.contains(b)
                    }
                    IrOp::UnaryOp(_, a) | IrOp::Cast(_, a) => !defined_in_loop.contains(a),
                    IrOp::LoadLocal(sym) => !modified_syms.contains(sym),
                    IrOp::LoadPtr(ty, p) => {
                        !has_calls
                            && !defined_in_loop.contains(p)
                            && stored_tys.iter().all(|&st| !tbaa_may_alias(*ty, st))
                    }
                    _ => false,
                };
                if invariant {
                    if let Some(d) = inst.dst {
                        defined_in_loop.remove(&d);
                    }
                    hoisted.push(inst);
                    changed = true;
                } else {
                    kept.push(inst);
                }
            }
            f.blocks[hdr].insts = kept;
            if !changed {
                break;
            }
        }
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
