// src/parser/mod.rs - C99-ish parser with symbol table
use crate::ast::*;
use crate::backend::Target;
use crate::lexer::Tok;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

mod attr;
mod cxx;
mod decl;
mod expr;
mod inline_asm;
mod intrinsics;
mod sema;
mod stmt;
mod types;

use attr::GnuAttrs;
use types::*;

pub struct Parser {
    pub toks: Vec<Tok>,
    /// Source span per token (parallel to `toks`).
    pub tok_spans: Vec<crate::lexer::Span>,
    /// Input file name, used in diagnostics.
    pub file_name: String,
    pub pos: usize,
    pub syms: Vec<Sym>,
    pub scopes: Vec<HashMap<String, SymId>>,
    pub types: TypeInterner,
    pub expr_arena: AstArena<Expr>,
    pub stmt_arena: AstArena<Stmt>,
    pub struct_scopes: Vec<HashMap<String, TypeId>>,
    /// C23 fixed-underlying-type enums: tag -> repr type.
    pub enum_scopes: HashMap<String, TypeId>,
    pub incomplete_enums: HashSet<String>,
    pub funcs: Vec<FuncDef>,
    pub globals: Vec<GlobalVar>,
    pub frame_size: usize,
    pub in_func: bool,
    /// Target architecture for ABI layout (`sizeof`, `_Alignof`, struct layout).
    pub target: crate::backend::Target,
    /// True when plain `char` is unsigned (`__CHAR_UNSIGNED__` / `-funsigned-char`).
    pub char_unsigned: bool,
    /// Enable basic C++ parsing extensions (`namespace`, `using`, `extern "C"`, `new`/`delete`, `std::`).
    pub cxx_mode: bool,
    /// size of `long` in bytes (4 on ILP32 targets such as ARM32)
    pub long_size: usize,
    /// `static` seen by the most recent parse_type_spec call.
    last_static: bool,
    /// `_Thread_local` seen by the most recent parse_type_spec call.
    last_tls: bool,
    /// `_Alignas(N)` seen by the most recent parse_type_spec call.
    pending_align: Option<usize>,
    /// `vector_size(N)` seen in the most recent attribute skip.
    pending_vector: Option<usize>,
    /// `extern` seen by the most recent parse_type_spec call.
    last_extern: bool,
    /// C23 `auto` type deduction seen by the most recent parse_type_spec call.
    last_auto: bool,
    /// C23 `constexpr` seen by the most recent parse_type_spec call.
    last_constexpr: bool,
    /// C++20 `consteval` seen by the most recent parse_type_spec call.
    last_consteval: bool,
    /// True while inside `extern "C" { ... }` linkage specification.
    last_extern_c: bool,
    /// Active C++ namespace path stack (`namespace A { namespace B { ... } }`).
    pub(super) ns_stack: Vec<String>,
    /// Declared C++ namespaces (e.g. `"A"`, `"A::B"`).
    pub(super) namespaces: HashSet<String>,
    /// C++ namespace aliases (`namespace X = A::B;`), keyed by qualified alias name.
    pub(super) ns_aliases: HashMap<String, String>,
    /// Active `using namespace ...;` directives per lexical scope (parallel to `scopes`).
    pub(super) using_namespaces: Vec<Vec<String>>,
    /// Active `using N::x;` declarations per lexical scope.
    pub(super) using_decls: Vec<HashMap<String, SymId>>,
    /// C++11 scoped enums (`enum class Name : T { ... }`), keyed by qualified enum name.
    pub(super) scoped_enums: HashMap<String, (TypeId, HashMap<String, i64>)>,
    /// C++ `constexpr` / `consteval` functions (`SymId` -> `FuncDef` index).
    pub(super) cxx_constexpr_fns: HashMap<SymId, usize>,
    /// C++ reference kind parsed on the most recent declarator (`T&` / `T&&`).
    pub(super) last_ref_kind: RefKind,
    /// `inline` seen by the most recent parse_type_spec call.
    last_inline: bool,
    last_register: bool,
    /// `__attribute__((gnu_inline))` seen on the current declaration.
    last_gnu_inline: bool,
    eval_builtin_const_p: bool,
    last_weak: bool,
    last_alias: Option<String>,
    /// `__asm__("sym")` seen on declaration specifiers.
    last_asm_name: Option<String>,
    pub aliases: Vec<(String, String, bool)>,
    pub weak_externs: Vec<String>,
    /// File-scope linkage & type table for redeclaration checks: `(is_static, is_extern, ty)`.
    file_linkage: HashMap<String, (bool, bool, TypeId)>,
    /// `__attribute__((packed))` seen on declaration specifiers.
    pending_packed: bool,
    /// Inline function definitions `(func_idx, is_gnu_inline)` for C99 linkage.
    inline_defs: Vec<(usize, bool)>,
    /// Global names with any non-`inline` or external definition in this TU.
    non_inline_decls: std::collections::HashSet<String>,
    /// Symbols declared `constexpr` (for constness checks).
    constexpr_syms: std::collections::HashSet<SymId>,
    static_counter: usize,
    cur_func: String,
    /// VLA dimension expressions stashed by `parse_suffixes_q`.
    pending_vla: Vec<(SymId, Expr)>,
    /// Headers opened by the preprocessor, with a system-header flag.
    pub deps: Vec<(std::path::PathBuf, bool)>,
    /// Current recursive-descent nesting depth (expressions/statements).
    depth: usize,
    /// `[[gnu::...]]` and `__attribute__((...))` parsed on the current declaration specifiers.
    last_attrs: GnuAttrs,
    /// Union tags/names marked `__attribute__((transparent_union))`.
    transparent_unions: HashSet<String>,
    /// Active `__attribute__((cleanup(fn)))` scopes: `(var_sym, fn_sym)`.
    cleanup_scopes: Vec<Vec<(SymId, SymId)>>,
    /// `cleanup_scopes` depths for `break` and `continue` targets.
    break_depths: Vec<usize>,
    continue_depths: Vec<usize>,
    /// Current `#pragma pack(N)` alignment and stack.
    pack_current: Option<usize>,
    pack_stack: Vec<Option<usize>>,
    /// Active GNU `__label__` local label scopes (`orig_name -> mangled_name`).
    local_label_scopes: Vec<HashMap<String, String>>,
    /// Standard dialect from `-std` (drives feature gating).
    pub std_mode: crate::cpp::StdMode,
    /// Top-level `asm("...")` template strings, emitted verbatim.
    pub top_asm: Vec<String>,
    /// Optimisation level from `-O` (drives AST inlining; folding is always on).
    pub opt_level: u8,
    /// Token positions + types of every parameter list parsed (for
    /// generalized function definitions with parenthesized declarators).
    param_spans: Vec<(usize, Vec<TRef>)>,
    /// When set, parameter symbols are allocated for the parameter list
    /// starting at this token position (function-definition reparse).
    collect_params_at: Option<usize>,
    def_params: Vec<SymId>,
    /// Set when `_Decimal32/_Decimal64/_Decimal128` is referenced in this TU.
    uses_decimal: bool,
    uses_f128: bool,
    pub ms_anonymous_structs: bool,
    pub sanitize_ub: bool,
    pub stack_protector: bool,
    pub coverage: bool,
    /// Recorded local shadowing events: `(file, line, col, name, shadowed_line)`.
    shadow_warnings: Vec<(String, u32, u32, String, u32)>,
    /// Recorded function declarations/definitions with `()` instead of `(void)`.
    unprototyped_funcs: Vec<(String, u32, u32, String)>,
    /// Symbols referenced in function bodies prior to constant folding / inlining.
    pub(super) pre_opt_used_syms: HashSet<SymId>,
}

/// Compiler warning configuration (`-Wall`, `-Wextra`, `-Wformat`, `-Wuninitialized`,
/// `-Wshadow`, `-Wconversion`, `-Wstrict-prototypes`, `-w`, `-Wno-*`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WarnOpts {
    pub return_type: bool,
    pub format: bool,
    pub uninitialized: bool,
    pub unused_var: bool,
    pub unused_param: bool,
    pub shadow: bool,
    pub conversion: bool,
    pub strict_prototypes: bool,
    pub suppress_all: bool,
}

impl WarnOpts {
    pub fn wall() -> Self {
        Self {
            return_type: true,
            format: true,
            uninitialized: true,
            unused_var: true,
            ..Self::default()
        }
    }

    pub fn any_enabled(self) -> bool {
        !self.suppress_all
            && (self.return_type
                || self.format
                || self.uninitialized
                || self.unused_var
                || self.unused_param
                || self.shadow
                || self.conversion
                || self.strict_prototypes)
    }

    pub fn apply_flag(&mut self, flag: &str) {
        match flag {
            "-w" => self.suppress_all = true,
            "-Wall" => {
                self.return_type = true;
                self.format = true;
                self.uninitialized = true;
                self.unused_var = true;
            }
            "-Wextra" => {
                self.unused_param = true;
            }
            "-Wreturn-type" => self.return_type = true,
            "-Wno-return-type" => self.return_type = false,
            "-Wformat" => self.format = true,
            "-Wno-format" => self.format = false,
            "-Wuninitialized" | "-Wmaybe-uninitialized" => self.uninitialized = true,
            "-Wno-uninitialized" | "-Wno-maybe-uninitialized" => self.uninitialized = false,
            "-Wunused" => {
                self.unused_var = true;
                self.unused_param = true;
            }
            "-Wno-unused" => {
                self.unused_var = false;
                self.unused_param = false;
            }
            "-Wunused-variable" => self.unused_var = true,
            "-Wno-unused-variable" => self.unused_var = false,
            "-Wunused-parameter" => self.unused_param = true,
            "-Wno-unused-parameter" => self.unused_param = false,
            "-Wshadow" => self.shadow = true,
            "-Wno-shadow" => self.shadow = false,
            "-Wconversion" | "-Wsign-conversion" => self.conversion = true,
            "-Wno-conversion" | "-Wno-sign-conversion" => self.conversion = false,
            "-Wstrict-prototypes" => self.strict_prototypes = true,
            "-Wno-strict-prototypes" => self.strict_prototypes = false,
            _ => {}
        }
    }
}

/// Maximum nesting depth accepted by the recursive-descent parser.
/// Anything deeper is rejected with an error instead of overflowing
/// the host stack.
const MAX_DEPTH: usize = 8192;

#[derive(Default, Clone)]

pub(super) struct ParamList {
    types: Vec<TRef>,
    quals: Vec<QNode>,
    varargs: bool,
}

/// Slot allocation for inlined temporaries: mirrors `place_local` sizing.
impl Parser {
    pub fn intern_ty(&mut self, ty: Type) -> TypeId {
        self.types.intern(ty)
    }

    pub fn ty(&self, id: TypeId) -> &Type {
        self.types.ty(id)
    }

    pub fn tref(&self, id: TypeId) -> &TRef {
        self.types.get(id)
    }

    pub fn alloc_expr(&mut self, e: Expr) -> ExprId {
        self.expr_arena.alloc(e)
    }

    pub fn expr_ref(&self, id: ExprId) -> &Expr {
        self.expr_arena.get(id)
    }

    pub fn expr_mut(&mut self, id: ExprId) -> &mut Expr {
        self.expr_arena.get_mut(id)
    }

    pub fn alloc_stmt(&mut self, s: Stmt) -> StmtId {
        self.stmt_arena.alloc(s)
    }

    pub fn stmt_ref(&self, id: StmtId) -> &Stmt {
        self.stmt_arena.get(id)
    }

    pub fn stmt_mut(&mut self, id: StmtId) -> &mut Stmt {
        self.stmt_arena.get_mut(id)
    }

    pub fn sym_ty(&self, sym: SymId) -> &Type {
        self.types.ty(self.syms[sym].ty)
    }

    pub fn new(src: String) -> Result<Parser, String> {
        Self::new_file(src, None)
    }

    pub fn new_file(src: String, this_file: Option<std::path::PathBuf>) -> Result<Parser, String> {
        Self::new_with_includes(src, this_file, vec![])
    }

    pub fn new_with_includes(
        src: String,
        this_file: Option<std::path::PathBuf>,
        include_dirs: Vec<std::path::PathBuf>,
    ) -> Result<Parser, String> {
        Self::new_with_options(
            src,
            this_file,
            include_dirs,
            vec![],
            vec![],
            crate::backend::Target::X86_64,
            vec![],
            crate::cpp::StdMode::default_permissive(),
        )
    }

    /// Like `new_with_includes`, but applies command-line `-D`/`-U` first.
    /// `target` selects predefined macros and `long` width; `forced_includes`
    /// are the `-include` files processed before the main source.
    pub fn new_with_options(
        src: String,
        this_file: Option<std::path::PathBuf>,
        include_dirs: Vec<std::path::PathBuf>,
        defines: Vec<(String, String)>,
        undefs: Vec<String>,
        target: crate::backend::Target,
        forced_includes: Vec<std::path::PathBuf>,
        std_mode: crate::cpp::StdMode,
    ) -> Result<Parser, String> {
        let mut pp = crate::cpp::Cpp::with_target_and_std(include_dirs, target, std_mode);
        pp.set_forced_includes(forced_includes);
        for (n, v) in &defines {
            pp.define(n, v);
        }
        for n in &undefs {
            pp.undef(n);
        }
        let src = pp.run(&src, this_file.as_deref())?;
        let deps = pp.deps().to_vec();
        let file_name = this_file
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        Self::new_from_preprocessed(src, file_name, deps, target, std_mode)
    }

    pub fn new_from_preprocessed(
        src: String,
        file_name: String,
        deps: Vec<(std::path::PathBuf, bool)>,
        target: crate::backend::Target,
        std_mode: crate::cpp::StdMode,
    ) -> Result<Parser, String> {
        let (toks, tok_spans) = crate::lexer::Lexer::lex_with_spans(&src)?;
        Ok(Parser {
            toks,
            tok_spans,
            file_name,
            pos: 0,
            syms: vec![],
            scopes: vec![HashMap::new()],
            types: TypeInterner::new(),
            expr_arena: AstArena::default(),
            stmt_arena: AstArena::default(),
            struct_scopes: vec![HashMap::new()],
            enum_scopes: HashMap::new(),
            incomplete_enums: HashSet::new(),
            funcs: vec![],
            globals: vec![],
            frame_size: 0,
            in_func: false,
            target,
            char_unsigned: target.char_is_unsigned(),
            long_size: if matches!(
                target,
                crate::backend::Target::Arm | crate::backend::Target::X86
            ) {
                4
            } else {
                8
            },
            last_static: false,
            last_tls: false,
            pending_align: None,
            pending_vector: None,
            last_extern: false,
            last_auto: false,
            last_constexpr: false,
            last_consteval: false,
            last_extern_c: false,
            ns_stack: Vec::new(),
            namespaces: HashSet::new(),
            ns_aliases: HashMap::new(),
            using_namespaces: vec![Vec::new()],
            using_decls: vec![HashMap::new()],
            scoped_enums: HashMap::new(),
            cxx_constexpr_fns: HashMap::new(),
            last_ref_kind: RefKind::None,
            last_inline: false,
            last_register: false,
            last_gnu_inline: false,
            eval_builtin_const_p: false,
            last_weak: false,
            last_alias: None,
            last_asm_name: None,
            aliases: Vec::new(),
            weak_externs: Vec::new(),
            file_linkage: HashMap::new(),
            pending_packed: false,
            inline_defs: vec![],
            non_inline_decls: std::collections::HashSet::new(),
            constexpr_syms: std::collections::HashSet::new(),
            static_counter: 0,
            cur_func: String::new(),
            pending_vla: Vec::new(),
            deps,
            depth: 0,
            last_attrs: GnuAttrs::default(),
            transparent_unions: HashSet::new(),
            cleanup_scopes: Vec::new(),
            break_depths: Vec::new(),
            continue_depths: Vec::new(),
            pack_current: None,
            pack_stack: Vec::new(),
            local_label_scopes: Vec::new(),
            std_mode,
            cxx_mode: false,
            top_asm: vec![],
            opt_level: 2,
            param_spans: vec![],
            collect_params_at: None,
            def_params: vec![],
            uses_decimal: false,
            uses_f128: false,
            ms_anonymous_structs: false,
            sanitize_ub: false,
            stack_protector: false,
            coverage: false,
            shadow_warnings: vec![],
            unprototyped_funcs: vec![],
            pre_opt_used_syms: HashSet::new(),
        })
    }

    /// Gate a standard-spelled feature on the selected `-std` level.
    /// GNU modes and the permissive default allow everything; the
    /// `__`-prefixed GNU spellings are not gated (implementation namespace).
    pub(super) fn require_std(&self, min_rank: u8, feat: &str) -> Result<(), String> {
        if self.std_mode.allows(min_rank) || self.cxx_mode {
            Ok(())
        } else {
            Err(format!(
                "{} requires a newer C standard than -std={} provides",
                feat,
                self.std_mode.label()
            ))
        }
    }

    pub(super) fn is_scope_op(&self) -> bool {
        self.is_punct(":") && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == ":")
    }

    pub(super) fn skip_std_qualifier(&mut self) {
        if self.cxx_mode
            && self.is_kw("std")
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == ":")
            && matches!(self.toks.get(self.pos + 2), Some(Tok::Punct(p)) if p == ":")
        {
            self.pos += 3;
        }
    }

    // ---------- token helpers ----------
    pub fn cur(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    pub(super) fn advance(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    pub(super) fn is_punct(&self, s: &str) -> bool {
        matches!(self.cur(), Some(Tok::Punct(p)) if p == s)
    }
    pub(super) fn is_kw(&self, kw: &str) -> bool {
        matches!(self.cur(), Some(Tok::Ident(s)) if s == kw)
    }
    pub(super) fn expect_punct(&mut self, s: &str) -> Result<(), String> {
        if self.is_punct(s) {
            self.advance();
            Ok(())
        } else {
            if std::env::var_os("CRUSTY_DEBUG").is_some() {
                let lo = self.pos.saturating_sub(25);
                let hi = (self.pos + 25).min(self.toks.len());
                eprintln!(
                    "expect_punct({:?}) at {}: {:?}",
                    s,
                    self.pos,
                    &self.toks[lo..hi]
                );
            }
            Err(format!("expected '{}', found {:?}", s, self.cur()))
        }
    }
    pub(super) fn expect_ident(&mut self) -> Result<String, String> {
        match self.advance() {
            Some(Tok::Ident(s)) => Ok(s),
            other => Err(format!("expected identifier, found {:?}", other)),
        }
    }
    pub(super) fn at_end(&self) -> bool {
        self.pos >= self.toks.len()
    }

    pub(super) fn is_cpp(&self) -> bool {
        if self.cxx_mode {
            return true;
        }
        #[cfg(feature = "cxx")]
        {
            crusty_cxx::is_cxx_filename(&self.file_name)
        }
        #[cfg(not(feature = "cxx"))]
        {
            false
        }
    }
    pub fn type_size(&self, ty: &Type) -> usize {
        type_size_for(self.target, ty)
    }
    pub fn type_align(&self, ty: &Type) -> usize {
        type_align_for(self.target, ty)
    }
    pub(super) fn compute_layout(
        &self,
        fields: &[StructField],
        is_union: bool,
        packed: bool,
    ) -> Vec<FieldLayout> {
        compute_layout_for(self.target, fields, is_union, packed)
    }
    pub(super) fn struct_return_mem(&self, ty: &Type) -> bool {
        struct_return_mem_for(self.target, ty)
    }

    // ---------- symbols ----------
    pub(super) fn lookup(&self, name: &str) -> Option<SymId> {
        if self.cxx_mode {
            return self.cxx_lookup_unqualified(name);
        }
        for s in self.scopes.iter().rev() {
            if let Some(id) = s.get(name) {
                return Some(*id);
            }
        }
        None
    }
    pub(super) fn define(&mut self, name: &str, ty: Type, is_global: bool) -> SymId {
        let tid = self.intern_ty(ty);
        let id = self.syms.len();
        self.syms.push(Sym {
            name: name.to_string(),
            ty: tid,
            slot: None,
            is_func: false,
            is_typedef: false,
            is_global,
            defined: false,
            const_value: None,
            align: None,
            tls: false,
            qnode: QNode::default(),
            asm_name: None,
            is_vla: false,
            is_weak: false,
            visibility: None,
            section: None,
            is_noreturn: false,
            is_unused: false,
            is_used: false,
            is_register: false,
            decl_line: self
                .tok_spans
                .get(self.pos)
                .map(|s| s.line as u32)
                .unwrap_or(1),
            ref_kind: RefKind::None,
            param_ref_kinds: Vec::new(),
            ret_ref_kind: RefKind::None,
        });
        let (dline, dcol) = self
            .tok_spans
            .get(self.pos)
            .map(|s| (s.line as u32, s.col as u32))
            .unwrap_or((1, 1));
        if !name.is_empty() && !is_global && self.scopes.len() > 1 {
            for scope in self.scopes[..self.scopes.len() - 1].iter().rev() {
                if let Some(&old_id) = scope.get(name) {
                    if !self.syms[old_id].is_typedef && !self.syms[old_id].is_func {
                        self.shadow_warnings.push((
                            self.file_name.clone(),
                            dline,
                            dcol,
                            name.to_string(),
                            self.syms[old_id].decl_line,
                        ));
                        break;
                    }
                }
            }
        }
        if let Some(sc) = self.scopes.last_mut() {
            sc.insert(name.to_string(), id);
        }
        id
    }
    pub(super) fn typedef_of_q(&self, name: &str) -> Option<(Type, QNode, Option<usize>)> {
        let id = self.lookup(name)?;
        if self.syms[id].is_typedef {
            Some((
                self.resolve_ty(self.ty(self.syms[id].ty)),
                self.syms[id].qnode.clone(),
                self.syms[id].align,
            ))
        } else {
            None
        }
    }
    pub(super) fn struct_lookup(&self, name: &str) -> Option<&Type> {
        if let Some(id) = self
            .struct_scopes
            .iter()
            .rev()
            .find_map(|m| m.get(name).copied())
        {
            return Some(self.ty(id));
        }
        if self.cxx_mode {
            for len in (1..=self.ns_stack.len()).rev() {
                let q = format!("{}::{}", self.ns_stack[..len].join("::"), name);
                if let Some(&id) = self.struct_scopes[0].get(&q) {
                    return Some(self.ty(id));
                }
            }
            for uns in self.using_namespaces.iter().rev() {
                for ns in uns.iter().rev() {
                    let q = format!("{}::{}", ns, name);
                    if let Some(&id) = self.struct_scopes[0].get(&q) {
                        return Some(self.ty(id));
                    }
                }
            }
        }
        None
    }

    /// Resolve a `struct S` reference that was parsed before S's definition
    /// became visible (e.g. a member declared while S was only forward-
    /// declared).  Without this, `sizeof(*p)` would see the placeholder
    /// 8-byte incomplete type.
    pub fn resolve_ty(&self, ty: &Type) -> Type {
        match ty {
            Type::Struct {
                name: Some(n),
                fields: None,
                align: ref_align,
                packed: ref_packed,
                ..
            } => match self.struct_lookup(n) {
                Some(Type::Struct {
                    fields: Some(f),
                    is_union,
                    align,
                    packed,
                    ..
                }) => {
                    let merged = match (*align, *ref_align) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    Type::Struct {
                        name: Some(n.clone()),
                        fields: Some(f.clone()),
                        is_union: *is_union,
                        align: merged,
                        packed: *packed || *ref_packed,
                    }
                }
                _ => ty.clone(),
            },
            Type::Array(e, n) => Type::Array(Rc::new(self.resolve_ty(e)), *n),
            Type::Vla(e, d) => Type::Vla(Rc::new(self.resolve_ty(e)), *d),
            _ => ty.clone(),
        }
    }
    pub(super) fn va_list_type(&self) -> Type {
        match self.target {
            Target::X86_64 => Type::Array(Rc::new(Type::Ptr(Rc::new(Type::Void))), Some(3)),
            Target::Aarch64 => Type::Array(Rc::new(Type::Ptr(Rc::new(Type::Void))), Some(4)),
            Target::RiscV64 | Target::LoongArch64 | Target::Ppc64 | Target::Arm | Target::X86 => {
                Type::Ptr(Rc::new(Type::Void))
            }
        }
    }
    pub(super) fn va_area_bytes(&self) -> usize {
        match self.target {
            Target::X86_64 => 176,
            Target::Aarch64 => 192,
            Target::RiscV64 | Target::LoongArch64 | Target::Ppc64 | Target::Arm | Target::X86 => 1,
        }
    }
    pub(super) fn type_size_expr(&mut self, ty: &Type) -> Expr {
        match ty {
            Type::Vla(elem, dim) => {
                let __e1 = self.alloc_expr(Expr::Ident(*dim));
                let __e2 = self.alloc_expr(Expr::Cast(TID_I64, __e1));
                let __e3_e = self.type_size_expr(elem);
                let __e3 = self.alloc_expr(__e3_e);
                Expr::BinOp(BinOp::Mul, __e2, __e3)
            }
            Type::Array(elem, Some(n)) if crate::ast::type_has_vla(elem) => {
                let __e4 = self.alloc_expr(Expr::Int(*n as i64));
                let __e5_e = self.type_size_expr(elem);
                let __e5 = self.alloc_expr(__e5_e);
                Expr::BinOp(BinOp::Mul, __e4, __e5)
            }
            other => Expr::Int(self.type_size(&self.resolve_ty(other)) as i64),
        }
    }
    pub(super) fn define_struct(&mut self, name: &str, ty: Type, also_typedef: bool) {
        let tid = self.intern_ty(ty.clone());
        if let Some(sc) = self.struct_scopes.last_mut() {
            sc.insert(name.to_string(), tid);
        }
        if self.cxx_mode && !self.ns_stack.is_empty() {
            let q = self.cxx_qual_name(name);
            self.struct_scopes[0].insert(q, tid);
        }
        // In C, struct/union tags live in their own namespace separate from
        // variables, functions, and typedefs. Bare tag lookup without `struct`
        // is only allowed for C++ `class` or C++ source files.
        if also_typedef || self.is_cpp() {
            let id = self.define(name, ty, false);
            self.syms[id].is_typedef = true;
            self.cxx_register_ns_sym(name, id);
        }
    }
    pub(super) fn define_outer(&mut self, name: &str, ty: Type) -> SymId {
        let tid = self.intern_ty(ty);
        let idx = self.scopes.len().saturating_sub(2);
        if let Some(&prev_id) = self.scopes[idx].get(name) {
            if self.syms[prev_id].is_func {
                self.syms[prev_id].ty = tid;
                return prev_id;
            }
        }
        let id = self.syms.len();
        self.syms.push(Sym {
            name: name.to_string(),
            ty: tid,
            slot: None,
            is_func: false,
            is_typedef: false,
            is_global: true,
            defined: false,
            const_value: None,
            align: None,
            tls: false,
            qnode: QNode::default(),
            asm_name: None,
            is_vla: false,
            is_weak: false,
            visibility: None,
            section: None,
            is_noreturn: false,
            is_unused: false,
            is_used: false,
            is_register: false,
            decl_line: self
                .tok_spans
                .get(self.pos)
                .map(|s| s.line as u32)
                .unwrap_or(1),
            ref_kind: RefKind::None,
            param_ref_kinds: Vec::new(),
            ret_ref_kind: RefKind::None,
        });
        self.scopes[idx].insert(name.to_string(), id);
        id
    }

    pub(super) fn alloc_local(&mut self, name: &str, ty: Type) -> SymId {
        self.alloc_local_aligned(name, ty, None)
    }

    pub(super) fn alloc_local_aligned(
        &mut self,
        name: &str,
        ty: Type,
        align: Option<usize>,
    ) -> SymId {
        let sym = self.define(name, ty.clone(), false);
        self.place_local(sym, ty, align);
        sym
    }

    /// Compound literal with static storage duration (file scope, or
    /// inside a static object's initializer): a real .data object.
    pub(super) fn alloc_static_compound(&mut self, ty: Type, entries: Vec<InitEntry>) -> SymId {
        self.static_counter += 1;
        let name = format!(".Lcompound{}", self.static_counter);
        let sym = self.define(&name, ty, true);
        self.syms[sym].defined = true;
        self.globals.push(GlobalVar {
            sym,
            init: Some(Expr::InitList(entries)),
            is_static: true,
            tls: false,
        });
        sym
    }

    /// Give an already-defined local its stack slot (used when the name must be
    /// visible inside its own initializer, e.g. `T *p = alloc(sizeof(*p))`).
    pub(super) fn place_local(&mut self, sym: SymId, ty: Type, align: Option<usize>) {
        let nat = align_up(self.type_size(&ty), 8).max(8);
        // Effective alignment: explicit _Alignas, at least 8, and at least
        // the type's natural alignment (covers struct-level _Alignas types).
        // Only the 16-byte stack alignment is guaranteed by the frame setup;
        // wider implicit object alignment (e.g. 32/64-byte vector types) is
        // capped on the stack so aligned and plain local_addr() agree.
        let natural = self.type_align(&ty);
        let eff_align = match align {
            Some(a) => a.max(8),
            None => natural.clamp(8, 16),
        };
        let a = align.unwrap_or(8).max(8).max(eff_align);
        let sym_align = if align.is_some() || a > 8 {
            Some(a)
        } else {
            None
        };
        self.frame_size = align_up(self.frame_size, a);
        self.frame_size += align_up(nat, a);
        if sym_align.is_some() {
            self.frame_size += a;
        } // room to align down
        self.syms[sym].ty = self.intern_ty(ty);
        self.syms[sym].slot = Some(self.frame_size);
        self.syms[sym].align = sym_align;
    }

    /// Location (`file:line:col`) of the current token, for diagnostics.
    pub fn cur_loc(&self) -> String {
        let sp = self
            .tok_spans
            .get(self.pos)
            .or_else(|| self.tok_spans.last());
        match sp {
            Some(sp) if !self.file_name.is_empty() => {
                format!("{}:{}:{}", self.file_name, sp.line, sp.col)
            }
            Some(sp) => format!("line {}, column {}", sp.line, sp.col),
            None => self.file_name.clone(),
        }
    }

    // ---------- top level ----------
    pub fn parse_program(&mut self) -> Result<(), String> {
        match self.parse_program_inner() {
            Ok(()) => Ok(()),
            Err(e) => {
                let loc = self.cur_loc();
                if loc.is_empty() {
                    Err(e)
                } else {
                    Err(format!("{} (at {})", e, loc))
                }
            }
        }
    }

    pub(super) fn consume_pragmas(&mut self) {
        while let Some(Tok::Ident(kw)) = self.cur().cloned() {
            match kw.as_str() {
                "__crusty_pragma_pack" => {
                    self.advance();
                    if self.is_punct("(") {
                        self.advance();
                        let mut toks = Vec::new();
                        let mut depth = 1i32;
                        while !self.at_end() && depth > 0 {
                            if self.is_punct("(") {
                                depth += 1;
                            } else if self.is_punct(")") {
                                depth -= 1;
                                if depth == 0 {
                                    self.advance();
                                    break;
                                }
                            }
                            if let Some(t) = self.cur().cloned() {
                                toks.push(t);
                            }
                            self.advance();
                        }
                        if toks.is_empty() {
                            self.pack_current = None;
                        } else {
                            let is_push =
                                matches!(toks.first(), Some(Tok::Ident(s)) if s == "push");
                            let is_pop = matches!(toks.first(), Some(Tok::Ident(s)) if s == "pop");
                            let num = toks.iter().rev().find_map(|t| match t {
                                Tok::Int(v) if *v > 0 && (*v as usize).is_power_of_two() => {
                                    Some(*v as usize)
                                }
                                Tok::UInt(v) if *v > 0 && (*v as usize).is_power_of_two() => {
                                    Some(*v as usize)
                                }
                                _ => None,
                            });
                            if is_push {
                                self.pack_stack.push(self.pack_current);
                                if let Some(n) = num {
                                    self.pack_current = Some(n);
                                }
                            } else if is_pop {
                                self.pack_current = self.pack_stack.pop().flatten();
                            } else if let Some(n) = num {
                                self.pack_current = Some(n);
                            }
                        }
                    }
                }
                "__crusty_pragma_weak" => {
                    self.advance();
                    if self.is_punct("(") {
                        self.advance();
                        let mut toks = Vec::new();
                        let mut depth = 1i32;
                        while !self.at_end() && depth > 0 {
                            if self.is_punct("(") {
                                depth += 1;
                            } else if self.is_punct(")") {
                                depth -= 1;
                                if depth == 0 {
                                    self.advance();
                                    break;
                                }
                            }
                            if let Some(t) = self.cur().cloned() {
                                toks.push(t);
                            }
                            self.advance();
                        }
                        if toks.len() == 3 && toks[1] == Tok::Punct("=".into()) {
                            if let (Tok::Ident(a), Tok::Ident(b)) = (&toks[0], &toks[2]) {
                                self.aliases.push((a.clone(), b.clone(), true));
                            }
                        } else if let Some(Tok::Ident(s)) = toks.first() {
                            self.weak_externs.push(s.clone());
                            if let Some(&id) = self.scopes[0].get(s) {
                                self.syms[id].is_weak = true;
                            }
                        }
                    }
                }
                "__crusty_pragma_ctrl" => {
                    self.advance();
                    self.skip_attr_parens();
                }
                _ => break,
            }
        }
    }

    pub(super) fn parse_program_inner(&mut self) -> Result<(), String> {
        while !self.at_end() {
            self.consume_pragmas();
            if self.at_end() {
                break;
            }
            if self.is_punct(";") {
                self.advance();
                continue;
            }
            self.parse_item()?;
        }
        // Tentative definitions (`static const T tab[];` followed by an
        // initialised definition) must only produce one symbol, as GCC does.
        // Symbols are looked up by name because a redefinition allocates a
        // fresh SymId.
        let names: Vec<String> = self
            .globals
            .iter()
            .map(|g| self.syms[g.sym].link_name().to_string())
            .collect();
        let initialized: HashSet<&str> = self
            .globals
            .iter()
            .zip(&names)
            .filter(|(g, _)| g.init.is_some())
            .map(|(_, n)| n.as_str())
            .collect();
        let mut emitted: HashSet<String> = HashSet::new();
        let mut keep = vec![true; self.globals.len()];
        for (i, g) in self.globals.iter().enumerate() {
            if g.init.is_some() {
                continue;
            }
            if initialized.contains(names[i].as_str()) || !emitted.insert(names[i].clone()) {
                keep[i] = false;
            }
        }
        let mut idx = 0;
        self.globals.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
        // Resolve C99 `inline` linkage: pure inline definitions (no external
        // declaration or non-gnu_inline `extern inline` in this TU) emit with
        // internal linkage so shared header helpers link cleanly across TUs.
        for &(fidx, gnu_inline) in &self.inline_defs {
            let lname = self.funcs[fidx].name.clone();
            if gnu_inline || !self.non_inline_decls.contains(&lname) {
                self.funcs[fidx].is_static = true;
            }
        }
        if self.uses_decimal {
            #[cfg(feature = "decimal")]
            self.inject_rt_c("<decimal_rt>", crate::decimal_rt::DECIMAL_RT_C)?;
            #[cfg(not(feature = "decimal"))]
            return Err(
                "_Decimal32/64/128 support is disabled (rebuild with `--features decimal`)".into(),
            );
        }
        if self.uses_f128 {
            self.inject_rt_c("<f128_rt>", crate::f128_rt::F128_RT_C)?;
        }
        if self.sanitize_ub {
            self.inject_rt_c("<ubsan_rt>", crate::sanitize_rt::UBSAN_RT_C)?;
        }
        if self.stack_protector
            && !self.scopes[0]
                .get("__stack_chk_fail")
                .is_some_and(|&id| self.syms[id].defined)
            && !self.scopes[0]
                .get("__stack_chk_guard")
                .is_some_and(|&id| self.syms[id].defined)
        {
            self.inject_rt_c("<stack_chk_rt>", crate::sanitize_rt::STACK_CHK_RT_C)?;
        }
        if self.coverage {
            self.inject_rt_c("<cov_rt>", crate::sanitize_rt::COV_RT_C)?;
        }
        self.record_pre_opt_used_syms();
        if self.opt_level >= 1 {
            self.fold_program();
        }
        self.inline_program();
        self.eval_builtin_const_p = true;
        self.record_pre_opt_used_syms();
        if self.opt_level >= 1 {
            self.fold_program();
        }
        self.check_program()?;
        Ok(())
    }

    /// Lazily parse a self-contained runtime helper source into this TU.
    pub(super) fn inject_rt_c(&mut self, tag: &str, src: &str) -> Result<(), String> {
        let (rt_toks, rt_spans) = crate::lexer::Lexer::lex_with_spans(src)?;
        let saved_toks = std::mem::replace(&mut self.toks, rt_toks);
        let saved_spans = std::mem::replace(&mut self.tok_spans, rt_spans);
        let saved_pos = std::mem::replace(&mut self.pos, 0);
        let saved_file = std::mem::replace(&mut self.file_name, tag.to_string());
        let res = (|| {
            while !self.at_end() {
                if self.is_punct(";") {
                    self.advance();
                    continue;
                }
                self.parse_item()?;
            }
            Ok(())
        })();
        self.toks = saved_toks;
        self.tok_spans = saved_spans;
        self.pos = saved_pos;
        self.file_name = saved_file;
        res
    }
}
