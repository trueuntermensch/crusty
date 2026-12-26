// src/codegen.rs - target-independent AST walker over a stack-machine model
use crate::ast::*;
use crate::backend::{i128_helper_label_for, is_sse, Arg, Backend, Target};
use crate::parser::Parser;
use std::collections::{BTreeMap, HashSet};

fn is_scalar_int_or_float_ty(ty: &Type) -> bool {
    matches!(ty, Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32
        | Type::I64 | Type::U64 | Type::I128 | Type::U128 | Type::Bool
        | Type::F32 | Type::F64 | Type::F80)
}

#[derive(Debug, Clone)]
pub struct CodeGenOpts {
    pub pic: bool,
    pub opt_level: u8,
    pub debug_info: bool,
    pub no_sse: bool,
    pub no_red_zone: bool,
    pub mcmodel_kernel: bool,
    pub patchable_fn_entry: Option<(u32, u32)>,
    /// Emit raw machine bytes directly for supported IR functions (bypassing
    /// `.s` text formatting and parsing). Used when compiling straight to `.o`.
    pub direct_elf: bool,
    /// Emit `.crusty_dbg_*` metadata directives for the internal DWARF builder.
    pub emit_dwarf_meta: bool,
    /// Embed serialized `.crusty.ir` section for `-flto`.
    pub lto: bool,
    /// Output path for `-fprofile-generate`.
    pub pgo_gen: Option<String>,
    /// Loaded profile for `-fprofile-use`.
    pub pgo_use: Option<crate::lto_pgo::PgoProfile>,
    /// Unique translation unit ID for PGO runtime symbols.
    pub tu_id: usize,
    /// Default symbol visibility from `-fvisibility=...`.
    pub default_visibility: Option<String>,
}

impl Default for CodeGenOpts {
    fn default() -> Self {
        Self {
            pic: false,
            opt_level: 2,
            debug_info: false,
            no_sse: false,
            no_red_zone: false,
            mcmodel_kernel: false,
            patchable_fn_entry: None,
            direct_elf: false,
            emit_dwarf_meta: false,
            lto: false,
            pgo_gen: None,
            pgo_use: None,
            tu_id: 0,
            default_visibility: None,
        }
    }
}

pub struct CodeGen<'a> {
    pub b: Box<dyn Backend>,
    pub parser: &'a Parser,
    target: Target,
    pub labels: usize,
    pub break_stack: Vec<(String, usize)>,
    pub cont_stack: Vec<(String, usize, usize)>,
    vla_stack: Vec<SymId>,
    pub sw_depth: usize,
    pub data_lines: Vec<String>,
    pub rodata: Vec<(String, Vec<u8>)>,
    pub str_n: usize,
    sp_off: usize,
    cur_ret: Type,
    cur_sret: Option<usize>,
    reg_of: Vec<Option<usize>>,
    freg_of: Vec<Option<usize>>,
    fp_syms: Vec<(usize, usize)>,
    /// Hidden register save area + named gp/fp counts for the current variadic function.
    va_info: Option<(usize, u32, u32)>,
    cur_name: String,
    lgt_scopes: Vec<std::collections::HashMap<String, String>>,
    lgt_seq: usize,
    pic: bool,
    /// Bytes pushed for saved callee registers mod 16 (x86-64 call alignment base).
    align_base: usize,
    /// Optimisation level from -O: 0=none, 1=folding only, 2=+regalloc/sign opt.
    opt_level: u8,
    /// Deduped f64 bit-pattern constants for the x86-64 direct FP path.
    fp_consts: Vec<(String, u64)>,
    /// Deduped 80-bit long double literal constants.
    f80_consts: Vec<(String, [u8; 16])>,
    /// Wide string literal data lines (complete `label:` + directive text).
    wide_consts: Vec<String>,
    /// Loop-invariant FP constants held in callee-saved xmm regs (x86-64).
    fp_const_regs: std::collections::HashMap<u64, u32>,
    fp_const_map: std::collections::HashMap<u64, String>,
    /// Set when generation aborted via a panic converted to an error by
    /// `gen_program_opt` (unsupported construct); drivers must report it
    /// instead of emitting `finish()` output.
    /// Emit DWARF `.file`/`.loc` and `.cfi_*` directives when `-g` is active.
    debug_info: bool,
    /// Strict general-regs-only mode (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`).
    no_sse: bool,
    /// Disallow x86-64 red zone (`-mno-red-zone`).
    no_red_zone: bool,
    /// Kernel code model (`-mcmodel=kernel`).
    mcmodel_kernel: bool,
    /// `-fpatchable-function-entry=N,M`: emit N leading NOPs before each function.
    patchable_fn_entry: Option<(u32, u32)>,
    direct_elf: bool,
    emit_dwarf_meta: bool,
    lto: bool,
    lto_ir_funcs: Vec<crate::ir::IrFunc>,
    lto_ir_bytes: Vec<u8>,
    pgo_gen: Option<String>,
    pgo_use: Option<crate::lto_pgo::PgoProfile>,
    pgo_funcs: Vec<(String, usize)>,
    tu_id: usize,
    default_visibility: Option<String>,
    b_finished: bool,
    direct_chunks: Vec<crate::asm::DirectChunk>,
    ir_inline_pool: std::collections::HashMap<String, crate::ir::IrFunc>,
    pub error: Option<String>,
    /// Symbols whose address is taken somewhere in the current function
    /// (loop unrolling must not apply: the unrolled copy reads the
    /// register instead of the stack slot an aliasing pointer writes).
    addr_taken: HashSet<SymId>,
}

thread_local! {
    static SUPPRESS_PANIC_MSG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static PANIC_HOOK: std::sync::Once = std::sync::Once::new();

/// Run `f`, converting a panic into `Err(message)`. The default panic
/// message is suppressed while `f` runs (the returned error replaces it),
/// so unsupported constructs surface as a clean compiler error instead of
/// a crash. Used around codegen (and by the driver around parsing and
/// the internal assembler).
pub fn catch_panics<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    PANIC_HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !SUPPRESS_PANIC_MSG.with(|c| c.get()) {
                prev(info);
            }
        }));
    });
    let was = SUPPRESS_PANIC_MSG.with(|c| c.replace(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    SUPPRESS_PANIC_MSG.with(|c| c.set(was));
    match r {
        Ok(v) => Ok(v),
        Err(p) => Err(
            if let Some(s) = p.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = p.downcast_ref::<&'static str>() {
                (*s).to_string()
            } else {
                "internal compiler error".to_string()
            },
        ),
    }
}


#[derive(Clone, Copy, PartialEq, Debug)]
enum AsmKind {
    Reg,
    RegPair,
    XmmReg,
    X87,
    Mem,
    Imm,
}

#[derive(Clone)]
struct AsmConstr {
    early: bool,
    inout: bool,
    letters: Vec<char>,
    matching: Option<usize>,
    cc: Option<String>,
}

#[derive(Clone)]
struct AsmOpnd {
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

fn parse_asm_constr(s: &str) -> AsmConstr {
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
    let matching = if digits.is_empty() { None } else { digits.parse::<usize>().ok() };
    AsmConstr { early, inout, letters, matching, cc }
}

fn asm_canonical_reg(target: Target, r: &str) -> String {
    let s = r.trim().trim_start_matches('%').to_ascii_lowercase();
    match target {
        Target::X86_64 => match s.as_str() {
            "eax" | "ax" | "al" | "ah" => "rax".into(),
            "ebx" | "bx" | "bl" | "bh" => "rbx".into(),
            "ecx" | "cx" | "cl" | "ch" => "rcx".into(),
            "edx" | "dx" | "dl" | "dh" => "rdx".into(),
            "esi" | "si" | "sil" => "rsi".into(),
            "edi" | "di" | "dil" => "rdi".into(),
            "ebp" | "bp" | "bpl" => "rbp".into(),
            "esp" | "sp" | "spl" => "rsp".into(),
            _ => {
                if s.starts_with('r') && s.len() >= 3 && s.as_bytes()[1].is_ascii_digit() {
                    let bytes = s.as_bytes();
                    let mut end = 1;
                    while end < bytes.len() && bytes[end].is_ascii_digit() { end += 1; }
                    if end < bytes.len() && matches!(bytes[end], b'd' | b'w' | b'b') {
                        return s[..end].to_string();
                    }
                }
                s
            }
        },
        Target::X86 => match s.as_str() {
            "al" | "ah" | "ax" => "eax".into(),
            "bl" | "bh" | "bx" => "ebx".into(),
            "cl" | "ch" | "cx" => "ecx".into(),
            "dl" | "dh" | "dx" => "edx".into(),
            "si" | "sil" => "esi".into(),
            "di" | "dil" => "edi".into(),
            _ => s,
        },
        _ => s,
    }
}

fn asm_x64_reg_name(root: &str, bits: u8, high: bool) -> String {
    let root = asm_canonical_reg(Target::X86_64, root);
    let names: (&str, &str, &str, &str) = match root.as_str() {
        "rax" => ("rax", "eax", "ax", "al"),
        "rbx" => ("rbx", "ebx", "bx", "bl"),
        "rcx" => ("rcx", "ecx", "cx", "cl"),
        "rdx" => ("rdx", "edx", "dx", "dl"),
        "rsi" => ("rsi", "esi", "si", "sil"),
        "rdi" => ("rdi", "edi", "di", "dil"),
        "rbp" => ("rbp", "ebp", "bp", "bpl"),
        "rsp" => ("rsp", "esp", "sp", "spl"),
        "r8" => ("r8", "r8d", "r8w", "r8b"),
        "r9" => ("r9", "r9d", "r9w", "r9b"),
        "r10" => ("r10", "r10d", "r10w", "r10b"),
        "r11" => ("r11", "r11d", "r11w", "r11b"),
        "r12" => ("r12", "r12d", "r12w", "r12b"),
        "r13" => ("r13", "r13d", "r13w", "r13b"),
        "r14" => ("r14", "r14d", "r14w", "r14b"),
        "r15" => ("r15", "r15d", "r15w", "r15b"),
        other => panic!("inline asm: unknown x86-64 register {}", other),
    };
    if high {
        return match root.as_str() {
            "rax" => "ah",
            "rbx" => "bh",
            "rcx" => "ch",
            "rdx" => "dh",
            _ => panic!("inline asm: register %{} has no high-byte part", root),
        }.to_string();
    }
    match bits {
        64 => names.0,
        32 => names.1,
        16 => names.2,
        _ => names.3,
    }.to_string()
}

fn asm_gp_name(target: Target, root: &str, ty_size: usize, modc: Option<char>) -> String {
    let default_bits = match ty_size {
        1 => 8u8,
        2 => 16,
        4 => 32,
        _ => 64,
    };
    match target {
        Target::X86_64 => {
            if modc == Some('h') {
                return format!("%{}", asm_x64_reg_name(root, 8, true));
            }
            let bits = match modc {
                Some('b') => 8,
                Some('w') => 16,
                Some('k') => 32,
                Some('q') => 64,
                _ => default_bits,
            };
            format!("%{}", asm_x64_reg_name(root, bits, false))
        }
        Target::X86 => {
            let root = asm_canonical_reg(Target::X86, root);
            let bits = match modc {
                Some('b') => 8,
                Some('w') => 16,
                _ => default_bits.min(32),
            };
            let (r32, r16, r8lo, r8hi) = match root.as_str() {
                "eax" => ("eax", "ax", "al", "ah"),
                "ebx" => ("ebx", "bx", "bl", "bh"),
                "ecx" => ("ecx", "cx", "cl", "ch"),
                "edx" => ("edx", "dx", "dl", "dh"),
                "esi" => ("esi", "si", "sil", "sil"),
                "edi" => ("edi", "di", "dil", "dil"),
                other => panic!("inline asm: unknown x86 register {}", other),
            };
            let nm = if modc == Some('h') {
                r8hi
            } else {
                match bits { 8 => r8lo, 16 => r16, _ => r32 }
            };
            format!("%{}", nm)
        }
        Target::Aarch64 => {
            let root = root.trim_start_matches('%');
            let base = root.trim_start_matches('x').trim_start_matches('w');
            let is32 = match modc {
                Some('w') => true,
                Some('x') | Some('q') => false,
                _ => default_bits <= 32,
            };
            format!("%{}{}", if is32 { 'w' } else { 'x' }, base)
        }
        Target::Arm => format!("%{}", root.trim_start_matches('%')),
        Target::RiscV64 => format!("%{}", root.trim_start_matches('%')),
        Target::LoongArch64 => format!("${}", root.trim_start_matches('$').trim_start_matches('%')),
        Target::Ppc64 => root.trim_start_matches('r').trim_start_matches('$').trim_start_matches('%').to_string(),
    }
}

fn asm_mem_text(target: Target, scratch: &str) -> String {
    match target {
        Target::X86_64 => format!("(%{})", scratch),
        Target::Aarch64 => format!("[{}]", scratch),
        Target::X86 => format!("[{}]", scratch),
        Target::Arm => format!("[{}]", scratch),
        Target::RiscV64 => format!("({})", scratch),
        Target::LoongArch64 => format!("{}, 0", scratch),
        Target::Ppc64 => format!("0({})", scratch),
    }
}

fn asm_imm_text(target: Target, v: i128) -> String {
    match target {
        Target::X86_64 | Target::X86 => format!("${}", v),
        Target::Aarch64 | Target::Arm => format!("#{}", v),
        Target::RiscV64 | Target::LoongArch64 | Target::Ppc64 => v.to_string(),
    }
}

fn asm_pool_take(pool: &mut Vec<String>, used: &mut HashSet<String>) -> String {
    while !pool.is_empty() {
        let r = pool.remove(0);
        if used.contains(&r) {
            continue;
        }
        used.insert(r.clone());
        return r;
    }
    panic!("inline asm: not enough registers for operands")
}

fn asm_sym_lvalue(target: Target, parser: &Parser, e: &Expr) -> Option<(String, i64)> {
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
            let (name, off) = asm_sym_lvalue(target, parser, base)?;
            let bty = parser.expr_type(base);
            let foff = parser.field_offset(&bty, fname) as i64;
            Some((name, off + foff))
        }
        Expr::Index(arr, idx) => {
            let (name, off) = asm_sym_lvalue(target, parser, arr)?;
            let i = parser.const_eval_ice(idx)?;
            let aty = parser.expr_type(arr);
            let esz = match aty {
                Type::Array(elem, _) | Type::Ptr(elem) => crate::ast::type_size_for(target, &elem) as i64,
                _ => return None,
            };
            Some((name, off + i * esz))
        }
        Expr::UnaryOp(UnOp::Deref, inner) => asm_sym_imm_pair(target, parser, inner),
        Expr::Qual(_, inner) => asm_sym_lvalue(target, parser, inner),
        Expr::Cast(to, inner) if matches!(parser.ty(*to), Type::Ptr(_)) => asm_sym_lvalue(target, parser, inner),
        _ => None,
    }
}

fn asm_sym_imm_pair(target: Target, parser: &Parser, e: &Expr) -> Option<(String, i64)> {
    match e {
        Expr::Cast(_, inner) | Expr::Qual(_, inner) => asm_sym_imm_pair(target, parser, inner),
        Expr::UnaryOp(UnOp::Addr, inner) => asm_sym_lvalue(target, parser, inner),
        Expr::Ident(sym) => {
            let s = &parser.syms[*sym];
            if (s.is_global || s.is_func) && matches!(parser.ty(s.ty), Type::Array(..) | Type::Func { .. }) {
                let name = s.asm_name.clone().unwrap_or_else(|| s.name.clone());
                Some((name, 0))
            } else {
                None
            }
        }
        Expr::Field(base, fname) => {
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

fn asm_sym_imm(target: Target, parser: &Parser, e: &Expr) -> Option<String> {
    let (name, off) = asm_sym_imm_pair(target, parser, e)?;
    if off == 0 {
        Some(name)
    } else if off > 0 {
        Some(format!("{}+{}", name, off))
    } else {
        Some(format!("{}{}", name, off))
    }
}

fn asm_choose_opnd(
    target: Target,
    parser: &Parser,
    op: &AsmOperand,
    is_output: bool,
    c: &AsmConstr,
    gp_pool: &mut Vec<String>,
    xmm_pool: &mut Vec<String>,
    used: &mut HashSet<String>,
    scratch_pool: &mut Vec<String>,
) -> AsmOpnd {
    let ty = parser.expr_type(&op.expr);
    let ty_size = crate::ast::type_size_for(target, &ty);
    let imm_val = if is_output { None } else { parser.const_eval_ice(&op.expr).map(|v| v as i128) };
    if c.cc.is_some() {
        let reg = if target == Target::X86 { "eax" } else { "rax" }.to_string();
        let text = asm_gp_name(target, &reg, ty_size, None);
        return AsmOpnd {
            kind: AsmKind::Reg,
            reg: Some(reg),
            text,
            imm: None,
            ty,
            ty_size,
            early: c.early,
            inout: false,
            matching: None,
        };
    }
    if c.matching.is_some() {
        panic!("inline asm: matching constraint cannot be used for this operand");
    }
    if let Expr::Ident(sym) = op.expr.as_ref() {
        if let Some(reg_name) = parser.syms[*sym].asm_name.as_deref() {
            if c.letters.iter().any(|ch| matches!(ch, 'r' | 'q' | 'l' | 'g')) {
                let root = asm_canonical_reg(target, reg_name);
                gp_pool.retain(|r| asm_canonical_reg(target, r) != root);
                scratch_pool.retain(|r| asm_canonical_reg(target, r) != root);
                used.insert(root.clone());
                let text = asm_gp_name(target, &root, ty_size, None);
                return AsmOpnd {
                    kind: AsmKind::Reg,
                    reg: Some(root),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
        }
    }
    for &ch in &c.letters {
        match ch {
            'r' | 'l' | 'R' | 'X' | 'q' | 'p' => {
                let r = asm_pool_take(gp_pool, used);
                let text = asm_gp_name(target, &r, ty_size, None);
                return AsmOpnd {
                    kind: AsmKind::Reg,
                    reg: Some(r),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            'a' | 'b' | 'c' | 'd' | 'S' | 'D' if matches!(target, Target::X86_64 | Target::X86) => {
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
                }.to_string();
                if is_output && used.contains(&root) {
                    panic!("inline asm: register constraint \"{}\" conflicts with another operand", ch);
                }
                gp_pool.retain(|r| asm_canonical_reg(target, r) != root);
                used.insert(root.clone());
                let text = asm_gp_name(target, &root, ty_size, None);
                return AsmOpnd {
                    kind: AsmKind::Reg,
                    reg: Some(root),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            't' | 'u' | 'f' if target == Target::X86_64 => {
                let r = if ch == 'u' { "st(1)" } else { "st(0)" };
                return AsmOpnd {
                    kind: AsmKind::X87,
                    reg: Some(r.to_string()),
                    text: if ch == 'u' { "%st(1)" } else { "%st" }.to_string(),
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            'x' | 'y' | 'Y' | 'w' | 'v' | 'f' => {
                if xmm_pool.is_empty() {
                    panic!("inline asm: SSE/FP register constraint unsupported on this target");
                }
                let r = asm_pool_take(xmm_pool, used);
                let text = if target == Target::X86_64 { format!("%{}", r) } else { r.clone() };
                return AsmOpnd {
                    kind: AsmKind::XmmReg,
                    reg: Some(r),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            'm' | 'o' | 'V' => {
                let scr = if !scratch_pool.is_empty() {
                    scratch_pool.remove(0)
                } else {
                    let r = gp_pool.pop()
                        .unwrap_or_else(|| panic!("inline asm: too many memory operands"));
                    r
                };
                used.insert(asm_canonical_reg(target, &scr));
                let text = asm_mem_text(target, &scr);
                return AsmOpnd {
                    kind: AsmKind::Mem,
                    reg: Some(scr),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            'i' | 'n' | 'I' | 'J' | 'K' | 'L' | 'M' | 'N' | 'O' | 'P' => {
                if is_output { continue; }
                match imm_val {
                    Some(v) => {
                        let text = asm_imm_text(target, v);
                        return AsmOpnd {
                            kind: AsmKind::Imm,
                            reg: None,
                            text,
                            imm: Some(v),
                            ty,
                            ty_size,
                            early: c.early,
                            inout: c.inout,
                            matching: None,
                        };
                    }
                    None => {
                        if let Some(sym_text) = asm_sym_imm(target, parser, &op.expr) {
                            return AsmOpnd {
                                kind: AsmKind::Imm,
                                reg: None,
                                text: format!("${}", sym_text),
                                imm: None,
                                ty,
                                ty_size,
                                early: c.early,
                                inout: c.inout,
                                matching: None,
                            };
                        }
                        if op.constraint.chars().any(|x| matches!(x, 'r' | 'l' | 'q' | 'm' | 'o' | 'V' | 'g' | 'G' | 'a' | 'b' | 'c' | 'd' | 'S' | 'D' | 'x' | 'v' | 'y' | 'w' | 'f' | 'p')) {
                            continue;
                        }
                        let extra = match &*op.expr {
                            Expr::Ident(id) => format!("sym={}", parser.syms[*id].name),
                            other => format!("{:?}", other),
                        };
                        panic!("inline asm: constraint \"{}\" requires a constant expression ({})", op.constraint, extra);
                    }
                }
            }
            'g' | 'G' => {
                if !is_output {
                    if let Some(v) = imm_val {
                        let text = asm_imm_text(target, v);
                        return AsmOpnd {
                            kind: AsmKind::Imm,
                            reg: None,
                            text,
                            imm: Some(v),
                            ty,
                            ty_size,
                            early: c.early,
                            inout: c.inout,
                            matching: None,
                        };
                    }
                }
                let r = asm_pool_take(gp_pool, used);
                let text = asm_gp_name(target, &r, ty_size, None);
                return AsmOpnd {
                    kind: AsmKind::Reg,
                    reg: Some(r),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            'A' if matches!(target, Target::X86_64 | Target::X86) => {
                if target == Target::X86 && ty_size > 8 {
                    panic!("inline asm: 'A' constraint supports at most 64-bit operands on x86");
                }
                let (lo, hi) = if target == Target::X86_64 { ("rax", "rdx") } else { ("eax", "edx") };
                let lo_s = lo.to_string();
                let hi_s = hi.to_string();
                if is_output && (used.contains(&lo_s) || used.contains(&hi_s)) {
                    panic!("inline asm: 'A' (register pair) conflict with another operand");
                }
                for r in [&lo_s, &hi_s] {
                    gp_pool.retain(|x| asm_canonical_reg(target, x) != asm_canonical_reg(target, r));
                    scratch_pool.retain(|x| asm_canonical_reg(target, x) != asm_canonical_reg(target, r));
                    used.insert(r.clone());
                }
                let text = asm_gp_name(target, lo, ty_size, None);
                return AsmOpnd {
                    kind: AsmKind::RegPair,
                    reg: Some(lo_s),
                    text,
                    imm: None,
                    ty,
                    ty_size,
                    early: c.early,
                    inout: c.inout,
                    matching: None,
                };
            }
            _ => continue,
        }
    }
    panic!("inline asm: no usable constraint in \"{}\"", op.constraint)
}

fn asm_render_operand(target: Target, o: &AsmOpnd, modc: Option<char>) -> String {
    match modc {
        Some('c') => match o.imm {
            Some(v) => v.to_string(),
            None if o.kind == AsmKind::Imm => o.text.strip_prefix('$').unwrap_or(&o.text).to_string(),
            None => panic!("inline asm: '%c' modifier requires an immediate operand"),
        },
        Some('n') => match o.imm {
            Some(v) => (-v).to_string(),
            None => panic!("inline asm: '%n' modifier requires an immediate operand"),
        },
        Some('z') => {
            let suffix = match o.ty_size { 1 => 'b', 2 => 'w', 4 => 'l', _ => 'q' };
            suffix.to_string()
        }
        Some('a') if o.kind == AsmKind::Mem => o.text.clone(),
        Some('a') if o.kind == AsmKind::Imm => {
            let s = o.text.strip_prefix('$').unwrap_or(&o.text);
            if target == Target::X86_64 {
                format!("{}(%rip)", s)
            } else {
                s.to_string()
            }
        }
        Some(m @ ('b' | 'h' | 'w' | 'k' | 'q')) if matches!(o.kind, AsmKind::Reg | AsmKind::RegPair) => {
            asm_gp_name(target, o.reg.as_deref().unwrap(), o.ty_size, Some(m))
        }
        Some('w') | Some('x') if target == Target::Aarch64 && o.kind == AsmKind::Reg => {
            asm_gp_name(target, o.reg.as_deref().unwrap(), o.ty_size, modc)
        }
        _ => o.text.clone(),
    }
}

fn asm_move_reg_to_acc(target: Target, reg: &str) -> String {
    match target {
        Target::X86_64 => format!("movq %{}, %rax", reg),
        Target::X86 => format!("mov eax, {}", reg),
        Target::Aarch64 => format!("mov x0, {}", reg),
        Target::Arm => format!("mov r0, {}", reg),
        Target::RiscV64 => format!("mv a0, {}", reg),
        Target::LoongArch64 => format!("move $a0, {}", reg),
        Target::Ppc64 => format!("mr 3, {}", reg),
    }
}

fn asm_move_acc_to_reg(target: Target, reg: &str) -> Option<String> {
    match target {
        Target::X86_64 => {
            if reg == "rax" { None } else { Some(format!("movq %rax, %{}", reg)) }
        }
        Target::X86 => {
            if reg == "eax" { None } else { Some(format!("mov {}, eax", reg)) }
        }
        Target::Aarch64 => {
            if reg == "x0" { None } else { Some(format!("mov {}, x0", reg)) }
        }
        Target::Arm => {
            if reg == "r0" { None } else { Some(format!("mov {}, r0", reg)) }
        }
        Target::RiscV64 => {
            if reg == "a0" { None } else { Some(format!("mv {}, a0", reg)) }
        }
        Target::LoongArch64 => {
            if reg == "$a0" || reg == "a0" { None } else { Some(format!("move {}, $a0", reg)) }
        }
        Target::Ppc64 => {
            if reg == "3" || reg == "r3" { None } else { Some(format!("mr {}, 3", reg)) }
        }
    }
}

static ASM_UID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn fp_arith_ins(op: BinOp) -> Option<&'static str> {
    match op {
        BinOp::Add => Some("addsd"),
        BinOp::Sub => Some("subsd"),
        BinOp::Mul => Some("mulsd"),
        BinOp::Div => Some("divsd"),
        _ => None,
    }
}

#[cfg(feature = "dwarf")]
fn dwarf_type_desc(target: Target, ty: &Type) -> String {
    match ty {
        Type::Void => "void".into(),
        Type::Bool => "bool".into(),
        Type::I8 => "i8".into(),
        Type::U8 => "u8".into(),
        Type::I16 => "i16".into(),
        Type::U16 => "u16".into(),
        Type::I32 => "i32".into(),
        Type::U32 => "u32".into(),
        Type::I64 => "i64".into(),
        Type::U64 => "u64".into(),
        Type::F32 => "f32".into(),
        Type::F64 => "f64".into(),
        Type::F80 => if matches!(target, Target::X86_64 | Target::X86) { "f80".into() } else { "f64".into() },
        Type::Ptr(e) => format!("ptr:{}", dwarf_type_desc(target, e)),
        Type::Array(e, Some(n)) => format!("arr:{}:{}", n, dwarf_type_desc(target, e)),
        Type::Array(e, None) | Type::Vla(e, _) => format!("ptr:{}", dwarf_type_desc(target, e)),
        Type::Atomic(inner) => dwarf_type_desc(target, inner),
        other => format!("bytes:{}", type_size_for(target, other).max(1)),
    }
}

impl<'a> CodeGen<'a> {
    pub fn new(parser: &'a Parser, target: Target) -> CodeGen<'a> {
        Self::with_pic(parser, target, false)
    }

    pub fn with_pic(parser: &'a Parser, target: Target, pic: bool) -> CodeGen<'a> {
        let b: Box<dyn Backend> = match target {
            #[cfg(feature = "x86_64")]
            Target::X86_64 => Box::new(crate::backend::x86_64::X86_64::with_pic(pic)),
            #[cfg(feature = "aarch64")]
            Target::Aarch64 => Box::new(crate::backend::aarch64::Aarch64::with_pic(pic)),
            #[cfg(feature = "arm")]
            Target::Arm => Box::new(crate::backend::arm::Arm::with_pic(pic)),
            #[cfg(feature = "i386")]
            Target::X86 => Box::new(crate::backend::i386::I386::with_pic(pic)),
            #[cfg(feature = "riscv64")]
            Target::RiscV64 => Box::new(crate::backend::riscv64::RiscV64::new()),
            #[cfg(feature = "loongarch64")]
            Target::LoongArch64 => Box::new(crate::backend::loongarch64::LoongArch64::new()),
            #[cfg(feature = "ppc64le")]
            Target::Ppc64 => Box::new(crate::backend::ppc64::Ppc64::with_pic(pic)),
            #[allow(unreachable_patterns)]
            _ => panic!("target '{}' is not enabled in this build (rebuild with --features {})", target.name(), target.name()),
        };
        CodeGen {
            b,
            parser,
            target,
            labels: 0,
            break_stack: vec![],
            cont_stack: vec![],
            vla_stack: vec![],
            sw_depth: 0,
            data_lines: vec![],
            rodata: vec![],
            str_n: 0,
            sp_off: 0,
            cur_ret: Type::I64,
            cur_sret: None,
            reg_of: Vec::new(),
            freg_of: Vec::new(),
            fp_syms: Vec::new(),
            va_info: None,
            cur_name: String::new(),
            lgt_scopes: Vec::new(),
            lgt_seq: 0,
            pic,
            align_base: 0,
            opt_level: 2,
            fp_consts: Vec::new(),
            f80_consts: Vec::new(),
            wide_consts: Vec::new(),
            fp_const_regs: std::collections::HashMap::new(),
            fp_const_map: std::collections::HashMap::new(),
            debug_info: false,
            no_sse: false,
            no_red_zone: false,
            mcmodel_kernel: false,
            patchable_fn_entry: None,
            direct_elf: false,
            emit_dwarf_meta: false,
            lto: false,
            lto_ir_funcs: Vec::new(),
            lto_ir_bytes: Vec::new(),
            pgo_gen: None,
            pgo_use: None,
            pgo_funcs: Vec::new(),
            tu_id: 0,
            default_visibility: None,
            b_finished: false,
            direct_chunks: Vec::new(),
            ir_inline_pool: std::collections::HashMap::new(),
            error: None,
            addr_taken: HashSet::new(),
        }
    }

    pub fn has_direct_chunks(&self) -> bool {
        !self.direct_chunks.is_empty()
    }

    pub fn finish_elf(&mut self) -> Result<Vec<u8>, String> {
        if !self.b_finished {
            self.b.finish();
            self.b_finished = true;
        }
        let mut a = crate::asm::Asm::new(self.target);
        let mut in_block_comment = false;

        a.section(".text", None, None);
        for chunk in &self.direct_chunks {
            a.emit_chunk(chunk);
        }
        for line in self.b.asm() {
            a.feed_line(line, &mut in_block_comment)?;
        }

        a.section(".rodata", None, None);
        a.pad_to(8);
        a.define_label(".LCneg");
        a.emit(&(-1.0f64).to_le_bytes());
        for (label, bits) in &self.fp_consts {
            a.define_label(label.clone());
            a.emit_u64(*bits);
        }
        for (label, bytes) in &self.f80_consts {
            a.pad_to(16);
            a.define_label(label.clone());
            a.emit(bytes);
        }
        for line in &self.wide_consts {
            a.feed_line(line, &mut in_block_comment)?;
        }
        for (label, s) in &self.rodata {
            a.define_label(label.clone());
            a.emit(s);
            a.emit(&[0]);
        }

        a.section(".data", None, None);
        for line in &self.data_lines {
            a.feed_line(line, &mut in_block_comment)?;
        }

        if !self.lto_ir_bytes.is_empty() {
            a.section(".crusty.ir", Some(0), Some(crate::elf::SHT_PROGBITS));
            a.emit(&self.lto_ir_bytes);
        }

        a.finish()
    }

    pub fn finish(self) -> String {
        let mut b = self.b;
        if !self.b_finished {
            b.finish();
        }
        let mut out = String::new();
        out.push_str(".section .text\n");
        for line in b.asm() {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(".section .rodata\n");
        out.push_str(".balign 8\n.LCneg:\n.double -1.0\n");
        for (label, bits) in &self.fp_consts {
            out.push_str(&format!("{label}:\n.quad {}\n", *bits as i64));
        }
        for (label, bytes) in &self.f80_consts {
            let parts: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
            out.push_str(&format!(".balign 16\n{label}:\n.byte {}\n", parts.join(", ")));
        }
        for line in &self.wide_consts {
            out.push_str(line);
            out.push('\n');
        }
        for (label, s) in &self.rodata {
            out.push_str(&format!("{}:\n.string {}\n", label, quote_c_bytes(s)));
        }
        out.push_str(".section .data\n");
        for line in &self.data_lines {
            out.push_str(line);
            out.push('\n');
        }
        if let Some(ref prof_path) = self.pgo_gen {
            if self.target == Target::X86_64 {
                out.push_str(&crate::lto_pgo::emit_pgo_runtime_x86_64(&self.pgo_funcs, prof_path, self.tu_id));
            }
        }
        if !self.lto_ir_bytes.is_empty() {
            out.push_str(".section .crusty.ir,\"\",@progbits\n");
            for chunk in self.lto_ir_bytes.chunks(16) {
                let bytes: Vec<String> = chunk.iter().map(|b| b.to_string()).collect();
                out.push_str(&format!(".byte {}\n", bytes.join(", ")));
            }
        }
        out
    }

    pub fn gen_program(parser: &Parser, target: Target) -> CodeGen<'_> {
        Self::gen_program_pic(parser, target, false)
    }

    pub fn gen_program_pic(parser: &Parser, target: Target, pic: bool) -> CodeGen<'_> {
        Self::gen_program_opt(parser, target, pic, 2)
    }

    pub fn gen_program_opt(parser: &Parser, target: Target, pic: bool, opt_level: u8) -> CodeGen<'_> {
        Self::gen_program_opt_debug(parser, target, pic, opt_level, false)
    }

    pub fn gen_program_opt_debug(parser: &Parser, target: Target, pic: bool, opt_level: u8, debug_info: bool) -> CodeGen<'_> {
        Self::gen_program_with_opts(
            parser,
            target,
            CodeGenOpts {
                pic,
                opt_level,
                debug_info,
                ..CodeGenOpts::default()
            },
        )
    }

    pub fn gen_program_with_opts(parser: &Parser, target: Target, opts: CodeGenOpts) -> CodeGen<'_> {
        // Unsupported constructs are reported via `error`, not a panic:
        // generation code predates error propagation (`-> ()`), so a
        // panic here is caught and converted.
        match catch_panics(|| Self::gen_program_opt_inner(parser, target, opts.clone())) {
            Ok(cg) => cg,
            Err(msg) => {
                let mut cg = CodeGen::with_pic(parser, target, opts.pic);
                cg.opt_level = opts.opt_level;
                cg.debug_info = opts.debug_info;
                cg.no_sse = opts.no_sse;
                cg.no_red_zone = opts.no_red_zone;
                cg.mcmodel_kernel = opts.mcmodel_kernel;
                cg.patchable_fn_entry = opts.patchable_fn_entry;
                cg.error = Some(msg);
                cg
            }
        }
    }

    fn gen_program_opt_inner(parser: &Parser, target: Target, opts: CodeGenOpts) -> CodeGen<'_> {
        let mut cg = CodeGen::with_pic(parser, target, opts.pic);
        cg.opt_level = opts.opt_level;
        cg.debug_info = opts.debug_info;
        cg.no_sse = opts.no_sse;
        cg.no_red_zone = opts.no_red_zone;
        cg.mcmodel_kernel = opts.mcmodel_kernel;
        cg.patchable_fn_entry = opts.patchable_fn_entry;
        cg.direct_elf = opts.direct_elf;
        cg.emit_dwarf_meta = opts.emit_dwarf_meta;
        cg.lto = opts.lto;
        cg.pgo_gen = opts.pgo_gen.clone();
        cg.pgo_use = opts.pgo_use.clone();
        cg.tu_id = opts.tu_id;
        cg.default_visibility = opts.default_visibility.clone();
        let debug_info = opts.debug_info;
        if debug_info && !parser.file_name.is_empty() {
            let esc = parser.file_name.replace('\\', "\\\\").replace('"', "\\\"");
            cg.b.emit(format!(".file 1 \"{}\"", esc));
        }
        for line in &parser.top_asm {
            cg.b.emit(line.clone());
        }
        let mut sym_to_func: std::collections::HashMap<SymId, usize> = std::collections::HashMap::with_capacity(parser.funcs.len());
        for (idx, f) in parser.funcs.iter().enumerate() {
            if parser.syms[f.sym].defined {
                sym_to_func.insert(f.sym, idx);
            }
        }
        let mut used_syms: HashSet<SymId> = HashSet::new();
        for (_, target_name, _) in &parser.aliases {
            for f in &parser.funcs {
                if parser.syms[f.sym].defined && parser.syms[f.sym].link_name() == target_name {
                    used_syms.insert(f.sym);
                }
            }
        }
        for g in &parser.globals {
            if !parser.syms[g.sym].name.starts_with("__crusty_static_")
                || parser.syms[g.sym].section.is_some()
            {
                if let Some(ref init) = g.init {
                    collect_expr_syms(init, &mut used_syms);
                }
            }
        }
        // Seed from all non-static functions (and static constructors/destructors/sectioned/top_asm-referenced) and expand transitively.
        let mut queue: Vec<usize> = Vec::new();
        let mut queued = vec![false; parser.funcs.len()];
        for (idx, f) in parser.funcs.iter().enumerate() {
            if parser.syms[f.sym].defined
                && (!f.is_static
                    || (!f.always_inline
                        && !f.is_inline
                        && (f.constructor.is_some()
                            || f.destructor.is_some()
                            || parser.syms[f.sym].section.is_some()))
                    || parser.top_asm.iter().any(|t| t.contains(&f.name)))
            {
                queued[idx] = true;
                queue.push(idx);
            }
        }
        // Also seed from global initializers referencing static always_inline funcs.
        let mut newly = Vec::new();
        for &sym in &used_syms {
            if let Some(&fi) = sym_to_func.get(&sym) {
                if !queued[fi] {
                    queued[fi] = true;
                    newly.push(fi);
                }
            }
        }
        queue.extend(newly);
        loop {
            while let Some(idx) = queue.pop() {
                let mut body_syms: HashSet<SymId> = HashSet::new();
                for st in &parser.funcs[idx].body {
                    collect_stmt_syms(st, &mut body_syms);
                }
                for sym in body_syms {
                    if used_syms.insert(sym) {
                        if let Some(&fi) = sym_to_func.get(&sym) {
                            if !queued[fi] {
                                queued[fi] = true;
                                queue.push(fi);
                            }
                        }
                    }
                }
            }
            let mut g_added = false;
            let mut g_syms: HashSet<SymId> = HashSet::new();
            for g in &parser.globals {
                if used_syms.contains(&g.sym) {
                    if let Some(ref init) = g.init {
                        collect_expr_syms(init, &mut g_syms);
                    }
                }
            }
            for sym in g_syms {
                if used_syms.insert(sym) {
                    g_added = true;
                    if let Some(&fi) = sym_to_func.get(&sym) {
                        if !queued[fi] {
                            queued[fi] = true;
                            queue.push(fi);
                        }
                    }
                }
            }
            if !g_added && queue.is_empty() {
                break;
            }
        }
        if opts.opt_level >= 1
            && opts.opt_level != 5
            && !debug_info
            && matches!(target, Target::X86_64 | Target::Aarch64 | Target::RiscV64)
        {
            let (max_blks, max_insts) = if opts.opt_level == 4 { (2, 12) } else { (8, 40) };
            for (idx, func) in parser.funcs.iter().enumerate() {
                if !parser.syms[func.sym].defined
                    || sym_to_func.get(&func.sym) != Some(&idx)
                    || (!func.is_static && !func.is_inline && opts.pic)
                    || func.sret.is_some()
                    || func.va_area.is_some()
                    || parser.syms[func.sym].is_weak
                    || func.body.len() > 24
                {
                    continue;
                }
                if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, parser) {
                    crate::ir::optimize_ir(&mut irf);
                    let n_insts: usize = irf.blocks.iter().map(|b| b.insts.len()).sum();
                    if irf.blocks.len() <= max_blks && n_insts <= max_insts {
                        cg.ir_inline_pool.insert(func.name.clone(), irf);
                    }
                }
            }
        }
        for (idx, func) in parser.funcs.iter().enumerate() {
            // Prototypes have no body and no definition; empty bodies are real.
            if !parser.syms[func.sym].defined || sym_to_func.get(&func.sym) != Some(&idx) {
                continue;
            }
            if func.is_static
                && (func.always_inline
                    || func.is_inline
                    || (func.constructor.is_none()
                        && func.destructor.is_none()
                        && parser.syms[func.sym].section.is_none()))
                && !used_syms.contains(&func.sym)
            {
                continue;
            }
            cg.gen_func(func);
        }
        cg.gen_globals(&used_syms);
        if cg.lto && !cg.lto_ir_funcs.is_empty() {
            cg.lto_ir_bytes = crate::lto_pgo::serialize_ir_funcs(&cg.lto_ir_funcs);
        }
        cg
    }

    pub fn emit_lto_object(
        target: Target,
        ir_funcs: &[crate::ir::IrFunc],
        pic: bool,
        #[allow(unused_variables)] no_sse: bool,
    ) -> Result<Vec<u8>, String> {
        let mut a = crate::asm::Asm::new(target);
        let mut in_block_comment = false;
        let mut rodata: Vec<(String, Vec<u8>)> = Vec::new();
        let mut str_n = 0usize;
        a.section(".text", None, None);
        for irf in ir_funcs {
            let mut str_labels = Vec::new();
            let mut gen_str = |bytes: &[u8]| -> String {
                str_n += 1;
                let label = format!(".Lstr{}", str_n);
                str_labels.push((label.clone(), bytes.to_vec()));
                label
            };
            #[cfg(feature = "x86_64")]
            if target == Target::X86_64 {
                if let Some(chunk) = crate::ir_x86_emit::emit_x86_64_direct(irf, no_sse, &mut gen_str) {
                    rodata.extend(str_labels);
                    a.emit_chunk(&chunk);
                    continue;
                }
                let lines = crate::ir_codegen::emit_x86_64(irf, pic, no_sse, &mut gen_str);
                rodata.extend(str_labels);
                for line in lines {
                    a.feed_line(&line, &mut in_block_comment)?;
                }
                continue;
            }
            let lines: Vec<String> = match target {
                #[cfg(feature = "aarch64")]
                Target::Aarch64 => crate::ir_aarch64::emit_aarch64(irf, pic, &mut gen_str),
                #[cfg(feature = "riscv64")]
                Target::RiscV64 => crate::ir_riscv64::emit_riscv64(irf, pic, &mut gen_str),
                #[cfg(feature = "loongarch64")]
                Target::LoongArch64 => crate::ir_loongarch64::emit_loongarch64(irf, pic, &mut gen_str),
                #[cfg(feature = "ppc64le")]
                Target::Ppc64 => crate::ir_ppc64le::emit_ppc64le(irf, pic, &mut gen_str),
                #[cfg(feature = "arm")]
                Target::Arm => crate::ir_arm::emit_arm(irf, pic, &mut gen_str),
                #[cfg(feature = "i386")]
                Target::X86 => crate::ir_i386::emit_i386(irf, pic, &mut gen_str),
                _ => return Err(format!("LTO re-emission not supported for {:?}", target)),
            };
            rodata.extend(str_labels);
            for line in lines {
                a.feed_line(&line, &mut in_block_comment)?;
            }
        }
        if !rodata.is_empty() {
            a.section(".rodata", None, None);
            for (label, s) in &rodata {
                a.define_label(label.clone());
                a.emit(s);
                a.emit(&[0]);
            }
        }
        a.finish()
    }

    fn type_size(&self, ty: &Type) -> usize {
        type_size_for(self.target, ty)
    }

    fn type_align(&self, ty: &Type) -> usize {
        type_align_for(self.target, ty)
    }

    fn pointed_size(&self, ty: &Type) -> usize {
        pointed_size_for(self.target, ty)
    }

    fn compute_layout(&self, fields: &[StructField], is_union: bool, packed: bool) -> Vec<FieldLayout> {
        compute_layout_for(self.target, fields, is_union, packed)
    }

    fn is_big_struct(&self, ty: &Type) -> bool {
        is_big_struct_for(self.target, ty)
    }

    fn struct_return_mem(&self, ty: &Type) -> bool {
        struct_return_mem_for(self.target, ty)
    }

    fn struct_lanes(&self, ty: &Type) -> usize {
        if self.is_big_struct(ty) {
            (self.type_size(ty) + 7) / 8
        } else {
            1
        }
    }

    /// Emit runtime byte size of `ty` (including nested `Type::Vla` dimensions) into `acc`.
    fn emit_type_size(&mut self, ty: &Type) {
        match ty {
            Type::Vla(elem, dim) => {
                self.load_var(*dim);
                self.push();
                self.emit_type_size(elem);
                self.pop_second();
                self.b.binop(BinOp::Mul, false, &Type::I64);
            }
            Type::Array(elem, Some(n)) if crate::ast::type_has_vla(elem) => {
                self.emit_type_size(elem);
                self.push();
                self.b.imm(*n as i64);
                self.pop_second();
                self.b.binop(BinOp::Mul, false, &Type::I64);
            }
            other => {
                let sz = self.type_size(&self.parser.resolve_ty(other)) as i64;
                self.b.imm(sz);
            }
        }
    }

    fn push(&mut self) {
        self.b.push();
        self.sp_off += self.b.slot();
    }
    fn pop_second(&mut self) {
        self.b.pop_second();
        self.sp_off -= self.b.slot();
    }
    fn drop_slots(&mut self, n: usize) {
        self.b.drop_slots(n);
        self.sp_off -= n * self.b.slot();
    }

    fn new_label(&mut self, base: &str) -> String {
        self.labels += 1;
        format!(".L{}{}", base, self.labels)
    }

    fn sym_slot(&self, sym: SymId) -> usize {
        self.parser.syms[sym].slot.unwrap_or(8)
    }

    // ---------- globals ----------
    fn gen_globals(&mut self, used_syms: &HashSet<SymId>) {
        if self.parser.globals.is_empty() && self.parser.aliases.is_empty() && self.parser.weak_externs.is_empty() {
            return;
        }
        let globals: Vec<(String, Type, Option<Expr>, Option<usize>, bool, bool, bool, Option<String>, Option<String>, bool)> = self.parser.globals.iter()
            .filter(|g| {
                let sym = &self.parser.syms[g.sym];
                !sym.name.starts_with("__crusty_static_")
                    || sym.section.is_some()
                    || used_syms.contains(&g.sym)
            })
            .map(|g| {
                let sym = &self.parser.syms[g.sym];
                let is_ro = sym.qnode.quals.is_const && !sym.qnode.quals.is_volatile
                    && (!self.pic || is_scalar_int_or_float_ty(self.parser.ty(sym.ty)));
                (sym.link_name().to_string(), self.parser.ty(sym.ty).clone(), g.init.clone(), sym.align, g.is_static, g.tls, sym.is_weak, sym.visibility.clone(), sym.section.clone(), is_ro)
            })
            .collect();
        #[derive(PartialEq, Eq)]
        enum Sec { Data, Bss, Rodata, Tdata, Tbss, Custom(String) }
        let mut cur_sec = Sec::Data;
        for (name, ty, init, explicit_align, is_static, tls, is_weak, visibility, section, is_ro) in globals {
            #[cfg(feature = "dwarf")]
            if self.emit_dwarf_meta && !tls && !name.is_empty() {
                let decl_line = self.parser.globals.iter()
                    .find(|g| self.parser.syms[g.sym].link_name() == name)
                    .map(|g| self.parser.syms[g.sym].decl_line)
                    .unwrap_or(1)
                    .max(1);
                let tdesc = dwarf_type_desc(self.target, &self.parser.resolve_ty(&ty));
                self.data_lines.push(format!(".crusty_dbg_global {} {} {} {}", name, decl_line, tdesc, is_static as u8));
            }
            let target_sec = if let Some(sec_name) = section {
                Sec::Custom(sec_name)
            } else if tls {
                if init.is_some() { Sec::Tdata } else { Sec::Tbss }
            } else if init.is_none() {
                Sec::Bss
            } else if is_ro {
                Sec::Rodata
            } else {
                Sec::Data
            };
            if target_sec != cur_sec {
                match &target_sec {
                    Sec::Data => self.data_lines.push(".section .data".into()),
                    Sec::Bss => self.data_lines.push(".section .bss".into()),
                    Sec::Rodata => self.data_lines.push(".section .rodata".into()),
                    Sec::Tdata => self.data_lines.push(format!(".section .tdata,\"awT\",{}progbits", if self.target == Target::Arm { '%' } else { '@' })),
                    Sec::Tbss => self.data_lines.push(format!(".section .tbss,\"awT\",{}nobits", if self.target == Target::Arm { '%' } else { '@' })),
                    Sec::Custom(sec_name) => self.data_lines.push(format!(".section {},\"aw\",{}progbits", sec_name, if self.target == Target::Arm { '%' } else { '@' })),
                }
                cur_sec = target_sec;
            }
            let align = explicit_align.unwrap_or_else(|| self.type_align(&ty)).max(1);
            self.data_lines.push(format!(".balign {}", align));
            if !is_static {
                let dir = if is_weak { ".weak" } else { ".globl" };
                self.data_lines.push(format!("{} {}", dir, name));
            }
            let eff_vis = visibility.as_deref().or_else(|| if !is_static { self.default_visibility.as_deref() } else { None });
            if let Some(vis) = eff_vis {
                match vis {
                    "hidden" => self.data_lines.push(format!(".hidden {}", name)),
                    "protected" => self.data_lines.push(format!(".protected {}", name)),
                    "internal" => self.data_lines.push(format!(".internal {}", name)),
                    _ => {}
                }
            }
            self.data_lines.push(format!(".type {}, {}object", name, if self.target == Target::Arm { '%' } else { '@' }));
            let obj_sz = self.type_size(&ty).max(1);
            match init {
                Some(init) => self.emit_global_init(&name, &ty, &init),
                None => {
                    let sz = if tls { self.type_size(&ty) } else { self.type_size(&ty).max(8) };
                    self.data_lines.push(format!("{}: .zero {}", name, sz));
                }
            }
            self.data_lines.push(format!(".size {}, {}", name, obj_sz));
        }
        for (alias_name, target_name, is_weak) in &self.parser.aliases {
            self.data_lines.push(format!("{} {}", if *is_weak { ".weak" } else { ".globl" }, alias_name));
            self.data_lines.push(format!(".set {}, {}", alias_name, target_name));
        }
        for w in &self.parser.weak_externs {
            self.data_lines.push(format!(".weak {}", w));
        }
        if cur_sec != Sec::Data {
            self.data_lines.push(".section .data".into());
        }
    }

    /// Emit the static data for a global object with an initializer.
    fn emit_global_init(&mut self, name: &str, ty: &Type, init: &Expr) {
        let size = self.type_size(ty);
        // Scalar `float`: stored as a rounded double in an 8-byte cell.
        if matches!(ty, Type::F32) {
            let v = self.float_const(init).unwrap_or(0.0);
            self.data_lines.push(format!("{}: .long {}", name, (v as f32).to_bits()));
            return;
        }
        // Wide string array: emit code units directly.
        if let (Type::Array(elem, Some(n)), Expr::WStr(s, kind)) = (ty, init) {
            let units = crate::ast::wstr_units(s, *kind);
            let esz = self.type_size(elem);
            let dir = if esz == 2 { ".word" } else if esz == 4 { ".long" } else { ".quad" };
            let mut vals: Vec<String> = Vec::new();
            for i in 0..*n {
                vals.push(units.get(i).map(|u| u.to_string()).unwrap_or_else(|| "0".to_string()));
            }
            self.data_lines.push(format!("{}: {} {}", name, dir, vals.join(", ")));
            return;
        }
        // `char s[] = "..."` / `char s[N] = "..."`: emit the bytes directly.
        if let (Type::Array(elem, Some(n)), Expr::Str(bytes)) = (ty, init) {
            if matches!(**elem, Type::I8 | Type::U8 | Type::Bool) {
                let mut vals: Vec<String> = Vec::new();
                for i in 0..*n {
                    let b = if i < bytes.len() { bytes[i] } else { 0 };
                    vals.push(b.to_string());
                }
                self.data_lines.push(format!("{}: .byte {}", name, vals.join(", ")));
                return;
            }
        }
        let mut leaves: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        match init {
            Expr::InitList(entries) => {
                let mut i = 0;
                self.lower_init(ty, 0, entries, &mut i, &mut leaves);
            }
            other => leaves.push((0, ty.clone(), other.clone(), None)),
        }
        // Expand complex leaves into their real/imag scalar parts.
        let mut expanded: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        for (off, lty, val, bit) in leaves {
            if let Type::Complex(el) = &lty {
                let esz = self.type_size(el);
                let (re, im) = match self.cx_static_parts(&val, &std::collections::HashMap::new()) {
                    Some((r, i)) => (Expr::Float(r), Expr::Float(i)),
                    None => match &val {
                    Expr::ComplexLit { re, im, .. } => ((**re).clone(), (**im).clone()),
                    Expr::InitList(entries) => {
                        let mut parts: Vec<Expr> = entries.iter().map(|e| e.value.clone()).collect();
                        while parts.len() < 2 { parts.push(Expr::Float(0.0)); }
                        (parts[0].clone(), parts[1].clone())
                    }
                    other => (other.clone(), Expr::Float(0.0)),
                    },
                };
                expanded.push((off, el.as_ref().clone(), re, bit));
                expanded.push((off + esz, el.as_ref().clone(), im, bit));
            } else {
                expanded.push((off, lty, val, bit));
            }
        }
        let leaves = expanded;
        // Same offset written twice (designated overlaps): last one wins.
        // Bitfield leaves are packed into bytes and OR-ed together, so several
        // fields sharing a storage unit survive.
        let mut scalars: BTreeMap<usize, (Type, Expr)> = BTreeMap::new();
        let mut bytes: BTreeMap<usize, u8> = BTreeMap::new();
        for (off, lty, val, bit) in leaves {
            match bit {
                None => {
                    scalars.insert(off, (lty, val));
                }
                Some((bit_off, width)) => {
                    let mask = if width >= 64 { u64::MAX } else { (1u64 << width) - 1 };
                    let v = ((self.int_const(&val) as u64 & mask) as u128) << bit_off;
                    let field_bits = if width >= 64 { u64::MAX } else { mask };
                    let field_mask = (field_bits as u128) << bit_off;
                    let nbytes = (bit_off + width).div_ceil(8);
                    for i in 0..nbytes {
                        let bm = ((field_mask >> (8 * i)) & 0xff) as u8;
                        let b = ((v >> (8 * i)) & 0xff) as u8;
                        let e = bytes.entry(off + i).or_insert(0);
                        *e = (*e & !bm) | b;
                    }
                }
            }
        }
        let mut items: Vec<(usize, Option<(Type, Expr)>, Option<u8>)> = vec![];
        for (o, se) in scalars {
            items.push((o, Some(se), None));
        }
        for (o, b) in bytes {
            items.push((o, None, Some(b)));
        }
        items.sort_by_key(|it| it.0);

        let mut out: Vec<String> = vec![];
        let mut cursor = 0usize;
        let mut pending_label = true;
        for (off, scalar, byte) in items {
            if off < cursor {
                continue;
            }
            if off > cursor {
                let z = off - cursor;
                if pending_label {
                    out.push(format!("{}: .zero {}", name, z));
                    pending_label = false;
                } else {
                    out.push(format!(".zero {}", z));
                }
                cursor = off;
            }
            if let Some(b) = byte {
                if pending_label {
                    out.push(format!("{}: .byte {}", name, b));
                    pending_label = false;
                } else {
                    out.push(format!(".byte {}", b));
                }
                cursor += 1;
                continue;
            }
            let Some((lty, val)) = scalar else { continue };
            let dir = self.directive_for(&lty, &val);
            match dir {
                Some((text, width)) => {
                    if pending_label {
                        out.push(format!("{}: {}", name, text));
                        pending_label = false;
                    } else {
                        out.push(text);
                    }
                    cursor += width;
                }
                None => {
                    let z = self.type_size(&lty);
                    if z > 0 {
                        if pending_label {
                            out.push(format!("{}: .zero {}", name, z));
                            pending_label = false;
                        } else {
                            out.push(format!(".zero {}", z));
                        }
                        cursor += z;
                    }
                }
            }
        }
        if pending_label {
            out.push(format!("{}: .zero {}", name, size.max(1)));
        } else if cursor < size {
            out.push(format!(".zero {}", size - cursor));
        }
        self.data_lines.extend(out);
    }

    /// One `.data` directive for a scalar leaf. Returns (text, bytes covered).
    fn directive_for(&mut self, ty: &Type, val: &Expr) -> Option<(String, usize)> {
        match ty {
            Type::Bool | Type::I8 | Type::U8 => {
                Some((format!(".byte {}", self.int_const(val)), 1))
            }
            Type::I16 | Type::U16 => Some((format!(".word {}", self.int_const(val)), 2)),
            Type::I32 | Type::U32 => Some((format!(".long {}", self.int_const(val)), 4)),
            Type::F32 => {
                let bits = self.float_const(val).map(|f| (f as f32).to_bits()).unwrap_or(0);
                Some((format!(".long {}", bits), 4))
            }
            Type::F64 => {
                let bits = self.float_const(val).map(f64::to_bits).unwrap_or(0);
                Some((format!(".quad {}", bits), 8))
            }
            Type::F80 => {
                if self.target == Target::X86_64 {
                    if let Expr::F80Lit(b) = val {
                        // Exact tbyte bytes (a float_const round-trip via
                        // f64 would lose long double precision).
                        let parts: Vec<String> = b.iter().map(|x| x.to_string()).collect();
                        return Some((format!(".byte {}", parts.join(", ")), 16));
                    }
                    let v = self.float_const(val).unwrap_or(0.0);
                    Some((format!(".tfloat {}", v), 10))
                } else {
                    // No x87 F80: the 16-byte slot holds the double bits in
                    // its low half (the cursor pads the remaining 8 bytes).
                    let bits = self.float_const(val).map(f64::to_bits).unwrap_or(0);
                    Some((format!(".quad {}", bits), 8))
                }
            }
            Type::Decimal32 => Some((format!(".long {}", self.decimal_bits_const(val, 32) as u32), 4)),
            Type::Decimal64 => Some((format!(".quad {}", self.decimal_bits_const(val, 64) as u64 as i64), 8)),
            Type::Decimal128 => {
                let b = self.decimal_bits_const(val, 128);
                Some((format!(".quad {}\n.quad {}", b as u64 as i64, (b >> 64) as u64 as i64), 16))
            }
            Type::I64 | Type::U64 => Some((format!(".quad {}", self.int_const(val)), 8)),
            Type::Ptr(_) | Type::Func { .. } => {
                let is_ptr32 = matches!(self.target, Target::Arm | Target::X86);
                let label = match val {
                    Expr::Str(s) => Some(self.gen_str(s)),
                    Expr::WStr(s, kind) => Some(self.gen_wstr(s, *kind)),
                    other => self.sym_addr(other).map(|(name, off)| {
                        if off == 0 { name } else { format!("{}{:+}", name, off) }
                    }),
                };
                match label {
                    Some(l) => {
                        if is_ptr32 {
                            Some((format!(".long {}", l), 4))
                        } else {
                            Some((format!(".quad {}", l), 8))
                        }
                    }
                    None => {
                        if is_ptr32 {
                            Some((format!(".long {}", self.int_const(val) as i32), 4))
                        } else {
                            Some((format!(".quad {}", self.int_const(val)), 8))
                        }
                    }
                }
            }
            _ => None,
        }
    }

    fn emit_global_addr(&mut self, sym: SymId, name: &str) {
        if matches!(self.parser.syms[sym].visibility.as_deref(), Some("hidden" | "internal")) {
            self.b.str_addr(name);
        } else {
            self.b.global_addr(name);
        }
    }

    /// Address of a compound literal object: static storage goes
    /// through its global symbol, block-scope through its stack slot.
    fn compound_lit_addr(&mut self, sym: SymId) {
        if self.parser.syms[sym].is_global {
            let name = self.parser.syms[sym].link_name().to_string();
            self.emit_global_addr(sym, &name);
        } else {
            let slot = self.sym_slot(sym);
            self.b.local_addr(slot);
        }
    }

    /// Resolve a constant address expression to `(symbol, byte offset)`.
    fn sym_addr(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::CompoundLit { sym, .. } => Some((self.parser.syms[*sym].link_name().to_string(), 0)),
            Expr::Ident(sym) => Some((self.parser.syms[*sym].link_name().to_string(), 0)),
            Expr::Str(_) => None,
            Expr::UnaryOp(UnOp::Addr, inner) => self.sym_addr_lvalue(inner),
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(inner),
            Expr::Index(base, idx) => {
                let (name, off) = self.sym_addr_value(base)?;
                let i = self.parser.const_eval(idx)?;
                let elem = match self.parser.expr_type(base) {
                    Type::Array(t, _) | Type::Ptr(t) => self.type_size(&t),
                    _ => 1,
                };
                Some((name, off + i * elem as i64))
            }
            Expr::BinOp(BinOp::Add, a, b) => {
                if let Some((name, off)) = self.sym_addr(a) {
                    if let Some(v) = self.parser.const_eval(b) {
                        return Some((name, off + v));
                    }
                }
                let (name, off) = self.sym_addr(b)?;
                let v = self.parser.const_eval(a)?;
                Some((name, off + v))
            }
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.sym_addr(inner),
            _ => None,
        }
    }

    fn sym_addr_value(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::Ident(sym) => Some((self.parser.syms[*sym].link_name().to_string(), 0)),
            Expr::Field(..) if matches!(self.parser.expr_type(e), Type::Array(..)) => self.sym_addr_lvalue(e),
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.sym_addr_value(inner),
            other => self.sym_addr(other),
        }
    }

    fn sym_addr_lvalue(&self, e: &Expr) -> Option<(String, i64)> {
        match e {
            Expr::CompoundLit { sym, .. } => Some((self.parser.syms[*sym].link_name().to_string(), 0)),
            Expr::Ident(sym) => Some((self.parser.syms[*sym].link_name().to_string(), 0)),
            Expr::Index(base, idx) => {
                let (name, off) = self.sym_addr_value(base)?;
                let i = self.parser.const_eval(idx)?;
                let elem = match self.parser.expr_type(base) {
                    Type::Array(t, _) | Type::Ptr(t) => self.type_size(&t),
                    _ => 1,
                };
                Some((name, off + i * elem as i64))
            }
            Expr::Field(base, name) => {
                let (gname, off) = self.sym_addr_lvalue(base)?;
                let fo = self.parser.field_offset(&self.parser.expr_type(base), name);
                Some((gname, off + fo as i64))
            }
            Expr::UnaryOp(UnOp::Deref, inner) => self.sym_addr(inner),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.sym_addr_lvalue(inner),
            other => self.sym_addr(other),
        }
    }

    fn int_const(&self, val: &Expr) -> i64 {
        self.parser.const_eval(val).unwrap_or_else(|| match val {
            Expr::Float(f) => *f as i64,
            Expr::F80Lit(b) => crate::ast::f80_to_f64(b) as i64,
            _ => 0,
        })
    }

    /// Constant-evaluate a static-initializer complex expression,
    /// following parser desugaring (materialized temps in StmtExpr
    /// assigns, `__real__`/`__imag__` parts over those temps).
    fn cx_static_parts(&self, e: &Expr, env: &std::collections::HashMap<SymId, (f64, f64)>) -> Option<(f64, f64)> {
        match e {
            Expr::ComplexLit { re, im, .. } => {
                Some((self.scalar_static(re, env)?, self.scalar_static(im, env)?))
            }
            Expr::StmtExpr { stmts, value } => {
                let mut env = env.clone();
                for stmt in stmts {
                    match stmt {
                        Stmt::Expr(Expr::Assign(AssignOp::Set, l, r)) => {
                            if let Expr::Ident(sym) = l.as_ref() {
                                let v = self.cx_static_parts(r, &env)
                                    .or_else(|| self.scalar_static(r, &env).map(|x| (x, 0.0)))?;
                                env.insert(*sym, v);
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
                self.cx_static_parts(value, &env)
            }
            Expr::Ident(sym) => env.get(sym).copied(),
            Expr::Cast(to, inner) => {
                if matches!(self.parser.ty(*to), Type::Complex(_)) {
                    self.cx_static_parts(inner, env)
                } else {
                    self.scalar_static(e, env).map(|v| (v, 0.0))
                }
            }
            Expr::Qual(_, inner) => self.cx_static_parts(inner, env),
            Expr::Cond(c, a, b) => {
                let cv = self.scalar_static(c, env)?;
                if cv != 0.0 { self.cx_static_parts(a, env) } else { self.cx_static_parts(b, env) }
            }
            other => self.scalar_static(other, env).map(|v| (v, 0.0)),
        }
    }

    fn scalar_static(&self, e: &Expr, env: &std::collections::HashMap<SymId, (f64, f64)>) -> Option<f64> {
        // Pure constant subexpressions go through the parser evaluator
        // (exact integer semantics included).
        fn has_env_ref(e: &Expr) -> bool {
            match e {
                Expr::Ident(_) | Expr::ComplexPart { .. } => true,
                Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::UnaryOp(_, a) => has_env_ref(a),
                Expr::BinOp(_, a, b) => has_env_ref(a) || has_env_ref(b),
                Expr::Cond(c, a, b) => has_env_ref(c) || has_env_ref(a) || has_env_ref(b),
                Expr::ComplexLit { re, im, .. } => has_env_ref(re) || has_env_ref(im),
                _ => false,
            }
        }
        if !has_env_ref(e) {
            return self.parser.const_eval_f64(e);
        }
        match e {
            Expr::ComplexPart { imag, e: inner } => {
                if let Expr::Ident(sym) = inner.as_ref() {
                    let p = env.get(sym)?;
                    Some(if *imag { p.1 } else { p.0 })
                } else {
                    let p = self.cx_static_parts(inner, env)?;
                    Some(if *imag { p.1 } else { p.0 })
                }
            }
            Expr::Ident(sym) => env.get(sym).map(|p| p.0),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.scalar_static(inner, env),
            Expr::UnaryOp(op, a) => match op {
                UnOp::Neg => Some(-self.scalar_static(a, env)?),
                UnOp::Plus => self.scalar_static(a, env),
                UnOp::Not => Some((self.scalar_static(a, env)? == 0.0) as i64 as f64),
                _ => None,
            },
            Expr::BinOp(op, a, b) => {
                let x = self.scalar_static(a, env)?;
                let y = self.scalar_static(b, env)?;
                match op {
                    BinOp::Add => Some(x + y),
                    BinOp::Sub => Some(x - y),
                    BinOp::Mul => Some(x * y),
                    BinOp::Div => Some(x / y),
                    BinOp::Eq => Some((x == y) as i64 as f64),
                    BinOp::Ne => Some((x != y) as i64 as f64),
                    BinOp::Lt => Some((x < y) as i64 as f64),
                    BinOp::Le => Some((x <= y) as i64 as f64),
                    BinOp::Gt => Some((x > y) as i64 as f64),
                    BinOp::Ge => Some((x >= y) as i64 as f64),
                    BinOp::LogAnd => Some((x != 0.0 && y != 0.0) as i64 as f64),
                    BinOp::LogOr => Some((x != 0.0 || y != 0.0) as i64 as f64),
                    _ => None,
                }
            }
            Expr::Cond(c, a, b) => {
                if self.scalar_static(c, env)? != 0.0 { self.scalar_static(a, env) } else { self.scalar_static(b, env) }
            }
            _ => None,
        }
    }

    fn decimal_bits_const(&self, val: &Expr, width: u8) -> u128 {
        match val {
            Expr::DecimalLit { bits, .. } => *bits,
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.decimal_bits_const(inner, width),
            Expr::UnaryOp(UnOp::Neg, inner) => {
                self.decimal_bits_const(inner, width) ^ (1u128 << (width as u32 - 1))
            }
            Expr::UnaryOp(UnOp::Plus, inner) => self.decimal_bits_const(inner, width),
            Expr::Int(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![v.unsigned_abs()]));
                crate::ast::encode_bid_digits(*v < 0, &d, 0, width)
            }
            Expr::UInt(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![*v]));
                crate::ast::encode_bid_digits(false, &d, 0, width)
            }
            Expr::Char(v) => {
                let d = crate::ast::big_to_decimal_digits(&crate::ast::Big(vec![v.unsigned_abs()]));
                crate::ast::encode_bid_digits(*v < 0, &d, 0, width)
            }
            Expr::F80Lit(b) => crate::ast::encode_bid_from_f64(crate::ast::f80_to_f64(b), width),
            _ => self.float_const(val).map(|f| crate::ast::encode_bid_from_f64(f, width)).unwrap_or(0),
        }
    }

    fn float_const(&self, val: &Expr) -> Option<f64> {
        match val {
            Expr::Float(f) => Some(*f),
            Expr::F80Lit(b) => Some(crate::ast::f80_to_f64(b)),
            Expr::Int(v) => Some(*v as f64),
            Expr::UInt(v) => Some(*v as f64),
            Expr::Cast(_, inner) | Expr::Qual(_, inner) => self.float_const(inner),
            Expr::UnaryOp(UnOp::Neg, inner) => self.float_const(inner).map(|v| -v),
            Expr::UnaryOp(UnOp::Plus, inner) => self.float_const(inner),
            Expr::BinOp(op, a, b) => {
                // Integer arithmetic keeps C semantics (truncating division),
                // floating point is evaluated as f64.
                if !is_double_ty(&self.parser.expr_type(val)) {
                    return self.parser.const_eval(val).map(|v| v as f64);
                }
                let x = self.float_const(a)?;
                let y = self.float_const(b)?;
                match op {
                    BinOp::Add => Some(x + y),
                    BinOp::Sub => Some(x - y),
                    BinOp::Mul => Some(x * y),
                    BinOp::Div => Some(x / y),
                    _ => None,
                }
            }
            _ => self.parser.const_eval(val).map(|v| v as f64),
        }
    }

    /// Immediate subobjects of an aggregate: (offset, type, designator step,
    /// bitfield (bit offset in byte, width)). Bitfields must use the same
    /// layout as member access, otherwise an initializer would store the
    /// value at a byte boundary instead of packing the bits.
    fn subobjects(&self, ty: &Type) -> Vec<(usize, Type, DesignatorStep, Option<(usize, usize)>)> {
        match ty {
            Type::Array(elem, Some(n)) => {
                let es = self.type_size(elem);
                (0..*n)
                    .map(|i| (i * es, (**elem).clone(), DesignatorStep::Index(i), None))
                    .collect()
            }
            Type::Vector(elem, n) => {
                let es = self.type_size(elem);
                (0..*n)
                    .map(|i| (i * es, (**elem).clone(), DesignatorStep::Index(i), None))
                    .collect()
            }
            Type::Struct { .. } => {
                let (is_union, packed) = match ty {
                    Type::Struct { is_union, packed, .. } => (*is_union, *packed),
                    _ => (false, false),
                };
                let Some(fields) = self.parser.resolve_struct(ty) else { return vec![] };
                self.compute_layout(&fields, is_union, packed)
                    .into_iter()
                    .map(|l| (l.byte_off, l.ty, DesignatorStep::Field(l.name), l.bit))
                    .collect()
            }
            _ => vec![],
        }
    }

    /// Lower an initializer list into flat scalar assignments
    /// `(offset, type, expr, bitfield (bit_off, width))`.
    fn lower_init(
        &self,
        ty: &Type,
        base_off: usize,
        entries: &[InitEntry],
        idx: &mut usize,
        out: &mut Vec<(usize, Type, Expr, Option<(usize, usize)>)>,
    ) {
        // A string literal initializing a character array subobject (e.g. a
        // struct member `char lang[32] = "en"`): expand to per-byte leaves.
        if let Type::Array(elem, Some(n)) = ty {
            if matches!(**elem, Type::I8 | Type::U8 | Type::Bool) {
                if let Some(ent) = entries.get(*idx) {
                    if ent.designator.is_empty() {
                        if let Expr::Str(bytes) = &ent.value {
                            for i in 0..*n {
                                let b = if i < bytes.len() { bytes[i] } else { 0 };
                                out.push((base_off + i, (**elem).clone(), Expr::Char(b as i64), None));
                            }
                            *idx += 1;
                            return;
                        }
                    }
                }
            }
        }
        let subs = self.subobjects(ty);
        if subs.is_empty() {
            if *idx < entries.len() {
                if !matches!(entries[*idx].value, Expr::InitList(_)) {
                    out.push((base_off, ty.clone(), entries[*idx].value.clone(), None));
                }
                *idx += 1;
            }
            return;
        }
        let mut si = 0usize;
        while *idx < entries.len() {
            let ent = &entries[*idx];
            if !ent.designator.is_empty() {
                let step = ent.designator[0].clone();
                let Some(pos) = subs.iter().position(|s| s.2 == step) else {
                    *idx += 1;
                    continue;
                };
                let (off, sty, _, bit) = subs[pos].clone();
                let rest = &ent.designator[1..];
                if rest.is_empty() {
                    self.assign_one(&sty, base_off + off, bit, &ent.value, out);
                } else {
                    let e2 = InitEntry { designator: rest.to_vec(), value: ent.value.clone() };
                    let mut j = 0;
                    self.lower_init(&sty, base_off + off, &[e2], &mut j, out);
                }
                *idx += 1;
                si = pos + 1;
                continue;
            }
            if si >= subs.len() {
                break;
            }
            let (off, sty, _, bit) = subs[si].clone();
            match &ent.value {
                Expr::InitList(inner) => {
                    *idx += 1;
                    let mut j = 0;
                    self.lower_init(&sty, base_off + off, inner, &mut j, out);
                }
                _ if is_aggregate(&sty)
                    && (matches!(ent.value, Expr::Str(_)) || !is_aggregate(&self.parser.expr_type(&ent.value))) =>
                {
                    // Braces omitted: the following entries initialize this
                    // subobject's members.
                    self.lower_init(&sty, base_off + off, entries, idx, out);
                }
                _ if is_aggregate(&sty) => {
                    // A whole aggregate value (already braced or an lvalue).
                    out.push((base_off + off, sty.clone(), ent.value.clone(), bit));
                    *idx += 1;
                }
                _ => {
                    out.push((base_off + off, sty.clone(), ent.value.clone(), bit));
                    *idx += 1;
                }
            }
            si += 1;
        }
    }

    fn assign_one(
        &self,
        ty: &Type,
        off: usize,
        bit: Option<(usize, usize)>,
        value: &Expr,
        out: &mut Vec<(usize, Type, Expr, Option<(usize, usize)>)>,
    ) {
        match value {
            Expr::InitList(inner) => {
                let mut j = 0;
                self.lower_init(ty, off, inner, &mut j, out);
            }
            _ if bit.is_none() && is_aggregate(ty) => {
                if matches!(value, Expr::Str(_)) {
                    // A string literal initializing a char array subobject is
                    // expanded to per-byte stores by lower_init.
                    let e = InitEntry { designator: vec![], value: value.clone() };
                    let mut j = 0;
                    self.lower_init(ty, off, &[e], &mut j, out);
                } else {
                    // Any other aggregate value is copied as a whole.
                    out.push((off, ty.clone(), value.clone(), None));
                }
            }
            _ => out.push((off, ty.clone(), value.clone(), bit)),
        }
    }

    fn zero_local(&mut self, slot: usize, size: usize) {
        let mut off = 0usize;
        while off < size {
            let rem = size - off;
            let (ty, w) = if rem >= 8 {
                (Type::I64, 8)
            } else if rem >= 4 {
                (Type::I32, 4)
            } else if rem >= 2 {
                (Type::I16, 2)
            } else {
                (Type::I8, 1)
            };
            self.b.imm(0);
            self.b.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.b.pop_second();
            self.b.store_ind(&ty);
            off += w;
        }
    }

    fn store_local_at(&mut self, slot: usize, off: usize, ty: &Type, val: &Expr) {
        let vty = self.parser.expr_type(val);
        // A whole aggregate subobject initialized from an lvalue or a compound
        // literal must be copied, not truncated to its first member.
        if is_aggregate(ty) {
            let by_addr = matches!(
                val,
                Expr::Ident(_) | Expr::Index(..) | Expr::Field(..) | Expr::PtrField(..)
                    | Expr::UnaryOp(UnOp::Deref, _) | Expr::Str(_)
                    | Expr::CompoundLit { .. } | Expr::StmtExpr { .. }
            ) || matches!(val, Expr::Call { .. });
            if by_addr {
                self.eval_lvalue(val);
                self.b.push();
                self.b.local_addr(slot);
                self.b.add_const(off);
                self.b.pop_second();
                self.b.copy_ind(ty);
                return;
            }
        }
        if matches!(ty, Type::Complex(_)) {
            // Complex leaf: eval leaves a temp address in acc (converting
            // scalar/foreign-element values as needed); copy it out.
            let sp_before = self.sp_off;
            self.eval_cx_typed(val, ty);
            self.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.pop_second();
            self.b.copy_ind(ty);
            let leaked = self.sp_off - sp_before;
            if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
            return;
        }
        if self.is_f80(ty) {
            self.eval(val);
            self.cast_conv(&vty, ty);
            self.b.push();
            self.b.local_addr(slot);
            self.b.add_const(off);
            self.b.f80_store_ind();
            self.drop_slots(2);
            return;
        }
        self.eval(val);
        if self.is_f80(&vty) {
            self.cast_conv(&vty, ty);
        } else if is_double_ty(ty) && !is_double_ty(&vty) {
            self.b.cast(&vty, &Type::F64);
        } else if matches!(ty, Type::Bool) {
            self.b.cast(&vty, &Type::Bool);
        } else if is_int_ty(ty) {
            self.b.cast(&vty, ty);
        }
        self.b.push();
        self.b.local_addr(slot);
        self.b.add_const(off);
        self.b.pop_second();
        let sty = if matches!(ty, Type::Bool) { Type::U8 } else { ty.clone() };
        self.b.store_ind(&sty);
    }

    /// Emit zeroing + element stores for a local aggregate initializer.
    fn emit_local_init(&mut self, sym: SymId, init: &Expr) {
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        let Some(slot) = self.parser.syms[sym].slot else { return };
        let size = self.type_size(&ty);
        self.zero_local(slot, size);
        let entries: Vec<InitEntry> = match init {
            Expr::InitList(v) => v.clone(),
            Expr::Str(bytes) => {
                // `char s[N] = "..."` initializes byte by byte.
                bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| InitEntry {
                        designator: vec![DesignatorStep::Index(i)],
                        value: Expr::Char(*b as i64),
                    })
                    .collect()
            }
            Expr::WStr(s, kind) => {
                crate::ast::wstr_units(s, *kind)
                    .iter()
                    .enumerate()
                    .map(|(i, u)| InitEntry {
                        designator: vec![DesignatorStep::Index(i)],
                        value: Expr::Int(*u as i64),
                    })
                    .collect()
            }
            other => {
                let ety = self.parser.expr_type(other);
                self.eval(other);
                self.store_var(sym, &ety);
                return;
            }
        };
        let mut leaves: Vec<(usize, Type, Expr, Option<(usize, usize)>)> = vec![];
        let mut i = 0;
        self.lower_init(&ty, 0, &entries, &mut i, &mut leaves);
        for (off, lty, val, bit) in leaves {
            match bit {
                Some((bit_off, width)) => {
                    self.bitfield_write(&Expr::Ident(sym), false, (off, bit_off, width, lty), &val);
                }
                None => self.store_local_at(slot, off, &lty, &val),
            }
        }
    }

    fn gen_str(&mut self, s: &[u8]) -> String {
        self.str_n += 1;
        let label = format!(".Lstr{}", self.str_n);
        self.rodata.push((label.clone(), s.to_vec()));
        label
    }

    // ---------- functions ----------
    fn gen_func(&mut self, func: &FuncDef) {
        #[cfg(feature = "loongarch64")]
        if self.target == Target::LoongArch64
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                Ok(mut irf) => {
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_loongarch64_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_loongarch64::emit_loongarch64(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
                Err(reason) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: FALLBACK {} ({}, loongarch64)", func.name, reason);
                    }
                }
            }
        }
        #[cfg(feature = "ppc64le")]
        if self.target == Target::Ppc64
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                Ok(mut irf) => {
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_ppc64le_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_ppc64le::emit_ppc64le(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
                Err(reason) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: FALLBACK {} ({}, ppc64le)", func.name, reason);
                    }
                }
            }
        }
        #[cfg(feature = "arm")]
        if self.target == Target::Arm
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                crate::ir::optimize_ir(&mut irf);
                if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                    crate::ir::optimize_ir(&mut irf);
                }
                let has_64 = irf.vreg_tys.iter().any(|t| t.is_64())
                    || irf.sym_tys.values().any(|t| t.is_64())
                    || irf.ret_ty.map_or(false, |t| t.is_64());
                if !has_64 {
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_arm_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_arm::emit_arm(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
            }
        }
        #[cfg(feature = "i386")]
        if self.target == Target::X86
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                crate::ir::optimize_ir(&mut irf);
                if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                    crate::ir::optimize_ir(&mut irf);
                }
                let has_64 = irf.vreg_tys.iter().any(|t| t.is_64())
                    || irf.sym_tys.values().any(|t| t.is_64())
                    || irf.ret_ty.map_or(false, |t| t.is_64());
                if !has_64 {
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_i386_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_i386::emit_i386(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
            }
        }
        #[cfg(feature = "riscv64")]
        if self.target == Target::RiscV64
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                Ok(mut irf) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: OK {} (riscv64)", func.name);
                    }
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_riscv64_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_riscv64::emit_riscv64(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
                Err(reason) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: FALLBACK {} ({}, riscv64)", func.name, reason);
                    }
                }
            }
        }
        #[cfg(feature = "aarch64")]
        if self.target == Target::Aarch64
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                Ok(mut irf) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: OK {} (aarch64)", func.name);
                    }
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                            .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                        let mut str_labels = Vec::new();
                        if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                            if let Some(chunk) = crate::ir_direct::emit_aarch64_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines = crate::ir_aarch64::emit_aarch64(&irf, self.pic, &mut |bytes| {
                            self.str_n += 1;
                            let label = format!(".Lstr{}", self.str_n);
                            str_labels.push((label.clone(), bytes.to_vec()));
                            label
                        });
                        self.rodata.extend(str_labels);
                        for line in lines {
                            self.b.emit(line);
                        }
                        return;
                    }
                }
                Err(reason) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: FALLBACK {} ({}, aarch64)", func.name, reason);
                    }
                }
            }
        }
        #[cfg(feature = "x86_64")]
        if self.target == Target::X86_64
            && self.opt_level >= 1
            && !self.debug_info
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, &self.parser) {
                Ok(mut irf) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: OK {}", func.name);
                    }
                    crate::ir::optimize_ir(&mut irf);
                    let budget = if self.opt_level == 5 {
                        0
                    } else if self.opt_level == 4 {
                        12
                    } else {
                        self.pgo_use.as_ref().map_or(usize::MAX, |p| p.inline_budget(&func.name))
                    };
                    if budget > 0 && crate::ir::inline_ir_calls_with_budget(&mut irf, &self.ir_inline_pool, budget) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if let Some(ref prof) = self.pgo_use {
                        if let Some(cnts) = prof.func_counts.get(&func.name) {
                            crate::lto_pgo::apply_pgo_layout(&mut irf, cnts);
                        }
                    }
                    if self.lto {
                        self.lto_ir_funcs.push(irf.clone());
                    }
                    let eff_vis = self.parser.syms[func.sym].visibility.as_deref()
                        .or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
                    let mut str_labels = Vec::new();
                    if self.direct_elf && self.pgo_gen.is_none() && eff_vis.is_none() {
                        if let Some(chunk) = crate::ir_x86_emit::emit_x86_64_direct(
                            &irf,
                            self.no_sse,
                            &mut |bytes| {
                                self.str_n += 1;
                                let label = format!(".Lstr{}", self.str_n);
                                str_labels.push((label.clone(), bytes.to_vec()));
                                label
                            },
                        ) {
                            self.rodata.extend(str_labels);
                            self.direct_chunks.push(chunk);
                            return;
                        }
                    }
                    let mut lines = crate::ir_codegen::emit_x86_64(&irf, self.pic, self.no_sse, &mut |bytes| {
                        self.str_n += 1;
                        let label = format!(".Lstr{}", self.str_n);
                        str_labels.push((label.clone(), bytes.to_vec()));
                        label
                    });
                    if self.pgo_gen.is_some() {
                        let nb = irf.blocks.len();
                        lines = crate::lto_pgo::instrument_x86_64_ir_lines(lines, &irf.name, nb);
                        self.pgo_funcs.push((irf.name.clone(), nb));
                    }
                    self.rodata.extend(str_labels);
                    if let Some(vis) = eff_vis {
                        match vis {
                            "hidden" => self.b.emit(format!(".hidden {}", func.name)),
                            "protected" => self.b.emit(format!(".protected {}", func.name)),
                            "internal" => self.b.emit(format!(".internal {}", func.name)),
                            _ => {}
                        }
                    }
                    for line in lines {
                        self.b.emit(line);
                    }
                    return;
                }
                Err(reason) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: FALLBACK {} ({})", func.name, reason);
                    }
                }
            }
        }
        self.sp_off = 0;
        self.cur_name = func.name.clone();
        self.cur_ret = self.parser.ty(func.ret).clone();
        self.cur_sret = func.sret.map(|sym| self.sym_slot(sym));
        self.reg_of = vec![None; self.parser.syms.len()];
        self.freg_of = vec![None; self.parser.syms.len()];
        self.fp_syms = Vec::new();
        self.addr_taken = HashSet::new();
        for st in &func.body {
            addr_taken_stmt(st, &mut self.addr_taken);
        }
        let mut nregs = 0;
        // Functions with loops get registers; at -O2 call-containing
        // functions do too (callee-saved copies beat slot traffic across
        // calls). The save/restore cost is not worth it otherwise for
        // small leaf functions.
        if self.b.nregs() > 0
            && (stmts_have_loop(&func.body) || (self.opt_level >= 2 && stmts_have_call(&func.body)))
        {
            let mut taken = HashSet::new();
            for s in &func.body {
                addr_taken_stmt(s, &mut taken);
            }
            let mut cands: Vec<SymId> = func.params.clone();
            for s in &func.body {
                collect_decls(s, &mut cands);
            }
            let cap = self.b.nregs();
            let cands: Vec<SymId> = cands.into_iter().filter(|&s| self.reg_candidate(s, &taken)).collect();
            let intervals = compute_liveness_intervals(&func.body, &func.params, &cands);
            let mut active: Vec<(usize, usize)> = Vec::new(); // (last_idx, reg)
            let mut used_regs = 0usize;
            for (sym, first, last) in intervals {
                active.retain(|&(l, _)| l >= first);
                let busy: Vec<bool> = (0..cap).map(|r| active.iter().any(|&(_, ar)| ar == r)).collect();
                if let Some(r) = (0..cap).find(|&r| !busy[r]) {
                    self.reg_of[sym] = Some(r);
                    active.push((last, r));
                    used_regs = used_regs.max(r + 1);
                }
            }
            nregs = used_regs;
        }
        // XMM-allocated `double` locals (x86-64); spilled around calls.
        let mut nfregs = 0;
        if !self.no_sse && self.b.nfregs() > 0 && stmts_have_loop(&func.body) {
            let mut taken = HashSet::new();
            for s in &func.body {
                addr_taken_stmt(s, &mut taken);
            }
            let mut cands: Vec<SymId> = func.params.clone();
            for s in &func.body {
                collect_decls(s, &mut cands);
            }
            let cap = self.b.nfregs();
            for sym in cands {
                if nfregs >= cap {
                    break;
                }
                if self.freg_candidate(sym, &taken) {
                    self.freg_of[sym] = Some(nfregs);
                    if let Some(slot) = self.parser.syms[sym].slot {
                        self.fp_syms.push((nfregs, slot));
                    }
                    nfregs += 1;
                }
            }
        }
        // Loop-invariant FP constants get callee-saved xmm12+ registers
        // (loaded once in the prologue instead of per iteration).
        self.fp_const_regs.clear();
        if !self.no_sse && self.target == Target::X86_64 && stmts_have_loop(&func.body) {
            let mut seen: Vec<u64> = Vec::new();
            for s in &func.body {
                collect_fp_consts_stmt(s, &mut seen);
            }
            for (idx, bits) in seen.into_iter().enumerate().take(4) {
                self.fp_const_regs.insert(bits, 12 + idx as u32);
                self.fp_const_label(bits);
            }
        }
        self.b.set_nregs(nregs);
        self.b.set_nfregs(nfregs);
        self.b.set_nconst_regs(self.fp_const_regs.len());
        self.b.set_va_save(if func.va_area.is_some() { 1 } else { 0 });
        // Frameless (x86-64): no %rbp setup when no stack slot is ever
        // addressed — all params live in callee registers, no locals,
        // no sret/va/VLA/inline-asm/alloca.
        let frameless = self.target == Target::X86_64
            && self.cur_sret.is_none()
            && func.va_area.is_none()
            && func
                .params
                .iter()
                .all(|s| self.reg_of[*s].is_some() && self.arg_lanes(self.parser.sym_ty(*s)) == 1)
            && !self.freg_of.iter().any(|f| f.is_some())
            && {
                let mut d = Vec::new();
                for s in &func.body {
                    collect_decls(s, &mut d);
                }
                d.is_empty()
            }
            && func.frame_size == 0
            && !stmts_have_call(&func.body)
            && !stmt_has_frameless_blocker_stmts(&func.body, &self.parser.syms);
        self.b.set_no_frame(frameless);
        self.align_base = if self.target == Target::X86_64 {
            (8 * nregs + if frameless { 8 } else { 0 }) % 16
        } else {
            0
        };
        let frame = if frameless { 0 } else { align_up(func.frame_size, self.b.frame_align()) };
        let custom_sec = self.parser.syms[func.sym].section.clone();
        if let Some(ref sec) = custom_sec {
            self.b.emit(format!(".section {},\"ax\",{}progbits", sec, if self.target == Target::Arm { '%' } else { '@' }));
        }
        self.b.func_begin(&func.name, frame, func.is_static);
        if let Some((n, _m)) = self.patchable_fn_entry {
            for _ in 0..n {
                self.b.emit("nop".into());
            }
        }
        if self.debug_info {
            self.b.emit(".cfi_startproc".into());
            if !self.parser.file_name.is_empty() {
                self.b.emit(format!(".loc 1 {} 0", func.line.max(1)));
            }
            #[cfg(feature = "dwarf")]
            if self.emit_dwarf_meta {
                let rdesc = dwarf_type_desc(self.target, &self.parser.resolve_ty(self.parser.ty(func.ret)));
                self.b.emit(format!(".crusty_dbg_fn {} {} {} {}", func.name, func.line.max(1), rdesc, func.is_static as u8));
                for &psym in &func.params {
                    let s = &self.parser.syms[psym];
                    if !s.name.is_empty() {
                        if let Some(slot) = s.slot {
                            let tdesc = dwarf_type_desc(self.target, &self.parser.resolve_ty(self.parser.ty(s.ty)));
                            self.b.emit(format!(".crusty_dbg_var 1 {} {} {} -{}", s.name, s.decl_line.max(1), tdesc, slot));
                        }
                    }
                }
                let mut local_syms = Vec::new();
                for st in &func.body {
                    collect_decls(st, &mut local_syms);
                }
                for lsym in local_syms {
                    let s = &self.parser.syms[lsym];
                    if !s.name.is_empty() {
                        if let Some(slot) = s.slot {
                            let tdesc = dwarf_type_desc(self.target, &self.parser.resolve_ty(self.parser.ty(s.ty)));
                            self.b.emit(format!(".crusty_dbg_var 0 {} {} {} -{}", s.name, s.decl_line.max(1), tdesc, slot));
                        }
                    }
                }
            }
        }
        if !func.is_static && self.parser.syms[func.sym].is_weak {
            self.b.emit(format!(".weak {}", func.name));
        }
        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or_else(|| if !func.is_static { self.default_visibility.as_deref() } else { None });
        if let Some(vis) = eff_vis {
            match vis {
                "hidden" => self.b.emit(format!(".hidden {}", func.name)),
                "protected" => self.b.emit(format!(".protected {}", func.name)),
                "internal" => self.b.emit(format!(".internal {}", func.name)),
                _ => {}
            }
        }
        let mut params: Vec<(usize, Type)> = func
            .params
            .iter()
            .map(|s| (self.sym_slot(*s), self.parser.sym_ty(*s).clone()))
            .collect();
        if let Some(slot) = self.cur_sret {
            params.insert(0, (slot, Type::Ptr(self.parser.tref(func.ret).clone())));
        }
        // A struct passed by value arrives as one eightbyte per slot.
        let mut lane_params: Vec<(usize, Arg)> = Vec::new();
        let mut gid: u32 = 0;
        for (slot, ty) in &params {
            let n = self.arg_lanes(ty);
            let mem = self.arg_is_mem(ty);
            if n > 1 { gid += 1; }
            for k in 0..n {
                lane_params.push((
                    slot.saturating_sub(8 * k),
                    Arg {
                        ty: if self.is_f80(ty) {
                            Type::I64
                        } else if n == 1 && matches!(ty, Type::Complex(el) if matches!(el.as_ref(), Type::F32)) && self.target == Target::X86_64 {
                            Type::F64
                        } else if n > 1 {
                            self.lane_class(ty, k)
                        } else {
                            Self::single_lane_ty(ty)
                        },
                        mem,
                        group: if n > 1 { gid } else { 0 },
                    },
                ));
            }
        }
        let varargs = matches!(
            self.parser.sym_ty(func.sym),
            Type::Func { varargs: true, .. }
        );
        // x86-64: register-allocated scalar params move straight into
        // their callee register in backend.params (no slot round-trip).
        let mut direct_params: HashSet<SymId> = HashSet::new();
        if self.target == Target::X86_64 {
            let mut plan: Vec<(usize, Option<usize>, Option<usize>)> = Vec::new();
            let mut lane = if self.cur_sret.is_some() {
                self.arg_lanes(self.parser.ty(func.ret))
            } else {
                0
            };
            for sym in &func.params {
                let n = self.arg_lanes(self.parser.sym_ty(*sym));
                if n == 1 {
                    if let Some(r) = self.reg_of[*sym] {
                        plan.push((lane, Some(r), None));
                        direct_params.insert(*sym);
                    } else if let Some(r) = self.freg_of[*sym] {
                        plan.push((lane, None, Some(r)));
                        direct_params.insert(*sym);
                    }
                }
                lane += n;
            }
            self.b.reg_param_plan(&plan);
        }
        self.b.params(&lane_params, varargs);
        self.va_info = None;
        if let Some(area_sym) = func.va_area {
            let area = self.sym_slot(area_sym);
            let gp = lane_params.iter().filter(|(_, a)| !is_sse(&a.ty)).count().min(6) as u32;
            let fp = lane_params.iter().filter(|(_, a)| is_sse(&a.ty)).count().min(8) as u32;
            self.b.va_save_regs(area);
            self.va_info = Some((area, gp, fp));
        }
        // Move register-allocated parameters out of their stack slots.
        for sym in &func.params {
            if direct_params.contains(sym) {
                continue;
            }
            if let Some(r) = self.reg_of[*sym] {
                self.b.local_load(self.sym_slot(*sym));
                if self.target == Target::X86_64 {
                    match self.parser.sym_ty(*sym) {
                        Type::I32 => self.b.emit("movslq %eax, %rax".into()),
                        Type::I16 => self.b.emit("movswq %ax, %rax".into()),
                        Type::I8 => self.b.emit("movsbq %al, %rax".into()),
                        _ => {}
                    }
                }
                self.b.reg_store(r);
            }
            if let Some(r) = self.freg_of[*sym] {
                self.b.local_load(self.sym_slot(*sym));
                self.b.freg_store(r);
            }
        }
        // Sign-extend narrow signed parameters in their slots (incoming
        // values are zero-extended by the ABI), enabling extend-free
        // loads at -O2.
        if self.opt_level >= 2 && self.target == Target::X86_64 {
            for sym in &func.params {
                if self.reg_of[*sym].is_none() && self.freg_of[*sym].is_none() {
                    let slot = self.sym_slot(*sym);
                    match self.parser.sym_ty(*sym) {
                        Type::I32 => {
                            self.b.emit(format!("movslq -{}(%rbp), %rax", slot));
                            self.b.emit(format!("movq %rax, -{}(%rbp)", slot));
                        }
                        Type::I16 => {
                            self.b.emit(format!("movswq -{}(%rbp), %rax", slot));
                            self.b.emit(format!("movq %rax, -{}(%rbp)", slot));
                        }
                        Type::I8 => {
                            self.b.emit(format!("movsbq -{}(%rbp), %rax", slot));
                            self.b.emit(format!("movq %rax, -{}(%rbp)", slot));
                        }
                        _ => {}
                    }
                }
            }
        }
        let const_inits: Vec<(u64, u32)> = self.fp_const_regs.iter().map(|(b, r)| (*b, *r)).collect();
        for (bits, reg) in const_inits {
            let label = self.fp_const_label(bits);
            self.b.emit(format!("movsd {}(%rip), %xmm{}", label, reg));
        }
        self.gen_stmts(&func.body);
        self.b.imm(0);
        if self.struct_return_mem(self.parser.ty(func.ret)) {
            // sret functions return via hidden pointer; backend ret() for a
            // struct assumes register lanes (at most two eightbytes), so a
            // trailing fallthrough epilogue must not pass the struct itself.
            self.b.ret(&Type::Ptr(self.parser.tref(func.ret).clone()));
        } else {
            self.b.ret(self.parser.ty(func.ret));
        }
        self.b.func_end(&func.name);
        if self.debug_info {
            self.b.emit(".cfi_endproc".into());
        }
        if self.parser.syms[func.sym].section.is_some() {
            self.b.emit(".text".into());
        }
        let ptr_dir = if matches!(self.target, Target::Arm | Target::X86) { ".long" } else { ".quad" };
        let ptr_align = if matches!(self.target, Target::Arm | Target::X86) { 4 } else { 8 };
        if let Some(prio) = func.constructor {
            let sec = match prio {
                Some(p) => format!(".init_array.{:05}", p),
                None => ".init_array".into(),
            };
            self.data_lines.push(format!(".section {},\"aw\",@init_array", sec));
            self.data_lines.push(format!(".balign {}", ptr_align));
            self.data_lines.push(format!("{} {}", ptr_dir, func.name));
            self.data_lines.push(".section .data".into());
        }
        if let Some(prio) = func.destructor {
            let sec = match prio {
                Some(p) => format!(".fini_array.{:05}", p),
                None => ".fini_array".into(),
            };
            self.data_lines.push(format!(".section {},\"aw\",@fini_array", sec));
            self.data_lines.push(format!(".balign {}", ptr_align));
            self.data_lines.push(format!("{} {}", ptr_dir, func.name));
            self.data_lines.push(".section .data".into());
        }
    }

    fn freg_candidate(&self, sym: SymId, taken: &HashSet<SymId>) -> bool {
        let s = &self.parser.syms[sym];
        s.slot.is_some()
            && !s.is_global
            && !s.is_volatile()
            && !taken.contains(&sym)
            && matches!(self.parser.ty(s.ty), Type::F64)
    }

    /// Truncate the accumulator to the N-bit range of a `_BitInt` type and
    /// propagate the sign (signed) or zero-fill (unsigned) the upper bits.
    fn truncate_bitint(&mut self, ty: &Type) {
        if is_wide_type(ty) {
            // acc = temp address (deepest temp at current sp_off).
            let mark = self.sp_off;
            self.truncate_wide(mark, ty);
            self.cx_temp_addr(mark);
            return;
        }
        let (bits, signed) = match ty {
            Type::BitInt(b, s) => (*b as u32, *s),
            _ => return,
        };
        if bits == 0 || bits >= 64 {
            return;
        }
        if signed {
            let sh = 64 - bits;
            for i in 0..2 {
                self.push();
                self.b.imm(sh as i64);
                self.pop_second();
                self.b.binop(
                    if i == 0 { BinOp::Shl } else { BinOp::Shr },
                    false,
                    &Type::I64,
                );
            }
        } else {
            let mask = (1u64 << bits) - 1;
            self.push();
            self.b.imm(mask as i64);
            self.pop_second();
            self.b.binop(BinOp::BitAnd, false, &Type::I64);
        }
    }

    /// Slots an argument occupies: a real long double is 16 bytes (two
    /// eightbytes) passed in memory.
    fn arg_lanes(&self, ty: &Type) -> usize {
        if matches!(ty, Type::Vector(..)) && self.type_size(ty) == 16 {
            return match self.target {
                Target::X86_64 | Target::Aarch64 => 1,
                _ => 2,
            };
        }
        if matches!(ty, Type::Decimal128) {
            // One 128-bit SSE/NEON register on x86_64/AArch64; a pair of
            // FP registers elsewhere (RISC-V fa0/fa1, i386 stack slots).
            return match self.target {
                Target::X86_64 | Target::Aarch64 => 1,
                _ => 2,
            };
        }
        if self.is_f80(ty) {
            2
        } else if let Type::Complex(el) = ty {
            // Each x87 long double part occupies two eightbytes on the
            // stack; SysV packs float complex into one %xmm; other
            // targets pass homogeneous pairs (two registers).
            if self.is_f80(el) { 4 }
            else if matches!(el.as_ref(), Type::F32) && self.target == Target::X86_64 { 1 } else { 2 }
        } else if is_wide_type(ty) {
            2
        } else {
            self.struct_lanes(ty)
        }
    }

    /// Passed entirely in memory (stack): x87 long double, complex of
    /// it (two 16-byte stack parts), and oversized structs.
    fn arg_is_mem(&self, ty: &Type) -> bool {
        self.is_f80(ty)
            || matches!(ty, Type::Complex(el) if self.is_f80(el))
            || (self.target == Target::X86 && crate::ast::decimal_width(ty).is_some())
            || (self.target == Target::X86 && matches!(ty, Type::Vector(..)))
            || (self.is_big_struct(ty) && self.type_size(ty) > 16)
    }

    fn is_f80(&self, ty: &Type) -> bool {
        matches!(ty, Type::F80) && self.b.f80_supported()
    }

    /// Evaluate `e` as a real 80-bit `long double` temporary (address in acc).
    fn eval_f80(&mut self, e: &Expr) {
        self.eval(e);
        let t = self.parser.expr_type(e);
        if !matches!(t, Type::F80) {
            self.cast_conv(&t, &Type::F80);
        }
    }

    /// Evaluate a condition to an integer 0/1 in the accumulator.
    fn eval_cond(&mut self, e: &Expr) {
        let ty = self.parser.expr_type(e);
        if self.is_f80(&ty) {
            let base = self.sp_off;
            self.eval_f80(e);
            self.push();
            self.b.imm(0);
            self.b.f80_from_int();
            self.push();
            self.b.f80_cmp(BinOp::Ne);
            self.sp_off = base;
        } else if matches!(ty, Type::Complex(_)) {
            // A complex value is true if either part is nonzero (the temp
            // address in acc is always nonzero, so test the parts).
            let elem = self.cx_elem(&ty);
            let base = self.sp_off;
            let mark = self.eval_cx(e);
            self.cx_load_part(mark, 0, &elem);
            self.cast_conv(&elem, &Type::Bool);
            self.push();
            self.cx_load_part(mark, self.type_size(&elem), &elem);
            self.cast_conv(&elem, &Type::Bool);
            self.pop_second();
            self.b.binop(BinOp::BitOr, false, &Type::I32);
            let leaked = self.sp_off - base;
            if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
            self.sp_off = base;
        } else if is_double_ty(&ty) || crate::ast::is_decimal_ty(&ty) {
            // -0.0 has nonzero bits but is false; decimal zero is not the
            // all-zero bit pattern either. Compare against zero properly.
            self.eval(e);
            self.cast_conv(&ty, &Type::Bool);
        } else {
            let base = self.sp_off;
            self.eval(e);
            self.truncate_bitint(&ty);
            let leaked = self.sp_off - base;
            if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
            self.sp_off = base;
        }
    }

    /// Load a value of type `ty` from the address in the accumulator.
    fn load_value(&mut self, ty: &Type) {
        if matches!(ty, Type::Vector(..)) && self.type_size(ty) == 16 {
            match self.target {
                Target::X86_64 => self.b.emit("movups (%rax), %xmm0".into()),
                Target::Aarch64 => self.b.emit("ldr q0, [x0]".into()),
                Target::Arm => self.b.emit("vld1.8 {q0}, [r0]".into()),
                Target::X86 => self.b.emit("movups xmm0, [eax]".into()),
                Target::RiscV64 => {
                    self.b.emit("fld fa0, 0(a0)".into());
                    self.b.emit("fld fa1, 8(a0)".into());
                }
                Target::LoongArch64 => {
                    self.b.emit("fld.d $fa0, $a0, 0".into());
                    self.b.emit("fld.d $fa1, $a0, 8".into());
                }
                Target::Ppc64 => {
                    self.b.emit("lfd 1, 0(3)".into());
                    self.b.emit("lfd 2, 8(3)".into());
                }
            }
            return;
        }
        if is_wide_type(ty) {
            // acc = address of the wide value; copy to a temp.
            self.cx_convert_from_acc(&Type::I64, &Type::I64);
            self.truncate_bitint(ty);
            return;
        }
        if self.is_f80(ty) {
            self.b.f80_copy_to_temp();
            self.sp_off += 16;
        } else {
            self.b.load_ind(ty);
            self.truncate_bitint(ty);
        }
    }

    /// Conversion to `to`, including `_BitInt` truncation and x87 long double.
    fn cast_conv(&mut self, from: &Type, to: &Type) {
        if let Type::Atomic(inner) = to {
            let inner = inner.as_ref().clone();
            return self.cast_conv(from, &inner);
        }
        if let Type::Atomic(inner) = from {
            let inner = inner.as_ref().clone();
            return self.cast_conv(&inner, to);
        }
        if crate::ast::decimal_width(from).is_some() || crate::ast::decimal_width(to).is_some() {
            if from == to {
                return;
            }
            // Arguments/returns via F64 for F80 (exact widening; the
            // reverse is a correctly-rounded narrowing to double first).
            if matches!(from, Type::F80) {
                self.cast_conv(from, &Type::F64);
                return self.cast_conv(&Type::F64, to);
            }
            if matches!(to, Type::F80) {
                self.cast_conv(from, &Type::F64);
                return self.cast_conv(&Type::F64, to);
            }
            // _BitInt converts through the integer libcall types: the
            // BID helpers only produce plain int / __int128.
            if matches!(to, Type::BitInt(bits, _) if *bits <= 64) {
                self.cast_conv(from, &Type::I64);
                return self.cast_conv(&Type::I64, to);
            }
            if matches!(to, Type::BitInt(..)) {
                self.cast_conv(from, &Type::I128);
                return self.cast_conv(&Type::I128, to);
            }
            if matches!(from, Type::BitInt(bits, _) if *bits <= 64) {
                self.cast_conv(&Type::I64, to);
                return;
            }
            if matches!(from, Type::BitInt(..)) {
                self.cast_conv(&Type::I128, to);
                return;
            }
            let Some(name) = dec_conv_name(from, to) else {
                panic!("internal error: no decimal conversion from {:?} to {:?}", from, to)
            };
            let arg_ty = dec_abi_ty(from);
            let n = self.arg_lanes(&arg_ty);
            let mem = self.arg_is_mem(&arg_ty);
            let mut lanes: Vec<Arg> = vec![];
            for k in 0..n {
                let lt = if n == 1 { arg_ty.clone() } else { self.lane_class(&arg_ty, k) };
                lanes.push(Arg { ty: lt, mem, group: 0 });
            }
            let r = self.b.call_pre(&lanes, self.sp_off, false, false);
            self.sp_off += r;
            let pushed_bytes: usize = if matches!(from, Type::Decimal128 | Type::I128 | Type::U128) { 16 } else { self.b.slot() };
            if matches!(from, Type::Decimal128 | Type::I128 | Type::U128) {
                let sp0 = self.sp_off;
                let mark = self.cx_convert_from_acc(&Type::I64, &Type::I64);
                if self.target == Target::Aarch64 && matches!(from, Type::Decimal128) {
                    // One 16-byte slot holding the value.
                    self.cx_temp_addr(mark);
                    self.b.emit("ldr q0, [x0]".into());
                    self.b.emit("str q0, [sp, #-16]!".into());
                    self.sp_off += 16;
                } else {
                    // _Decimal128 x86_64: push hi first (movups lane).
                    let offs: [usize; 2] = if matches!(from, Type::Decimal128) && self.target == Target::X86_64 {
                        [8, 0]
                    } else {
                        [0, 8]
                    };
                    for off in offs {
                        self.cx_load_part(mark, off, &Type::I64);
                        self.push();
                    }
                }
                // Drop the convert temp from below the pushed argument
                // slots so the stack is exactly the outgoing area at the
                // call (call_pre's alignment pad assumes that).
                let leaks = self.sp_off - sp0 - pushed_bytes;
                if leaks > 0 {
                    self.cx_slide_down(pushed_bytes, leaks);
                }
            } else {
                self.push();
            }
            self.b.call_direct(&name, &lanes, false);
            self.sp_off -= r + pushed_bytes;
            self.b.after_call(to);
            if matches!(to, Type::Decimal128) {
                self.sp_off += if self.target == Target::Aarch64 { 32 } else { 16 };
            }
            return;
        }
        if matches!(to, Type::Vector(..)) || matches!(from, Type::Vector(..)) {
            if from == to {
                return;
            }
            // Bit reinterpretation between same-sized vector types.
            if matches!((from, to), (Type::Vector(..), Type::Vector(..)))
                && crate::ast::type_size(from) == crate::ast::type_size(to)
            {
                return;
            }
            // Big vector -> scalar: copy the lane-0 address value.
            if is_big_vec(from) && !matches!(to, Type::Vector(..)) {
                let el = match from { Type::Vector(e, _) => (**e).clone(), _ => unreachable!() };
                // acc is the address of the vector value.
                self.b.load_ind(&el);
                return self.cast_conv(&el, to);
            }
            let vec_elem = |t: &Type| -> Type {
                match t {
                    Type::Vector(e, _) => (**e).clone(),
                    t => t.clone(),
                }
            };
            if matches!(to, Type::Vector(..)) {
                // Scalar -> vector broadcast.
                let el = vec_elem(to);
                match self.target {
                    Target::X86_64 => {
                        match &el {
                            Type::F32 => {
                                self.b.emit("movq %rax, %xmm0".into());
                                self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                                self.b.emit("unpcklps %xmm0, %xmm0".into());
                                self.b.emit("movlhps %xmm0, %xmm0".into());
                            }
                            Type::F64 => {
                                self.b.emit("movq %rax, %xmm0".into());
                                self.b.emit("unpcklpd %xmm0, %xmm0".into());
                            }
                            Type::I32 | Type::U32 => {
                                self.b.emit("movd %eax, %xmm0".into());
                                self.b.emit("pshufd $0, %xmm0, %xmm0".into());
                            }
                            Type::I64 | Type::U64 => {
                                self.b.emit("movq %rax, %xmm0".into());
                                self.b.emit("punpcklqdq %xmm0, %xmm0".into());
                            }
                            Type::I16 | Type::U16 => {
                                self.b.emit("movd %eax, %xmm0".into());
                                self.b.emit("pshuflw $0, %xmm0, %xmm0".into());
                                self.b.emit("pshufhw $0, %xmm0, %xmm0".into());
                            }
                            Type::I8 | Type::U8 | Type::Bool => {
                                self.b.emit("movd %eax, %xmm0".into());
                                self.b.emit("pxor %xmm1, %xmm1".into());
                                self.b.emit("pshufb %xmm1, %xmm0".into());
                            }
                            _ => panic!("vector broadcast from {:?} is not supported", from),
                        }
                    }
                    Target::Aarch64 => {
                        match &el {
                            Type::F32 => {
                                self.b.emit("fmov d0, x0".into());
                                self.b.emit("fcvt s0, d0".into());
                                self.b.emit("dup v0.4s, s0".into());
                            }
                            Type::F64 => self.b.emit("dup v0.2d, x0".into()),
                            Type::I32 | Type::U32 => self.b.emit("dup v0.4s, w0".into()),
                            Type::I64 | Type::U64 => self.b.emit("dup v0.2d, x0".into()),
                            Type::I16 | Type::U16 => self.b.emit("dup v0.8h, w0".into()),
                            Type::I8 | Type::U8 | Type::Bool => self.b.emit("dup v0.16b, w0".into()),
                            _ => panic!("vector broadcast from {:?} is not supported", from),
                        }
                    }
                    _ => panic!("vector broadcast is not supported on this target"),
                }
                return;
            }
            // Vector -> scalar: extract lane 0.
            let el = vec_elem(from);
            match self.target {
                Target::X86_64 => {
                    match &el {
                        Type::F32 => {
                            self.b.emit("movd %xmm0, %eax".into());
                            self.b.emit("movq %rax, %xmm0".into());
                            self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                            self.b.emit("movq %xmm0, %rax".into());
                            return self.cast_conv(&Type::F64, to);
                        }
                        Type::F64 => {
                            self.b.emit("movq %xmm0, %rax".into());
                            return self.cast_conv(&Type::F64, to);
                        }
                        Type::I64 | Type::U64 => {
                            self.b.emit("movq %xmm0, %rax".into());
                            return self.cast_conv(&Type::I64, to);
                        }
                        _ => {
                            self.b.emit("movd %xmm0, %eax".into());
                            return self.cast_conv(&Type::I32, to);
                        }
                    }
                }
                Target::Aarch64 => {
                    match &el {
                        Type::F32 => {
                            self.b.emit("fcvt d0, s0".into());
                            self.b.emit("fmov x0, d0".into());
                            return self.cast_conv(&Type::F64, to);
                        }
                        Type::F64 => {
                            self.b.emit("fmov x0, d0".into());
                            return self.cast_conv(&Type::F64, to);
                        }
                        Type::I64 | Type::U64 => {
                            self.b.emit("fmov x0, v0.d[0]".into());
                            return self.cast_conv(&Type::I64, to);
                        }
                        _ => {
                            self.b.emit("fmov w0, s0".into());
                            return self.cast_conv(&Type::I32, to);
                        }
                    }
                }
                _ => panic!("vector extraction is not supported on this target"),
            }
        }
        if !self.b.f80_supported() {
            // Without a real x87 F80, long double values travel as double
            // bit patterns in the accumulator pair. Normalize F80 casts to
            // the equivalent F64 cast instead of letting the generic path
            // treat the bit pattern as an integer.
            match (from, to) {
                (Type::F80, Type::F64) | (Type::F64, Type::F80) | (Type::F80, Type::F80) => return,
                (Type::F80, Type::F32) => {
                    self.b.f32_round();
                    return;
                }
                (Type::F80, Type::Bool) | (Type::F64, Type::Bool) | (Type::F32, Type::Bool) => {
                    self.push();
                    self.b.imm(0.0f64.to_bits() as i64);
                    self.pop_second();
                    self.b.compare(BinOp::Ne, false, &Type::F64);
                    return;
                }
                _ if matches!(from, Type::F80) => {
                    return self.cast_conv(&Type::F64, to);
                }
                _ if matches!(to, Type::F80) => {
                    return self.cast_conv(from, &Type::F64);
                }
                _ => {}
            }
        }
        if is_wide_type(to) {
            if is_wide_type(from) {
                self.cx_convert_from_acc(&Type::I64, &Type::I64);
                if matches!(to, Type::BitInt(..)) {
                    let m = self.sp_off;
                    self.truncate_wide(m, to);
                    self.cx_temp_addr(m);
                }
            } else if is_double_ty(from) {
                if self.is_f80(from) {
                    self.b.f80_to_double();
                    self.sp_off -= 16;
                }
                self.align_stack_for_call();
                self.b.i128_from_double(is_signed_ty(to));
                self.sp_off += 2 * self.b.slot();
                if matches!(to, Type::BitInt(..)) {
                    let m = self.sp_off;
                    self.truncate_wide(m, to);
                    self.cx_temp_addr(m);
                }
            } else {
                self.push();
                let mark = self.cx_new_temp(&Type::I64);
                self.cx_temp_addr(mark);
                self.b.add_const(self.cx_temp_size(&Type::I64));
                self.b.load_ind(&Type::I64);
                self.cast_conv(from, &Type::I64);
                self.cx_store_part(mark, 0, &Type::I64);
                if is_signed_ty(from) && !matches!(from, Type::U64 | Type::U128) {
                    self.cx_load_part(mark, 0, &Type::I64);
                    self.push();
                    self.b.imm(63);
                    self.pop_second();
                    self.b.binop(BinOp::Shr, false, if is_signed_ty(from) { &Type::I64 } else { &Type::U64 });
                    self.cx_store_part(mark, 8, &Type::I64);
                }
                if matches!(to, Type::BitInt(..)) {
                    self.truncate_wide(mark, to);
                }
                self.cx_temp_addr(mark);
            }
            return;
        }
        if is_wide_type(from) {
            if is_double_ty(to) {
                self.align_stack_for_call();
                self.b.i128_to_double(is_signed_ty(from));
                if matches!(to, Type::F32) {
                    self.b.f32_round();
                }
                return;
            }
            self.cx_load_part(self.sp_off, 0, &Type::I64);
            return self.cast_conv(&Type::I64, to);
        }
        if self.b.f80_supported() {
            if matches!(to, Type::F80) {
                if matches!(from, Type::F80) {
                    return;
                }
                if is_double_ty(from) {
                    self.b.f80_from_double();
                } else {
                    self.b.f80_from_int();
                }
                self.sp_off += 16;
                return;
            }
            if matches!(from, Type::F80) {
                if matches!(to, Type::Bool) {
                    self.b.f80_to_double();
                    self.sp_off -= 16;
                    self.push();
                    self.b.imm(0.0f64.to_bits() as i64);
                    self.pop_second();
                    self.b.compare(BinOp::Ne, false, &Type::F64);
                    return;
                }
                if is_int_ty(to) || matches!(to, Type::Ptr(_)) {
                    self.b.f80_to_int(is_signed_ty(to));
                    if !matches!(to, Type::I64) {
                        self.b.cast(&Type::I64, to);
                    }
                } else {
                    self.b.f80_to_double();
                    if matches!(to, Type::F32) {
                        self.b.f32_round();
                    }
                }
                self.sp_off -= 16;
                return;
            }
        }
        if matches!(to, Type::BitInt(..)) {
            let st = bitint_storage(to);
            if is_double_ty(from) {
                self.b.cast(from, &st);
            }
            self.truncate_bitint(to);
        } else {
            self.b.cast(from, to);
        }
    }

    /// `++`/`--` on a `_BitInt` object: load, truncate, add/subtract, store,
    /// and (for postfix) return the old value.
    fn gen_bitint_incdec(&mut self, inc: bool, pre: bool, e: &Expr, ty: &Type) {
        let st = bitint_storage(ty);
        self.eval_lvalue(e);
        self.push(); // [addr]
        self.b.load_ind(&st);
        self.truncate_bitint(ty);
        self.push(); // [old, addr]
        self.b.peek();
        self.push();
        self.b.imm(1);
        self.pop_second();
        self.b.binop(if inc { BinOp::Add } else { BinOp::Sub }, false, &Type::I64);
        self.truncate_bitint(ty);
        self.push(); // [new, old, addr]
        self.pop_second();
        self.b.drop_slots(1); // [addr]
        self.b.peek();
        self.b.assign_op(AssignOp::Set, &st);
        self.b.drop_slots(1);
        if !pre {
            self.push();
            self.b.imm(1);
            self.pop_second();
            self.b.binop(if inc { BinOp::Sub } else { BinOp::Add }, false, &Type::I64);
            self.truncate_bitint(ty);
        }
    }

    fn gen_f80_incdec(&mut self, inc: bool, pre: bool, e: &Expr, _ty: &Type) {
        let base = self.sp_off;
        self.eval_f80(e);
        if pre {
            self.b.f80_inc(inc);
            self.push();
            self.eval_lvalue(e);
            self.b.f80_store_ind();
        } else {
            self.b.f80_copy_to_temp();
            self.b.f80_inc(inc);
            self.push();
            self.eval_lvalue(e);
            self.b.f80_store_ind();
            self.b.drop_slots(2);
            self.b.peek();
        }
        self.sp_off = base + 16;
    }

    /// SysV eightbyte class of a struct: all-float chunks travel in an XMM
    /// register, everything else in an integer register.
    fn lane_class(&self, ty: &Type, k: usize) -> Type {
        if let Type::Complex(el) = ty { return el.as_ref().clone(); }
        match ty {
            Type::Decimal32 => Type::F32,
            Type::Decimal64 | Type::Decimal128 => Type::F64,
            Type::Vector(el, _) => el.as_ref().clone(),
            _ => self.chunk_float_ty(ty, k).unwrap_or(Type::I64),
        }
    }

    fn single_lane_ty(ty: &Type) -> Type {
        match ty {
            Type::Decimal32 => Type::F32,
            Type::Decimal64 => Type::F64,
            t => t.clone(),
        }
    }

    /// Float class of an eightbyte chunk: `Some(F32)` if every float
    /// member overlapping it is `float`, `Some(F64)` if any is
    /// `double`/`long double`, `None` if the chunk is not all-float.
    /// F32 chunks travel as real floats in the low half of an FP
    /// register (SysV/AAPCS), matching external callers.
    fn chunk_float_ty(&self, ty: &Type, k: usize) -> Option<Type> {
        let fields = self.parser.resolve_struct(ty)?;
        let (name, is_union, align, packed) = match ty {
            Type::Struct { name, is_union, align, packed, .. } => (name.clone(), *is_union, *align, *packed),
            _ => (None, false, None, false),
        };
        let resolved = Type::Struct { name, fields: Some(fields), is_union, align, packed };
        crate::ast::chunk_float_ty_for(self.target, &resolved, k)
    }

    fn reg_candidate(&self, sym: SymId, taken: &HashSet<SymId>) -> bool {
        let s = &self.parser.syms[sym];
        // Narrow integer types (I8/I16/U8/U16) stay in their slots:
        // a CREG holds a full 64-bit value and `x++`/`x--` on it is a
        // 64-bit add, which does not wrap at the type's width
        // (`short s = 32767; s++` gave 32768), and register loads do
        // not sign/zero-extend. Slots are width-correct: stores
        // canonicalize and loads use movs/movz from memory.
        s.slot.is_some()
            && !s.is_global
            && !s.is_volatile()
            && !taken.contains(&sym)
            && matches!(
                self.parser.ty(s.ty),
                Type::I32 | Type::I64 | Type::U32 | Type::U64 | Type::Ptr(_)
            )
    }

    fn gen_wstr(&mut self, s: &str, kind: u8) -> String {
        let label = format!(".Lwstr{}", self.wide_consts.len() + 1);
        let mut units = crate::ast::wstr_units(s, kind);
        units.push(0);
        let (dir, align) = if kind == 2 { (".word", 2) } else { (".long", 4) };
        let parts: Vec<String> = units.iter().map(|u| u.to_string()).collect();
        self.wide_consts.push(format!(".balign {}\n{}:\n{} {}", align, label, dir, parts.join(", ")));
        label
    }

    fn f80_const_label(&mut self, bytes: [u8; 16]) -> String {
        if let Some((l, _)) = self.f80_consts.iter().find(|(_, b)| *b == bytes) {
            return l.clone();
        }
        let label = format!(".LCf80{}", self.f80_consts.len() + 1);
        self.f80_consts.push((label.clone(), bytes));
        label
    }

    // ---------- x86-64 direct FP evaluation (fast path) ----------
    fn fp_const_label(&mut self, bits: u64) -> String {
        if let Some(l) = self.fp_const_map.get(&bits) {
            return l.clone();
        }
        let label = format!(".Lk{}", self.fp_consts.len() + 1);
        self.fp_consts.push((label.clone(), bits));
        self.fp_const_map.insert(bits, label.clone());
        label
    }

    fn fp_ident_can_load(&self, sym: SymId) -> bool {
        let s = &self.parser.syms[sym];
        let ty = self.parser.ty(s.ty);
        if matches!(ty, Type::F64) {
            if self.freg_of.get(sym).copied().flatten().is_some() {
                return true;
            }
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic;
        }
        if matches!(ty, Type::F32) {
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic;
        }
        if is_int_ty(ty) {
            if s.const_value.is_some() {
                return true;
            }
            if s.slot.is_some() && s.align.is_none() {
                return true;
            }
            if self.reg_of.get(sym).copied().flatten().is_some() {
                return true;
            }
            return s.is_global && !s.tls && !self.pic && self.type_size(ty) <= 4;
        }
        false
    }

    fn fp_can_load(&self, e: &Expr) -> bool {
        match e {
            Expr::Float(_) | Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) => true,
            Expr::Sizeof { .. } => self.parser.const_eval(e).is_some(),
            Expr::BuiltinConstP(_) => true,
            Expr::Ident(sym) => self.fp_ident_can_load(*sym),
            Expr::Cast(to, inner) => {
                matches!(self.parser.ty(*to), Type::F64 | Type::F32) && self.fp_can_load(inner)
            }
            Expr::Qual(_, inner) => self.fp_can_load(inner),
            _ => false,
        }
    }

    fn fp_load_ident_xmm(&mut self, sym: SymId, dest: &str) {
        let (ty, slot, name, is_global) = {
            let s = &self.parser.syms[sym];
            (self.parser.ty(s.ty).clone(), s.slot, s.link_name().to_string(), s.is_global)
        };
        if matches!(ty, Type::F64 | Type::F32) {
            if matches!(ty, Type::F64) {
                if let Some(n) = self.freg_of.get(sym).copied().flatten() {
                    self.b.emit(format!("movapd %xmm{}, {}", 8 + n, dest));
                    return;
                }
            }
            let ins = if matches!(ty, Type::F32) { "cvtss2sd" } else { "movsd" };
            match slot {
                Some(slot) => self.b.emit(format!("{} -{}(%rbp), {}", ins, slot, dest)),
                None => self.b.emit(format!("{} {}(%rip), {}", ins, name, dest)),
            }
            return;
        }
        // integer -> double conversion
        if let Some(v) = self.parser.syms[sym].const_value {
            let label = self.fp_const_label((v as f64).to_bits());
            self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            return;
        }
        if let Some(n) = self.reg_of.get(sym).copied().flatten() {
            if n < 4 {
                // CREGS in the x86-64 backend are %r12..%r15 here.
                self.b.emit(format!("cvtsi2sd %r{}, {}", 12 + n, dest));
                return;
            }
            self.load_var(sym);
            self.b.emit(format!("cvtsi2sd %rax, {}", dest));
            return;
        }
        if let Some(slot) = slot.filter(|_| self.type_size(&ty) <= 4) {
            self.b.emit(format!("cvtsi2sd -{}(%rbp), {}", slot, dest));
            return;
        }
        if is_global && !self.pic && self.type_size(&ty) <= 4 {
            self.b.emit(format!("cvtsi2sd {}(%rip), {}", name, dest));
            return;
        }
        self.load_var(sym);
        self.b.emit(format!("cvtsi2sd %rax, {}", dest));
    }

    fn fp_load_xmm(&mut self, e: &Expr, dest: &str) -> bool {
        if !self.fp_can_load(e) {
            return false;
        }
        match e {
            Expr::Float(f) => {
                if let Some(reg) = self.fp_const_regs.get(&f.to_bits()) {
                    self.b.emit(format!("movapd %xmm{}, {}", reg, dest));
                } else {
                    let label = self.fp_const_label(f.to_bits());
                    self.b.emit(format!("movsd {}(%rip), {}", label, dest));
                }
            }
            Expr::Int(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::UInt(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Char(v) => {
                let label = self.fp_const_label((*v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Sizeof { .. } => {
                let v = self.parser.const_eval(e).unwrap_or(0);
                let label = self.fp_const_label((v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::BuiltinConstP(inner) => {
                let v = if self.parser.const_eval_ice(inner).is_some() || self.parser.const_eval_f64(inner).is_some() { 1 } else { 0 };
                let label = self.fp_const_label((v as f64).to_bits());
                self.b.emit(format!("movsd {}(%rip), {}", label, dest));
            }
            Expr::Ident(sym) => self.fp_load_ident_xmm(*sym, dest),
            Expr::Cast(to, inner) => {
                let inner_ty = self.parser.expr_type(inner);
                if !self.fp_load_xmm(inner, dest) {
                    return false;
                }
                if matches!(self.parser.ty(*to), Type::F32) && !matches!(inner_ty, Type::F32) {
                    // round to single precision, keep widened double repr
                    self.b.emit(format!("cvtsd2ss {0}, {0}", dest));
                    self.b.emit(format!("cvtss2sd {0}, {0}", dest));
                }
            }
            Expr::Qual(_, inner) => return self.fp_load_xmm(inner, dest),
            _ => return false,
        }
        true
    }

    fn fp_third_reg(a: &str, b: &str) -> &'static str {
        for r in ["%xmm0", "%xmm1", "%xmm2"] {
            if r != a && r != b {
                return r;
            }
        }
        "%xmm2"
    }

    fn fp_can_eval(&self, e: &Expr, dest: &str, scratch: &str, depth: u32) -> bool {
        if self.fp_can_load(e) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        if let Expr::BinOp(op, l, r) = e {
            if fp_arith_ins(*op).is_some()
                && matches!(self.parser.expr_type(e), Type::F64)
            {
                let third = Self::fp_third_reg(dest, scratch);
                return self.fp_can_eval(r, scratch, third, depth - 1) && self.fp_can_load(l);
            }
        }
        false
    }

    fn fp_eval_to(&mut self, e: &Expr, dest: &str, scratch: &str, depth: u32) -> bool {
        if self.fp_load_xmm(e, dest) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        if let Expr::BinOp(op, l, r) = e {
            if let Some(ins) = fp_arith_ins(*op) {
                if !matches!(self.parser.expr_type(e), Type::F64) {
                    return false;
                }
                let third = Self::fp_third_reg(dest, scratch);
                if !self.fp_can_eval(r, scratch, third, depth - 1) {
                    return false;
                }
                if !self.fp_can_load(l) {
                    return false;
                }
                self.fp_eval_to(r, scratch, third, depth - 1);
                self.fp_load_xmm(l, dest);
                self.b.emit(format!("{} {}, {}", ins, scratch, dest));
                return true;
            }
        }
        false
    }

    fn fp_can_store(&self, sym: SymId) -> bool {
        let s = &self.parser.syms[sym];
        if matches!(self.parser.ty(s.ty), Type::F64) && self.freg_of.get(sym).copied().flatten().is_some() {
            return true;
        }
        if s.slot.is_some() && s.align.is_none() {
            return true;
        }
        s.is_global && !s.tls && !self.pic
    }

    fn fp_store_xmm0(&mut self, sym: SymId) {
        let (slot, name) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string())
        };
        if let Some(n) = self.freg_of.get(sym).copied().flatten() {
            self.b.emit(format!("movapd %xmm0, %xmm{}", 8 + n));
        } else if let Some(slot) = slot {
            self.b.emit(format!("movsd %xmm0, -{}(%rbp)", slot));
        } else {
            self.b.emit(format!("movsd %xmm0, {}(%rip)", name));
        }
    }

    fn load_var(&mut self, sym: SymId) {
        if let Some(v) = self.parser.syms[sym].const_value {
            self.b.imm(v);
            return;
        }
        // A function designator decays to its address.
        if self.parser.syms[sym].is_func {
            let name = self.parser.syms[sym].link_name().to_string();
            self.b.func_addr(&name);
            return;
        }
        let vty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(vty, Type::Vector(..)) && self.type_size(&vty) == 16 {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            match self.target {
                Target::X86_64 => self.b.emit("movups (%rax), %xmm0".into()),
                Target::Aarch64 => self.b.emit("ldr q0, [x0]".into()),
                Target::Arm => self.b.emit("vld1.8 {q0}, [r0]".into()),
                Target::X86 => self.b.emit("movups xmm0, [eax]".into()),
                Target::RiscV64 => {
                    self.b.emit("fld fa0, 0(a0)".into());
                    self.b.emit("fld fa1, 8(a0)".into());
                }
                Target::LoongArch64 => {
                    self.b.emit("fld.d $fa0, $a0, 0".into());
                    self.b.emit("fld.d $fa1, $a0, 8".into());
                }
                Target::Ppc64 => {
                    self.b.emit("lfd 1, 0(3)".into());
                    self.b.emit("lfd 2, 8(3)".into());
                }
            }
            return;
        }
        if matches!(vty, Type::Decimal32 | Type::Decimal64) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.load_ind(if matches!(vty, Type::Decimal32) { &Type::U32 } else { &Type::U64 });
            return;
        }
        if self.is_f80(&vty) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.f80_copy_to_temp();
            self.sp_off += 16;
            return;
        }
        if is_wide_type(&vty) {
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.cx_convert_from_acc(&Type::I64, &Type::I64);
            self.truncate_bitint(&vty);
            return;
        }
        if matches!(vty, Type::F32) {
            // `float` occupies four bytes in memory and is widened on load.
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None if self.parser.syms[sym].tls => self.b.tls_addr(&name),
                None => self.emit_global_addr(sym, &name),
            }
            self.b.load_ind(&vty);
            return;
        }
        if let Some(r) = self.freg_of.get(sym).copied().flatten() {
            self.b.freg_load(r);
            return;
        }
        if let Some(r) = self.reg_of.get(sym).copied().flatten() {
            self.b.reg_load(r);
            return;
        }
        let (slot, name, align) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string(), s.align)
        };
        if let Some(slot) = slot {
            if let Some(a) = align {
                let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
                self.b.local_addr_aligned(slot, a);
                self.b.load_ind(&lty);
                // Narrow integer objects: extend after load.
                if matches!(lty, Type::Bool) { self.b.bool_normalize(); }
                else if is_int_ty(&lty) { self.cast_conv(&lty, &lty); }
                return;
            } else {
                // Width-aware load for narrow objects: the slot may have been
                // written through a pointer (e.g. an `int *` out-parameter),
                // which stores only the object's own bytes, leaving garbage
                // in the slot's upper bytes.
                let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
                let base = match &lty { Type::Atomic(inner) => (**inner).clone(), _ => lty.clone() };
                if matches!(base, Type::I8 | Type::I16 | Type::I32 | Type::U8 | Type::U16 | Type::U32 | Type::Bool) {
                    self.b.local_addr(slot);
                    self.b.load_ind(&base);
                } else {
                    self.b.local_load(slot);
                }
            }
        } else if self.parser.syms[sym].is_register {
            if let Some(reg_name) = self.parser.syms[sym].asm_name.as_deref() {
                let root = asm_canonical_reg(self.target, reg_name);
                self.b.emit(asm_move_reg_to_acc(self.target, &root));
            }
            return;
        } else if self.parser.syms[sym].tls {
            let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
            self.b.tls_addr(&name);
            self.b.load_ind(&lty);
        } else {
            let lty = self.parser.ty(self.parser.syms[sym].ty).clone();
            let base = match &lty { Type::Atomic(inner) => (**inner).clone(), _ => lty.clone() };
            if matches!(base, Type::I8 | Type::I16 | Type::I32 | Type::U8 | Type::U16 | Type::U32 | Type::Bool)
                || matches!(self.parser.syms[sym].visibility.as_deref(), Some("hidden" | "internal"))
            {
                self.emit_global_addr(sym, &name);
                self.b.load_ind(&base);
            } else {
                self.b.global_load(&name);
            }
        }
        // Narrow integer objects are stored 8-byte-wide in their slot; bring
        // the loaded value back to the declared C type (sign/zero extension).
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(ty, Type::Bool) {
            self.b.bool_normalize();
        } else if is_int_ty(&ty) {
            // Slots hold sign-extended values for narrow signed locals
            // (store_var extends on store), so the load-time extension
            // is redundant at -O2 for slot-resident variables.
            let skip_extend = self.opt_level >= 2
                && self.target == Target::X86_64
                && slot.is_some()
                && matches!(ty, Type::I8 | Type::I16 | Type::I32);
            if !skip_extend {
                self.cast_conv(&ty, &ty);
            }
        }
    }

    fn store_var(&mut self, sym: SymId, from: &Type) {
        let ty = self.parser.ty(self.parser.syms[sym].ty).clone();
        if matches!(ty, Type::Vector(..)) && self.type_size(&ty) == 16 {
            if *from != ty {
                self.cast_conv(from, &ty);
            }
            // Value is in the vector register(s); compute the address
            // (acc) without disturbing them, then store.
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            match self.target {
                Target::X86_64 => {
                    self.b.emit("movq %rax, %r11".into());
                    self.b.emit("movups %xmm0, (%r11)".into());
                }
                Target::Aarch64 => self.b.emit("str q0, [x0]".into()),
                Target::Arm => self.b.emit("vst1.8 {q0}, [r0]".into()),
                Target::X86 => self.b.emit("movups [eax], xmm0".into()),
                Target::RiscV64 => {
                    self.b.emit("fsd fa0, 0(a0)".into());
                    self.b.emit("fsd fa1, 8(a0)".into());
                }
                Target::LoongArch64 => {
                    self.b.emit("fst.d $fa0, $a0, 0".into());
                    self.b.emit("fst.d $fa1, $a0, 8".into());
                }
                Target::Ppc64 => {
                    self.b.emit("stfd 1, 0(3)".into());
                    self.b.emit("stfd 2, 8(3)".into());
                }
            }
            return;
        }
        if is_big_vec(&ty) {
            // acc = address of source value.
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if matches!(ty, Type::Decimal32 | Type::Decimal64) {
            if *from != ty {
                self.cast_conv(from, &ty);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.pop_second();
            self.b.store_ind(if matches!(ty, Type::Decimal32) { &Type::U32 } else { &Type::U64 });
            return;
        }
        if matches!(ty, Type::Complex(_)) && matches!(from, Type::Complex(_)) {
            // acc = address of a complex temp holding the value.
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if is_wide_type(&ty) {
            if !is_wide_type(from) {
                self.cast_conv(from, &ty);
            }
            if matches!(ty, Type::BitInt(..)) {
                let m = self.sp_off;
                self.truncate_wide(m, &ty);
                self.cx_temp_addr(m);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        if self.is_f80(&ty) {
            if !matches!(from, Type::F80) {
                self.cast_conv(from, &Type::F80);
            }
            self.push();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.b.f80_store_ind();
            self.sp_off -= self.b.slot();
            return;
        }
        if matches!(ty, Type::F32) {
            self.b.f32_round();
            let (slot, name, align) = {
                let s = &self.parser.syms[sym];
                (s.slot, s.link_name().to_string(), s.align)
            };
            self.push();
            match slot {
                Some(slot) => match align {
                    Some(a) => self.b.local_addr_aligned(slot, a),
                    None => self.b.local_addr(slot),
                },
                None => {
                    if self.parser.syms[sym].tls { self.b.tls_addr(&name); } else { self.emit_global_addr(sym, &name); }
                }
            }
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
            return;
        }
        if matches!(ty, Type::Bool) {
            if self.is_f80(from) || is_double_ty(from) {
                self.cast_conv(from, &Type::Bool);
            } else {
                self.b.bool_normalize();
            }
        } else if is_int_ty(&ty) {
            // truncate to the declared width, then sign/zero-extend
            self.cast_conv(from, &ty);
            // Keep narrow signed locals sign-extended in their slots so
            // loads can skip the extension at -O2 (and register copies
            // are correct at every level).
            if self.target == Target::X86_64 && self.parser.syms[sym].slot.is_some() {
                match ty {
                    Type::I32 => self.b.emit("movslq %eax, %rax".into()),
                    Type::I16 => self.b.emit("movswq %ax, %rax".into()),
                    Type::I8 => self.b.emit("movsbq %al, %rax".into()),
                    _ => {}
                }
            }
        } else if is_double_ty(&ty) && !is_double_ty(from) {
            // cast_conv, not b.cast: wide (__int128) sources leave a temp
            // address in acc and need the i128_to_double libcall path.
            self.cast_conv(from, &Type::F64);
        }
        if let Some(r) = self.freg_of.get(sym).copied().flatten() {
            self.b.freg_store(r);
            return;
        }
        if let Some(r) = self.reg_of.get(sym).copied().flatten() {
            self.b.reg_store(r);
            return;
        }
        let (slot, name, align) = {
            let s = &self.parser.syms[sym];
            (s.slot, s.link_name().to_string(), s.align)
        };
        if let Some(slot) = slot {
            if let Some(a) = align {
                // value -> rcx; store at aligned address
                self.push();
                self.b.local_addr_aligned(slot, a);
                self.pop_second();
                self.b.assign_op(AssignOp::Set, &ty);
            } else {
                self.b.local_store(slot);
            }
        } else if self.parser.syms[sym].is_register {
            if let Some(reg_name) = self.parser.syms[sym].asm_name.as_deref() {
                let root = asm_canonical_reg(self.target, reg_name);
                self.b.emit(asm_move_reg_to_acc(self.target, &root));
            }
            return;
        } else if self.parser.syms[sym].tls {
            self.push();
            self.b.tls_addr(&name);
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
        } else if self.type_size(&ty) < 8
            || matches!(self.parser.syms[sym].visibility.as_deref(), Some("hidden" | "internal"))
        {
            self.push();
            self.emit_global_addr(sym, &name);
            self.pop_second();
            self.b.assign_op(AssignOp::Set, &ty);
        } else {
            self.b.global_store(&name);
        }
    }

    /// Evaluate an inline-asm operand into a fresh stack temp; returns
    /// the temp's mark (sp_off right after the temp was pushed).
    fn gen_asm_temp(&mut self, kind: AsmKind, e: &Expr, ty: &Type) -> usize {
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
                        panic!("inline asm: vector register constraint is not supported on this target");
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
    fn gen_asm_store_output(&mut self, op: &AsmOperand, ety: &Type) {
        if let Expr::Ident(sym) = op.expr.as_ref() {
            self.store_var(*sym, ety);
        } else {
            self.push();
            self.eval_lvalue(&op.expr);
            self.pop_second();
            self.b.store_ind(ety);
        }
    }

    /// Extended inline asm: allocate registers/memory/immediates for
    /// operands per their constraints, emit the template with operand
    /// substitution, store register outputs back to their lvalues.
    fn gen_inline_asm_ext(&mut self, template: &str, outputs: &[AsmOperand], inputs: &[AsmOperand], clobbers: &[String], labels: &[String]) {
        let sp_before = self.sp_off;
        let (gp_pool_all, xmm_pool_all, scratch_all): (Vec<&str>, Vec<&str>, Vec<&str>) = match self.target {
            Target::X86_64 => (
                vec!["rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15", "rbx"],
                vec!["xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7"],
                vec!["r10"],
            ),
            Target::Aarch64 => (
                vec!["x1", "x2", "x3", "x4", "x5", "x6", "x7", "x9", "x10", "x11", "x12", "x13", "x14", "x15"],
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
                vec!["$fa0", "$fa1", "$fa2", "$fa3", "$fa4", "$fa5", "$fa6", "$fa7"],
                vec!["$t1"],
            ),
            Target::Ppc64 => (
                vec!["4", "5", "6", "7", "8", "9", "10"],
                vec!["1", "2", "3", "4", "5", "6", "7", "8"],
                vec!["12"],
            ),
        };
        let clobber_set: HashSet<String> = clobbers.iter()
            .map(|c| asm_canonical_reg(self.target, c))
            .collect();
        let mut gp_pool: Vec<String> = gp_pool_all.iter()
            .map(|s| s.to_string())
            .filter(|r| !clobber_set.contains(&asm_canonical_reg(self.target, r)))
            .collect();
        let mut xmm_pool: Vec<String> = xmm_pool_all.iter()
            .map(|s| s.to_string())
            .filter(|r| !clobber_set.contains(&asm_canonical_reg(self.target, r)))
            .collect();
        let mut scratch_pool: Vec<String> = scratch_all.iter().map(|s| s.to_string()).collect();
        let mut used_regs: HashSet<String> = HashSet::new();
        let out_constrs: Vec<AsmConstr> = outputs.iter().map(|o| parse_asm_constr(&o.constraint)).collect();
        let in_constrs: Vec<AsmConstr> = inputs.iter().map(|o| parse_asm_constr(&o.constraint)).collect();

        // Allocate outputs first (early-clobber ones first), then inputs.
        let mut out_slots: Vec<Option<AsmOpnd>> = vec![None; outputs.len()];
        let mut order: Vec<usize> = (0..outputs.len()).filter(|&i| out_constrs[i].early).collect();
        order.extend((0..outputs.len()).filter(|&i| !out_constrs[i].early));
        for i in order {
            let o = asm_choose_opnd(
                self.target, self.parser, &outputs[i], true, &out_constrs[i],
                &mut gp_pool, &mut xmm_pool, &mut used_regs, &mut scratch_pool,
            );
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
                    None => panic!("inline asm: matching constraint \"{}\" refers to unavailable operand {}", op.constraint, mi),
                };
                let mut o = t.clone();
                o.ty = self.parser.expr_type(&op.expr);
                o.ty_size = self.type_size(&o.ty);
                o.early = c.early;
                o.inout = c.inout;
                o.matching = Some(mi);
                in_opnds.push(o);
            } else {
                let o = asm_choose_opnd(
                    self.target, self.parser, op, false, c,
                    &mut gp_pool, &mut xmm_pool, &mut used_regs, &mut scratch_pool,
                );
                in_opnds.push(o);
            }
        }

        // Evaluate all input values and memory addresses before loading any
        // operand register, so expression evaluation (calls, division, ...)
        // cannot clobber already-loaded operands.
        let mut out_temps: Vec<Option<usize>> = vec![None; outputs.len()];
        let mut in_temps: Vec<Option<usize>> = vec![None; inputs.len()];
        for (i, (op, o)) in outputs.iter().zip(out_opnds.iter()).enumerate() {
            let is_reg_var = matches!(op.expr.as_ref(), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some());
            if (o.inout || o.kind == AsmKind::Mem) && !is_reg_var {
                let k = if o.kind == AsmKind::X87 { AsmKind::Reg } else { o.kind };
                out_temps[i] = Some(self.gen_asm_temp(k, &op.expr, &o.ty));
            }
        }
        for (j, (op, o)) in inputs.iter().zip(in_opnds.iter()).enumerate() {
            let is_reg_var = matches!(op.expr.as_ref(), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some());
            if o.kind == AsmKind::Imm || is_reg_var {
                continue;
            }
            if o.kind == AsmKind::Mem && o.matching.is_some() {
                continue;
            }
            let k = if o.kind == AsmKind::X87 { AsmKind::Reg } else { o.kind };
            in_temps[j] = Some(self.gen_asm_temp(k, &op.expr, &o.ty));
        }

        // Save ABI callee-saved registers that the asm may clobber or use
        // through fixed-register constraints. Saved values stay in stack
        // slots and are restored by address before storing outputs.
        enum SaveAct { Gp(String, usize), Xmm(String, usize) }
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
                Target::Aarch64 => &["x19", "x20", "x21", "x22", "x23", "x24", "x25", "x26", "x27", "x28"],
                Target::Arm => &["r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11"],
                Target::RiscV64 => &["s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11"],
                Target::LoongArch64 => &["$s0", "$s1", "$s2", "$s3", "$s4", "$s5", "$s6", "$s7", "$s8"],
                Target::Ppc64 => &["14", "15", "16", "17", "18", "19", "20", "21", "22", "23"],
                Target::X86_64 => &[],
            };
            for &r in callee_regs {
                let canon = asm_canonical_reg(self.target, r);
                if clobber_set.contains(&canon) || used_regs.contains(&canon) {
                    let ins = asm_move_reg_to_acc(self.target, r);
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
                        AsmKind::XmmReg => loads.push(LoadAct::Xmm(o.reg.clone().unwrap(), mark, o.ty.clone())),
                        AsmKind::X87 => loads.push(LoadAct::X87(o.reg.clone().unwrap(), mark, o.ty.clone())),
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
                LoadAct::X87(ref r, _, _) if r == "st(1)" => { x87_u.push(act); continue; }
                LoadAct::X87(..) => { x87_t.push(act); continue; }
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
        for act in early_loads.into_iter().chain(x87_u).chain(x87_t).chain(late_loads) {
            match act {
                LoadAct::Gp(dest, mark) => {
                    self.cx_load_part(mark, 0, &Type::I64);
                    if let Some(ins) = asm_move_acc_to_reg(self.target, &dest) {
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
                    if let Some(ins) = asm_move_acc_to_reg(self.target, &scratch) {
                        self.b.emit(ins);
                    }
                }
            }
        }

        // Emit template with operand substitutions.
        let all: Vec<&AsmOpnd> = out_opnds.iter().chain(in_opnds.iter()).collect();
        let find_index = |name: &str| -> Option<usize> {
            outputs.iter().chain(inputs.iter()).position(|op| op.name.as_deref() == Some(name))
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
                        if let Some(lbl) = labels.iter().find(|l| l.as_str() == name || l.ends_with(&format!("_{}", name))) {
                            rendered.push_str(&self.lgt_name(lbl));
                        } else {
                            rendered.push_str(&self.lgt_name(name));
                        }
                    } else {
                        match find_index(name) {
                            Some(idx) => rendered.push_str(&asm_render_operand(self.target, all[idx], modc)),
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
                    rendered.push_str(&asm_render_operand(self.target, all[num], modc));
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
        for line in rendered.lines() {
            for part in line.split(';') {
                let part = part.trim();
                if !part.is_empty() { self.b.emit(part.to_string()); }
            }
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
            if o.kind != AsmKind::Reg { continue; }
            if matches!(outputs[i].expr.as_ref(), Expr::Ident(sym) if self.parser.syms[*sym].is_register && self.parser.syms[*sym].asm_name.is_some()) {
                continue;
            }
            let root = o.reg.as_ref().unwrap();
            if self.target == Target::X86_64 {
                self.b.emit(format!("pushq %{}", root));
                self.sp_off += 8;
                out_save[i] = Some(self.sp_off);
            } else {
                let ins = asm_move_reg_to_acc(self.target, root);
                self.b.emit(ins);
                self.push();
                out_save[i] = Some(self.sp_off);
            }
        }
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind != AsmKind::X87 { continue; }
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
            if o.kind != AsmKind::XmmReg { continue; }
            let reg = o.reg.as_ref().unwrap();
            if matches!(o.ty, Type::Vector(..)) {
                if self.target != Target::X86_64 {
                    panic!("inline asm: vector register constraint is not supported on this target");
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
                let ins = asm_move_reg_to_acc(self.target, reg);
                self.b.emit(ins);
                self.push();
                out_save[i] = Some(self.sp_off);
            }
        }
        for (i, o) in out_opnds.iter().enumerate() {
            if o.kind != AsmKind::X87 { continue; }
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
                        if let Some(ins) = asm_move_acc_to_reg(self.target, reg) {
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
            let ety = self.parser.expr_type(&op.expr);
            if o.kind == AsmKind::RegPair {
                let mark = out_save[i].expect("register pair output temp");
                if self.target == Target::X86_64 && is_wide_type(&ety) {
                    self.cx_temp_addr(mark);
                    if let Expr::Ident(sym) = op.expr.as_ref() {
                        self.store_var(*sym, &ety);
                    } else {
                        self.push();
                        self.eval_lvalue(&op.expr);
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
                    if let Expr::Ident(sym) = op.expr.as_ref() {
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
                    if let Expr::Ident(sym) = op.expr.as_ref() {
                        self.store_var(*sym, &ety);
                    } else {
                        self.push();
                        self.eval_lvalue(&op.expr);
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
    }

    fn gen_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.gen_stmt(s);
        }
    }

    /// Evaluate an expression whose value is discarded.
    fn gen_expr_stmt(&mut self, e: &Expr) {
        // `x++;` as a statement only needs the update, not the old
        // value: fold it into a single memory operation.
        if let Expr::IncDec { inc, e: inner, .. } = e {
            if let Expr::Ident(sym) = &**inner {
                let ty = self.parser.expr_type(inner);
                let step = self.pointed_size(&ty) as i64;
                let delta = if *inc { step } else { -step };
                if let Some(r) = self.reg_of.get(*sym).copied().flatten() {
                    self.b.reg_add_const(r, delta);
                    return;
                }
                if let Some(slot) = self.parser.syms[*sym].slot {
                    let scalar = !matches!(
                        ty,
                        Type::Array(..) | Type::Struct { .. } | Type::F32 | Type::F64 | Type::F80
                            | Type::Atomic(_) | Type::Complex(_) | Type::BitInt(..)
                    );
                    if scalar {
                        self.b.add_const_to(slot, delta);
                        return;
                    }
                }
            }
        }
        self.eval(e);
    }

    fn gen_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Empty => {}
            Stmt::Loc { line, col } => {
                if self.debug_info && !self.parser.file_name.is_empty() {
                    self.b.emit(format!(".loc 1 {} {}", line, col));
                }
            }
            Stmt::InlineAsm(s) => {
                for line in s.lines() {
                    if !line.is_empty() { self.b.emit(line.to_string()); }
                }
            }
            Stmt::InlineAsmExt { template, outputs, inputs, clobbers, labels } => {
                self.gen_inline_asm_ext(template, outputs, inputs, clobbers, labels);
            }
            Stmt::Block(stmts) | Stmt::Seq(stmts) => self.gen_stmts(stmts),
            Stmt::VlaScope { sp_save, stmts } => {
                self.b.stack_addr();
                self.store_var(*sp_save, &Type::I64);
                self.vla_stack.push(*sp_save);
                self.gen_stmts(stmts);
                self.vla_stack.pop();
                self.load_var(*sp_save);
                self.b.stack_restore();
            }
            Stmt::Expr(e) => self.gen_expr_stmt(e),
            Stmt::Decl(vars) => {
                for v in vars {
                    if let Some(init) = &v.init {
                        let is_agg_init = matches!(init, Expr::InitList(_))
                            || (matches!(init, Expr::Str(_) | Expr::WStr(..)) && matches!(self.parser.sym_ty(v.sym), Type::Array(..)));
                        if is_agg_init {
                            self.emit_local_init(v.sym, init);
                        } else {
                            let ity = self.parser.expr_type(init);
                            let target_agg = matches!(self.parser.sym_ty(v.sym), Type::Struct { .. });
                            if target_agg {
                                if let Some(slot) = self.parser.syms[v.sym].slot {
                                    self.eval_lvalue(init);
                                    self.push();
                                    self.b.local_addr(slot);
                                    self.pop_second();
                                    self.b.copy_ind(&ity);
                                }
                            } else if matches!(self.parser.sym_ty(v.sym), Type::Complex(_)) || is_wide_type(self.parser.sym_ty(v.sym)) {
                                let tty = self.parser.sym_ty(v.sym).clone();
                                let sp_before_init = self.sp_off;
                                if is_wide_type(&tty) {
                                    self.eval_wide_typed_m(init, &tty);
                                } else {
                                    self.eval_cx_typed(init, &tty);
                                }
                                self.push();
                                if let Some(slot) = self.parser.syms[v.sym].slot {
                                    self.b.local_addr(slot);
                                    self.pop_second();
                                    self.b.copy_ind(&tty);
                                } else {
                                    self.drop_slots(1);
                                }
                                let leaked = self.sp_off - sp_before_init;
                                if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
                            } else {
                                self.eval(init);
                                self.store_var(v.sym, &ity);
                            }
                        }
                    }
                }
            }
            Stmt::If { cond, then, els } => {
                // Constant conditions (e.g. `if (HAVE_THREADS && ...)`) are
                // folded so the dead branch emits no symbol references.
                if let Some(v) = self.parser.const_truthy(cond).map(|t| t as i64) {
                    // Never drop a branch containing labelled statements:
                    // `if (0) { fail: ... }` is a common "goto target" idiom.
                    if stmt_has_label(then) || els.as_ref().map_or(false, |e| stmt_has_label(e)) {
                        // fall through to normal codegen
                    } else {
                    if v != 0 {
                        self.gen_stmt(then);
                    } else if let Some(e) = els {
                        self.gen_stmt(e);
                    }
                    return;
                    }
                }
                let else_label = self.new_label("else");
                let end_label = self.new_label("endif");
                self.eval_cond(cond);
                self.b.jump_if_zero(&else_label);
                self.gen_stmt(then);
                if els.is_some() {
                    self.b.jmp(&end_label);
                }
                self.b.label(&else_label);
                if let Some(e) = els {
                    self.gen_stmt(e);
                }
                self.b.label(&end_label);
            }
            Stmt::While { cond, body } => {
                // Rotated loop: condition tested at the bottom, one
                // conditional branch per iteration.
                let start = self.new_label("whilebody");
                let cond_label = self.new_label("whilecond");
                let end = self.new_label("whileend");
                self.b.jmp(&cond_label);
                self.b.label(&start);
                self.break_stack.push((end.clone(), self.vla_stack.len()));
                self.cont_stack.push((cond_label.clone(), self.sw_depth, self.vla_stack.len()));
                self.gen_stmt(body);
                self.break_stack.pop();
                self.cont_stack.pop();
                self.b.label(&cond_label);
                self.eval_cond(cond);
                self.b.jump_if_nonzero(&start);
                self.b.label(&end);
            }
            Stmt::DoWhile { body, cond } => {
                let start = self.new_label("dobody");
                let cond_label = self.new_label("docond");
                let end = self.new_label("dowhend");
                self.b.label(&start);
                self.break_stack.push((end.clone(), self.vla_stack.len()));
                self.cont_stack.push((cond_label.clone(), self.sw_depth, self.vla_stack.len()));
                self.gen_stmt(body);
                self.break_stack.pop();
                self.cont_stack.pop();
                self.b.label(&cond_label);
                self.eval_cond(cond);
                self.b.jump_if_nonzero(&start);
                self.b.label(&end);
            }
            Stmt::For { init, cond, step, body } => {
                let unrolled = self.opt_level >= 2 && self.opt_level < 4 && self.try_unroll_for(init, cond, step, body);
                if !unrolled {
                if let Some(init) = init {
                    self.gen_stmt(init);
                }
                let end = self.new_label("forend");
                let step_label = self.new_label("forstep");
                if let Some(cond) = cond {
                    // Rotated loop: condition tested at the bottom.
                    let body_label = self.new_label("forbody");
                    let cond_label = self.new_label("forcond");
                    self.b.jmp(&cond_label);
                    self.b.label(&body_label);
                    self.break_stack.push((end.clone(), self.vla_stack.len()));
                    self.cont_stack.push((step_label.clone(), self.sw_depth, self.vla_stack.len()));
                    self.gen_stmt(body);
                    self.break_stack.pop();
                    self.cont_stack.pop();
                    self.b.label(&step_label);
                    if let Some(step) = step {
                        self.gen_expr_stmt(step);
                    }
                    self.b.label(&cond_label);
                    self.eval_cond(cond);
                    self.b.jump_if_nonzero(&body_label);
                    self.b.label(&end);
                } else {
                    self.b.label(&step_label);
                    self.break_stack.push((end.clone(), self.vla_stack.len()));
                    self.cont_stack.push((step_label.clone(), self.sw_depth, self.vla_stack.len()));
                    self.gen_stmt(body);
                    self.break_stack.pop();
                    self.cont_stack.pop();
                    if let Some(step) = step {
                        self.gen_expr_stmt(step);
                    }
                    self.b.jmp(&step_label);
                    self.b.label(&end);
                }
                }
            }
            Stmt::Switch { tag, cases } => {
                self.eval(tag);
                // two copies keep the stack aligned for calls inside case bodies
                self.push();
                self.push();
                self.sw_depth += 2;
                let ty = self.parser.expr_type(tag);
                let end_label = self.new_label("swend");
                self.break_stack.push((end_label.clone(), self.vla_stack.len()));
                let mut labels: Vec<String> = vec![];
                for _ in cases.iter() {
                    labels.push(self.new_label("case"));
                }
                for (case, label) in cases.iter().zip(labels.iter()) {
                    for e in &case.exprs {
                        self.b.peek();
                        self.push();
                        self.eval(e);
                        self.pop_second();
                        self.b.compare(BinOp::Eq, false, &ty);
                        self.b.jump_if_nonzero(label);
                    }
                }
                // Without a matching case, jump to `default:` if present;
                // otherwise skip all case bodies instead of falling into
                // the first one. (Non-default empty-exprs CaseDefs, e.g.
                // statements before the first label, are not dispatch targets.)
                match cases.iter().zip(labels.iter()).find(|(c, _)| c.is_default) {
                    Some((_, label)) => self.b.jmp(label),
                    None => self.b.jmp(&end_label),
                }
                for (case, label) in cases.iter().zip(labels.iter()) {
                    self.b.label(label);
                    self.gen_stmt(&case.body);
                    // No implicit break: C falls through to the next case.
                }
                self.b.label(&end_label);
                self.drop_slots(2);
                self.sw_depth -= 2;
                self.break_stack.pop();
            }
            Stmt::Return(e) => {
                if self.sw_depth > 0 {
                    let d = self.sw_depth;
                    self.b.drop_slots(d);
                }
                // Struct returns larger than 8 bytes copy into the sret buffer.
                if self.struct_return_mem(&self.cur_ret.clone()) {
                    let slot = self.cur_sret.unwrap_or(0);
                    match e {
                        Some(e) => self.eval_lvalue(e),
                        None => self.b.imm(0),
                    }
                    self.push();
                    self.b.local_load(slot);
                    self.pop_second();
                    self.b.copy_ind(&self.cur_ret.clone());
                    self.b.ret(&Type::Ptr(std::rc::Rc::new(self.cur_ret.clone())));
                } else {
                    let ret_ty = self.cur_ret.clone();
                    if self.is_f80(&ret_ty) {
                        match e {
                            Some(e) => self.eval_f80(e),
                            None => {
                                self.b.imm(0);
                                self.b.f80_from_int();
                            }
                        }
                        self.b.f80_return();
                    } else if matches!(ret_ty, Type::Struct { .. }) {
                        // Register-returned struct: acc = its address,
                        // backend ret() loads the lanes into registers.
                        match e {
                            Some(e) => self.eval_lvalue(e),
                            None => self.b.imm(0),
                        }
                    } else {
                        if let Some(e) = e {
                            if self.try_tail_call(e, &ret_ty) {
                                return;
                            }
                            self.eval(e);
                            let from = self.parser.expr_type(e);
                            let to = self.cur_ret.clone();
                            if matches!(to, Type::BitInt(..)) || self.is_f80(&from)
                                || (from != to && (is_double_ty(&to) || is_double_ty(&from)))
                            {
                                self.cast_conv(&from, &to);
                            }
                        } else {
                            self.b.imm(0);
                        }
                    }
                    self.b.ret(&ret_ty);
                }
            }
            Stmt::Vla { sym, size, elem_size } => {
                self.eval(size);
                if *elem_size != 1 {
                    self.b.push();
                    self.b.imm(*elem_size as i64);
                    self.b.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                }
                self.b.alloca();
                let from = Type::I64;
                self.store_var(*sym, &from);
            }
            Stmt::Goto { label } => { self.b.jmp(&self.lgt_name(label)); }
            Stmt::CaseLabel(_) => {}
            Stmt::Label { name, body } => {
                self.b.label(&self.lgt_name(name));
                self.gen_stmt(body);
            }
            Stmt::Break => {
                if let Some((l, vd)) = self.break_stack.last().cloned() {
                    if let Some(&sp_save) = self.vla_stack.get(vd) {
                        self.load_var(sp_save);
                        self.b.stack_restore();
                    }
                    self.b.jmp(&l);
                }
            }
            Stmt::Continue => {
                if let Some((l, d, vd)) = self.cont_stack.last().cloned() {
                    if let Some(&sp_save) = self.vla_stack.get(vd) {
                        self.load_var(sp_save);
                        self.b.stack_restore();
                    }
                    let extra = self.sw_depth.saturating_sub(d);
                    if extra > 0 {
                        self.b.drop_slots(extra);
                    }
                    self.b.jmp(&l);
                }
            }
        }
    }

    // ---------- expressions: value lands in the accumulator ----------
    fn lgt_name(&self, raw: &str) -> String {
        for m in self.lgt_scopes.iter().rev() {
            if let Some(mapped) = m.get(raw) {
                return format!(".Lgt_{}_{}", self.cur_name, mapped);
            }
        }
        format!(".Lgt_{}_{}", self.cur_name, raw)
    }

    fn eval(&mut self, e: &Expr) {
        // Array and function designators decay to pointers outside `sizeof`
        // and `&` (both handled without this path).
        if matches!(self.parser.expr_type(e), Type::Array(..) | Type::Vla(..) | Type::Func { .. })
            && !matches!(e, Expr::Str(_) | Expr::WStr(..) | Expr::Cast(..) | Expr::Qual(..) | Expr::Cond(..))
        {
            self.eval_lvalue(e);
            return;
        }
        // Wide vectors (>16 bytes) use the aggregate convention: acc is the
        // address of the value, and statements copy them via copy_ind.
        if is_big_vec(&self.parser.expr_type(e)) && !matches!(e, Expr::Assign(..)) {
            self.eval_lvalue(e);
            return;
        }
        // Complex values live in a stack temp (acc = its address), like F80.
        if matches!(self.parser.expr_type(e), Type::Complex(_))
            && !matches!(e, Expr::Assign(..))
        {
            self.eval_cx(e);
            return;
        }
        if is_wide_type(&self.parser.expr_type(e))
            && !matches!(e, Expr::Assign(..) | Expr::DecimalLit { .. })
        {
            self.eval_wide_m(e);
            return;
        }
        match e {
            Expr::Int(v) => self.b.imm(*v),
            Expr::UInt(v) => self.b.imm(*v as i64),
            Expr::DecimalLit { bits, width } => {
                match width {
                    32 => self.b.imm(*bits as i64),
                    128 => {
                        let mark = self.cx_new_temp(&Type::I64);
                        self.b.imm(*bits as i64);
                        self.cx_store_part(mark, 0, &Type::I64);
                        self.b.imm((*bits >> 64) as i64);
                        self.cx_store_part(mark, 8, &Type::I64);
                        self.cx_temp_addr(mark);
                    }
                    _ => self.b.imm_bits(*bits as u64),
                }
            }
            Expr::Float(f) => self.b.imm_bits(f64::to_bits(*f)),
            Expr::F80Lit(bytes) => {
                if self.b.f80_supported() {
                    // acc = address of a writable copy temp (F80 convention).
                    let label = self.f80_const_label(*bytes);
                    self.b.str_addr(&label);
                    self.b.f80_copy_to_temp();
                    self.sp_off += 16;
                } else {
                    self.b.imm_bits(f64::to_bits(crate::ast::f80_to_f64(bytes)));
                }
            }
            Expr::Char(v) => self.b.imm(*v),
            Expr::Str(s) => {
                let label = self.gen_str(s);
                self.b.str_addr(&label);
            }
            Expr::WStr(s, kind) => {
                let label = self.gen_wstr(s, *kind);
                self.b.str_addr(&label);
            }
            Expr::Ident(sym) => self.load_var(*sym),
            Expr::Call { callee, args, ret_buf } => self.gen_call(callee, args, *ret_buf),
            Expr::BinOp(op, l, r) => self.eval_binop(*op, l, r),
            Expr::UnaryOp(op, e) => self.eval_unary(*op, e),
            Expr::IncDec { inc, pre, e } => {
                let ty = self.parser.expr_type(e);
                if self.is_f80(&ty) {
                    self.gen_f80_incdec(*inc, *pre, e, &ty);
                    return;
                }
                if matches!(ty, Type::BitInt(..)) {
                    self.gen_bitint_incdec(*inc, *pre, e, &ty);
                    return;
                }
                if let Type::Atomic(inner) = &ty {
                    let inner = inner.as_ref().clone();
                    let step = self.pointed_size(&inner) as i64;
                    let bop = if *inc { BinOp::Add } else { BinOp::Sub };
                    self.b.imm(step);
                    self.push();
                    self.eval_lvalue(e);
                    self.pop_second();
                    self.b.atomic_fetch_op(bop, &inner);
                    self.truncate_bitint(&inner);
                    if *pre {
                        self.push();
                        self.b.imm(step);
                        self.pop_second();
                        self.b.binop(bop, false, &inner);
                    }
                    return;
                }
                if let Expr::Ident(sym) = &**e {
                    if let Some(fr) = self.freg_of.get(*sym).copied().flatten() {
                        // FP incdec goes through memory; spill the XMM reg.
                        let slot = self.parser.syms[*sym].slot.unwrap();
                        self.b.freg_save(fr, slot);
                        self.eval_lvalue(e);
                        self.b.incdec(*inc, *pre, &ty);
                        self.b.freg_restore(fr, slot);
                        return;
                    }
                    if let Some(r) = self.reg_of.get(*sym).copied().flatten() {
                        let step = self.pointed_size(&ty) as i64;
                        let delta = if *inc { step } else { -step };
                        if *pre {
                            self.b.reg_add_const(r, delta);
                            self.b.reg_load(r);
                        } else {
                            self.b.reg_load(r);
                            self.b.reg_add_const(r, delta);
                        }
                        return;
                    }
                }
                self.eval_lvalue(e);
                let eff_ty = if matches!(ty, Type::F80) && !self.b.f80_supported() { Type::F64 } else { ty.clone() };
                self.b.incdec(*inc, *pre, &eff_ty);
            }
            Expr::Assign(op, l, r) => self.eval_assign(*op, l, r),
            Expr::Cast(ty, e) => {
                self.eval(e);
                let from = self.parser.expr_type(e);
                self.cast_conv(&from, self.parser.ty(*ty));
            }
            Expr::Qual(_, inner) => self.eval(inner),
            Expr::StmtExpr { stmts, value } => {
                let mut map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
                for s in stmts {
                    if let Stmt::Label { name, .. } = s {
                        if name.starts_with("__inl_") {
                            self.lgt_seq += 1;
                            map.insert(name.clone(), format!("{}_u{}", name, self.lgt_seq));
                        }
                    }
                }
                let pushed = !map.is_empty();
                if pushed { self.lgt_scopes.push(map); }
                for s in stmts { self.gen_stmt(s); }
                self.eval(value);
                if pushed { self.lgt_scopes.pop(); }
            }
            Expr::ComplexLit { .. } => { self.eval_cx(e); }
            Expr::ComplexPart { imag, e: inner } => {
                let ty = self.parser.expr_type(inner);
                let elem = self.cx_elem(&ty);
                if !matches!(ty, Type::Complex(_)) {
                    if *imag { self.b.imm(0); } else { self.eval(inner); }
                } else {
                    let off = if *imag { self.type_size(&elem) } else { 0 };
                    let is_lval = matches!(inner.as_ref(),
                        Expr::Ident(_) | Expr::Index(..) | Expr::Field(..)
                        | Expr::PtrField(..) | Expr::UnaryOp(UnOp::Deref, _));
                    if is_lval {
                        self.eval_lvalue(inner);
                    } else {
                        self.eval_cx(inner);
                    }
                    if off > 0 { self.b.add_const(off); }
                    self.cx_load_from_acc(&elem);
                }
            }
            Expr::AtomicOp { .. } => self.eval_atomic_op(e),
            Expr::Cond(c, a, b) => {
                // The result type is the usual arithmetic conversion of both
                // arms; convert each arm, otherwise e.g. `c ? 1.0 : -1` keeps
                // the raw integer bits in a double slot.
                let res = self.parser.expr_type(e);
                let scalar = !matches!(res, Type::Struct { .. } | Type::Array(..)
                    | Type::Func { .. } | Type::Void);
                let els = self.new_label("else");
                let end = self.new_label("condend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                self.eval(a);
                if scalar {
                    let at = self.parser.expr_type(a);
                    self.cast_conv(&at, &res);
                }
                self.b.jmp(&end);
                self.b.label(&els);
                self.eval(b);
                if scalar {
                    let bt = self.parser.expr_type(b);
                    self.cast_conv(&bt, &res);
                }
                self.b.label(&end);
            }
            Expr::BuiltinConstP(inner) => {
                let v = if self.parser.const_eval_ice(inner).is_some() || self.parser.const_eval_f64(inner).is_some() { 1 } else { 0 };
                self.b.imm(v);
            }
            Expr::Sizeof { ty, e } => {
                if let Some(ty) = ty {
                    let rt = self.parser.resolve_ty(self.parser.ty(*ty));
                    if crate::ast::type_has_vla(&rt) {
                        self.emit_type_size(&rt);
                    } else {
                        let sz = if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) };
                        self.b.imm(sz as i64);
                    }
                } else if let Some(Expr::Str(s)) = e.as_deref() {
                    self.b.imm((s.len() + 1) as i64);
                } else if let Some(e) = e {
                    let rt = self.parser.resolve_ty(&self.parser.expr_type(e));
                    if crate::ast::type_has_vla(&rt) {
                        self.emit_type_size(&rt);
                    } else {
                        let sz = if matches!(rt, Type::Void) { 1 } else { self.type_size(&rt) };
                        self.b.imm(sz as i64);
                    }
                } else {
                    self.b.imm(0);
                }
            }
            Expr::Index(base, idx) => {
                self.eval_index_base(base);
                self.push();
                self.eval(idx);
                let elem = match self.parser.expr_type(base) {
                    Type::Array(e, _) | Type::Vla(e, _) => e.as_ref().clone(),
                    Type::Vector(e, _) => e.as_ref().clone(),
                    Type::Ptr(e) => e.as_ref().clone(),
                    other => other,
                };
                if crate::ast::type_has_vla(&elem) {
                    self.push();
                    self.emit_type_size(&elem);
                    self.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                    self.pop_second();
                    self.b.add_scaled(1);
                } else {
                    self.pop_second();
                    self.b.add_scaled(self.type_size(&elem));
                }
                self.load_value(&elem);
            }
            Expr::Field(base, name) => {
                let st = self.parser.expr_type(base);
                if let Some(bit) = self.parser.field_bit(&st, name) {
                    self.bitfield_read(base, false, bit);
                    return;
                }
                self.eval_lvalue(base);
                let off = self.parser.field_offset(&st, name);
                self.b.add_const(off);
                let ty = self.parser.expr_type(e);
                self.load_value(&ty);
            }
            Expr::PtrField(base, name) => {
                let st = self.parser.expr_type(base);
                if let Some(bit) = self.parser.field_bit(&st, name) {
                    self.bitfield_read(base, true, bit);
                    return;
                }
                self.eval(base);
                let off = self.parser.field_offset(&st, name);
                self.b.add_const(off);
                let ty = self.parser.expr_type(e);
                self.load_value(&ty);
            }
            Expr::Comma(exprs) => {
                for e in exprs {
                    self.eval(e);
                }
            }
            Expr::InitList(_) => {}
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.load_var(*sym);
            }
            Expr::VaStart { ap, state } => {
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(ap);
                } else {
                    self.eval_lvalue(ap);
                }
                if let Some((area, gp, fp)) = self.va_info {
                    self.b.va_start_state(self.sym_slot(*state), gp, fp, area);
                }
            }
            Expr::VaArg(ap, ty) => {
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(ap);
                } else {
                    self.eval_lvalue(ap);
                }
                self.b.va_arg_fetch(self.parser.ty(*ty));
            }
            Expr::VaEnd(ap) => {
                self.eval(ap);
            }
            Expr::VaCopy { dst, src, state } => {
                self.eval(src);
                self.push();
                if matches!(self.target, Target::X86_64 | Target::Aarch64) {
                    self.eval(dst);
                } else {
                    self.eval_lvalue(dst);
                }
                self.pop_second();
                self.b.va_copy_state(self.sym_slot(*state));
            }
        }
    }

    /// Evaluate an operand, converting it to double when the operation is double.
    fn eval_num(&mut self, e: &Expr, want_double: bool) {
        self.eval(e);
        if want_double {
            let ty = self.parser.expr_type(e);
            if !is_double_ty(&ty) {
                self.b.cast(&ty, &Type::F64);
            }
        }
    }

    fn eval_binop(&mut self, op: BinOp, l: &Expr, r: &Expr) {
        {
            let lty0 = self.parser.expr_type(l);
            let rty0 = self.parser.expr_type(r);
            if is_wide_type(&lty0) || is_wide_type(&rty0) {
                let target = if is_wide_type(&lty0) { lty0.clone() } else { rty0.clone() };
                let ml = self.eval_wide_typed_m(l, &target);
                let mr = self.eval_wide_typed_m(r, &target);
                self.wide_cmp(op, ml, mr, is_signed_ty(&target));
                return;
            }
        }
        match op {
            BinOp::LogAnd => {
                let false_label = self.new_label("andfalse");
                let end_label = self.new_label("andend");
                self.eval_cond(l);
                self.b.jump_if_zero(&false_label);
                self.eval_cond(r);
                self.b.jump_if_zero(&false_label);
                self.b.imm(1);
                self.b.jmp(&end_label);
                self.b.label(&false_label);
                self.b.imm(0);
                self.b.label(&end_label);
            }
            BinOp::LogOr => {
                let true_label = self.new_label("ortrue");
                let end_label = self.new_label("orend");
                self.eval_cond(l);
                self.b.jump_if_nonzero(&true_label);
                self.eval_cond(r);
                self.b.jump_if_nonzero(&true_label);
                self.b.imm(0);
                self.b.jmp(&end_label);
                self.b.label(&true_label);
                self.b.imm(1);
                self.b.label(&end_label);
            }
            _ => {
                let is_cmp = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                let lty = self.parser.expr_type(l);
                let rty = self.parser.expr_type(r);
                if self.is_f80(&lty) || self.is_f80(&rty) {
                    let base = self.sp_off;
                    if is_cmp {
                        self.eval_f80(l);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_cmp(op);
                        self.sp_off = base;
                    } else {
                        self.eval_f80(l);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_binop(op);
                        self.sp_off = base + 16;
                    }
                    return;
                }
                let (ptr_scale_l, ptr_scale) = match op {
                    BinOp::Add => match (&lty, &rty) {
                        (Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _), _) if is_int_ty(&rty) => {
                            (None, Some(self.type_size(e)))
                        }
                        (_, Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _)) if is_int_ty(&lty) => {
                            (Some(self.type_size(e)), None)
                        }
                        _ => (None, None),
                    },
                    BinOp::Sub => match &lty {
                        Type::Ptr(e) | Type::Array(e, _) | Type::Vla(e, _) if is_int_ty(&rty) => {
                            (None, Some(self.type_size(e)))
                        }
                        _ => (None, None),
                    },
                    _ => (None, None),
                };
                // Pointer minus pointer yields a element count, not a byte count.
                let ptr_diff = match op {
                    BinOp::Sub => match (&lty, &rty) {
                        (Type::Ptr(e), Type::Ptr(_)) | (Type::Array(e, _), Type::Ptr(_))
                        | (Type::Ptr(e), Type::Array(_, _))
                        | (Type::Array(e, _), Type::Array(_, _))
                        | (Type::Vla(e, _), _) | (_, Type::Vla(e, _)) => Some(self.type_size(e)),
                        _ => None,
                    },
                    _ => None,
                };
                let dbl = is_double_ty(&lty) || is_double_ty(&rty);
                let want = if is_cmp { dbl } else { is_double_ty(&self.parser.expr_type(&Expr::BinOp(op, Box::new(l.clone()), Box::new(r.clone())))) };
                // x86-64 direct FP path: evaluate operands straight into
                // xmm registers, avoiding accumulator push/pop + shuffles.
                if !is_cmp
                    && want
                    && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
                    && self.target == Target::X86_64
                {
                    let res_ty = self.parser.expr_type(&Expr::BinOp(op, Box::new(l.clone()), Box::new(r.clone())));
                    if matches!(res_ty, Type::F64)
                        && self.fp_can_eval(r, "%xmm1", "%xmm0", 2)
                        && self.fp_can_eval(l, "%xmm0", "%xmm2", 1)
                    {
                        self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                        self.fp_eval_to(l, "%xmm0", "%xmm2", 1);
                        let ins = fp_arith_ins(op).unwrap();
                        self.b.emit(format!("{} %xmm1, %xmm0", ins));
                        self.b.emit("movq %xmm0, %rax".into());
                        return;
                    }
                }
                // Usual arithmetic conversions for integer operands: convert
                // both sides to the common type before the op so mixed
                // signedness/width compares and divisions are exact
                // (e.g. `(uint32_t)x != -1` compares against 0xFFFFFFFF,
                // `(int)-8 / (uint32_t)2` is an unsigned division).
                let conv_ty: Option<Type> = if !want
                    && !matches!(op, BinOp::Shl | BinOp::Shr)
                    && ptr_scale_l.is_none()
                    && ptr_scale.is_none()
                    && ptr_diff.is_none()
                    && (is_int_ty(&lty) || matches!(lty, Type::Bool))
                    && (is_int_ty(&rty) || matches!(rty, Type::Bool))
                    && !matches!(lty, Type::BitInt(..))
                    && !matches!(rty, Type::BitInt(..))
                {
                    Some(usual_common_ty(&lty, &rty))
                } else {
                    None
                };
                self.eval_num(l, want);
                if let Some(sz) = ptr_scale_l {
                    if matches!(lty, Type::I8 | Type::I16 | Type::I32) {
                        self.cast_conv(&lty, &Type::I64);
                    }
                    if sz != 1 {
                        self.push();
                        self.b.imm(sz as i64);
                        self.pop_second();
                        self.b.binop(BinOp::Mul, false, &Type::I64);
                    }
                } else if let Some(ct) = &conv_ty {
                    if &lty != ct {
                        self.cast_conv(&lty, ct);
                    }
                }
                self.push();
                self.eval_num(r, want);
                if let Some(ct) = &conv_ty {
                    if &rty != ct {
                        self.cast_conv(&rty, ct);
                    }
                }
                if let Some(sz) = ptr_scale {
                    if matches!(rty, Type::I8 | Type::I16 | Type::I32) {
                        self.cast_conv(&rty, &Type::I64);
                    }
                    if sz != 1 {
                        self.push();
                        self.b.imm(sz as i64);
                        self.pop_second();
                        self.b.binop(BinOp::Mul, false, &Type::I64);
                    }
                }
                self.pop_second();
                if is_cmp {
                    self.b.compare(op, want, conv_ty.as_ref().unwrap_or(&lty));
                } else {
                    let res = self.parser.expr_type(&Expr::BinOp(
                        op,
                        Box::new(l.clone()),
                        Box::new(r.clone()),
                    ));
                    let ty = if let Some(ct) = &conv_ty {
                        ct.clone()
                    } else if is_double_ty(&lty) {
                        lty.clone()
                    } else if ptr_scale_l.is_some() {
                        rty.clone()
                    } else {
                        bitint_storage(&lty)
                    };
                    self.b.binop(op, want, &ty);
                    if let Some(sz) = ptr_diff {
                        if sz > 1 {
                            self.push();
                            self.b.imm(sz as i64);
                            self.pop_second();
                            self.b.binop(BinOp::Div, false, &Type::I64);
                        }
                    }
                    if !want {
                        self.truncate_bitint(&res);
                    } else if matches!(res, Type::F32) {
                        // Keep single-precision arithmetic at single precision.
                        self.b.f32_round();
                    }
                }
            }
        }
    }

    fn eval_unary(&mut self, op: UnOp, e: &Expr) {
        match op {
            UnOp::Deref => {
                self.eval(e);
                let ty = match self.parser.expr_type(e) {
                    Type::Ptr(t) | Type::Array(t, _) | Type::Vla(t, _) => t.as_ref().clone(),
                    other => other,
                };
                self.load_value(&ty);
            }
            UnOp::Neg => {
                let ty = self.parser.expr_type(e);
                if self.is_f80(&ty) {
                    self.eval_f80(e);
                    self.b.f80_neg();
                    return;
                }
                if matches!(ty, Type::F80) && !self.b.f80_supported() {
                    self.eval(e);
                    self.b.neg(&Type::F64);
                    return;
                }
                self.eval(e);
                self.b.neg(&bitint_storage(&ty));
                self.truncate_bitint(&ty);
            }
            UnOp::Plus => self.eval(e),
            UnOp::Not => {
                self.eval_cond(e);
                self.b.logical_not();
            }
            UnOp::BitNot => {
                self.eval(e);
                self.b.bit_not();
            }
            UnOp::Addr => self.eval_lvalue(e),
        }
    }

    fn emit_member_addr(&mut self, base: &Expr, is_ptr: bool, byte_off: usize) {
        if is_ptr { self.eval(base); } else { self.eval_lvalue(base); }
        self.b.add_const(byte_off);
    }

    /// Read a bitfield member; address computation is emitted by `emit_member_addr`.
    fn bitfield_read(&mut self, base: &Expr, is_ptr: bool, bit: (usize, usize, usize, Type)) {
        let (byte_off, bit_off, width, mty) = bit;
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.load_ind(&mty);
        if bit_off > 0 {
            self.b.push();
            self.b.imm(bit_off as i64);
            self.b.pop_second();
            self.b.binop(BinOp::Shr, false, &Type::I64);
        }
        let mask = if width >= 64 { u64::MAX } else { (1u64 << width) - 1 };
        self.b.push();
        self.b.imm(mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        // signed bitfields: sign-extend, (v ^ signbit) - signbit
        if is_signed_ty(&mty) && width < 64 {
            let signbit = (1u64 << (width - 1)) as i64;
            self.b.push();
            self.b.imm(signbit);
            self.b.pop_second();
            self.b.binop(BinOp::BitXor, false, &Type::I64);
            self.b.push();
            self.b.imm(signbit);
            self.b.pop_second();
            self.b.binop(BinOp::Sub, false, &Type::I64);
        }
    }

    /// Read-modify-write store into a bitfield member.
    fn bitfield_write(&mut self, base: &Expr, is_ptr: bool, bit: (usize, usize, usize, Type), value: &Expr) {
        let (byte_off, bit_off, width, mty) = bit;
        let mask = if width >= 64 { u64::MAX } else { (1u64 << width) - 1 };
        let shifted_mask = (mask << bit_off) as u64;
        // 1. cur & ~mask  -> push cleared
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.load_ind(&mty);
        self.b.push();
        self.b.imm(!shifted_mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        self.b.push(); // stack:[cleared]
        // 2. (val & mask) << bit_off
        self.eval(value);
        self.b.push();
        self.b.imm(mask as i64);
        self.b.pop_second();
        self.b.binop(BinOp::BitAnd, false, &Type::I64);
        if bit_off > 0 {
            self.b.push(); self.b.imm(bit_off as i64); self.b.pop_second(); self.b.binop(BinOp::Shl, false, &Type::I64);
        }
        // 3. combine
        self.b.pop_second(); // second=cleared
        self.b.binop(BinOp::BitOr, false, &Type::I64);
        // 4. store back
        self.b.push();
        self.emit_member_addr(base, is_ptr, byte_off);
        self.b.pop_second();
        self.b.store_ind(&mty);
    }

    // ---------- complex values: acc = address of a stack temp ----------
    // Temps are pushed slots; `mark` is the sp_off value right after the
    // temp was pushed (deepest point). The temp address at any later
    // moment is rsp + (sp_off - mark), recomputed by cx_temp_addr.

    fn cx_elem(&self, ty: &Type) -> Type {
        match ty { Type::Complex(el) => el.as_ref().clone(), _ => Type::F64 }
    }

    fn cx_new_temp(&mut self, elem: &Type) -> usize {
        let size = 2 * self.type_size(elem);
        let slots = (size + self.b.slot() - 1) / self.b.slot();
        for _ in 0..slots { self.b.imm(0); self.push(); }
        self.sp_off
    }

    fn cx_temp_size(&self, elem: &Type) -> usize {
        let size = 2 * self.type_size(elem);
        (size + self.b.slot() - 1) / self.b.slot() * self.b.slot()
    }

    fn cx_temp_addr(&mut self, mark: usize) {
        self.b.stack_addr();
        let d = self.sp_off.saturating_sub(mark);
        if d > 0 { self.b.add_const(d); }
    }

    /// Store acc (a scalar part value) into temp at `off`.
    /// Slide the top `copy_size` bytes up by `dist` bytes (over a dead
    /// temp range of `dist` bytes directly above them), dropping the
    /// redundant top copy. Used after pushing complex call arguments so
    /// outgoing slots stay contiguous. The ascending chunked copy in
    /// copy_ind is safe here because dist >= one chunk (8 bytes).
    fn cx_slide_down(&mut self, copy_size: usize, dist: usize) {
        self.b.stack_addr();
        self.push();
        self.b.stack_addr();
        self.b.add_const(self.b.slot());
        self.b.add_const(dist);
        self.pop_second();
        let ty = Type::Array(std::rc::Rc::new(Type::U8), Some(copy_size));
        self.b.copy_ind(&ty);
        // Drop exactly `dist`: the copied block lands at rsp+dist, so
        // raising rsp by dist puts it at the top (contiguous outgoing
        // slots). Dropping only copy_size would leave a gap.
        self.drop_slots(dist / self.b.slot());
    }

    /// Pad the stack by 8 bytes if needed so a following call is
    /// 16-byte aligned (sp_off is a multiple of the slot size).
    fn align_stack_for_call(&mut self) {
        if (self.sp_off + self.align_base) % 16 != 0 {
            match self.target {
                Target::X86_64 => self.b.emit("subq $8, %rsp".into()),
                Target::Aarch64 => self.b.emit("sub sp, sp, #8".into()),
                Target::Arm => self.b.emit("sub sp, sp, #8".into()),
                Target::X86 => self.b.emit("sub esp, 8".into()),
                Target::RiscV64 => self.b.emit("addi sp, sp, -8".into()),
                Target::LoongArch64 => self.b.emit("addi.d $sp, $sp, -8".into()),
                Target::Ppc64 => self.b.emit("addi 1, 1, -8".into()),
            }
            self.sp_off += 8;
        }
    }

    /// Generate a materialized argument's assignment statements, then
    /// drop any stack temps they leaked so outgoing slots stay contiguous.
    fn gen_materialized_stmts(&mut self, stmts: &[Stmt]) {
        let spb = self.sp_off;
        for s in stmts { self.gen_stmt(s); }
        let leaked = self.sp_off - spb;
        if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
    }

    fn cx_store_part(&mut self, mark: usize, off: usize, elem: &Type) {
        if self.is_f80(elem) {
            // x87 convention: acc = address of the 16-byte source temp.
            // f80_store_ind pops the pushed source address and stores
            // through ax = destination (same net stack effect as
            // push+pop_second below).
            let base = self.sp_off;
            self.push();
            self.cx_temp_addr(mark);
            if off > 0 { self.b.add_const(off); }
            self.b.f80_store_ind();
            self.sp_off = base;
            return;
        }
        self.push();
        self.cx_temp_addr(mark);
        if off > 0 { self.b.add_const(off); }
        self.pop_second();
        self.b.store_ind(elem);
    }

    /// Load the part at the address in acc into acc (scalar convention:
    /// bits, or for x87 F80 the address of a fresh 16-byte copy temp).
    fn cx_load_from_acc(&mut self, elem: &Type) {
        if self.is_f80(elem) {
            self.b.f80_copy_to_temp();
            self.sp_off += 16;
        } else {
            self.b.load_ind(elem);
        }
    }

    /// Load temp part at `off` into acc.
    fn cx_load_part(&mut self, mark: usize, off: usize, elem: &Type) {
        self.cx_temp_addr(mark);
        if off > 0 { self.b.add_const(off); }
        self.cx_load_from_acc(elem);
    }

    /// Copy the complex value at acc (address) into a fresh temp,
    /// converting element type if needed. acc = new temp address.
    fn cx_convert_from_acc(&mut self, src_elem: &Type, dst_elem: &Type) -> usize {
        self.push(); // save src address (below the new temp)
        let mark = self.cx_new_temp(dst_elem);
        let ssz = self.type_size(src_elem);
        let dsz = self.type_size(dst_elem);
        let tsize = self.cx_temp_size(dst_elem);
        for (soff, doff) in [(0usize, 0usize), (ssz, dsz)] {
            self.cx_temp_addr(mark);
            self.b.add_const(tsize);
            self.b.load_ind(&Type::I64);
            if soff > 0 { self.b.add_const(soff); }
            // Load the part as a scalar value. For x87 F80 this copies
            // the part into a fresh temp (balanced with the sp_off
            // adjustment cast_conv(F80 -> x) performs); a bare pointer
            // into the source temp would corrupt stack accounting.
            self.cx_load_from_acc(src_elem);
            if src_elem != dst_elem { self.cast_conv(src_elem, dst_elem); }
            self.cx_store_part(mark, doff, dst_elem);
        }
        self.cx_temp_addr(mark);
        mark
    }

    /// Evaluate `e` as a value of complex type `target_ty`;
    /// acc = address of a temp holding it. Returns the temp's mark
    /// (sp_off right after the temp was pushed), which callers such as
    /// the Cond copy loop need — final sp_off is not the mark when
    /// evaluation leaked conversion temps below the result temp.
    fn eval_cx_typed(&mut self, e: &Expr, target_ty: &Type) -> usize {
        let dst_elem = self.cx_elem(target_ty);
        match self.parser.expr_type(e) {
            Type::Complex(el) => {
                let m = self.eval_cx(e);
                if *el != dst_elem {
                    self.cx_convert_from_acc(&el, &dst_elem)
                } else {
                    m
                }
            }
            from => {
                // Temp first: cx_new_temp loads imm(0) into acc, which
                // would clobber the scalar value if evaluated before.
                let mark = self.cx_new_temp(&dst_elem);
                self.eval(e);
                self.cast_conv(&from, &dst_elem);
                self.cx_store_part(mark, 0, &dst_elem);
                self.cx_temp_addr(mark);
                mark
            }
        }
    }

    fn eval_cx(&mut self, e: &Expr) -> usize {
        let ty = self.parser.expr_type(e);
        let elem = self.cx_elem(&ty);
        match e {
            Expr::ComplexLit { re, im, .. } => {
                let mark = self.cx_new_temp(&elem);
                for (part, off) in [(re.as_ref(), 0usize), (im.as_ref(), self.type_size(&elem))] {
                    let pty = self.parser.expr_type(part);
                    self.eval(part);
                    if pty != elem { self.cast_conv(&pty, &elem); }
                    self.cx_store_part(mark, off, &elem);
                }
                self.cx_temp_addr(mark);
                mark
            }
            Expr::Ident(_) | Expr::Index(..) | Expr::Field(..) | Expr::PtrField(..)
            | Expr::UnaryOp(UnOp::Deref, _) => {
                self.eval_lvalue(e);
                self.cx_convert_from_acc(&elem, &elem)
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
                self.cx_convert_from_acc(&elem, &elem)
            }
            Expr::Call { callee, args, ret_buf } => {
                self.gen_call(callee, args, *ret_buf);
                // The return temp is topmost after the call.
                self.sp_off.saturating_sub(self.cx_temp_size(&elem))
            }
            Expr::Cast(to, inner) => {
                self.eval_cx_typed(inner, self.parser.ty(*to))
            }
            Expr::Qual(_, inner) => self.eval_cx_typed(inner, &ty),
            Expr::Cond(c, a, b) => {
                let els = self.new_label("els");
                let end = self.new_label("cxend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                let sp_start = self.sp_off;
                let mark_t = self.eval_cx_typed(a, &ty);
                // acc already holds the then-temp address (absolute);
                // keep it across the jmp. sp_off at `end` must be the
                // then-path level on both paths: cx_temp_addr(mark)
                // computations by callers rely on sp_off tracking rsp,
                // and F80 evaluation leaks temps (cast/copy) that make
                // the else-path level differ.
                let sp_then = self.sp_off;
                self.b.jmp(&end);
                self.b.label(&els);
                let mark_e = self.eval_cx_typed(b, &ty);
                // Copy else-temp (top) down into then-temp.
                let esz = self.type_size(&elem);
                for off in [0usize, esz] {
                    self.cx_load_part(mark_e, off, &elem);
                    self.cx_store_part(mark_t, off, &elem);
                }
                self.cx_temp_addr(mark_t);
                // Runtime stack adjustment only: compile-time sp_off ran
                // through both arms, but at runtime the else path never
                // pushed the then-arm temps. Drop (else pushes + copy
                // loop) - (then pushes), then fix sp_off to sp_then so
                // it again tracks rsp on both paths.
                let diff = (self.sp_off as i64 - sp_start as i64)
                    - 2 * (sp_then as i64 - sp_start as i64);
                if diff >= 0 {
                    self.drop_slots((diff as usize) / self.b.slot());
                } else {
                    for _ in 0..(((-diff) as usize) / self.b.slot()) {
                        self.b.imm(0);
                        self.push();
                    }
                }
                self.sp_off = sp_then;
                self.b.label(&end);
                mark_t
            }
            Expr::Comma(v) => {
                for x in &v[..v.len().saturating_sub(1)] { self.eval(x); }
                match v.last() {
                    Some(last) => self.eval_cx_typed(last, &ty),
                    None => self.sp_off,
                }
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts { self.gen_stmt(s); }
                self.eval_cx_typed(value, &ty)
            }
            Expr::Assign(op, l, r) => {
                self.eval_assign(*op, l, r);
                self.sp_off
            }
            Expr::ComplexPart { imag, e: inner } => {
                // Scalar result: routed here only from eval_cx_typed
                // contexts; compute the part directly.
                let inner_ty = self.parser.expr_type(inner);
                let part_elem = self.cx_elem(&inner_ty);
                if matches!(inner_ty, Type::Complex(_)) {
                    let off = if *imag { self.type_size(&part_elem) } else { 0 };
                    self.eval_cx(inner);
                    if off > 0 { self.b.add_const(off); }
                    self.cx_load_from_acc(&part_elem);
                } else if *imag {
                    self.b.imm(0);
                } else {
                    self.eval(inner);
                }
                self.sp_off
            }
            Expr::UnaryOp(UnOp::BitNot, inner) => {
                // Conjugate (GCC's `~` on complex): negate the imaginary part
                // in place. Defensive: the parser desugars this already, but
                // falling to the `_` arm here would recurse forever.
                let m = self.eval_cx_typed(inner, &ty);
                let esz = self.type_size(&elem);
                self.cx_load_part(m, esz, &elem);
                if self.is_f80(&elem) {
                    self.b.f80_neg();
                } else {
                    self.b.neg(&elem);
                }
                self.cx_store_part(m, esz, &elem);
                m
            }
            Expr::BinOp(..) => panic!("internal error: complex binary op reached codegen (parser desugaring missed it)"),
            _ => {
                self.eval_cx_typed(e, &ty)
            }
        }
    }

    // ---------- 128-bit integers: acc = address of a 16-byte temp ----------
    // Same temp-address convention as complex (elem = I64 halves).
    // `mark` = sp_off right after the temp was pushed (deepest point).

    fn wide_binop_marks(&mut self, op: BinOp, ml: usize, mr: usize, dst: usize) {
        let u = Type::U64;
        let i64t = Type::I64;
        if op == BinOp::Sub {
            // Compute borrow = (lo_a < lo_b) before overwriting dst (dst may alias mr).
            self.cx_load_part(ml, 0, &i64t);
            self.push();
            self.cx_load_part(mr, 0, &i64t);
            self.pop_second();
            self.b.compare(BinOp::Lt, false, &u);
            self.push();
        }
        // lo part: load left, push, load right, pop_second (second=left)
        self.cx_load_part(ml, 0, &i64t);
        self.push();
        self.cx_load_part(mr, 0, &i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.cx_store_part(dst, 0, &i64t);
        if op == BinOp::Add {
            // carry = (lo_result < lo_a)
            self.cx_load_part(dst, 0, &i64t);
            self.push();
            self.cx_load_part(ml, 0, &i64t);
            self.pop_second();
            self.b.compare(BinOp::Lt, false, &u);
            self.push(); // save carry
        }
        // hi partial
        self.cx_load_part(ml, 8, &i64t);
        self.push();
        self.cx_load_part(mr, 8, &i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.push(); // save hi partial; stack: [hi_partial][carry]
        // acc = carry (slot above the top), second = hi_partial
        self.b.stack_addr();
        self.b.add_const(self.b.slot());
        self.b.load_ind(&i64t);
        self.pop_second();
        self.b.binop(op, false, &u);
        self.drop_slots(1);
        self.cx_store_part(dst, 8, &i64t);
    }

    fn wide_cmp(&mut self, op: BinOp, ml: usize, mr: usize, signed: bool) {
        let i64t = Type::I64;
        let hi_ty = if signed { Type::I64 } else { Type::U64 };
        let load_cmp = |this: &mut Self, off: usize, cmp_op: BinOp, ty: &Type| {
            this.cx_load_part(ml, off, &i64t);
            this.push();
            this.cx_load_part(mr, off, &i64t);
            this.pop_second();
            this.b.compare(cmp_op, false, ty);
        };
        match op {
            BinOp::Eq | BinOp::Ne => {
                load_cmp(self, 8, BinOp::Ne, &hi_ty);
                self.push();
                load_cmp(self, 0, BinOp::Ne, &Type::U64);
                self.pop_second();
                self.b.binop(BinOp::BitOr, false, &i64t);
                if op == BinOp::Eq {
                    self.b.logical_not();
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // No stack slots are kept across the branches: sp_off is
                // tracked linearly, so a slot pushed before the branch must
                // not be dropped on both paths (that desyncs sp_off by one
                // slot at the merge label). Recompute the hi compare on the
                // taken path instead.
                let lhi = self.new_label("widehi");
                let lend = self.new_label("wideend");
                load_cmp(self, 8, BinOp::Ne, &hi_ty);
                self.b.jump_if_nonzero(&lhi);
                load_cmp(self, 0, op, &Type::U64);
                self.b.jmp(&lend);
                self.b.label(&lhi);
                load_cmp(self, 8, op, &hi_ty);
                self.b.label(&lend);
            }
            _ => panic!("wide compare with {:?}", op),
        }
    }

    fn truncate_wide(&mut self, mark: usize, ty: &Type) {
        let (bits, signed) = match ty {
            Type::BitInt(b, s) => (*b as u32, *s),
            _ => return,
        };
        if bits >= 128 {
            return;
        }
        let i64t = Type::I64;
        let u = Type::U64;
        let mask128: u128 = (1u128 << bits) - 1;
        let lo_mask = mask128 as u64;
        let hi_mask = (mask128 >> 64) as u64;
        for (off, mask) in [(0usize, lo_mask), (8usize, hi_mask)] {
            self.cx_load_part(mark, off, &i64t);
            self.push();
            self.b.imm_bits(mask);
            self.pop_second();
            self.b.binop(BinOp::BitAnd, false, &u);
            self.cx_store_part(mark, off, &i64t);
        }
        if signed && bits > 64 {
            // Fill hi bits [bits-64..64] with the sign bit (bit bits-1).
            self.cx_load_part(mark, 8, &i64t);
            self.push();
            self.b.imm((bits - 65) as i64);
            self.pop_second();
            self.b.binop(BinOp::Shr, false, &u); // acc = sign (0/1)
            self.push();
            self.b.imm_bits(u64::MAX);
            self.pop_second();
            self.b.binop(BinOp::Mul, false, &u); // acc = 0 or ~0
            self.push();
            self.b.imm((bits - 64) as i64);
            self.pop_second();
            self.b.binop(BinOp::Shl, false, &u); // acc = fill mask
            self.push();
            self.cx_load_part(mark, 8, &i64t);
            self.pop_second();
            self.b.binop(BinOp::BitOr, false, &u);
            self.cx_store_part(mark, 8, &i64t);
        }
        self.cx_temp_addr(mark);
    }

    fn eval_wide_typed_m(&mut self, e: &Expr, target_ty: &Type) -> usize {
        let from = self.parser.expr_type(e);
        if crate::ast::decimal_width(target_ty).is_some() || crate::ast::decimal_width(&from).is_some() {
            self.eval(e);
            self.cast_conv(&from, target_ty);
            if is_wide_type(target_ty) {
                // acc = temp address holding the decimal128 value.
                return self.cx_convert_from_acc(&Type::I64, &Type::I64);
            }
            let mark = self.cx_new_temp(&Type::I64);
            self.cx_store_part(mark, 0, &Type::I64);
            self.b.imm(0);
            self.cx_store_part(mark, 8, &Type::I64);
            self.cx_temp_addr(mark);
            return mark;
        }
        if is_wide_type(&from) {
            let mark = self.eval_wide_m(e);
            if matches!(target_ty, Type::BitInt(..)) {
                self.truncate_wide(mark, target_ty);
            }
            self.cx_temp_addr(mark);
            return mark;
        }
        if is_double_ty(&from) {
            self.eval(e);
            if self.is_f80(&from) {
                self.b.f80_to_double();
                self.sp_off -= 16;
            }
            self.align_stack_for_call();
            self.b.i128_from_double(is_signed_ty(target_ty));
            self.sp_off += 2 * self.b.slot();
            let mark = self.sp_off;
            if matches!(target_ty, Type::BitInt(..)) {
                self.truncate_wide(mark, target_ty);
            }
            self.cx_temp_addr(mark);
            return mark;
        }
        let mark = self.cx_new_temp(&Type::I64);
        self.eval(e);
        self.cast_conv(&from, &Type::I64);
        self.cx_store_part(mark, 0, &Type::I64);
        if is_signed_ty(&from) && !matches!(from, Type::U64 | Type::U128) {
            self.cx_load_part(mark, 0, &Type::I64);
            self.push();
            self.b.imm(63);
            self.pop_second();
            self.b.binop(BinOp::Shr, false, &Type::I64);
            self.cx_store_part(mark, 8, &Type::I64);
        }
        if matches!(target_ty, Type::BitInt(..)) {
            self.truncate_wide(mark, target_ty);
        }
        self.cx_temp_addr(mark);
        mark
    }

    fn eval_wide_binop_m(&mut self, op: BinOp, l: &Expr, r: &Expr, ty: &Type) -> usize {
        let signed = is_signed_ty(ty);
        match op {
            BinOp::Add | BinOp::Sub => {
                let ml = self.eval_wide_m(l);
                let mr = self.eval_wide_m(r);
                self.wide_binop_marks(op, ml, mr, mr);
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mr, ty);
                }
                self.cx_temp_addr(mr);
                mr
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                let ml = self.eval_wide_m(l);
                let mr = self.eval_wide_m(r);
                for off in [0usize, 8] {
                    self.cx_load_part(ml, off, &Type::I64);
                    self.push();
                    self.cx_load_part(mr, off, &Type::I64);
                    self.pop_second();
                    self.b.binop(op, false, &Type::U64);
                    self.cx_store_part(mr, off, &Type::I64);
                }
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mr, ty);
                }
                self.cx_temp_addr(mr);
                mr
            }
            BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let name = match (op, signed) {
                    (BinOp::Mul, _) => "__multi3",
                    (BinOp::Div, true) => "__divti3",
                    (BinOp::Div, false) => "__udivti3",
                    (BinOp::Mod, true) => "__modti3",
                    _ => "__umodti3",
                };
                if self.target == Target::X86_64 {
                    let ml = self.eval_wide_m(l);
                    let mr = self.eval_wide_m(r);
                    let mark = self.wide_libcall_regs(name, ml, mr);
                    if matches!(ty, Type::BitInt(..)) {
                        self.truncate_wide(mark, ty);
                    }
                    self.cx_temp_addr(mark);
                    return mark;
                }
                self.align_stack_for_call();
                let _ml = self.eval_wide_m(l);
                self.push(); // addr of a (backend consumes this slot)
                let _mr = self.eval_wide_m(r);
                self.b.i128_libcall(name, false);
                // Backend consumed B temp (16B) + addrA slot, pushed result (2 slots).
                self.sp_off = (self.sp_off as isize + self.b.slot() as isize - 16).max(0) as usize;
                let mark = self.sp_off;
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mark, ty);
                }
                self.cx_temp_addr(mark);
                mark
            }
            BinOp::Shl | BinOp::Shr => {
                let name = match (op, signed) {
                    (BinOp::Shl, _) => "__ashlti3",
                    (BinOp::Shr, true) => "__ashrti3",
                    _ => "__lshrti3",
                };
                if self.target == Target::X86_64 {
                    let mark = self.wide_shift_regs(name, l, r);
                    if matches!(ty, Type::BitInt(..)) {
                        self.truncate_wide(mark, ty);
                    }
                    self.cx_temp_addr(mark);
                    return mark;
                }
                self.align_stack_for_call();
                let ml = self.eval_wide_m(l);
                self.push(); // addr of a (backend consumes this slot)
                self.eval(r);
                self.b.i128_libcall(name, true);
                self.sp_off += self.b.slot();
                let _ = ml;
                let mark = self.sp_off;
                if matches!(ty, Type::BitInt(..)) {
                    self.truncate_wide(mark, ty);
                }
                self.cx_temp_addr(mark);
                mark
            }
            _ => panic!("wide binary op {:?} not supported", op),
        }
    }

    /// x86-64 wide libcall with operands passed in registers (SysV TI
    /// pair rdi:rsi / rdx:rcx): load A and B from their temp addresses,
    /// call, push the 128-bit result. Operand temps stay on the stack
    /// (callers drop leaked temps as usual). Returns the result mark.
    fn wide_libcall_regs(&mut self, name: &str, ml: usize, mr: usize) -> usize {
        self.align_stack_for_call();
        self.cx_temp_addr(ml);
        self.b.emit("movq %rax, %r10".into());
        self.cx_temp_addr(mr);
        self.b.emit("movq (%r10), %rdi".into());
        self.b.emit("movq 8(%r10), %rsi".into());
        self.b.emit("movq (%rax), %rdx".into());
        self.b.emit("movq 8(%rax), %rcx".into());
        self.b.emit(format!("call {}", i128_helper_label_for(self.target, name)));
        self.b.emit("pushq %rdx".into());
        self.b.emit("pushq %rax".into());
        self.b.emit("movq %rsp, %rax".into());
        self.sp_off += 2 * self.b.slot();
        self.sp_off
    }

    /// Shift variant: materialize the count first (it may contain temps
    /// of its own), then load A into rdi:rsi and the count into rdx.
    fn wide_shift_regs(&mut self, name: &str, l: &Expr, r: &Expr) -> usize {
        self.b.imm(0);
        self.push();
        let mc = self.sp_off;
        self.eval(r);
        self.cx_store_part(mc, 0, &Type::I64);
        let ml = self.eval_wide_m(l);
        self.align_stack_for_call();
        self.cx_temp_addr(mc);
        self.b.emit("movq (%rax), %rdx".into());
        self.cx_temp_addr(ml);
        self.b.emit("movq %rax, %r10".into());
        self.b.emit("movq (%r10), %rdi".into());
        self.b.emit("movq 8(%r10), %rsi".into());
        self.b.emit(format!("call {}", i128_helper_label_for(self.target, name)));
        self.b.emit("pushq %rdx".into());
        self.b.emit("pushq %rax".into());
        self.b.emit("movq %rsp, %rax".into());
        self.sp_off += 2 * self.b.slot();
        self.sp_off
    }

    fn eval_wide_m(&mut self, e: &Expr) -> usize {
        let mark = self.eval_wide_m_inner(e);
        let ty = self.parser.expr_type(e);
        if is_wide_type(&ty) && matches!(ty, Type::BitInt(..)) {
            self.truncate_wide(mark, &ty);
        }
        self.cx_temp_addr(mark);
        mark
    }

    fn eval_wide_m_inner(&mut self, e: &Expr) -> usize {
        let ty = self.parser.expr_type(e);
        if !is_wide_type(&ty) {
            return self.eval_wide_typed_m(e, &Type::I128);
        }
        let i64t = Type::I64;
        match e {
            Expr::Ident(_) | Expr::Index(..) | Expr::Field(..) | Expr::PtrField(..)
            | Expr::UnaryOp(UnOp::Deref, _) => {
                self.eval_lvalue(e);
                self.cx_convert_from_acc(&i64t, &i64t)
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
                self.cx_convert_from_acc(&i64t, &i64t)
            }
            Expr::Call { callee, args, ret_buf } => {
                self.gen_call(callee, args, *ret_buf);
                self.sp_off
            }
            Expr::Cast(to, inner) => self.eval_wide_typed_m(inner, self.parser.ty(*to)),
            Expr::Qual(_, inner) => self.eval_wide_typed_m(inner, &ty),
            Expr::BinOp(op, l, r) => self.eval_wide_binop_m(*op, l, r, &ty),
            Expr::Cond(c, a, b) => {
                let els = self.new_label("welse");
                let end = self.new_label("wend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                let mark_t = self.eval_wide_typed_m(a, &ty);
                self.b.jmp(&end);
                self.b.label(&els);
                let mark_e = self.eval_wide_typed_m(b, &ty);
                for off in [0usize, 8] {
                    self.cx_load_part(mark_e, off, &i64t);
                    self.cx_store_part(mark_t, off, &i64t);
                }
                self.drop_slots((mark_e - mark_t) / self.b.slot());
                self.b.label(&end);
                self.cx_temp_addr(mark_t);
                mark_t
            }
            Expr::Comma(v) => {
                for x in &v[..v.len().saturating_sub(1)] { self.eval(x); }
                match v.last() {
                    Some(last) => self.eval_wide_typed_m(last, &ty),
                    None => self.cx_new_temp(&i64t),
                }
            }
            Expr::StmtExpr { stmts, value } => {
                for s in stmts { self.gen_stmt(s); }
                self.eval_wide_typed_m(value, &ty)
            }
            Expr::Assign(op, l, r) => {
                self.eval_assign(*op, l, r);
                self.sp_off
            }
            Expr::UnaryOp(UnOp::Neg, inner) => {
                let mark = self.eval_wide_m(inner);
                let zero = self.cx_new_temp(&i64t);
                self.wide_binop_marks(BinOp::Sub, zero, mark, mark);
                self.cx_temp_addr(mark);
                mark
            }
            Expr::UnaryOp(UnOp::BitNot, inner) => {
                let mark = self.eval_wide_m(inner);
                for off in [0usize, 8] {
                    self.cx_load_part(mark, off, &i64t);
                    self.b.bit_not();
                    self.cx_store_part(mark, off, &i64t);
                }
                self.cx_temp_addr(mark);
                mark
            }
            Expr::UnaryOp(_, inner) => self.eval_wide_m(inner),
            Expr::DecimalLit { bits, width: 128 } => {
                let mark = self.cx_new_temp(&i64t);
                self.b.imm(*bits as i64);
                self.cx_store_part(mark, 0, &i64t);
                self.b.imm((*bits >> 64) as i64);
                self.cx_store_part(mark, 8, &i64t);
                self.cx_temp_addr(mark);
                mark
            }
            _ => self.eval_wide_typed_m(e, &ty),
        }
    }

    fn eval_atomic_op(&mut self, e: &Expr) {
        let (kind, ptr, val, expected) = match e {
            Expr::AtomicOp { kind, ptr, val, expected } => (*kind, ptr, val, expected),
            _ => unreachable!(),
        };
        let pty = match self.parser.expr_type(ptr) {
            Type::Ptr(el) => el.as_ref().clone(),
            t => t,
        };
        // atomic_flag is a 1-byte struct wrapper around _Bool.
        let pty = if matches!(pty, Type::Struct { .. }) && self.type_size(&pty) == 1 {
            Type::U8
        } else {
            pty
        };
        // Floating exchange/CAS operate on the bit pattern (u64/u32).
        let inty = match pty {
            Type::F64 => Type::U64,
            Type::F32 => Type::U32,
            ref t => t.clone(),
        };
        let is_f32 = matches!(pty, Type::F32);
        match kind {
            AtomicKind::Fence => {
                match self.target {
                    Target::X86_64 | Target::X86 => self.b.emit("mfence".into()),
                    Target::Aarch64 | Target::Arm => self.b.emit("dmb sy".into()),
                    Target::RiscV64 => self.b.emit("fence rw, rw".into()),
                    Target::LoongArch64 => self.b.emit("dbar 0".into()),
                    Target::Ppc64 => self.b.emit("lwsync".into()),
                }
                self.b.imm(0);
            }
            AtomicKind::Load => {
                self.eval(ptr);
                if is_f32 {
                    self.b.load_ind(&pty);
                } else {
                    self.b.atomic_load(&pty);
                    self.truncate_bitint(&pty);
                }
            }
            AtomicKind::Store => {
                let v = val.as_ref().expect("atomic store needs a value");
                self.eval(v);
                self.push();
                self.eval(ptr);
                self.pop_second();
                if is_f32 { self.b.store_ind(&pty); } else { self.b.atomic_store(&pty); }
            }
            AtomicKind::Exchange => {
                let v = val.as_ref().expect("atomic exchange needs a value");
                self.eval(v);
                if is_f32 {
                    // Internal float values are doubles: convert to the
                    // stored 32-bit pattern for the exchange.
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("movd %xmm0, %eax".into());
                }
                self.push();
                self.eval(ptr);
                self.pop_second();
                self.b.atomic_exchange(&inty);
                if is_f32 {
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                    self.b.emit("movq %xmm0, %rax".into());
                }
                self.truncate_bitint(&pty);
            }
            AtomicKind::Cas => {
                let v = val.as_ref().expect("atomic cas needs a desired value");
                let x = expected.as_ref().expect("atomic cas needs an expected pointer");
                self.eval(x);
                self.push();
                self.eval(v);
                if is_f32 {
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("movd %xmm0, %eax".into());
                }
                self.push();
                self.eval(ptr);
                self.pop_second();
                self.b.atomic_cas(&inty);
                self.drop_slots(1);
            }
            AtomicKind::FetchAdd | AtomicKind::FetchSub | AtomicKind::FetchAnd
            | AtomicKind::FetchOr | AtomicKind::FetchXor => {
                let v = val.as_ref().expect("atomic fetch-op needs a value");
                self.eval(v);
                self.push();
                self.eval(ptr);
                self.pop_second();
                if is_f32 { panic!("__atomic_fetch_* on float is not supported"); }
                let bop = match kind {
                    AtomicKind::FetchAdd => BinOp::Add,
                    AtomicKind::FetchSub => BinOp::Sub,
                    AtomicKind::FetchAnd => BinOp::BitAnd,
                    AtomicKind::FetchOr => BinOp::BitOr,
                    _ => BinOp::BitXor,
                };
                self.b.atomic_fetch_op(bop, &pty);
                self.truncate_bitint(&pty);
            }
        }
    }

    fn eval_assign(&mut self, op: AssignOp, l: &Expr, r: &Expr) {
        let ty = self.parser.expr_type(l);
        let rty = self.parser.expr_type(r);
        if matches!(ty, Type::Complex(_)) {
            if !matches!(op, AssignOp::Set) {
                panic!("internal error: complex compound assignment reached codegen (parser desugaring missed it)");
            }
            let sp_before_rhs = self.sp_off;
            // Direct address copy is only valid when the element types
            // already match; otherwise convert through a temp.
            let is_lval = matches!(r,
                Expr::Ident(_) | Expr::Index(..) | Expr::Field(..)
                | Expr::PtrField(..) | Expr::UnaryOp(UnOp::Deref, _))
                && self.parser.expr_type(r) == ty;
            if is_lval {
                self.eval_lvalue(r);
            } else {
                self.eval_cx_typed(r, &ty);
            }
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            let leaked = self.sp_off - sp_before_rhs;
            if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
            return;
        }
        if is_wide_type(&ty) {
            if !matches!(op, AssignOp::Set) {
                panic!("internal error: wide compound assignment reached codegen (parser desugaring missed it)");
            }
            let sp_before_rhs = self.sp_off;
            let rty = self.parser.expr_type(r);
            let is_lval = is_wide_type(&rty) && matches!(r,
                Expr::Ident(_) | Expr::Index(..) | Expr::Field(..)
                | Expr::PtrField(..) | Expr::UnaryOp(UnOp::Deref, _));
            if is_lval {
                self.eval_lvalue(r);
                self.cx_convert_from_acc(&Type::I64, &Type::I64);
                if matches!(ty, Type::BitInt(..)) {
                    let m = self.sp_off;
                    self.truncate_wide(m, &ty);
                    self.cx_temp_addr(m);
                }
            } else {
                self.eval_wide_typed_m(r, &ty);
            }
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            let leaked = self.sp_off - sp_before_rhs;
            if leaked > 0 { self.drop_slots(leaked / self.b.slot()); }
            return;
        }
        // Scalar variables can be updated directly, without taking
        // their address and going through the generic lvalue path.
        if let Expr::Ident(sym) = l {
            let direct = {
                let s = &self.parser.syms[*sym];
                !matches!(ty, Type::Array(..) | Type::Struct { .. } | Type::Func { .. })
                    && !is_big_vec(&ty)
                    && (s.slot.is_some() || s.is_global)
            };
            if direct {
                if matches!(op, AssignOp::Set) {
                    self.eval(r);
                    if self.is_f80(&ty) {
                        self.cast_conv(&rty, &ty);
                        self.store_var(*sym, &ty);
                        return;
                    }
                    if is_double_ty(&ty) && !is_double_ty(&rty) {
                        self.b.cast(&rty, &Type::F64);
                        // acc now holds F64 bits already; do not let
                        // store_var convert from the original type again.
                        self.store_var(*sym, &Type::F64);
                    } else {
                        self.store_var(*sym, &rty);
                    }
                    return;
                }
                if self.is_f80(&ty) {
                    if let Some(bop) = assign_binop(op) {
                        let base = self.sp_off;
                        self.load_var(*sym);
                        self.push();
                        self.eval_f80(r);
                        self.push();
                        self.b.f80_binop(bop);
                        self.sp_off = base + 16;
                        self.store_var(*sym, &ty);
                        return;
                    }
                }
                // x86-64 direct FP compound assignment: s op= rhs entirely
                // in xmm registers when both sides are directly loadable.
                if self.target == Target::X86_64 && matches!(ty, Type::F64) {
                    if let Some(bop) = assign_binop(op) {
                        if matches!(bop, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
                            let l_expr = Expr::Ident(*sym);
                            let freg = self.freg_of.get(*sym).copied().flatten();
                            let can_direct_home =
                                freg.is_some() && self.fp_can_eval(r, "%xmm1", "%xmm0", 2);
                            if can_direct_home {
                                // Operate directly on the home xmm register:
                                // no load/store round-trip through %xmm0.
                                self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                                let ins = fp_arith_ins(bop).unwrap();
                                self.b.emit(format!("{} %xmm1, %xmm{}", ins, 8 + freg.unwrap()));
                                return;
                            }
                            if self.fp_can_load(&l_expr)
                                && self.fp_can_store(*sym)
                                && self.fp_can_eval(r, "%xmm1", "%xmm0", 2)
                            {
                                self.fp_eval_to(r, "%xmm1", "%xmm0", 2);
                                self.fp_load_xmm(&l_expr, "%xmm0");
                                let ins = fp_arith_ins(bop).unwrap();
                                self.b.emit(format!("{} %xmm1, %xmm0", ins));
                                self.fp_store_xmm0(*sym);
                                return;
                            }
                        }
                    }
                }
                if let Some(bop) = assign_binop(op) {
                    // Usual arithmetic conversions with the LHS type.
                    let common: Option<Type> = if is_int_ty(&ty)
                        && is_int_ty(&rty)
                        && !matches!(bop, BinOp::Shl | BinOp::Shr)
                        && !matches!(ty, Type::BitInt(..))
                        && !matches!(rty, Type::BitInt(..))
                    {
                        Some(usual_common_ty(&ty, &rty))
                    } else {
                        None
                    };
                    self.load_var(*sym);
                    if let Some(ct) = &common {
                        if &ty != ct {
                            self.cast_conv(&ty, ct);
                        }
                    }
                    self.push();
                    self.eval(r);
                    if is_double_ty(&ty) && !is_double_ty(&rty) {
                        self.b.cast(&rty, &Type::F64);
                    } else if let Some(ct) = &common {
                        if &rty != ct {
                            self.cast_conv(&rty, ct);
                        }
                    }
                    if matches!(bop, BinOp::Add | BinOp::Sub) {
                        if let Type::Ptr(e) = &ty {
                            if matches!(rty, Type::I8 | Type::I16 | Type::I32) {
                                self.cast_conv(&rty, &Type::I64);
                            }
                            let sz = self.type_size(e);
                            if sz != 1 {
                                self.push();
                                self.b.imm(sz as i64);
                                self.pop_second();
                                self.b.binop(BinOp::Mul, false, &Type::I64);
                            }
                        }
                    }
                    self.pop_second();
                    self.b.binop(bop, is_double_ty(&ty), common.as_ref().unwrap_or(&ty));
                    self.store_var(*sym, &ty);
                    return;
                }
            }
        }
        if self.is_f80(&ty) {
            let base = self.sp_off;
            if matches!(op, AssignOp::Set) {
                self.eval(r);
                let rr = self.parser.expr_type(r);
                self.cast_conv(&rr, &ty);
                self.push();
                self.eval_lvalue(l);
                self.b.f80_store_ind();
                self.sp_off = base + 16;
            } else if let Some(bop) = assign_binop(op) {
                self.eval_lvalue(l);
                self.push();
                self.b.f80_copy_to_temp();
                self.push();
                self.eval_f80(r);
                self.push();
                self.b.f80_binop(bop);
                self.b.f80_store_below();
                self.sp_off = base + 16;
            }
            return;
        }
        // Bitfield assignment: read-modify-write.
        if matches!(op, AssignOp::Set) {
            let (st, name, base_expr, is_ptr) = match l {
                Expr::Field(b, n) => (self.parser.expr_type(b), n, b.as_ref(), false),
                Expr::PtrField(b, n) => (self.parser.expr_type(b), n, b.as_ref(), true),
                _ => (Type::Void, &String::new(), l, false),
            };
            if let Some(bit) = self.parser.field_bit(&st, name) {
                if matches!(l, Expr::Field(..) | Expr::PtrField(..)) {
                    self.bitfield_write(base_expr, is_ptr, bit, r);
                    return;
                }
            }
        }
        // 16-byte vector assignment through a general lvalue: the value
        // stays in the vector register while the destination address is
        // computed in the accumulator.
        if matches!(op, AssignOp::Set)
            && matches!(ty, Type::Vector(..))
            && self.type_size(&ty) == 16
        {
            self.eval(r);
            if rty != ty {
                self.cast_conv(&rty, &ty);
            }
            self.eval_lvalue(l);
            match self.target {
                Target::X86_64 => {
                    self.b.emit("movq %rax, %r11".into());
                    self.b.emit("movups %xmm0, (%r11)".into());
                }
                Target::Aarch64 => self.b.emit("str q0, [x0]".into()),
                Target::Arm => self.b.emit("vst1.8 {q0}, [r0]".into()),
                Target::X86 => self.b.emit("movups [eax], xmm0".into()),
                Target::RiscV64 => {
                    self.b.emit("fsd fa0, 0(a0)".into());
                    self.b.emit("fsd fa1, 8(a0)".into());
                }
                Target::LoongArch64 => {
                    self.b.emit("fst.d $fa0, $a0, 0".into());
                    self.b.emit("fst.d $fa1, $a0, 8".into());
                }
                Target::Ppc64 => {
                    self.b.emit("stfd 1, 0(3)".into());
                    self.b.emit("stfd 2, 8(3)".into());
                }
            }
            return;
        }
        // Structs are copied by address. Register-returned <=8-byte structs
        // are materialized into a temp by gen_call, so acc is an address
        // there too, never a packed register value.
        if matches!(op, AssignOp::Set) && (matches!(ty, Type::Struct { .. }) || is_big_vec(&ty)) {
            self.eval_lvalue(r);
            self.push();
            self.eval_lvalue(l);
            self.pop_second();
            self.b.copy_ind(&ty);
            return;
        }
        self.eval(r);
        if matches!(ty, Type::BitInt(..)) {
            self.cast_conv(&rty, &ty);
        } else if is_double_ty(&ty) && !is_double_ty(&rty) {
            self.b.cast(&rty, &Type::F64);
        } else if !is_double_ty(&ty) && is_double_ty(&rty) {
            // Floating value stored into an integer lvalue (e.g. a struct
            // field or through a pointer): convert, don't store raw bits.
            self.cast_conv(&rty, &ty);
        }
        self.push();
        self.eval_lvalue(l);
        self.pop_second();
        let eff_ty = if !matches!(op, AssignOp::Set) && matches!(ty, Type::F80) && !self.b.f80_supported() { Type::F64 } else { ty.clone() };
        self.b.assign_op(op, &eff_ty);
    }

    fn call_sig(&self, callee: &Expr) -> (Type, bool, Vec<Type>) {
        let ty = if let Expr::Ident(sym) = callee {
            self.parser.sym_ty(*sym).clone()
        } else {
            self.parser.expr_type(callee)
        };
        let sig = match &ty {
            Type::Func { ret, params, varargs } => {
                Some((ret.as_ref().clone(), *varargs, params.clone()))
            }
            Type::Ptr(inner) => match inner.as_ref() {
                Type::Func { ret, params, varargs } => {
                    Some((ret.as_ref().clone(), *varargs, params.clone()))
                }
                _ => None,
            },
            _ => None,
        };
        match sig {
            Some((ret, varargs, params)) => (
                ret,
                varargs,
                params.iter().map(|t| t.as_ref().clone()).collect(),
            ),
            None => (Type::I64, false, vec![]),
        }
    }

    /// x2 loop unrolling for counted `for` loops with literal bounds:
    /// `for (iv = a; iv < b; iv++) BODY` (and the other three
    /// comparisons / directions). An odd trip count peels one iteration
    /// so the main loop runs in pairs with a single condition test.
    /// Bodies with break/continue/goto/labels, or writes to the
    /// induction variable, are rejected.
    fn try_vectorize_fp_sum(&mut self, iv: SymId, lo: i64, diff: i64, body: &Stmt) -> bool {
        // Only vectorize exact-in-double integer induction ranges.
        if diff < 4 || lo < 0 || lo.saturating_add(diff) > (1i64 << 52) {
            return false;
        }
        fn unwrap_expr(mut s: &Stmt) -> Option<&Expr> {
            loop {
                match s {
                    Stmt::Block(v) if v.len() == 1 => s = &v[0],
                    Stmt::Expr(e) => return Some(e),
                    _ => return None,
                }
            }
        }
        let Some(expr) = unwrap_expr(body) else {
            return false;
        };
        let Expr::Assign(AssignOp::Add, lhs, rhs) = expr else {
            return false;
        };
        let Expr::Ident(acc) = lhs.as_ref() else {
            return false;
        };
        if *acc == iv || self.addr_taken.contains(acc) {
            return false;
        }
        if !matches!(self.parser.sym_ty(*acc), Type::F64) {
            return false;
        }
        let Expr::BinOp(BinOp::Div, num, den) = rhs.as_ref() else {
            return false;
        };
        let num_val = match num.as_ref() {
            Expr::Float(v) => *v,
            _ => return false,
        };
        let den_is_iv = match den.as_ref() {
            Expr::Ident(s) => *s == iv,
            Expr::Cast(_, inner) => matches!(inner.as_ref(), Expr::Ident(s) if *s == iv),
            _ => false,
        };
        if !den_is_iv {
            return false;
        }

        let vec_count = (diff / 4) * 4;
        let rem = diff - vec_count;
        let c_lbl = self.fp_const_label(num_val.to_bits());
        let step_lbl = self.fp_const_label(4.0f64.to_bits());
        let v0_lbl = self.fp_const_label((lo as f64).to_bits());
        let v1_lbl = self.fp_const_label(((lo + 1) as f64).to_bits());
        let v2_lbl = self.fp_const_label(((lo + 2) as f64).to_bits());
        let v3_lbl = self.fp_const_label(((lo + 3) as f64).to_bits());
        let loop_lbl = self.new_label("vecfp");

        // Initialize packed induction vectors [lo, lo+1] and [lo+2, lo+3].
        self.b.emit(format!("movsd {}(%rip), %xmm0", v0_lbl));
        self.b.emit(format!("movsd {}(%rip), %xmm1", v1_lbl));
        self.b.emit("unpcklpd %xmm1, %xmm0".into());
        self.b.emit(format!("movsd {}(%rip), %xmm1", v2_lbl));
        self.b.emit(format!("movsd {}(%rip), %xmm3", v3_lbl));
        self.b.emit("unpcklpd %xmm3, %xmm1".into());
        // Constant broadcast [C, C] in %xmm2, [4.0, 4.0] in %xmm6.
        self.b.emit(format!("movsd {}(%rip), %xmm2", c_lbl));
        self.b.emit("unpcklpd %xmm2, %xmm2".into());
        self.b.emit(format!("movsd {}(%rip), %xmm6", step_lbl));
        self.b.emit("unpcklpd %xmm6, %xmm6".into());
        // Two independent vector accumulators %xmm4, %xmm5.
        self.b.emit("pxor %xmm4, %xmm4".into());
        self.b.emit("pxor %xmm5, %xmm5".into());
        self.b.emit(format!("movq ${}, %rcx", vec_count));

        self.b.label(&loop_lbl);
        self.b.emit("movapd %xmm2, %xmm3".into());
        self.b.emit("divpd %xmm0, %xmm3".into());
        self.b.emit("addpd %xmm3, %xmm4".into());
        self.b.emit("addpd %xmm6, %xmm0".into());
        self.b.emit("movapd %xmm2, %xmm7".into());
        self.b.emit("divpd %xmm1, %xmm7".into());
        self.b.emit("addpd %xmm7, %xmm5".into());
        self.b.emit("addpd %xmm6, %xmm1".into());
        self.b.emit("subq $4, %rcx".into());
        self.b.emit(format!("jne {}", loop_lbl));

        // Horizontal reduction into %xmm4.
        self.b.emit("addpd %xmm5, %xmm4".into());
        self.b.emit("movapd %xmm4, %xmm0".into());
        self.b.emit("unpckhpd %xmm4, %xmm0".into());
        self.b.emit("addsd %xmm0, %xmm4".into());

        // Scalar tail (0..3 iterations).
        if rem > 0 {
            self.b.emit(format!("movsd {}(%rip), %xmm2", c_lbl));
            for k in 0..rem {
                let idx_val = lo + vec_count + k;
                self.b.emit(format!("movq ${}, %rax", idx_val));
                self.b.emit("cvtsi2sd %rax, %xmm0".into());
                self.b.emit("movapd %xmm2, %xmm1".into());
                self.b.emit("divsd %xmm0, %xmm1".into());
                self.b.emit("addsd %xmm1, %xmm4".into());
            }
        }

        // Add reduced sum into `acc`.
        if let Some(r) = self.freg_of.get(*acc).copied().flatten() {
            self.b.emit(format!("addsd %xmm4, %xmm{}", 8 + r));
        } else {
            let slot = self.sym_slot(*acc);
            self.b.emit(format!("movsd -{}(%rbp), %xmm0", slot));
            self.b.emit("addsd %xmm4, %xmm0".into());
            self.b.emit(format!("movsd %xmm0, -{}(%rbp)", slot));
        }
        // Set induction var `iv` to final value `lo + diff`.
        self.b.imm(lo + diff);
        let iv_ty = self.parser.sym_ty(iv).clone();
        self.store_var(iv, &iv_ty);
        true
    }

    fn try_unroll_for(
        &mut self,
        init: &Option<Box<Stmt>>,
        cond: &Option<Expr>,
        step: &Option<Expr>,
        body: &Stmt,
    ) -> bool {
        let lit = |e: &Expr| match e {
            Expr::Int(x) => Some(*x),
            Expr::Char(x) => Some(*x),
            _ => None,
        };
        let ident = |e: &Expr| match e {
            Expr::Ident(s) => Some(*s),
            _ => None,
        };
        let (iv, a) = match init {
            Some(s) => match &**s {
                Stmt::Decl(vars) if vars.len() == 1 => {
                    let v = &vars[0];
                    match &v.init {
                        Some(e) => match lit(e) {
                            Some(x) => (v.sym, x),
                            None => return false,
                        },
                        None => return false,
                    }
                }
                Stmt::Expr(Expr::Assign(AssignOp::Set, lhs, rhs)) => {
                    let iv = match ident(lhs) {
                        Some(s) => s,
                        None => return false,
                    };
                    match lit(rhs) {
                        Some(x) => (iv, x),
                        None => return false,
                    }
                }
                _ => return false,
            },
            None => return false,
        };
        let cond = match cond {
            Some(c) => c,
            None => return false,
        };
        let step = match step {
            Some(s) => s,
            None => return false,
        };
        // (trip count, increasing?)
        let parsed: Option<(i64, bool)> = (|| {
            let (op, l, r) = match cond {
                Expr::BinOp(op, l, r) => (*op, l, r),
                _ => return None,
            };
            if ident(l) == Some(iv) {
                let b = lit(r)?;
                match op {
                    BinOp::Lt => b.checked_sub(a).map(|d| (d, true)),
                    BinOp::Le => b.checked_add(1).and_then(|b1| b1.checked_sub(a)).map(|d| (d, true)),
                    BinOp::Gt => a.checked_sub(b).map(|d| (d, false)),
                    BinOp::Ge => a.checked_add(1).and_then(|a1| a1.checked_sub(b)).map(|d| (d, false)),
                    _ => None,
                }
            } else if ident(r) == Some(iv) {
                let b = lit(l)?;
                match op {
                    BinOp::Gt => b.checked_sub(a).map(|d| (d, true)),
                    BinOp::Ge => b.checked_add(1).and_then(|b1| b1.checked_sub(a)).map(|d| (d, true)),
                    BinOp::Lt => a.checked_sub(b).map(|d| (d, false)),
                    BinOp::Le => a.checked_add(1).and_then(|a1| a1.checked_sub(b)).map(|d| (d, false)),
                    _ => None,
                }
            } else {
                None
            }
        })();
        let (diff, inc) = match parsed {
            Some(x) => x,
            None => return false,
        };
        let step_ok = match step {
            Expr::IncDec { inc: i, pre: false, e } => ident(e) == Some(iv) && *i == inc,
            Expr::Assign(op2, lhs, rhs) => {
                ident(lhs) == Some(iv)
                    && lit(rhs) == Some(1)
                    && matches!((op2, inc), (AssignOp::Add, true) | (AssignOp::Sub, false))
            }
            _ => false,
        };
        if !step_ok || stmt_has_break_continue(body) || stmt_has_label(body) || stmt_assigns_sym(body, iv) || self.addr_taken.contains(&iv) {
            return false;
        }
        if !self.no_sse
            && self.target == Target::X86_64
            && inc
            && diff >= 4
            && self.try_vectorize_fp_sum(iv, a, diff, body)
        {
            return true;
        }
        let end = self.new_label("forend");
        let peel_label = self.new_label("forpeel");
        let main_label = self.new_label("forbody_v");
        let cond_label = self.new_label("forcond_v");
        if let Some(init) = init {
            self.gen_stmt(init);
        }
        self.eval_cond(&Expr::BinOp(BinOp::Gt, Box::new(Expr::Int(diff)), Box::new(Expr::Int(0))));
        self.b.jump_if_zero(&end);
        self.eval_cond(&Expr::BinOp(BinOp::BitAnd, Box::new(Expr::Int(diff)), Box::new(Expr::Int(1))));
        self.b.jump_if_nonzero(&peel_label);
        self.b.jmp(&cond_label);
        self.b.label(&peel_label);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.b.jmp(&cond_label);
        self.b.label(&main_label);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.gen_stmt(body);
        self.gen_expr_stmt(step);
        self.b.label(&cond_label);
        self.eval_cond(cond);
        self.b.jump_if_nonzero(&main_label);
        self.b.label(&end);
        true
    }

    fn arg_is_trivial(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::UInt(_) | Expr::Char(_) | Expr::Sizeof { .. } | Expr::BuiltinConstP(_) => true,
            Expr::Ident(sym) => {
                let s = &self.parser.syms[*sym];
                let sty = self.parser.ty(s.ty);
                !s.tls && is_int_ty(sty) && !is_wide_type(sty)
            }
            Expr::Cast(to, inner) => {
                let to_ty = self.parser.ty(*to);
                is_int_ty(to_ty) && !is_wide_type(to_ty) && self.arg_is_trivial(inner)
            }
            Expr::Qual(_, inner) => self.arg_is_trivial(inner),
            Expr::UnaryOp(UnOp::Plus, inner) => self.arg_is_trivial(inner),
            _ => false,
        }
    }

    /// x86-64 direct-register call: all-int args (<= 6), call-free, no
    /// sret/materialized args. Args are evaluated into %rax and moved to
    /// their SysV register in an order that accumulator evaluation
    /// (which clobbers %rcx/%rdx) cannot disturb: rdi/rsi/r8/r9 first,
    /// then rdx, then rcx (whose argument must be trivial).
    fn direct_call_ok(
        &self,
        direct: &Option<String>,
        sret: &Option<SymId>,
        args: &[Expr],
        targets: &[Type],
    ) -> bool {
        if self.target != Target::X86_64
            || self.opt_level == 0
            || direct.is_none()
            || sret.is_some()
            || args.len() > 6
        {
            return false;
        }
        for (i, a) in args.iter().enumerate() {
            let to = &targets[i];
            let from = self.parser.expr_type(a);
            if !is_int_ty(to) && !matches!(to, Type::Ptr(_)) {
                return false;
            }
            if is_wide_type(to) || self.is_f80(to) || is_wide_type(&from) || self.is_f80(&from) {
                return false;
            }
            if matches!(a, Expr::StmtExpr { .. }) || expr_has_call(a) {
                return false;
            }
        }
        args.len() <= 3 || self.arg_is_trivial(&args[3])
    }

    /// Emit an x86 SSE intrinsic. Argument evaluation leaves vector
    /// operands in %xmm0; results land in %xmm0 (vector) or %rax
    /// (scalar) following the usual acc conventions.
    fn gen_ia32_call(&mut self, canon: &str, args: &[Expr]) {
        if self.target != Target::X86_64 {
            panic!("x86 intrinsics are not supported on this target");
        }
        let imm = |this: &Self, e: &Expr| -> i64 {
            this.parser.const_eval_ice(e).unwrap_or(0)
        };
        // Load args[b] into %xmm1, then args[a] into %xmm0 (spilling b across eval(a)).
        let binop2 = |this: &mut Self, a: &Expr, b: &Expr, ins: &str| {
            this.eval(b);
            this.b.emit("subq $16, %rsp".into());
            this.sp_off += 16;
            this.b.emit("movups %xmm0, (%rsp)".into());
            this.eval(a);
            this.b.emit("movups (%rsp), %xmm1".into());
            this.b.emit("addq $16, %rsp".into());
            this.sp_off -= 16;
            this.b.emit(format!("{} %xmm1, %xmm0", ins));
        };
        let unop1 = |this: &mut Self, a: &Expr, ins: &str| {
            this.eval(a);
            this.b.emit(format!("{} %xmm0, %xmm0", ins));
        };
        let load_ptr = |this: &mut Self, a: &Expr, ins: &str| {
            this.eval(a);
            this.b.emit(format!("{} (%rax), %xmm0", ins));
        };
        let store_ptr = |this: &mut Self, p: &Expr, v: &Expr, ins: &str| {
            this.eval(p);
            this.push();
            this.eval(v);
            this.pop_second();
            this.b.emit(format!("{} %xmm0, (%rcx)", ins));
        };
        match canon {
            // ---- loads ----
            "load_ps" => load_ptr(self, &args[0], "movaps"),
            "loadu_ps" => load_ptr(self, &args[0], "movups"),
            "load_pd" => load_ptr(self, &args[0], "movapd"),
            "loadu_pd" => load_ptr(self, &args[0], "movupd"),
            "load_si128" => load_ptr(self, &args[0], "movdqa"),
            "loadu_si128" => load_ptr(self, &args[0], "movdqu"),
            "lddqu_si128" => load_ptr(self, &args[0], "movdqu"),
            "loadl_epi64" => load_ptr(self, &args[0], "movq"),
            "loadl_ps" => load_ptr(self, &args[0], "movlps"),
            "loadl_pd" => load_ptr(self, &args[0], "movlpd"),
            "loadh_epi64" => {
                self.eval(&args[1]);
                self.b.emit("movq (%rax), %xmm1".into());
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm1, (%rsp)".into());
                self.eval(&args[0]);
                self.b.emit("movups (%rsp), %xmm1".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("punpcklqdq %xmm1, %xmm0".into());
            }
            "loadh_ps" | "loadh_pd" => {
                let ins = if canon == "loadh_ps" { "movhps" } else { "movhpd" };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit(format!("{} (%rax), %xmm0", ins));
            }
            // ---- stores ----
            "store_ps" => store_ptr(self, &args[0], &args[1], "movaps"),
            "storeu_ps" => store_ptr(self, &args[0], &args[1], "movups"),
            "store_pd" => store_ptr(self, &args[0], &args[1], "movapd"),
            "storeu_pd" => store_ptr(self, &args[0], &args[1], "movupd"),
            "store_si128" => store_ptr(self, &args[0], &args[1], "movdqa"),
            "storeu_si128" => store_ptr(self, &args[0], &args[1], "movdqu"),
            "stream_ps" => store_ptr(self, &args[0], &args[1], "movntps"),
            "stream_pd" => store_ptr(self, &args[0], &args[1], "movntpd"),
            "stream_si128" => store_ptr(self, &args[0], &args[1], "movntdq"),
            "storel_epi64" => store_ptr(self, &args[0], &args[1], "movq"),
            "storel_ps" => store_ptr(self, &args[0], &args[1], "movlps"),
            "storel_pd" => store_ptr(self, &args[0], &args[1], "movlpd"),
            "storeh_epi64" => {
                self.eval(&args[0]);
                self.push();
                self.eval(&args[1]);
                self.pop_second();
                self.b.emit("punpckhqdq %xmm0, %xmm0".into());
                self.b.emit("movq %xmm0, (%rcx)".into());
            }
            "storeh_ps" => store_ptr(self, &args[0], &args[1], "movhps"),
            "storeh_pd" => store_ptr(self, &args[0], &args[1], "movhpd"),
            // ---- setzero ----
            "setzero_ps" => self.b.emit("xorps %xmm0, %xmm0".into()),
            "setzero_pd" => self.b.emit("xorpd %xmm0, %xmm0".into()),
            "setzero_si128" => self.b.emit("pxor %xmm0, %xmm0".into()),
            // ---- moves/casts between vector types (no-op: same reg) ----
            "castps_si128" | "castsi128_ps" | "castpd_ps" | "castps_pd"
            | "castsi128_pd" | "castpd_si128" | "mov_ps" | "mov_pd" => {
                self.eval(&args[0]);
            }
            "move_ss" => {
                binop2(self, &args[0], &args[1], "movss");
            }
            "move_sd" => {
                binop2(self, &args[0], &args[1], "movsd");
            }
            "movhl_ps" => binop2(self, &args[0], &args[1], "movhlps"),
            "movlh_ps" => binop2(self, &args[0], &args[1], "movlhps"),
            "movelh_ps" => binop2(self, &args[0], &args[1], "punpckldq"),
            // ---- set / setr / set1 ----
            "set_ss" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %xmm0".into());
                self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
            }
            "set_sd" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %xmm0".into());
            }
            _ if canon.starts_with("set_") || canon.starts_with("setr_") || canon.starts_with("set1_") => {
                self.gen_ia32_set(canon, args);
            }
            // ---- float scalar/vector arithmetic ----
            _ if ["add_ps", "sub_ps", "mul_ps", "div_ps", "min_ps", "max_ps",
                "add_pd", "sub_pd", "mul_pd", "div_pd", "min_pd", "max_pd",
                "add_ss", "sub_ss", "mul_ss", "div_ss", "min_ss", "max_ss",
                "add_sd", "sub_sd", "mul_sd", "div_sd", "min_sd", "max_sd"].contains(&canon) => {
                let ins = canon.replace('_', "");
                binop2(self, &args[0], &args[1], &ins);
            }
            _ if ["sqrt_ps", "rsqrt_ps", "rcp_ps", "sqrt_pd", "sqrt_ss", "rsqrt_ss", "rcp_ss", "sqrt_sd"].contains(&canon) => {
                let ins = canon.replace('_', "");
                unop1(self, &args[0], &ins);
            }
            _ if canon.starts_with("cmp") && (canon.ends_with("_ps") || canon.ends_with("_pd") || canon.ends_with("_ss") || canon.ends_with("_sd")) => {
                let (base, immv) = canon.split_at(canon.rfind('_').unwrap());
                let code = match base {
                    "cmpeq" => 0, "cmplt" => 1, "cmple" => 2,
                    "cmpneq" => 4, "cmpgt" => 5, "cmpge" => 6,
                    _ => 0,
                };
                let ins = format!("cmp{} ${},", &canon[canon.rfind('_').unwrap() + 1..], code);
                let _ = immv;
                binop2(self, &args[0], &args[1], &ins);
            }
            // ---- integer arithmetic/logic/minmax (binop pattern) ----
            _ if ["add_epi8", "add_epi16", "add_epi32", "add_epi64",
                "sub_epi8", "sub_epi16", "sub_epi32", "sub_epi64",
                "mul_epu32", "mulhi_epu16", "mulhi_epi16", "mullo_epi32", "mullo_epi16",
                "mulhrs_epi16", "madd_epi16", "maddubs_epi16", "avg_epu8", "avg_epu16",
                "and_si128", "andnot_si128", "or_si128", "xor_si128",
                "cmpeq_epi8", "cmpeq_epi16", "cmpeq_epi32", "cmpeq_epi64",
                "cmpgt_epi8", "cmpgt_epi16", "cmpgt_epi32", "cmpgt_epi64",
                "min_epu8", "max_epu8", "min_epi8", "max_epi8",
                "min_epu16", "max_epu16", "min_epi16", "max_epi16",
                "min_epi32", "max_epi32", "sad_epu8",
                "sign_epi8", "sign_epi16", "sign_epi32",
                "shuffle_epi8", "hadd_ps", "hadd_pd", "hsub_ps", "hsub_pd",
                "addsub_ps", "addsub_pd",
                "unpacklo_ps", "unpackhi_ps", "unpacklo_pd", "unpackhi_pd",
                "unpacklo_epi8", "unpackhi_epi8", "unpacklo_epi16", "unpackhi_epi16",
                "unpacklo_epi32", "unpackhi_epi32", "unpacklo_epi64", "unpackhi_epi64",
                "packus_epi16", "packss_epi16", "packus_epi32", "packs_epi32", "packssdw"].contains(&canon) => {
                let ins: &str = match canon {
                    "add_epi8" => "paddb", "add_epi16" => "paddw", "add_epi32" => "paddd", "add_epi64" => "paddq",
                    "sub_epi8" => "psubb", "sub_epi16" => "psubw", "sub_epi32" => "psubd", "sub_epi64" => "psubq",
                    "mul_epu32" => "pmuludq", "mulhi_epu16" => "pmulhuw", "mulhi_epi16" => "pmulhw",
                    "mullo_epi32" => "pmulld", "mullo_epi16" => "pmullw", "mulhrs_epi16" => "pmulhrsw",
                    "madd_epi16" => "pmaddwd", "maddubs_epi16" => "pmaddubsw",
                    "avg_epu8" => "pavgb", "avg_epu16" => "pavgw",
                    "and_si128" => "pand", "andnot_si128" => "pandn", "or_si128" => "por", "xor_si128" => "pxor",
                    "cmpeq_epi8" => "pcmpeqb", "cmpeq_epi16" => "pcmpeqw", "cmpeq_epi32" => "pcmpeqd", "cmpeq_epi64" => "pcmpeqq",
                    "cmpgt_epi8" => "pcmpgtb", "cmpgt_epi16" => "pcmpgtw", "cmpgt_epi32" => "pcmpgtd", "cmpgt_epi64" => "pcmpgtq",
                    "min_epu8" => "pminub", "max_epu8" => "pmaxub", "min_epi8" => "pminsb", "max_epi8" => "pmaxsb",
                    "min_epu16" => "pminuw", "max_epu16" => "pmaxuw", "min_epi16" => "pminsw", "max_epi16" => "pmaxsw",
                    "min_epi32" => "pminsd", "max_epi32" => "pmaxsd", "sad_epu8" => "psadbw",
                    "sign_epi8" => "psignb", "sign_epi16" => "psignw", "sign_epi32" => "psignd",
                    "shuffle_epi8" => "pshufb",
                    "hadd_ps" => "haddps", "hadd_pd" => "haddpd", "hsub_ps" => "hsubps", "hsub_pd" => "hsubpd",
                    "addsub_ps" => "addsubps", "addsub_pd" => "addsubpd",
                    "unpacklo_ps" => "unpcklps", "unpackhi_ps" => "unpckhps",
                    "unpacklo_pd" => "unpcklpd", "unpackhi_pd" => "unpckhpd",
                    "unpacklo_epi8" => "punpcklbw", "unpackhi_epi8" => "punpckhbw",
                    "unpacklo_epi16" => "punpcklwd", "unpackhi_epi16" => "punpckhwd",
                    "unpacklo_epi32" => "punpckldq", "unpackhi_epi32" => "punpckhdq",
                    "unpacklo_epi64" => "punpcklqdq", "unpackhi_epi64" => "punpckhqdq",
                    "packus_epi16" => "packuswb", "packss_epi16" => "packsswb",
                    "packus_epi32" => "packusdw", "packs_epi32" | "packssdw" => "packssdw",
                    _ => unreachable!(),
                };
                binop2(self, &args[0], &args[1], ins);
            }
            _ if ["abs_epi8", "abs_epi16", "abs_epi32"].contains(&canon) => {
                let ins = match canon {
                    "abs_epi8" => "pabsb", "abs_epi16" => "pabsw", _ => "pabsd",
                };
                unop1(self, &args[0], ins);
            }
            // ---- shifts ----
            _ if canon.starts_with("sll") || canon.starts_with("srl") || canon.starts_with("sra") || canon.starts_with("slli") || canon.starts_with("srli") || canon.starts_with("srai") => {
                let is_imm = canon.contains("lli") || canon.contains("rli") || canon.contains("rai");
                let ins = match canon {
                    "slli_epi8" => "psllw", "sll_epi8" => "psllw",
                    "slli_epi16" => "psllw", "sll_epi16" => "psllw",
                    "slli_epi32" => "pslld", "sll_epi32" => "pslld",
                    "slli_epi64" => "psllq", "sll_epi64" => "psllq",
                    "srli_epi8" => "psrlw", "srl_epi8" => "psrlw",
                    "srli_epi16" => "psrlw", "srl_epi16" => "psrlw",
                    "srli_epi32" => "psrld", "srl_epi32" => "psrld",
                    "srli_epi64" => "psrlq", "srl_epi64" => "psrlq",
                    "srai_epi16" => "psraw", "sra_epi16" => "psraw",
                    "srai_epi32" => "psrad", "sra_epi32" => "psrad",
                    "slli_si128" => "pslldq", "srli_si128" => "psrldq",
                    _ => unreachable!(),
                };
                if is_imm {
                    self.eval(&args[0]);
                    let iv = imm(self, &args[1]);
                    self.b.emit(format!("{} ${}, %xmm0", ins, iv));
                } else {
                    binop2(self, &args[0], &args[1], ins);
                }
            }
            // ---- shuffles/blends with immediate ----
            _ if ["shuffle_ps", "shuffle_pd", "shuffle_epi32", "shufflehi_epi16", "shufflelo_epi16",
                "blend_ps", "blend_pd", "alignr_epi8"].contains(&canon) => {
                let (ins, unary) = match canon {
                    "shuffle_ps" => ("shufps", false),
                    "shuffle_pd" => ("shufpd", false),
                    "shuffle_epi32" => ("pshufd", true),
                    "shufflehi_epi16" => ("pshufhw", true),
                    "shufflelo_epi16" => ("pshuflw", true),
                    "blend_ps" => ("blendps", false),
                    "blend_pd" => ("blendpd", false),
                    _ => ("palignr", false),
                };
                let iv = imm(self, &args[args.len() - 1]);
                if unary {
                    self.eval(&args[0]);
                    self.b.emit(format!("{} ${}, %xmm0, %xmm0", ins, iv));
                } else {
                    binop2(self, &args[0], &args[1], &format!("{} ${},", ins, iv));
                }
            }
            _ if canon.starts_with("round_") => {
                let ins = canon.replace('_', "");
                let iv = imm(self, &args[args.len() - 1]);
                if args.len() == 3 {
                    binop2(self, &args[0], &args[1], &format!("{} ${},", ins, iv));
                } else {
                    self.eval(&args[0]);
                    self.b.emit(format!("{} ${}, %xmm0, %xmm0", ins, iv));
                }
            }
            // ---- conversions ----
            "cvtps_pd" => unop1(self, &args[0], "cvtps2pd"),
            "cvtpd_ps" => unop1(self, &args[0], "cvtpd2ps"),
            "cvttps_epi32" => unop1(self, &args[0], "cvttps2dq"),
            "cvtps_epi32" => unop1(self, &args[0], "cvtps2dq"),
            "cvttpd_epi32" => unop1(self, &args[0], "cvttpd2dq"),
            "cvtpd_epi32" => unop1(self, &args[0], "cvtpd2dq"),
            "cvtepi32_ps" => unop1(self, &args[0], "cvtdq2ps"),
            "cvtepi32_pd" => unop1(self, &args[0], "cvtdq2pd"),
            "cvtepi8_epi16" => unop1(self, &args[0], "pmovsxbw"),
            "cvtepi8_epi32" => unop1(self, &args[0], "pmovsxdq"),
            "cvtepi16_epi32" => unop1(self, &args[0], "pmovsxwd"),
            "cvtepi32_epi64" => unop1(self, &args[0], "pmovsxdq"),
            "cvtepu8_epi16" => unop1(self, &args[0], "pmovzxbw"),
            "cvtepu8_epi32" => unop1(self, &args[0], "pmovzxdq"),
            "cvtepu16_epi32" => unop1(self, &args[0], "pmovzxwd"),
            "cvtepu32_epi64" => unop1(self, &args[0], "pmovzxdq"),
            "cvtlo_pd" => binop2(self, &args[0], &args[1], "unpcklpd"),
            "cvthigh_pd" => binop2(self, &args[0], &args[1], "shufpd $1,"),
            "cvtlo_ps" => binop2(self, &args[0], &args[1], "unpcklps"),
            "cvthigh_ps" => binop2(self, &args[0], &args[1], "shufps $238,"),
            "cvtsi32_ss" | "cvtsi32_sd" => {
                let opcode = if canon == "cvtsi32_ss" { "cvtsi2ss" } else { "cvtsi2sd" };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("movaps %xmm0, %xmm1".into());
                self.b.emit(format!("{} %eax, %xmm1", opcode));
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                let merge = if canon == "cvtsi32_ss" { "movss %xmm1, %xmm0" } else { "movsd %xmm1, %xmm0" };
                self.b.emit(merge.into());
            }
            "cvtss_si32" => { self.eval(&args[0]); self.b.emit("cvtss2si %xmm0, %rax".into()); }
            "cvttss_si32" => { self.eval(&args[0]); self.b.emit("cvttss2si %xmm0, %rax".into()); }
            "cvtsd_si32" => { self.eval(&args[0]); self.b.emit("cvtsd2si %xmm0, %rax".into()); }
            "cvttsd_si32" => { self.eval(&args[0]); self.b.emit("cvttsd2si %xmm0, %rax".into()); }
            "cvtsd_ss" => {
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("cvtsd2ss %xmm0, %xmm1".into());
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("movss %xmm1, %xmm0".into());
            }
            "cvtss_sd" => {
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("cvtss2sd %xmm0, %xmm1".into());
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("movsd %xmm1, %xmm0".into());
            }
            "cvtss_f32" => {
                self.eval(&args[0]);
                self.b.emit("movd %xmm0, %eax".into());
                self.b.emit("movq %rax, %xmm0".into());
                self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                self.b.emit("movq %xmm0, %rax".into());
            }
            "cvtsd_f64" => {
                self.eval(&args[0]);
                self.b.emit("movq %xmm0, %rax".into());
            }
            "cvtsi64_si128" => { self.eval(&args[0]); self.b.emit("movq %rax, %xmm0".into()); }
            "cvtsi32_si128" => { self.eval(&args[0]); self.b.emit("movd %eax, %xmm0".into()); }
            "cvtsi128_si64" => { self.eval(&args[0]); self.b.emit("movq %xmm0, %rax".into()); }
            "cvtsi128_si32" => { self.eval(&args[0]); self.b.emit("movd %xmm0, %eax".into()); }
            "movemask_ps" => { self.eval(&args[0]); self.b.emit("movmskps %xmm0, %rax".into()); }
            "movemask_pd" => { self.eval(&args[0]); self.b.emit("movmskpd %xmm0, %rax".into()); }
            "movemask_epi8" => { self.eval(&args[0]); self.b.emit("pmovmskb %xmm0, %rax".into()); }
            "extract_ps" | "extract_epi32" => {
                self.eval(&args[0]);
                let iv = imm(self, &args[1]);
                self.b.emit(format!("pextrd ${}, %xmm0, %eax", iv));
            }
            "insert_epi32" | "insert_epi16" => {
                let ins = if canon == "insert_epi16" { "pinsrw" } else { "pinsrd" };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                let iv = imm(self, &args[2]);
                self.b.emit("movups (%rsp), %xmm1".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit(format!("{} ${}, %eax, %xmm1", ins, iv));
                self.b.emit("movaps %xmm1, %xmm0".into());
            }
            "bswap_si128" => {
                self.eval(&args[0]);
                let mask: [u8; 16] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];
                let label = self.f80_const_label(mask);
                self.b.emit(format!("movdqa {}(%rip), %xmm1", label));
                self.b.emit("pshufb %xmm1, %xmm0".into());
            }
            "popcnt_u32" => { self.eval(&args[0]); self.b.emit("popcnt %eax, %eax".into()); }
            "popcnt_u64" => { self.eval(&args[0]); self.b.emit("popcnt %rax, %rax".into()); }
            "lzcnt_u16" => { self.eval(&args[0]); self.b.emit("lzcntw %ax, %ax".into()); }
            "lzcnt_u32" => { self.eval(&args[0]); self.b.emit("lzcntl %eax, %eax".into()); }
            "lzcnt_u64" => { self.eval(&args[0]); self.b.emit("lzcntq %rax, %rax".into()); }
            "tzcnt_u16" => { self.eval(&args[0]); self.b.emit("tzcntw %ax, %ax".into()); }
            "tzcnt_u32" => { self.eval(&args[0]); self.b.emit("tzcntl %eax, %eax".into()); }
            "tzcnt_u64" => { self.eval(&args[0]); self.b.emit("tzcntq %rax, %rax".into()); }
            "pause" => self.b.emit("pause".into()),
            "sfence" => self.b.emit("sfence".into()),
            "mfence" => self.b.emit("mfence".into()),
            "lfence" => self.b.emit("lfence".into()),
            "empty" => self.b.emit("emms".into()),
            "prefetch" => {
                self.eval(&args[0]);
                let hint = imm(self, &args[1]);
                let ins = match hint {
                    0 => "prefetchnta",
                    1 => "prefetcht2",
                    2 => "prefetcht1",
                    _ => "prefetcht0",
                };
                self.b.emit(format!("{} (%rax)", ins));
            }
            "malloc" => {
                self.eval(&args[1]);
                self.push();
                self.eval(&args[0]);
                self.b.emit("movq %rax, %rdi".into());
                self.pop_second();
                self.b.emit("movq %rcx, %rsi".into());
                self.b.emit("call aligned_alloc".into());
            }
            "free" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %rdi".into());
                self.b.emit("call free".into());
                self.b.imm(0);
            }
            _ => panic!("unsupported intrinsic {}", canon),
        }
    }

    fn gen_ia32_set(&mut self, canon: &str, args: &[Expr]) {
        // set1_*: broadcast one scalar.
        if let Some(rest) = canon.strip_prefix("set1_") {
            let _ = rest;
            match canon {
                "set1_ps" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("unpcklps %xmm0, %xmm0".into());
                    self.b.emit("movlhps %xmm0, %xmm0".into());
                }
                "set1_pd" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("unpcklpd %xmm0, %xmm0".into());
                }
                "set1_epi64x" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("punpcklqdq %xmm0, %xmm0".into());
                }
                "set1_epi32" => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pshufd $0, %xmm0, %xmm0".into());
                }
                "set1_epi16" => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pshuflw $0, %xmm0, %xmm0".into());
                    self.b.emit("pshufhw $0, %xmm0, %xmm0".into());
                }
                _ => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pxor %xmm1, %xmm1".into());
                    self.b.emit("pshufb %xmm1, %xmm0".into());
                }
            }
            return;
        }
        // set_* / setr_*: build in a 16-byte temp, then load.
        let reversed = canon.starts_with("setr_");
        let elem_ty: Type = match canon {
            "set_ps" | "setr_ps" => Type::F32,
            "set_pd" | "setr_pd" => Type::F64,
            "set_epi64x" | "setr_epi64x" => Type::I64,
            "set_epi32" | "setr_epi32" => Type::I32,
            "set_epi16" | "setr_epi16" => Type::I16,
            _ => Type::I8,
        };
        let esz = self.type_size(&elem_ty);
        let mark = self.cx_new_temp(&Type::I64);
        let n = args.len();
        for (idx, a) in args.iter().enumerate() {
            let lane = if reversed { idx } else { n - 1 - idx };
            self.eval(a);
            let aty = self.parser.expr_type(a);
            if aty != elem_ty {
                self.cast_conv(&aty, &elem_ty);
            }
            self.cx_store_part(mark, lane * esz, &elem_ty);
        }
        self.cx_temp_addr(mark);
        self.b.emit("movups (%rax), %xmm0".into());
        self.drop_slots(2);
    }

    fn try_tail_call(&mut self, e: &Expr, ret_ty: &Type) -> bool {
        if self.opt_level < 2 || !self.b.supports_tail_call() || !self.vla_stack.is_empty() || self.cur_sret.is_some() {
            return false;
        }
        if matches!(ret_ty, Type::Struct { .. } | Type::Complex(_) | Type::BitInt(..))
            || is_wide_type(ret_ty) || self.is_f80(ret_ty) || is_double_ty(ret_ty)
        {
            return false;
        }
        let Expr::Call { callee, args, ret_buf: None } = e else { return false; };
        let Expr::Ident(csym) = callee.as_ref() else { return false; };
        let (varargs, ptypes, cret) = match self.parser.sym_ty(*csym) {
            Type::Func { varargs, params, ret, .. } => (*varargs, params.clone(), (**ret).clone()),
            _ => return false,
        };
        if matches!(cret, Type::Struct { .. } | Type::Complex(_) | Type::BitInt(..))
            || is_wide_type(&cret)
            || self.is_f80(&cret)
            || is_double_ty(&cret)
            || (matches!(ret_ty, Type::Bool) && !matches!(cret, Type::Bool))
            || (is_int_ty(ret_ty) && is_int_ty(&cret) && self.type_size(ret_ty) < self.type_size(&cret))
        {
            return false;
        }
        if varargs || args.len() > 6 || !self.addr_taken.is_empty() {
            return false;
        }
        let name = self.parser.syms[*csym].link_name().to_string();
        if name.starts_with("__crusty_") || name.starts_with("__builtin_") {
            return false;
        }
        let direct = Some(name);
        let targets: Vec<Type> = args.iter().enumerate()
            .map(|(i, a)| ptypes.get(i).map(|t| (**t).clone()).unwrap_or_else(|| self.parser.expr_type(a)))
            .collect();
        if !self.direct_call_ok(&direct, &None, args, &targets) {
            return false;
        }
        let name = direct.unwrap();
        for i in [0usize, 1, 4, 5, 2, 3] {
            if i >= args.len() { continue; }
            let arg = &args[i];
            let from = self.parser.expr_type(arg);
            self.eval(arg);
            let to = &targets[i];
            let numeric = |t: &Type| is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some();
            if from != *to && numeric(&from) && numeric(to) {
                self.cast_conv(&from, to);
            }
            self.b.emit(format!("movq %rax, %{}", ["rdi", "rsi", "rdx", "rcx", "r8", "r9"][i]));
        }
        self.b.tail_call(&name);
        true
    }

    fn gen_call(&mut self, callee: &Expr, args: &[Expr], ret_buf: Option<SymId>) {
        // Synthetic trap callees (__builtin_trap/__builtin_unreachable):
        // emit a trapping instruction; execution never returns here.
        if let Expr::Ident(sym) = callee {
            let nm = &self.parser.syms[*sym].name;
            if nm == "__crusty_trap" || nm == "__crusty_unreachable" {
                self.b.trap();
                self.b.imm(0);
                return;
            }
            if (nm == "__crusty_sqrt_f64" || nm == "__crusty_sqrt_f32") && args.len() == 1 {
                let f32 = nm.ends_with("f32");
                self.eval(&args[0]);
                match self.target {
                    Target::X86_64 => {
                        self.b.emit("movq %rax, %xmm0".into());
                        if f32 {
                            self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                            self.b.emit("sqrtss %xmm0, %xmm0".into());
                            self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                        } else {
                            self.b.emit("sqrtsd %xmm0, %xmm0".into());
                        }
                        self.b.emit("movq %xmm0, %rax".into());
                    }
                    Target::Aarch64 => {
                        self.b.emit("fmov d0, x0".into());
                        if f32 {
                            self.b.emit("fcvt s0, d0".into());
                            self.b.emit("fsqrt s0, s0".into());
                            self.b.emit("fcvt d0, s0".into());
                        } else {
                            self.b.emit("fsqrt d0, d0".into());
                        }
                        self.b.emit("fmov x0, d0".into());
                    }
                    Target::Arm => {
                        if f32 {
                            self.b.emit("vmov s0, r0".into());
                            self.b.emit("vsqrt.f32 s0, s0".into());
                            self.b.emit("vmov r0, s0".into());
                            self.b.emit("mov r1, #0".into());
                        } else {
                            self.b.emit("vmov d0, r0, r1".into());
                            self.b.emit("vsqrt.f64 d0, d0".into());
                            self.b.emit("vmov r0, r1, d0".into());
                        }
                    }
                    Target::RiscV64 => {
                        self.b.emit("fmv.d.x fa0, a0".into());
                        if f32 {
                            self.b.emit("fcvt.s.d fa0, fa0".into());
                            self.b.emit("fsqrt.s fa0, fa0".into());
                            self.b.emit("fcvt.d.s fa0, fa0".into());
                        } else {
                            self.b.emit("fsqrt.d fa0, fa0".into());
                        }
                        self.b.emit("fmv.x.d a0, fa0".into());
                    }
                    _ => {
                        // Fallback: leave value unchanged rather than crash on
                        // targets without a scalar sqrt path yet.
                    }
                }
                return;
            }
            if self.target == Target::X86_64 && !args.is_empty() {
                match nm.as_str() {
                    "__crusty_bswap32" => { self.eval(&args[0]); self.b.emit("bswapl %eax".into()); return; }
                    "__crusty_bswap64" => { self.eval(&args[0]); self.b.emit("bswapq %rax".into()); return; }
                    "__crusty_ctz32" => { self.eval(&args[0]); self.b.emit("bsfl %eax, %eax".into()); return; }
                    "__crusty_ctz64" => { self.eval(&args[0]); self.b.emit("bsfq %rax, %rax".into()); return; }
                    "__crusty_clz32" => { self.eval(&args[0]); self.b.emit("bsrl %eax, %eax".into()); self.b.emit("xorl $31, %eax".into()); return; }
                    "__crusty_clz64" => { self.eval(&args[0]); self.b.emit("bsrq %rax, %rax".into()); self.b.emit("xorq $63, %rax".into()); return; }
                    "__crusty_popcnt32" => { self.eval(&args[0]); self.b.emit("popcntl %eax, %eax".into()); return; }
                    "__crusty_popcnt64" => { self.eval(&args[0]); self.b.emit("popcntq %rax, %rax".into()); return; }
                    _ => {}
                }
            }
            if let Some(canon) = nm.strip_prefix("__crusty_ia32_") {
                let canon = canon.to_string();
                self.gen_ia32_call(&canon, args);
                return;
            }
        }
        let (ret, varargs, ptypes) = self.call_sig(callee);
        let mut types: Vec<Type> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                // Default promotions strip atomic (C11 6.5.2.2p7).
                let at = match self.parser.expr_type(a) {
                    Type::Atomic(inner) => (*inner).clone(),
                    t => t,
                };
                ptypes.get(i).cloned().unwrap_or_else(|| {
                    // Variadic argument: default argument promotions. Floats are
                    // represented as doubles internally, but must be *classified*
                    // as SSE for the ABI, so promote F32 to F64 here;
                    // _Decimal32 promotes to _Decimal64.
                    if matches!(at, Type::F32) { Type::F64 }
                    else if matches!(at, Type::Decimal32) { Type::Decimal64 }
                    else { at }
                })
            })
            .collect();
        // Declared parameter types are used for conversions, and -- for fixed
        // parameters -- kept as-is so caller and callee agree on the register
        // class / width (the compiler passes F32 in an integer register).
        let targets: Vec<Type> = types.clone();
        let sret = ret_buf.filter(|_| self.struct_return_mem(&ret));
        if sret.is_some() {
            types.insert(0, Type::Ptr(std::rc::Rc::new(ret.clone())));
        }
        // Arguments are passed one eightbyte per slot; a struct larger than a
        // slot occupies several consecutive slots (lower address = first).
        let mut lane_types: Vec<Arg> = Vec::new();
        let mut gid: u32 = 0;
        let sret_off = if sret.is_some() { 1 } else { 0 };
        for (ti, t) in types.iter().enumerate() {
            let n = self.arg_lanes(t);
            let mem = self.arg_is_mem(t);
            if n > 1 { gid += 1; }
            // RISC-V (LP64D): variadic FP arguments are passed by gp
            // position (bits in a-regs / stack), not in fa regs; only
            // fixed parameters use fa. Classify "..." FP lanes as int.
            let rv_vararg = varargs
                && matches!(self.target, Target::RiscV64 | Target::LoongArch64)
                && ti >= sret_off + ptypes.len();
            for k in 0..n {
                let lt = if self.is_f80(t) {
                    Type::I64
                } else if n == 1 && matches!(t, Type::Complex(el) if matches!(el.as_ref(), Type::F32)) && self.target == Target::X86_64 {
                    Type::F64
                } else if n > 1 {
                    self.lane_class(t, k)
                } else {
                    Self::single_lane_ty(t)
                };
                lane_types.push(Arg {
                    ty: if rv_vararg && matches!(lt, Type::F32 | Type::F64) {
                        Type::I64
                    } else {
                        lt
                    },
                    mem,
                    group: if n > 1 { gid } else { 0 },
                });
            }
        }
        let direct = if let Expr::Ident(sym) = callee {
            if matches!(self.parser.sym_ty(*sym), Type::Func { .. }) {
                Some(self.parser.syms[*sym].link_name().to_string())
            } else {
                None
            }
        } else {
            None
        };
        let direct_ok_name: Option<String> = if self.direct_call_ok(&direct, &sret, args, &targets) {
            direct.clone()
        } else {
            None
        };
        let fp_spills: Vec<(usize, usize)> = self.fp_syms.clone();
        let mut did_direct = false;
        if let Some(name) = &direct_ok_name {
            did_direct = true;
            // Pad computed here (not via backend call_pre, whose
            // reserved-stack entry the direct path would never pop).
            // All args are register args, so the stack share is zero.
            let r = (self.sp_off + self.align_base + 16) % 16;
            if r > 0 {
                self.b.emit(format!("subq ${}, %rsp", r));
            }
            self.sp_off += r;
            for i in [0usize, 1, 4, 5, 2, 3] {
                if i >= args.len() {
                    continue;
                }
                let arg = &args[i];
                let from = self.parser.expr_type(arg);
                self.eval(arg);
                let to = &targets[i];
                let numeric = |t: &Type| is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some();
                if from != *to && numeric(&from) && numeric(to) {
                    self.cast_conv(&from, to);
                }
                self.b.emit(format!("movq %rax, %{}", ["rdi", "rsi", "rdx", "rcx", "r8", "r9"][i]));
            }
            for (i, slot) in &fp_spills {
                self.b.freg_save(*i, *slot);
            }
            if varargs {
                self.b.emit("movb $0, %al".into());
            }
            self.b.emit(format!("call {}", name));
            if r > 0 {
                self.b.emit(format!("addq ${}, %rsp", r));
            }
            self.sp_off -= r;
        }
        if !did_direct {
        if direct.is_none() {
            self.eval(callee);
            self.push();
        }
        let r = self.b.call_pre(&lane_types, self.sp_off, varargs, direct.is_none());
        self.sp_off += r;
        if let Some(buf) = sret {
            if let Some(slot) = self.parser.syms[buf].slot {
                self.b.local_addr(slot);
                self.push();
            }
        }
        for (i, arg) in args.iter().enumerate() {
            let _sp_before_arg = self.sp_off;
            let from = self.parser.expr_type(arg);
            if self.is_f80(&targets[i]) {
                if let Expr::StmtExpr { stmts, value } = arg {
                    self.gen_materialized_stmts(stmts);
                    self.eval(value);
                } else {
                    self.eval(arg);
                }
                if !matches!(from, Type::F80) {
                    self.cast_conv(&from, &targets[i]);
                }
                self.b.f80_arg_push();
                continue;
            }
            if matches!(targets[i], Type::Vector(..)) && self.type_size(&targets[i]) == 16 && self.target == Target::X86_64 {
                if let Expr::StmtExpr { stmts, value } = arg {
                    self.gen_materialized_stmts(stmts);
                    self.eval(value);
                } else {
                    self.eval(arg);
                }
                self.b.emit("subq $16, %rsp".into());
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.sp_off += 16;
                continue;
            }
            if matches!(targets[i], Type::Vector(..)) && self.type_size(&targets[i]) == 16 && self.target == Target::Aarch64 {
                if let Expr::StmtExpr { stmts, value } = arg {
                    self.gen_materialized_stmts(stmts);
                    self.eval(value);
                } else {
                    self.eval(arg);
                }
                self.b.emit("str q0, [sp, #-16]!".into());
                self.sp_off += 16;
                continue;
            }
            if matches!(targets[i], Type::Decimal128) && self.target == Target::Aarch64 {
                // One 16-byte NEON slot: load the temp, store as one slot.
                if let Expr::StmtExpr { stmts, value } = arg {
                    self.gen_materialized_stmts(stmts);
                    self.eval(value);
                } else {
                    self.eval_wide_typed_m(arg, &targets[i]);
                }
                self.b.emit("ldr q0, [x0]".into());
                self.b.emit("str q0, [sp, #-16]!".into());
                self.sp_off += 16;
                continue;
            }
            let cx_elem_opt = match &targets[i] {
                Type::Complex(el) => Some(el.as_ref().clone()),
                t if is_wide_type(t) => Some(Type::I64),
                _ => None,
            };
            if let Some(elem) = cx_elem_opt {
                // Materialized temp variable (parser): load halves
                // straight from its slot — no stack temp interleaved
                // with the outgoing argument slots.
                if let Expr::StmtExpr { stmts, value } = arg {
                    if let Expr::Ident(sym) = value.as_ref() {
                        if *self.parser.sym_ty(*sym) != targets[i] {
                            // Temp element type differs from the parameter
                            // type: fall through to the converting path.
                        } else {
                        self.gen_materialized_stmts(stmts);
                        let slot = self.sym_slot(*sym);
                        if self.is_f80(&elem) {
                            // Each x87 part is pushed as a 16-byte stack
                            // slot (SysV memory class for long double).
                            let esz = self.type_size(&elem);
                            for off in [0usize, esz] {
                                self.b.local_addr(slot);
                                if off > 0 { self.b.add_const(off); }
                                self.b.f80_copy_to_temp();
                                self.sp_off += 16;
                                self.b.f80_arg_push();
                            }
                        } else if matches!(elem, Type::F32) && self.target == Target::X86_64 {
                            self.b.local_addr(slot);
                            self.b.load_ind(&Type::F32);
                            self.b.emit("movq %rax, %xmm1".into());
                            self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                            self.b.local_addr(slot);
                            self.b.add_const(4);
                            self.b.load_ind(&Type::F32);
                            self.b.emit("movq %rax, %xmm2".into());
                            self.b.emit("cvtsd2ss %xmm2, %xmm2".into());
                            self.b.emit("unpcklps %xmm2, %xmm1".into());
                            self.b.emit("movq %xmm1, %rax".into());
                            self.push();
                        } else {
                            let esz = self.type_size(&elem);
                            // _Decimal128 on x86_64 is one 16-byte SSE lane:
                            // push hi first so movups reads [lo][hi].
                            let offs: [usize; 2] = if matches!(targets[i], Type::Decimal128) && self.target == Target::X86_64 {
                                [esz, 0]
                            } else {
                                [0, esz]
                            };
                            for off in offs {
                                self.b.local_addr(slot);
                                if off > 0 { self.b.add_const(off); }
                                self.b.load_ind(&elem);
                                self.push();
                            }
                        }
                        continue;
                        }
                    }
                }
                if matches!(elem, Type::F32) && self.target == Target::X86_64 {
                    // SysV packs float complex into one %xmm register.
                    let sp_before = self.sp_off;
                    self.eval_cx_typed(arg, &targets[i]);
                    self.push();
                    self.b.peek();
                    self.b.load_ind(&Type::F32);
                    self.b.emit("movq %rax, %xmm1".into());
                    self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                    self.b.peek();
                    self.b.add_const(4);
                    self.b.load_ind(&Type::F32);
                    self.b.emit("movq %rax, %xmm2".into());
                    self.b.emit("cvtsd2ss %xmm2, %xmm2".into());
                    self.b.emit("unpcklps %xmm2, %xmm1".into());
                    self.b.emit("movq %xmm1, %rax".into());
                    self.pop_second();
                    self.push();
                    let dist = self.sp_off - sp_before - self.b.slot();
                    self.cx_slide_down(self.b.slot(), dist);
                } else if is_wide_type(&targets[i]) {
                    let sp_before = self.sp_off;
                    let mark = self.eval_wide_typed_m(arg, &targets[i]);
                    let offs: [usize; 2] = if matches!(targets[i], Type::Decimal128) && self.target == Target::X86_64 {
                        [8, 0]
                    } else {
                        [0, 8]
                    };
                    for off in offs {
                        self.cx_load_part(mark, off, &Type::I64);
                        self.push();
                    }
                    let dist = self.sp_off - sp_before - 2 * self.b.slot();
                    if dist > 0 { self.cx_slide_down(2 * self.b.slot(), dist); }
                } else if self.is_f80(&elem) {
                    let sp_before = self.sp_off;
                    let mark = self.eval_cx_typed(arg, &targets[i]);
                    let esz = self.type_size(&elem);
                    for off in [0usize, esz] {
                        self.cx_load_part(mark, off, &elem);
                        self.b.f80_arg_push();
                    }
                    let dist = self.sp_off - sp_before - 32;
                    if dist > 0 { self.cx_slide_down(32, dist); }
                } else {
                    let sp_before = self.sp_off;
                    let mark = self.eval_cx_typed(arg, &targets[i]);
                    let esz = self.type_size(&elem);
                    for off in [0usize, esz] {
                        self.cx_load_part(mark, off, &elem);
                        self.push();
                    }
                    let dist = self.sp_off - sp_before - 2 * self.b.slot();
                    self.cx_slide_down(2 * self.b.slot(), dist);
                }
                continue;
            }
            if self.struct_lanes(&targets[i]) > 1 {
                // Pass the struct by value: copy each eightbyte into its own
                // outgoing slot. Parameter copies in the callee land at the
                // same offsets, so member addresses stay correct.
                self.eval_lvalue(arg);
                if self.target == Target::X86 {
                    self.b.emit("mov esi, eax".into());
                    for k in 0..self.struct_lanes(&targets[i]) {
                        self.b.emit(format!("mov eax, [esi+{}]", 8 * k));
                        self.b.emit(format!("mov edx, [esi+{}]", 8 * k + 4));
                        self.push();
                    }
                } else if self.target == Target::RiscV64 {
                    self.b.emit("mv t0, a0".into());
                    for k in 0..self.struct_lanes(&targets[i]) {
                        self.b.emit(format!("ld a0, {}(t0)", 8 * k));
                        self.push();
                    }
                } else if self.target == Target::LoongArch64 {
                    self.b.emit("move $t0, $a0".into());
                    for k in 0..self.struct_lanes(&targets[i]) {
                        self.b.emit(format!("ld.d $a0, $t0, {}", 8 * k));
                        self.push();
                    }
                } else if self.target == Target::Ppc64 {
                    self.b.emit("mr 12, 3".into());
                    for k in 0..self.struct_lanes(&targets[i]) {
                        self.b.emit(format!("ld 3, {}(12)", 8 * k));
                        self.push();
                    }
                } else {
                    self.b.emit("movq %rax, %r10".into());
                    for k in 0..self.struct_lanes(&targets[i]) {
                        self.b.emit(format!("movq {}(%r10), %rax", 8 * k));
                        self.push();
                    }
                }
                continue;
            }
            if let Expr::StmtExpr { stmts, value } = arg {
                self.gen_materialized_stmts(stmts);
                self.eval(value);
            } else {
                self.eval(arg);
            }
            let to = &targets[i];
            let numeric = |t: &Type| is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some();
            if from != *to && numeric(&from) && numeric(to) {
                self.cast_conv(&from, to);
            }
            if matches!(to, Type::F32) && self.target == Target::X86_64 {
                // SysV passes float packed in the low half of an %xmm
                // register; our internal form is double bits in acc.
                self.b.emit("movq %rax, %xmm1".into());
                self.b.emit("cvtsd2ss %xmm1, %xmm1".into());
                self.b.emit("movd %xmm1, %eax".into());
            }
            if matches!(to, Type::F32) && self.target == Target::Aarch64 {
                // AAPCS64 passes float in an s register; our internal
                // form is double bits in acc.
                self.b.emit("fmov d0, x0".into());
                self.b.emit("fcvt s0, d0".into());
                self.b.emit("fmov w0, s0".into());
            }
            if matches!(to, Type::F32) && self.target == Target::RiscV64 {
                self.b.emit("fmv.d.x fa0, a0".into());
                self.b.emit("fcvt.s.d fa0, fa0".into());
                self.b.emit("fmv.x.d a0, fa0".into());
            }
            if matches!(to, Type::F32) && self.target == Target::LoongArch64 {
                self.b.emit("movgr2fr.d $fa0, $a0".into());
                self.b.emit("fcvt.s.d $fa0, $fa0".into());
                self.b.emit("movfr2gr.d $a0, $fa0".into());
            }
            if matches!(to, Type::F32) && self.target == Target::Ppc64 {
                self.b.emit("mtfprd 1, 3".into());
                self.b.emit("frsp 1, 1".into());
                self.b.emit("mffprd 3, 1".into());
            }
            self.push();
            // Temps leaked while evaluating this argument (complex/F80
            // subexpressions) sit between it and the previous outgoing
            // slots; copy those slots down over the temps so call_direct
            // sees contiguous argument slots.
        }
        // Bytes actually pushed for the lanes (_Decimal128 is one
        // 16-byte lane on x86_64/AArch64, two 8-byte lanes elsewhere).
        let n_pushed: usize = lane_types.iter().map(|a| {
            if (matches!(a.ty, Type::Decimal128) || matches!(a.ty, Type::Vector(..))) && self.arg_lanes(&a.ty) == 1 { 16 } else { self.b.slot() }
        }).sum();
        // XMM regs are caller-saved; spill/reload allocated `double`s and const regs.
        for (i, slot) in &fp_spills {
            self.b.freg_save(*i, *slot);
        }
        self.b.fconst_save();
        if let Some(name) = direct {
            self.b.call_direct(&name, &lane_types, varargs);
            self.sp_off -= r + n_pushed;
        } else {
            self.b.call_indirect(&lane_types, varargs);
            self.sp_off -= r + n_pushed + self.b.slot();
        }
        }
        self.b.fconst_restore();
        for (i, slot) in &fp_spills {
            self.b.freg_restore(*i, *slot);
        }
        self.b.after_call(&ret);
        // Foreign callees only guarantee the low bits of a narrow
        // integer return (upper accumulator bits are undefined), so
        // extend to the canonical form — otherwise signed compares on
        // negative results break (e.g. `wait(&st) > 0` spins forever
        // when wait() returns -1 in %eax with zeroed upper bits).
        match &ret {
            Type::Bool => self.cast_conv(&ret, &Type::U8),
            Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32 => {
                self.cast_conv(&ret, &ret)
            }
            _ => {}
        }
        if self.is_f80(&ret) {
            self.sp_off += 16;
        }
        if matches!(ret, Type::Complex(_)) {
            // AArch64 backend materializes a 16-byte temp for float/double
            // complex (32 for long double complex, parts are 16 bytes).
            self.sp_off += if self.target == Target::Aarch64 {
                if matches!(&ret, Type::Complex(el) if matches!(el.as_ref(), Type::F80)) { 32 } else { 16 }
            } else { self.type_size(&ret) };
        }
        if is_wide_type(&ret) {
            self.sp_off += 2 * self.b.slot();
        }
        if matches!(ret, Type::Struct { .. }) && !self.struct_return_mem(&ret) {
            // Register-returned struct: materialize the register lanes
            // into a stack temp so acc = its address (like complex).
            // Single-lane (<=8 byte) structs need this too: the packed
            // register value is not an address.
            let lanes = (self.type_size(&ret) + 7) / 8;
            match self.target {
                Target::X86_64 => {
                    // Return INTEGER lanes arrive in %rax/%rdx. Capture via
                    // the %r10 scratch: moving %rdx into %rax first would
                    // clobber lane 0 before it is pushed.
                    const INTREGS: [&str; 2] = ["rax", "rdx"];
                    let mut insns: Vec<String> = vec![];
                    let (mut si, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            insns.push(format!("movq %xmm{}, %r10", si));
                            si += 1;
                        } else {
                            insns.push(format!("movq %{}, %r10", INTREGS[ic]));
                            ic += 1;
                        }
                    }
                    for ins in insns.iter().rev() {
                        self.b.emit(ins.clone());
                        self.b.emit("pushq %r10".into());
                        self.sp_off += self.b.slot();
                    }
                    self.b.emit("leaq (%rsp), %rax".into());
                }
                Target::Aarch64 => {
                    // Packed layout: lane k at byte offset 8*k, matching
                    // struct field loads (which use byte offsets).
                    self.b.emit(format!("sub sp, sp, #{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("str d{}, [sp, #{}]", dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("str x{}, [sp, #{}]", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mov x0, sp".into());
                }
                Target::Arm => {
                    if lanes == 2 {
                        self.b.emit("strd r2, r3, [sp, #-8]!".into());
                    }
                    self.b.emit("strd r0, r1, [sp, #-8]!".into());
                    self.sp_off += lanes * 8;
                    self.b.emit("mov r0, sp".into());
                }
                Target::X86 => {
                    self.push();
                    if lanes == 2 {
                        self.push();
                    }
                    self.b.emit("mov eax, esp".into());
                }
                Target::RiscV64 => {
                    self.b.emit(format!("addi sp, sp, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("fsd f{}, {}(sp)", dc + 10, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("sd a{}, {}(sp)", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mv a0, sp".into());
                }
                Target::LoongArch64 => {
                    self.b.emit(format!("addi.d $sp, $sp, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("fst.d $fa{}, $sp, {}", dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("st.d $a{}, $sp, {}", ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("move $a0, $sp".into());
                }
                Target::Ppc64 => {
                    self.b.emit(format!("addi 1, 1, -{}", 16 * lanes));
                    self.sp_off += 16 * lanes;
                    let (mut dc, mut ic) = (0usize, 0usize);
                    for k in 0..lanes {
                        if self.chunk_float_ty(&ret, k).is_some() {
                            self.b.emit(format!("stfd {}, {}(1)", 1 + dc, 8 * k));
                            dc += 1;
                        } else {
                            self.b.emit(format!("std {}, {}(1)", 3 + ic, 8 * k));
                            ic += 1;
                        }
                    }
                    self.b.emit("mr 3, 1".into());
                }
            }
        }
        if let Some(buf) = sret {
            if let Some(slot) = self.parser.syms[buf].slot {
                self.b.local_addr(slot);
            }
        }
    }

    /// Base of an index expression: arrays decay to their address,
    /// pointers are dereferenced to the stored pointer value.
    fn eval_index_base(&mut self, base: &Expr) {
        match self.parser.expr_type(base) {
            Type::Array(..) | Type::Vla(..) | Type::Vector(..) => self.eval_lvalue(base),
            _ => self.eval(base),
        }
    }

    // ---------- lvalues: address lands in the accumulator ----------
    fn eval_lvalue(&mut self, e: &Expr) {
        match e {
            Expr::WStr(s, kind) => {
                let label = self.gen_wstr(s, *kind);
                self.b.str_addr(&label);
            }
            Expr::Ident(sym) => {
                let s = &self.parser.syms[*sym];
                if s.is_func {
                    let name = s.link_name().to_string();
                    self.b.func_addr(&name);
                } else if let Some(slot) = s.slot {
                    if s.is_vla {
                        self.b.local_load(slot);
                    } else if let Some(a) = s.align {
                        self.b.local_addr_aligned(slot, a);
                    } else {
                        self.b.local_addr(slot);
                    }
                } else if s.tls {
                    self.b.tls_addr(&s.link_name().to_string());
                } else {
                    let name = s.link_name().to_string();
                    self.emit_global_addr(*sym, &name);
                }
            }
            Expr::Index(base, idx) => {
                self.eval_index_base(base);
                self.push();
                self.eval(idx);
                let elem = match self.parser.expr_type(base) {
                    Type::Array(e, _) | Type::Vla(e, _) => e.as_ref().clone(),
                    Type::Vector(e, _) => e.as_ref().clone(),
                    Type::Ptr(e) => e.as_ref().clone(),
                    other => other,
                };
                if crate::ast::type_has_vla(&elem) {
                    self.push();
                    self.emit_type_size(&elem);
                    self.pop_second();
                    self.b.binop(BinOp::Mul, false, &Type::I64);
                    self.pop_second();
                    self.b.add_scaled(1);
                } else {
                    self.pop_second();
                    self.b.add_scaled(self.type_size(&elem));
                }
            }
            Expr::Field(base, name) => {
                self.eval_lvalue(base);
                let off = self.parser.field_offset(&self.parser.expr_type(base), name);
                self.b.add_const(off);
            }
            Expr::PtrField(base, name) => {
                self.eval(base);
                let off = self.parser.field_offset(&self.parser.expr_type(base), name);
                self.b.add_const(off);
            }
            Expr::UnaryOp(UnOp::Deref, inner) => self.eval(inner),
            Expr::Cast(_, inner) if is_big_vec(&self.parser.expr_type(e)) => {
                let from = self.parser.expr_type(inner);
                let to = self.parser.expr_type(e);
                self.eval_lvalue(inner);
                self.cast_conv(&from, &to);
            }
            Expr::Qual(_, inner) => self.eval_lvalue(inner),
            Expr::ComplexPart { imag, e: inner } => {
                // Address of a complex part: base address plus the part
                // offset (makes `__real__ z op= v`, `&__imag__ z`, and
                // part inc/dec work through the generic lvalue paths).
                self.eval_lvalue(inner);
                if *imag {
                    let ity = self.parser.expr_type(inner);
                    let elem = self.cx_elem(&ity);
                    self.b.add_const(self.type_size(&elem));
                }
            }
            Expr::CompoundLit { sym, entries } => {
                if !self.parser.syms[*sym].is_global {
                    let init = Expr::InitList(entries.clone());
                    self.emit_local_init(*sym, &init);
                }
                self.compound_lit_addr(*sym);
            }
            Expr::Cond(c, a, b) => {
                // A conditional yielding an aggregate: both branches must
                // produce an address, not the first eightbytes of a value.
                let els = self.new_label("else");
                let end = self.new_label("condend");
                self.eval_cond(c);
                self.b.jump_if_zero(&els);
                self.eval_lvalue(a);
                self.b.jmp(&end);
                self.b.label(&els);
                self.eval_lvalue(b);
                self.b.label(&end);
            }
            Expr::StmtExpr { stmts, value } => {
                self.gen_materialized_stmts(stmts);
                self.eval_lvalue(value);
            }
            other => {
                if std::env::var_os("CRUSTY_DEBUG").is_some() {
                    let d = format!("{:?}", other);
                    let mut extra = String::new();
                    if let Expr::IncDec { e, .. } = other {
                        if let Expr::Ident(s) = &**e {
                            extra = format!(" ident={} ty={:?}", self.parser.syms[*s].name, self.parser.syms[*s].ty);
                        }
                    }
                    eprintln!("eval_lvalue fallback:{} {}", extra, &d[..d.len().min(200)]);
                }
                self.eval(other)
            }
        }
    }
}

fn stmts_have_loop(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_has_loop)
}

fn stmt_has_break_continue(s: &Stmt) -> bool {
    match s {
        Stmt::Break | Stmt::Continue | Stmt::Goto { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_break_continue),
        Stmt::If { then, els, .. } => {
            stmt_has_break_continue(then) || els.as_ref().map_or(false, |e| stmt_has_break_continue(e))
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => stmt_has_break_continue(body),
        Stmt::For { init, body, .. } => {
            init.as_ref().map_or(false, |i| stmt_has_break_continue(i)) || stmt_has_break_continue(body)
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_break_continue(&c.body)),
        Stmt::Label { body, .. } => stmt_has_break_continue(body),
        _ => false,
    }
}

fn stmt_assigns_sym(s: &Stmt, iv: SymId) -> bool {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(|x| stmt_assigns_sym(x, iv)),
        Stmt::Decl(vars) => vars
            .iter()
            .any(|v| v.init.as_ref().map_or(false, |e| expr_assigns_sym(e, iv))),
        Stmt::Expr(e) => expr_assigns_sym(e, iv),
        Stmt::If { cond, then, els } => {
            expr_assigns_sym(cond, iv)
                || stmt_assigns_sym(then, iv)
                || els.as_ref().map_or(false, |e| stmt_assigns_sym(e, iv))
        }
        Stmt::While { cond, body } => expr_assigns_sym(cond, iv) || stmt_assigns_sym(body, iv),
        Stmt::DoWhile { body, cond } => stmt_assigns_sym(body, iv) || expr_assigns_sym(cond, iv),
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |i| stmt_assigns_sym(i, iv))
                || cond.as_ref().map_or(false, |c| expr_assigns_sym(c, iv))
                || step.as_ref().map_or(false, |s| expr_assigns_sym(s, iv))
                || stmt_assigns_sym(body, iv)
        }
        Stmt::Switch { tag, cases } => {
            expr_assigns_sym(tag, iv)
                || cases
                    .iter()
                    .any(|c| c.exprs.iter().any(|e| expr_assigns_sym(e, iv)) || stmt_assigns_sym(&c.body, iv))
        }
        Stmt::Return(e) => e.as_ref().map_or(false, |x| expr_assigns_sym(x, iv)),
        Stmt::Label { body, .. } => stmt_assigns_sym(body, iv),
        Stmt::Vla { size, .. } => expr_assigns_sym(size, iv),
        _ => false,
    }
}

fn expr_assigns_sym(e: &Expr, iv: SymId) -> bool {
    match e {
        Expr::Assign(_, lhs, rhs) => {
            matches!(&**lhs, Expr::Ident(s) if *s == iv) || expr_assigns_sym(lhs, iv) || expr_assigns_sym(rhs, iv)
        }
        Expr::IncDec { e, .. } => {
            matches!(&**e, Expr::Ident(s) if *s == iv) || expr_assigns_sym(e, iv)
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            matches!(&**inner, Expr::Ident(s) if *s == iv) || expr_assigns_sym(inner, iv)
        }
        Expr::BinOp(_, a, b) => expr_assigns_sym(a, iv) || expr_assigns_sym(b, iv),
        Expr::UnaryOp(_, a) => expr_assigns_sym(a, iv),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_assigns_sym(a, iv),
        Expr::Cond(a, b, c) => expr_assigns_sym(a, iv) || expr_assigns_sym(b, iv) || expr_assigns_sym(c, iv),
        Expr::Call { callee, args, .. } => {
            expr_assigns_sym(callee, iv) || args.iter().any(|a| expr_assigns_sym(a, iv))
        }
        Expr::Index(a, b) => expr_assigns_sym(a, iv) || expr_assigns_sym(b, iv),
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_assigns_sym(a, iv),
        Expr::Comma(v) => v.iter().any(|x| expr_assigns_sym(x, iv)),
        Expr::InitList(es) => es.iter().any(|en| expr_assigns_sym(&en.value, iv)),
        Expr::CompoundLit { entries, .. } => entries.iter().any(|en| expr_assigns_sym(&en.value, iv)),
        Expr::Sizeof { e, .. } => e.as_ref().map_or(false, |x| expr_assigns_sym(x, iv)),
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|s| stmt_assigns_sym(s, iv)) || expr_assigns_sym(value, iv)
        }
        Expr::ComplexLit { re, im, .. } => expr_assigns_sym(re, iv) || expr_assigns_sym(im, iv),
        Expr::ComplexPart { e, .. } => expr_assigns_sym(e, iv),
        Expr::AtomicOp { ptr, val, expected, .. } => {
            expr_assigns_sym(ptr, iv)
                || val.as_ref().map_or(false, |x| expr_assigns_sym(x, iv))
                || expected.as_ref().map_or(false, |x| expr_assigns_sym(x, iv))
        }
        Expr::VaArg(ap, _) => expr_assigns_sym(ap, iv),
        _ => false,
    }
}

fn stmt_has_frameless_blocker_stmts(stmts: &[Stmt], syms: &[crate::ast::Sym]) -> bool {
    stmts.iter().any(|s| stmt_has_frameless_blocker(s, syms))
}

fn stmt_has_frameless_blocker(s: &Stmt, syms: &[crate::ast::Sym]) -> bool {
    match s {
        Stmt::InlineAsm(_) | Stmt::InlineAsmExt { .. } | Stmt::Vla { .. } | Stmt::VlaScope { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) => stmt_has_frameless_blocker_stmts(v, syms),
        Stmt::Decl(vars) => vars
            .iter()
            .any(|v| v.init.as_ref().map_or(false, |e| expr_has_alloca_call(e, syms))),
        Stmt::Expr(e) => expr_has_alloca_call(e, syms),
        Stmt::If { cond, then, els } => {
            expr_has_alloca_call(cond, syms)
                || stmt_has_frameless_blocker(then, syms)
                || els.as_ref().map_or(false, |e| stmt_has_frameless_blocker(e, syms))
        }
        Stmt::While { cond, body } => expr_has_alloca_call(cond, syms) || stmt_has_frameless_blocker(body, syms),
        Stmt::DoWhile { body, cond } => stmt_has_frameless_blocker(body, syms) || expr_has_alloca_call(cond, syms),
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |i| stmt_has_frameless_blocker(i, syms))
                || cond.as_ref().map_or(false, |c| expr_has_alloca_call(c, syms))
                || step.as_ref().map_or(false, |s| expr_has_alloca_call(s, syms))
                || stmt_has_frameless_blocker(body, syms)
        }
        Stmt::Switch { tag, cases } => {
            expr_has_alloca_call(tag, syms)
                || cases.iter().any(|c| {
                    c.exprs.iter().any(|e| expr_has_alloca_call(e, syms))
                        || stmt_has_frameless_blocker(&c.body, syms)
                })
        }
        Stmt::Return(e) => e.as_ref().map_or(false, |x| expr_has_alloca_call(x, syms)),
        Stmt::Label { body, .. } => stmt_has_frameless_blocker(body, syms),
        _ => false,
    }
}

fn expr_has_alloca_call(e: &Expr, syms: &[crate::ast::Sym]) -> bool {
    match e {
        Expr::Call { callee, args, .. } => {
            matches!(callee.as_ref(), Expr::Ident(s) if matches!(syms[*s].name.as_str(), "alloca" | "__builtin_alloca" | "__builtin_alloca_with_align"))
                || expr_has_alloca_call(callee, syms)
                || args.iter().any(|a| expr_has_alloca_call(a, syms))
        }
        Expr::BinOp(_, a, b) => expr_has_alloca_call(a, syms) || expr_has_alloca_call(b, syms),
        Expr::UnaryOp(_, a) => expr_has_alloca_call(a, syms),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_has_alloca_call(a, syms),
        Expr::Cond(a, b, c) => {
            expr_has_alloca_call(a, syms) || expr_has_alloca_call(b, syms) || expr_has_alloca_call(c, syms)
        }
        Expr::Assign(_, a, b) => expr_has_alloca_call(a, syms) || expr_has_alloca_call(b, syms),
        Expr::IncDec { e, .. } => expr_has_alloca_call(e, syms),
        Expr::Index(a, b) => expr_has_alloca_call(a, syms) || expr_has_alloca_call(b, syms),
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_has_alloca_call(a, syms),
        Expr::Comma(v) => v.iter().any(|x| expr_has_alloca_call(x, syms)),
        Expr::InitList(es) => es.iter().any(|en| expr_has_alloca_call(&en.value, syms)),
        Expr::CompoundLit { entries, .. } => entries.iter().any(|en| expr_has_alloca_call(&en.value, syms)),
        Expr::Sizeof { e, .. } => e.as_ref().map_or(false, |x| expr_has_alloca_call(x, syms)),
        Expr::StmtExpr { stmts, value } => {
            stmt_has_frameless_blocker_stmts(stmts, syms) || expr_has_alloca_call(value, syms)
        }
        Expr::ComplexLit { re, im, .. } => expr_has_alloca_call(re, syms) || expr_has_alloca_call(im, syms),
        Expr::ComplexPart { e, .. } => expr_has_alloca_call(e, syms),
        Expr::AtomicOp { ptr, val, expected, .. } => {
            expr_has_alloca_call(ptr, syms)
                || val.as_ref().map_or(false, |x| expr_has_alloca_call(x, syms))
                || expected.as_ref().map_or(false, |x| expr_has_alloca_call(x, syms))
        }
        Expr::VaArg(ap, _) => expr_has_alloca_call(ap, syms),
        _ => false,
    }
}

fn stmt_has_label(s: &Stmt) -> bool {
    match s {
        Stmt::Label { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(stmt_has_label),
        Stmt::If { then, els, .. } => stmt_has_label(then) || els.as_ref().map_or(false, |e| stmt_has_label(e)),
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => stmt_has_label(body),
        Stmt::For { init, body, .. } => {
            init.as_ref().map_or(false, |i| stmt_has_label(i)) || stmt_has_label(body)
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_label(&c.body)),
        _ => false,
    }
}

fn collect_fp_consts_stmt(s: &Stmt, out: &mut Vec<u64>) {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().for_each(|x| collect_fp_consts_stmt(x, out)),
        Stmt::Decl(vars) => vars.iter().for_each(|v| {
            if let Some(i) = &v.init {
                collect_fp_consts_expr(i, out);
            }
        }),
        Stmt::Expr(e) => collect_fp_consts_expr(e, out),
        Stmt::If { cond, then, els } => {
            collect_fp_consts_expr(cond, out);
            collect_fp_consts_stmt(then, out);
            if let Some(e) = els {
                collect_fp_consts_stmt(e, out);
            }
        }
        Stmt::While { cond, body } => {
            collect_fp_consts_expr(cond, out);
            collect_fp_consts_stmt(body, out);
        }
        Stmt::DoWhile { body, cond } => {
            collect_fp_consts_stmt(body, out);
            collect_fp_consts_expr(cond, out);
        }
        Stmt::For { init, cond, step, body } => {
            if let Some(i) = init {
                collect_fp_consts_stmt(i, out);
            }
            if let Some(c) = cond {
                collect_fp_consts_expr(c, out);
            }
            if let Some(st) = step {
                collect_fp_consts_expr(st, out);
            }
            collect_fp_consts_stmt(body, out);
        }
        Stmt::Switch { tag, cases } => {
            collect_fp_consts_expr(tag, out);
            for c in cases {
                c.exprs.iter().for_each(|e| collect_fp_consts_expr(e, out));
                collect_fp_consts_stmt(&c.body, out);
            }
        }
        Stmt::Return(e) => {
            if let Some(x) = e {
                collect_fp_consts_expr(x, out);
            }
        }
        Stmt::Label { body, .. } => collect_fp_consts_stmt(body, out),
        Stmt::Vla { size, .. } => collect_fp_consts_expr(size, out),
        _ => {}
    }
}

fn collect_fp_consts_expr(e: &Expr, out: &mut Vec<u64>) {
    match e {
        Expr::Float(f) => {
            let b = f.to_bits();
            if !out.contains(&b) {
                out.push(b);
            }
        }
        Expr::BinOp(_, a, b) => {
            collect_fp_consts_expr(a, out);
            collect_fp_consts_expr(b, out);
        }
        Expr::UnaryOp(_, a) => collect_fp_consts_expr(a, out),
        Expr::Cast(_, a) | Expr::Qual(_, a) => collect_fp_consts_expr(a, out),
        Expr::Cond(a, b, c) => {
            collect_fp_consts_expr(a, out);
            collect_fp_consts_expr(b, out);
            collect_fp_consts_expr(c, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_fp_consts_expr(callee, out);
            args.iter().for_each(|a| collect_fp_consts_expr(a, out));
        }
        Expr::Assign(_, a, b) => {
            collect_fp_consts_expr(a, out);
            collect_fp_consts_expr(b, out);
        }
        Expr::IncDec { e, .. } => collect_fp_consts_expr(e, out),
        Expr::Index(a, b) => {
            collect_fp_consts_expr(a, out);
            collect_fp_consts_expr(b, out);
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => collect_fp_consts_expr(a, out),
        Expr::Comma(v) => v.iter().for_each(|x| collect_fp_consts_expr(x, out)),
        Expr::InitList(es) => es.iter().for_each(|en| collect_fp_consts_expr(&en.value, out)),
        Expr::CompoundLit { entries, .. } => {
            entries.iter().for_each(|en| collect_fp_consts_expr(&en.value, out))
        }
        Expr::Sizeof { e, .. } => {
            if let Some(x) = e {
                collect_fp_consts_expr(x, out);
            }
        }
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().for_each(|s| collect_fp_consts_stmt(s, out));
            collect_fp_consts_expr(value, out);
        }
        Expr::ComplexLit { re, im, .. } => {
            collect_fp_consts_expr(re, out);
            collect_fp_consts_expr(im, out);
        }
        Expr::ComplexPart { e, .. } => collect_fp_consts_expr(e, out),
        Expr::AtomicOp { ptr, val, expected, .. } => {
            collect_fp_consts_expr(ptr, out);
            if let Some(v) = val {
                collect_fp_consts_expr(v, out);
            }
            if let Some(v) = expected {
                collect_fp_consts_expr(v, out);
            }
        }
        Expr::VaArg(ap, _) => collect_fp_consts_expr(ap, out),
        _ => {}
    }
}

fn stmts_have_call(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_has_call)
}

fn stmt_has_call(s: &Stmt) -> bool {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => stmts_have_call(v),
        Stmt::Decl(vars) => vars.iter().any(|v| v.init.as_ref().map_or(false, expr_has_call)),
        Stmt::Expr(e) => expr_has_call(e),
        Stmt::If { cond, then, els } => {
            expr_has_call(cond) || stmt_has_call(then) || els.as_ref().map_or(false, |e| stmt_has_call(e))
        }
        Stmt::While { cond, body } => expr_has_call(cond) || stmt_has_call(body),
        Stmt::DoWhile { body, cond } => stmt_has_call(body) || expr_has_call(cond),
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |i| stmt_has_call(i))
                || cond.as_ref().map_or(false, expr_has_call)
                || step.as_ref().map_or(false, expr_has_call)
                || stmt_has_call(body)
        }
        Stmt::Switch { tag, cases } => {
            expr_has_call(tag)
                || cases.iter().any(|c| c.exprs.iter().any(expr_has_call) || stmt_has_call(&c.body))
        }
        Stmt::Return(e) => e.as_ref().map_or(false, expr_has_call),
        Stmt::Label { body, .. } => stmt_has_call(body),
        Stmt::Vla { size, .. } => expr_has_call(size),
        _ => false,
    }
}

fn expr_has_call(e: &Expr) -> bool {
    match e {
        Expr::Call { .. } => true,
        Expr::BinOp(_, a, b) => expr_has_call(a) || expr_has_call(b),
        Expr::UnaryOp(_, a) => expr_has_call(a),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_has_call(a),
        Expr::Cond(a, b, c) => expr_has_call(a) || expr_has_call(b) || expr_has_call(c),
        Expr::Assign(_, a, b) => expr_has_call(a) || expr_has_call(b),
        Expr::IncDec { e, .. } => expr_has_call(e),
        Expr::Index(a, b) => expr_has_call(a) || expr_has_call(b),
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_has_call(a),
        Expr::Comma(v) => v.iter().any(expr_has_call),
        Expr::InitList(es) => es.iter().any(|en| expr_has_call(&en.value)),
        Expr::CompoundLit { entries, .. } => entries.iter().any(|en| expr_has_call(&en.value)),
        Expr::StmtExpr { stmts, value } => stmts_have_call(stmts) || expr_has_call(value),
        Expr::Sizeof { e, .. } => e.as_ref().map_or(false, |x| expr_has_call(x)),
        Expr::ComplexLit { re, im, .. } => expr_has_call(re) || expr_has_call(im),
        Expr::ComplexPart { e, .. } => expr_has_call(e),
        _ => false,
    }
}

fn stmt_has_loop(s: &Stmt) -> bool {
    match s {
        Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => stmts_have_loop(v),
        Stmt::If { then, els, .. } => {
            stmt_has_loop(then) || els.as_ref().map_or(false, |e| stmt_has_loop(e))
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_loop(&c.body)),
        _ => false,
    }
}

fn collect_decls(s: &Stmt, out: &mut Vec<SymId>) {
    match s {
        Stmt::Decl(vars) => out.extend(vars.iter().map(|v| v.sym)),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for s in v {
                collect_decls(s, out);
            }
        }
        Stmt::If { then, els, .. } => {
            collect_decls(then, out);
            if let Some(e) = els {
                collect_decls(e, out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => collect_decls(body, out),
        Stmt::For { init, body, .. } => {
            if let Some(i) = init {
                collect_decls(i, out);
            }
            collect_decls(body, out);
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                collect_decls(&c.body, out);
            }
        }
        Stmt::Label { body, .. } => collect_decls(body, out),
        _ => {}
    }
}

fn addr_taken_stmt(s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            for op in outputs.iter() {
                addr_taken_expr(&op.expr, out);
                if op.constraint.contains('m') || op.constraint.contains('o') || op.constraint.contains('V') {
                    mark_mem_idents(&op.expr, out);
                }
            }
            for op in inputs.iter() {
                addr_taken_expr(&op.expr, out);
                if op.constraint.contains('m') || op.constraint.contains('o') || op.constraint.contains('V') {
                    mark_mem_idents(&op.expr, out);
                }
            }
        }
        Stmt::Vla { size, .. } => addr_taken_expr(size, out),
        Stmt::Expr(e) => addr_taken_expr(e, out),
        Stmt::Decl(vars) => {
            for v in vars {
                if let Some(i) = &v.init {
                    addr_taken_expr(i, out);
                }
            }
        }
        Stmt::If { cond, then, els } => {
            addr_taken_expr(cond, out);
            addr_taken_stmt(then, out);
            if let Some(e) = els {
                addr_taken_stmt(e, out);
            }
        }
        Stmt::While { cond, body } => {
            addr_taken_expr(cond, out);
            addr_taken_stmt(body, out);
        }
        Stmt::DoWhile { body, cond } => {
            addr_taken_stmt(body, out);
            addr_taken_expr(cond, out);
        }
        Stmt::For { init, cond, step, body } => {
            if let Some(i) = init {
                addr_taken_stmt(i, out);
            }
            if let Some(c) = cond {
                addr_taken_expr(c, out);
            }
            if let Some(st) = step {
                addr_taken_expr(st, out);
            }
            addr_taken_stmt(body, out);
        }
        Stmt::Switch { tag, cases } => {
            addr_taken_expr(tag, out);
            for c in cases {
                for e in &c.exprs {
                    addr_taken_expr(e, out);
                }
                addr_taken_stmt(&c.body, out);
            }
        }
        Stmt::Return(Some(e)) => addr_taken_expr(e, out),
        // A `fail:` label wraps the statements that follow it; without this
        // arm an address taken only inside such a block is missed and the
        // variable stays in a register while `&var` reads an uninitialised
        // stack slot.
        Stmt::Label { body, .. } => addr_taken_stmt(body, out),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for s in v {
                addr_taken_stmt(s, out);
            }
        }
        _ => {}
    }
}

fn mark_mem_idents(e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Ident(sym) => { out.insert(*sym); }
        Expr::Index(a, b) | Expr::BinOp(_, a, b) => {
            mark_mem_idents(a, out);
            mark_mem_idents(b, out);
        }
        Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) => {
            mark_mem_idents(a, out);
        }
        Expr::Comma(v) => {
            for x in v { mark_mem_idents(x, out); }
        }
        Expr::Call { callee, args, .. } => {
            mark_mem_idents(callee, out);
            for a in args { mark_mem_idents(a, out); }
        }
        Expr::Cond(a, b, c) => {
            mark_mem_idents(a, out);
            mark_mem_idents(b, out);
            mark_mem_idents(c, out);
        }
        Expr::Assign(_, a, b) => {
            mark_mem_idents(a, out);
            mark_mem_idents(b, out);
        }
        Expr::IncDec { e, .. } => mark_mem_idents(e, out),
        _ => {}
    }
}

fn addr_taken_expr(e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Call { callee, args, .. } => {
            addr_taken_expr(callee, out);
            for a in args {
                addr_taken_expr(a, out);
            }
        }
        Expr::BinOp(_, a, b) => {
            addr_taken_expr(a, out);
            addr_taken_expr(b, out);
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            if let Expr::Ident(sym) = &**inner {
                out.insert(*sym);
            }
            addr_taken_expr(inner, out);
        }
        Expr::UnaryOp(_, a) => addr_taken_expr(a, out),
        Expr::IncDec { e, .. } => addr_taken_expr(e, out),
        Expr::Assign(_, a, b) => {
            addr_taken_expr(a, out);
            addr_taken_expr(b, out);
        }
        Expr::Cast(_, a) | Expr::Qual(_, a) => addr_taken_expr(a, out),
        Expr::Cond(a, b, c) => {
            addr_taken_expr(a, out);
            addr_taken_expr(b, out);
            addr_taken_expr(c, out);
        }
        Expr::Sizeof { e: Some(e), .. } => addr_taken_expr(e, out),
        Expr::Index(a, b) => {
            addr_taken_expr(a, out);
            addr_taken_expr(b, out);
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => addr_taken_expr(a, out),
        Expr::Comma(v) => {
            for e in v {
                addr_taken_expr(e, out);
            }
        }
        Expr::VaStart { ap, .. } | Expr::VaEnd(ap) => {
            if let Expr::Ident(sym) = &**ap { out.insert(*sym); }
            addr_taken_expr(ap, out);
        }
        Expr::VaArg(ap, _) => addr_taken_expr(ap, out),
        Expr::VaCopy { dst, src, .. } => {
            if let Expr::Ident(sym) = &**dst { out.insert(*sym); }
            addr_taken_expr(dst, out);
            addr_taken_expr(src, out);
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts {
                addr_taken_stmt(s, out);
            }
            addr_taken_expr(value, out);
        }
        Expr::InitList(es) => {
            for en in es {
                addr_taken_expr(&en.value, out);
            }
        }
        Expr::CompoundLit { entries, .. } => {
            for en in entries {
                addr_taken_expr(&en.value, out);
            }
        }
        Expr::ComplexLit { re, im, .. } => {
            addr_taken_expr(re, out);
            addr_taken_expr(im, out);
        }
        Expr::ComplexPart { e, .. } => addr_taken_expr(e, out),
        Expr::AtomicOp { ptr, val, expected, .. } => {
            addr_taken_expr(ptr, out);
            if let Some(v) = val { addr_taken_expr(v, out); }
            if let Some(v) = expected { addr_taken_expr(v, out); }
        }
        _ => {}
    }
}

fn assign_binop(op: AssignOp) -> Option<BinOp> {
    Some(match op {
        AssignOp::Set => return None,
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
    })
}

fn quote_c_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for &b in bytes {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{:03o}", b)),
        }
    }
    out.push('"');
    out
}

fn is_big_vec(ty: &Type) -> bool {
    matches!(ty, Type::Vector(..)) && crate::ast::type_size(ty) > 16
}

fn is_aggregate(ty: &Type) -> bool {
    matches!(ty, Type::Array(..) | Type::Struct { .. }) || is_big_vec(ty)
}

/// Number of eightbyte slots an argument occupies. Only structs larger than
/// one slot are split; everything else is a single slot.
/// 128-bit-wide integer types (value lives in a 16-byte temp).
/// C11 usual arithmetic conversions common type for two integer types
/// (LP64: int=32, long=long long=64). Sub-int types promote to I32.
pub fn usual_common_ty(l: &Type, r: &Type) -> Type {
    fn promoted(t: &Type) -> Type {
        match t {
            Type::I8 | Type::I16 | Type::U8 | Type::U16 | Type::Bool => Type::I32,
            other => other.clone(),
        }
    }
    let a = promoted(l);
    let b = promoted(r);
    if matches!(a, Type::U64) || matches!(b, Type::U64) {
        Type::U64
    } else if matches!(a, Type::I64) || matches!(b, Type::I64) {
        Type::I64
    } else if matches!(a, Type::U32) || matches!(b, Type::U32) {
        Type::U32
    } else {
        Type::I32
    }
}

/// ABI type used when passing a value of `ty` to a BID libcall:
/// decimal widths widen to their SSE lane types, small integers to
/// the 64-bit libcall params, float to double (exact).
fn dec_abi_ty(ty: &Type) -> Type {
    match ty {
        Type::Decimal32 => Type::F32,
        Type::Decimal64 => Type::F64,
        Type::Decimal128 => Type::Decimal128,
        Type::F32 | Type::F64 => Type::F64,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => Type::I64,
        Type::U8 | Type::U16 | Type::U32 | Type::U64 => Type::U64,
        Type::BitInt(bits, signed) => {
            if *bits > 64 {
                if *signed { Type::I128 } else { Type::U128 }
            } else if *signed { Type::I64 } else { Type::U64 }
        }
        t => t.clone(),
    }
}

/// Self-contained BID conversion helper name for `(from, to)`.
fn dec_conv_name(from: &Type, to: &Type) -> Option<String> {
    let code = |t: &Type| -> &'static str {
        match t {
            Type::Decimal32 => "sd",
            Type::Decimal64 => "dd",
            Type::Decimal128 => "td",
            _ => "",
        }
    };
    let (fc, tc) = (code(from), code(to));
    if !tc.is_empty() {
        // Convert TO decimal.
        let name = match from {
            Type::I128 => format!("__crusty_bid_floatti{}", tc),
            Type::U128 => format!("__crusty_bid_floatunsti{}", tc),
            Type::U8 | Type::U16 | Type::U32 | Type::U64 => format!("__crusty_bid_floatunsdi{}", tc),
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => format!("__crusty_bid_floatdi{}", tc),
            Type::BitInt(bits, signed) => {
                if *bits > 64 {
                    if *signed { format!("__crusty_bid_floatti{}", tc) } else { format!("__crusty_bid_floatunsti{}", tc) }
                } else if *signed {
                    format!("__crusty_bid_floatdi{}", tc)
                } else {
                    format!("__crusty_bid_floatunsdi{}", tc)
                }
            }
            Type::F32 | Type::F64 => {
                if tc == "sd" && matches!(from, Type::F64) {
                    "__crusty_bid_truncdfsd".to_string()
                } else {
                    format!("__crusty_bid_extenddf{}", tc)
                }
            }
            _ if !fc.is_empty() => {
                return Some(match (fc, tc) {
                    ("sd", "dd") => "__crusty_bid_extendsddd2".to_string(),
                    ("sd", "td") => "__crusty_bid_extendsdtd2".to_string(),
                    ("dd", "td") => "__crusty_bid_extendddtd2".to_string(),
                    ("dd", "sd") => "__crusty_bid_truncddsd2".to_string(),
                    ("td", "dd") => "__crusty_bid_trunctddd2".to_string(),
                    ("td", "sd") => "__crusty_bid_trunctdsd2".to_string(),
                    _ => return None,
                });
            }
            _ => return None,
        };
        return Some(name);
    }
    if !fc.is_empty() {
        // Convert FROM decimal.
        let name = match to {
            Type::I128 => format!("__crusty_bid_fix{}ti", fc),
            Type::U128 => format!("__crusty_bid_fixuns{}ti", fc),
            Type::U8 | Type::U16 | Type::U32 | Type::U64 => format!("__crusty_bid_fixuns{}di", fc),
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => format!("__crusty_bid_fix{}di", fc),
            Type::BitInt(bits, signed) => {
                if *bits > 64 {
                    if *signed { format!("__crusty_bid_fix{}ti", fc) } else { format!("__crusty_bid_fixuns{}ti", fc) }
                } else if *signed { format!("__crusty_bid_fix{}di", fc) } else { format!("__crusty_bid_fixuns{}di", fc) }
            }
            Type::F32 => format!("__crusty_bid_trunc{}sf", fc),
            Type::F64 => {
                if fc == "sd" {
                    "__crusty_bid_extendsddf".to_string()
                } else {
                    format!("__crusty_bid_trunc{}df", fc)
                }
            }
            _ => return None,
        };
        return Some(name);
    }
    None
}

pub fn is_wide_type(ty: &Type) -> bool {
    match ty {
        Type::I128 | Type::U128 | Type::Decimal128 => true,
        Type::BitInt(bits, _) => *bits > 64,
        Type::Atomic(e) => is_wide_type(e),
        _ => false,
    }
}

fn collect_expr_syms(e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Ident(s) => { out.insert(*s); }
        Expr::BinOp(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => {
            collect_expr_syms(a, out);
            collect_expr_syms(b, out);
        }
        Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) => {
            collect_expr_syms(a, out);
        }
        Expr::IncDec { e, .. } | Expr::VaStart { ap: e, .. } | Expr::VaArg(e, _) | Expr::VaEnd(e) | Expr::ComplexPart { e, .. } => {
            collect_expr_syms(e, out);
        }
        Expr::Cond(c, a, b) => {
            collect_expr_syms(c, out);
            collect_expr_syms(a, out);
            collect_expr_syms(b, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_expr_syms(callee, out);
            for a in args { collect_expr_syms(a, out); }
        }
        Expr::Comma(v) => {
            for x in v { collect_expr_syms(x, out); }
        }
        Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
            for en in es { collect_expr_syms(&en.value, out); }
        }
        Expr::StmtExpr { stmts, value } => {
            for st in stmts { collect_stmt_syms(st, out); }
            collect_expr_syms(value, out);
        }
        Expr::ComplexLit { re, im, .. } => {
            collect_expr_syms(re, out);
            collect_expr_syms(im, out);
        }
        _ => {}
    }
}

fn collect_stmt_syms(s: &Stmt, out: &mut HashSet<SymId>) {
    match s {
        Stmt::Decl(vs) => {
            for v in vs {
                if let Some(ref e) = v.init { collect_expr_syms(e, out); }
            }
        }
        Stmt::Expr(e) | Stmt::CaseLabel(Some(e)) => collect_expr_syms(e, out),
        Stmt::Return(Some(e)) => collect_expr_syms(e, out),
        Stmt::If { cond, then, els } => {
            collect_expr_syms(cond, out);
            collect_stmt_syms(then, out);
            if let Some(e) = els { collect_stmt_syms(e, out); }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_expr_syms(cond, out);
            collect_stmt_syms(body, out);
        }
        Stmt::For { init, cond, step, body } => {
            if let Some(i) = init { collect_stmt_syms(i, out); }
            if let Some(c) = cond { collect_expr_syms(c, out); }
            if let Some(st) = step { collect_expr_syms(st, out); }
            collect_stmt_syms(body, out);
        }
        Stmt::Switch { tag, cases } => {
            collect_expr_syms(tag, out);
            for c in cases { collect_stmt_syms(&c.body, out); }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v { collect_stmt_syms(st, out); }
        }
        Stmt::Label { body, .. } => collect_stmt_syms(body, out),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            for o in outputs { collect_expr_syms(&o.expr, out); }
            for i in inputs { collect_expr_syms(&i.expr, out); }
        }
        Stmt::Vla { size, .. } => collect_expr_syms(size, out),
        _ => {}
    }
}

fn stmt_mentions_sym(s: &Stmt, sym: SymId) -> bool {
    fn expr_has(e: &Expr, sym: SymId) -> bool {
        match e {
            Expr::Ident(s) => *s == sym,
            Expr::BinOp(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => expr_has(a, sym) || expr_has(b, sym),
            Expr::UnaryOp(_, a) | Expr::Cast(_, a) | Expr::Qual(_, a) | Expr::Field(a, _) | Expr::PtrField(a, _) => expr_has(a, sym),
            Expr::IncDec { e, .. } | Expr::VaStart { ap: e, .. } | Expr::VaArg(e, _) | Expr::VaEnd(e) | Expr::ComplexPart { e, .. } => expr_has(e, sym),
            Expr::Cond(c, a, b) => expr_has(c, sym) || expr_has(a, sym) || expr_has(b, sym),
            Expr::Call { callee, args, .. } => expr_has(callee, sym) || args.iter().any(|a| expr_has(a, sym)),
            Expr::Comma(v) => v.iter().any(|x| expr_has(x, sym)),
            Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => es.iter().any(|en| expr_has(&en.value, sym)),
            Expr::StmtExpr { stmts, value } => stmts.iter().any(|st| stmt_mentions_sym(st, sym)) || expr_has(value, sym),
            Expr::ComplexLit { re, im, .. } => expr_has(re, sym) || expr_has(im, sym),
            _ => false,
        }
    }
    match s {
        Stmt::Decl(vs) => vs.iter().any(|v| v.sym == sym || v.init.as_ref().map_or(false, |e| expr_has(e, sym))),
        Stmt::Expr(e) | Stmt::CaseLabel(Some(e)) => expr_has(e, sym),
        Stmt::Return(e) => e.as_ref().map_or(false, |x| expr_has(x, sym)),
        Stmt::If { cond, then, els } => expr_has(cond, sym) || stmt_mentions_sym(then, sym) || els.as_ref().map_or(false, |e| stmt_mentions_sym(e, sym)),
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => expr_has(cond, sym) || stmt_mentions_sym(body, sym),
        Stmt::For { init, cond, step, body } => {
            init.as_ref().map_or(false, |i| stmt_mentions_sym(i, sym))
                || cond.as_ref().map_or(false, |c| expr_has(c, sym))
                || step.as_ref().map_or(false, |st| expr_has(st, sym))
                || stmt_mentions_sym(body, sym)
        }
        Stmt::Switch { tag, cases } => expr_has(tag, sym) || cases.iter().any(|c| stmt_mentions_sym(&c.body, sym)),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(|st| stmt_mentions_sym(st, sym)),
        Stmt::Label { body, .. } => stmt_mentions_sym(body, sym),
        Stmt::InlineAsmExt { outputs, inputs, .. } => {
            outputs.iter().any(|o| expr_has(&o.expr, sym))
                || inputs.iter().any(|i| expr_has(&i.expr, sym))
        }
        Stmt::Vla { sym: vs, size, .. } => *vs == sym || expr_has(size, sym),
        _ => false,
    }
}

fn stmts_have_goto(stmts: &[Stmt]) -> bool {
    fn has(s: &Stmt) -> bool {
        match s {
            Stmt::Goto { .. } => true,
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v.iter().any(has),
            Stmt::If { then, els, .. } => has(then) || els.as_ref().map_or(false, |e| has(e)),
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => has(body),
            Stmt::Label { body, .. } => has(body),
            _ => false,
        }
    }
    stmts.iter().any(has)
}

fn compute_liveness_intervals(body: &[Stmt], params: &[SymId], cands: &[SymId]) -> Vec<(SymId, usize, usize)> {
    let has_goto = stmts_have_goto(body);
    let end_all = body.len();
    let mut out = Vec::with_capacity(cands.len());
    for &sym in cands {
        let mut first = if params.contains(&sym) { Some(0) } else { None };
        let mut last = if params.contains(&sym) { 0 } else { 0 };
        for (idx, st) in body.iter().enumerate() {
            if stmt_mentions_sym(st, sym) {
                if first.is_none() { first = Some(idx); }
                last = idx;
            }
        }
        if let Some(f) = first {
            if has_goto { last = end_all; }
            out.push((sym, f, last));
        }
    }
    out.sort_by_key(|&(_, f, l)| (f, l));
    out
}
