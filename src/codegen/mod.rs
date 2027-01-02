// src/codegen/mod.rs - target-independent AST walker over a stack-machine model
use crate::ast::*;
use crate::backend::{i128_helper_label_for, is_sse, Arg, Backend, Target};
use crate::parser::Parser;
use std::collections::{BTreeMap, HashSet};

mod complex;
mod expr;
mod fast_x64;
mod globals;
mod inline_asm;
mod simd;
mod stmt;

pub(super) fn is_scalar_int_or_float_ty(ty: &Type) -> bool {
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
            | Type::F32
            | Type::F64
            | Type::F80
    )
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
    pub function_sections: bool,
    pub data_sections: bool,
    pub sanitize_ub: bool,
    pub coverage: bool,
    pub stack_protector: u8,
    pub debug_macros: Vec<(String, String)>,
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
            function_sections: false,
            data_sections: false,
            sanitize_ub: false,
            coverage: false,
            stack_protector: 0,
            debug_macros: Vec::new(),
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
    function_sections: bool,
    data_sections: bool,
    sanitize_ub: bool,
    coverage: bool,
    stack_protector: u8,
    canary_slot: Option<usize>,
    cov_n: usize,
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
        Err(p) => Err(if let Some(s) = p.downcast_ref::<String>() {
            s.clone()
        } else if let Some(s) = p.downcast_ref::<&'static str>() {
            (*s).to_string()
        } else {
            "internal compiler error".to_string()
        }),
    }
}

pub(super) static ASM_UID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

pub(super) fn fp_arith_ins(op: BinOp) -> Option<&'static str> {
    match op {
        BinOp::Add => Some("addsd"),
        BinOp::Sub => Some("subsd"),
        BinOp::Mul => Some("mulsd"),
        BinOp::Div => Some("divsd"),
        _ => None,
    }
}

#[cfg(feature = "dwarf")]
pub(super) fn dwarf_type_desc(target: Target, ty: &Type) -> String {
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
        Type::F80 => {
            if matches!(target, Target::X86_64 | Target::X86) {
                "f80".into()
            } else {
                "f64".into()
            }
        }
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
            _ => panic!(
                "target '{}' is not enabled in this build (rebuild with --features {})",
                target.name(),
                target.name()
            ),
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
            function_sections: false,
            data_sections: false,
            sanitize_ub: false,
            coverage: false,
            stack_protector: 0,
            canary_slot: None,
            cov_n: 0,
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
            out.push_str(&format!(
                ".balign 16\n{label}:\n.byte {}\n",
                parts.join(", ")
            ));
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
                out.push_str(&crate::lto_pgo::emit_pgo_runtime_x86_64(
                    &self.pgo_funcs,
                    prof_path,
                    self.tu_id,
                ));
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

    pub fn gen_program_opt(
        parser: &Parser,
        target: Target,
        pic: bool,
        opt_level: u8,
    ) -> CodeGen<'_> {
        Self::gen_program_opt_debug(parser, target, pic, opt_level, false)
    }

    pub fn gen_program_opt_debug(
        parser: &Parser,
        target: Target,
        pic: bool,
        opt_level: u8,
        debug_info: bool,
    ) -> CodeGen<'_> {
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

    pub fn gen_program_with_opts(
        parser: &Parser,
        target: Target,
        opts: CodeGenOpts,
    ) -> CodeGen<'_> {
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

    pub(super) fn gen_program_opt_inner(
        parser: &Parser,
        target: Target,
        opts: CodeGenOpts,
    ) -> CodeGen<'_> {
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
        cg.function_sections = opts.function_sections;
        cg.data_sections = opts.data_sections;
        cg.sanitize_ub = opts.sanitize_ub;
        cg.coverage = opts.coverage;
        cg.stack_protector = opts.stack_protector;
        let debug_info = opts.debug_info;
        if debug_info && !parser.file_name.is_empty() {
            let esc = parser.file_name.replace('\\', "\\\\").replace('"', "\\\"");
            cg.b.emit(format!(".file 1 \"{}\"", esc));
            for (di, (dep_path, _)) in parser.deps.iter().enumerate() {
                let desc = dep_path
                    .to_string_lossy()
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                cg.b.emit(format!(".file {} \"{}\"", di + 2, desc));
            }
            #[cfg(feature = "dwarf")]
            if opts.emit_dwarf_meta {
                for (tag, &tid) in &parser.struct_scopes[0] {
                    if let Type::Struct {
                        fields: Some(fields),
                        is_union,
                        ..
                    } = parser.ty(tid)
                    {
                        let sz = type_size_for(target, parser.ty(tid));
                        cg.b.emit(format!(
                            ".crusty_dbg_struct {} {} {}",
                            tag, *is_union as u8, sz
                        ));
                        let mut moff = 0usize;
                        for sf in fields.iter() {
                            let al = type_align_for(target, &sf.ty).max(1);
                            if !*is_union {
                                moff = align_up(moff, al);
                            }
                            if !sf.name.is_empty() {
                                let mdesc = dwarf_type_desc(target, &parser.resolve_ty(&sf.ty));
                                cg.b.emit(format!(
                                    ".crusty_dbg_member {} {} {}",
                                    sf.name, mdesc, moff
                                ));
                            }
                            if !*is_union {
                                moff += type_size_for(target, &sf.ty);
                            }
                        }
                    }
                }
                for sym in &parser.syms {
                    if sym.is_typedef && !sym.name.is_empty() && !sym.name.starts_with("__") {
                        let tdesc = dwarf_type_desc(target, &parser.resolve_ty(parser.ty(sym.ty)));
                        cg.b.emit(format!(".crusty_dbg_typedef {} {}", sym.name, tdesc));
                    }
                }
                for (mname, mval) in &opts.debug_macros {
                    cg.b.emit(format!(".crusty_dbg_macro {} {}", mname, mval));
                }
            }
        }
        for line in &parser.top_asm {
            cg.b.emit(line.clone());
        }
        let mut sym_to_func: std::collections::HashMap<SymId, usize> =
            std::collections::HashMap::with_capacity(parser.funcs.len());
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
            if (!g.is_static || parser.syms[g.sym].is_used || parser.syms[g.sym].section.is_some())
                && (!parser.syms[g.sym].name.starts_with("__crusty_static_")
                    || parser.syms[g.sym].section.is_some())
            {
                if let Some(ref init) = g.init {
                    collect_expr_syms(&parser.expr_arena, &parser.stmt_arena, init, &mut used_syms);
                }
            }
        }
        // Seed from all non-static functions (and static constructors/destructors/sectioned/top_asm-referenced) and expand transitively.
        let mut queue: Vec<usize> = Vec::new();
        let mut queued = vec![false; parser.funcs.len()];
        for (idx, f) in parser.funcs.iter().enumerate() {
            if parser.syms[f.sym].defined
                && (!f.is_static
                    || parser.syms[f.sym].is_used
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
        let mut name_to_globals: std::collections::HashMap<String, Vec<SymId>> =
            std::collections::HashMap::new();
        for g in &parser.globals {
            name_to_globals
                .entry(parser.syms[g.sym].link_name().to_string())
                .or_default()
                .push(g.sym);
        }
        let seed_globals: Vec<SymId> = used_syms.iter().copied().collect();
        for sym in seed_globals {
            if let Some(gs) = name_to_globals.get(parser.syms[sym].link_name()) {
                for &gsym in gs {
                    used_syms.insert(gsym);
                }
            }
        }
        loop {
            while let Some(idx) = queue.pop() {
                let mut body_syms: HashSet<SymId> = HashSet::new();
                for st in &parser.funcs[idx].body {
                    collect_stmt_syms(&parser.expr_arena, &parser.stmt_arena, st, &mut body_syms);
                }
                for sym in body_syms {
                    if used_syms.insert(sym) {
                        if let Some(gs) = name_to_globals.get(parser.syms[sym].link_name()) {
                            for &gsym in gs {
                                used_syms.insert(gsym);
                            }
                        }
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
                        collect_expr_syms(
                            &parser.expr_arena,
                            &parser.stmt_arena,
                            init,
                            &mut g_syms,
                        );
                    }
                }
            }
            for sym in g_syms {
                if used_syms.insert(sym) {
                    g_added = true;
                    if let Some(gs) = name_to_globals.get(parser.syms[sym].link_name()) {
                        for &gsym in gs {
                            used_syms.insert(gsym);
                        }
                    }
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
            let (max_blks, max_insts) = if opts.opt_level == 4 {
                (2, 12)
            } else {
                (8, 40)
            };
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
                if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, parser)
                {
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
                && !parser.syms[func.sym].is_used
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
                if let Some(chunk) =
                    crate::ir_x86_emit::emit_x86_64_direct(irf, no_sse, &mut gen_str)
                {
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
                Target::LoongArch64 => {
                    crate::ir_loongarch64::emit_loongarch64(irf, pic, &mut gen_str)
                }
                #[cfg(feature = "ppc64le")]
                Target::Ppc64 => crate::ir_ppc64le::emit_ppc64le(irf, pic, &mut gen_str),
                #[cfg(feature = "arm")]
                Target::Arm => crate::ir_arm::emit_arm(irf, pic, &mut gen_str),
                #[cfg(feature = "i386")]
                Target::X86 => crate::ir_i386::emit_i386(irf, pic, &mut gen_str),
                _ => return Err(format!("LTO re-emission not supported for {:?}", target)),
            };
            #[allow(unreachable_code)]
            {
                rodata.extend(str_labels);
                for line in lines {
                    a.feed_line(&line, &mut in_block_comment)?;
                }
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

    fn needs_resolve(ty: &Type) -> bool {
        match ty {
            Type::Struct {
                name: Some(_),
                fields: None,
                ..
            } => true,
            Type::Array(e, _) | Type::Vla(e, _) => Self::needs_resolve(e),
            _ => false,
        }
    }

    pub(super) fn type_size(&self, ty: &Type) -> usize {
        if Self::needs_resolve(ty) {
            type_size_for(self.target, &self.parser.resolve_ty(ty))
        } else {
            type_size_for(self.target, ty)
        }
    }

    pub(super) fn type_align(&self, ty: &Type) -> usize {
        if Self::needs_resolve(ty) {
            type_align_for(self.target, &self.parser.resolve_ty(ty))
        } else {
            type_align_for(self.target, ty)
        }
    }

    pub(super) fn pointed_size(&self, ty: &Type) -> usize {
        if let Type::Ptr(e) = ty {
            if Self::needs_resolve(e) {
                return type_size_for(self.target, &self.parser.resolve_ty(e));
            }
        } else if Self::needs_resolve(ty) {
            return pointed_size_for(self.target, &self.parser.resolve_ty(ty));
        }
        pointed_size_for(self.target, ty)
    }

    pub(super) fn compute_layout(
        &self,
        fields: &[StructField],
        is_union: bool,
        packed: bool,
    ) -> Vec<FieldLayout> {
        compute_layout_for(self.target, fields, is_union, packed)
    }

    pub(super) fn is_big_struct(&self, ty: &Type) -> bool {
        if Self::needs_resolve(ty) {
            is_big_struct_for(self.target, &self.parser.resolve_ty(ty))
        } else {
            is_big_struct_for(self.target, ty)
        }
    }

    pub(super) fn struct_return_mem(&self, ty: &Type) -> bool {
        if Self::needs_resolve(ty) {
            struct_return_mem_for(self.target, &self.parser.resolve_ty(ty))
        } else {
            struct_return_mem_for(self.target, ty)
        }
    }

    pub(super) fn struct_lanes(&self, ty: &Type) -> usize {
        if self.is_big_struct(ty) {
            self.type_size(ty).div_ceil(8)
        } else {
            1
        }
    }

    /// Emit runtime byte size of `ty` (including nested `Type::Vla` dimensions) into `acc`.
    pub(super) fn emit_type_size(&mut self, ty: &Type) {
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

    pub(super) fn push(&mut self) {
        self.b.push();
        self.sp_off += self.b.slot();
    }
    pub(super) fn pop_second(&mut self) {
        self.b.pop_second();
        self.sp_off -= self.b.slot();
    }
    pub(super) fn drop_slots(&mut self, n: usize) {
        self.b.drop_slots(n);
        self.sp_off -= n * self.b.slot();
    }

    pub(super) fn new_label(&mut self, base: &str) -> String {
        self.labels += 1;
        format!(".L{}{}", base, self.labels)
    }

    pub(super) fn sym_slot(&self, sym: SymId) -> usize {
        self.parser.syms[sym].slot.unwrap_or(8)
    }

    // ---------- functions ----------
    pub(super) fn gen_func(&mut self, func: &FuncDef) {
        #[cfg(feature = "loongarch64")]
        if self.target == Target::LoongArch64
            && self.opt_level >= 1
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser) {
                Ok(mut irf) => {
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                            if !func.is_static {
                                self.default_visibility.as_deref()
                            } else {
                                None
                            }
                        });
                        let mut str_labels = Vec::new();
                        if self.direct_elf
                            && !self.emit_dwarf_meta
                            && self.pgo_gen.is_none()
                            && eff_vis.is_none()
                        {
                            if let Some(chunk) = crate::ir_direct::emit_loongarch64_direct(&irf) {
                                self.direct_chunks.push(chunk);
                                return;
                            }
                        }
                        let lines =
                            crate::ir_loongarch64::emit_loongarch64(&irf, self.pic, &mut |bytes| {
                                self.str_n += 1;
                                let label = format!(".Lstr{}", self.str_n);
                                str_labels.push((label.clone(), bytes.to_vec()));
                                label
                            });
                        self.rodata.extend(str_labels);
                        #[cfg(feature = "dwarf")]
                        if self.emit_dwarf_meta {
                            let rdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(func.ret)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_fn {} {} {} {}",
                                func.name,
                                func.line.max(1),
                                rdesc,
                                func.is_static as u8
                            ));
                            if !self.parser.file_name.is_empty() {
                                self.b.emit(format!(".loc 1 {} 0", func.line.max(1)));
                            }
                        }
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
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser) {
                Ok(mut irf) => {
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                            if !func.is_static {
                                self.default_visibility.as_deref()
                            } else {
                                None
                            }
                        });
                        let mut str_labels = Vec::new();
                        if self.direct_elf
                            && !self.emit_dwarf_meta
                            && self.pgo_gen.is_none()
                            && eff_vis.is_none()
                        {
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
                        #[cfg(feature = "dwarf")]
                        if self.emit_dwarf_meta {
                            let rdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(func.ret)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_fn {} {} {} {}",
                                func.name,
                                func.line.max(1),
                                rdesc,
                                func.is_static as u8
                            ));
                            if !self.parser.file_name.is_empty() {
                                self.b.emit(format!(".loc 1 {} 0", func.line.max(1)));
                            }
                        }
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
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser)
            {
                crate::ir::optimize_ir(&mut irf);
                if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                    crate::ir::optimize_ir(&mut irf);
                }
                let has_64 = irf.vreg_tys.iter().any(|t| t.is_64())
                    || irf.sym_tys.values().any(|t| t.is_64())
                    || irf.ret_ty.is_some_and(|t| t.is_64());
                if !has_64 && !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                    let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                        if !func.is_static {
                            self.default_visibility.as_deref()
                        } else {
                            None
                        }
                    });
                    let mut str_labels = Vec::new();
                    if self.direct_elf
                        && !self.emit_dwarf_meta
                        && self.pgo_gen.is_none()
                        && eff_vis.is_none()
                    {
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
        #[cfg(feature = "i386")]
        if self.target == Target::X86
            && self.opt_level >= 1
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            if let Ok(mut irf) = crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser)
            {
                crate::ir::optimize_ir(&mut irf);
                if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                    crate::ir::optimize_ir(&mut irf);
                }
                let has_64 = irf.vreg_tys.iter().any(|t| t.is_64())
                    || irf.sym_tys.values().any(|t| t.is_64())
                    || irf.ret_ty.is_some_and(|t| t.is_64());
                if !has_64 && !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                    let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                        if !func.is_static {
                            self.default_visibility.as_deref()
                        } else {
                            None
                        }
                    });
                    let mut str_labels = Vec::new();
                    if self.direct_elf
                        && !self.emit_dwarf_meta
                        && self.pgo_gen.is_none()
                        && eff_vis.is_none()
                    {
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
        #[cfg(feature = "riscv64")]
        if self.target == Target::RiscV64
            && self.opt_level >= 1
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser) {
                Ok(mut irf) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: OK {} (riscv64)", func.name);
                    }
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                            if !func.is_static {
                                self.default_visibility.as_deref()
                            } else {
                                None
                            }
                        });
                        let mut str_labels = Vec::new();
                        if self.direct_elf
                            && !self.emit_dwarf_meta
                            && self.pgo_gen.is_none()
                            && eff_vis.is_none()
                        {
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
                        #[cfg(feature = "dwarf")]
                        if self.emit_dwarf_meta {
                            let rdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(func.ret)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_fn {} {} {} {}",
                                func.name,
                                func.line.max(1),
                                rdesc,
                                func.is_static as u8
                            ));
                            if !self.parser.file_name.is_empty() {
                                self.b.emit(format!(".loc 1 {} 0", func.line.max(1)));
                            }
                        }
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
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser) {
                Ok(mut irf) => {
                    if std::env::var_os("CRUSTY_IR_STATS").is_some() {
                        eprintln!("ir-stats: OK {} (aarch64)", func.name);
                    }
                    crate::ir::optimize_ir(&mut irf);
                    if crate::ir::inline_ir_calls(&mut irf, &self.ir_inline_pool) {
                        crate::ir::optimize_ir(&mut irf);
                    }
                    if !crate::ir::has_alloca(&irf) && !crate::ir::has_float(&irf) {
                        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                            if !func.is_static {
                                self.default_visibility.as_deref()
                            } else {
                                None
                            }
                        });
                        let mut str_labels = Vec::new();
                        if self.direct_elf
                            && !self.emit_dwarf_meta
                            && self.pgo_gen.is_none()
                            && eff_vis.is_none()
                        {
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
                        #[cfg(feature = "dwarf")]
                        if self.emit_dwarf_meta {
                            let rdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(func.ret)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_fn {} {} {} {}",
                                func.name,
                                func.line.max(1),
                                rdesc,
                                func.is_static as u8
                            ));
                            if !self.parser.file_name.is_empty() {
                                self.b.emit(format!(".loc 1 {} 0", func.line.max(1)));
                            }
                        }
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
            && !self.sanitize_ub
            && !self.coverage
            && self.stack_protector == 0
            && !self.function_sections
            && self.patchable_fn_entry.is_none()
            && func.sret.is_none()
            && func.va_area.is_none()
            && self.parser.syms[func.sym].section.is_none()
            && func.constructor.is_none()
            && func.destructor.is_none()
            && !self.parser.syms[func.sym].is_weak
            && self.parser.syms[func.sym].visibility.is_none()
        {
            match crate::ir::IrBuilder::try_lower_func_with_reason(func, self.parser) {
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
                        self.pgo_use
                            .as_ref()
                            .map_or(usize::MAX, |p| p.inline_budget(&func.name))
                    };
                    if budget > 0
                        && crate::ir::inline_ir_calls_with_budget(
                            &mut irf,
                            &self.ir_inline_pool,
                            budget,
                        )
                    {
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
                    let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
                        if !func.is_static {
                            self.default_visibility.as_deref()
                        } else {
                            None
                        }
                    });
                    let mut str_labels = Vec::new();
                    if self.direct_elf
                        && !self.emit_dwarf_meta
                        && self.pgo_gen.is_none()
                        && eff_vis.is_none()
                    {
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
                    let mut lines =
                        crate::ir_codegen::emit_x86_64(&irf, self.pic, self.no_sse, &mut |bytes| {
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
            addr_taken_stmt(
                &self.parser.expr_arena,
                &self.parser.stmt_arena,
                st,
                &mut self.addr_taken,
            );
        }
        let mut nregs = 0;
        // Functions with loops get registers; at -O2 call-containing
        // functions do too (callee-saved copies beat slot traffic across
        // calls). The save/restore cost is not worth it otherwise for
        // small leaf functions.
        if self.b.nregs() > 0
            && (stmts_have_loop(&self.parser.expr_arena, &self.parser.stmt_arena, &func.body)
                || (self.opt_level >= 2
                    && stmts_have_call(
                        &self.parser.expr_arena,
                        &self.parser.stmt_arena,
                        &func.body,
                    )))
        {
            let mut taken = HashSet::new();
            for s in &func.body {
                addr_taken_stmt(
                    &self.parser.expr_arena,
                    &self.parser.stmt_arena,
                    s,
                    &mut taken,
                );
            }
            let mut cands: Vec<SymId> = func.params.clone();
            for s in &func.body {
                collect_decls(
                    &self.parser.expr_arena,
                    &self.parser.stmt_arena,
                    s,
                    &mut cands,
                );
            }
            let cap = self.b.nregs();
            let cands: Vec<SymId> = cands
                .into_iter()
                .filter(|&s| self.reg_candidate(s, &taken))
                .collect();
            let intervals = compute_liveness_intervals(
                &self.parser.expr_arena,
                &self.parser.stmt_arena,
                &func.body,
                &func.params,
                &cands,
            );
            let mut active: Vec<(usize, usize)> = Vec::new(); // (last_idx, reg)
            let mut used_regs = 0usize;
            for (sym, first, last) in intervals {
                active.retain(|&(l, _)| l >= first);
                let busy: Vec<bool> = (0..cap)
                    .map(|r| active.iter().any(|&(_, ar)| ar == r))
                    .collect();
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
        if !self.no_sse
            && self.b.nfregs() > 0
            && stmts_have_loop(&self.parser.expr_arena, &self.parser.stmt_arena, &func.body)
        {
            let mut taken = HashSet::new();
            for s in &func.body {
                addr_taken_stmt(
                    &self.parser.expr_arena,
                    &self.parser.stmt_arena,
                    s,
                    &mut taken,
                );
            }
            let mut cands: Vec<SymId> = func.params.clone();
            for s in &func.body {
                collect_decls(
                    &self.parser.expr_arena,
                    &self.parser.stmt_arena,
                    s,
                    &mut cands,
                );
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
        if !self.no_sse
            && self.target == Target::X86_64
            && stmts_have_loop(&self.parser.expr_arena, &self.parser.stmt_arena, &func.body)
        {
            let mut seen: Vec<u64> = Vec::new();
            for s in &func.body {
                collect_fp_consts_stmt(
                    &self.parser.expr_arena,
                    &self.parser.stmt_arena,
                    s,
                    &mut seen,
                );
            }
            for (idx, bits) in seen.into_iter().enumerate().take(4) {
                self.fp_const_regs.insert(bits, 12 + idx as u32);
                self.fp_const_label(bits);
            }
        }
        self.b.set_nregs(nregs);
        self.b.set_nfregs(nfregs);
        self.b.set_nconst_regs(self.fp_const_regs.len());
        self.b
            .set_va_save(if func.va_area.is_some() { 1 } else { 0 });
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
                    collect_decls(&self.parser.expr_arena, &self.parser.stmt_arena, s, &mut d);
                }
                d.is_empty()
            }
            && func.frame_size == 0
            && !stmts_have_call(&self.parser.expr_arena, &self.parser.stmt_arena, &func.body)
            && !stmt_has_frameless_blocker_stmts(
                &self.parser.expr_arena,
                &self.parser.stmt_arena,
                &func.body,
                &self.parser.syms,
            );
        self.b.set_no_frame(frameless);
        self.align_base = if self.target == Target::X86_64 {
            (8 * nregs + if frameless { 8 } else { 0 }) % 16
        } else {
            0
        };
        let is_rt_fn = func.name.starts_with("__crusty_") || func.name.starts_with("__stack_chk");
        let use_sp = self.stack_protector > 0
            && !is_rt_fn
            && (self.stack_protector >= 2 || func.frame_size >= 16 || !func.body.is_empty());
        let mut raw_frame = func.frame_size;
        self.canary_slot = if use_sp {
            raw_frame += 16;
            Some(func.frame_size + 8)
        } else {
            None
        };
        let frame = if frameless && self.canary_slot.is_none() {
            0
        } else {
            align_up(raw_frame, self.b.frame_align())
        };
        let custom_sec = self.parser.syms[func.sym].section.clone();
        if let Some(ref sec) = custom_sec {
            self.b.emit(format!(
                ".section {},\"ax\",{}progbits",
                sec,
                self.b.elf_type_prefix()
            ));
        } else if self.function_sections {
            self.b.emit(format!(
                ".section .text.{},\"ax\",{}progbits",
                func.name,
                self.b.elf_type_prefix()
            ));
        }
        self.b.func_begin(&func.name, frame, func.is_static);
        if let Some(cslot) = self.canary_slot {
            self.b.global_load("__stack_chk_guard");
            self.b.local_store(cslot);
        }
        if self.coverage && !is_rt_fn {
            self.emit_cov_entry(&func.name);
        }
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
                let rdesc = dwarf_type_desc(
                    self.target,
                    &self.parser.resolve_ty(self.parser.ty(func.ret)),
                );
                self.b.emit(format!(
                    ".crusty_dbg_fn {} {} {} {}",
                    func.name,
                    func.line.max(1),
                    rdesc,
                    func.is_static as u8
                ));
                for &psym in &func.params {
                    let s = &self.parser.syms[psym];
                    if !s.name.is_empty() {
                        if let Some(slot) = s.slot {
                            let tdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(s.ty)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_var 1 {} {} {} -{}",
                                s.name,
                                s.decl_line.max(1),
                                tdesc,
                                slot
                            ));
                        }
                    }
                }
                let mut local_syms = Vec::new();
                for st in &func.body {
                    collect_decls(
                        &self.parser.expr_arena,
                        &self.parser.stmt_arena,
                        st,
                        &mut local_syms,
                    );
                }
                for lsym in local_syms {
                    let s = &self.parser.syms[lsym];
                    if !s.name.is_empty() {
                        if let Some(slot) = s.slot {
                            let tdesc = dwarf_type_desc(
                                self.target,
                                &self.parser.resolve_ty(self.parser.ty(s.ty)),
                            );
                            self.b.emit(format!(
                                ".crusty_dbg_var 0 {} {} {} -{}",
                                s.name,
                                s.decl_line.max(1),
                                tdesc,
                                slot
                            ));
                        }
                    }
                }
            }
        }
        if !func.is_static && self.parser.syms[func.sym].is_weak {
            self.b.emit(format!(".weak {}", func.name));
        }
        let eff_vis = self.parser.syms[func.sym].visibility.as_deref().or({
            if !func.is_static {
                self.default_visibility.as_deref()
            } else {
                None
            }
        });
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
            if n > 1 {
                gid += 1;
            }
            for k in 0..n {
                lane_params.push((
                    slot.saturating_sub(8 * k),
                    Arg {
                        ty: if self.is_f80(ty) {
                            Type::I64
                        } else if n == 1
                            && matches!(ty, Type::Complex(el) if matches!(el.as_ref(), Type::F32))
                            && self.target == Target::X86_64
                        {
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
            let mut lane = if self.cur_sret.is_some() { 1 } else { 0 };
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
            let gp = lane_params
                .iter()
                .filter(|(_, a)| !is_sse(&a.ty))
                .count()
                .min(6) as u32;
            let fp = lane_params
                .iter()
                .filter(|(_, a)| is_sse(&a.ty))
                .count()
                .min(8) as u32;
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
        let const_inits: Vec<(u64, u32)> =
            self.fp_const_regs.iter().map(|(b, r)| (*b, *r)).collect();
        for (bits, reg) in const_inits {
            let label = self.fp_const_label(bits);
            self.b.emit(format!("movsd {}(%rip), %xmm{}", label, reg));
        }
        self.gen_stmts(&func.body);
        self.b.imm(0);
        self.emit_canary_check(false);
        if self.struct_return_mem(self.parser.ty(func.ret)) {
            self.b.ret(&Type::Ptr(self.parser.tref(func.ret).clone()));
        } else {
            self.b.ret(self.parser.ty(func.ret));
        }
        self.b.func_end(&func.name);
        if self.debug_info {
            self.b.emit(".cfi_endproc".into());
        }
        if self.parser.syms[func.sym].section.is_some() || self.function_sections {
            self.b.emit(".text".into());
        }
        let ptr_dir = self.b.ptr_directive();
        let ptr_align = self.b.ptr_align();
        if let Some(prio) = func.constructor {
            let sec = match prio {
                Some(p) => format!(".init_array.{:05}", p),
                None => ".init_array".into(),
            };
            self.data_lines
                .push(format!(".section {},\"aw\",@init_array", sec));
            self.data_lines.push(format!(".balign {}", ptr_align));
            self.data_lines.push(format!("{} {}", ptr_dir, func.name));
            self.data_lines.push(".section .data".into());
        }
        if let Some(prio) = func.destructor {
            let sec = match prio {
                Some(p) => format!(".fini_array.{:05}", p),
                None => ".fini_array".into(),
            };
            self.data_lines
                .push(format!(".section {},\"aw\",@fini_array", sec));
            self.data_lines.push(format!(".balign {}", ptr_align));
            self.data_lines.push(format!("{} {}", ptr_dir, func.name));
            self.data_lines.push(".section .data".into());
        }
    }

    pub(super) fn freg_candidate(&self, sym: SymId, taken: &HashSet<SymId>) -> bool {
        let s = &self.parser.syms[sym];
        s.slot.is_some()
            && !s.is_global
            && !s.is_volatile()
            && !taken.contains(&sym)
            && matches!(self.parser.ty(s.ty), Type::F64)
    }

    /// Truncate the accumulator to the N-bit range of a `_BitInt` type and
    /// propagate the sign (signed) or zero-fill (unsigned) the upper bits.
    pub(super) fn truncate_bitint(&mut self, ty: &Type) {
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
    pub(super) fn arg_lanes(&self, ty: &Type) -> usize {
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
            if self.is_f80(el) {
                4
            } else if matches!(el.as_ref(), Type::F32) && self.target == Target::X86_64 {
                1
            } else {
                2
            }
        } else if is_wide_type(ty) {
            2
        } else {
            self.struct_lanes(ty)
        }
    }

    /// Passed entirely in memory (stack): x87 long double, complex of
    /// it (two 16-byte stack parts), and oversized structs.
    pub(super) fn arg_is_mem(&self, ty: &Type) -> bool {
        self.is_f80(ty)
            || matches!(ty, Type::Complex(el) if self.is_f80(el))
            || (self.target == Target::X86 && crate::ast::decimal_width(ty).is_some())
            || (self.target == Target::X86 && matches!(ty, Type::Vector(..)))
            || (self.is_big_struct(ty) && self.type_size(ty) > 16)
    }

    pub(super) fn is_f80(&self, ty: &Type) -> bool {
        matches!(ty, Type::F80) && self.b.f80_supported()
    }

    pub(super) fn is_f128(&self, ty: &Type) -> bool {
        matches!(ty, Type::F80) && self.target.has_ieee_f128()
    }

    pub(super) fn emit_cov_entry(&mut self, fn_name: &str) {
        self.cov_n += 1;
        let cnt_lbl = format!(".Lcov_cnt_{}_{}", self.tu_id, self.cov_n);
        let reg_lbl = format!(".Lcov_reg_{}_{}", self.tu_id, self.cov_n);
        self.data_lines.push(format!(
            ".section .bss,\"aw\",{}nobits",
            self.b.elf_type_prefix()
        ));
        self.data_lines.push(".balign 8".into());
        self.data_lines.push(format!("{}:", cnt_lbl));
        self.data_lines.push(".zero 8".into());
        self.data_lines.push(format!("{}:", reg_lbl));
        self.data_lines.push(".zero 8".into());
        self.data_lines.push(".section .data".into());
        self.b.str_addr(&cnt_lbl);
        self.b.load_ind(&Type::U64);
        self.b.push();
        self.b.imm(1);
        self.b.pop_second();
        self.b.binop(BinOp::Add, false, &Type::U64);
        self.b.push();
        self.b.str_addr(&cnt_lbl);
        self.b.pop_second();
        self.b.store_ind(&Type::U64);
        let skip = self.new_label("cov_skip");
        self.b.str_addr(&reg_lbl);
        self.b.load_ind(&Type::U64);
        self.b.jump_if_nonzero(&skip);
        self.b.imm(1);
        self.b.push();
        self.b.str_addr(&reg_lbl);
        self.b.pop_second();
        self.b.store_ind(&Type::U64);
        let name_lbl = self.gen_str(fn_name.as_bytes());
        let args = [
            Arg {
                ty: Type::Ptr(std::rc::Rc::new(Type::I8)),
                mem: false,
                group: 0,
            },
            Arg {
                ty: Type::Ptr(std::rc::Rc::new(Type::U64)),
                mem: false,
                group: 0,
            },
        ];
        let saved_sp = self.sp_off;
        self.align_stack_for_call();
        let res = self.b.call_pre(&args, self.sp_off, false, false);
        self.sp_off += res;
        self.b.str_addr(&name_lbl);
        self.b.push();
        self.b.str_addr(&cnt_lbl);
        self.b.push();
        self.b.call_direct("__crusty_cov_register", &args, false);
        self.b.after_call(&Type::Void);
        self.sp_off = saved_sp;
        self.b.label(&skip);
    }

    pub(super) fn emit_canary_check(&mut self, has_ret_val: bool) {
        let Some(cslot) = self.canary_slot else {
            return;
        };
        if has_ret_val {
            self.b.local_store(cslot + 8);
        }
        let ok_lbl = self.new_label("chk_ok");
        self.b.local_load(cslot);
        self.b.push();
        self.b.global_load("__stack_chk_guard");
        self.b.pop_second();
        self.b.compare(BinOp::Eq, false, &Type::U64);
        self.b.jump_if_nonzero(&ok_lbl);
        let saved_sp = self.sp_off;
        self.align_stack_for_call();
        let res = self.b.call_pre(&[], self.sp_off, false, false);
        self.sp_off += res;
        self.b.call_direct("__stack_chk_fail", &[], false);
        self.b.after_call(&Type::Void);
        self.sp_off = saved_sp;
        self.b.label(&ok_lbl);
        if has_ret_val {
            self.b.local_load(cslot + 8);
        }
    }

    pub(super) fn emit_ubsan_trap(&mut self, msg: &str) {
        let msg_lbl = self.gen_str(msg.as_bytes());
        let args = [Arg {
            ty: Type::Ptr(std::rc::Rc::new(Type::I8)),
            mem: false,
            group: 0,
        }];
        let saved_sp = self.sp_off;
        self.align_stack_for_call();
        let res = self.b.call_pre(&args, self.sp_off, false, false);
        self.sp_off += res;
        self.b.str_addr(&msg_lbl);
        self.b.push();
        self.b.call_direct("__crusty_ubsan_abort", &args, false);
        self.b.after_call(&Type::Void);
        self.sp_off = saved_sp;
    }

    pub(super) fn emit_ubsan_nonnull_check(&mut self) {
        let ok_lbl = self.new_label("ub_nn_ok");
        self.b.push();
        self.b.jump_if_nonzero(&ok_lbl);
        self.emit_ubsan_trap("null pointer dereference");
        self.b.label(&ok_lbl);
        self.b.peek();
        self.b.drop_slots(1);
    }

    pub(super) fn emit_ubsan_nonzero_check(&mut self) {
        let ok_lbl = self.new_label("ub_nz_ok");
        self.b.push();
        self.b.jump_if_nonzero(&ok_lbl);
        self.emit_ubsan_trap("division by zero");
        self.b.label(&ok_lbl);
        self.b.peek();
        self.b.drop_slots(1);
    }

    pub(super) fn emit_ubsan_shift_check(&mut self, bits: i64) {
        let ok_lbl = self.new_label("ub_sh_ok");
        self.b.push();
        self.b.push();
        self.b.imm(bits);
        self.b.pop_second();
        self.b.compare(BinOp::Lt, false, &Type::U64);
        self.b.jump_if_nonzero(&ok_lbl);
        self.emit_ubsan_trap("shift exponent out of bounds");
        self.b.label(&ok_lbl);
        self.b.peek();
        self.b.drop_slots(1);
    }

    /// Evaluate `e` as a real 80-bit `long double` temporary (address in acc).
    pub(super) fn eval_f80(&mut self, e: &Expr) {
        self.eval(e);
        let t = self.parser.expr_type(e);
        if !matches!(t, Type::F80) {
            self.cast_conv(&t, &Type::F80);
        }
    }

    /// Evaluate a condition to an integer 0/1 in the accumulator.
    pub(super) fn eval_cond(&mut self, e: &Expr) {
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
            if leaked > 0 {
                self.drop_slots(leaked / self.b.slot());
            }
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
            if leaked > 0 {
                self.drop_slots(leaked / self.b.slot());
            }
            self.sp_off = base;
        }
    }

    /// Load a value of type `ty` from the address in the accumulator.
    pub(super) fn load_value(&mut self, ty: &Type) {
        if matches!(ty, Type::Vector(..)) && self.type_size(ty) == 16 {
            self.b.vec16_load_from_acc();
            return;
        }
        if is_wide_type(ty) || self.is_f128(ty) {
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
    pub(super) fn cast_conv(&mut self, from: &Type, to: &Type) {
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
                panic!(
                    "internal error: no decimal conversion from {:?} to {:?}",
                    from, to
                )
            };
            let arg_ty = dec_abi_ty(from);
            let n = self.arg_lanes(&arg_ty);
            let mem = self.arg_is_mem(&arg_ty);
            let mut lanes: Vec<Arg> = vec![];
            for k in 0..n {
                let lt = if n == 1 {
                    arg_ty.clone()
                } else {
                    self.lane_class(&arg_ty, k)
                };
                lanes.push(Arg {
                    ty: lt,
                    mem,
                    group: 0,
                });
            }
            let r = self.b.call_pre(&lanes, self.sp_off, false, false);
            self.sp_off += r;
            let pushed_bytes: usize = if matches!(from, Type::Decimal128 | Type::I128 | Type::U128)
            {
                16
            } else {
                self.b.slot()
            };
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
                    let offs: [usize; 2] =
                        if matches!(from, Type::Decimal128) && self.target == Target::X86_64 {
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
                self.sp_off += if self.target == Target::Aarch64 {
                    32
                } else {
                    16
                };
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
                let el = match from {
                    Type::Vector(e, _) => (**e).clone(),
                    _ => unreachable!(),
                };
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
                    Target::X86_64 => match &el {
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
                    },
                    Target::Aarch64 => match &el {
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
                    },
                    _ => panic!("vector broadcast is not supported on this target"),
                }
                return;
            }
            // Vector -> scalar: extract lane 0.
            let el = vec_elem(from);
            match self.target {
                Target::X86_64 => match &el {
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
                },
                Target::Aarch64 => match &el {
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
                },
                _ => panic!("vector extraction is not supported on this target"),
            }
        }
        if !self.b.f80_supported() && !self.target.has_ieee_f128() {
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
        if self.is_f128(from) || self.is_f128(to) {
            self.cast_f128(from, to);
            return;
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
                    self.b.binop(
                        BinOp::Shr,
                        false,
                        if is_signed_ty(from) {
                            &Type::I64
                        } else {
                            &Type::U64
                        },
                    );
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
    pub(super) fn gen_bitint_incdec(&mut self, inc: bool, pre: bool, e: &Expr, ty: &Type) {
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
        self.b
            .binop(if inc { BinOp::Add } else { BinOp::Sub }, false, &Type::I64);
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
            self.b
                .binop(if inc { BinOp::Sub } else { BinOp::Add }, false, &Type::I64);
            self.truncate_bitint(ty);
        }
    }

    pub(super) fn gen_f80_incdec(&mut self, inc: bool, pre: bool, e: &Expr, _ty: &Type) {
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
    pub(super) fn lane_class(&self, ty: &Type, k: usize) -> Type {
        if let Type::Complex(el) = ty {
            return el.as_ref().clone();
        }
        match ty {
            Type::Decimal32 => Type::F32,
            Type::Decimal64 | Type::Decimal128 => Type::F64,
            Type::Vector(el, _) => el.as_ref().clone(),
            _ => self.chunk_float_ty(ty, k).unwrap_or(Type::I64),
        }
    }

    pub(super) fn single_lane_ty(ty: &Type) -> Type {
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
    pub(super) fn chunk_float_ty(&self, ty: &Type, k: usize) -> Option<Type> {
        let fields = self.parser.resolve_struct(ty)?;
        let (name, is_union, align, packed) = match ty {
            Type::Struct {
                name,
                is_union,
                align,
                packed,
                ..
            } => (name.clone(), *is_union, *align, *packed),
            _ => (None, false, None, false),
        };
        let resolved = Type::Struct {
            name,
            fields: Some(fields),
            is_union,
            align,
            packed,
        };
        crate::ast::chunk_float_ty_for(self.target, &resolved, k)
    }

    pub(super) fn reg_candidate(&self, sym: SymId, taken: &HashSet<SymId>) -> bool {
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

    pub(super) fn gen_wstr(&mut self, s: &str, kind: u8) -> String {
        let label = format!(".Lwstr{}", self.wide_consts.len() + 1);
        let mut units = crate::ast::wstr_units(s, kind);
        units.push(0);
        let (dir, align) = if kind == 2 {
            (".word", 2)
        } else {
            (".long", 4)
        };
        let parts: Vec<String> = units.iter().map(|u| u.to_string()).collect();
        self.wide_consts.push(format!(
            ".balign {}\n{}:\n{} {}",
            align,
            label,
            dir,
            parts.join(", ")
        ));
        label
    }

    pub(super) fn f80_const_label(&mut self, bytes: [u8; 16]) -> String {
        if let Some((l, _)) = self.f80_consts.iter().find(|(_, b)| *b == bytes) {
            return l.clone();
        }
        let label = format!(".LCf80{}", self.f80_consts.len() + 1);
        self.f80_consts.push((label.clone(), bytes));
        label
    }
}

pub(super) fn stmts_have_loop(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    stmts: &[Stmt],
) -> bool {
    stmts.iter().any(|x| stmt_has_loop(ea, sa, x))
}

fn expr_has_break_continue(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
) -> bool {
    match e {
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|x| stmt_has_break_continue(ea, sa, x))
                || expr_has_break_continue(ea, sa, ea.get(*value))
        }
        Expr::Cond(c, t, f) => {
            expr_has_break_continue(ea, sa, ea.get(*c))
                || expr_has_break_continue(ea, sa, ea.get(*t))
                || expr_has_break_continue(ea, sa, ea.get(*f))
        }
        Expr::BinOp(_, l, r) | Expr::Assign(_, l, r) | Expr::Index(l, r) => {
            expr_has_break_continue(ea, sa, ea.get(*l))
                || expr_has_break_continue(ea, sa, ea.get(*r))
        }
        Expr::UnaryOp(_, x)
        | Expr::Cast(_, x)
        | Expr::Qual(_, x)
        | Expr::Field(x, _)
        | Expr::PtrField(x, _) => expr_has_break_continue(ea, sa, ea.get(*x)),
        Expr::IncDec { e, .. } => expr_has_break_continue(ea, sa, ea.get(*e)),
        Expr::Call { callee, args, .. } => {
            expr_has_break_continue(ea, sa, ea.get(*callee))
                || args.iter().any(|x| expr_has_break_continue(ea, sa, x))
        }
        Expr::Comma(v) => v.iter().any(|x| expr_has_break_continue(ea, sa, x)),
        Expr::InitList(items) | Expr::CompoundLit { entries: items, .. } => items
            .iter()
            .any(|en| expr_has_break_continue(ea, sa, &en.value)),
        _ => false,
    }
}

pub(super) fn stmt_has_break_continue(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
) -> bool {
    match s {
        Stmt::Break | Stmt::Continue | Stmt::Goto { .. } | Stmt::GotoExpr(_) => true,
        Stmt::Expr(e) => expr_has_break_continue(ea, sa, e),
        Stmt::Decl(vars) => vars.iter().any(|vd| {
            vd.init
                .as_ref()
                .is_some_and(|x| expr_has_break_continue(ea, sa, x))
        }),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_has_break_continue(ea, sa, x))
        }
        Stmt::If { cond, then, els } => {
            expr_has_break_continue(ea, sa, cond)
                || stmt_has_break_continue(ea, sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_break_continue(ea, sa, sa.get(e)))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { cond, body } => {
            expr_has_break_continue(ea, sa, cond) || stmt_has_break_continue(ea, sa, sa.get(*body))
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_has_break_continue(ea, sa, sa.get(i)))
                || cond
                    .as_ref()
                    .is_some_and(|x| expr_has_break_continue(ea, sa, x))
                || step
                    .as_ref()
                    .is_some_and(|x| expr_has_break_continue(ea, sa, x))
                || stmt_has_break_continue(ea, sa, sa.get(*body))
        }
        Stmt::Switch { tag, cases } => {
            expr_has_break_continue(ea, sa, tag)
                || cases
                    .iter()
                    .any(|c| stmt_has_break_continue(ea, sa, &c.body))
        }
        Stmt::Label { .. } => true,
        Stmt::InlineAsmExt { labels, .. } => !labels.is_empty(),
        _ => false,
    }
}

pub(super) fn stmt_assigns_sym(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    iv: SymId,
) -> bool {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_assigns_sym(ea, sa, x, iv))
        }
        Stmt::Decl(vars) => vars.iter().any(|v| {
            v.init
                .as_ref()
                .is_some_and(|e| expr_assigns_sym(ea, sa, e, iv))
        }),
        Stmt::Expr(e) => expr_assigns_sym(ea, sa, e, iv),
        Stmt::If { cond, then, els } => {
            expr_assigns_sym(ea, sa, cond, iv)
                || stmt_assigns_sym(ea, sa, sa.get(*then), iv)
                || els.is_some_and(|e| stmt_assigns_sym(ea, sa, sa.get(e), iv))
        }
        Stmt::While { cond, body } => {
            expr_assigns_sym(ea, sa, cond, iv) || stmt_assigns_sym(ea, sa, sa.get(*body), iv)
        }
        Stmt::DoWhile { body, cond } => {
            stmt_assigns_sym(ea, sa, sa.get(*body), iv) || expr_assigns_sym(ea, sa, cond, iv)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_assigns_sym(ea, sa, sa.get(i), iv))
                || cond
                    .as_ref()
                    .is_some_and(|c| expr_assigns_sym(ea, sa, c, iv))
                || step
                    .as_ref()
                    .is_some_and(|s| expr_assigns_sym(ea, sa, s, iv))
                || stmt_assigns_sym(ea, sa, sa.get(*body), iv)
        }
        Stmt::Switch { tag, cases } => {
            expr_assigns_sym(ea, sa, tag, iv)
                || cases.iter().any(|c| {
                    c.exprs.iter().any(|e| expr_assigns_sym(ea, sa, e, iv))
                        || stmt_assigns_sym(ea, sa, &c.body, iv)
                })
        }
        Stmt::Return(e) => e.as_ref().is_some_and(|x| expr_assigns_sym(ea, sa, x, iv)),
        Stmt::Label { body, .. } => stmt_assigns_sym(ea, sa, sa.get(*body), iv),
        Stmt::Vla { size, .. } => expr_assigns_sym(ea, sa, size, iv),
        _ => false,
    }
}

pub(super) fn expr_assigns_sym(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
    iv: SymId,
) -> bool {
    match e {
        Expr::Assign(_, lhs, rhs) => {
            matches!(ea.get(*lhs), Expr::Ident(s) if *s == iv)
                || expr_assigns_sym(ea, sa, ea.get(*lhs), iv)
                || expr_assigns_sym(ea, sa, ea.get(*rhs), iv)
        }
        Expr::IncDec { e, .. } => {
            matches!(ea.get(*e), Expr::Ident(s) if *s == iv)
                || expr_assigns_sym(ea, sa, ea.get(*e), iv)
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            matches!(ea.get(*inner), Expr::Ident(s) if *s == iv)
                || expr_assigns_sym(ea, sa, ea.get(*inner), iv)
        }
        Expr::BinOp(_, a, b) => {
            expr_assigns_sym(ea, sa, ea.get(*a), iv) || expr_assigns_sym(ea, sa, ea.get(*b), iv)
        }
        Expr::UnaryOp(_, a) => expr_assigns_sym(ea, sa, ea.get(*a), iv),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_assigns_sym(ea, sa, ea.get(*a), iv),
        Expr::Cond(a, b, c) => {
            expr_assigns_sym(ea, sa, ea.get(*a), iv)
                || expr_assigns_sym(ea, sa, ea.get(*b), iv)
                || expr_assigns_sym(ea, sa, ea.get(*c), iv)
        }
        Expr::Call { callee, args, .. } => {
            expr_assigns_sym(ea, sa, ea.get(*callee), iv)
                || args.iter().any(|a| expr_assigns_sym(ea, sa, a, iv))
        }
        Expr::Index(a, b) => {
            expr_assigns_sym(ea, sa, ea.get(*a), iv) || expr_assigns_sym(ea, sa, ea.get(*b), iv)
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_assigns_sym(ea, sa, ea.get(*a), iv),
        Expr::Comma(v) => v.iter().any(|x| expr_assigns_sym(ea, sa, x, iv)),
        Expr::InitList(es) => es.iter().any(|en| expr_assigns_sym(ea, sa, &en.value, iv)),
        Expr::CompoundLit { entries, .. } => entries
            .iter()
            .any(|en| expr_assigns_sym(ea, sa, &en.value, iv)),
        Expr::Sizeof { e, .. } => e.is_some_and(|x| expr_assigns_sym(ea, sa, ea.get(x), iv)),
        Expr::StmtExpr { stmts, value } => {
            stmts.iter().any(|s| stmt_assigns_sym(ea, sa, s, iv))
                || expr_assigns_sym(ea, sa, ea.get(*value), iv)
        }
        Expr::ComplexLit { re, im, .. } => {
            expr_assigns_sym(ea, sa, ea.get(*re), iv) || expr_assigns_sym(ea, sa, ea.get(*im), iv)
        }
        Expr::ComplexPart { e, .. } => expr_assigns_sym(ea, sa, ea.get(*e), iv),
        Expr::AtomicOp {
            ptr, val, expected, ..
        } => {
            expr_assigns_sym(ea, sa, ea.get(*ptr), iv)
                || val.is_some_and(|x| expr_assigns_sym(ea, sa, ea.get(x), iv))
                || expected
                    .as_ref()
                    .is_some_and(|x| expr_assigns_sym(ea, sa, ea.get(*x), iv))
        }
        Expr::VaArg(ap, _) => expr_assigns_sym(ea, sa, ea.get(*ap), iv),
        _ => false,
    }
}

pub(super) fn stmt_has_frameless_blocker_stmts(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    stmts: &[Stmt],
    syms: &[crate::ast::Sym],
) -> bool {
    stmts
        .iter()
        .any(|s| stmt_has_frameless_blocker(ea, sa, s, syms))
}

pub(super) fn stmt_has_frameless_blocker(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    syms: &[crate::ast::Sym],
) -> bool {
    match s {
        Stmt::InlineAsm(_)
        | Stmt::InlineAsmExt { .. }
        | Stmt::Vla { .. }
        | Stmt::VlaScope { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) => stmt_has_frameless_blocker_stmts(ea, sa, v, syms),
        Stmt::Decl(vars) => vars.iter().any(|v| {
            v.init
                .as_ref()
                .is_some_and(|e| expr_has_alloca_call(ea, sa, e, syms))
        }),
        Stmt::Expr(e) => expr_has_alloca_call(ea, sa, e, syms),
        Stmt::If { cond, then, els } => {
            expr_has_alloca_call(ea, sa, cond, syms)
                || stmt_has_frameless_blocker(ea, sa, sa.get(*then), syms)
                || els.is_some_and(|e| stmt_has_frameless_blocker(ea, sa, sa.get(e), syms))
        }
        Stmt::While { cond, body } => {
            expr_has_alloca_call(ea, sa, cond, syms)
                || stmt_has_frameless_blocker(ea, sa, sa.get(*body), syms)
        }
        Stmt::DoWhile { body, cond } => {
            stmt_has_frameless_blocker(ea, sa, sa.get(*body), syms)
                || expr_has_alloca_call(ea, sa, cond, syms)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_has_frameless_blocker(ea, sa, sa.get(i), syms))
                || cond
                    .as_ref()
                    .is_some_and(|c| expr_has_alloca_call(ea, sa, c, syms))
                || step
                    .as_ref()
                    .is_some_and(|s| expr_has_alloca_call(ea, sa, s, syms))
                || stmt_has_frameless_blocker(ea, sa, sa.get(*body), syms)
        }
        Stmt::Switch { tag, cases } => {
            expr_has_alloca_call(ea, sa, tag, syms)
                || cases.iter().any(|c| {
                    c.exprs
                        .iter()
                        .any(|e| expr_has_alloca_call(ea, sa, e, syms))
                        || stmt_has_frameless_blocker(ea, sa, &c.body, syms)
                })
        }
        Stmt::Return(e) => e
            .as_ref()
            .is_some_and(|x| expr_has_alloca_call(ea, sa, x, syms)),
        Stmt::Label { body, .. } => stmt_has_frameless_blocker(ea, sa, sa.get(*body), syms),
        _ => false,
    }
}

pub(super) fn expr_has_alloca_call(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
    syms: &[crate::ast::Sym],
) -> bool {
    match e {
        Expr::Call { callee, args, .. } => {
            matches!(ea.get(*callee), Expr::Ident(s) if matches!(syms[*s].name.as_str(), "alloca" | "__builtin_alloca" | "__builtin_alloca_with_align"))
                || expr_has_alloca_call(ea, sa, ea.get(*callee), syms)
                || args.iter().any(|a| expr_has_alloca_call(ea, sa, a, syms))
        }
        Expr::BinOp(_, a, b) => {
            expr_has_alloca_call(ea, sa, ea.get(*a), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*b), syms)
        }
        Expr::UnaryOp(_, a) => expr_has_alloca_call(ea, sa, ea.get(*a), syms),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_has_alloca_call(ea, sa, ea.get(*a), syms),
        Expr::Cond(a, b, c) => {
            expr_has_alloca_call(ea, sa, ea.get(*a), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*b), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*c), syms)
        }
        Expr::Assign(_, a, b) => {
            expr_has_alloca_call(ea, sa, ea.get(*a), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*b), syms)
        }
        Expr::IncDec { e, .. } => expr_has_alloca_call(ea, sa, ea.get(*e), syms),
        Expr::Index(a, b) => {
            expr_has_alloca_call(ea, sa, ea.get(*a), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*b), syms)
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_has_alloca_call(ea, sa, ea.get(*a), syms),
        Expr::Comma(v) => v.iter().any(|x| expr_has_alloca_call(ea, sa, x, syms)),
        Expr::InitList(es) => es
            .iter()
            .any(|en| expr_has_alloca_call(ea, sa, &en.value, syms)),
        Expr::CompoundLit { entries, .. } => entries
            .iter()
            .any(|en| expr_has_alloca_call(ea, sa, &en.value, syms)),
        Expr::Sizeof { e, .. } => e
            .as_ref()
            .is_some_and(|x| expr_has_alloca_call(ea, sa, ea.get(*x), syms)),
        Expr::StmtExpr { stmts, value } => {
            stmt_has_frameless_blocker_stmts(ea, sa, stmts, syms)
                || expr_has_alloca_call(ea, sa, ea.get(*value), syms)
        }
        Expr::ComplexLit { re, im, .. } => {
            expr_has_alloca_call(ea, sa, ea.get(*re), syms)
                || expr_has_alloca_call(ea, sa, ea.get(*im), syms)
        }
        Expr::ComplexPart { e, .. } => expr_has_alloca_call(ea, sa, ea.get(*e), syms),
        Expr::AtomicOp {
            ptr, val, expected, ..
        } => {
            expr_has_alloca_call(ea, sa, ea.get(*ptr), syms)
                || val
                    .as_ref()
                    .is_some_and(|x| expr_has_alloca_call(ea, sa, ea.get(*x), syms))
                || expected
                    .as_ref()
                    .is_some_and(|x| expr_has_alloca_call(ea, sa, ea.get(*x), syms))
        }
        Expr::VaArg(ap, _) => expr_has_alloca_call(ea, sa, ea.get(*ap), syms),
        _ => false,
    }
}

pub(super) fn stmt_has_label(
    _ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
) -> bool {
    match s {
        Stmt::Label { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|x| stmt_has_label(_ea, sa, x))
        }
        Stmt::If { then, els, .. } => {
            stmt_has_label(_ea, sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_label(_ea, sa, sa.get(e)))
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
            stmt_has_label(_ea, sa, sa.get(*body))
        }
        Stmt::For { init, body, .. } => {
            init.is_some_and(|i| stmt_has_label(_ea, sa, sa.get(i)))
                || stmt_has_label(_ea, sa, sa.get(*body))
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_label(_ea, sa, &c.body)),
        _ => false,
    }
}

pub(super) fn collect_fp_consts_stmt(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    out: &mut Vec<u64>,
) {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => v
            .iter()
            .for_each(|x| collect_fp_consts_stmt(ea, sa, x, out)),
        Stmt::Decl(vars) => vars.iter().for_each(|v| {
            if let Some(i) = &v.init {
                collect_fp_consts_expr(ea, sa, i, out);
            }
        }),
        Stmt::Expr(e) => collect_fp_consts_expr(ea, sa, e, out),
        Stmt::If { cond, then, els } => {
            collect_fp_consts_expr(ea, sa, cond, out);
            collect_fp_consts_stmt(ea, sa, sa.get(*then), out);
            if let Some(e) = els {
                collect_fp_consts_stmt(ea, sa, sa.get(*e), out);
            }
        }
        Stmt::While { cond, body } => {
            collect_fp_consts_expr(ea, sa, cond, out);
            collect_fp_consts_stmt(ea, sa, sa.get(*body), out);
        }
        Stmt::DoWhile { body, cond } => {
            collect_fp_consts_stmt(ea, sa, sa.get(*body), out);
            collect_fp_consts_expr(ea, sa, cond, out);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                collect_fp_consts_stmt(ea, sa, sa.get(*i), out);
            }
            if let Some(c) = cond {
                collect_fp_consts_expr(ea, sa, c, out);
            }
            if let Some(st) = step {
                collect_fp_consts_expr(ea, sa, st, out);
            }
            collect_fp_consts_stmt(ea, sa, sa.get(*body), out);
        }
        Stmt::Switch { tag, cases } => {
            collect_fp_consts_expr(ea, sa, tag, out);
            for c in cases {
                c.exprs
                    .iter()
                    .for_each(|e| collect_fp_consts_expr(ea, sa, e, out));
                collect_fp_consts_stmt(ea, sa, &c.body, out);
            }
        }
        Stmt::Return(Some(x)) => {
            collect_fp_consts_expr(ea, sa, x, out);
        }
        Stmt::Label { body, .. } => collect_fp_consts_stmt(ea, sa, sa.get(*body), out),
        Stmt::Vla { size, .. } => collect_fp_consts_expr(ea, sa, size, out),
        _ => {}
    }
}

pub(super) fn collect_fp_consts_expr(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
    out: &mut Vec<u64>,
) {
    match e {
        Expr::Float(f) => {
            let b = f.to_bits();
            if !out.contains(&b) {
                out.push(b);
            }
        }
        Expr::BinOp(_, a, b) => {
            collect_fp_consts_expr(ea, sa, ea.get(*a), out);
            collect_fp_consts_expr(ea, sa, ea.get(*b), out);
        }
        Expr::UnaryOp(_, a) => collect_fp_consts_expr(ea, sa, ea.get(*a), out),
        Expr::Cast(_, a) | Expr::Qual(_, a) => collect_fp_consts_expr(ea, sa, ea.get(*a), out),
        Expr::Cond(a, b, c) => {
            collect_fp_consts_expr(ea, sa, ea.get(*a), out);
            collect_fp_consts_expr(ea, sa, ea.get(*b), out);
            collect_fp_consts_expr(ea, sa, ea.get(*c), out);
        }
        Expr::Call { callee, args, .. } => {
            collect_fp_consts_expr(ea, sa, ea.get(*callee), out);
            args.iter()
                .for_each(|a| collect_fp_consts_expr(ea, sa, a, out));
        }
        Expr::Assign(_, a, b) => {
            collect_fp_consts_expr(ea, sa, ea.get(*a), out);
            collect_fp_consts_expr(ea, sa, ea.get(*b), out);
        }
        Expr::IncDec { e, .. } => collect_fp_consts_expr(ea, sa, ea.get(*e), out),
        Expr::Index(a, b) => {
            collect_fp_consts_expr(ea, sa, ea.get(*a), out);
            collect_fp_consts_expr(ea, sa, ea.get(*b), out);
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => collect_fp_consts_expr(ea, sa, ea.get(*a), out),
        Expr::Comma(v) => v
            .iter()
            .for_each(|x| collect_fp_consts_expr(ea, sa, x, out)),
        Expr::InitList(es) => es
            .iter()
            .for_each(|en| collect_fp_consts_expr(ea, sa, &en.value, out)),
        Expr::CompoundLit { entries, .. } => entries
            .iter()
            .for_each(|en| collect_fp_consts_expr(ea, sa, &en.value, out)),
        Expr::Sizeof { e: Some(x), .. } => {
            collect_fp_consts_expr(ea, sa, ea.get(*x), out);
        }
        Expr::StmtExpr { stmts, value } => {
            stmts
                .iter()
                .for_each(|s| collect_fp_consts_stmt(ea, sa, s, out));
            collect_fp_consts_expr(ea, sa, ea.get(*value), out);
        }
        Expr::ComplexLit { re, im, .. } => {
            collect_fp_consts_expr(ea, sa, ea.get(*re), out);
            collect_fp_consts_expr(ea, sa, ea.get(*im), out);
        }
        Expr::ComplexPart { e, .. } => collect_fp_consts_expr(ea, sa, ea.get(*e), out),
        Expr::AtomicOp {
            ptr, val, expected, ..
        } => {
            collect_fp_consts_expr(ea, sa, ea.get(*ptr), out);
            if let Some(v) = val {
                collect_fp_consts_expr(ea, sa, ea.get(*v), out);
            }
            if let Some(v) = expected {
                collect_fp_consts_expr(ea, sa, ea.get(*v), out);
            }
        }
        Expr::VaArg(ap, _) => collect_fp_consts_expr(ea, sa, ea.get(*ap), out),
        _ => {}
    }
}

pub(super) fn stmts_have_call(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    stmts: &[Stmt],
) -> bool {
    stmts.iter().any(|x| stmt_has_call(ea, sa, x))
}

pub(super) fn stmt_has_call(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
) -> bool {
    match s {
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            stmts_have_call(ea, sa, v)
        }
        Stmt::Decl(vars) => vars
            .iter()
            .any(|v| v.init.as_ref().is_some_and(|x| expr_has_call(ea, sa, x))),
        Stmt::Expr(e) => expr_has_call(ea, sa, e),
        Stmt::If { cond, then, els } => {
            expr_has_call(ea, sa, cond)
                || stmt_has_call(ea, sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_call(ea, sa, sa.get(e)))
        }
        Stmt::While { cond, body } => {
            expr_has_call(ea, sa, cond) || stmt_has_call(ea, sa, sa.get(*body))
        }
        Stmt::DoWhile { body, cond } => {
            stmt_has_call(ea, sa, sa.get(*body)) || expr_has_call(ea, sa, cond)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_has_call(ea, sa, sa.get(i)))
                || cond.as_ref().is_some_and(|x| expr_has_call(ea, sa, x))
                || step.as_ref().is_some_and(|x| expr_has_call(ea, sa, x))
                || stmt_has_call(ea, sa, sa.get(*body))
        }
        Stmt::Switch { tag, cases } => {
            expr_has_call(ea, sa, tag)
                || cases.iter().any(|c| {
                    c.exprs.iter().any(|x| expr_has_call(ea, sa, x))
                        || stmt_has_call(ea, sa, &c.body)
                })
        }
        Stmt::Return(e) => e.as_ref().is_some_and(|x| expr_has_call(ea, sa, x)),
        Stmt::Label { body, .. } => stmt_has_call(ea, sa, sa.get(*body)),
        Stmt::Vla { size, .. } => expr_has_call(ea, sa, size),
        _ => false,
    }
}

pub(super) fn expr_has_call(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
) -> bool {
    match e {
        Expr::Call { .. } => true,
        Expr::BinOp(_, a, b) => {
            expr_has_call(ea, sa, ea.get(*a)) || expr_has_call(ea, sa, ea.get(*b))
        }
        Expr::UnaryOp(_, a) => expr_has_call(ea, sa, ea.get(*a)),
        Expr::Cast(_, a) | Expr::Qual(_, a) => expr_has_call(ea, sa, ea.get(*a)),
        Expr::Cond(a, b, c) => {
            expr_has_call(ea, sa, ea.get(*a))
                || expr_has_call(ea, sa, ea.get(*b))
                || expr_has_call(ea, sa, ea.get(*c))
        }
        Expr::Assign(_, a, b) => {
            expr_has_call(ea, sa, ea.get(*a)) || expr_has_call(ea, sa, ea.get(*b))
        }
        Expr::IncDec { e, .. } => expr_has_call(ea, sa, ea.get(*e)),
        Expr::Index(a, b) => expr_has_call(ea, sa, ea.get(*a)) || expr_has_call(ea, sa, ea.get(*b)),
        Expr::Field(a, _) | Expr::PtrField(a, _) => expr_has_call(ea, sa, ea.get(*a)),
        Expr::Comma(v) => v.iter().any(|x| expr_has_call(ea, sa, x)),
        Expr::InitList(es) => es.iter().any(|en| expr_has_call(ea, sa, &en.value)),
        Expr::CompoundLit { entries, .. } => {
            entries.iter().any(|en| expr_has_call(ea, sa, &en.value))
        }
        Expr::StmtExpr { stmts, value } => {
            stmts_have_call(ea, sa, stmts) || expr_has_call(ea, sa, ea.get(*value))
        }
        Expr::Sizeof { e, .. } => e.is_some_and(|x| expr_has_call(ea, sa, ea.get(x))),
        Expr::ComplexLit { re, im, .. } => {
            expr_has_call(ea, sa, ea.get(*re)) || expr_has_call(ea, sa, ea.get(*im))
        }
        Expr::ComplexPart { e, .. } => expr_has_call(ea, sa, ea.get(*e)),
        _ => false,
    }
}

pub(super) fn stmt_has_loop(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
) -> bool {
    match s {
        Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. } => true,
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            stmts_have_loop(ea, sa, v)
        }
        Stmt::If { then, els, .. } => {
            stmt_has_loop(ea, sa, sa.get(*then))
                || els.is_some_and(|e| stmt_has_loop(ea, sa, sa.get(e)))
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| stmt_has_loop(ea, sa, &c.body)),
        _ => false,
    }
}

pub(super) fn collect_decls(
    _ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    out: &mut Vec<SymId>,
) {
    match s {
        Stmt::Decl(vars) => out.extend(vars.iter().map(|v| v.sym)),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for s in v {
                collect_decls(_ea, sa, s, out);
            }
        }
        Stmt::If { then, els, .. } => {
            collect_decls(_ea, sa, sa.get(*then), out);
            if let Some(e) = els {
                collect_decls(_ea, sa, sa.get(*e), out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
            collect_decls(_ea, sa, sa.get(*body), out)
        }
        Stmt::For { init, body, .. } => {
            if let Some(i) = init {
                collect_decls(_ea, sa, sa.get(*i), out);
            }
            collect_decls(_ea, sa, sa.get(*body), out);
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                collect_decls(_ea, sa, &c.body, out);
            }
        }
        Stmt::Label { body, .. } => collect_decls(_ea, sa, sa.get(*body), out),
        _ => {}
    }
}

pub(super) fn addr_taken_stmt(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    out: &mut HashSet<SymId>,
) {
    match s {
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            for op in outputs.iter() {
                addr_taken_expr(ea, sa, ea.get(op.expr), out);
                if op.constraint.contains('m')
                    || op.constraint.contains('o')
                    || op.constraint.contains('V')
                {
                    mark_mem_idents(ea, ea.get(op.expr), out);
                }
            }
            for op in inputs.iter() {
                addr_taken_expr(ea, sa, ea.get(op.expr), out);
                if op.constraint.contains('m')
                    || op.constraint.contains('o')
                    || op.constraint.contains('V')
                {
                    mark_mem_idents(ea, ea.get(op.expr), out);
                }
            }
        }
        Stmt::Vla { size, .. } => addr_taken_expr(ea, sa, size, out),
        Stmt::Expr(e) => addr_taken_expr(ea, sa, e, out),
        Stmt::Decl(vars) => {
            for v in vars {
                if let Some(i) = &v.init {
                    addr_taken_expr(ea, sa, i, out);
                }
            }
        }
        Stmt::If { cond, then, els } => {
            addr_taken_expr(ea, sa, cond, out);
            addr_taken_stmt(ea, sa, sa.get(*then), out);
            if let Some(e) = els {
                addr_taken_stmt(ea, sa, sa.get(*e), out);
            }
        }
        Stmt::While { cond, body } => {
            addr_taken_expr(ea, sa, cond, out);
            addr_taken_stmt(ea, sa, sa.get(*body), out);
        }
        Stmt::DoWhile { body, cond } => {
            addr_taken_stmt(ea, sa, sa.get(*body), out);
            addr_taken_expr(ea, sa, cond, out);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                addr_taken_stmt(ea, sa, sa.get(*i), out);
            }
            if let Some(c) = cond {
                addr_taken_expr(ea, sa, c, out);
            }
            if let Some(st) = step {
                addr_taken_expr(ea, sa, st, out);
            }
            addr_taken_stmt(ea, sa, sa.get(*body), out);
        }
        Stmt::Switch { tag, cases } => {
            addr_taken_expr(ea, sa, tag, out);
            for c in cases {
                for e in &c.exprs {
                    addr_taken_expr(ea, sa, e, out);
                }
                addr_taken_stmt(ea, sa, &c.body, out);
            }
        }
        Stmt::Return(Some(e)) => addr_taken_expr(ea, sa, e, out),
        // A `fail:` label wraps the statements that follow it; without this
        // arm an address taken only inside such a block is missed and the
        // variable stays in a register while `&var` reads an uninitialised
        // stack slot.
        Stmt::Label { body, .. } => addr_taken_stmt(ea, sa, sa.get(*body), out),
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for s in v {
                addr_taken_stmt(ea, sa, s, out);
            }
        }
        _ => {}
    }
}

pub(super) fn mark_mem_idents(ea: &crate::ast::AstArena<Expr>, e: &Expr, out: &mut HashSet<SymId>) {
    match e {
        Expr::Ident(sym) => {
            out.insert(*sym);
        }
        Expr::Index(a, b) | Expr::BinOp(_, a, b) => {
            mark_mem_idents(ea, ea.get(*a), out);
            mark_mem_idents(ea, ea.get(*b), out);
        }
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::Field(a, _)
        | Expr::PtrField(a, _) => {
            mark_mem_idents(ea, ea.get(*a), out);
        }
        Expr::Comma(v) => {
            for x in v {
                mark_mem_idents(ea, x, out);
            }
        }
        Expr::Call { callee, args, .. } => {
            mark_mem_idents(ea, ea.get(*callee), out);
            for a in args {
                mark_mem_idents(ea, a, out);
            }
        }
        Expr::Cond(a, b, c) => {
            mark_mem_idents(ea, ea.get(*a), out);
            mark_mem_idents(ea, ea.get(*b), out);
            mark_mem_idents(ea, ea.get(*c), out);
        }
        Expr::Assign(_, a, b) => {
            mark_mem_idents(ea, ea.get(*a), out);
            mark_mem_idents(ea, ea.get(*b), out);
        }
        Expr::IncDec { e, .. } => mark_mem_idents(ea, ea.get(*e), out),
        _ => {}
    }
}

pub(super) fn addr_taken_expr(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
    out: &mut HashSet<SymId>,
) {
    match e {
        Expr::Call { callee, args, .. } => {
            addr_taken_expr(ea, sa, ea.get(*callee), out);
            for a in args {
                addr_taken_expr(ea, sa, a, out);
            }
        }
        Expr::BinOp(_, a, b) => {
            addr_taken_expr(ea, sa, ea.get(*a), out);
            addr_taken_expr(ea, sa, ea.get(*b), out);
        }
        Expr::UnaryOp(UnOp::Addr, inner) => {
            if let Expr::Ident(sym) = ea.get(*inner) {
                out.insert(*sym);
            }
            addr_taken_expr(ea, sa, ea.get(*inner), out);
        }
        Expr::UnaryOp(_, a) => addr_taken_expr(ea, sa, ea.get(*a), out),
        Expr::IncDec { e, .. } => addr_taken_expr(ea, sa, ea.get(*e), out),
        Expr::Assign(_, a, b) => {
            addr_taken_expr(ea, sa, ea.get(*a), out);
            addr_taken_expr(ea, sa, ea.get(*b), out);
        }
        Expr::Cast(_, a) | Expr::Qual(_, a) => addr_taken_expr(ea, sa, ea.get(*a), out),
        Expr::Cond(a, b, c) => {
            addr_taken_expr(ea, sa, ea.get(*a), out);
            addr_taken_expr(ea, sa, ea.get(*b), out);
            addr_taken_expr(ea, sa, ea.get(*c), out);
        }
        Expr::Sizeof { e: Some(e), .. } => addr_taken_expr(ea, sa, ea.get(*e), out),
        Expr::Index(a, b) => {
            addr_taken_expr(ea, sa, ea.get(*a), out);
            addr_taken_expr(ea, sa, ea.get(*b), out);
        }
        Expr::Field(a, _) | Expr::PtrField(a, _) => addr_taken_expr(ea, sa, ea.get(*a), out),
        Expr::Comma(v) => {
            for e in v {
                addr_taken_expr(ea, sa, e, out);
            }
        }
        Expr::VaStart { ap, .. } | Expr::VaEnd(ap) => {
            if let Expr::Ident(sym) = ea.get(*ap) {
                out.insert(*sym);
            }
            addr_taken_expr(ea, sa, ea.get(*ap), out);
        }
        Expr::VaArg(ap, _) => addr_taken_expr(ea, sa, ea.get(*ap), out),
        Expr::VaCopy { dst, src, .. } => {
            if let Expr::Ident(sym) = ea.get(*dst) {
                out.insert(*sym);
            }
            addr_taken_expr(ea, sa, ea.get(*dst), out);
            addr_taken_expr(ea, sa, ea.get(*src), out);
        }
        Expr::StmtExpr { stmts, value } => {
            for s in stmts {
                addr_taken_stmt(ea, sa, s, out);
            }
            addr_taken_expr(ea, sa, ea.get(*value), out);
        }
        Expr::InitList(es) => {
            for en in es {
                addr_taken_expr(ea, sa, &en.value, out);
            }
        }
        Expr::CompoundLit { entries, .. } => {
            for en in entries {
                addr_taken_expr(ea, sa, &en.value, out);
            }
        }
        Expr::ComplexLit { re, im, .. } => {
            addr_taken_expr(ea, sa, ea.get(*re), out);
            addr_taken_expr(ea, sa, ea.get(*im), out);
        }
        Expr::ComplexPart { e, .. } => addr_taken_expr(ea, sa, ea.get(*e), out),
        Expr::AtomicOp {
            ptr, val, expected, ..
        } => {
            addr_taken_expr(ea, sa, ea.get(*ptr), out);
            if let Some(v) = val {
                addr_taken_expr(ea, sa, ea.get(*v), out);
            }
            if let Some(v) = expected {
                addr_taken_expr(ea, sa, ea.get(*v), out);
            }
        }
        _ => {}
    }
}

pub(super) fn assign_binop(op: AssignOp) -> Option<BinOp> {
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

pub(super) fn quote_c_bytes(bytes: &[u8]) -> String {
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

pub(super) fn is_big_vec(ty: &Type) -> bool {
    matches!(ty, Type::Vector(..)) && crate::ast::type_size(ty) > 16
}

pub(super) fn is_aggregate(ty: &Type) -> bool {
    matches!(ty, Type::Array(..) | Type::Struct { .. }) || is_big_vec(ty)
}

/// Number of eightbyte slots an argument occupies. Only structs larger than
/// one slot are split; everything else is a single slot.
/// 128-bit-wide integer types (value lives in a 16-byte temp).
/// C11 usual arithmetic conversions common type for two integer types
/// (LP64: int=32, long=long long=64). Sub-int types promote to I32.
pub fn usual_common_ty(l: &Type, r: &Type) -> Type {
    pub(super) fn promoted(t: &Type) -> Type {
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
pub(super) fn dec_abi_ty(ty: &Type) -> Type {
    match ty {
        Type::Decimal32 => Type::F32,
        Type::Decimal64 => Type::F64,
        Type::Decimal128 => Type::Decimal128,
        Type::F32 | Type::F64 => Type::F64,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => Type::I64,
        Type::U8 | Type::U16 | Type::U32 | Type::U64 => Type::U64,
        Type::BitInt(bits, signed) => {
            if *bits > 64 {
                if *signed {
                    Type::I128
                } else {
                    Type::U128
                }
            } else if *signed {
                Type::I64
            } else {
                Type::U64
            }
        }
        t => t.clone(),
    }
}

/// Self-contained BID conversion helper name for `(from, to)`.
pub(super) fn dec_conv_name(from: &Type, to: &Type) -> Option<String> {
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
            Type::U8 | Type::U16 | Type::U32 | Type::U64 => {
                format!("__crusty_bid_floatunsdi{}", tc)
            }
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => {
                format!("__crusty_bid_floatdi{}", tc)
            }
            Type::BitInt(bits, signed) => {
                if *bits > 64 {
                    if *signed {
                        format!("__crusty_bid_floatti{}", tc)
                    } else {
                        format!("__crusty_bid_floatunsti{}", tc)
                    }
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
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Bool => {
                format!("__crusty_bid_fix{}di", fc)
            }
            Type::BitInt(bits, signed) => {
                if *bits > 64 {
                    if *signed {
                        format!("__crusty_bid_fix{}ti", fc)
                    } else {
                        format!("__crusty_bid_fixuns{}ti", fc)
                    }
                } else if *signed {
                    format!("__crusty_bid_fix{}di", fc)
                } else {
                    format!("__crusty_bid_fixuns{}di", fc)
                }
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

pub(super) fn collect_expr_syms(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    e: &Expr,
    out: &mut HashSet<SymId>,
) {
    match e {
        Expr::Ident(s) => {
            out.insert(*s);
        }
        Expr::BinOp(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => {
            collect_expr_syms(ea, sa, ea.get(*a), out);
            collect_expr_syms(ea, sa, ea.get(*b), out);
        }
        Expr::UnaryOp(_, a)
        | Expr::Cast(_, a)
        | Expr::Qual(_, a)
        | Expr::Field(a, _)
        | Expr::PtrField(a, _) => {
            collect_expr_syms(ea, sa, ea.get(*a), out);
        }
        Expr::IncDec { e, .. } => {
            collect_expr_syms(ea, sa, ea.get(*e), out);
        }
        Expr::VaStart { ap: e, .. }
        | Expr::VaArg(e, _)
        | Expr::VaEnd(e)
        | Expr::ComplexPart { e, .. } => {
            collect_expr_syms(ea, sa, ea.get(*e), out);
        }
        Expr::Cond(c, a, b) => {
            collect_expr_syms(ea, sa, ea.get(*c), out);
            collect_expr_syms(ea, sa, ea.get(*a), out);
            collect_expr_syms(ea, sa, ea.get(*b), out);
        }
        Expr::Call { callee, args, .. } => {
            collect_expr_syms(ea, sa, ea.get(*callee), out);
            for a in args {
                collect_expr_syms(ea, sa, a, out);
            }
        }
        Expr::Comma(v) => {
            for x in v {
                collect_expr_syms(ea, sa, x, out);
            }
        }
        Expr::InitList(es) => {
            for en in es {
                collect_expr_syms(ea, sa, &en.value, out);
            }
        }
        Expr::CompoundLit { sym, entries: es } => {
            out.insert(*sym);
            for en in es {
                collect_expr_syms(ea, sa, &en.value, out);
            }
        }
        Expr::StmtExpr { stmts, value } => {
            for st in stmts {
                collect_stmt_syms(ea, sa, st, out);
            }
            collect_expr_syms(ea, sa, ea.get(*value), out);
        }
        Expr::ComplexLit { re, im, .. } => {
            collect_expr_syms(ea, sa, ea.get(*re), out);
            collect_expr_syms(ea, sa, ea.get(*im), out);
        }
        _ => {}
    }
}

pub(super) fn collect_stmt_syms(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    out: &mut HashSet<SymId>,
) {
    match s {
        Stmt::Decl(vs) => {
            for v in vs {
                if let Some(ref e) = v.init {
                    collect_expr_syms(ea, sa, e, out);
                }
            }
        }
        Stmt::Expr(e) | Stmt::CaseLabel(Some(e)) | Stmt::GotoExpr(e) => {
            collect_expr_syms(ea, sa, e, out)
        }
        Stmt::Return(Some(e)) => collect_expr_syms(ea, sa, e, out),
        Stmt::If { cond, then, els } => {
            collect_expr_syms(ea, sa, cond, out);
            collect_stmt_syms(ea, sa, sa.get(*then), out);
            if let Some(e) = els {
                collect_stmt_syms(ea, sa, sa.get(*e), out);
            }
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            collect_expr_syms(ea, sa, cond, out);
            collect_stmt_syms(ea, sa, sa.get(*body), out);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            if let Some(i) = init {
                collect_stmt_syms(ea, sa, sa.get(*i), out);
            }
            if let Some(c) = cond {
                collect_expr_syms(ea, sa, c, out);
            }
            if let Some(st) = step {
                collect_expr_syms(ea, sa, st, out);
            }
            collect_stmt_syms(ea, sa, sa.get(*body), out);
        }
        Stmt::Switch { tag, cases } => {
            collect_expr_syms(ea, sa, tag, out);
            for c in cases {
                collect_stmt_syms(ea, sa, &c.body, out);
            }
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            for st in v {
                collect_stmt_syms(ea, sa, st, out);
            }
        }
        Stmt::Label { body, .. } => collect_stmt_syms(ea, sa, sa.get(*body), out),
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            for o in outputs {
                collect_expr_syms(ea, sa, ea.get(o.expr), out);
            }
            for i in inputs {
                collect_expr_syms(ea, sa, ea.get(i.expr), out);
            }
        }
        Stmt::Vla { size, .. } => collect_expr_syms(ea, sa, size, out),
        _ => {}
    }
}

pub(super) fn stmt_mentions_sym(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    s: &Stmt,
    sym: SymId,
) -> bool {
    fn expr_has(
        ea: &crate::ast::AstArena<Expr>,
        sa: &crate::ast::AstArena<Stmt>,
        e: &Expr,
        sym: SymId,
    ) -> bool {
        match e {
            Expr::Ident(s) => *s == sym,
            Expr::BinOp(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => {
                expr_has(ea, sa, ea.get(*a), sym) || expr_has(ea, sa, ea.get(*b), sym)
            }
            Expr::UnaryOp(_, a)
            | Expr::Cast(_, a)
            | Expr::Qual(_, a)
            | Expr::Field(a, _)
            | Expr::PtrField(a, _) => expr_has(ea, sa, ea.get(*a), sym),
            Expr::IncDec { e, .. } => expr_has(ea, sa, ea.get(*e), sym),
            Expr::VaStart { ap: e, .. }
            | Expr::VaArg(e, _)
            | Expr::VaEnd(e)
            | Expr::ComplexPart { e, .. } => expr_has(ea, sa, ea.get(*e), sym),
            Expr::Cond(c, a, b) => {
                expr_has(ea, sa, ea.get(*c), sym)
                    || expr_has(ea, sa, ea.get(*a), sym)
                    || expr_has(ea, sa, ea.get(*b), sym)
            }
            Expr::Call { callee, args, .. } => {
                expr_has(ea, sa, ea.get(*callee), sym)
                    || args.iter().any(|a| expr_has(ea, sa, a, sym))
            }
            Expr::Comma(v) => v.iter().any(|x| expr_has(ea, sa, x, sym)),
            Expr::InitList(es) | Expr::CompoundLit { entries: es, .. } => {
                es.iter().any(|en| expr_has(ea, sa, &en.value, sym))
            }
            Expr::StmtExpr { stmts, value } => {
                stmts.iter().any(|st| stmt_mentions_sym(ea, sa, st, sym))
                    || expr_has(ea, sa, ea.get(*value), sym)
            }
            Expr::ComplexLit { re, im, .. } => {
                expr_has(ea, sa, ea.get(*re), sym) || expr_has(ea, sa, ea.get(*im), sym)
            }
            _ => false,
        }
    }
    match s {
        Stmt::Decl(vs) => vs
            .iter()
            .any(|v| v.sym == sym || v.init.as_ref().is_some_and(|e| expr_has(ea, sa, e, sym))),
        Stmt::Expr(e) | Stmt::CaseLabel(Some(e)) => expr_has(ea, sa, e, sym),
        Stmt::Return(e) => e.as_ref().is_some_and(|x| expr_has(ea, sa, x, sym)),
        Stmt::If { cond, then, els } => {
            expr_has(ea, sa, cond, sym)
                || stmt_mentions_sym(ea, sa, sa.get(*then), sym)
                || els.is_some_and(|e| stmt_mentions_sym(ea, sa, sa.get(e), sym))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            expr_has(ea, sa, cond, sym) || stmt_mentions_sym(ea, sa, sa.get(*body), sym)
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
        } => {
            init.is_some_and(|i| stmt_mentions_sym(ea, sa, sa.get(i), sym))
                || cond.as_ref().is_some_and(|c| expr_has(ea, sa, c, sym))
                || step.as_ref().is_some_and(|st| expr_has(ea, sa, st, sym))
                || stmt_mentions_sym(ea, sa, sa.get(*body), sym)
        }
        Stmt::Switch { tag, cases } => {
            expr_has(ea, sa, tag, sym)
                || cases
                    .iter()
                    .any(|c| stmt_mentions_sym(ea, sa, &c.body, sym))
        }
        Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
            v.iter().any(|st| stmt_mentions_sym(ea, sa, st, sym))
        }
        Stmt::Label { body, .. } => stmt_mentions_sym(ea, sa, sa.get(*body), sym),
        Stmt::InlineAsmExt {
            outputs, inputs, ..
        } => {
            outputs
                .iter()
                .any(|o| expr_has(ea, sa, ea.get(o.expr), sym))
                || inputs.iter().any(|i| expr_has(ea, sa, ea.get(i.expr), sym))
        }
        Stmt::Vla { sym: vs, size, .. } => *vs == sym || expr_has(ea, sa, size, sym),
        _ => false,
    }
}

pub(super) fn stmts_have_goto(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    stmts: &[Stmt],
) -> bool {
    fn has(_ea: &crate::ast::AstArena<Expr>, sa: &crate::ast::AstArena<Stmt>, s: &Stmt) -> bool {
        match s {
            Stmt::Goto { .. } | Stmt::GotoExpr(_) => true,
            Stmt::Block(v) | Stmt::Seq(v) | Stmt::VlaScope { stmts: v, .. } => {
                v.iter().any(|x| has(_ea, sa, x))
            }
            Stmt::If { then, els, .. } => {
                has(_ea, sa, sa.get(*then)) || els.is_some_and(|e| has(_ea, sa, sa.get(e)))
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => {
                has(_ea, sa, sa.get(*body))
            }
            Stmt::Label { body, .. } => has(_ea, sa, sa.get(*body)),
            _ => false,
        }
    }
    stmts.iter().any(|x| has(ea, sa, x))
}

pub(super) fn compute_liveness_intervals(
    ea: &crate::ast::AstArena<Expr>,
    sa: &crate::ast::AstArena<Stmt>,
    body: &[Stmt],
    params: &[SymId],
    cands: &[SymId],
) -> Vec<(SymId, usize, usize)> {
    let has_goto = stmts_have_goto(ea, sa, body);
    let end_all = body.len();
    let mut out = Vec::with_capacity(cands.len());
    for &sym in cands {
        let mut first = if params.contains(&sym) { Some(0) } else { None };
        let mut last = if params.contains(&sym) { 0 } else { 0 };
        for (idx, st) in body.iter().enumerate() {
            if stmt_mentions_sym(ea, sa, st, sym) {
                if first.is_none() {
                    first = Some(idx);
                }
                last = idx;
            }
        }
        if let Some(f) = first {
            if has_goto {
                last = end_all;
            }
            out.push((sym, f, last));
        }
    }
    out.sort_by_key(|&(_, f, l)| (f, l));
    out
}
