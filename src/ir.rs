//! CFG Intermediate Representation and optimization passes
//! (Constant/Copy Propagation, CSE, DCE, Loop-Invariant Code Motion).

use crate::ast::{
    AssignOp, BinOp, DesignatorStep, Expr, FuncDef, InitEntry, Stmt, SymId, Type, UnOp,
};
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
    F32,
    F64,
}

impl IrTy {
    pub fn from_type(t: &Type) -> Option<IrTy> {
        Self::from_type_ptr(t, true)
    }

    pub fn from_type_ptr(t: &Type, ptr_is_64: bool) -> Option<IrTy> {
        match t {
            Type::I8 => Some(IrTy::I8),
            Type::U8 | Type::Bool => Some(IrTy::U8),
            Type::I16 => Some(IrTy::I16),
            Type::U16 => Some(IrTy::U16),
            Type::I32 => Some(IrTy::I32),
            Type::U32 => Some(IrTy::U32),
            Type::I64 => Some(IrTy::I64),
            Type::U64 => Some(IrTy::U64),
            Type::F32 => Some(IrTy::F32),
            Type::F64 => Some(IrTy::F64),
            Type::Ptr(_) => Some(if ptr_is_64 { IrTy::U64 } else { IrTy::U32 }),
            _ => None,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, IrTy::F32 | IrTy::F64)
    }

    pub fn is_64(self) -> bool {
        matches!(self, IrTy::I64 | IrTy::U64 | IrTy::F64)
    }

    pub fn is_signed(self) -> bool {
        matches!(
            self,
            IrTy::I8 | IrTy::I16 | IrTy::I32 | IrTy::I64 | IrTy::F32 | IrTy::F64
        )
    }

    pub fn promote(self) -> IrTy {
        match self {
            IrTy::I8 | IrTy::U8 | IrTy::I16 | IrTy::U16 => IrTy::I32,
            other => other,
        }
    }

    pub fn common(a: IrTy, b: IrTy) -> IrTy {
        if a == IrTy::F64 || b == IrTy::F64 {
            return IrTy::F64;
        }
        if a == IrTy::F32 || b == IrTy::F32 {
            return IrTy::F32;
        }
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
    Phi(Vec<(BlockId, VReg)>),
    Select(VReg, VReg, VReg),
    Alloca(u32),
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
    pub ptr_is_64: bool,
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
    labels: HashMap<String, BlockId>,
    alloca_locals: HashMap<SymId, VReg>,
    addr_taken_scalars: HashMap<SymId, (VReg, IrTy)>,
    sret_sym: Option<SymId>,
    struct_ret_ty: Option<Type>,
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
    pub fn try_lower_func_with_reason(
        f: &FuncDef,
        parser: &'a Parser,
    ) -> Result<IrFunc, &'static str> {
        if f.va_area.is_some() {
            return Err("varargs");
        }
        let ptr_is_64 = !matches!(
            parser.target,
            crate::backend::Target::Arm | crate::backend::Target::X86
        );
        let ptr_ir = if ptr_is_64 { IrTy::U64 } else { IrTy::U32 };
        let mut params = Vec::with_capacity(f.params.len() + 1);
        if let Some(sret_sym) = f.sret {
            params.push(sret_sym);
        }
        params.extend_from_slice(&f.params);
        if params.len() > 6 {
            return Err("params>6");
        }
        let mut struct_ret_ty = None;
        let ret_ty = if f.sret.is_some() {
            Some(ptr_ir)
        } else {
            let rt = parser.resolve_ty(parser.ty(f.ret));
            match &rt {
                Type::Void => None,
                Type::Struct { .. } => {
                    let sz = crate::ast::type_size_for(parser.target, &rt);
                    if sz <= 8 {
                        struct_ret_ty = Some(rt);
                        Some(IrTy::U64)
                    } else {
                        return Err("ret_ty");
                    }
                }
                t => Some(IrTy::from_type_ptr(t, ptr_is_64).ok_or("ret_ty")?),
            }
        };
        let mut sym_tys = HashMap::new();
        let mut locals = Vec::new();
        let mut struct_params: Vec<(SymId, usize)> = Vec::new();
        if let Some(sret_sym) = f.sret {
            sym_tys.insert(sret_sym, ptr_ir);
            locals.push(sret_sym);
        }
        for &p in &f.params {
            let sym = &parser.syms[p];
            if sym.is_volatile() || sym.is_global || sym.tls || sym.is_vla {
                return Err("param_attr");
            }
            let rty = parser.resolve_ty(parser.ty(sym.ty));
            let ty = if matches!(rty, Type::Struct { .. }) {
                let sz = crate::ast::type_size_for(parser.target, &rty);
                if sz <= 8 {
                    struct_params.push((p, sz.max(1)));
                    IrTy::U64
                } else {
                    return Err("param_ty");
                }
            } else {
                IrTy::from_type_ptr(&rty, ptr_is_64).ok_or("param_ty")?
            };
            sym_tys.insert(p, ty);
            if !locals.contains(&p) {
                locals.push(p);
            }
        }
        let mut addr_taken_set = HashSet::new();
        collect_addr_taken_stmts(
            &f.body,
            &parser.expr_arena,
            &parser.stmt_arena,
            &mut addr_taken_set,
        );
        let mut b = IrBuilder {
            parser,
            func: IrFunc {
                name: f.name.clone(),
                ret_ty,
                params,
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
                ptr_is_64,
            },
            cur_block: 0,
            terminated: false,
            loop_stack: Vec::new(),
            labels: HashMap::new(),
            alloca_locals: HashMap::new(),
            addr_taken_scalars: HashMap::new(),
            sret_sym: f.sret,
            struct_ret_ty,
            next_synth: 0,
            reject_reason: None,
        };
        for (psym, _sz) in struct_params {
            let pv = b.func.fresh_vreg(ptr_ir);
            b.emit(Some(pv), ptr_ir, IrOp::Alloca(8));
            let val = b.func.fresh_vreg(IrTy::U64);
            b.emit(Some(val), IrTy::U64, IrOp::LoadLocal(psym));
            b.emit(None, IrTy::U64, IrOp::StorePtr(IrTy::U64, pv, val));
            b.alloca_locals.insert(psym, pv);
        }
        for &p in &f.params {
            if addr_taken_set.contains(&p) && !b.alloca_locals.contains_key(&p) {
                let pty = b.func.sym_tys[&p];
                let pv = b.func.fresh_vreg(ptr_ir);
                b.emit(Some(pv), ptr_ir, IrOp::Alloca(8));
                let val = b.func.fresh_vreg(pty);
                b.emit(Some(val), pty, IrOp::LoadLocal(p));
                b.emit(None, pty, IrOp::StorePtr(pty, pv, val));
                b.addr_taken_scalars.insert(p, (pv, pty));
            }
        }
        for &asym in &addr_taken_set {
            if b.alloca_locals.contains_key(&asym) || b.addr_taken_scalars.contains_key(&asym) {
                continue;
            }
            let sym = &parser.syms[asym];
            if sym.is_global || sym.is_func || sym.tls || sym.is_vla {
                continue;
            }
            let rty = parser.resolve_ty(parser.ty(sym.ty));
            if let Some(ir_ty) = IrTy::from_type_ptr(&rty, ptr_is_64) {
                let pv = b.func.fresh_vreg(ptr_ir);
                b.emit(Some(pv), ptr_ir, IrOp::Alloca(8));
                b.addr_taken_scalars.insert(asym, (pv, ir_ty));
            }
        }
        for st in &f.body {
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

    fn maybe_bool_norm(&mut self, v: VReg, ast_ty: &Type, target_ir: IrTy) -> VReg {
        if matches!(self.parser.resolve_ty(ast_ty), Type::Bool) {
            let vty = self.func.vreg_tys[v];
            let z = self.func.fresh_vreg(vty);
            self.emit(Some(z), vty, IrOp::Const(0));
            let ne = self.func.fresh_vreg(IrTy::I32);
            self.emit(Some(ne), IrTy::I32, IrOp::BinOp(BinOp::Ne, v, z));
            return self.maybe_cast(ne, target_ir);
        }
        self.maybe_cast(v, target_ir)
    }

    fn ptr_ty(&self) -> IrTy {
        if self.func.ptr_is_64 {
            IrTy::U64
        } else {
            IrTy::U32
        }
    }

    fn emit_offset(&mut self, base: VReg, off: usize) -> VReg {
        let pty = self.ptr_ty();
        let bp = self.maybe_cast(base, pty);
        if off == 0 {
            return bp;
        }
        let oc = self.func.fresh_vreg(pty);
        self.emit(Some(oc), pty, IrOp::Const(off as i64));
        let a = self.func.fresh_vreg(pty);
        self.emit(Some(a), pty, IrOp::BinOp(BinOp::Add, bp, oc));
        a
    }

    fn emit_copy_bytes(&mut self, dst: VReg, src: VReg, sz: usize) {
        let pty = self.ptr_ty();
        let dp = self.maybe_cast(dst, pty);
        let sp = self.maybe_cast(src, pty);
        if sz <= 64 {
            let mut off = 0usize;
            while off < sz {
                let (step, cty) = if off + 8 <= sz {
                    (8usize, IrTy::U64)
                } else if off + 4 <= sz {
                    (4usize, IrTy::U32)
                } else {
                    (1usize, IrTy::U8)
                };
                let sa = self.emit_offset(sp, off);
                let da = self.emit_offset(dp, off);
                let v = self.func.fresh_vreg(cty);
                self.emit(Some(v), cty, IrOp::LoadPtr(cty, sa));
                self.emit(None, cty, IrOp::StorePtr(cty, da, v));
                off += step;
            }
        } else {
            let sv = self.func.fresh_vreg(pty);
            self.emit(Some(sv), pty, IrOp::Const(sz as i64));
            self.func.has_calls = true;
            self.emit(
                None,
                pty,
                IrOp::Call {
                    name: "memcpy".into(),
                    args: vec![dp, sp, sv],
                    varargs: false,
                    ret_void: true,
                },
            );
        }
    }

    fn lower_lvalue_addr(&mut self, e: &Expr) -> Option<VReg> {
        let pty = self.ptr_ty();
        match e {
            Expr::Ident(sym) => {
                if let Some(&pv) = self.alloca_locals.get(sym) {
                    return Some(pv);
                }
                if let Some(&(pv, _)) = self.addr_taken_scalars.get(sym) {
                    return Some(pv);
                }
                None
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.lower_lvalue_addr(parser.expr_ref(*inner))
            }
            Expr::UnaryOp(UnOp::Deref, ptr) => {
                let parser = self.parser;
                let ptr = parser.expr_ref(*ptr);
                let pv = self.lower_expr(ptr)?;
                Some(self.maybe_cast(pv, pty))
            }
            Expr::Index(base, idx) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let idx = parser.expr_ref(*idx);
                let bty = self.parser.expr_type(base);
                let elem = match &bty {
                    Type::Ptr(el) | Type::Array(el, _) => el.as_ref(),
                    _ => return None,
                };
                let esz = crate::ast::type_size_for(self.parser.target, elem) as i64;
                let bv = self.lower_expr(base)?;
                let iv = self.lower_expr(idx)?;
                let ivp = self.maybe_cast(iv, IrTy::I64);
                let off = if esz == 1 {
                    ivp
                } else {
                    let sc = self.func.fresh_vreg(IrTy::I64);
                    self.emit(Some(sc), IrTy::I64, IrOp::Const(esz));
                    let m = self.func.fresh_vreg(IrTy::I64);
                    self.emit(Some(m), IrTy::I64, IrOp::BinOp(BinOp::Mul, ivp, sc));
                    m
                };
                let bp = self.maybe_cast(bv, pty);
                let op = self.maybe_cast(off, pty);
                let addr = self.func.fresh_vreg(pty);
                self.emit(Some(addr), pty, IrOp::BinOp(BinOp::Add, bp, op));
                Some(addr)
            }
            Expr::Field(base, fname) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let bty = self.parser.expr_type(base);
                let (off, lay) = self.parser.find_field(&bty, fname)?;
                if lay.bit.is_some() {
                    return None;
                }
                let bv = self.lower_lvalue_addr(base)?;
                Some(self.emit_offset(bv, off))
            }
            Expr::PtrField(base, fname) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let bty = self.parser.expr_type(base);
                let sty = match &bty {
                    Type::Ptr(s) => s.as_ref(),
                    _ => return None,
                };
                let (off, lay) = self.parser.find_field(sty, fname)?;
                if lay.bit.is_some() {
                    return None;
                }
                let bv = self.lower_expr(base)?;
                Some(self.emit_offset(bv, off))
            }
            Expr::Call {
                ret_buf: Some(_), ..
            } => self.lower_expr(e),
            Expr::Call { .. } => {
                let rty = self.parser.resolve_ty(&self.parser.expr_type(e));
                if matches!(rty, Type::Struct { .. }) {
                    let sz = crate::ast::type_size_for(self.parser.target, &rty);
                    if sz <= 8 {
                        let rv = self.lower_expr(e)?;
                        let pv = self.func.fresh_vreg(pty);
                        self.emit(Some(pv), pty, IrOp::Alloca(8));
                        self.emit(None, IrTy::U64, IrOp::StorePtr(IrTy::U64, pv, rv));
                        return Some(pv);
                    }
                }
                None
            }
            Expr::VaEnd(ap) => {
                let _ = self.lower_expr(self.parser.expr_ref(*ap))?;
                let d = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(d), IrTy::I32, IrOp::Const(0));
                Some(d)
            }
            Expr::StmtExpr { stmts, value } => {
                for st in stmts {
                    self.lower_stmt(st)?;
                    if self.terminated {
                        return None;
                    }
                }
                self.lower_lvalue_addr(self.parser.expr_ref(*value))
            }
            Expr::CompoundLit { sym, entries } => {
                let rty = self.parser.resolve_ty(self.parser.sym_ty(*sym));
                let sz = crate::ast::type_size_for(self.parser.target, &rty).max(1) as u32;
                if sz > 4096 {
                    return None;
                }
                let pv = self.func.fresh_vreg(pty);
                self.emit(Some(pv), pty, IrOp::Alloca(sz));
                if !self.lower_agg_init_entries(pv, pty, &rty, entries) {
                    return None;
                }
                Some(pv)
            }
            _ => None,
        }
    }

    fn emit_bitfield_read(&mut self, addr: VReg, lay: &crate::ast::FieldLayout) -> Option<VReg> {
        let (bit_off, width) = lay.bit?;
        let base_ty = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)?;
        let load_ty = if base_ty.is_64() {
            IrTy::U64
        } else {
            IrTy::U32
        };
        let raw = self.func.fresh_vreg(load_ty);
        self.emit(Some(raw), load_ty, IrOp::LoadPtr(load_ty, addr));
        let shifted = if bit_off == 0 {
            raw
        } else {
            let sh = self.func.fresh_vreg(load_ty);
            self.emit(Some(sh), load_ty, IrOp::Const(bit_off as i64));
            let r = self.func.fresh_vreg(load_ty);
            self.emit(Some(r), load_ty, IrOp::BinOp(BinOp::Shr, raw, sh));
            r
        };
        let total_bits = if load_ty.is_64() { 64usize } else { 32usize };
        if width >= total_bits {
            return Some(self.maybe_cast(shifted, base_ty));
        }
        let mask = ((1u64 << width) - 1) as i64;
        let mv = self.func.fresh_vreg(load_ty);
        self.emit(Some(mv), load_ty, IrOp::Const(mask));
        let masked = self.func.fresh_vreg(load_ty);
        self.emit(
            Some(masked),
            load_ty,
            IrOp::BinOp(BinOp::BitAnd, shifted, mv),
        );
        if base_ty.is_signed() {
            let signed_ty = if load_ty.is_64() {
                IrTy::I64
            } else {
                IrTy::I32
            };
            let sh_amt = (total_bits - width) as i64;
            let shv = self.func.fresh_vreg(signed_ty);
            self.emit(Some(shv), signed_ty, IrOp::Const(sh_amt));
            let mc = self.maybe_cast(masked, signed_ty);
            let up = self.func.fresh_vreg(signed_ty);
            self.emit(Some(up), signed_ty, IrOp::BinOp(BinOp::Shl, mc, shv));
            let dn = self.func.fresh_vreg(signed_ty);
            self.emit(Some(dn), signed_ty, IrOp::BinOp(BinOp::Shr, up, shv));
            Some(self.maybe_cast(dn, base_ty))
        } else {
            Some(self.maybe_cast(masked, base_ty))
        }
    }

    fn emit_bitfield_write(
        &mut self,
        addr: VReg,
        lay: &crate::ast::FieldLayout,
        val: VReg,
    ) -> Option<VReg> {
        let (bit_off, width) = lay.bit?;
        let base_ty = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)?;
        let load_ty = if base_ty.is_64() {
            IrTy::U64
        } else {
            IrTy::U32
        };
        let total_bits = if load_ty.is_64() { 64usize } else { 32usize };
        let mask: u64 = if width >= total_bits {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let vc = self.maybe_cast(val, load_ty);
        let mv = self.func.fresh_vreg(load_ty);
        self.emit(Some(mv), load_ty, IrOp::Const(mask as i64));
        let v_masked = self.func.fresh_vreg(load_ty);
        self.emit(Some(v_masked), load_ty, IrOp::BinOp(BinOp::BitAnd, vc, mv));
        let v_shifted = if bit_off == 0 {
            v_masked
        } else {
            let sh = self.func.fresh_vreg(load_ty);
            self.emit(Some(sh), load_ty, IrOp::Const(bit_off as i64));
            let s = self.func.fresh_vreg(load_ty);
            self.emit(Some(s), load_ty, IrOp::BinOp(BinOp::Shl, v_masked, sh));
            s
        };
        let cur = self.func.fresh_vreg(load_ty);
        self.emit(Some(cur), load_ty, IrOp::LoadPtr(load_ty, addr));
        let clear_mask = !(mask.wrapping_shl(bit_off as u32));
        let cmv = self.func.fresh_vreg(load_ty);
        self.emit(Some(cmv), load_ty, IrOp::Const(clear_mask as i64));
        let cleared = self.func.fresh_vreg(load_ty);
        self.emit(Some(cleared), load_ty, IrOp::BinOp(BinOp::BitAnd, cur, cmv));
        let merged = self.func.fresh_vreg(load_ty);
        self.emit(
            Some(merged),
            load_ty,
            IrOp::BinOp(BinOp::BitOr, cleared, v_shifted),
        );
        self.emit(None, load_ty, IrOp::StorePtr(load_ty, addr, merged));
        Some(self.maybe_cast(v_masked, base_ty))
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
            ret_ty: None,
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
            ptr_is_64: true,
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
        let ty = IrTy::from_type(self.parser.ty(s.ty))?;
        self.func.sym_tys.insert(sym, ty);
        self.func.locals.push(sym);
        Some(ty)
    }

    fn lower_agg_init_entries(
        &mut self,
        base_pv: VReg,
        pty: IrTy,
        rty: &Type,
        entries: &[InitEntry],
    ) -> bool {
        if entries.is_empty() {
            return true;
        }
        let tgt = self.parser.target;
        match rty {
            Type::Array(elem_rc, _) => {
                let elem = self.parser.resolve_ty(elem_rc);
                let Some(ir_elem) = IrTy::from_type_ptr(&elem, self.func.ptr_is_64) else {
                    return false;
                };
                let esz = crate::ast::type_size_for(tgt, &elem).max(1);
                let mut cur_idx = 0usize;
                for en in entries {
                    if en.designator.len() > 1 {
                        return false;
                    }
                    if let Some(step) = en.designator.first() {
                        match step {
                            DesignatorStep::Index(i) => cur_idx = *i,
                            DesignatorStep::Field(_) => return false,
                        }
                    }
                    let off = (cur_idx * esz) as i64;
                    let Some(val) = self.lower_expr(&en.value) else {
                        return false;
                    };
                    let val = self.maybe_cast(val, ir_elem);
                    let ptr = if off == 0 {
                        base_pv
                    } else {
                        let oc = self.func.fresh_vreg(pty);
                        self.emit(Some(oc), pty, IrOp::Const(off));
                        let a = self.func.fresh_vreg(pty);
                        self.emit(Some(a), pty, IrOp::BinOp(BinOp::Add, base_pv, oc));
                        a
                    };
                    self.emit(None, ir_elem, IrOp::StorePtr(ir_elem, ptr, val));
                    cur_idx += 1;
                }
                true
            }
            Type::Struct {
                fields: Some(fields),
                ..
            } => {
                let mut cur_fi = 0usize;
                for en in entries {
                    if en.designator.len() > 1 {
                        return false;
                    }
                    if let Some(step) = en.designator.first() {
                        match step {
                            DesignatorStep::Field(fname) => {
                                let Some(pos) = fields.iter().position(|f| &f.name == fname) else {
                                    return false;
                                };
                                cur_fi = pos;
                            }
                            DesignatorStep::Index(_) => return false,
                        }
                    }
                    let Some(fld) = fields.get(cur_fi) else {
                        return false;
                    };
                    let Some((off, lay)) = self.parser.find_field(rty, &fld.name) else {
                        return false;
                    };
                    if lay.bit.is_some() {
                        return false;
                    }
                    let Some(ir_ft) = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64) else {
                        return false;
                    };
                    let Some(val) = self.lower_expr(&en.value) else {
                        return false;
                    };
                    let val = self.maybe_cast(val, ir_ft);
                    let ptr = if off == 0 {
                        base_pv
                    } else {
                        let oc = self.func.fresh_vreg(pty);
                        self.emit(Some(oc), pty, IrOp::Const(off as i64));
                        let a = self.func.fresh_vreg(pty);
                        self.emit(Some(a), pty, IrOp::BinOp(BinOp::Add, base_pv, oc));
                        a
                    };
                    self.emit(None, ir_ft, IrOp::StorePtr(ir_ft, ptr, val));
                    cur_fi += 1;
                }
                true
            }
            _ => false,
        }
    }

    fn get_label_block(&mut self, name: &str) -> BlockId {
        if let Some(&b) = self.labels.get(name) {
            b
        } else {
            let b = self.new_block();
            self.labels.insert(name.to_string(), b);
            b
        }
    }

    fn lower_stmt(&mut self, s: &Stmt) -> Option<()> {
        if let Stmt::Label { name, body } = s {
            let lbl_b = self.get_label_block(name);
            if !self.terminated {
                self.func.blocks[self.cur_block].term = IrTerm::Jump(lbl_b);
            }
            self.cur_block = lbl_b;
            self.terminated = false;
            return self.lower_stmt(self.parser.stmt_ref(*body));
        }
        if self.terminated {
            if let Stmt::Block(v) | Stmt::Seq(v) = s {
                for st in v {
                    self.lower_stmt(st)?;
                }
            }
            return Some(());
        }
        match s {
            Stmt::Empty | Stmt::Loc { .. } => Some(()),
            Stmt::Block(v) | Stmt::Seq(v) => {
                for st in v {
                    self.lower_stmt(st)?;
                }
                Some(())
            }
            Stmt::Decl(vars) => {
                for vd in vars {
                    let sym_info = &self.parser.syms[vd.sym];
                    if sym_info.const_value.is_some() {
                        continue;
                    }
                    if sym_info.is_global
                        || sym_info.tls
                        || sym_info.is_vla
                        || sym_info.is_volatile()
                    {
                        return None;
                    }
                    let rty = self.parser.resolve_ty(self.parser.ty(sym_info.ty));
                    if matches!(rty, Type::Array(..) | Type::Struct { .. }) {
                        let tgt = self.parser.target;
                        let sz = crate::ast::type_size_for(tgt, &rty).max(1) as u32;
                        if sz > 4096 {
                            return self.reject("agg_size");
                        }
                        let pty = if self.func.ptr_is_64 {
                            IrTy::U64
                        } else {
                            IrTy::U32
                        };
                        let pv = self.func.fresh_vreg(pty);
                        self.emit(Some(pv), pty, IrOp::Alloca(sz));
                        self.alloca_locals.insert(vd.sym, pv);
                        if let Some(init) = &vd.init {
                            let Expr::InitList(entries) = init else {
                                if matches!(rty, Type::Struct { .. }) {
                                    let Some(src) = self.lower_lvalue_addr(init) else {
                                        return self.reject("agg_init");
                                    };
                                    self.emit_copy_bytes(pv, src, sz as usize);
                                    continue;
                                }
                                return self.reject("agg_init");
                            };
                            if sz <= 64 {
                                // Zero-init small aggregates with scalar StorePtrs so SROA can still scalarize.
                                let mut zoff = 0u32;
                                while zoff < sz {
                                    let (step, zty) = if zoff + 8 <= sz {
                                        (8u32, IrTy::U64)
                                    } else if zoff + 4 <= sz {
                                        (4u32, IrTy::U32)
                                    } else {
                                        (1u32, IrTy::U8)
                                    };
                                    let zv = self.func.fresh_vreg(zty);
                                    self.emit(Some(zv), zty, IrOp::Const(0));
                                    let ptr = if zoff == 0 {
                                        pv
                                    } else {
                                        let oc = self.func.fresh_vreg(pty);
                                        self.emit(Some(oc), pty, IrOp::Const(zoff as i64));
                                        let a = self.func.fresh_vreg(pty);
                                        self.emit(Some(a), pty, IrOp::BinOp(BinOp::Add, pv, oc));
                                        a
                                    };
                                    self.emit(None, zty, IrOp::StorePtr(zty, ptr, zv));
                                    zoff += step;
                                }
                            } else {
                                let zv = self.func.fresh_vreg(IrTy::I32);
                                self.emit(Some(zv), IrTy::I32, IrOp::Const(0));
                                let sv = self.func.fresh_vreg(pty);
                                self.emit(Some(sv), pty, IrOp::Const(sz as i64));
                                self.func.has_calls = true;
                                self.emit(
                                    None,
                                    pty,
                                    IrOp::Call {
                                        name: "memset".into(),
                                        args: vec![pv, zv, sv],
                                        varargs: false,
                                        ret_void: true,
                                    },
                                );
                            }
                            if !self.lower_agg_init_entries(pv, pty, &rty, entries) {
                                return self.reject("agg_init");
                            }
                        }
                        continue;
                    }
                    if let Some(&(pv, sty)) = self.addr_taken_scalars.get(&vd.sym) {
                        if let Some(init) = &vd.init {
                            let r = self.lower_expr(init)?;
                            let r = self.maybe_cast(r, sty);
                            self.emit(None, sty, IrOp::StorePtr(sty, pv, r));
                        }
                        continue;
                    }
                    let ty = self.ensure_local(vd.sym)?;
                    if let Some(init) = &vd.init {
                        let r = self.lower_expr(init)?;
                        let sym_ast_ty = self.parser.sym_ty(vd.sym).clone();
                        let r = self.maybe_bool_norm(r, &sym_ast_ty, ty);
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
                if let Some(ss) = self.sret_sym {
                    let sptr = self.func.fresh_vreg(self.ptr_ty());
                    self.emit(Some(sptr), self.ptr_ty(), IrOp::LoadLocal(ss));
                    if let Some(x) = e {
                        let sty = self.parser.resolve_ty(&self.parser.expr_type(x));
                        let sz = crate::ast::type_size_for(self.parser.target, &sty);
                        let src = self
                            .lower_lvalue_addr(x)
                            .ok_or_else(|| self.reject("sret"))
                            .ok()?;
                        self.emit_copy_bytes(sptr, src, sz);
                    }
                    self.func.blocks[self.cur_block].term = IrTerm::Return(Some(sptr));
                    self.terminated = true;
                    return Some(());
                }
                if self.struct_ret_ty.is_some() {
                    if let Some(x) = e {
                        let src = self
                            .lower_lvalue_addr(x)
                            .ok_or_else(|| self.reject("ret_struct"))
                            .ok()?;
                        let rv = self.func.fresh_vreg(IrTy::U64);
                        self.emit(Some(rv), IrTy::U64, IrOp::LoadPtr(IrTy::U64, src));
                        self.func.blocks[self.cur_block].term = IrTerm::Return(Some(rv));
                        self.terminated = true;
                        return Some(());
                    }
                }
                if let Some(Expr::Cond(c, t, el)) = e {
                    let parser = self.parser;
                    let c = parser.expr_ref(*c);
                    let t = parser.expr_ref(*t);
                    let el = parser.expr_ref(*el);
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
                self.lower_stmt(self.parser.stmt_ref(*then))?;
                let then_term = self.terminated;
                if !then_term {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);
                }

                self.cur_block = else_b;
                self.terminated = false;
                if let Some(el) = els {
                    self.lower_stmt(self.parser.stmt_ref(*el))?;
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
                self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, b_blk, exit_b);

                self.cur_block = b_blk;
                self.terminated = false;
                self.loop_stack.push((exit_b, hdr));
                self.lower_stmt(self.parser.stmt_ref(*body))?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(hdr);
                }

                self.cur_block = exit_b;
                self.terminated = false;
                Some(())
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.lower_stmt(self.parser.stmt_ref(*i))?;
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
                    self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, b_blk, exit_b);
                } else {
                    self.func.blocks[hdr].term = IrTerm::Jump(b_blk);
                }

                self.cur_block = b_blk;
                self.terminated = false;
                self.loop_stack.push((exit_b, step_b));
                self.lower_stmt(self.parser.stmt_ref(*body))?;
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
                self.lower_stmt(self.parser.stmt_ref(*body))?;
                self.loop_stack.pop();
                if !self.terminated {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(cond_b);
                }

                self.cur_block = cond_b;
                self.terminated = false;
                let cv = self.lower_expr(cond)?;
                self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, b_blk, exit_b);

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
                        self.func.blocks[self.cur_block].term =
                            IrTerm::Branch(cmp, target_b, next_b);
                        self.cur_block = next_b;
                        self.terminated = false;
                    }
                }
                self.func.blocks[self.cur_block].term = IrTerm::Jump(fallback_b);

                // Lower case bodies in order with C fallthrough semantics.
                let encl_cont = self
                    .loop_stack
                    .last()
                    .map(|&(_, cont)| cont)
                    .unwrap_or(exit_b);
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
            Stmt::Goto { label } => {
                let lbl_b = self.get_label_block(label);
                self.func.blocks[self.cur_block].term = IrTerm::Jump(lbl_b);
                self.terminated = true;
                Some(())
            }
            Stmt::InlineAsm(s) if s.trim().is_empty() => Some(()),
            Stmt::InlineAsmExt {
                template,
                outputs,
                inputs,
                labels,
                ..
            } if template.trim().is_empty()
                && outputs.is_empty()
                && inputs.is_empty()
                && labels.is_empty() =>
            {
                Some(())
            }
            Stmt::Vla {
                sym,
                size,
                elem_size,
            } => {
                let sz = self.parser.const_eval_ice(size)?;
                let total = sz.saturating_mul(*elem_size as i64);
                if !(1..=4096).contains(&total) {
                    return self.reject("vla");
                }
                let pty = self.ptr_ty();
                let pv = self.func.fresh_vreg(pty);
                self.emit(Some(pv), pty, IrOp::Alloca(total as u32));
                self.alloca_locals.insert(*sym, pv);
                Some(())
            }
            Stmt::VlaScope { stmts, .. } => {
                for st in stmts {
                    self.lower_stmt(st)?;
                    if self.terminated {
                        break;
                    }
                }
                Some(())
            }
            _ => self.reject(match s {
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

    fn resolved_type_size(&self, ty: &Type) -> usize {
        fn needs_resolve(ty: &Type) -> bool {
            match ty {
                Type::Struct {
                    name: Some(_),
                    fields: None,
                    ..
                } => true,
                Type::Array(e, _) | Type::Vla(e, _) => needs_resolve(e),
                _ => false,
            }
        }
        if needs_resolve(ty) {
            crate::ast::type_size_for(self.parser.target, &self.parser.resolve_ty(ty))
        } else {
            crate::ast::type_size_for(self.parser.target, ty)
        }
    }

    fn is_int_ast_ty(ty: &Type) -> bool {
        matches!(
            ty,
            Type::I8
                | Type::U8
                | Type::I16
                | Type::U16
                | Type::I32
                | Type::U32
                | Type::I64
                | Type::U64
                | Type::I128
                | Type::U128
                | Type::Bool
        )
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
                if let Some(&pv) = self.alloca_locals.get(sym) {
                    return Some(pv);
                }
                if let Some(&(pv, ty)) = self.addr_taken_scalars.get(sym) {
                    let d = self.func.fresh_vreg(ty);
                    self.emit(Some(d), ty, IrOp::LoadPtr(ty, pv));
                    return Some(d);
                }
                if let Some(cv) = self.parser.syms[*sym].const_value {
                    let ty = IrTy::from_type(self.parser.sym_ty(*sym)).unwrap_or(IrTy::I32);
                    let d = self.func.fresh_vreg(ty);
                    self.emit(Some(d), ty, IrOp::Const(cv));
                    return Some(d);
                }
                let ty = self.ensure_local(*sym)?;
                let d = self.func.fresh_vreg(ty);
                self.emit(Some(d), ty, IrOp::LoadLocal(*sym));
                Some(d)
            }
            Expr::UnaryOp(UnOp::Deref, ptr) => {
                let parser = self.parser;
                let ptr = parser.expr_ref(*ptr);
                let pty = self.parser.expr_type(ptr);
                let elem = match &pty {
                    Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                    _ => return self.reject_v("deref"),
                };
                let ir_elem = IrTy::from_type(elem)
                    .ok_or_else(|| self.reject_v("deref_ty"))
                    .ok()?;
                let pv = self.lower_expr(ptr)?;
                let d = self.func.fresh_vreg(ir_elem);
                self.emit(Some(d), ir_elem, IrOp::LoadPtr(ir_elem, pv));
                Some(d)
            }
            Expr::Index(base, idx) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let idx = parser.expr_ref(*idx);
                let bty = self.parser.expr_type(base);
                let elem = match &bty {
                    Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                    _ => return self.reject_v("index"),
                };
                let ir_elem = IrTy::from_type(elem)
                    .ok_or_else(|| self.reject_v("index_ty"))
                    .ok()?;
                let esz = self.resolved_type_size(elem).max(1) as i64;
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
            Expr::Field(base, fname) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let bty = self.parser.expr_type(base);
                let (off, lay) = self
                    .parser
                    .find_field(&bty, fname)
                    .ok_or_else(|| self.reject_v("field"))
                    .ok()?;
                let bv = self
                    .lower_lvalue_addr(base)
                    .ok_or_else(|| self.reject_v("field"))
                    .ok()?;
                let addr = self.emit_offset(bv, off);
                if lay.bit.is_some() {
                    return self
                        .emit_bitfield_read(addr, &lay)
                        .or_else(|| self.reject_v("bitfield"));
                }
                if matches!(lay.ty, Type::Array(..)) {
                    return Some(addr);
                }
                let ir_ft = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)
                    .ok_or_else(|| self.reject_v("field_ty"))
                    .ok()?;
                let d = self.func.fresh_vreg(ir_ft);
                self.emit(Some(d), ir_ft, IrOp::LoadPtr(ir_ft, addr));
                Some(d)
            }
            Expr::PtrField(base, fname) => {
                let parser = self.parser;
                let base = parser.expr_ref(*base);
                let bty = self.parser.expr_type(base);
                let sty = match &bty {
                    Type::Ptr(s) => s.as_ref(),
                    _ => return self.reject_v("field"),
                };
                let (off, lay) = self
                    .parser
                    .find_field(sty, fname)
                    .ok_or_else(|| self.reject_v("field"))
                    .ok()?;
                let bv = self.lower_expr(base)?;
                let addr = self.emit_offset(bv, off);
                if lay.bit.is_some() {
                    return self
                        .emit_bitfield_read(addr, &lay)
                        .or_else(|| self.reject_v("bitfield"));
                }
                if matches!(lay.ty, Type::Array(..)) {
                    return Some(addr);
                }
                let ir_ft = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)
                    .ok_or_else(|| self.reject_v("field_ty"))
                    .ok()?;
                let d = self.func.fresh_vreg(ir_ft);
                self.emit(Some(d), ir_ft, IrOp::LoadPtr(ir_ft, addr));
                Some(d)
            }
            Expr::UnaryOp(UnOp::Addr, inner) => {
                let parser = self.parser;
                if let Some(addr) = self.lower_lvalue_addr(parser.expr_ref(*inner)) {
                    return Some(addr);
                }
                self.reject_v("addrof")
            }
            Expr::UnaryOp(op @ (UnOp::Neg | UnOp::Plus | UnOp::Not | UnOp::BitNot), a) => {
                let parser = self.parser;
                let a = parser.expr_ref(*a);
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
                let parser = self.parser;
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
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
                self.emit(
                    Some(sc),
                    IrTy::I32,
                    IrOp::Const(if *op == BinOp::LogAnd { 0 } else { 1 }),
                );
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
                let parser = self.parser;
                let a = parser.expr_ref(*a);
                let b = parser.expr_ref(*b);
                let aty_ast = self.parser.resolve_ty(&self.parser.expr_type(a));
                let bty_ast = self.parser.resolve_ty(&self.parser.expr_type(b));
                let av = self.lower_expr(a)?;
                let bv = self.lower_expr(b)?;
                let ptr_ty = if self.func.ptr_is_64 {
                    IrTy::U64
                } else {
                    IrTy::U32
                };
                let sptr_ty = if self.func.ptr_is_64 {
                    IrTy::I64
                } else {
                    IrTy::I32
                };
                let scale_idx = |ctx: &mut Self, idx_v: VReg, elem: &Type| -> VReg {
                    let esz = ctx.resolved_type_size(elem).max(1) as i64;
                    let iv = ctx.maybe_cast(idx_v, sptr_ty);
                    if esz == 1 {
                        ctx.maybe_cast(iv, ptr_ty)
                    } else {
                        let sc = ctx.func.fresh_vreg(sptr_ty);
                        ctx.emit(Some(sc), sptr_ty, IrOp::Const(esz));
                        let m = ctx.func.fresh_vreg(sptr_ty);
                        ctx.emit(Some(m), sptr_ty, IrOp::BinOp(BinOp::Mul, iv, sc));
                        ctx.maybe_cast(m, ptr_ty)
                    }
                };
                match op {
                    BinOp::Add => match (&aty_ast, &bty_ast) {
                        (Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _), _)
                            if Self::is_int_ast_ty(&bty_ast) =>
                        {
                            let avp = self.maybe_cast(av, ptr_ty);
                            let bvs = scale_idx(self, bv, e);
                            let d = self.func.fresh_vreg(ptr_ty);
                            self.emit(Some(d), ptr_ty, IrOp::BinOp(BinOp::Add, avp, bvs));
                            return Some(d);
                        }
                        (_, Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _))
                            if Self::is_int_ast_ty(&aty_ast) =>
                        {
                            let avs = scale_idx(self, av, e);
                            let bvp = self.maybe_cast(bv, ptr_ty);
                            let d = self.func.fresh_vreg(ptr_ty);
                            self.emit(Some(d), ptr_ty, IrOp::BinOp(BinOp::Add, avs, bvp));
                            return Some(d);
                        }
                        _ => {}
                    },
                    BinOp::Sub => match (&aty_ast, &bty_ast) {
                        (Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _), _)
                            if Self::is_int_ast_ty(&bty_ast) =>
                        {
                            let avp = self.maybe_cast(av, ptr_ty);
                            let bvs = scale_idx(self, bv, e);
                            let d = self.func.fresh_vreg(ptr_ty);
                            self.emit(Some(d), ptr_ty, IrOp::BinOp(BinOp::Sub, avp, bvs));
                            return Some(d);
                        }
                        (
                            Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _),
                            Type::Ptr(_) | Type::Array(_, _) | Type::Vla(_, _),
                        ) => {
                            let avs = self.maybe_cast(av, sptr_ty);
                            let bvs = self.maybe_cast(bv, sptr_ty);
                            let diff = self.func.fresh_vreg(sptr_ty);
                            self.emit(Some(diff), sptr_ty, IrOp::BinOp(BinOp::Sub, avs, bvs));
                            let esz = self.resolved_type_size(e).max(1) as i64;
                            if esz == 1 {
                                return Some(diff);
                            }
                            let sc = self.func.fresh_vreg(sptr_ty);
                            self.emit(Some(sc), sptr_ty, IrOp::Const(esz));
                            let q = self.func.fresh_vreg(sptr_ty);
                            self.emit(Some(q), sptr_ty, IrOp::BinOp(BinOp::Div, diff, sc));
                            return Some(q);
                        }
                        _ => {}
                    },
                    _ => {}
                }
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
                let parser = self.parser;
                let c = parser.expr_ref(*c);
                let t = parser.expr_ref(*t);
                let f = parser.expr_ref(*f);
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
                let parser = self.parser;
                let l = parser.expr_ref(*l);
                let r = parser.expr_ref(*r);
                if !matches!(l, Expr::Ident(_)) {
                    if let Expr::UnaryOp(UnOp::Deref, ptr) = l {
                        let ptr = parser.expr_ref(*ptr);
                        let pty = self.parser.expr_type(ptr);
                        let elem = match &pty {
                            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                            _ => return self.reject_v("deref_store"),
                        };
                        let ir_elem = IrTy::from_type_ptr(elem, self.func.ptr_is_64)
                            .ok_or_else(|| self.reject_v("deref_store_ty"))
                            .ok()?;
                        let pv = self.lower_expr(ptr)?;
                        let rv = self.lower_expr(r)?;
                        let val = if *op == AssignOp::Set {
                            self.maybe_bool_norm(rv, elem, ir_elem)
                        } else {
                            let old = self.func.fresh_vreg(ir_elem);
                            self.emit(Some(old), ir_elem, IrOp::LoadPtr(ir_elem, pv));
                            let bop = assign_to_binop(*op);
                            let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                ir_elem
                            } else {
                                IrTy::common(ir_elem, self.func.vreg_tys[rv])
                            };
                            let lv2 = self.maybe_cast(old, common);
                            let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                rv
                            } else {
                                self.maybe_cast(rv, common)
                            };
                            let d = self.func.fresh_vreg(common);
                            self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                            self.maybe_bool_norm(d, elem, ir_elem)
                        };
                        self.emit(None, ir_elem, IrOp::StorePtr(ir_elem, pv, val));
                        return Some(val);
                    }
                    if let Expr::Index(base, idx) = l {
                        let base = parser.expr_ref(*base);
                        let idx = parser.expr_ref(*idx);
                        let bty = self.parser.expr_type(base);
                        let elem = match &bty {
                            Type::Ptr(e) | Type::Array(e, _) => e.as_ref(),
                            _ => return self.reject_v("index_store"),
                        };
                        let ir_elem = IrTy::from_type_ptr(elem, self.func.ptr_is_64)
                            .ok_or_else(|| self.reject_v("index_store_ty"))
                            .ok()?;
                        let esz = self.resolved_type_size(elem).max(1) as i64;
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
                        let val = if *op == AssignOp::Set {
                            self.maybe_bool_norm(rv, elem, ir_elem)
                        } else {
                            let old = self.func.fresh_vreg(ir_elem);
                            self.emit(Some(old), ir_elem, IrOp::LoadPtr(ir_elem, addr));
                            let bop = assign_to_binop(*op);
                            let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                ir_elem
                            } else {
                                IrTy::common(ir_elem, self.func.vreg_tys[rv])
                            };
                            let lv2 = self.maybe_cast(old, common);
                            let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                rv
                            } else {
                                self.maybe_cast(rv, common)
                            };
                            let d = self.func.fresh_vreg(common);
                            self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                            self.maybe_bool_norm(d, elem, ir_elem)
                        };
                        self.emit(None, ir_elem, IrOp::StorePtr(ir_elem, addr, val));
                        return Some(val);
                    }
                    if let Expr::Field(base, fname) = l {
                        let base = parser.expr_ref(*base);
                        let bty = self.parser.expr_type(base);
                        let (off, lay) = self
                            .parser
                            .find_field(&bty, fname)
                            .ok_or_else(|| self.reject_v("field_store"))
                            .ok()?;
                        let bv = self
                            .lower_lvalue_addr(base)
                            .ok_or_else(|| self.reject_v("field_store"))
                            .ok()?;
                        let addr = self.emit_offset(bv, off);
                        let rv = self.lower_expr(r)?;
                        if lay.bit.is_some() {
                            let eff_rv = if *op == AssignOp::Set {
                                rv
                            } else {
                                let old = self
                                    .emit_bitfield_read(addr, &lay)
                                    .or_else(|| self.reject_v("bitfield"))?;
                                let bop = assign_to_binop(*op);
                                let common =
                                    IrTy::common(self.func.vreg_tys[old], self.func.vreg_tys[rv]);
                                let lv2 = self.maybe_cast(old, common);
                                let rv2 = self.maybe_cast(rv, common);
                                let d = self.func.fresh_vreg(common);
                                self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                                d
                            };
                            return self
                                .emit_bitfield_write(addr, &lay, eff_rv)
                                .or_else(|| self.reject_v("bitfield"));
                        }
                        let ir_ft = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)
                            .ok_or_else(|| self.reject_v("field_store_ty"))
                            .ok()?;
                        let val = if *op == AssignOp::Set {
                            self.maybe_bool_norm(rv, &lay.ty, ir_ft)
                        } else {
                            let old = self.func.fresh_vreg(ir_ft);
                            self.emit(Some(old), ir_ft, IrOp::LoadPtr(ir_ft, addr));
                            let bop = assign_to_binop(*op);
                            let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                ir_ft
                            } else {
                                IrTy::common(ir_ft, self.func.vreg_tys[rv])
                            };
                            let lv2 = self.maybe_cast(old, common);
                            let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                rv
                            } else {
                                self.maybe_cast(rv, common)
                            };
                            let d = self.func.fresh_vreg(common);
                            self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                            self.maybe_bool_norm(d, &lay.ty, ir_ft)
                        };
                        self.emit(None, ir_ft, IrOp::StorePtr(ir_ft, addr, val));
                        return Some(val);
                    }
                    if let Expr::PtrField(base, fname) = l {
                        let base = parser.expr_ref(*base);
                        let bty = self.parser.expr_type(base);
                        let sty = match &bty {
                            Type::Ptr(s) => s.as_ref(),
                            _ => return self.reject_v("field_store"),
                        };
                        let (off, lay) = self
                            .parser
                            .find_field(sty, fname)
                            .ok_or_else(|| self.reject_v("field_store"))
                            .ok()?;
                        let bv = self.lower_expr(base)?;
                        let addr = self.emit_offset(bv, off);
                        let rv = self.lower_expr(r)?;
                        if lay.bit.is_some() {
                            let eff_rv = if *op == AssignOp::Set {
                                rv
                            } else {
                                let old = self
                                    .emit_bitfield_read(addr, &lay)
                                    .or_else(|| self.reject_v("bitfield"))?;
                                let bop = assign_to_binop(*op);
                                let common =
                                    IrTy::common(self.func.vreg_tys[old], self.func.vreg_tys[rv]);
                                let lv2 = self.maybe_cast(old, common);
                                let rv2 = self.maybe_cast(rv, common);
                                let d = self.func.fresh_vreg(common);
                                self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                                d
                            };
                            return self
                                .emit_bitfield_write(addr, &lay, eff_rv)
                                .or_else(|| self.reject_v("bitfield"));
                        }
                        let ir_ft = IrTy::from_type_ptr(&lay.ty, self.func.ptr_is_64)
                            .ok_or_else(|| self.reject_v("field_store_ty"))
                            .ok()?;
                        let val = if *op == AssignOp::Set {
                            self.maybe_bool_norm(rv, &lay.ty, ir_ft)
                        } else {
                            let old = self.func.fresh_vreg(ir_ft);
                            self.emit(Some(old), ir_ft, IrOp::LoadPtr(ir_ft, addr));
                            let bop = assign_to_binop(*op);
                            let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                ir_ft
                            } else {
                                IrTy::common(ir_ft, self.func.vreg_tys[rv])
                            };
                            let lv2 = self.maybe_cast(old, common);
                            let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                                rv
                            } else {
                                self.maybe_cast(rv, common)
                            };
                            let d = self.func.fresh_vreg(common);
                            self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                            self.maybe_bool_norm(d, &lay.ty, ir_ft)
                        };
                        self.emit(None, ir_ft, IrOp::StorePtr(ir_ft, addr, val));
                        return Some(val);
                    }
                    let lty = self.parser.resolve_ty(&self.parser.expr_type(l));
                    if *op == AssignOp::Set && matches!(lty, Type::Struct { .. }) {
                        let sz = self.resolved_type_size(&lty);
                        let dst = self
                            .lower_lvalue_addr(l)
                            .ok_or_else(|| self.reject_v("struct_assign"))
                            .ok()?;
                        let src = self
                            .lower_lvalue_addr(r)
                            .ok_or_else(|| self.reject_v("struct_assign"))
                            .ok()?;
                        self.emit_copy_bytes(dst, src, sz);
                        return Some(dst);
                    }
                }
                let Expr::Ident(sym) = l else {
                    return self.reject_v("assign_lhs");
                };
                if let Some(&(pv, sty)) = self.addr_taken_scalars.get(sym) {
                    let rv = self.lower_expr(r)?;
                    let val = if *op == AssignOp::Set {
                        self.maybe_cast(rv, sty)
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
                        let lv = self.func.fresh_vreg(sty);
                        self.emit(Some(lv), sty, IrOp::LoadPtr(sty, pv));
                        let rty = self.func.vreg_tys[rv];
                        let common = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                            sty
                        } else {
                            IrTy::common(sty, rty)
                        };
                        let lv2 = self.maybe_cast(lv, common);
                        let rv2 = if matches!(bop, BinOp::Shl | BinOp::Shr) {
                            rv
                        } else {
                            self.maybe_cast(rv, common)
                        };
                        let d = self.func.fresh_vreg(common);
                        self.emit(Some(d), common, IrOp::BinOp(bop, lv2, rv2));
                        self.maybe_cast(d, sty)
                    };
                    self.emit(None, sty, IrOp::StorePtr(sty, pv, val));
                    return Some(val);
                }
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
                    let sym_ty = self.parser.resolve_ty(self.parser.sym_ty(*sym));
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
                let parser = self.parser;
                let inner = parser.expr_ref(*inner);
                if let Expr::Ident(sym) = inner {
                    if let Some(&(pv, ty)) = self.addr_taken_scalars.get(sym) {
                        let sym_ty = self.parser.resolve_ty(self.parser.sym_ty(*sym));
                        let step = if ty.is_float() {
                            if ty == IrTy::F32 {
                                f32::to_bits(1.0) as i64
                            } else {
                                f64::to_bits(1.0) as i64
                            }
                        } else if let Type::Ptr(elem) = &sym_ty {
                            let elem_resolved = self.parser.resolve_ty(elem);
                            crate::ast::type_size(&elem_resolved).max(1) as i64
                        } else {
                            1
                        };
                        let old = self.func.fresh_vreg(ty);
                        self.emit(Some(old), ty, IrOp::LoadPtr(ty, pv));
                        let one = self.func.fresh_vreg(ty);
                        self.emit(Some(one), ty, IrOp::Const(step));
                        let op = if *inc { BinOp::Add } else { BinOp::Sub };
                        let new_v = self.func.fresh_vreg(ty);
                        self.emit(Some(new_v), ty, IrOp::BinOp(op, old, one));
                        self.emit(None, ty, IrOp::StorePtr(ty, pv, new_v));
                        return Some(if *pre { new_v } else { old });
                    }
                }
                let Expr::Ident(sym) = inner else {
                    return None;
                };
                let ty = self.ensure_local(*sym)?;
                let sym_ty = self.parser.resolve_ty(self.parser.sym_ty(*sym));
                let step = if ty.is_float() {
                    if ty == IrTy::F32 {
                        f32::to_bits(1.0) as i64
                    } else {
                        f64::to_bits(1.0) as i64
                    }
                } else if let Type::Ptr(elem) = &sym_ty {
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
                let to_ast = self.parser.ty(*to).clone();
                let to_ir = IrTy::from_type_ptr(&to_ast, self.func.ptr_is_64)?;
                let parser = self.parser;
                let iv = self.lower_expr(parser.expr_ref(*inner))?;
                Some(self.maybe_bool_norm(iv, &to_ast, to_ir))
            }
            Expr::Qual(_, inner) => {
                let parser = self.parser;
                self.lower_expr(parser.expr_ref(*inner))
            }
            Expr::Call {
                callee,
                args,
                ret_buf,
            } => {
                let extra = usize::from(ret_buf.is_some());
                if args.len() + extra > 6 {
                    return None;
                }
                let parser = self.parser;
                let Expr::Ident(csym) = parser.expr_ref(*callee) else {
                    return None;
                };
                let cs = &self.parser.syms[*csym];
                let (varargs, ret_t) = match self.parser.ty(cs.ty) {
                    Type::Func { varargs, ret, .. } => (*varargs, ret.as_ref().clone()),
                    _ => return None,
                };
                let name = cs.link_name().to_string();
                if (name == "__builtin_alloca" || name == "alloca") && args.len() == 1 {
                    if let Some(sz) = self.parser.const_eval_ice(&args[0]) {
                        if (1..=4096).contains(&sz) {
                            let pty = self.ptr_ty();
                            let d = self.func.fresh_vreg(pty);
                            self.emit(Some(d), pty, IrOp::Alloca(sz as u32));
                            return Some(d);
                        }
                    }
                    return None;
                }
                if name.starts_with("__crusty_") || name.starts_with("__builtin_") {
                    return None;
                }
                let pty = self.ptr_ty();
                let mut avs = Vec::with_capacity(args.len() + extra);
                if let Some(bsym) = ret_buf {
                    let bty = self.parser.resolve_ty(self.parser.sym_ty(*bsym));
                    let sz = crate::ast::type_size_for(self.parser.target, &bty).max(1) as u32;
                    if sz > 4096 {
                        return None;
                    }
                    let bp = if let Some(&v) = self.alloca_locals.get(bsym) {
                        v
                    } else {
                        let pv = self.func.fresh_vreg(pty);
                        self.emit(Some(pv), pty, IrOp::Alloca(sz));
                        self.alloca_locals.insert(*bsym, pv);
                        pv
                    };
                    avs.push(bp);
                }
                for a in args {
                    let aty = self.parser.resolve_ty(&self.parser.expr_type(a));
                    if matches!(aty, Type::Struct { .. }) {
                        let sz = crate::ast::type_size_for(self.parser.target, &aty);
                        if sz <= 8 {
                            let ap = self.lower_lvalue_addr(a)?;
                            let v = self.func.fresh_vreg(IrTy::U64);
                            self.emit(Some(v), IrTy::U64, IrOp::LoadPtr(IrTy::U64, ap));
                            avs.push(v);
                        } else {
                            return None;
                        }
                    } else {
                        let mut av = self.lower_expr(a)?;
                        if varargs {
                            let aty = self.func.vreg_tys[av];
                            if aty == IrTy::F32 {
                                av = self.maybe_cast(av, IrTy::F64);
                            } else if matches!(aty, IrTy::I8 | IrTy::U8 | IrTy::I16 | IrTy::U16) {
                                av = self.maybe_cast(av, IrTy::I32);
                            }
                        }
                        avs.push(av);
                    }
                }
                let (ret_void, dst_ty) = if ret_buf.is_some() {
                    (false, pty)
                } else {
                    let rret = self.parser.resolve_ty(&ret_t);
                    match &rret {
                        Type::Void => (true, IrTy::I32),
                        Type::Struct { .. } => {
                            let sz = crate::ast::type_size_for(self.parser.target, &rret);
                            if sz <= 8 {
                                (false, IrTy::U64)
                            } else {
                                return None;
                            }
                        }
                        t => (false, IrTy::from_type_ptr(t, self.func.ptr_is_64)?),
                    }
                };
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
            Expr::Sizeof { .. } => {
                let sz = self.parser.const_eval(e)?;
                let d = self.func.fresh_vreg(IrTy::U64);
                self.emit(Some(d), IrTy::U64, IrOp::Const(sz));
                Some(d)
            }
            Expr::BuiltinConstP(inner) => {
                let inner = self.parser.expr_ref(*inner);
                let v = if self.parser.const_eval_ice(inner).is_some()
                    || self.parser.const_eval_f64(inner).is_some()
                {
                    1
                } else {
                    0
                };
                let d = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(d), IrTy::I32, IrOp::Const(v));
                Some(d)
            }
            Expr::Float(v) => {
                let d = self.func.fresh_vreg(IrTy::F64);
                self.emit(Some(d), IrTy::F64, IrOp::Const(f64::to_bits(*v) as i64));
                Some(d)
            }
            Expr::VaEnd(ap) => {
                let _ = self.lower_expr(self.parser.expr_ref(*ap))?;
                let d = self.func.fresh_vreg(IrTy::I32);
                self.emit(Some(d), IrTy::I32, IrOp::Const(0));
                Some(d)
            }
            Expr::StmtExpr { stmts, value } => {
                for st in stmts {
                    self.lower_stmt(st)?;
                    if self.terminated {
                        return self.reject_v("stmt_expr_term");
                    }
                }
                self.lower_expr(self.parser.expr_ref(*value))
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

fn cast_int_const(va: i64, to: IrTy) -> i64 {
    match to {
        IrTy::I8 => (va as i8) as i64,
        IrTy::U8 => (va as u8) as i64,
        IrTy::I16 => (va as i16) as i64,
        IrTy::U16 => (va as u16) as i64,
        IrTy::I32 => (va as i32) as i64,
        IrTy::U32 => (va as u32) as i64,
        IrTy::I64 | IrTy::U64 => va,
        IrTy::F32 | IrTy::F64 => va,
    }
}

fn find_vreg_int_const(f: &IrFunc, target: VReg) -> Option<i64> {
    if f.vreg_tys.get(target).is_some_and(|t| t.is_float()) {
        return None;
    }
    let mut cur = target;
    for _ in 0..4 {
        let mut found: Option<&IrOp> = None;
        for blk in &f.blocks {
            for inst in &blk.insts {
                if inst.dst == Some(cur) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(&inst.op);
                }
            }
        }
        match found? {
            IrOp::Const(c) => return Some(*c),
            IrOp::Copy(src) => cur = *src,
            IrOp::Cast(to, src) if !to.is_float() && !f.vreg_tys[*src].is_float() => {
                let va = find_vreg_int_const(f, *src)?;
                return Some(cast_int_const(va, *to));
            }
            _ => return None,
        }
    }
    None
}

/// Inline small IR functions from `pool` at direct `IrOp::Call` sites.
/// Uses an aggressive budget suitable for cross-TU LTO inlining.
/// Returns `true` if at least one call site was inlined.
pub fn inline_ir_calls(f: &mut IrFunc, pool: &HashMap<String, IrFunc>) -> bool {
    inline_ir_calls_with_budget(f, pool, 64)
}

pub fn inline_ir_calls_with_budget(
    f: &mut IrFunc,
    pool: &HashMap<String, IrFunc>,
    max_callee_insts: usize,
) -> bool {
    if pool.is_empty() || f.blocks.is_empty() {
        return false;
    }
    let mut total_insts: usize = f.blocks.iter().map(|b| b.insts.len()).sum();
    let max_inlines = if max_callee_insts >= 64 { 24 } else { 16 };
    let max_total_insts = if max_callee_insts >= 64 { 1200 } else { 900 };
    let mut next_sym: SymId = f
        .locals
        .iter()
        .chain(f.params.iter())
        .chain(f.sym_tys.keys())
        .copied()
        .max()
        .unwrap_or(0)
        + 1;
    let mut inlined_any = false;
    let mut inlined_count = 0usize;

    let mut bi = 0usize;
    while bi < f.blocks.len() && inlined_count < max_inlines && total_insts <= max_total_insts {
        let in_loop = f.loops.iter().any(|&(pre, hdr)| bi >= hdr && bi <= pre)
            || match f.blocks[bi].term {
                IrTerm::Jump(t) => t <= bi,
                IrTerm::Branch(_, t, e) => t <= bi || e <= bi,
                _ => false,
            };
        let mut call_idx: Option<usize> = None;
        for (idx, inst) in f.blocks[bi].insts.iter().enumerate() {
            if let IrOp::Call {
                name,
                args,
                varargs: false,
                ..
            } = &inst.op
            {
                if name != &f.name {
                    if let Some(callee) = pool.get(name) {
                        let callee_insts: usize =
                            callee.blocks.iter().map(|cb| cb.insts.len()).sum();
                        let const_args = args
                            .iter()
                            .filter(|&&a| find_vreg_int_const(f, a).is_some())
                            .count();
                        let const_bonus = const_args.saturating_mul(12);
                        let base_budget = max_callee_insts.saturating_add(const_bonus);
                        let effective_budget = if in_loop {
                            base_budget.saturating_mul(2).min(128)
                        } else {
                            base_budget.min(96)
                        };
                        if callee_insts <= effective_budget
                            && args.len() == callee.params.len()
                            && !callee.blocks.is_empty()
                            && callee.blocks.iter().all(|cb| {
                                !cb.insts.iter().any(|ci| {
                                    matches!(&ci.op, IrOp::Call { name: cn, .. } if cn == &f.name || cn == name)
                                })
                            })
                        {
                            call_idx = Some(idx);
                            break;
                        }
                    }
                }
            }
        }
        let Some(idx) = call_idx else {
            bi += 1;
            continue;
        };

        let call_inst = f.blocks[bi].insts[idx].clone();
        let IrOp::Call { name, args, .. } = call_inst.op else {
            unreachable!();
        };
        let callee = &pool[&name];
        let call_dst = call_inst.dst;

        // Precompute integer constant arguments for read-only parameter specialization.
        let mut const_param_vregs: HashMap<SymId, VReg> = HashMap::new();
        let mut const_param_inits: Vec<(VReg, IrTy, i64)> = Vec::new();
        for (pi, &param_sym) in callee.params.iter().enumerate() {
            let p_ty = callee
                .sym_tys
                .get(&param_sym)
                .copied()
                .unwrap_or(f.vreg_tys[args[pi]]);
            if p_ty.is_float() {
                continue;
            }
            let mutated = callee.blocks.iter().any(|cb| {
                cb.insts
                    .iter()
                    .any(|ci| matches!(ci.op, IrOp::StoreLocal(s, _) if s == param_sym))
            });
            if !mutated {
                if let Some(cval) = find_vreg_int_const(f, args[pi]) {
                    let cv = f.fresh_vreg(p_ty);
                    let casted = cast_int_const(cval, p_ty);
                    const_param_vregs.insert(param_sym, cv);
                    const_param_inits.push((cv, p_ty, casted));
                }
            }
        }

        let post_insts = f.blocks[bi].insts.split_off(idx + 1);
        f.blocks[bi].insts.pop(); // remove Call itself
        let post_term = std::mem::replace(&mut f.blocks[bi].term, IrTerm::Unreachable);

        let vreg_base = f.vreg_tys.len();
        f.vreg_tys.extend(callee.vreg_tys.iter().copied());
        let mut sym_map: HashMap<SymId, SymId> = HashMap::new();
        for (&old_sym, &ty) in &callee.sym_tys {
            if const_param_vregs.contains_key(&old_sym) {
                continue;
            }
            let ns = next_sym;
            next_sym += 1;
            sym_map.insert(old_sym, ns);
            f.locals.push(ns);
            f.sym_tys.insert(ns, ty);
        }

        let block_base = f.blocks.len();
        let cont_id = block_base + callee.blocks.len();
        f.blocks[bi].term = IrTerm::Jump(block_base);

        // Emit specialized constant defs + remaining parameter stores at start of entry block.
        let mut entry_prefix = Vec::with_capacity(args.len() + const_param_inits.len());
        for (cv, p_ty, cval) in const_param_inits {
            entry_prefix.push(IrInst {
                dst: Some(cv),
                ty: p_ty,
                op: IrOp::Const(cval),
            });
        }
        for (pi, &param_sym) in callee.params.iter().enumerate() {
            if const_param_vregs.contains_key(&param_sym) {
                continue;
            }
            if let Some(&new_sym) = sym_map.get(&param_sym) {
                let p_ty = callee
                    .sym_tys
                    .get(&param_sym)
                    .copied()
                    .unwrap_or(f.vreg_tys[args[pi]]);
                let mut av = args[pi];
                if f.vreg_tys[av] != p_ty {
                    let cast_v = f.fresh_vreg(p_ty);
                    entry_prefix.push(IrInst {
                        dst: Some(cast_v),
                        ty: p_ty,
                        op: IrOp::Cast(p_ty, av),
                    });
                    av = cast_v;
                }
                entry_prefix.push(IrInst {
                    dst: None,
                    ty: p_ty,
                    op: IrOp::StoreLocal(new_sym, av),
                });
            }
        }

        let remap_op = |op: &IrOp| -> IrOp {
            match op {
                IrOp::Const(c) => IrOp::Const(*c),
                IrOp::Str(b) => IrOp::Str(b.clone()),
                IrOp::Copy(v) => IrOp::Copy(v + vreg_base),
                IrOp::BinOp(o, a, b) => IrOp::BinOp(*o, a + vreg_base, b + vreg_base),
                IrOp::UnaryOp(o, a) => IrOp::UnaryOp(*o, a + vreg_base),
                IrOp::Cast(t, a) => IrOp::Cast(*t, a + vreg_base),
                IrOp::LoadLocal(s) => {
                    if let Some(&cv) = const_param_vregs.get(s) {
                        IrOp::Copy(cv)
                    } else {
                        IrOp::LoadLocal(sym_map.get(s).copied().unwrap_or(*s))
                    }
                }
                IrOp::StoreLocal(s, v) => {
                    IrOp::StoreLocal(sym_map.get(s).copied().unwrap_or(*s), v + vreg_base)
                }
                IrOp::LoadPtr(t, p) => IrOp::LoadPtr(*t, p + vreg_base),
                IrOp::StorePtr(t, p, v) => IrOp::StorePtr(*t, p + vreg_base, v + vreg_base),
                IrOp::Phi(edges) => IrOp::Phi(
                    edges
                        .iter()
                        .map(|&(eb, ev)| (eb + block_base, ev + vreg_base))
                        .collect(),
                ),
                IrOp::Select(c, t, e) => IrOp::Select(c + vreg_base, t + vreg_base, e + vreg_base),
                IrOp::Alloca(sz) => IrOp::Alloca(*sz),
                IrOp::Call {
                    name,
                    args,
                    varargs,
                    ret_void,
                } => IrOp::Call {
                    name: name.clone(),
                    args: args.iter().map(|&a| a + vreg_base).collect(),
                    varargs: *varargs,
                    ret_void: *ret_void,
                },
            }
        };

        for (ci, cb) in callee.blocks.iter().enumerate() {
            let mut insts = if ci == 0 {
                std::mem::take(&mut entry_prefix)
            } else {
                Vec::new()
            };
            for inst in &cb.insts {
                insts.push(IrInst {
                    dst: inst.dst.map(|d| d + vreg_base),
                    ty: inst.ty,
                    op: remap_op(&inst.op),
                });
            }
            let term = match cb.term {
                IrTerm::Jump(t) => IrTerm::Jump(t + block_base),
                IrTerm::Branch(c, t, e) => {
                    IrTerm::Branch(c + vreg_base, t + block_base, e + block_base)
                }
                IrTerm::Return(rv) => {
                    if let (Some(dst), Some(r)) = (call_dst, rv) {
                        let rv_mapped = r + vreg_base;
                        let dst_ty = f.vreg_tys[dst];
                        let src_op = if f.vreg_tys[rv_mapped] != dst_ty {
                            IrOp::Cast(dst_ty, rv_mapped)
                        } else {
                            IrOp::Copy(rv_mapped)
                        };
                        insts.push(IrInst {
                            dst: Some(dst),
                            ty: dst_ty,
                            op: src_op,
                        });
                    }
                    IrTerm::Jump(cont_id)
                }
                IrTerm::Unreachable => IrTerm::Unreachable,
            };
            total_insts += insts.len();
            f.blocks.push(BasicBlock {
                id: block_base + ci,
                insts,
                term,
            });
        }
        for &(pre, hdr) in &callee.loops {
            f.loops.push((pre + block_base, hdr + block_base));
        }
        if callee.has_calls {
            f.has_calls = true;
        }
        f.blocks.push(BasicBlock {
            id: cont_id,
            insts: post_insts,
            term: post_term,
        });
        inlined_any = true;
        inlined_count += 1;
        // Re-scan continuation block `cont_id` (will be visited as `bi` advances),
        // or advance `bi` if `bi` no longer has calls.
        bi += 1;
    }
    if inlined_any {
        reorder_blocks_rpo(f);
    }
    inlined_any
}

/// Reorder `f.blocks` into Reverse Postorder (RPO) from block 0, remapping
/// block IDs in `term`, `Phi` edges, and `f.loops` so linear-scan liveness
/// and `t <= bi` backedge detection stay accurate after block splitting/inlining.
pub fn reorder_blocks_rpo(f: &mut IrFunc) {
    let n = f.blocks.len();
    if n <= 1 {
        return;
    }
    let (_, rpo, _) = compute_rpo_and_doms(f);
    if rpo.len() == n && rpo.iter().enumerate().all(|(i, &b)| i == b) {
        return;
    }
    let mut old_to_new = vec![usize::MAX; n];
    for (new_id, &old_id) in rpo.iter().enumerate() {
        old_to_new[old_id] = new_id;
    }
    let mut new_blocks = Vec::with_capacity(rpo.len());
    for (new_id, &old_id) in rpo.iter().enumerate() {
        let mut blk = f.blocks[old_id].clone();
        blk.id = new_id;
        for inst in &mut blk.insts {
            if let IrOp::Phi(edges) = &mut inst.op {
                edges.retain(|&(eb, _)| eb < n && old_to_new[eb] != usize::MAX);
                for (eb, _) in edges.iter_mut() {
                    *eb = old_to_new[*eb];
                }
            }
        }
        blk.term = match blk.term {
            IrTerm::Jump(t) if t < n && old_to_new[t] != usize::MAX => IrTerm::Jump(old_to_new[t]),
            IrTerm::Branch(c, t, e) => {
                let nt = if t < n && old_to_new[t] != usize::MAX {
                    old_to_new[t]
                } else {
                    0
                };
                let ne = if e < n && old_to_new[e] != usize::MAX {
                    old_to_new[e]
                } else {
                    0
                };
                IrTerm::Branch(c, nt, ne)
            }
            IrTerm::Return(v) => IrTerm::Return(v),
            _ => IrTerm::Unreachable,
        };
        new_blocks.push(blk);
    }
    f.blocks = new_blocks;
    f.loops.retain(|&(pre, hdr)| {
        pre < n && hdr < n && old_to_new[pre] != usize::MAX && old_to_new[hdr] != usize::MAX
    });
    for (pre, hdr) in &mut f.loops {
        *pre = old_to_new[*pre];
        *hdr = old_to_new[*hdr];
    }
}

pub fn has_alloca(f: &IrFunc) -> bool {
    f.blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Alloca(_))))
}

pub fn has_float(f: &IrFunc) -> bool {
    f.ret_ty.is_some_and(|t| t.is_float())
        || f.sym_tys.values().any(|t| t.is_float())
        || f.vreg_tys.iter().any(|t| t.is_float())
}

pub fn optimize_ir(f: &mut IrFunc) {
    reorder_blocks_rpo(f);
    sroa_pass(f);
    mem2reg_ssa(f);
    for _ in 0..3 {
        mem2reg_local(f);
        copy_and_const_prop(f);
        if_convert_select(f);
        prune_unreachable_blocks(f);
        strength_reduce(f);
        gvn(f);
        cse(f);
        licm(f);
        dse(f);
        dce(f);
    }
    eliminate_phis(f);
    prune_unreachable_blocks(f);
    reorder_blocks_rpo(f);
}

/// Scalar Replacement of Aggregates (SROA): splits non-escaping `IrOp::Alloca`
/// allocations whose address only flows into constant-offset `LoadPtr`/`StorePtr`
/// into scalar locals (`LoadLocal`/`StoreLocal`), enabling `mem2reg_ssa` to promote
/// struct fields and small fixed-index arrays into SSA registers.
pub fn sroa_pass(f: &mut IrFunc) {
    let mut allocas: HashMap<VReg, u32> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let (Some(d), IrOp::Alloca(sz)) = (inst.dst, &inst.op) {
                allocas.insert(d, *sz);
            }
        }
    }
    if allocas.is_empty() {
        return;
    }
    // Map derived pointers: vreg -> (base_alloca, byte_offset)
    let mut ptr_map: HashMap<VReg, (VReg, i64)> = HashMap::new();
    for &a in allocas.keys() {
        ptr_map.insert(a, (a, 0));
    }
    let mut consts: HashMap<VReg, i64> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Const(v) => {
                    if let Some(d) = inst.dst {
                        consts.insert(d, *v);
                    }
                }
                IrOp::Copy(s) | IrOp::Cast(_, s) => {
                    if let (Some(d), Some(&base)) = (inst.dst, ptr_map.get(s)) {
                        ptr_map.insert(d, base);
                    }
                }
                IrOp::BinOp(BinOp::Add, a, b) => {
                    if let Some(d) = inst.dst {
                        if let (Some(&(base, off)), Some(&c)) = (ptr_map.get(a), consts.get(b)) {
                            ptr_map.insert(d, (base, off + c));
                        } else if let (Some(&c), Some(&(base, off))) =
                            (consts.get(a), ptr_map.get(b))
                        {
                            ptr_map.insert(d, (base, off + c));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Check which allocas never escape and have uniform non-overlapping scalar accesses per offset.
    let mut bad: HashSet<VReg> = HashSet::new();
    let mut slot_tys: HashMap<(VReg, i64), IrTy> = HashMap::new();
    let mut slot_ranges: HashMap<VReg, Vec<(i64, i64)>> = HashMap::new();
    let ir_bytes = |t: IrTy| -> i64 {
        match t {
            IrTy::I8 | IrTy::U8 => 1,
            IrTy::I16 | IrTy::U16 => 2,
            IrTy::I32 | IrTy::U32 | IrTy::F32 => 4,
            IrTy::I64 | IrTy::U64 | IrTy::F64 => 8,
        }
    };
    let check_access = |base: VReg,
                        off: i64,
                        ty: IrTy,
                        slot_tys: &mut HashMap<(VReg, i64), IrTy>,
                        slot_ranges: &mut HashMap<VReg, Vec<(i64, i64)>>,
                        bad: &mut HashSet<VReg>| {
        if off < 0 {
            bad.insert(base);
            return;
        }
        let end = off + ir_bytes(ty);
        let prev = slot_tys.entry((base, off)).or_insert(ty);
        if *prev != ty {
            bad.insert(base);
            return;
        }
        let ranges = slot_ranges.entry(base).or_default();
        for &(s, e) in ranges.iter() {
            if s != off && e != end && off < e && s < end {
                bad.insert(base);
                return;
            }
            if (s == off) != (e == end) {
                bad.insert(base);
                return;
            }
        }
        if !ranges.contains(&(off, end)) {
            ranges.push((off, end));
        }
    };
    let mark_bad = |v: VReg, ptr_map: &HashMap<VReg, (VReg, i64)>, bad: &mut HashSet<VReg>| {
        if let Some(&(base, _)) = ptr_map.get(&v) {
            bad.insert(base);
        }
    };
    for blk in &f.blocks {
        for inst in &blk.insts {
            match &inst.op {
                IrOp::Alloca(_) | IrOp::Const(_) => {}
                IrOp::Copy(s) | IrOp::Cast(_, s) => {
                    if let Some(d) = inst.dst {
                        if ptr_map.contains_key(s) && !ptr_map.contains_key(&d) {
                            mark_bad(*s, &ptr_map, &mut bad);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    let ok_add = *op == BinOp::Add
                        && ((ptr_map.contains_key(a) && consts.contains_key(b))
                            || (ptr_map.contains_key(b) && consts.contains_key(a)));
                    if !ok_add {
                        mark_bad(*a, &ptr_map, &mut bad);
                        mark_bad(*b, &ptr_map, &mut bad);
                    }
                }
                IrOp::LoadPtr(ty, p) => {
                    if let Some(&(base, off)) = ptr_map.get(p) {
                        check_access(base, off, *ty, &mut slot_tys, &mut slot_ranges, &mut bad);
                    }
                }
                IrOp::StorePtr(ty, p, v) => {
                    mark_bad(*v, &ptr_map, &mut bad);
                    if let Some(&(base, off)) = ptr_map.get(p) {
                        check_access(base, off, *ty, &mut slot_tys, &mut slot_ranges, &mut bad);
                    }
                }
                IrOp::Select(_, t, e) => {
                    mark_bad(*t, &ptr_map, &mut bad);
                    mark_bad(*e, &ptr_map, &mut bad);
                }
                IrOp::UnaryOp(_, a) | IrOp::StoreLocal(_, a) => mark_bad(*a, &ptr_map, &mut bad),
                IrOp::Phi(edges) => {
                    for &(_, v) in edges {
                        mark_bad(v, &ptr_map, &mut bad);
                    }
                }
                IrOp::Call { args, .. } => {
                    for &a in args {
                        mark_bad(a, &ptr_map, &mut bad);
                    }
                }
                IrOp::Str(_) | IrOp::LoadLocal(_) => {}
            }
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => mark_bad(c, &ptr_map, &mut bad),
            _ => {}
        }
    }
    let mut slot_syms: HashMap<(VReg, i64), SymId> = HashMap::new();
    let mut next_id = f.locals.iter().copied().max().unwrap_or(0).max(0x4000_0000) + 1;
    for (&(base, off), &ty) in &slot_tys {
        if !bad.contains(&base) {
            let sym = next_id;
            next_id += 1;
            f.locals.push(sym);
            f.sym_tys.insert(sym, ty);
            slot_syms.insert((base, off), sym);
        }
    }
    if slot_syms.is_empty() {
        return;
    }
    for blk in &mut f.blocks {
        for inst in &mut blk.insts {
            match inst.op {
                IrOp::LoadPtr(_, p) => {
                    if let Some(&(base, off)) = ptr_map.get(&p) {
                        if let Some(&sym) = slot_syms.get(&(base, off)) {
                            inst.op = IrOp::LoadLocal(sym);
                        }
                    }
                }
                IrOp::StorePtr(_, p, v) => {
                    if let Some(&(base, off)) = ptr_map.get(&p) {
                        if let Some(&sym) = slot_syms.get(&(base, off)) {
                            inst.op = IrOp::StoreLocal(sym, v);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// If-conversion: turns simple diamond `Branch(cond, then_b, else_b)` feeding
/// a `Phi` in `join_b` with pure `then_b`/`else_b` blocks into `IrOp::Select` (`cmov`/`csel`).
pub fn if_convert_select(f: &mut IrFunc) {
    let n = f.blocks.len();
    let mut pred_count = vec![0usize; n];
    for blk in &f.blocks {
        match blk.term {
            IrTerm::Jump(t) if t < n => pred_count[t] += 1,
            IrTerm::Branch(_, t, e) => {
                if t < n {
                    pred_count[t] += 1;
                }
                if e < n {
                    pred_count[e] += 1;
                }
            }
            _ => {}
        }
    }
    let is_pure_block = |blk: &BasicBlock| -> bool {
        blk.insts.len() <= 3
            && blk.insts.iter().all(|i| match &i.op {
                IrOp::BinOp(op, _, _) => !matches!(op, BinOp::Div | BinOp::Mod),
                IrOp::Const(_)
                | IrOp::Copy(_)
                | IrOp::UnaryOp(..)
                | IrOp::Cast(..)
                | IrOp::Select(..) => true,
                _ => false,
            })
    };
    for bi in 0..n {
        let (cond, tb, eb) = match f.blocks[bi].term {
            IrTerm::Branch(c, t, e) if t != e && t < n && e < n => (c, t, e),
            _ => continue,
        };
        if tb == bi || eb == bi || pred_count[tb] != 1 || pred_count[eb] != 1 {
            continue;
        }
        let join_b = match (&f.blocks[tb].term, &f.blocks[eb].term) {
            (IrTerm::Jump(j1), IrTerm::Jump(j2)) if j1 == j2 && *j1 < n && *j1 != bi => *j1,
            _ => continue,
        };
        if pred_count[join_b] != 2 || !is_pure_block(&f.blocks[tb]) || !is_pure_block(&f.blocks[eb])
        {
            continue;
        }
        let has_phi = f.blocks[join_b]
            .insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Phi(_)));
        if !has_phi {
            continue;
        }
        let t_insts = std::mem::take(&mut f.blocks[tb].insts);
        let e_insts = std::mem::take(&mut f.blocks[eb].insts);
        f.blocks[bi].insts.extend(t_insts);
        f.blocks[bi].insts.extend(e_insts);
        f.blocks[bi].term = IrTerm::Jump(join_b);
        f.blocks[tb].term = IrTerm::Unreachable;
        f.blocks[eb].term = IrTerm::Unreachable;
        for inst in &mut f.blocks[join_b].insts {
            if let IrOp::Phi(edges) = &inst.op {
                let tv = edges.iter().find(|&&(b, _)| b == tb).map(|&(_, v)| v);
                let fv = edges.iter().find(|&&(b, _)| b == eb).map(|&(_, v)| v);
                if let (Some(tval), Some(fval)) = (tv, fv) {
                    inst.op = IrOp::Select(cond, tval, fval);
                }
            }
        }
    }
}

/// Full SSA promotion (`mem2reg`) using Cooper-Harvey-Kennedy dominance
/// frontiers: promotes non-parameter IR locals across branches and loops
/// into `VReg`s with `IrOp::Phi`.
pub fn mem2reg_ssa(f: &mut IrFunc) {
    let n = f.blocks.len();
    if n == 0 {
        return;
    }
    let param_set: HashSet<SymId> = f.params.iter().copied().collect();
    let mut has_store: HashSet<SymId> = HashSet::new();
    let mut sym_ty_ok: HashMap<SymId, Option<IrTy>> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            match inst.op {
                IrOp::StoreLocal(sym, _) if !param_set.contains(&sym) => {
                    has_store.insert(sym);
                    let entry = sym_ty_ok.entry(sym).or_insert(Some(inst.ty));
                    if *entry != Some(inst.ty) {
                        *entry = None;
                    }
                }
                IrOp::LoadLocal(sym) if !param_set.contains(&sym) => {
                    let entry = sym_ty_ok.entry(sym).or_insert(Some(inst.ty));
                    if *entry != Some(inst.ty) {
                        *entry = None;
                    }
                }
                _ => {}
            }
        }
    }
    let promotable: HashSet<SymId> = has_store
        .into_iter()
        .filter(|s| sym_ty_ok.get(s).copied().flatten().is_some())
        .collect();
    if promotable.is_empty() {
        return;
    }

    let (preds, rpo, idom) = compute_rpo_and_doms(f);
    let mut rpo_rank = vec![usize::MAX; n];
    for (idx, &b) in rpo.iter().enumerate() {
        rpo_rank[b] = idx;
    }
    let mut dom_children = vec![Vec::new(); n];
    for &b in rpo.iter().skip(1) {
        if let Some(p) = idom[b] {
            if p != b {
                dom_children[p].push(b);
            }
        }
    }

    // Dominance frontier DF[b].
    let mut df: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &b in &rpo {
        if preds[b].len() < 2 {
            continue;
        }
        let Some(ib) = idom[b] else { continue };
        for &p in &preds[b] {
            if idom[p].is_none() {
                continue;
            }
            let mut runner = p;
            while runner != ib {
                if !df[runner].contains(&b) {
                    df[runner].push(b);
                }
                let Some(next) = idom[runner] else { break };
                if next == runner {
                    break;
                }
                runner = next;
            }
        }
    }

    // Collect definition blocks per promotable symbol.
    let mut def_blocks: HashMap<SymId, Vec<usize>> = HashMap::new();
    for &b in &rpo {
        for inst in &f.blocks[b].insts {
            if let IrOp::StoreLocal(sym, _) = inst.op {
                if promotable.contains(&sym) {
                    let v = def_blocks.entry(sym).or_default();
                    if v.last().copied() != Some(b) {
                        v.push(b);
                    }
                }
            }
        }
    }

    // Place Phi nodes iteratively at dominance frontiers.
    // phi_syms[b] maps phi instruction index (at front of b) -> SymId.
    let mut phi_syms: Vec<Vec<SymId>> = vec![Vec::new(); n];
    for (&sym, defs) in &def_blocks {
        let ty = sym_ty_ok[&sym].unwrap();
        let mut has_phi = vec![false; n];
        let mut in_work = vec![false; n];
        let mut work = Vec::new();
        for &db in defs {
            in_work[db] = true;
            work.push(db);
        }
        while let Some(b) = work.pop() {
            for &y in &df[b] {
                if !has_phi[y] {
                    has_phi[y] = true;
                    let pv = f.fresh_vreg(ty);
                    let pos = phi_syms[y].len();
                    f.blocks[y].insts.insert(
                        pos,
                        IrInst {
                            dst: Some(pv),
                            ty,
                            op: IrOp::Phi(Vec::new()),
                        },
                    );
                    phi_syms[y].push(sym);
                    if !in_work[y] {
                        in_work[y] = true;
                        work.push(y);
                    }
                }
            }
        }
    }

    // Rename along the dominator tree.
    let mut stacks: HashMap<SymId, Vec<VReg>> = HashMap::new();
    let mut drop_insts: Vec<Vec<bool>> = f
        .blocks
        .iter()
        .map(|b| vec![false; b.insts.len()])
        .collect();
    let mut undef_zero: HashMap<IrTy, VReg> = HashMap::new();
    let mut zero_inits: Vec<IrInst> = Vec::new();

    fn get_zero(
        ty: IrTy,
        f: &mut IrFunc,
        undef_zero: &mut HashMap<IrTy, VReg>,
        zero_inits: &mut Vec<IrInst>,
    ) -> VReg {
        if let Some(&zv) = undef_zero.get(&ty) {
            return zv;
        }
        let zv = f.fresh_vreg(ty);
        undef_zero.insert(ty, zv);
        zero_inits.push(IrInst {
            dst: Some(zv),
            ty,
            op: IrOp::Const(0),
        });
        zv
    }

    fn rename(
        b: usize,
        f: &mut IrFunc,
        dom_children: &[Vec<usize>],
        phi_syms: &[Vec<SymId>],
        promotable: &HashSet<SymId>,
        stacks: &mut HashMap<SymId, Vec<VReg>>,
        drop_insts: &mut [Vec<bool>],
        undef_zero: &mut HashMap<IrTy, VReg>,
        zero_inits: &mut Vec<IrInst>,
    ) {
        let mut pushed: Vec<SymId> = Vec::new();
        let n_phis = phi_syms[b].len();
        for idx in 0..n_phis {
            let sym = phi_syms[b][idx];
            if let Some(d) = f.blocks[b].insts[idx].dst {
                stacks.entry(sym).or_default().push(d);
                pushed.push(sym);
            }
        }
        for idx in n_phis..f.blocks[b].insts.len() {
            let op = f.blocks[b].insts[idx].op.clone();
            let ty = f.blocks[b].insts[idx].ty;
            match op {
                IrOp::StoreLocal(sym, v) if promotable.contains(&sym) => {
                    stacks.entry(sym).or_default().push(v);
                    pushed.push(sym);
                    drop_insts[b][idx] = true;
                }
                IrOp::LoadLocal(sym) if promotable.contains(&sym) => {
                    let src = match stacks.get(&sym).and_then(|s| s.last().copied()) {
                        Some(v) => v,
                        None => get_zero(ty, f, undef_zero, zero_inits),
                    };
                    f.blocks[b].insts[idx].op = IrOp::Copy(src);
                }
                _ => {}
            }
        }
        let succs: Vec<usize> = match f.blocks[b].term {
            IrTerm::Jump(t) if t < f.blocks.len() => vec![t],
            IrTerm::Branch(_, t, e) => {
                let mut v = Vec::new();
                if t < f.blocks.len() {
                    v.push(t);
                }
                if e < f.blocks.len() && e != t {
                    v.push(e);
                }
                v
            }
            _ => Vec::new(),
        };
        for s in succs {
            for idx in 0..phi_syms[s].len() {
                let sym = phi_syms[s][idx];
                let ty = f.blocks[s].insts[idx].ty;
                let val = match stacks.get(&sym).and_then(|st| st.last().copied()) {
                    Some(v) => v,
                    None => get_zero(ty, f, undef_zero, zero_inits),
                };
                if let IrOp::Phi(ref mut edges) = f.blocks[s].insts[idx].op {
                    edges.push((b, val));
                }
            }
        }
        for &child in &dom_children[b] {
            rename(
                child,
                f,
                dom_children,
                phi_syms,
                promotable,
                stacks,
                drop_insts,
                undef_zero,
                zero_inits,
            );
        }
        for sym in pushed {
            if let Some(st) = stacks.get_mut(&sym) {
                st.pop();
            }
        }
    }

    rename(
        0,
        f,
        &dom_children,
        &phi_syms,
        &promotable,
        &mut stacks,
        &mut drop_insts,
        &mut undef_zero,
        &mut zero_inits,
    );

    for b in 0..n {
        let mut idx = 0;
        f.blocks[b].insts.retain(|_| {
            let keep = !drop_insts[b][idx];
            idx += 1;
            keep
        });
    }
    if !zero_inits.is_empty() {
        zero_inits.append(&mut f.blocks[0].insts);
        f.blocks[0].insts = zero_inits;
    }
}

/// Out-of-SSA conversion: splits critical edges where needed and lowers
/// `IrOp::Phi` nodes into parallel `Copy` sequences at predecessor ends.
pub fn eliminate_phis(f: &mut IrFunc) {
    let has_any = f
        .blocks
        .iter()
        .any(|b| b.insts.iter().any(|i| matches!(i.op, IrOp::Phi(_))));
    if !has_any {
        return;
    }

    // Step 1: Split critical edges (predecessor with >1 distinct successors -> block with Phis).
    let orig_n = f.blocks.len();
    for target in 0..orig_n {
        let has_phi = f.blocks[target]
            .insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Phi(_)));
        if !has_phi {
            continue;
        }
        let mut crit_preds: Vec<usize> = Vec::new();
        for inst in &f.blocks[target].insts {
            if let IrOp::Phi(edges) = &inst.op {
                for &(p, _) in edges {
                    if p < f.blocks.len() && !crit_preds.contains(&p) {
                        if let IrTerm::Branch(_, t, e) = f.blocks[p].term {
                            if t != e {
                                crit_preds.push(p);
                            }
                        }
                    }
                }
            }
        }
        for p in crit_preds {
            let mid_id = f.blocks.len();
            f.blocks.push(BasicBlock {
                id: mid_id,
                insts: Vec::new(),
                term: IrTerm::Jump(target),
            });
            if let IrTerm::Branch(_, ref mut t, ref mut e) = f.blocks[p].term {
                if *t == target {
                    *t = mid_id;
                }
                if *e == target {
                    *e = mid_id;
                }
            }
            for inst in &mut f.blocks[target].insts {
                if let IrOp::Phi(edges) = &mut inst.op {
                    for (ep, _) in edges.iter_mut() {
                        if *ep == p {
                            *ep = mid_id;
                        }
                    }
                }
            }
        }
    }

    // Step 2: Emit parallel copies into each predecessor and remove Phi nodes.
    let n = f.blocks.len();
    let mut copies_by_pred: Vec<Vec<(VReg, VReg, IrTy)>> = vec![Vec::new(); n];
    for b in 0..n {
        for inst in &f.blocks[b].insts {
            if let IrOp::Phi(edges) = &inst.op {
                if let Some(dst) = inst.dst {
                    for &(pred, src) in edges {
                        if pred < n && dst != src {
                            copies_by_pred[pred].push((dst, src, inst.ty));
                        }
                    }
                }
            }
        }
        f.blocks[b].insts.retain(|i| !matches!(i.op, IrOp::Phi(_)));
    }

    for pred in 0..n {
        let pairs = &copies_by_pred[pred];
        if pairs.is_empty() {
            continue;
        }
        let mut need_tmp = false;
        for (i, (dst_i, _, _)) in pairs.iter().enumerate() {
            if pairs[i + 1..].iter().any(|(_, src_j, _)| src_j == dst_i) {
                need_tmp = true;
                break;
            }
        }
        if !need_tmp {
            for &(dst, src, ty) in pairs {
                f.blocks[pred].insts.push(IrInst {
                    dst: Some(dst),
                    ty,
                    op: IrOp::Copy(src),
                });
            }
        } else {
            let mut tmps = Vec::with_capacity(pairs.len());
            for &(dst, src, ty) in pairs {
                let t = f.fresh_vreg(ty);
                f.blocks[pred].insts.push(IrInst {
                    dst: Some(t),
                    ty,
                    op: IrOp::Copy(src),
                });
                tmps.push((dst, t, ty));
            }
            for (dst, t, ty) in tmps {
                f.blocks[pred].insts.push(IrInst {
                    dst: Some(dst),
                    ty,
                    op: IrOp::Copy(t),
                });
            }
        }
    }
}

/// Local (per-block) load-to-value forwarding:
/// 1. `StoreLocal(sym, v)` -> `LoadLocal(sym)` becomes `Copy(v)`.
/// 2. `StorePtr(ty, p, v)` -> `LoadPtr(ty, p)` (with TBAA invalidation on aliasing
///    stores and full invalidation on calls) becomes `Copy(v)`.
pub fn mem2reg_local(f: &mut IrFunc) {
    for blk in &mut f.blocks {
        let mut cur: HashMap<SymId, VReg> = HashMap::new();
        let mut ptr_cur: Vec<(VReg, IrTy, VReg)> = Vec::new();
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
                IrOp::StorePtr(ty, p, v) => {
                    ptr_cur.retain(|&(_, st, _)| !tbaa_may_alias(ty, st));
                    ptr_cur.push((p, ty, v));
                }
                IrOp::LoadPtr(ty, p) => {
                    if let Some(&(_, _, v)) = ptr_cur
                        .iter()
                        .rev()
                        .find(|&&(pp, pt, _)| pp == p && pt == ty)
                    {
                        inst.op = IrOp::Copy(v);
                    } else if let Some(d) = inst.dst {
                        ptr_cur.push((p, ty, d));
                    }
                }
                IrOp::Call { .. } => {
                    ptr_cur.clear();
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

/// Compute Granlund-Montgomery magic multiplier `(m, sh, add_ind)` for
/// unsigned 32-bit division by `d >= 3` (non-power-of-two).
fn magic_u32(d: u32) -> (u64, u32, bool) {
    let d64 = d as u64;
    let nc = ((1u64 << 32) / d64) * d64 - 1;
    let mut p = 32u32;
    loop {
        let two_p = 1u128 << p;
        let q1 = (two_p / (nc as u128)) as u64;
        let r1 = (two_p % (nc as u128)) as u64;
        let q2 = (two_p / (d64 as u128)) as u64;
        let r2 = (two_p % (d64 as u128)) as u64;
        let delta = d64 - r2;
        if q1 > delta || (q1 == delta && r1 != 0) {
            let magic = q2 + 1;
            if magic >= (1u64 << 32) {
                return (magic - (1u64 << 32), p - 32, true);
            }
            return (magic, p - 32, false);
        }
        p += 1;
    }
}

/// Compute Granlund-Montgomery magic multiplier `(m, sh)` for signed 32-bit
/// division by `d >= 3`.
fn magic_i32(d: i32) -> (i64, u32) {
    let ad = d.unsigned_abs() as u64;
    let t = 1u64 << 31;
    let anc = t - 1 - (t % ad);
    let mut p = 32u32;
    loop {
        let two_p = 1u128 << p;
        let q1 = (two_p / (anc as u128)) as u64;
        let r1 = (two_p % (anc as u128)) as u64;
        let q2 = (two_p / (ad as u128)) as u64;
        let r2 = (two_p % (ad as u128)) as u64;
        let delta = ad - r2;
        if q1 > delta || (q1 == delta && r1 != 0) {
            let mut magic = ((q2 + 1) as i32) as i64;
            if d < 0 {
                magic = -magic;
            }
            return (magic, p - 32);
        }
        p += 1;
    }
}

/// Strength reduction for constant power-of-two multiply / div / mod,
/// plus Granlund-Montgomery multiply-shift for arbitrary 32-bit constant div/mod.
pub fn strength_reduce(f: &mut IrFunc) {
    // Collect globally defined SSA constants (def_count == 1).
    let mut def_count = vec![0u32; f.vreg_tys.len()];
    let mut global_consts: HashMap<VReg, i64> = HashMap::new();
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if d < def_count.len() {
                    def_count[d] += 1;
                }
                if let IrOp::Const(c) = inst.op {
                    global_consts.insert(d, c);
                }
            }
        }
    }
    global_consts.retain(|&v, _| v < def_count.len() && def_count[v] == 1);

    for bi in 0..f.blocks.len() {
        let mut consts = global_consts.clone();
        let mut i = 0;
        while i < f.blocks[bi].insts.len() {
            let op = f.blocks[bi].insts[i].op.clone();
            let ty = f.blocks[bi].insts[i].ty;
            if ty.is_float() {
                i += 1;
                continue;
            }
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
                            i += 1;
                        }
                    }
                }
                IrOp::BinOp(kind @ (BinOp::Div | BinOp::Mod), a, b) if ty == IrTy::U32 => {
                    if let Some(&vb) = consts.get(&b) {
                        let d = vb as u32;
                        if d > 1 && (d as u64).is_power_of_two() {
                            let sh = (d as u64).trailing_zeros() as i64;
                            let cv = f.fresh_vreg(ty);
                            let (new_op, cval) = if kind == BinOp::Div {
                                (BinOp::Shr, sh)
                            } else {
                                (BinOp::BitAnd, (d - 1) as i64)
                            };
                            f.blocks[bi].insts[i].op = IrOp::BinOp(new_op, a, cv);
                            f.blocks[bi].insts.insert(
                                i,
                                IrInst {
                                    dst: Some(cv),
                                    ty,
                                    op: IrOp::Const(cval),
                                },
                            );
                            i += 1;
                        } else if d >= 3 && f.ptr_is_64 {
                            let (m, sh, add_ind) = magic_u32(d);
                            let mut seq = Vec::new();
                            let a64 = f.fresh_vreg(IrTy::U64);
                            let mc = f.fresh_vreg(IrTy::U64);
                            let prod = f.fresh_vreg(IrTy::U64);
                            seq.push(IrInst {
                                dst: Some(a64),
                                ty: IrTy::U64,
                                op: IrOp::Cast(IrTy::U64, a),
                            });
                            seq.push(IrInst {
                                dst: Some(mc),
                                ty: IrTy::U64,
                                op: IrOp::Const(m as i64),
                            });
                            seq.push(IrInst {
                                dst: Some(prod),
                                ty: IrTy::U64,
                                op: IrOp::BinOp(BinOp::Mul, a64, mc),
                            });
                            let q_u32 = if !add_ind {
                                let shc = f.fresh_vreg(IrTy::U64);
                                let q64 = f.fresh_vreg(IrTy::U64);
                                let q32 = f.fresh_vreg(IrTy::U32);
                                seq.push(IrInst {
                                    dst: Some(shc),
                                    ty: IrTy::U64,
                                    op: IrOp::Const((32 + sh) as i64),
                                });
                                seq.push(IrInst {
                                    dst: Some(q64),
                                    ty: IrTy::U64,
                                    op: IrOp::BinOp(BinOp::Shr, prod, shc),
                                });
                                seq.push(IrInst {
                                    dst: Some(q32),
                                    ty: IrTy::U32,
                                    op: IrOp::Cast(IrTy::U32, q64),
                                });
                                q32
                            } else {
                                let c32 = f.fresh_vreg(IrTy::U64);
                                let t64 = f.fresh_vreg(IrTy::U64);
                                let t32 = f.fresh_vreg(IrTy::U32);
                                let diff = f.fresh_vreg(IrTy::U32);
                                let c1 = f.fresh_vreg(IrTy::U32);
                                let half = f.fresh_vreg(IrTy::U32);
                                let sum = f.fresh_vreg(IrTy::U32);
                                let csh = f.fresh_vreg(IrTy::U32);
                                let q32 = f.fresh_vreg(IrTy::U32);
                                seq.push(IrInst {
                                    dst: Some(c32),
                                    ty: IrTy::U64,
                                    op: IrOp::Const(32),
                                });
                                seq.push(IrInst {
                                    dst: Some(t64),
                                    ty: IrTy::U64,
                                    op: IrOp::BinOp(BinOp::Shr, prod, c32),
                                });
                                seq.push(IrInst {
                                    dst: Some(t32),
                                    ty: IrTy::U32,
                                    op: IrOp::Cast(IrTy::U32, t64),
                                });
                                seq.push(IrInst {
                                    dst: Some(diff),
                                    ty: IrTy::U32,
                                    op: IrOp::BinOp(BinOp::Sub, a, t32),
                                });
                                seq.push(IrInst {
                                    dst: Some(c1),
                                    ty: IrTy::U32,
                                    op: IrOp::Const(1),
                                });
                                seq.push(IrInst {
                                    dst: Some(half),
                                    ty: IrTy::U32,
                                    op: IrOp::BinOp(BinOp::Shr, diff, c1),
                                });
                                seq.push(IrInst {
                                    dst: Some(sum),
                                    ty: IrTy::U32,
                                    op: IrOp::BinOp(BinOp::Add, half, t32),
                                });
                                seq.push(IrInst {
                                    dst: Some(csh),
                                    ty: IrTy::U32,
                                    op: IrOp::Const((sh - 1) as i64),
                                });
                                seq.push(IrInst {
                                    dst: Some(q32),
                                    ty: IrTy::U32,
                                    op: IrOp::BinOp(BinOp::Shr, sum, csh),
                                });
                                q32
                            };
                            let final_op = if kind == BinOp::Div {
                                IrOp::Copy(q_u32)
                            } else {
                                let dc = f.fresh_vreg(IrTy::U32);
                                let mul = f.fresh_vreg(IrTy::U32);
                                seq.push(IrInst {
                                    dst: Some(dc),
                                    ty: IrTy::U32,
                                    op: IrOp::Const(d as i64),
                                });
                                seq.push(IrInst {
                                    dst: Some(mul),
                                    ty: IrTy::U32,
                                    op: IrOp::BinOp(BinOp::Mul, q_u32, dc),
                                });
                                IrOp::BinOp(BinOp::Sub, a, mul)
                            };
                            f.blocks[bi].insts[i].op = final_op;
                            let n_ins = seq.len();
                            f.blocks[bi].insts.splice(i..i, seq);
                            i += n_ins;
                        }
                    }
                }
                IrOp::BinOp(kind @ (BinOp::Div | BinOp::Mod), a, b) if ty == IrTy::I32 => {
                    if let Some(&vb) = consts.get(&b) {
                        let d = vb as i32;
                        if d >= 3 && f.ptr_is_64 {
                            let (m, sh) = magic_i32(d);
                            let mut seq = Vec::new();
                            let a64 = f.fresh_vreg(IrTy::I64);
                            let mc = f.fresh_vreg(IrTy::I64);
                            let prod = f.fresh_vreg(IrTy::I64);
                            let c32 = f.fresh_vreg(IrTy::I64);
                            let hi64 = f.fresh_vreg(IrTy::I64);
                            let mut q32 = f.fresh_vreg(IrTy::I32);
                            seq.push(IrInst {
                                dst: Some(a64),
                                ty: IrTy::I64,
                                op: IrOp::Cast(IrTy::I64, a),
                            });
                            seq.push(IrInst {
                                dst: Some(mc),
                                ty: IrTy::I64,
                                op: IrOp::Const(m as i32 as i64),
                            });
                            seq.push(IrInst {
                                dst: Some(prod),
                                ty: IrTy::I64,
                                op: IrOp::BinOp(BinOp::Mul, a64, mc),
                            });
                            seq.push(IrInst {
                                dst: Some(c32),
                                ty: IrTy::I64,
                                op: IrOp::Const(32),
                            });
                            seq.push(IrInst {
                                dst: Some(hi64),
                                ty: IrTy::I64,
                                op: IrOp::BinOp(BinOp::Shr, prod, c32),
                            });
                            seq.push(IrInst {
                                dst: Some(q32),
                                ty: IrTy::I32,
                                op: IrOp::Cast(IrTy::I32, hi64),
                            });
                            if m < 0 {
                                // Unsigned m >= 2^31 treated as negative i32: add `a`.
                                let q_add = f.fresh_vreg(IrTy::I32);
                                seq.push(IrInst {
                                    dst: Some(q_add),
                                    ty: IrTy::I32,
                                    op: IrOp::BinOp(BinOp::Add, q32, a),
                                });
                                q32 = q_add;
                            }
                            if sh > 0 {
                                let csh = f.fresh_vreg(IrTy::I32);
                                let q_sh = f.fresh_vreg(IrTy::I32);
                                seq.push(IrInst {
                                    dst: Some(csh),
                                    ty: IrTy::I32,
                                    op: IrOp::Const(sh as i64),
                                });
                                seq.push(IrInst {
                                    dst: Some(q_sh),
                                    ty: IrTy::I32,
                                    op: IrOp::BinOp(BinOp::Shr, q32, csh),
                                });
                                q32 = q_sh;
                            }
                            let qu = f.fresh_vreg(IrTy::U32);
                            let c31 = f.fresh_vreg(IrTy::U32);
                            let sign_bit = f.fresh_vreg(IrTy::U32);
                            let sign_i = f.fresh_vreg(IrTy::I32);
                            let q_final = f.fresh_vreg(IrTy::I32);
                            seq.push(IrInst {
                                dst: Some(qu),
                                ty: IrTy::U32,
                                op: IrOp::Cast(IrTy::U32, q32),
                            });
                            seq.push(IrInst {
                                dst: Some(c31),
                                ty: IrTy::U32,
                                op: IrOp::Const(31),
                            });
                            seq.push(IrInst {
                                dst: Some(sign_bit),
                                ty: IrTy::U32,
                                op: IrOp::BinOp(BinOp::Shr, qu, c31),
                            });
                            seq.push(IrInst {
                                dst: Some(sign_i),
                                ty: IrTy::I32,
                                op: IrOp::Cast(IrTy::I32, sign_bit),
                            });
                            seq.push(IrInst {
                                dst: Some(q_final),
                                ty: IrTy::I32,
                                op: IrOp::BinOp(BinOp::Add, q32, sign_i),
                            });
                            let final_op = if kind == BinOp::Div {
                                IrOp::Copy(q_final)
                            } else {
                                let dc = f.fresh_vreg(IrTy::I32);
                                let mul = f.fresh_vreg(IrTy::I32);
                                seq.push(IrInst {
                                    dst: Some(dc),
                                    ty: IrTy::I32,
                                    op: IrOp::Const(d as i64),
                                });
                                seq.push(IrInst {
                                    dst: Some(mul),
                                    ty: IrTy::I32,
                                    op: IrOp::BinOp(BinOp::Mul, q_final, dc),
                                });
                                IrOp::BinOp(BinOp::Sub, a, mul)
                            };
                            f.blocks[bi].insts[i].op = final_op;
                            let n_ins = seq.len();
                            f.blocks[bi].insts.splice(i..i, seq);
                            i += n_ins;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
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
    let mut def_count = vec![0u32; f.vreg_tys.len()];
    for blk in &f.blocks {
        for inst in &blk.insts {
            if let Some(d) = inst.dst {
                if d < def_count.len() {
                    def_count[d] += 1;
                }
            }
        }
    }
    let resolve = |mut v: VReg, copies: &HashMap<VReg, VReg>| -> VReg {
        let mut steps = 0;
        while let Some(&next) = copies.get(&v) {
            if next == v || steps > 64 {
                break;
            }
            v = next;
            steps += 1;
        }
        v
    };
    let (_, rpo, _) = compute_rpo_and_doms(f);
    let mut consts: HashMap<VReg, i64> = HashMap::new();
    let mut copies: HashMap<VReg, VReg> = HashMap::new();
    for bi in rpo {
        let blk = &mut f.blocks[bi];
        // Clear non-SSA entries across blocks if any exist (e.g. post-Phi elimination).
        consts.retain(|&v, _| v < def_count.len() && def_count[v] == 1);
        copies.retain(|&v, _| v < def_count.len() && def_count[v] == 1);
        for inst in &mut blk.insts {
            match &mut inst.op {
                IrOp::Phi(edges) => {
                    for (_, sv) in edges.iter_mut() {
                        *sv = resolve(*sv, &copies);
                    }
                    if let Some(d) = inst.dst {
                        let mut unique: Option<VReg> = None;
                        let mut trivial = true;
                        for &(_, sv) in edges.iter() {
                            if sv == d {
                                continue;
                            }
                            match unique {
                                None => unique = Some(sv),
                                Some(u) if u == sv => {}
                                _ => {
                                    trivial = false;
                                    break;
                                }
                            }
                        }
                        if trivial {
                            if let Some(u) = unique {
                                if let Some(&c) = consts.get(&u) {
                                    inst.op = IrOp::Const(c);
                                    consts.insert(d, c);
                                } else {
                                    inst.op = IrOp::Copy(u);
                                    copies.insert(d, u);
                                }
                            }
                        }
                    }
                }
                IrOp::Const(c) => {
                    if let Some(d) = inst.dst {
                        consts.insert(d, *c);
                    }
                }
                IrOp::Str(_) => {}
                IrOp::Copy(s) => {
                    *s = resolve(*s, &copies);
                    if let Some(d) = inst.dst {
                        if d < def_count.len() && def_count[d] == 1 {
                            if let Some(&c) = consts.get(s) {
                                inst.op = IrOp::Const(c);
                                consts.insert(d, c);
                            } else {
                                copies.insert(d, *s);
                            }
                        }
                    }
                }
                IrOp::Cast(to, a) => {
                    *a = resolve(*a, &copies);
                    if !to.is_float() && !f.vreg_tys[*a].is_float() {
                        if let (Some(&va), Some(d)) = (consts.get(a), inst.dst) {
                            let v = match to {
                                IrTy::I8 => (va as i8) as i64,
                                IrTy::U8 => (va as u8) as i64,
                                IrTy::I16 => (va as i16) as i64,
                                IrTy::U16 => (va as u16) as i64,
                                IrTy::I32 => (va as i32) as i64,
                                IrTy::U32 => (va as u32) as i64,
                                IrTy::I64 | IrTy::U64 => va,
                                IrTy::F32 | IrTy::F64 => unreachable!(),
                            };
                            inst.op = IrOp::Const(v);
                            consts.insert(d, v);
                        }
                    }
                }
                IrOp::UnaryOp(op, a) => {
                    *a = resolve(*a, &copies);
                    if !inst.ty.is_float() && !f.vreg_tys[*a].is_float() {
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
                }
                IrOp::BinOp(op, a, b) => {
                    *a = resolve(*a, &copies);
                    *b = resolve(*b, &copies);
                    if inst.ty.is_float() || f.vreg_tys[*a].is_float() || f.vreg_tys[*b].is_float()
                    {
                        continue;
                    }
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
                            BinOp::Add
                            | BinOp::Sub
                            | BinOp::BitOr
                            | BinOp::BitXor
                            | BinOp::Shl
                            | BinOp::Shr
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
                            BinOp::Add | BinOp::BitOr | BinOp::BitXor if va == 0 => {
                                Some(IrOp::Copy(*b))
                            }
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
                IrOp::Select(c, t, e) => {
                    *c = resolve(*c, &copies);
                    *t = resolve(*t, &copies);
                    *e = resolve(*e, &copies);
                    if let Some(&cv) = consts.get(c) {
                        let chosen = if cv != 0 { *t } else { *e };
                        inst.op = IrOp::Copy(chosen);
                        if let Some(d) = inst.dst {
                            copies.insert(d, chosen);
                        }
                    } else if *t == *e {
                        let chosen = *t;
                        inst.op = IrOp::Copy(chosen);
                        if let Some(d) = inst.dst {
                            copies.insert(d, chosen);
                        }
                    }
                }
                IrOp::Alloca(_) | IrOp::LoadLocal(_) => {}
            }
        }
        match &mut blk.term {
            IrTerm::Branch(c, t, e) => {
                *c = resolve(*c, &copies);
                if let Some(&v) = consts.get(c) {
                    blk.term = IrTerm::Jump(if v != 0 { *t } else { *e });
                }
            }
            IrTerm::Return(Some(v)) => *v = resolve(*v, &copies),
            _ => {}
        }
    }
}

pub fn cse(f: &mut IrFunc) {
    for blk in &mut f.blocks {
        let mut expr_map: HashMap<(IrTy, IrOp), VReg> = HashMap::new();
        for inst in &mut blk.insts {
            let pure = matches!(
                inst.op,
                IrOp::BinOp(..) | IrOp::UnaryOp(..) | IrOp::Cast(..)
            );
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
                IrOp::Phi(edges) => {
                    for &(_, sv) in edges {
                        used.insert(sv);
                    }
                }
                IrOp::Select(c, t, e) => {
                    used.insert(*c);
                    used.insert(*t);
                    used.insert(*e);
                }
                IrOp::Const(_) | IrOp::Str(_) | IrOp::LoadLocal(_) | IrOp::Alloca(_) => {}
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
                    | IrOp::Phi(_)
                    | IrOp::BinOp(..)
                    | IrOp::UnaryOp(..)
                    | IrOp::Cast(..)
                    | IrOp::Select(..)
                    | IrOp::Alloca(_)
                    | IrOp::LoadLocal(_)
            );
            !pure || inst.dst.is_some_and(|d| used.contains(&d))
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
    if a == IrTy::U64 || b == IrTy::U64 {
        return !a.is_float() && !b.is_float();
    }
    matches!(
        (a, b),
        (IrTy::I16 | IrTy::U16, IrTy::I16 | IrTy::U16)
            | (IrTy::I32 | IrTy::U32, IrTy::I32 | IrTy::U32)
            | (IrTy::I64 | IrTy::U64, IrTy::I64 | IrTy::U64)
            | (IrTy::F32, IrTy::F32)
            | (IrTy::F64, IrTy::F64)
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
                    IrOp::Select(c, t, e) => {
                        !defined_in_loop.contains(c)
                            && !defined_in_loop.contains(t)
                            && !defined_in_loop.contains(e)
                    }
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

fn assign_to_binop(op: AssignOp) -> BinOp {
    match op {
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
        AssignOp::Set => BinOp::Add,
    }
}

fn collect_addr_taken_expr(
    e: &Expr,
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    out: &mut HashSet<SymId>,
) {
    match e {
        Expr::UnaryOp(UnOp::Addr, inner) => {
            let inner = ea.get(*inner);
            if let Expr::Ident(sym) = inner {
                out.insert(*sym);
            }
            collect_addr_taken_expr(inner, ea, sa, out);
        }
        Expr::UnaryOp(_, inner)
        | Expr::Cast(_, inner)
        | Expr::Qual(_, inner)
        | Expr::Field(inner, _)
        | Expr::PtrField(inner, _)
        | Expr::IncDec { e: inner, .. } => collect_addr_taken_expr(ea.get(*inner), ea, sa, out),
        Expr::BinOp(_, l, r) | Expr::Index(l, r) | Expr::Assign(_, l, r) => {
            collect_addr_taken_expr(ea.get(*l), ea, sa, out);
            collect_addr_taken_expr(ea.get(*r), ea, sa, out);
        }
        Expr::Cond(c, t, f) => {
            collect_addr_taken_expr(ea.get(*c), ea, sa, out);
            collect_addr_taken_expr(ea.get(*t), ea, sa, out);
            collect_addr_taken_expr(ea.get(*f), ea, sa, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_addr_taken_expr(ea.get(*callee), ea, sa, out);
            for a in args {
                collect_addr_taken_expr(a, ea, sa, out);
            }
        }
        Expr::Comma(es) => {
            for x in es {
                collect_addr_taken_expr(x, ea, sa, out);
            }
        }
        Expr::StmtExpr { stmts, value } => {
            collect_addr_taken_stmts(stmts, ea, sa, out);
            collect_addr_taken_expr(ea.get(*value), ea, sa, out);
        }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es {
                collect_addr_taken_expr(&en.value, ea, sa, out);
            }
        }
        _ => {}
    }
}

fn collect_addr_taken_stmts(
    stmts: &[Stmt],
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    out: &mut HashSet<SymId>,
) {
    for s in stmts {
        match s {
            Stmt::Decl(vars) => {
                for vd in vars {
                    if let Some(init) = &vd.init {
                        collect_addr_taken_expr(init, ea, sa, out);
                    }
                }
            }
            Stmt::Expr(e) | Stmt::Return(Some(e)) => collect_addr_taken_expr(e, ea, sa, out),
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                collect_addr_taken_stmts(v, ea, sa, out);
            }
            Stmt::If { cond, then, els } => {
                collect_addr_taken_expr(cond, ea, sa, out);
                collect_addr_taken_stmts(std::slice::from_ref(sa.get(*then)), ea, sa, out);
                if let Some(e) = els {
                    collect_addr_taken_stmts(std::slice::from_ref(sa.get(*e)), ea, sa, out);
                }
            }
            Stmt::While { cond, body } => {
                collect_addr_taken_expr(cond, ea, sa, out);
                collect_addr_taken_stmts(std::slice::from_ref(sa.get(*body)), ea, sa, out);
            }
            Stmt::DoWhile { body, cond } => {
                collect_addr_taken_stmts(std::slice::from_ref(sa.get(*body)), ea, sa, out);
                collect_addr_taken_expr(cond, ea, sa, out);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    collect_addr_taken_stmts(std::slice::from_ref(sa.get(*i)), ea, sa, out);
                }
                if let Some(c) = cond {
                    collect_addr_taken_expr(c, ea, sa, out);
                }
                if let Some(st) = step {
                    collect_addr_taken_expr(st, ea, sa, out);
                }
                collect_addr_taken_stmts(std::slice::from_ref(sa.get(*body)), ea, sa, out);
            }
            Stmt::Switch { tag, cases } => {
                collect_addr_taken_expr(tag, ea, sa, out);
                for c in cases {
                    collect_addr_taken_stmts(std::slice::from_ref(&c.body), ea, sa, out);
                }
            }
            Stmt::Label { body, .. } => {
                collect_addr_taken_stmts(std::slice::from_ref(sa.get(*body)), ea, sa, out);
            }
            _ => {}
        }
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
                    IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::Const(10),
                    },
                    IrInst {
                        dst: Some(1),
                        ty: IrTy::I32,
                        op: IrOp::Const(20),
                    },
                    IrInst {
                        dst: Some(2),
                        ty: IrTy::I32,
                        op: IrOp::BinOp(BinOp::Add, 0, 1),
                    },
                    IrInst {
                        dst: Some(3),
                        ty: IrTy::I32,
                        op: IrOp::BinOp(BinOp::Add, 0, 1),
                    }, // CSE
                    IrInst {
                        dst: Some(4),
                        ty: IrTy::I32,
                        op: IrOp::Const(999),
                    }, // DCE
                ],
                term: IrTerm::Return(Some(3)),
            }],
            vreg_tys: vec![IrTy::I32; 5],
            loops: vec![],
            has_calls: false,
            is_static: false,
            ptr_is_64: true,
        };
        optimize_ir(&mut f);
        assert!(f.blocks[0]
            .insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Const(30))));
        assert!(!f.blocks[0]
            .insts
            .iter()
            .any(|i| matches!(i.op, IrOp::Const(999))));
    }

    #[test]
    fn ssa_mem2reg_and_magic_division() {
        for d in [3u32, 5, 7, 10, 97, 251, 1000, 1_000_003] {
            let (m, sh, add_ind) = magic_u32(d);
            for x in [0u32, 1, 2, d - 1, d, d + 1, 1234567, u32::MAX - 1, u32::MAX] {
                let prod = (x as u64).wrapping_mul(m);
                let q = if !add_ind {
                    (prod >> (32 + sh)) as u32
                } else {
                    let t = (prod >> 32) as u32;
                    (((x - t) >> 1) + t) >> (sh - 1)
                };
                assert_eq!(q, x / d, "u32 magic failed for {x} / {d}");
            }
            let id = d as i32;
            let (mi, shi) = magic_i32(id);
            for x in [0i32, 1, -1, id, -id, 1234567, -1234567, i32::MAX, i32::MIN] {
                let prod = (x as i64).wrapping_mul(mi as i32 as i64);
                let mut q = (prod >> 32) as i32;
                if mi < 0 {
                    q = q.wrapping_add(x);
                }
                if shi > 0 {
                    q >>= shi;
                }
                q = q.wrapping_add(((q as u32) >> 31) as i32);
                assert_eq!(q, x / id, "i32 magic failed for {x} / {id}");
            }
        }

        // Diamond CFG: block 0 stores x=10, branches to 1 (x=20) or 2 (x=30), merges in 3 and loads x.
        let mut sym_tys = HashMap::new();
        sym_tys.insert(10, IrTy::I32);
        let mut f = IrFunc {
            name: "ssa_diamond".into(),
            ret_ty: Some(IrTy::I32),
            params: vec![],
            locals: vec![10],
            sym_tys,
            blocks: vec![
                BasicBlock {
                    id: 0,
                    insts: vec![
                        IrInst {
                            dst: Some(0),
                            ty: IrTy::I32,
                            op: IrOp::Const(1),
                        },
                        IrInst {
                            dst: Some(1),
                            ty: IrTy::I32,
                            op: IrOp::Const(10),
                        },
                        IrInst {
                            dst: None,
                            ty: IrTy::I32,
                            op: IrOp::StoreLocal(10, 1),
                        },
                    ],
                    term: IrTerm::Branch(0, 1, 2),
                },
                BasicBlock {
                    id: 1,
                    insts: vec![
                        IrInst {
                            dst: Some(2),
                            ty: IrTy::I32,
                            op: IrOp::Const(20),
                        },
                        IrInst {
                            dst: None,
                            ty: IrTy::I32,
                            op: IrOp::StoreLocal(10, 2),
                        },
                    ],
                    term: IrTerm::Jump(3),
                },
                BasicBlock {
                    id: 2,
                    insts: vec![
                        IrInst {
                            dst: Some(3),
                            ty: IrTy::I32,
                            op: IrOp::Const(30),
                        },
                        IrInst {
                            dst: None,
                            ty: IrTy::I32,
                            op: IrOp::StoreLocal(10, 3),
                        },
                    ],
                    term: IrTerm::Jump(3),
                },
                BasicBlock {
                    id: 3,
                    insts: vec![IrInst {
                        dst: Some(4),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(10),
                    }],
                    term: IrTerm::Return(Some(4)),
                },
            ],
            vreg_tys: vec![IrTy::I32; 5],
            loops: vec![],
            has_calls: false,
            is_static: false,
            ptr_is_64: true,
        };
        optimize_ir(&mut f);
        // After SSA mem2reg + out-of-SSA, no StoreLocal/LoadLocal remains for sym 10!
        for blk in &f.blocks {
            assert!(!blk
                .insts
                .iter()
                .any(|i| matches!(i.op, IrOp::StoreLocal(..) | IrOp::LoadLocal(..))));
            assert!(!blk.insts.iter().any(|i| matches!(i.op, IrOp::Phi(_))));
        }
    }

    #[test]
    fn inline_specializes_const_args_and_folds_branches() {
        let mut sym_tys_callee = HashMap::new();
        sym_tys_callee.insert(1, IrTy::I32); // flag
        sym_tys_callee.insert(2, IrTy::I32); // x
        let callee = IrFunc {
            name: "helper".to_string(),
            params: vec![1, 2],
            locals: vec![],
            sym_tys: sym_tys_callee,
            ret_ty: Some(IrTy::I32),
            blocks: vec![
                BasicBlock {
                    id: 0,
                    insts: vec![IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(1),
                    }],
                    term: IrTerm::Branch(0, 1, 2),
                },
                BasicBlock {
                    id: 1,
                    insts: vec![
                        IrInst {
                            dst: Some(1),
                            ty: IrTy::I32,
                            op: IrOp::LoadLocal(2),
                        },
                        IrInst {
                            dst: Some(2),
                            ty: IrTy::I32,
                            op: IrOp::Const(10),
                        },
                        IrInst {
                            dst: Some(3),
                            ty: IrTy::I32,
                            op: IrOp::BinOp(BinOp::Add, 1, 2),
                        },
                    ],
                    term: IrTerm::Return(Some(3)),
                },
                BasicBlock {
                    id: 2,
                    insts: vec![IrInst {
                        dst: Some(4),
                        ty: IrTy::I32,
                        op: IrOp::Const(99),
                    }],
                    term: IrTerm::Return(Some(4)),
                },
            ],
            vreg_tys: vec![IrTy::I32; 5],
            loops: vec![],
            has_calls: false,
            is_static: false,
            ptr_is_64: true,
        };

        let mut sym_tys_caller = HashMap::new();
        sym_tys_caller.insert(10, IrTy::I32);
        let mut caller = IrFunc {
            name: "caller".to_string(),
            params: vec![10],
            locals: vec![],
            sym_tys: sym_tys_caller,
            ret_ty: Some(IrTy::I32),
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::Const(1),
                    },
                    IrInst {
                        dst: Some(1),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(10),
                    },
                    IrInst {
                        dst: Some(2),
                        ty: IrTy::I32,
                        op: IrOp::Call {
                            name: "helper".to_string(),
                            args: vec![0, 1],
                            varargs: false,
                            ret_void: false,
                        },
                    },
                ],
                term: IrTerm::Return(Some(2)),
            }],
            vreg_tys: vec![IrTy::I32; 3],
            loops: vec![],
            has_calls: true,
            is_static: false,
            ptr_is_64: true,
        };

        let mut pool = HashMap::new();
        pool.insert("helper".to_string(), callee);
        assert!(inline_ir_calls(&mut caller, &pool));
        optimize_ir(&mut caller);

        // No call remains, and the dead else-branch constant (99) is folded away.
        for blk in &caller.blocks {
            assert!(!blk.insts.iter().any(|i| matches!(i.op, IrOp::Call { .. })));
            assert!(!blk.insts.iter().any(|i| matches!(i.op, IrOp::Const(99))));
        }
    }

    #[test]
    fn inline_multi_level_chain() {
        let mut sym_c = HashMap::new();
        sym_c.insert(1, IrTy::I32);
        let func_c = IrFunc {
            name: "c".to_string(),
            params: vec![1],
            locals: vec![],
            sym_tys: sym_c,
            ret_ty: Some(IrTy::I32),
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(1),
                    },
                    IrInst {
                        dst: Some(1),
                        ty: IrTy::I32,
                        op: IrOp::Const(1),
                    },
                    IrInst {
                        dst: Some(2),
                        ty: IrTy::I32,
                        op: IrOp::BinOp(BinOp::Add, 0, 1),
                    },
                ],
                term: IrTerm::Return(Some(2)),
            }],
            vreg_tys: vec![IrTy::I32; 3],
            loops: vec![],
            has_calls: false,
            is_static: false,
            ptr_is_64: true,
        };

        let mut sym_b = HashMap::new();
        sym_b.insert(1, IrTy::I32);
        let func_b = IrFunc {
            name: "b".to_string(),
            params: vec![1],
            locals: vec![],
            sym_tys: sym_b,
            ret_ty: Some(IrTy::I32),
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(1),
                    },
                    IrInst {
                        dst: Some(1),
                        ty: IrTy::I32,
                        op: IrOp::Call {
                            name: "c".to_string(),
                            args: vec![0],
                            varargs: false,
                            ret_void: false,
                        },
                    },
                ],
                term: IrTerm::Return(Some(1)),
            }],
            vreg_tys: vec![IrTy::I32; 2],
            loops: vec![],
            has_calls: true,
            is_static: false,
            ptr_is_64: true,
        };

        let mut sym_a = HashMap::new();
        sym_a.insert(1, IrTy::I32);
        let mut func_a = IrFunc {
            name: "a".to_string(),
            params: vec![1],
            locals: vec![],
            sym_tys: sym_a,
            ret_ty: Some(IrTy::I32),
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst {
                        dst: Some(0),
                        ty: IrTy::I32,
                        op: IrOp::LoadLocal(1),
                    },
                    IrInst {
                        dst: Some(1),
                        ty: IrTy::I32,
                        op: IrOp::Call {
                            name: "b".to_string(),
                            args: vec![0],
                            varargs: false,
                            ret_void: false,
                        },
                    },
                ],
                term: IrTerm::Return(Some(1)),
            }],
            vreg_tys: vec![IrTy::I32; 2],
            loops: vec![],
            has_calls: true,
            is_static: false,
            ptr_is_64: true,
        };

        let mut pool = HashMap::new();
        pool.insert("b".to_string(), func_b);
        pool.insert("c".to_string(), func_c);
        assert!(inline_ir_calls(&mut func_a, &pool));
        for blk in &func_a.blocks {
            assert!(!blk.insts.iter().any(|i| matches!(i.op, IrOp::Call { .. })));
        }
    }
}
