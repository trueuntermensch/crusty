// src/ast.rs - AST + type helpers
use crate::backend::Target;
use std::rc::Rc;

pub type TRef = Rc<Type>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quals {
    pub is_const: bool,
    pub is_volatile: bool,
    pub is_restrict: bool,
}

impl Quals {
    pub fn any(self) -> bool {
        self.is_const || self.is_volatile || self.is_restrict
    }
    pub fn merge(&mut self, other: Quals) {
        self.is_const |= other.is_const;
        self.is_volatile |= other.is_volatile;
        self.is_restrict |= other.is_restrict;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QNode {
    pub quals: Quals,
    pub inner: Option<Box<QNode>>,
    pub params: Vec<QNode>,
}

impl QNode {
    pub fn from_quals(quals: Quals) -> Self {
        QNode {
            quals,
            inner: None,
            params: Vec::new(),
        }
    }
    pub fn wrap(quals: Quals, inner: QNode) -> Self {
        QNode {
            quals,
            inner: Some(Box::new(inner)),
            params: Vec::new(),
        }
    }
    pub fn has_any(&self) -> bool {
        self.quals.any()
            || self.inner.as_ref().is_some_and(|n| n.has_any())
            || self.params.iter().any(|p| p.has_any())
    }
    pub fn child(&self) -> QNode {
        self.inner.as_deref().cloned().unwrap_or_default()
    }
    pub fn strip_top(mut self, ty: &Type) -> Self {
        self.quals = Quals::default();
        if let Type::Array(elem, _) = ty {
            let mut inner = self.inner.unwrap_or_default();
            *inner = inner.strip_top(elem);
            self.inner = Some(inner);
        }
        self
    }
}

#[derive(Debug, Clone)]
pub enum Type {
    Void,
    Bool,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    /// 128-bit integers (`__int128` / `_BitInt(65..=128)` storage).
    I128,
    U128,
    F32,
    F64,
    F80,
    /// IEEE 754 decimal floating types (BID encoding, libgcc arithmetic).
    Decimal32,
    Decimal64,
    Decimal128,
    /// GCC vector type (`__attribute__((vector_size(N)))`): element
    /// type and element count.
    Vector(TRef, usize),
    /// `_Complex` / `__complex__` over a floating element type.
    Complex(TRef),
    /// C11 `_Atomic(T)`: accesses are atomic RMW/load/store operations.
    Atomic(TRef),
    Ptr(TRef),
    Array(TRef, Option<usize>),
    /// Variable-length array with runtime element count in `SymId`.
    Vla(TRef, SymId),
    Func {
        ret: TRef,
        params: Vec<TRef>,
        varargs: bool,
    },
    Struct {
        name: Option<String>,
        fields: Option<Rc<Vec<StructField>>>,
        is_union: bool,
        align: Option<usize>,
        packed: bool,
    },
    /// C23 `_BitInt(N)` (bits, signed). Stored in the smallest integer
    /// container; values are truncated to N bits on assignment and casts.
    BitInt(u16, bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructField {
    pub name: String,
    pub ty: Type,
    /// Explicit `_Alignas(N)` or `__attribute__((aligned(N)))` on this member, if any.
    pub align: Option<usize>,
    /// Bitfield width `name : N`, if any.
    pub bit_width: Option<usize>,
    /// Bit position within the storage unit (computed at layout).
    pub bit_offset: usize,
    /// Top-level qualifiers on this member (`const`/`volatile`/`restrict`).
    pub quals: Quals,
    /// Nested qualifiers along this member's type (e.g., `const int *`).
    pub qnode: QNode,
    /// Member-level `__attribute__((packed))`.
    pub packed: bool,
}

impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        #[inline]
        fn tref_eq(a: &TRef, b: &TRef) -> bool {
            Rc::ptr_eq(a, b) || **a == **b
        }
        match (self, other) {
            (Type::Void, Type::Void)
            | (Type::Bool, Type::Bool)
            | (Type::I8, Type::I8)
            | (Type::I16, Type::I16)
            | (Type::I32, Type::I32)
            | (Type::I64, Type::I64)
            | (Type::U8, Type::U8)
            | (Type::U16, Type::U16)
            | (Type::U32, Type::U32)
            | (Type::U64, Type::U64)
            | (Type::I128, Type::I128)
            | (Type::U128, Type::U128)
            | (Type::F32, Type::F32)
            | (Type::F64, Type::F64)
            | (Type::F80, Type::F80)
            | (Type::Decimal32, Type::Decimal32)
            | (Type::Decimal64, Type::Decimal64)
            | (Type::Decimal128, Type::Decimal128) => true,
            (Type::Vector(a, n1), Type::Vector(b, n2)) => n1 == n2 && tref_eq(a, b),
            (Type::Complex(a), Type::Complex(b))
            | (Type::Atomic(a), Type::Atomic(b))
            | (Type::Ptr(a), Type::Ptr(b)) => tref_eq(a, b),
            (Type::Array(a, n1), Type::Array(b, n2)) => n1 == n2 && tref_eq(a, b),
            (Type::Vla(a, s1), Type::Vla(b, s2)) => s1 == s2 && tref_eq(a, b),
            (
                Type::Func {
                    ret: r1,
                    params: p1,
                    varargs: v1,
                },
                Type::Func {
                    ret: r2,
                    params: p2,
                    varargs: v2,
                },
            ) => {
                v1 == v2
                    && p1.len() == p2.len()
                    && tref_eq(r1, r2)
                    && p1.iter().zip(p2.iter()).all(|(x, y)| tref_eq(x, y))
            }
            (
                Type::Struct {
                    name: n1,
                    fields: f1,
                    is_union: u1,
                    align: a1,
                    packed: p1,
                },
                Type::Struct {
                    name: n2,
                    fields: f2,
                    is_union: u2,
                    align: a2,
                    packed: p2,
                },
            ) => {
                u1 == u2
                    && p1 == p2
                    && a1 == a2
                    && n1 == n2
                    && match (f1, f2) {
                        (None, None) => true,
                        (Some(r1), Some(r2)) => Rc::ptr_eq(r1, r2) || **r1 == **r2,
                        _ => false,
                    }
            }
            (Type::BitInt(w1, s1), Type::BitInt(w2, s2)) => w1 == w2 && s1 == s2,
            _ => false,
        }
    }
}

pub type SymId = usize;
/// Index into `Parser::expr_arena` (`AstArena<Expr>`).
pub type ExprId = u32;
/// Index into `Parser::stmt_arena` (`AstArena<Stmt>`).
pub type StmtId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LogAnd,
    LogOr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Deref,
    Addr,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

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
    Str(Vec<u8>),
    /// GNU label address (`&&label`).
    LabelAddr {
        func: String,
        label: String,
    },
    Ident(SymId),
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
        ret_buf: Option<SymId>,
    },
    BinOp(BinOp, Box<Expr>, Box<Expr>),
    UnaryOp(UnOp, Box<Expr>),
    IncDec {
        inc: bool,
        pre: bool,
        e: Box<Expr>,
    },
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    Cast(TypeId, Box<Expr>),
    /// Preserves type qualifiers (`const`/`volatile`/`restrict`) on an expression
    /// (notably pointer casts like `*(const int *)p` or `*(volatile int *)p`).
    Qual(QNode, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Sizeof {
        ty: Option<TypeId>,
        e: Option<Box<Expr>>,
    },
    BuiltinConstP(Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
    PtrField(Box<Expr>, String),
    Comma(Vec<Expr>),
    /// Brace-enclosed initializer list (also used for compound literals).
    InitList(Vec<InitEntry>),
    /// Compound literal `(T){...}`; `sym` is parser-allocated storage.
    CompoundLit {
        sym: SymId,
        entries: Vec<InitEntry>,
    },
    /// `va_start(ap, last)`: `state` is hidden 24-byte storage for the
    /// `va_list`; the register save area lives in `FuncDef::va_area`.
    VaStart {
        ap: Box<Expr>,
        state: SymId,
    },
    /// `va_arg(ap, T)`.
    VaArg(Box<Expr>, TypeId),
    /// `va_end(ap)` (no-op on our targets).
    VaEnd(Box<Expr>),
    /// `va_copy(dst, src)`.
    VaCopy {
        dst: Box<Expr>,
        src: Box<Expr>,
        state: SymId,
    },
    /// GNU statement expression `({ stmts; expr; })`.
    StmtExpr {
        stmts: Vec<Stmt>,
        value: Box<Expr>,
    },
    /// Complex literal `(re, im)` with result type `ty` (a `Complex` type);
    /// parser desugaring also builds these for complex arithmetic.
    ComplexLit {
        ty: TypeId,
        re: Box<Expr>,
        im: Box<Expr>,
    },
    /// `__real__ e` (imag=false) / `__imag__ e` (imag=true).
    ComplexPart {
        imag: bool,
        e: Box<Expr>,
    },
    /// `__atomic_*` builtin operation. `expected` is only for Cas
    /// (pointer to the expected value, updated on failure).
    AtomicOp {
        kind: AtomicKind,
        ptr: Box<Expr>,
        val: Option<Box<Expr>>,
        expected: Option<Box<Expr>>,
    },
    /// An 80-bit long double literal, as little-endian tbyte bytes
    /// (mantissa 8 bytes, then sign/exponent word; upper bytes zero).
    F80Lit([u8; 16]),
    /// Wide string literal (`L"..."`, `u"..."`, `U"..."`); kind 1/2/3.
    WStr(String, u8),
    /// Decimal float literal: BID bits (low `width` bits), width 32/64/128.
    DecimalLit {
        bits: u128,
        width: u8,
    },
}

/// Element type of a wide literal kind: 1=`L` (wchar_t, 4 bytes on Linux
/// targets), 2=`u` (char16_t), 3=`U` (char32_t), 4=`u8` (unsigned char).
pub fn wide_elem(kind: u8) -> Type {
    match kind {
        2 => Type::U16,
        3 => Type::U32,
        4 => Type::U8,
        _ => Type::I32,
    }
}

/// Code units of a wide string literal (without terminator): UTF-16
/// surrogate pairs for kind 2, codepoints otherwise.
pub fn wstr_units(s: &str, kind: u8) -> Vec<u32> {
    if kind == 2 {
        s.encode_utf16().map(|u| u as u32).collect()
    } else {
        s.chars().map(|c| c as u32).collect()
    }
}

/// Minimal bignum (little-endian u64 limbs) for correctly-rounded
/// long double literal conversion.
#[derive(Clone, Debug, Default)]
pub(crate) struct Big(pub Vec<u64>);

impl Big {
    pub(crate) fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }
    pub(crate) fn is_zero(&self) -> bool {
        self.0.iter().all(|&x| x == 0)
    }
    pub(crate) fn mul_small(&mut self, m: u32) {
        let mut carry: u64 = 0;
        for l in self.0.iter_mut() {
            let cur = (*l as u128) * (m as u128) + carry as u128;
            *l = cur as u64;
            carry = (cur >> 64) as u64;
        }
        if carry > 0 {
            self.0.push(carry);
        }
    }
    pub(crate) fn add_small(&mut self, a: u32) {
        let mut carry = a as u64;
        let mut i = 0;
        while carry > 0 {
            if i == self.0.len() {
                self.0.push(0);
            }
            let (v, c) = self.0[i].overflowing_add(carry);
            self.0[i] = v;
            carry = c as u64;
            i += 1;
        }
    }
    pub(crate) fn bitlen(&self) -> u32 {
        for (i, &l) in self.0.iter().enumerate().rev() {
            if l != 0 {
                return (i as u32) * 64 + (64 - l.leading_zeros());
            }
        }
        0
    }
    pub(crate) fn bit(&self, i: u32) -> bool {
        let limb = (i / 64) as usize;
        limb < self.0.len() && (self.0[limb] >> (i % 64)) & 1 == 1
    }
    pub(crate) fn set_bit(&mut self, i: u32) {
        let limb = (i / 64) as usize;
        while self.0.len() <= limb {
            self.0.push(0);
        }
        self.0[limb] |= 1u64 << (i % 64);
    }
    pub(crate) fn any_below(&self, n: u32) -> bool {
        let full = (n / 64) as usize;
        for &l in self.0.iter().take(full) {
            if l != 0 {
                return true;
            }
        }
        let rem = n % 64;
        rem > 0 && full < self.0.len() && self.0[full] & ((1u64 << rem) - 1) != 0
    }
    pub(crate) fn low64(&self) -> u64 {
        self.0.first().copied().unwrap_or(0)
    }
    pub(crate) fn top64(&self) -> u64 {
        let l = self.bitlen();
        let hi = (l - 64) as usize;
        let limb = hi / 64;
        let sh = hi % 64;
        let mut v = self.0.get(limb).copied().unwrap_or(0) >> sh;
        if sh > 0 {
            v |= self.0.get(limb + 1).copied().unwrap_or(0) << (64 - sh);
        }
        v
    }
    pub(crate) fn shl(&self, bits: u32) -> Big {
        if self.is_zero() {
            return Big(vec![]);
        }
        let limbs = (bits / 64) as usize;
        let s = bits % 64;
        let mut out = vec![0u64; limbs];
        let mut carry = 0u64;
        for &l in &self.0 {
            out.push((l << s) | carry);
            carry = if s > 0 { l >> (64 - s) } else { 0 };
        }
        if carry > 0 {
            out.push(carry);
        }
        let mut b = Big(out);
        b.trim();
        b
    }
    pub(crate) fn cmp_big(&self, o: &Big) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        let (la, lb) = (self.bitlen(), o.bitlen());
        if la != lb {
            return la.cmp(&lb);
        }
        for i in (0..self.0.len().max(o.0.len())).rev() {
            let (x, y) = (
                self.0.get(i).copied().unwrap_or(0),
                o.0.get(i).copied().unwrap_or(0),
            );
            if x != y {
                return x.cmp(&y);
            }
        }
        Equal
    }
    pub(crate) fn sub_assign(&mut self, o: &Big) {
        let mut borrow = 0u64;
        for i in 0..self.0.len() {
            let y = o.0.get(i).copied().unwrap_or(0);
            let (v, b1) = self.0[i].overflowing_sub(y);
            let (v, b2) = v.overflowing_sub(borrow);
            self.0[i] = v;
            borrow = (b1 || b2) as u64;
        }
        self.trim();
    }
    pub(crate) fn pow10(e: u32) -> Big {
        let mut b = Big(vec![1]);
        let mut e = e;
        while e >= 9 {
            b.mul_small(1_000_000_000);
            e -= 9;
        }
        if e > 0 {
            b.mul_small(10u32.pow(e));
        }
        b
    }
    pub(crate) fn mul_pow10(&mut self, e: u32) {
        let mut e = e;
        while e >= 9 {
            self.mul_small(1_000_000_000);
            e -= 9;
        }
        if e > 0 {
            self.mul_small(10u32.pow(e));
        }
    }
}

impl Big {
    /// Divide in place by a small u32, returning the remainder.
    pub(crate) fn divmod_small(&mut self, d: u32) -> u32 {
        let mut rem: u64 = 0;
        for l in self.0.iter_mut().rev() {
            let cur = (rem << 32) | (*l >> 32);
            let q1 = cur / d as u64;
            let r1 = cur % d as u64;
            let cur2 = (r1 << 32) | (*l & 0xffff_ffff);
            let q2 = cur2 / d as u64;
            let r2 = cur2 % d as u64;
            *l = (q1 << 32) | q2;
            rem = r2;
        }
        self.trim();
        rem as u32
    }
    pub(crate) fn mul_pow5(&mut self, mut e: u32) {
        while e >= 9 {
            self.mul_small(1_953_125);
            e -= 9;
        }
        if e > 0 {
            self.mul_small(5u32.pow(e));
        }
    }
}

/// Decimal digits of a non-negative Big (most significant first).
pub(crate) fn big_to_decimal_digits(n: &Big) -> Vec<u8> {
    if n.is_zero() {
        return vec![0];
    }
    let mut work = n.clone();
    let mut chunks: Vec<u32> = vec![];
    while !work.is_zero() {
        chunks.push(work.divmod_small(1_000_000_000));
    }
    let mut out: Vec<u8> = vec![];
    for (i, &ch) in chunks.iter().enumerate().rev() {
        let s = if i == chunks.len() - 1 || chunks.len() == 1 {
            ch.to_string()
        } else {
            format!("{:09}", ch)
        };
        out.extend(s.bytes().map(|b| b - b'0'));
    }
    out
}

struct BidParams {
    prec: usize,
    emin: i32,
    emax: i32,
    bias: i32,
    trail_bits: u32,
    comb_bits: u32,
    thresh_pow: u32,
}

fn bid_params(width: u8) -> BidParams {
    match width {
        32 => BidParams {
            prec: 7,
            emin: -95,
            emax: 96,
            bias: 101,
            trail_bits: 20,
            comb_bits: 11,
            thresh_pow: 23,
        },
        128 => BidParams {
            prec: 34,
            emin: -6143,
            emax: 6144,
            bias: 6176,
            trail_bits: 110,
            comb_bits: 17,
            thresh_pow: 113,
        },
        _ => BidParams {
            prec: 16,
            emin: -383,
            emax: 384,
            bias: 398,
            trail_bits: 50,
            comb_bits: 13,
            thresh_pow: 53,
        },
    }
}

/// Round a decimal digit vector dropping `drop` rightmost digits
/// (round-half-even on the dropped tail). Returns new digits.
fn round_drop_digits(digits: &[u8], drop: usize) -> Vec<u8> {
    if drop == 0 {
        return digits.to_vec();
    }
    if drop >= digits.len() {
        return vec![0];
    }
    let keep = digits.len() - drop;
    let mut kept: Vec<u8> = digits[..keep].to_vec();
    let first = digits[keep];
    let rest_any = digits[keep + 1..].iter().any(|&d| d != 0);
    let up = first > 5 || (first == 5 && (rest_any || kept[keep - 1] % 2 == 1));
    if up {
        let mut i = keep;
        loop {
            if i == 0 {
                kept.insert(0, 1);
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    kept
}

fn digits_to_u128(digits: &[u8]) -> u128 {
    let mut v: u128 = 0;
    for &d in digits {
        v = v * 10 + d as u128;
    }
    v
}

/// Encode a decimal value (`digits × 10^exp10`, correctly rounded to
/// the width's precision) as BID bits in the low `width` bits.
pub fn encode_bid_digits(sign: bool, digits_in: &[u8], exp10_in: i32, width: u8) -> u128 {
    let p = bid_params(width);
    let total_bits: u32 = width as u32;
    let make_inf = |sign: bool| -> u128 {
        let comb: u128 = 0xF << (p.comb_bits - 4);
        ((sign as u128) << (total_bits - 1)) | (comb << p.trail_bits)
    };
    // Strip leading zeros.
    let first_nz = digits_in.iter().position(|&d| d != 0);
    let Some(start) = first_nz else {
        // Zero: form A with exp = 0.
        let biased = p.bias as u128;
        return ((sign as u128) << (total_bits - 1)) | (biased << 3 << p.trail_bits);
    };
    let mut digits: Vec<u8> = digits_in[start..].to_vec();
    let mut exp10 = exp10_in;
    // Strip trailing zeros.
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
        exp10 += 1;
    }
    // Round to prec significant digits.
    if digits.len() > p.prec {
        let drop = digits.len() - p.prec;
        digits = round_drop_digits(&digits, drop);
        exp10 += drop as i32;
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
            exp10 += 1;
        }
    }
    // Too large: append zeros while possible, else overflow to infinity.
    while exp10 > p.emax && digits.len() < p.prec {
        digits.push(0);
        exp10 -= 1;
    }
    if exp10 > p.emax {
        return make_inf(sign);
    }
    // Too small: drop digits (with rounding) down to emin.
    if exp10 < p.emin {
        let drop = (p.emin - exp10) as usize;
        digits = round_drop_digits(&digits, drop);
        exp10 = p.emin;
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
            exp10 += 1;
        }
        if digits.iter().all(|&d| d == 0) {
            let biased = p.bias as u128;
            return ((sign as u128) << (total_bits - 1)) | (biased << 3 << p.trail_bits);
        }
        if exp10 > p.emax {
            return make_inf(sign);
        }
    }
    // Avoid the form-A combination pattern '11' at the top (biased too
    // large): append zeros (shrinking the exponent) while the
    // coefficient stays below the form-B threshold.
    let biased_limit: i32 = 3 << (p.comb_bits - 5);
    let thresh: u128 = 1u128 << p.thresh_pow;
    loop {
        let biased = exp10 + p.bias;
        let coeff = digits_to_u128(&digits);
        if biased < biased_limit || coeff >= thresh || digits.len() >= p.prec {
            break;
        }
        digits.push(0);
        exp10 -= 1;
    }
    let coeff = digits_to_u128(&digits);
    let biased = (exp10 + p.bias) as u128;
    let trail_mask: u128 = if p.trail_bits >= 128 {
        u128::MAX
    } else {
        (1u128 << p.trail_bits) - 1
    };
    let (comb, trail) = if coeff < thresh {
        ((biased << 3) | (coeff >> p.trail_bits), coeff & trail_mask)
    } else {
        let top: u128 = 3 << (p.comb_bits - 2);
        (
            top | (biased << 1) | ((coeff >> p.trail_bits) & 1),
            coeff - thresh,
        )
    };
    ((sign as u128) << (total_bits - 1)) | (comb << p.trail_bits) | trail
}

/// Exact decimal digits of a finite f64 value: (sign, digits, exp10)
/// with value = digits × 10^exp10.
pub fn decimal_digits_of_f64(v: f64) -> (bool, Vec<u8>, i32) {
    let bits = v.to_bits();
    let sign = bits >> 63 != 0;
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp == 0x7ff {
        // inf/nan: caller handles via extreme exponent digits.
        return (sign, vec![1], if frac == 0 { 100000 } else { 100000 });
    }
    let (mant, e2) = if exp == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp - 1075)
    };
    if mant == 0 {
        return (sign, vec![0], 0);
    }
    let mut n = Big(vec![mant]);
    if e2 >= 0 {
        n = n.shl(e2 as u32);
        (sign, big_to_decimal_digits(&n), 0)
    } else {
        n.mul_pow5((-e2) as u32);
        (sign, big_to_decimal_digits(&n), e2)
    }
}

/// Encode an f64 value as BID bits of the given decimal width.
pub fn encode_bid_from_f64(v: f64, width: u8) -> u128 {
    if v.is_nan() {
        // Canonical quiet NaN pattern (matches libgcc BID NaN class).
        let p = bid_params(width);
        let comb: u128 = 0xF << (p.comb_bits - 4);
        return ((v.is_sign_negative() as u128) << (width as u32 - 1))
            | (comb << p.trail_bits)
            | (1u128 << (p.trail_bits - 1));
    }
    if v.is_infinite() {
        let p = bid_params(width);
        let comb: u128 = 0xF << (p.comb_bits - 4);
        return ((v.is_sign_negative() as u128) << (width as u32 - 1)) | (comb << p.trail_bits);
    }
    let (sign, digits, e10) = decimal_digits_of_f64(v);
    encode_bid_digits(sign, &digits, e10, width)
}

/// Encode an x87 80-bit float from a normalized `(bin_exp, mantissa)`
/// pair plus guard/sticky bits (round-to-nearest-even), handling
/// subnormals and overflow to infinity.
pub fn encode_f80(
    sign: bool,
    bin_exp_in: i32,
    mant_in: u64,
    guard_in: bool,
    sticky_in: bool,
) -> [u8; 16] {
    let mut out = [0u8; 16];
    let sign_bit: u16 = if sign { 0x8000 } else { 0 };
    if mant_in == 0 && !guard_in && !sticky_in {
        out[8..10].copy_from_slice(&sign_bit.to_le_bytes());
        return out;
    }
    let (mut bin_exp, mut mant, mut guard, mut sticky) = (bin_exp_in, mant_in, guard_in, sticky_in);
    let mut subnormal = false;
    if bin_exp < -16382 {
        subnormal = true;
        let s = (-16382 - bin_exp) as u32;
        let wide: u128 = ((mant as u128) << 2) | ((guard as u128) << 1) | (sticky as u128);
        let new_sticky = s + 1 >= 128 || (wide & ((1u128 << (s + 1)) - 1)) != 0;
        let new_guard = s + 1 < 128 && ((wide >> (s + 1)) & 1) != 0;
        mant = if s + 2 >= 128 {
            0
        } else {
            (wide >> (s + 2)) as u64
        };
        guard = new_guard;
        sticky = new_sticky;
        bin_exp = -16382;
    }
    if guard && (sticky || mant & 1 == 1) {
        mant = mant.wrapping_add(1);
        if mant == 0 {
            mant = 1u64 << 63;
            bin_exp += 1;
        }
    }
    let (exp_field, mant_field): (u16, u64) = if mant == 0 {
        (0, 0)
    } else if subnormal && bin_exp == -16382 && mant != (1u64 << 63) {
        (0, mant)
    } else if bin_exp > 16383 {
        (0x7fff, 1u64 << 63)
    } else {
        ((bin_exp + 16383) as u16, mant)
    };
    out[0..8].copy_from_slice(&mant_field.to_le_bytes());
    out[8..10].copy_from_slice(&(exp_field | sign_bit).to_le_bytes());
    out
}

/// Decode x87 80-bit bytes (as produced by `encode_f80`) to f64,
/// correctly rounded.
pub fn f80_to_f64(b: &[u8; 16]) -> f64 {
    let mant = u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8]));
    let se = u16::from_le_bytes(b[8..10].try_into().unwrap_or([0; 2]));
    let sign = se & 0x8000 != 0;
    let exp = (se & 0x7fff) as i32;
    let v = if exp == 0x7fff {
        if mant == (1u64 << 63) {
            f64::INFINITY
        } else {
            f64::NAN
        }
    } else if exp == 0 {
        // Subnormal or zero: value = mant * 2^(-16382-63).
        mant as f64 * 2f64.powi(-16445)
    } else {
        mant as f64 * 2f64.powi(exp - 16383 - 63)
    };
    if sign {
        -v
    } else {
        v
    }
}

/// Convert x87 80-bit extended bytes (as produced by `encode_f80`) to IEEE 754 binary128.
pub fn f80_to_ieee128(b: &[u8; 16]) -> u128 {
    let mant = u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8]));
    let se = u16::from_le_bytes(b[8..10].try_into().unwrap_or([0; 2]));
    let sign = ((se >> 15) & 1) as u128;
    let exp = (se & 0x7fff) as u32;
    if exp == 0 && mant == 0 {
        return sign << 127;
    }
    if exp == 0x7fff {
        let frac = ((mant & 0x7fff_ffff_ffff_ffff) as u128) << 49;
        return (sign << 127) | (0x7fffu128 << 112) | frac;
    }
    if exp == 0 {
        // Normalize x87 subnormal into IEEE binary128 normal (min f80 exp is -16382, well within f128).
        let lz = mant.leading_zeros();
        let shift = lz;
        let norm_mant = mant << shift;
        let f128_exp = (1u32.saturating_sub(shift)) as u128;
        let frac = ((norm_mant & 0x7fff_ffff_ffff_ffff) as u128) << 49;
        return (sign << 127) | (f128_exp << 112) | frac;
    }
    let frac = ((mant & 0x7fff_ffff_ffff_ffff) as u128) << 49;
    (sign << 127) | ((exp as u128) << 112) | frac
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
    Loc {
        line: u32,
        col: u32,
    },
    Block(Vec<Stmt>),
    Expr(Expr),
    Decl(Vec<VarDef>),
    If {
        cond: Expr,
        then: StmtId,
        els: Option<StmtId>,
    },
    While {
        cond: Expr,
        body: StmtId,
    },
    DoWhile {
        body: StmtId,
        cond: Expr,
    },
    For {
        init: Option<StmtId>,
        cond: Option<Expr>,
        step: Option<Expr>,
        body: StmtId,
    },
    Switch {
        tag: Expr,
        cases: Vec<CaseDef>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    Goto {
        label: String,
    },
    GotoExpr(Expr),
    Label {
        name: String,
        body: StmtId,
    },
    /// Nested `case`/`default` label inside a block in a case body (Duff
    /// device); `None` is `default`. Split into CaseDefs by
    /// parse_switch_body; leftover occurrences are no-ops in codegen.
    CaseLabel(Option<Expr>),
    /// Variable-length array: allocate `size * elem_size` bytes on the stack,
    /// store the base pointer in `sym`.
    Vla {
        sym: SymId,
        size: Expr,
        elem_size: usize,
    },
    /// Lexically scoped VLA block: saves stack pointer into `sp_save` on entry
    /// and restores it on exit (including `break`/`continue`/`goto`).
    VlaScope {
        sp_save: SymId,
        stmts: Vec<Stmt>,
    },
    /// Flat sequence of statements without introducing a lexical VLA block.
    Seq(Vec<Stmt>),
    /// Basic inline asm (no operands): template text emitted verbatim.
    InlineAsm(String),
    /// Extended inline asm with operands/clobbers/goto-labels.
    InlineAsmExt {
        template: String,
        outputs: Vec<AsmOperand>,
        inputs: Vec<AsmOperand>,
        clobbers: Vec<String>,
        labels: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct AsmOperand {
    pub constraint: String,
    pub name: Option<String>,
    pub expr: Box<Expr>,
}

#[derive(Debug, Clone)]
pub struct CaseDef {
    pub exprs: Vec<Expr>,
    pub is_default: bool,
    pub body: Stmt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefKind {
    #[default]
    None,
    LValue,
    RValue,
}

#[derive(Debug, Clone)]
pub struct Sym {
    pub name: String,
    pub ty: TypeId,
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
    /// Type qualifiers (`const`, `volatile`, `restrict`) along the type tree.
    pub qnode: QNode,
    /// Optional `__asm__("sym")` link name override.
    pub asm_name: Option<String>,
    /// True for block-scope VLA variables (slot holds base pointer).
    pub is_vla: bool,
    /// True when declared with `__attribute__((weak))`.
    pub is_weak: bool,
    /// Optional `__attribute__((visibility("...")))`.
    pub visibility: Option<String>,
    /// Optional `__attribute__((section("...")))`.
    pub section: Option<String>,
    /// True when declared with `noreturn` / `_Noreturn`.
    pub is_noreturn: bool,
    /// True when declared with `__attribute__((unused))` / `[[maybe_unused]]`.
    pub is_unused: bool,
    /// True when declared with `__attribute__((used))`.
    pub is_used: bool,
    pub is_register: bool,
    /// Source declaration line (for DWARF).
    pub decl_line: u32,
    /// C++ reference kind for variable/parameter symbols.
    pub ref_kind: RefKind,
    /// C++ parameter reference kinds for function symbols.
    pub param_ref_kinds: Vec<RefKind>,
    /// C++ return reference kind for function symbols.
    pub ret_ref_kind: RefKind,
}

impl Sym {
    pub fn link_name(&self) -> &str {
        self.asm_name.as_deref().unwrap_or(&self.name)
    }
    pub fn is_volatile(&self) -> bool {
        self.qnode.quals.is_volatile
    }
}

#[derive(Debug, Clone)]
pub struct FuncDef {
    pub name: String,
    pub sym: SymId,
    pub ret: TypeId,
    pub params: Vec<SymId>,
    pub body: Vec<Stmt>,
    pub frame_size: usize,
    /// Hidden first parameter holding the destination for struct returns >8 bytes.
    pub sret: Option<SymId>,
    /// Hidden 176-byte register save area for a variadic definition.
    pub va_area: Option<SymId>,
    /// Internal linkage (`static`): emitted as a local symbol.
    pub is_static: bool,
    /// `__attribute__((constructor[(prio)]))` -> `.init_array`
    pub constructor: Option<Option<u32>>,
    /// `__attribute__((destructor[(prio)]))` -> `.fini_array`
    pub destructor: Option<Option<u32>>,
    /// `__attribute__((always_inline))`
    pub always_inline: bool,
    /// `inline` specifier
    pub is_inline: bool,
    /// `__attribute__((noinline))`
    pub noinline: bool,
    /// Source definition line (for DWARF).
    pub line: u32,
    /// C++ return reference kind (`T&` / `T&&`).
    pub ret_ref_kind: RefKind,
    /// C++ `constexpr` function specifier.
    pub is_constexpr: bool,
    /// C++20 `consteval` function specifier.
    pub is_consteval: bool,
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

pub fn target_ptr_size(target: Target) -> usize {
    match target {
        Target::Arm | Target::X86 => 4,
        _ => 8,
    }
}

pub fn type_size(ty: &Type) -> usize {
    type_size_for(Target::X86_64, ty)
}

pub fn type_layout_for(target: Target, ty: &Type) -> (usize, usize) {
    let i64_align = if target == Target::X86 { 4 } else { 8 };
    match ty {
        Type::Void => (0, 1),
        Type::Bool | Type::I8 | Type::U8 => (1, 1),
        Type::I16 | Type::U16 => (2, 2),
        Type::I32 | Type::U32 | Type::F32 | Type::Decimal32 => (4, 4),
        Type::I64 | Type::U64 | Type::F64 | Type::Decimal64 => (8, i64_align),
        Type::I128 | Type::U128 | Type::Decimal128 => (16, 16),
        Type::BitInt(bits, _) => {
            let sz = match bits {
                0..=8 => 1,
                9..=16 => 2,
                17..=32 => 4,
                33..=64 => 8,
                _ => 16,
            };
            let al = match bits {
                0..=8 => 1,
                9..=16 => 2,
                17..=32 => 4,
                _ => i64_align,
            };
            (sz, al)
        }
        Type::F80 => match target {
            Target::X86 => (12, 4),
            Target::Arm => (8, 8),
            _ => (16, 16),
        },
        Type::Vector(e, n) => {
            let (es, ea) = type_layout_for(target, e);
            let sz = es * *n;
            (sz, sz.max(ea))
        }
        Type::Complex(e) => {
            let (es, ea) = type_layout_for(target, e);
            (2 * es, ea)
        }
        Type::Atomic(e) => type_layout_for(target, e),
        Type::Ptr(_) => {
            let p = target_ptr_size(target);
            (p, p)
        }
        Type::Array(e, Some(n)) => {
            let (es, ea) = type_layout_for(target, e);
            (es * n, ea)
        }
        Type::Array(e, None) | Type::Vla(e, _) => (0, type_align_for(target, e)),
        Type::Func { .. } => (0, 1),
        Type::Struct {
            fields: Some(f),
            is_union,
            align,
            packed,
            ..
        } => {
            let (sz, nat_al) = layout_struct_for(target, f, *is_union, *packed);
            let final_sz = match align {
                Some(a) if *a > 0 => align_up(sz, *a),
                _ => sz,
            };
            let final_al = match align {
                Some(a) => nat_al.max(*a),
                None => nat_al,
            };
            (final_sz, final_al)
        }
        Type::Struct { .. } => {
            let p = target_ptr_size(target);
            (p, p)
        }
    }
}

pub fn type_size_for(target: Target, ty: &Type) -> usize {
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
        Type::F80 => match target {
            Target::X86 => 12,
            Target::Arm => 8,
            _ => 16,
        },
        Type::Decimal32 => 4,
        Type::Decimal64 => 8,
        Type::Decimal128 => 16,
        Type::Vector(e, n) => type_size_for(target, e) * *n,
        Type::Complex(e) => 2 * type_size_for(target, e),
        Type::Atomic(e) => type_size_for(target, e),
        Type::Ptr(_) => target_ptr_size(target),
        Type::Array(e, Some(n)) => type_size_for(target, e) * n,
        // Incomplete/flexible array: contributes no bytes (its offset is
        // the tail padding point); sizeof(struct) uses this.
        Type::Array(e, None) | Type::Vla(e, _) => {
            let _ = e;
            0
        }
        Type::Func { .. } => 0,
        Type::Struct {
            fields: Some(f),
            is_union,
            align,
            packed,
            ..
        } => {
            let size = layout_struct_for(target, f, *is_union, *packed).0;
            match align {
                Some(a) if *a > 0 => align_up(size, *a),
                _ => size,
            }
        }
        Type::Struct { .. } => target_ptr_size(target),
    }
}

pub fn type_align(ty: &Type) -> usize {
    type_align_for(Target::X86_64, ty)
}

pub fn type_align_for(target: Target, ty: &Type) -> usize {
    let i64_align = if target == Target::X86 { 4 } else { 8 };
    match ty {
        Type::Void => 1,
        Type::Bool => 1,
        Type::I8 | Type::U8 => 1,
        Type::I16 | Type::U16 => 2,
        Type::F32 => 4,
        Type::I32 | Type::U32 => 4,
        Type::I64 | Type::U64 | Type::F64 => i64_align,
        Type::Ptr(_) => target_ptr_size(target),
        Type::I128 | Type::U128 => 16,
        Type::BitInt(bits, _) => match bits {
            0..=8 => 1,
            9..=16 => 2,
            17..=32 => 4,
            _ => i64_align,
        },
        Type::F80 => match target {
            Target::X86 => 4,
            Target::Arm => 8,
            _ => 16,
        },
        Type::Decimal32 => 4,
        Type::Decimal64 => i64_align,
        Type::Decimal128 => 16,
        Type::Vector(e, n) => (type_size_for(target, e) * *n).max(type_align_for(target, e)),
        Type::Complex(e) => type_align_for(target, e),
        Type::Atomic(e) => type_align_for(target, e),
        Type::Array(e, _) | Type::Vla(e, _) => type_align_for(target, e),
        Type::Func { .. } => 1,
        Type::Struct {
            fields: Some(f),
            is_union,
            align,
            packed,
            ..
        } => {
            let natural = layout_struct_for(target, f, *is_union, *packed).1;
            match align {
                Some(a) => natural.max(*a),
                None => natural,
            }
        }
        Type::Struct { .. } => target_ptr_size(target),
    }
}

pub fn field_align(f: &StructField) -> usize {
    field_align_for(Target::X86_64, f, false)
}

pub fn field_align_for(target: Target, f: &StructField, struct_packed: bool) -> usize {
    f.align
        .unwrap_or_else(|| {
            if struct_packed || f.packed {
                1
            } else {
                type_align_for(target, &f.ty)
            }
        })
        .max(1)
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
    compute_layout_for(Target::X86_64, fields, is_union, false)
}

pub fn compute_layout_for(
    target: Target,
    fields: &[StructField],
    is_union: bool,
    struct_packed: bool,
) -> Vec<FieldLayout> {
    let mut out = vec![];
    let mut bitpos = 0usize; // absolute bit offset (non-union)
    for f in fields {
        let (s, ty_align) = type_layout_for(target, &f.ty);
        let a = f
            .align
            .unwrap_or(if struct_packed || f.packed {
                1
            } else {
                ty_align
            })
            .max(1);
        if let Some(w) = f.bit_width {
            let unit_bytes = s.max(1);
            let unit_bits = unit_bytes * 8;
            if w == 0 {
                if !is_union {
                    bitpos = align_up(bitpos, unit_bits);
                }
                out.push(FieldLayout {
                    name: f.name.clone(),
                    ty: f.ty.clone(),
                    byte_off: bitpos / 8,
                    bit: Some((0, 0)),
                });
                continue;
            }
            if !is_union && !struct_packed && !f.packed {
                let off_in_unit = bitpos % unit_bits;
                if off_in_unit + w > unit_bits {
                    bitpos = align_up(bitpos, unit_bits);
                }
            }
            let total_bit = if is_union { 0 } else { bitpos };
            out.push(FieldLayout {
                name: f.name.clone(),
                ty: f.ty.clone(),
                byte_off: total_bit / 8,
                bit: Some((total_bit % 8, w)),
            });
            if !is_union {
                bitpos += w;
            }
            continue;
        }
        let byte = if is_union { 0 } else { bitpos.div_ceil(8) };
        let byte = if is_union { byte } else { align_up(byte, a) };
        out.push(FieldLayout {
            name: f.name.clone(),
            ty: f.ty.clone(),
            byte_off: byte,
            bit: None,
        });
        if !is_union {
            bitpos = (byte + s) * 8;
        }
    }
    out
}

pub fn layout_struct(fields: &[StructField], is_union: bool) -> (usize, usize) {
    layout_struct_for(Target::X86_64, fields, is_union, false)
}

pub fn layout_struct_for(
    target: Target,
    fields: &[StructField],
    is_union: bool,
    struct_packed: bool,
) -> (usize, usize) {
    let mut max_align = 1usize;
    let mut max_size = 0usize;
    let mut bitpos = 0usize;
    let mut end_bits = 0usize;
    let mut end = 0usize;
    for f in fields {
        let (s, ty_align) = type_layout_for(target, &f.ty);
        let a = f
            .align
            .unwrap_or(if struct_packed || f.packed {
                1
            } else {
                ty_align
            })
            .max(1);
        if f.bit_width != Some(0) {
            max_align = max_align.max(a);
        }
        max_size = max_size.max(s);
        if let Some(w) = f.bit_width {
            let unit_bytes = s.max(1);
            let unit_bits = unit_bytes * 8;
            if w == 0 {
                if !is_union {
                    bitpos = align_up(bitpos, unit_bits);
                }
                end_bits = end_bits.max(bitpos);
                continue;
            }
            if !is_union && !struct_packed && !f.packed {
                let off_in_unit = bitpos % unit_bits;
                if off_in_unit + w > unit_bits {
                    bitpos = align_up(bitpos, unit_bits);
                }
            }
            let total_bit = if is_union { 0 } else { bitpos };
            end_bits = end_bits.max((total_bit / 8) * 8 + w + (total_bit % 8));
            if !is_union {
                bitpos += w;
            }
            continue;
        }
        let byte = if is_union { 0 } else { bitpos.div_ceil(8) };
        let byte = if is_union { byte } else { align_up(byte, a) };
        end = end.max(byte + s);
        if !is_union {
            bitpos = (byte + s) * 8;
        }
    }
    let end_from_bits = end_bits.div_ceil(8);
    let size = if is_union {
        max_size
    } else {
        end.max(end_from_bits)
    };
    (align_up(size, max_align), max_align)
}

pub fn align_up(v: usize, a: usize) -> usize {
    if a == 0 {
        v
    } else if v.is_multiple_of(a) {
        v
    } else {
        v + a - v % a
    }
}

pub fn pointed_size(ty: &Type) -> usize {
    pointed_size_for(Target::X86_64, ty)
}

pub fn pointed_size_for(target: Target, ty: &Type) -> usize {
    match ty {
        Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _) => type_size_for(target, e),
        _ => 1,
    }
}

pub fn type_has_vla(ty: &Type) -> bool {
    match ty {
        Type::Vla(..) => true,
        Type::Array(e, _) | Type::Atomic(e) => type_has_vla(e),
        _ => false,
    }
}

pub fn has_const_member(ty: &Type) -> bool {
    match ty {
        Type::Struct {
            fields: Some(fs), ..
        } => fs
            .iter()
            .any(|f| f.quals.is_const || has_const_member(&f.ty)),
        Type::Array(e, _) | Type::Vla(e, _) => has_const_member(e),
        _ => false,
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
    matches!(
        ty,
        Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::I128
            | Type::U128
            | Type::Bool
            | Type::BitInt(..)
    ) || matches!(ty, Type::Atomic(e) if is_int_ty(e))
}

/// Struct returns larger than one register use a hidden pointer (sret).
pub fn is_big_struct(ty: &Type) -> bool {
    is_big_struct_for(Target::X86_64, ty)
}

pub fn is_big_struct_for(target: Target, ty: &Type) -> bool {
    matches!(ty, Type::Struct { .. }) && type_size_for(target, ty) > 8
}

/// Float class of an eightbyte chunk of `ty`: `Some(F32)` if every float
/// member overlapping it is `float`, `Some(F64)` if any is `double`,
/// `None` if the chunk is not all-float. Operates on the type as written
/// (nested struct fields must be present).
pub fn chunk_float_ty(ty: &Type, k: usize) -> Option<Type> {
    chunk_float_ty_for(Target::X86_64, ty, k)
}

pub fn chunk_float_ty_for(target: Target, ty: &Type, k: usize) -> Option<Type> {
    let (fields, is_union, packed) = match ty {
        Type::Struct {
            fields: Some(f),
            is_union,
            packed,
            ..
        } => (f, *is_union, *packed),
        _ => return None,
    };
    let (lo, hi) = (8 * k, 8 * k + 8);
    let mut found: Option<Type> = None;
    for l in compute_layout_for(target, fields, is_union, packed) {
        if l.bit.is_some() {
            return None;
        }
        let sz = type_size_for(target, &l.ty);
        let (a, b) = (l.byte_off, l.byte_off + sz);
        if a >= hi || b <= lo || sz == 0 {
            continue;
        }
        match &l.ty {
            Type::Struct { .. } => {
                for j in 0..sz.div_ceil(8) {
                    let (sa, sb) = (a + 8 * j, a + 8 * j + 8);
                    if sa >= hi || sb <= lo {
                        continue;
                    }
                    match chunk_float_ty_for(target, &l.ty, j) {
                        Some(Type::F64) => found = Some(Type::F64),
                        Some(_) => {
                            if found.is_none() {
                                found = Some(Type::F32);
                            }
                        }
                        None => return None,
                    }
                }
            }
            Type::Array(e, Some(n)) => {
                if *n == 0 {
                    return None;
                }
                match e.as_ref() {
                    Type::F32 => {
                        if found.is_none() {
                            found = Some(Type::F32);
                        }
                    }
                    Type::F64 => found = Some(Type::F64),
                    _ => return None,
                }
            }
            Type::F32 => {
                if found.is_none() {
                    found = Some(Type::F32);
                }
            }
            Type::F64 => found = Some(Type::F64),
            _ => return None,
        }
    }
    found
}

/// True if every eightbyte of `ty` holds only naturally-aligned integer
/// scalars (register class INTEGER in SysV terms).
fn chunk_is_int_for(target: Target, ty: &Type, k: usize) -> bool {
    let (fields, is_union, packed) = match ty {
        Type::Struct {
            fields: Some(f),
            is_union,
            packed,
            ..
        } => (f, *is_union, *packed),
        _ => return false,
    };
    let (lo, hi) = (8 * k, 8 * k + 8);
    let mut touched = false;
    for l in compute_layout_for(target, fields, is_union, packed) {
        if l.bit.is_some() {
            return false;
        }
        let sz = type_size_for(target, &l.ty);
        let (a, b) = (l.byte_off, l.byte_off + sz);
        if a >= hi || b <= lo || sz == 0 {
            continue;
        }
        touched = true;
        match &l.ty {
            Type::Struct { .. } => {
                for j in 0..sz.div_ceil(8) {
                    let (sa, sb) = (a + 8 * j, a + 8 * j + 8);
                    if sa >= hi || sb <= lo {
                        continue;
                    }
                    if !chunk_is_int_for(target, &l.ty, j) {
                        return false;
                    }
                }
            }
            Type::Array(e, Some(n)) => {
                if *n == 0 || (!is_int_ty(e) && !matches!(e.as_ref(), Type::Ptr(_) | Type::F32)) {
                    return false;
                }
                if a % type_align_for(target, e).max(1) != 0 {
                    return false;
                }
                let _ = n;
            }
            t if is_int_ty(t) || matches!(t, Type::Ptr(_) | Type::F32) => {
                if a % type_align_for(target, t).max(1) != 0 {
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
    struct_return_mem_for(Target::X86_64, ty)
}

pub fn struct_return_mem_for(target: Target, ty: &Type) -> bool {
    if !matches!(ty, Type::Struct { .. }) {
        return false;
    }
    let size = type_size_for(target, ty);
    if size > 16 {
        return true;
    }
    for k in 0..size.div_ceil(8) {
        if chunk_float_ty_for(target, ty, k).is_none() && !chunk_is_int_for(target, ty, k) {
            return true;
        }
    }
    false
}

/// Decimal width (32/64/128) of a type, stripping `_Atomic`.
pub fn decimal_width(ty: &Type) -> Option<u8> {
    match ty {
        Type::Decimal32 => Some(32),
        Type::Decimal64 => Some(64),
        Type::Decimal128 => Some(128),
        Type::Atomic(e) => decimal_width(e),
        _ => None,
    }
}

pub fn is_decimal_ty(ty: &Type) -> bool {
    decimal_width(ty).is_some()
}

/// Implemented x86 intrinsics: (name without `_mm_`/`__builtin_ia32_`
/// prefix, result type code, parameter type codes).
/// Type codes: V=__m128, D=__m128d, I=__m128i, pf=pd=pi=const ptrs,
/// vf/vd/vi=mutable ptrs, f32/f64, i32/i64/u32/u64, imm=int const.
pub const IA32_TABLE: &[(&str, &str, &[&str])] = &[
    ("load_ps", "V", &["pf"]),
    ("loadu_ps", "V", &["pf"]),
    ("store_ps", "void", &["vf", "V"]),
    ("storeu_ps", "void", &["vf", "V"]),
    ("load_pd", "D", &["pd"]),
    ("loadu_pd", "D", &["pd"]),
    ("store_pd", "void", &["vd", "D"]),
    ("storeu_pd", "void", &["vd", "D"]),
    ("load_si128", "I", &["pi"]),
    ("loadu_si128", "I", &["pi"]),
    ("store_si128", "void", &["vi", "I"]),
    ("storeu_si128", "void", &["vi", "I"]),
    ("loadl_epi64", "I", &["pi"]),
    ("loadh_epi64", "I", &["I", "pi"]),
    ("storel_epi64", "void", &["vi", "I"]),
    ("storeh_epi64", "void", &["vi", "I"]),
    ("loadl_ps", "V", &["pf"]),
    ("loadh_ps", "V", &["V", "pf"]),
    ("loadl_pd", "D", &["pd"]),
    ("loadh_pd", "D", &["D", "pd"]),
    ("storel_ps", "void", &["vf", "V"]),
    ("storeh_ps", "void", &["vf", "V"]),
    ("storel_pd", "void", &["vd", "D"]),
    ("storeh_pd", "void", &["vd", "D"]),
    ("lddqu_si128", "I", &["pi"]),
    ("setzero_ps", "V", &[]),
    ("setzero_si128", "I", &[]),
    ("setzero_pd", "D", &[]),
    ("set_ps", "V", &["f32", "f32", "f32", "f32"]),
    ("set_pd", "D", &["f64", "f64"]),
    ("set_epi32", "I", &["i32", "i32", "i32", "i32"]),
    ("set_epi64x", "I", &["i64", "i64"]),
    (
        "set_epi16",
        "I",
        &["i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32"],
    ),
    (
        "set_epi8",
        "I",
        &[
            "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32",
            "i32", "i32", "i32", "i32",
        ],
    ),
    ("setr_ps", "V", &["f32", "f32", "f32", "f32"]),
    ("setr_pd", "D", &["f64", "f64"]),
    ("setr_epi32", "I", &["i32", "i32", "i32", "i32"]),
    ("setr_epi64x", "I", &["i64", "i64"]),
    (
        "setr_epi16",
        "I",
        &["i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32"],
    ),
    (
        "setr_epi8",
        "I",
        &[
            "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32", "i32",
            "i32", "i32", "i32", "i32",
        ],
    ),
    ("set_ss", "V", &["f32"]),
    ("set_sd", "D", &["f64"]),
    ("set1_ps", "V", &["f32"]),
    ("set1_pd", "D", &["f64"]),
    ("set1_epi32", "I", &["i32"]),
    ("set1_epi16", "I", &["i32"]),
    ("set1_epi8", "I", &["i32"]),
    ("set1_epi64x", "I", &["i64"]),
    ("castps_si128", "I", &["V"]),
    ("castsi128_ps", "V", &["I"]),
    ("castpd_ps", "V", &["D"]),
    ("castps_pd", "D", &["V"]),
    ("castsi128_pd", "D", &["I"]),
    ("castpd_si128", "I", &["D"]),
    ("add_ps", "V", &["V", "V"]),
    ("sub_ps", "V", &["V", "V"]),
    ("mul_ps", "V", &["V", "V"]),
    ("div_ps", "V", &["V", "V"]),
    ("min_ps", "V", &["V", "V"]),
    ("max_ps", "V", &["V", "V"]),
    ("sqrt_ps", "V", &["V"]),
    ("rsqrt_ps", "V", &["V"]),
    ("rcp_ps", "V", &["V"]),
    ("add_pd", "D", &["D", "D"]),
    ("sub_pd", "D", &["D", "D"]),
    ("mul_pd", "D", &["D", "D"]),
    ("div_pd", "D", &["D", "D"]),
    ("min_pd", "D", &["D", "D"]),
    ("max_pd", "D", &["D", "D"]),
    ("sqrt_pd", "D", &["D"]),
    ("add_ss", "V", &["V", "V"]),
    ("sub_ss", "V", &["V", "V"]),
    ("mul_ss", "V", &["V", "V"]),
    ("div_ss", "V", &["V", "V"]),
    ("min_ss", "V", &["V", "V"]),
    ("max_ss", "V", &["V", "V"]),
    ("sqrt_ss", "V", &["V"]),
    ("rsqrt_ss", "V", &["V"]),
    ("rcp_ss", "V", &["V"]),
    ("add_sd", "D", &["D", "D"]),
    ("sub_sd", "D", &["D", "D"]),
    ("mul_sd", "D", &["D", "D"]),
    ("div_sd", "D", &["D", "D"]),
    ("min_sd", "D", &["D", "D"]),
    ("max_sd", "D", &["D", "D"]),
    ("sqrt_sd", "D", &["D"]),
    ("cmpeq_ps", "V", &["V", "V"]),
    ("cmpneq_ps", "V", &["V", "V"]),
    ("cmplt_ps", "V", &["V", "V"]),
    ("cmple_ps", "V", &["V", "V"]),
    ("cmpgt_ps", "V", &["V", "V"]),
    ("cmpge_ps", "V", &["V", "V"]),
    ("cmpeq_pd", "D", &["D", "D"]),
    ("cmpneq_pd", "D", &["D", "D"]),
    ("cmplt_pd", "D", &["D", "D"]),
    ("cmple_pd", "D", &["D", "D"]),
    ("cmpgt_pd", "D", &["D", "D"]),
    ("cmpge_pd", "D", &["D", "D"]),
    ("cmpeq_ss", "V", &["V", "V"]),
    ("cmpneq_ss", "V", &["V", "V"]),
    ("cmplt_ss", "V", &["V", "V"]),
    ("cmple_ss", "V", &["V", "V"]),
    ("cmpgt_ss", "V", &["V", "V"]),
    ("cmpge_ss", "V", &["V", "V"]),
    ("cmpeq_sd", "D", &["D", "D"]),
    ("cmpneq_sd", "D", &["D", "D"]),
    ("cmplt_sd", "D", &["D", "D"]),
    ("cmple_sd", "D", &["D", "D"]),
    ("cmpgt_sd", "D", &["D", "D"]),
    ("cmpge_sd", "D", &["D", "D"]),
    ("add_epi8", "I", &["I", "I"]),
    ("add_epi16", "I", &["I", "I"]),
    ("add_epi32", "I", &["I", "I"]),
    ("add_epi64", "I", &["I", "I"]),
    ("sub_epi8", "I", &["I", "I"]),
    ("sub_epi16", "I", &["I", "I"]),
    ("sub_epi32", "I", &["I", "I"]),
    ("sub_epi64", "I", &["I", "I"]),
    ("mul_epu32", "I", &["I", "I"]),
    ("mulhi_epu16", "I", &["I", "I"]),
    ("mulhi_epi16", "I", &["I", "I"]),
    ("mullo_epi32", "I", &["I", "I"]),
    ("mullo_epi16", "I", &["I", "I"]),
    ("mulhrs_epi16", "I", &["I", "I"]),
    ("madd_epi16", "I", &["I", "I"]),
    ("maddubs_epi16", "I", &["I", "I"]),
    ("avg_epu8", "I", &["I", "I"]),
    ("avg_epu16", "I", &["I", "I"]),
    ("abs_epi8", "I", &["I"]),
    ("abs_epi16", "I", &["I"]),
    ("abs_epi32", "I", &["I"]),
    ("min_epu8", "I", &["I", "I"]),
    ("max_epu8", "I", &["I", "I"]),
    ("min_epi8", "I", &["I", "I"]),
    ("max_epi8", "I", &["I", "I"]),
    ("min_epu16", "I", &["I", "I"]),
    ("max_epu16", "I", &["I", "I"]),
    ("min_epi16", "I", &["I", "I"]),
    ("max_epi16", "I", &["I", "I"]),
    ("min_epi32", "I", &["I", "I"]),
    ("max_epi32", "I", &["I", "I"]),
    ("sad_epu8", "I", &["I", "I"]),
    ("and_si128", "I", &["I", "I"]),
    ("andnot_si128", "I", &["I", "I"]),
    ("or_si128", "I", &["I", "I"]),
    ("xor_si128", "I", &["I", "I"]),
    ("cmpeq_epi8", "I", &["I", "I"]),
    ("cmpeq_epi16", "I", &["I", "I"]),
    ("cmpeq_epi32", "I", &["I", "I"]),
    ("cmpeq_epi64", "I", &["I", "I"]),
    ("cmpgt_epi8", "I", &["I", "I"]),
    ("cmpgt_epi16", "I", &["I", "I"]),
    ("cmpgt_epi32", "I", &["I", "I"]),
    ("cmpgt_epi64", "I", &["I", "I"]),
    ("slli_epi8", "I", &["I", "imm"]),
    ("slli_epi16", "I", &["I", "imm"]),
    ("slli_epi32", "I", &["I", "imm"]),
    ("slli_epi64", "I", &["I", "imm"]),
    ("srli_epi8", "I", &["I", "imm"]),
    ("srli_epi16", "I", &["I", "imm"]),
    ("srli_epi32", "I", &["I", "imm"]),
    ("srli_epi64", "I", &["I", "imm"]),
    ("srai_epi16", "I", &["I", "imm"]),
    ("srai_epi32", "I", &["I", "imm"]),
    ("sll_epi8", "I", &["I", "I"]),
    ("sll_epi16", "I", &["I", "I"]),
    ("sll_epi32", "I", &["I", "I"]),
    ("sll_epi64", "I", &["I", "I"]),
    ("srl_epi8", "I", &["I", "I"]),
    ("srl_epi16", "I", &["I", "I"]),
    ("srl_epi32", "I", &["I", "I"]),
    ("srl_epi64", "I", &["I", "I"]),
    ("sra_epi16", "I", &["I", "I"]),
    ("sra_epi32", "I", &["I", "I"]),
    ("slli_si128", "I", &["I", "imm"]),
    ("srli_si128", "I", &["I", "imm"]),
    ("shuffle_ps", "V", &["V", "V", "imm"]),
    ("shuffle_pd", "D", &["D", "D", "imm"]),
    ("shuffle_epi32", "I", &["I", "imm"]),
    ("shufflehi_epi16", "I", &["I", "imm"]),
    ("shufflelo_epi16", "I", &["I", "imm"]),
    ("alignr_epi8", "I", &["I", "I", "imm"]),
    ("blend_ps", "V", &["V", "V", "imm"]),
    ("blend_pd", "D", &["D", "D", "imm"]),
    ("round_ps", "V", &["V", "imm"]),
    ("round_pd", "D", &["D", "imm"]),
    ("round_ss", "V", &["V", "V", "imm"]),
    ("round_sd", "D", &["D", "D", "imm"]),
    ("unpacklo_ps", "V", &["V", "V"]),
    ("unpackhi_ps", "V", &["V", "V"]),
    ("unpacklo_pd", "D", &["D", "D"]),
    ("unpackhi_pd", "D", &["D", "D"]),
    ("unpacklo_epi8", "I", &["I", "I"]),
    ("unpackhi_epi8", "I", &["I", "I"]),
    ("unpacklo_epi16", "I", &["I", "I"]),
    ("unpackhi_epi16", "I", &["I", "I"]),
    ("unpacklo_epi32", "I", &["I", "I"]),
    ("unpackhi_epi32", "I", &["I", "I"]),
    ("unpacklo_epi64", "I", &["I", "I"]),
    ("unpackhi_epi64", "I", &["I", "I"]),
    ("mov_ps", "V", &["V"]),
    ("mov_pd", "D", &["D"]),
    ("move_ss", "V", &["V", "V"]),
    ("move_sd", "D", &["D", "D"]),
    ("movhl_ps", "V", &["V", "V"]),
    ("movlh_ps", "V", &["V", "V"]),
    ("movelh_ps", "V", &["V", "V"]),
    ("movemask_ps", "i32", &["V"]),
    ("movemask_pd", "i32", &["D"]),
    ("movemask_epi8", "i32", &["I"]),
    ("extract_ps", "i32", &["V", "imm"]),
    ("insert_epi32", "I", &["I", "i32", "imm"]),
    ("insert_epi16", "I", &["I", "i32", "imm"]),
    ("extract_epi32", "i32", &["I", "imm"]),
    ("cvtps_pd", "D", &["V"]),
    ("cvtpd_ps", "V", &["D"]),
    ("cvtps_epi32", "I", &["V"]),
    ("cvttps_epi32", "I", &["V"]),
    ("cvtpd_epi32", "I", &["D"]),
    ("cvttpd_epi32", "I", &["D"]),
    ("cvtepi32_ps", "V", &["I"]),
    ("cvtepi32_pd", "D", &["I"]),
    ("cvtlo_pd", "D", &["V", "D"]),
    ("cvthigh_pd", "D", &["V", "D"]),
    ("cvtlo_ps", "V", &["D", "V"]),
    ("cvthigh_ps", "V", &["D", "V"]),
    ("cvtss_si32", "i32", &["V"]),
    ("cvttss_si32", "i32", &["V"]),
    ("cvtsd_si32", "i32", &["D"]),
    ("cvttsd_si32", "i32", &["D"]),
    ("cvtsi32_ss", "V", &["V", "i32"]),
    ("cvtsi32_sd", "D", &["D", "i32"]),
    ("cvtss_f32", "f32", &["V"]),
    ("cvtsd_f64", "f64", &["D"]),
    ("cvtsd_ss", "V", &["V", "D"]),
    ("cvtss_sd", "D", &["D", "V"]),
    ("cvtsi64_si128", "I", &["i64"]),
    ("cvtsi128_si64", "i64", &["I"]),
    ("cvtsi32_si128", "I", &["i32"]),
    ("cvtsi128_si32", "i32", &["I"]),
    ("cvtepi8_epi16", "I", &["I"]),
    ("cvtepi8_epi32", "I", &["I"]),
    ("cvtepi16_epi32", "I", &["I"]),
    ("cvtepi32_epi64", "I", &["I"]),
    ("cvtepu8_epi16", "I", &["I"]),
    ("cvtepu8_epi32", "I", &["I"]),
    ("cvtepu16_epi32", "I", &["I"]),
    ("cvtepu32_epi64", "I", &["I"]),
    ("packus_epi16", "I", &["I", "I"]),
    ("packss_epi16", "I", &["I", "I"]),
    ("packus_epi32", "I", &["I", "I"]),
    ("packs_epi32", "I", &["I", "I"]),
    ("packssdw", "I", &["I", "I"]),
    ("sign_epi8", "I", &["I", "I"]),
    ("sign_epi16", "I", &["I", "I"]),
    ("sign_epi32", "I", &["I", "I"]),
    ("shuffle_epi8", "I", &["I", "I"]),
    ("hadd_ps", "V", &["V", "V"]),
    ("hadd_pd", "D", &["D", "D"]),
    ("hsub_ps", "V", &["V", "V"]),
    ("hsub_pd", "D", &["D", "D"]),
    ("addsub_ps", "V", &["V", "V"]),
    ("addsub_pd", "D", &["D", "D"]),
    ("stream_ps", "void", &["vf", "V"]),
    ("stream_pd", "void", &["vd", "D"]),
    ("stream_si128", "void", &["vi", "I"]),
    ("sfence", "void", &[]),
    ("mfence", "void", &[]),
    ("lfence", "void", &[]),
    ("pause", "void", &[]),
    ("empty", "void", &[]),
    ("prefetch", "void", &["cptr", "imm"]),
    ("malloc", "ptr", &["u64", "u64"]),
    ("free", "void", &["ptr"]),
    ("bswap_si128", "I", &["I"]),
    ("popcnt_u32", "u32", &["u32"]),
    ("popcnt_u64", "u64", &["u64"]),
    ("lzcnt_u16", "u32", &["u32"]),
    ("lzcnt_u32", "u32", &["u32"]),
    ("lzcnt_u64", "u64", &["u64"]),
    ("tzcnt_u16", "u32", &["u32"]),
    ("tzcnt_u32", "u32", &["u32"]),
    ("tzcnt_u64", "u64", &["u64"]),
];

/// Map a type code from `IA32_TABLE` to a `Type`.
pub fn ia32_code_ty(code: &str) -> Type {
    match code {
        "V" => Type::Vector(std::rc::Rc::new(Type::F32), 4),
        "D" => Type::Vector(std::rc::Rc::new(Type::F64), 2),
        "I" => Type::Vector(std::rc::Rc::new(Type::I64), 2),
        "pf" => Type::Ptr(std::rc::Rc::new(Type::F32)),
        "pd" => Type::Ptr(std::rc::Rc::new(Type::F64)),
        "pi" => Type::Ptr(std::rc::Rc::new(Type::Vector(
            std::rc::Rc::new(Type::I64),
            2,
        ))),
        "vf" => Type::Ptr(std::rc::Rc::new(Type::F32)),
        "vd" => Type::Ptr(std::rc::Rc::new(Type::F64)),
        "vi" => Type::Ptr(std::rc::Rc::new(Type::Vector(
            std::rc::Rc::new(Type::I64),
            2,
        ))),
        "f32" => Type::F32,
        "f64" => Type::F64,
        "i32" | "imm" => Type::I32,
        "i64" => Type::I64,
        "u32" => Type::U32,
        "u64" => Type::U64,
        "ptr" | "cptr" => Type::Ptr(std::rc::Rc::new(Type::Void)),
        _ => Type::Void,
    }
}

/// C spelling of an `IA32_TABLE` type code (for header generation).
pub fn ia32_code_spelling(code: &str) -> &'static str {
    match code {
        "V" => "__m128",
        "D" => "__m128d",
        "I" => "__m128i",
        "pf" => "const float*",
        "pd" => "const double*",
        "pi" => "const __m128i*",
        "vf" => "float*",
        "vd" => "double*",
        "vi" => "__m128i*",
        "f32" => "float",
        "f64" => "double",
        "i32" | "imm" => "int",
        "i64" => "long long",
        "u32" => "unsigned int",
        "u64" => "unsigned long",
        "ptr" => "void*",
        "cptr" => "const void*",
        _ => "void",
    }
}

pub fn is_double_ty(ty: &Type) -> bool {
    matches!(ty, Type::F32 | Type::F64 | Type::F80)
        || matches!(ty, Type::Atomic(e) if is_double_ty(e))
}

pub fn is_signed_ty(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::I128
            | Type::F32
            | Type::F64
            | Type::Void
            | Type::BitInt(_, true)
    ) || matches!(ty, Type::Atomic(e) if is_signed_ty(e))
}

/// Interned type handle (`TypeId(u32)`) for O(1) equality and compact storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(pub u32);

pub const TID_VOID: TypeId = TypeId(0);
pub const TID_BOOL: TypeId = TypeId(1);
pub const TID_I8: TypeId = TypeId(2);
pub const TID_U8: TypeId = TypeId(3);
pub const TID_I16: TypeId = TypeId(4);
pub const TID_U16: TypeId = TypeId(5);
pub const TID_I32: TypeId = TypeId(6);
pub const TID_U32: TypeId = TypeId(7);
pub const TID_I64: TypeId = TypeId(8);
pub const TID_U64: TypeId = TypeId(9);
pub const TID_I128: TypeId = TypeId(10);
pub const TID_U128: TypeId = TypeId(11);
pub const TID_F32: TypeId = TypeId(12);
pub const TID_F64: TypeId = TypeId(13);
pub const TID_F80: TypeId = TypeId(14);

/// Deduplicating type interner avoiding repeated deep `Type` clones.
#[derive(Clone)]
pub struct TypeInterner {
    types: Vec<TRef>,
    by_key: std::collections::HashMap<String, TypeId>,
}

impl Default for TypeInterner {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeInterner {
    pub fn new() -> Self {
        let mut ti = Self {
            types: Vec::with_capacity(64),
            by_key: std::collections::HashMap::new(),
        };
        for t in [
            Type::Void,
            Type::Bool,
            Type::I8,
            Type::U8,
            Type::I16,
            Type::U16,
            Type::I32,
            Type::U32,
            Type::I64,
            Type::U64,
            Type::I128,
            Type::U128,
            Type::F32,
            Type::F64,
            Type::F80,
        ] {
            ti.intern(t);
        }
        ti
    }

    pub fn prim_id(ty: &Type) -> Option<TypeId> {
        Some(match ty {
            Type::Void => TID_VOID,
            Type::Bool => TID_BOOL,
            Type::I8 => TID_I8,
            Type::U8 => TID_U8,
            Type::I16 => TID_I16,
            Type::U16 => TID_U16,
            Type::I32 => TID_I32,
            Type::U32 => TID_U32,
            Type::I64 => TID_I64,
            Type::U64 => TID_U64,
            Type::I128 => TID_I128,
            Type::U128 => TID_U128,
            Type::F32 => TID_F32,
            Type::F64 => TID_F64,
            Type::F80 => TID_F80,
            _ => return None,
        })
    }

    pub fn intern(&mut self, ty: Type) -> TypeId {
        if let Some(pid) = Self::prim_id(&ty) {
            if (pid.0 as usize) < self.types.len() {
                return pid;
            }
        }
        let mut key = String::with_capacity(32);
        type_intern_key(&ty, &mut key);
        if let Some(&id) = self.by_key.get(&key) {
            return id;
        }
        let id = TypeId(self.types.len() as u32);
        self.types.push(Rc::new(ty));
        self.by_key.insert(key, id);
        id
    }

    pub fn get(&self, id: TypeId) -> &TRef {
        &self.types[id.0 as usize]
    }

    pub fn ty(&self, id: TypeId) -> &Type {
        &self.types[id.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
}

fn type_intern_key(ty: &Type, out: &mut String) {
    use std::fmt::Write;
    if let Some(pid) = TypeInterner::prim_id(ty) {
        let _ = write!(out, "p{}", pid.0);
        return;
    }
    match ty {
        Type::Ptr(e) => {
            out.push('*');
            type_intern_key(e, out);
        }
        Type::Array(e, n) => {
            let _ = write!(out, "[{:?};", n);
            type_intern_key(e, out);
            out.push(']');
        }
        Type::Vla(e, s) => {
            let _ = write!(out, "v{};", s);
            type_intern_key(e, out);
        }
        Type::Func {
            ret,
            params,
            varargs,
        } => {
            out.push('(');
            for p in params {
                type_intern_key(p, out);
                out.push(',');
            }
            let _ = write!(out, "{})->", *varargs as u8);
            type_intern_key(ret, out);
        }
        Type::Struct {
            name,
            fields,
            is_union,
            align,
            packed,
        } => {
            let ptr = fields.as_ref().map_or(0usize, |f| Rc::as_ptr(f) as usize);
            let _ = write!(
                out,
                "S{}:{:?}:{}:{:?}:{}",
                *is_union as u8, name, ptr, align, *packed as u8
            );
        }
        other => {
            let _ = write!(out, "{:?}", other);
        }
    }
}

/// Chunked O(1) bump/arena allocator for frontend AST nodes.
#[derive(Clone)]
pub struct AstArena<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

const ARENA_CHUNK_SHIFT: usize = 8;
const ARENA_CHUNK_CAP: usize = 1 << ARENA_CHUNK_SHIFT;
const ARENA_CHUNK_MASK: usize = ARENA_CHUNK_CAP - 1;

impl<T> Default for AstArena<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

impl<T> AstArena<T> {
    pub fn with_chunk_cap(_chunk_cap: usize) -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn alloc(&mut self, val: T) -> u32 {
        if self.chunks.is_empty() || self.chunks.last().unwrap().len() >= ARENA_CHUNK_CAP {
            self.chunks.push(Vec::with_capacity(ARENA_CHUNK_CAP));
        }
        let idx = self.len as u32;
        self.chunks.last_mut().unwrap().push(val);
        self.len += 1;
        idx
    }

    pub fn get(&self, idx: u32) -> &T {
        let i = idx as usize;
        &self.chunks[i >> ARENA_CHUNK_SHIFT][i & ARENA_CHUNK_MASK]
    }

    pub fn get_mut(&mut self, idx: u32) -> &mut T {
        let i = idx as usize;
        &mut self.chunks[i >> ARENA_CHUNK_SHIFT][i & ARENA_CHUNK_MASK]
    }

    pub fn get_cloned(&self, idx: u32) -> T
    where
        T: Clone,
    {
        self.get(idx).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, ty: Type) -> StructField {
        StructField {
            name: name.into(),
            ty,
            align: None,
            bit_width: None,
            bit_offset: 0,
            quals: Quals::default(),
            qnode: QNode::default(),
            packed: false,
        }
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
        let ty = Type::Struct {
            name: None,
            fields: Some(Rc::new(fields.clone())),
            is_union: false,
            align: None,
            packed: false,
        };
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
        let ty = Type::Struct {
            name: None,
            fields: Some(Rc::new(fields.clone())),
            is_union: false,
            align: None,
            packed: false,
        };
        assert_eq!(type_size(&ty), 4);
        let lay = compute_layout(&fields, false);
        assert_eq!(lay[1].byte_off, 4);
    }

    #[test]
    fn union_size_is_largest_member() {
        let fields = vec![
            field("c", Type::Array(Rc::new(Type::I8), Some(5))),
            field("x", Type::I32),
        ];
        let ty = Type::Struct {
            name: None,
            fields: Some(Rc::new(fields)),
            is_union: true,
            align: None,
            packed: false,
        };
        // largest member is 5 bytes, rounded up to alignment 4 -> 8
        assert_eq!(type_size(&ty), 8);
    }

    #[test]
    fn ilp32_and_packed_layouts() {
        let ptr = Type::Ptr(Rc::new(Type::Void));
        assert_eq!(type_size_for(Target::X86, &ptr), 4);
        assert_eq!(type_align_for(Target::X86, &ptr), 4);
        assert_eq!(type_size_for(Target::Arm, &ptr), 4);
        assert_eq!(type_align_for(Target::Arm, &ptr), 4);
        assert_eq!(type_align_for(Target::X86, &Type::I64), 4);
        assert_eq!(type_align_for(Target::Arm, &Type::I64), 8);
        assert_eq!(type_size_for(Target::X86, &Type::F80), 12);
        assert_eq!(type_align_for(Target::X86, &Type::F80), 4);
        assert_eq!(type_size_for(Target::Arm, &Type::F80), 8);
        assert_eq!(type_align_for(Target::Arm, &Type::F80), 8);

        let pf = vec![field("a", Type::I8), field("b", Type::I32)];
        let packed = Type::Struct {
            name: None,
            fields: Some(Rc::new(pf)),
            is_union: false,
            align: None,
            packed: true,
        };
        assert_eq!(type_align(&packed), 1);
        assert_eq!(type_size(&packed), 5);
    }

    #[test]
    fn ast_arena_alloc_across_chunk_boundary() {
        let mut arena: AstArena<Expr> = AstArena::default();
        assert!(arena.is_empty());
        let mut ids = Vec::with_capacity(600);
        for i in 0..600i64 {
            ids.push(arena.alloc(Expr::Int(i)));
        }
        assert_eq!(arena.len(), 600);
        for (i, &id) in ids.iter().enumerate() {
            assert!(matches!(arena.get(id), Expr::Int(v) if *v == i as i64));
        }
        *arena.get_mut(ids[300]) = Expr::Int(42_000);
        assert!(matches!(arena.get_cloned(ids[300]), Expr::Int(42_000)));
    }
}
