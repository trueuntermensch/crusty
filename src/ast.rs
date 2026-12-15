// src/ast.rs - AST + type helpers
use std::rc::Rc;

pub type TRef = Rc<Type>;

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Void,
    Bool,
    I8, I16, I32, I64,
    U8, U16, U32, U64,
    /// 128-bit integers (`__int128` / `_BitInt(65..=128)` storage).
    I128, U128,
    F32, F64, F80,
    /// `_Complex` / `__complex__` over a floating element type.
    Complex(TRef),
    /// C11 `_Atomic(T)`: accesses are atomic RMW/load/store operations.
    Atomic(TRef),
    Ptr(TRef),
    Array(TRef, Option<usize>),
    Func { ret: TRef, params: Vec<TRef>, varargs: bool },
    Struct { name: Option<String>, fields: Option<Vec<StructField>>, is_union: bool, align: Option<usize> },
    /// C23 `_BitInt(N)` (bits, signed). Stored in the smallest integer
    /// container; values are truncated to N bits on assignment and casts.
    BitInt(u16, bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructField {
    pub name: String,
    pub ty: Type,
    /// Explicit `_Alignas(N)` on this member, if any.
    pub align: Option<usize>,
    /// Bitfield width `name : N`, if any.
    pub bit_width: Option<usize>,
    /// Bit position within the storage unit (computed at layout).
    pub bit_offset: usize,
}

pub type SymId = usize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add, Sub, Mul, Div, Mod,
    BitAnd, BitOr, BitXor, Shl, Shr,
    Eq, Ne, Lt, Le, Gt, Ge,
    LogAnd, LogOr,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp { Neg, Plus, Not, BitNot, Deref, Addr }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AssignOp { Set, Add, Sub, Mul, Div, Mod, BitAnd, BitOr, BitXor, Shl, Shr }

#[derive(Debug, Clone, PartialEq)]
pub enum DesignatorStep {
    Field(String),
    Index(usize),
}

#[derive(Debug, Clone)]
pub struct InitEntry {
    pub designator: Vec<DesignatorStep>,
    pub value: Expr,
}
#[derive(Debug, Clone)]
pub enum Expr {
    Int(i64),
    UInt(u64),
    Float(f64),
    Char(i64),
    Str(String),
    Ident(SymId),
    Call { callee: Box<Expr>, args: Vec<Expr>, ret_buf: Option<SymId> },
    BinOp(BinOp, Box<Expr>, Box<Expr>),
    UnaryOp(UnOp, Box<Expr>),
    IncDec { inc: bool, pre: bool, e: Box<Expr> },
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    Cast(Type, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Sizeof { ty: Option<Type>, e: Option<Box<Expr>> },
    Index(Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
    PtrField(Box<Expr>, String),
    Comma(Vec<Expr>),
    /// Brace-enclosed initializer list (also used for compound literals).
    InitList(Vec<InitEntry>),
    /// Compound literal `(T){...}`; `sym` is parser-allocated storage.
    CompoundLit { sym: SymId, entries: Vec<InitEntry> },
    /// `va_start(ap, last)`: `state` is hidden 24-byte storage for the
    /// `va_list`; the register save area lives in `FuncDef::va_area`.
    VaStart { ap: Box<Expr>, state: SymId },
    /// `va_arg(ap, T)`.
    VaArg(Box<Expr>, Type),
    /// `va_end(ap)` (no-op on our targets).
    VaEnd(Box<Expr>),
    /// `va_copy(dst, src)`.
    VaCopy { dst: Box<Expr>, src: Box<Expr>, state: SymId },
    /// GNU statement expression `({ stmts; expr; })`.
    StmtExpr { stmts: Vec<Stmt>, value: Box<Expr> },
    /// Complex literal `(re, im)` with result type `ty` (a `Complex` type);
    /// parser desugaring also builds these for complex arithmetic.
    ComplexLit { ty: Type, re: Box<Expr>, im: Box<Expr> },
    /// `__real__ e` (imag=false) / `__imag__ e` (imag=true).
    ComplexPart { imag: bool, e: Box<Expr> },
    /// `__atomic_*` builtin operation. `expected` is only for Cas
    /// (pointer to the expected value, updated on failure).
    AtomicOp { kind: AtomicKind, ptr: Box<Expr>, val: Option<Box<Expr>>, expected: Option<Box<Expr>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicKind {
    Load,
    Store,
    Exchange,
    FetchAdd,
    FetchSub,
    FetchAnd,
    FetchOr,
    FetchXor,
    Cas,
    Fence,
}

#[derive(Debug, Clone)]
pub struct VarDef {
    pub sym: SymId,
    pub init: Option<Expr>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    Expr(Expr),
    Decl(Vec<VarDef>),
    If { cond: Expr, then: Box<Stmt>, els: Option<Box<Stmt>> },
    While { cond: Expr, body: Box<Stmt> },
    DoWhile { body: Box<Stmt>, cond: Expr },
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, step: Option<Expr>, body: Box<Stmt> },
    Switch { tag: Expr, cases: Vec<CaseDef> },
    Return(Option<Expr>),
    Break,
    Continue,
    Goto { label: String },
    Label { name: String, body: Box<Stmt> },
    /// Nested `case`/`default` label inside a block in a case body (Duff
    /// device); `None` is `default`. Split into CaseDefs by
    /// parse_switch_body; leftover occurrences are no-ops in codegen.
    CaseLabel(Option<Expr>),
    /// Variable-length array: allocate `size * elem_size` bytes on the stack,
    /// store the base pointer in `sym`.
    Vla { sym: SymId, size: Expr, elem_size: usize },
    /// Basic inline asm (no operands): template text emitted verbatim.
    InlineAsm(String),
}

#[derive(Debug, Clone)]
pub struct CaseDef {
    pub exprs: Vec<Expr>,
    pub is_default: bool,
    pub body: Stmt,
}

#[derive(Debug, Clone)]
pub struct Sym {
    pub name: String,
    pub ty: Type,
    pub slot: Option<usize>,
    pub is_func: bool,
    pub is_typedef: bool,
    pub is_global: bool,
    pub defined: bool,
    /// C constant value (e.g. enum constants); `Expr::Ident` -> immediate.
    pub const_value: Option<i64>,
    /// Explicit `_Alignas(N)`, if any.
    pub align: Option<usize>,
    /// `_Thread_local` object (TLS storage).
    pub tls: bool,
}

#[derive(Debug, Clone)]
pub struct FuncDef {
    pub name: String,
    pub sym: SymId,
    pub ret: Type,
    pub params: Vec<SymId>,
    pub body: Vec<Stmt>,
    pub frame_size: usize,
    /// Hidden first parameter holding the destination for struct returns >8 bytes.
    pub sret: Option<SymId>,
    /// Hidden 176-byte register save area for a variadic definition.
    pub va_area: Option<SymId>,
    /// Internal linkage (`static`): emitted as a local symbol.
    pub is_static: bool,
}

#[derive(Debug, Clone)]
pub struct GlobalVar {
    pub sym: SymId,
    pub init: Option<Expr>,
    /// Internal linkage (`static`) or a promoted static local: no `.globl`.
    pub is_static: bool,
    /// `_Thread_local` object: emitted into `.tbss`/`.tdata`.
    pub tls: bool,
}

pub fn type_size(ty: &Type) -> usize {
    match ty {
        Type::Void => 0,
        Type::Bool => 1,
        Type::I8 | Type::U8 => 1,
        Type::I16 | Type::U16 => 2,
        Type::I32 | Type::U32 => 4,
        Type::I64 | Type::U64 => 8,
        Type::I128 | Type::U128 => 16,
        Type::BitInt(bits, _) => match bits {
            0..=8 => 1,
            9..=16 => 2,
            17..=32 => 4,
            33..=64 => 8,
            _ => 16,
        },
        Type::F32 => 4,
        Type::F64 => 8,
        Type::F80 => 16,
        Type::Complex(e) => 2 * type_size(e),
        Type::Atomic(e) => type_size(e),
        Type::Ptr(_) => 8,
        Type::Array(e, Some(n)) => type_size(e) * n,
        // Incomplete/flexible array: contributes no bytes (its offset is
        // the tail padding point); sizeof(struct) uses this.
        Type::Array(e, None) => { let _ = e; 0 },
        Type::Func { .. } => 0,
        Type::Struct { fields: Some(f), is_union, align, .. } => {
            let size = layout_struct(f, *is_union).0;
            match align {
                Some(a) if *a > 0 => align_up(size, *a),
                _ => size,
            }
        }
        Type::Struct { .. } => 8,
    }
}

pub fn type_align(ty: &Type) -> usize {
    match ty {
        Type::Void => 1,
        Type::Bool => 1,
        Type::I8 | Type::U8 => 1,
        Type::I16 | Type::U16 => 2,
        Type::F32 => 4,
        Type::I32 | Type::U32 => 4,
        Type::I64 | Type::U64 | Type::F64 | Type::Ptr(_) => 8,
        Type::I128 | Type::U128 => 16,
        Type::BitInt(bits, _) => match bits {
            0..=8 => 1,
            9..=16 => 2,
            17..=32 => 4,
            _ => 8,
        },
        Type::F80 => 16,
        Type::Complex(e) => type_align(e),
        Type::Atomic(e) => type_align(e),
        Type::Array(e, _) => type_align(e),
        Type::Func { .. } => 1,
        Type::Struct { fields: Some(f), is_union, align, .. } => {
            let natural = layout_struct(f, *is_union).1;
            match align {
                Some(a) => natural.max(*a),
                None => natural,
            }
        }
        Type::Struct { .. } => 8,
    }
}

pub fn field_align(f: &StructField) -> usize {
    f.align.unwrap_or_else(|| type_align(&f.ty)).max(1)
}

/// C struct/union layout: fields are naturally aligned, the total size is
/// rounded up to the strictest member alignment. Returns (size, alignment).
pub struct FieldLayout {
    pub name: String,
    pub ty: Type,
    pub byte_off: usize,
    /// `Some((bit_offset_in_unit, width))` for bitfields.
    pub bit: Option<(usize, usize)>,
}

/// Compute field layout. Bitfields are packed contiguously in bit order,
/// starting at the current byte offset; non-bitfield members re-align.
pub fn compute_layout(fields: &[StructField], is_union: bool) -> Vec<FieldLayout> {
    let mut out = vec![];
    let mut bitpos = 0usize; // absolute bit offset (non-union)
    for f in fields {
        let a = field_align(f);
        if let Some(w) = f.bit_width {
            let total_bit = if is_union { 0 } else { bitpos };
            out.push(FieldLayout {
                name: f.name.clone(),
                ty: f.ty.clone(),
                byte_off: total_bit / 8,
                bit: Some((total_bit % 8, w)),
            });
            if !is_union { bitpos += w; }
            continue;
        }
        let byte = if is_union { 0 } else { bitpos.div_ceil(8) };
        let byte = if is_union { byte } else { align_up(byte, a) };
        out.push(FieldLayout { name: f.name.clone(), ty: f.ty.clone(), byte_off: byte, bit: None });
        let s = type_size(&f.ty);
        if !is_union { bitpos = (byte + s) * 8; }
    }
    out
}

pub fn layout_struct(fields: &[StructField], is_union: bool) -> (usize, usize) {
    let mut max_align = 1usize;
    let mut max_size = 0usize;
    for f in fields {
        max_align = max_align.max(field_align(f));
        max_size = max_size.max(type_size(&f.ty));
    }
    let lay = compute_layout(fields, is_union);
    let mut end_bits = 0usize;
    let mut end = 0usize;
    for l in &lay {
        match l.bit {
            Some((_, w)) => end_bits = end_bits.max(l.byte_off * 8 + (w + l.bit.unwrap().0)),
            None => end = end.max(l.byte_off + type_size(&l.ty)),
        }
    }
    let end_from_bits = end_bits.div_ceil(8);
    let size = if is_union { max_size } else { end.max(end_from_bits) };
    (align_up(size, max_align), max_align)
}

pub fn align_up(v: usize, a: usize) -> usize {
    if a == 0 { v } else if v % a == 0 { v } else { v + a - v % a }
}

pub fn pointed_size(ty: &Type) -> usize {
    match ty {
        Type::Ptr(e) | Type::Array(e, _) => type_size(e),
        _ => 1,
    }
}

/// Smallest standard integer container for a `_BitInt(N)` type.
pub fn bitint_storage(ty: &Type) -> Type {
    match ty {
        Type::BitInt(bits, signed) => match (*signed, bits) {
            (true, 0..=8) => Type::I8,
            (false, 0..=8) => Type::U8,
            (true, 9..=16) => Type::I16,
            (false, 9..=16) => Type::U16,
            (true, 17..=32) => Type::I32,
            (false, 17..=32) => Type::U32,
            (true, 33..=64) => Type::I64,
            (false, 33..=64) => Type::U64,
            (true, _) => Type::I128,
            (false, _) => Type::U128,
        },
        t => t.clone(),
    }
}

pub fn is_int_ty(ty: &Type) -> bool {
    matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I128 | Type::U128 | Type::Bool | Type::BitInt(..))
        || matches!(ty, Type::Atomic(e) if is_int_ty(e))
}

/// Struct returns larger than one register use a hidden pointer (sret).
pub fn is_big_struct(ty: &Type) -> bool {
    matches!(ty, Type::Struct { .. }) && type_size(ty) > 8
}

/// Float class of an eightbyte chunk of `ty`: `Some(F32)` if every float
/// member overlapping it is `float`, `Some(F64)` if any is `double`,
/// `None` if the chunk is not all-float. Operates on the type as written
/// (nested struct fields must be present).
pub fn chunk_float_ty(ty: &Type, k: usize) -> Option<Type> {
    let fields = match ty {
        Type::Struct { fields: Some(f), .. } => f,
        _ => return None,
    };
    let is_union = matches!(ty, Type::Struct { is_union: true, .. });
    let (lo, hi) = (8 * k, 8 * k + 8);
    let mut found: Option<Type> = None;
    for l in compute_layout(fields, is_union) {
        if l.bit.is_some() {
            return None;
        }
        let sz = type_size(&l.ty);
        let (a, b) = (l.byte_off, l.byte_off + sz);
        if a >= hi || b <= lo || sz == 0 {
            continue;
        }
        match &l.ty {
            Type::Struct { .. } => {
                for j in 0..(sz + 7) / 8 {
                    let (sa, sb) = (a + 8 * j, a + 8 * j + 8);
                    if sa >= hi || sb <= lo {
                        continue;
                    }
                    match chunk_float_ty(&l.ty, j) {
                        Some(Type::F64) => found = Some(Type::F64),
                        Some(_) => { if found.is_none() { found = Some(Type::F32); } }
                        None => return None,
                    }
                }
            }
            Type::Array(e, Some(n)) => {
                if *n == 0 { return None; }
                match e.as_ref() {
                    Type::F32 => { if found.is_none() { found = Some(Type::F32); } }
                    Type::F64 => found = Some(Type::F64),
                    _ => return None,
                }
            }
            Type::F32 => { if found.is_none() { found = Some(Type::F32); } }
            Type::F64 => found = Some(Type::F64),
            _ => return None,
        }
    }
    found
}

/// True if every eightbyte of `ty` holds only naturally-aligned integer
/// scalars (register class INTEGER in SysV terms).
fn chunk_is_int(ty: &Type, k: usize) -> bool {
    let fields = match ty {
        Type::Struct { fields: Some(f), .. } => f,
        _ => return false,
    };
    let is_union = matches!(ty, Type::Struct { is_union: true, .. });
    let (lo, hi) = (8 * k, 8 * k + 8);
    let mut touched = false;
    for l in compute_layout(fields, is_union) {
        if l.bit.is_some() {
            return false;
        }
        let sz = type_size(&l.ty);
        let (a, b) = (l.byte_off, l.byte_off + sz);
        if a >= hi || b <= lo || sz == 0 {
            continue;
        }
        touched = true;
        match &l.ty {
            Type::Struct { .. } => {
                for j in 0..(sz + 7) / 8 {
                    let (sa, sb) = (a + 8 * j, a + 8 * j + 8);
                    if sa >= hi || sb <= lo {
                        continue;
                    }
                    if !chunk_is_int(&l.ty, j) {
                        return false;
                    }
                }
            }
            Type::Array(e, Some(n)) => {
                if *n == 0 || !is_int_ty(e) && !matches!(e.as_ref(), Type::Ptr(_)) {
                    return false;
                }
                if a % type_align(e).max(1) != 0 {
                    return false;
                }
                let _ = n;
            }
            t if is_int_ty(t) || matches!(t, Type::Ptr(_)) => {
                if a % type_align(t).max(1) != 0 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    touched
}

/// Whether a struct return goes through a hidden pointer (sret) under
/// SysV/AAPCS-style classification: size > 16 or any eightbyte in the
/// MEMORY class. Register-classifiable structs (<= 16 bytes) are
/// returned in registers.
pub fn struct_return_mem(ty: &Type) -> bool {
    if !matches!(ty, Type::Struct { .. }) {
        return false;
    }
    let size = type_size(ty);
    if size > 16 {
        return true;
    }
    for k in 0..(size + 7) / 8 {
        if chunk_float_ty(ty, k).is_none() && !chunk_is_int(ty, k) {
            return true;
        }
    }
    false
}

pub fn is_double_ty(ty: &Type) -> bool {
    matches!(ty, Type::F32 | Type::F64 | Type::F80)
        || matches!(ty, Type::Atomic(e) if is_double_ty(e))
}

pub fn is_signed_ty(ty: &Type) -> bool {
    matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128 | Type::F32 | Type::F64 | Type::Void | Type::BitInt(_, true))
        || matches!(ty, Type::Atomic(e) if is_signed_ty(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, ty: Type) -> StructField {
        StructField { name: name.into(), ty, align: None, bit_width: None, bit_offset: 0 }
    }

    #[test]
    fn scalar_sizes_and_aligns() {
        assert_eq!(type_size(&Type::I8), 1);
        assert_eq!(type_size(&Type::I32), 4);
        assert_eq!(type_size(&Type::Ptr(Rc::new(Type::Void))), 8);
        assert_eq!(type_align(&Type::I64), 8);
        assert_eq!(type_size(&Type::Array(Rc::new(Type::U16), Some(3))), 6);
        assert_eq!(type_size(&Type::F80), 16);
    }

    #[test]
    fn struct_layout_pads_and_rounds_up() {
        // struct { char c; int x; char d; } -> size 12, align 4, offsets 0/4/8
        let fields = vec![
            field("c", Type::I8),
            field("x", Type::I32),
            field("d", Type::I8),
        ];
        let ty = Type::Struct { name: None, fields: Some(fields.clone()), is_union: false, align: None };
        assert_eq!(type_align(&ty), 4);
        assert_eq!(type_size(&ty), 12);
        let lay = compute_layout(&fields, false);
        assert_eq!(lay[0].byte_off, 0);
        assert_eq!(lay[1].byte_off, 4);
        assert_eq!(lay[2].byte_off, 8);
    }

    #[test]
    fn flexible_array_member_has_zero_size() {
        // struct { int n; int buf[]; } -> sizeof 4, buf at offset 4.
        let fields = vec![
            field("n", Type::I32),
            field("buf", Type::Array(Rc::new(Type::I32), None)),
        ];
        let ty = Type::Struct { name: None, fields: Some(fields.clone()), is_union: false, align: None };
        assert_eq!(type_size(&ty), 4);
        let lay = compute_layout(&fields, false);
        assert_eq!(lay[1].byte_off, 4);
    }

    #[test]
    fn union_size_is_largest_member() {
        let fields = vec![field("c", Type::Array(Rc::new(Type::I8), Some(5))), field("x", Type::I32)];
        let ty = Type::Struct { name: None, fields: Some(fields), is_union: true, align: None };
        // largest member is 5 bytes, rounded up to alignment 4 -> 8
        assert_eq!(type_size(&ty), 8);
    }
}
