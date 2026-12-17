//! SSA/CFG Intermediate Representation and optimization passes
//! (Constant/Copy Propagation, CSE, DCE, Loop-Invariant Code Motion).

use crate::ast::{BinOp, Expr, FuncDef, Stmt, SymId, UnOp};
use std::collections::{HashMap, HashSet};

pub type VReg = usize;
pub type BlockId = usize;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IrOp {
    Const(i64),
    Copy(VReg),
    BinOp(BinOp, VReg, VReg),
    UnaryOp(UnOp, VReg),
    LoadLocal(SymId),
    StoreLocal(SymId, VReg),
    Call(String, Vec<VReg>),
}

#[derive(Debug, Clone)]
pub struct IrInst {
    pub dst: Option<VReg>,
    pub op: IrOp,
}

#[derive(Debug, Clone)]
pub enum IrTerm {
    Jump(BlockId),
    Branch(VReg, BlockId, BlockId),
    Return(Option<VReg>),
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
    pub params: Vec<SymId>,
    pub blocks: Vec<BasicBlock>,
    pub num_vregs: usize,
    pub loops: Vec<(BlockId, BlockId)>, // (preheader, header)
}

impl IrFunc {
    pub fn fresh_vreg(&mut self) -> VReg {
        let v = self.num_vregs;
        self.num_vregs += 1;
        v
    }
}

pub struct IrBuilder {
    func: IrFunc,
    cur_block: BlockId,
}

impl IrBuilder {
    pub fn lower_func(f: &FuncDef, sym_names: &[String]) -> IrFunc {
        let mut b = IrBuilder {
            func: IrFunc {
                name: f.name.clone(),
                params: f.params.clone(),
                blocks: vec![BasicBlock { id: 0, insts: Vec::new(), term: IrTerm::Return(None) }],
                num_vregs: 0,
                loops: Vec::new(),
            },
            cur_block: 0,
        };
        for st in &f.body {
            b.lower_stmt(st, sym_names);
        }
        b.func
    }

    fn new_block(&mut self) -> BlockId {
        let id = self.func.blocks.len();
        self.func.blocks.push(BasicBlock { id, insts: Vec::new(), term: IrTerm::Return(None) });
        id
    }

    fn emit(&mut self, dst: Option<VReg>, op: IrOp) {
        self.func.blocks[self.cur_block].insts.push(IrInst { dst, op });
    }

    fn lower_stmt(&mut self, s: &Stmt, sym_names: &[String]) {
        match s {
            Stmt::Block(v) | Stmt::Seq(v) => {
                for st in v { self.lower_stmt(st, sym_names); }
            }
            Stmt::Decl(vars) => {
                for vd in vars {
                    if let Some(init) = &vd.init {
                        let r = self.lower_expr(init, sym_names);
                        self.emit(None, IrOp::StoreLocal(vd.sym, r));
                    }
                }
            }
            Stmt::Expr(e) => {
                let _ = self.lower_expr(e, sym_names);
            }
            Stmt::Return(e) => {
                let v = e.as_ref().map(|x| self.lower_expr(x, sym_names));
                self.func.blocks[self.cur_block].term = IrTerm::Return(v);
            }
            Stmt::If { cond, then, els } => {
                let cv = self.lower_expr(cond, sym_names);
                let then_b = self.new_block();
                let else_b = self.new_block();
                let join_b = self.new_block();
                self.func.blocks[self.cur_block].term = IrTerm::Branch(cv, then_b, else_b);
                self.cur_block = then_b;
                self.lower_stmt(then, sym_names);
                if matches!(self.func.blocks[self.cur_block].term, IrTerm::Return(_)) == false {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);
                }
                self.cur_block = else_b;
                if let Some(el) = els {
                    self.lower_stmt(el, sym_names);
                }
                if matches!(self.func.blocks[self.cur_block].term, IrTerm::Return(_)) == false {
                    self.func.blocks[self.cur_block].term = IrTerm::Jump(join_b);
                }
                self.cur_block = join_b;
            }
            Stmt::While { cond, body } => {
                let pre = self.cur_block;
                let hdr = self.new_block();
                let b_blk = self.new_block();
                let exit_b = self.new_block();
                self.func.blocks[pre].term = IrTerm::Jump(hdr);
                self.func.loops.push((pre, hdr));
                self.cur_block = hdr;
                let cv = self.lower_expr(cond, sym_names);
                self.func.blocks[hdr].term = IrTerm::Branch(cv, b_blk, exit_b);
                self.cur_block = b_blk;
                self.lower_stmt(body, sym_names);
                self.func.blocks[self.cur_block].term = IrTerm::Jump(hdr);
                self.cur_block = exit_b;
            }
            _ => {}
        }
    }

    fn lower_expr(&mut self, e: &Expr, sym_names: &[String]) -> VReg {
        match e {
            Expr::Int(v) => {
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::Const(*v));
                d
            }
            Expr::UInt(v) => {
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::Const(*v as i64));
                d
            }
            Expr::Char(v) => {
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::Const(*v));
                d
            }
            Expr::Ident(sym) => {
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::LoadLocal(*sym));
                d
            }
            Expr::UnaryOp(op, a) => {
                let av = self.lower_expr(a, sym_names);
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::UnaryOp(*op, av));
                d
            }
            Expr::BinOp(op, a, b) => {
                let av = self.lower_expr(a, sym_names);
                let bv = self.lower_expr(b, sym_names);
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::BinOp(*op, av, bv));
                d
            }
            Expr::Assign(crate::ast::AssignOp::Set, l, r) => {
                let rv = self.lower_expr(r, sym_names);
                if let Expr::Ident(sym) = l.as_ref() {
                    self.emit(None, IrOp::StoreLocal(*sym, rv));
                }
                rv
            }
            Expr::Call { callee, args, .. } => {
                let cname = match callee.as_ref() {
                    Expr::Ident(s) => sym_names.get(*s).cloned().unwrap_or_default(),
                    _ => String::new(),
                };
                let avs: Vec<VReg> = args.iter().map(|a| self.lower_expr(a, sym_names)).collect();
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::Call(cname, avs));
                d
            }
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.lower_expr(inner, sym_names),
            _ => {
                let d = self.func.fresh_vreg();
                self.emit(Some(d), IrOp::Const(0));
                d
            }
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
    let mut consts: HashMap<VReg, i64> = HashMap::new();
    let mut copies: HashMap<VReg, VReg> = HashMap::new();
    let resolve = |mut v: VReg, copies: &HashMap<VReg, VReg>| -> VReg {
        while let Some(&next) = copies.get(&v) {
            if next == v { break; }
            v = next;
        }
        v
    };
    for blk in &mut f.blocks {
        for inst in &mut blk.insts {
            match &mut inst.op {
                IrOp::Const(c) => {
                    if let Some(d) = inst.dst { consts.insert(d, *c); }
                }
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
                            inst.op = IrOp::Const(v);
                            consts.insert(d, v);
                        }
                    }
                }
                IrOp::BinOp(op, a, b) => {
                    *a = resolve(*a, &copies);
                    *b = resolve(*b, &copies);
                    if let (Some(&va), Some(&vb), Some(d)) = (consts.get(a), consts.get(b), inst.dst) {
                        let folded = match op {
                            BinOp::Add => Some(va.wrapping_add(vb)),
                            BinOp::Sub => Some(va.wrapping_sub(vb)),
                            BinOp::Mul => Some(va.wrapping_mul(vb)),
                            BinOp::BitAnd => Some(va & vb),
                            BinOp::BitOr => Some(va | vb),
                            BinOp::BitXor => Some(va ^ vb),
                            BinOp::Shl => Some(va.wrapping_shl(vb as u32)),
                            BinOp::Eq => Some((va == vb) as i64),
                            BinOp::Ne => Some((va != vb) as i64),
                            BinOp::Lt => Some((va < vb) as i64),
                            BinOp::Le => Some((va <= vb) as i64),
                            BinOp::Gt => Some((va > vb) as i64),
                            BinOp::Ge => Some((va >= vb) as i64),
                            _ => None,
                        };
                        if let Some(v) = folded {
                            inst.op = IrOp::Const(v);
                            consts.insert(d, v);
                        }
                    }
                }
                IrOp::StoreLocal(_, v) => *v = resolve(*v, &copies),
                IrOp::Call(_, args) => {
                    for a in args { *a = resolve(*a, &copies); }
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
        let mut expr_map: HashMap<IrOp, VReg> = HashMap::new();
        for inst in &mut blk.insts {
            let pure = matches!(inst.op, IrOp::BinOp(..) | IrOp::UnaryOp(..));
            if pure {
                if let Some(&prev_v) = expr_map.get(&inst.op) {
                    inst.op = IrOp::Copy(prev_v);
                } else if let Some(d) = inst.dst {
                    expr_map.insert(inst.op.clone(), d);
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
                IrOp::Copy(s) | IrOp::UnaryOp(_, s) | IrOp::StoreLocal(_, s) => { used.insert(*s); }
                IrOp::BinOp(_, a, b) => { used.insert(*a); used.insert(*b); }
                IrOp::Call(_, args) => { for &a in args { used.insert(a); } }
                IrOp::Const(_) | IrOp::LoadLocal(_) => {}
            }
        }
        match blk.term {
            IrTerm::Branch(c, _, _) | IrTerm::Return(Some(c)) => { used.insert(c); }
            _ => {}
        }
    }
    for blk in &mut f.blocks {
        blk.insts.retain(|inst| {
            let pure = matches!(inst.op, IrOp::Const(_) | IrOp::Copy(_) | IrOp::BinOp(..) | IrOp::UnaryOp(..) | IrOp::LoadLocal(_));
            !pure || inst.dst.map_or(false, |d| used.contains(&d))
        });
    }
}

pub fn licm(f: &mut IrFunc) {
    let loops = f.loops.clone();
    for (pre, hdr) in loops {
        if pre >= f.blocks.len() || hdr >= f.blocks.len() { continue; }
        let mut defined_in_hdr: HashSet<VReg> = HashSet::new();
        for inst in &f.blocks[hdr].insts {
            if let Some(d) = inst.dst { defined_in_hdr.insert(d); }
        }
        let mut hoisted = Vec::new();
        let mut kept = Vec::new();
        for inst in std::mem::take(&mut f.blocks[hdr].insts) {
            let invariant = match &inst.op {
                IrOp::Const(_) => true,
                IrOp::BinOp(_, a, b) => !defined_in_hdr.contains(a) && !defined_in_hdr.contains(b),
                IrOp::UnaryOp(_, a) => !defined_in_hdr.contains(a),
                _ => false,
            };
            if invariant {
                if let Some(d) = inst.dst { defined_in_hdr.remove(&d); }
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
            params: vec![],
            blocks: vec![BasicBlock {
                id: 0,
                insts: vec![
                    IrInst { dst: Some(0), op: IrOp::Const(10) },
                    IrInst { dst: Some(1), op: IrOp::Const(20) },
                    IrInst { dst: Some(2), op: IrOp::BinOp(BinOp::Add, 0, 1) },
                    IrInst { dst: Some(3), op: IrOp::BinOp(BinOp::Add, 0, 1) }, // CSE
                    IrInst { dst: Some(4), op: IrOp::Const(999) }, // DCE
                ],
                term: IrTerm::Return(Some(3)),
            }],
            num_vregs: 5,
            loops: vec![],
        };
        optimize_ir(&mut f);
        assert!(f.blocks[0].insts.iter().any(|i| matches!(i.op, IrOp::Const(30))));
        assert!(!f.blocks[0].insts.iter().any(|i| matches!(i.op, IrOp::Const(999))));
    }
}
