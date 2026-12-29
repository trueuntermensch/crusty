// src/backend/mod.rs - target backends
use crate::ast::Type;

// PIC is a per-backend setting (see `X86_64::with_pic`), not global state.

#[cfg(feature = "aarch64")]
pub mod aarch64;
#[cfg(feature = "arm")]
pub mod arm;
#[cfg(feature = "i386")]
pub mod i386;
#[cfg(feature = "loongarch64")]
pub mod loongarch64;
#[cfg(feature = "ppc64le")]
pub mod ppc64;
#[cfg(feature = "riscv64")]
pub mod riscv64;
#[cfg(feature = "x86_64")]
pub mod x86_64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    X86_64,
    Aarch64,
    Arm,
    X86,
    RiscV64,
    LoongArch64,
    Ppc64,
}

impl Target {
    pub fn parse(s: &str) -> Option<Target> {
        match s {
            "x86_64" | "x86-64" | "amd64" => Some(Target::X86_64),
            "aarch64" | "arm64" => Some(Target::Aarch64),
            "arm" | "arm32" | "armv7" | "armv7a" => Some(Target::Arm),
            "x86" | "i386" | "i486" | "i586" | "i686" => Some(Target::X86),
            "riscv64" => Some(Target::RiscV64),
            "loongarch64" | "loongarch" => Some(Target::LoongArch64),
            "ppc64le" | "ppc64" | "ppc" | "powerpc64le" | "powerpc64" | "powerpc" => {
                Some(Target::Ppc64)
            }
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Target::X86_64 => "x86_64",
            Target::Aarch64 => "aarch64",
            Target::Arm => "arm",
            Target::X86 => "i386",
            Target::RiscV64 => "riscv64",
            Target::LoongArch64 => "loongarch64",
            Target::Ppc64 => "ppc64le",
        }
    }
    pub fn is_enabled(&self) -> bool {
        match self {
            Target::X86_64 => cfg!(feature = "x86_64"),
            Target::Aarch64 => cfg!(feature = "aarch64"),
            Target::Arm => cfg!(feature = "arm"),
            Target::X86 => cfg!(feature = "i386"),
            Target::RiscV64 => cfg!(feature = "riscv64"),
            Target::LoongArch64 => cfg!(feature = "loongarch64"),
            Target::Ppc64 => cfg!(feature = "ppc64le"),
        }
    }
    pub fn default_linker(&self) -> &'static str {
        match self {
            Target::X86_64 => "cc",
            Target::Aarch64 => "aarch64-linux-gnu-gcc",
            Target::Arm => "arm-linux-gnueabihf-gcc",
            Target::X86 => "gcc",
            Target::RiscV64 => "riscv64-linux-gnu-gcc",
            Target::LoongArch64 => "loongarch64-linux-gnu-gcc",
            Target::Ppc64 => "powerpc64le-linux-gnu-gcc",
        }
    }
    /// True when plain `char` is unsigned by default under the target ABI.
    pub fn char_is_unsigned(&self) -> bool {
        matches!(
            self,
            Target::Aarch64 | Target::Arm | Target::RiscV64 | Target::Ppc64
        )
    }
    /// True when `long double` uses IEEE 754 binary128 (16 bytes) under the target ABI.
    pub fn has_ieee_f128(&self) -> bool {
        matches!(
            self,
            Target::Aarch64 | Target::RiscV64 | Target::LoongArch64 | Target::Ppc64
        )
    }
}

pub fn is_sse(ty: &Type) -> bool {
    matches!(ty, Type::F64)
}

/// One eightbyte of an argument list. `mem` forces the value onto the stack
/// (structs larger than 16 bytes are passed in memory per the SysV ABI).
#[derive(Debug, Clone)]
pub struct Arg {
    pub ty: Type,
    pub mem: bool,
    /// Non-zero for the lanes of one by-value aggregate: all of them must be
    /// passed in registers or all on the stack.
    pub group: u32,
}

/// Local per-object replacement label for an `__int128` runtime helper.
/// Keeps generated objects free of libgcc/GNU helper references.
pub fn i128_helper_label(name: &str) -> &str {
    match name {
        "__multi3" => ".Lcrc_mul128",
        "__divti3" => ".Lcrc_sdiv128",
        "__udivti3" => ".Lcrc_udiv128",
        "__modti3" => ".Lcrc_smod128",
        "__umodti3" => ".Lcrc_umod128",
        "__ashlti3" => ".Lcrc_ashl128",
        "__lshrti3" => ".Lcrc_lshr128",
        "__ashrti3" => ".Lcrc_ashr128",
        other => other,
    }
}

/// Target-aware variant: on x86_64 uses non-`.L` local ELF function symbols
/// with `.type @function` / `.size` so `objtool` recognises them as functions.
pub fn i128_helper_label_for(target: Target, name: &str) -> &str {
    if target == Target::X86_64 {
        match name {
            "__multi3" => "__crc_mul128",
            "__divti3" => "__crc_sdiv128",
            "__udivti3" => "__crc_udiv128",
            "__modti3" => "__crc_smod128",
            "__umodti3" => "__crc_umod128",
            "__ashlti3" => "__crc_ashl128",
            "__lshrti3" => "__crc_lshr128",
            "__ashrti3" => "__crc_ashr128",
            other => other,
        }
    } else {
        i128_helper_label(name)
    }
}

pub trait Backend {
    fn emit(&mut self, s: String);
    fn asm(&self) -> &Vec<String>;

    /// bytes per value pushed on the machine stack
    fn slot(&self) -> usize;
    /// required stack alignment of the function frame
    fn frame_align(&self) -> usize;

    /// ELF `.section` / `.type` directive prefix (`@` on most targets, `%` on ARM).
    fn elf_type_prefix(&self) -> char {
        '@'
    }
    /// Assembly pointer-sized data directive (`.quad` on 64-bit, `.long` on 32-bit).
    fn ptr_directive(&self) -> &'static str {
        ".quad"
    }
    /// Pointer alignment in bytes (`8` on 64-bit, `4` on 32-bit).
    fn ptr_align(&self) -> usize {
        8
    }
    /// Canonicalize an inline-asm register name for conflict/clobber matching.
    fn asm_canonical_reg(&self, r: &str) -> String {
        r.trim().trim_start_matches('%').to_ascii_lowercase()
    }
    /// Format a GP register name for an inline-asm operand.
    fn asm_gp_name(&self, root: &str, ty_size: usize, modc: Option<char>) -> String;
    /// Format a memory operand `[scratch]` / `(%scratch)` for inline asm.
    fn asm_mem_text(&self, scratch: &str) -> String;
    /// Format an immediate operand for inline asm.
    fn asm_imm_text(&self, v: i128) -> String;
    /// Emit an instruction moving `reg` into the primary accumulator.
    fn asm_move_reg_to_acc(&self, reg: &str) -> String;
    /// Emit an instruction moving the primary accumulator into `reg` (if not already there).
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String>;
    /// Load a 16-byte SIMD vector from the address in the accumulator into the ABI vector return register.
    fn vec16_load_from_acc(&mut self);

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool);
    fn func_end(&mut self, name: &str);
    fn params(&mut self, params: &[(usize, Arg)], varargs: bool);
    /// Optional fast path (x86-64): lanes listed here are moved straight
    /// from their incoming register/stack slot into an allocated callee
    /// register instead of being stored to their stack slot first.
    /// Entries are (lane index, CREGS index, FREGS index).
    fn reg_param_plan(&mut self, _plan: &[(usize, Option<usize>, Option<usize>)]) {}
    /// Optional fast path (x86-64): number of callee-saved xmm const
    /// registers (xmm12..) holding loop-invariant FP constants; saved
    /// in the prologue and restored in the epilogue.
    fn set_nconst_regs(&mut self, _n: usize) {}
    fn fconst_save(&mut self) {}
    fn fconst_restore(&mut self) {}
    /// Optional fast path (x86-64): frameless mode — no %rbp setup when
    /// the function never addresses a stack slot.
    fn set_no_frame(&mut self, _on: bool) {}
    /// Variadic register-save reserve above frame base (`0` when fixed-arg or unused).
    fn set_va_save(&mut self, _bytes: usize) {}

    /// Spill incoming argument registers into the 176-byte SysV register save
    /// area at local slot `area` (variadic function prologue).
    fn va_save_regs(&mut self, _area: usize) {}
    /// Initialise a 24-byte `va_list` state at `state`; `acc` holds the address
    /// of the destination `va_list` variable. Leaves the state address in `acc`.
    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, _area: usize) {}
    /// `va_copy`: source pointer is on top of the stack, `acc` = address of
    /// destination variable.
    fn va_copy_state(&mut self, _state: usize) {}
    /// `va_arg`: `acc` holds the `va_list` state pointer; leaves the fetched
    /// value in `acc` (bit pattern for floating point).
    fn va_arg_fetch(&mut self, _ty: &Type) {}

    /// Emit a permanent trap instruction (`__builtin_trap`).
    fn trap(&mut self) {
        self.emit("ud2".into());
    }

    fn imm(&mut self, v: i64);
    fn imm_bits(&mut self, v: u64);
    fn str_addr(&mut self, label: &str);
    fn local_addr(&mut self, slot: usize);
    /// Address of a local aligned down to `n` bytes (x86-64 realigns; others = local_addr).
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        let _ = n;
        self.local_addr(slot);
    }
    fn global_addr(&mut self, name: &str);
    /// Address of a function (PIE-safe: through the GOT where needed).
    fn func_addr(&mut self, name: &str) {
        self.global_addr(name);
    }
    fn local_load(&mut self, slot: usize);
    fn local_store(&mut self, slot: usize);
    fn global_load(&mut self, name: &str);
    fn global_store(&mut self, name: &str);

    fn add_const(&mut self, off: usize);
    fn add_scaled(&mut self, scale: usize);
    fn load_ind(&mut self, ty: &Type);
    fn store_ind(&mut self, ty: &Type);
    /// Pop address from stack top and store `acc` into `*addr`.
    fn store_ind_addr_top(&mut self, ty: &Type);
    /// acc = current stack pointer.
    fn stack_addr(&mut self);
    /// acc = thread-local address of global `name` (TLS model is
    /// target-specific: initial-exec on x86-64, global-dynamic elsewhere).
    fn tls_addr(&mut self, name: &str) {
        let _ = name;
        panic!("TLS access not supported on this target")
    }
    // ---- scalar atomics (`__atomic_*` builtins) ----
    // Entry contract: acc = address, second register = operand value
    // (already popped by the caller). Exit: acc = result (old value for
    // exchange/fetch, address for store, 0/1 for cas). `atomic_cas`
    // additionally expects the expected-value address on top of the
    // machine stack; it is not consumed by the backend.
    fn atomic_load(&mut self, ty: &Type) {
        let _ = ty;
        panic!("atomic load not supported on this target")
    }
    fn atomic_store(&mut self, ty: &Type) {
        let _ = ty;
        panic!("atomic store not supported on this target")
    }
    fn atomic_exchange(&mut self, ty: &Type) {
        let _ = ty;
        panic!("atomic exchange not supported on this target")
    }
    fn atomic_fetch_op(&mut self, op: crate::ast::BinOp, ty: &Type) {
        let _ = (op, ty);
        panic!("atomic fetch-op not supported on this target")
    }
    fn atomic_cas(&mut self, ty: &Type) {
        let _ = ty;
        panic!("atomic compare-exchange not supported on this target")
    }
    // ---- 128-bit integer libcalls (libgcc __*ti3) ----
    // Non-shift entry: acc = address of operand b temp, machine stack
    // top = address of operand a temp (backend consumes that slot).
    // Shift entry: acc = shift count, stack top = operand a address
    // (backend consumes that slot).
    // Exit: acc = address of a fresh 16-byte result temp.
    fn i128_libcall(&mut self, _name: &str, _shift: bool) {
        panic!("128-bit libcalls not supported on this target")
    }
    /// acc = double bits -> acc = 128-bit temp address.
    fn i128_from_double(&mut self, _signed: bool) {
        panic!("double->i128 conversion not supported on this target")
    }
    /// acc = 128-bit temp address -> acc = double bits.
    fn i128_to_double(&mut self, _signed: bool) {
        panic!("i128->double conversion not supported on this target")
    }

    /// Number of callee-saved registers available for locals (0 = none).
    fn nregs(&self) -> usize {
        0
    }
    fn supports_tail_call(&self) -> bool {
        false
    }
    fn tail_call(&mut self, _name: &str) {}
    fn set_nregs(&mut self, _n: usize) {}
    fn reg_load(&mut self, _i: usize) {}
    fn reg_store(&mut self, _i: usize) {}
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        self.reg_load(i);
        self.push();
        self.imm(delta);
        self.pop_second();
        self.binop(crate::ast::BinOp::Add, false, &crate::ast::Type::I64);
        self.reg_store(i);
    }

    /// Number of XMM registers available for `double` locals (0 = none).
    fn nfregs(&self) -> usize {
        0
    }
    fn set_nfregs(&mut self, _n: usize) {}
    /// Load XMM reg `i` into the accumulator (as bit pattern).
    fn freg_load(&mut self, _i: usize) {}
    /// Store the accumulator (bit pattern) into XMM reg `i`.
    fn freg_store(&mut self, _i: usize) {}
    /// Spill/reload XMM reg `i` to/from a stack slot (for calls).
    fn freg_save(&mut self, _i: usize, _slot: usize) {}
    fn freg_restore(&mut self, _i: usize, _slot: usize) {}
    /// Normalize the accumulator to `_Bool` 0/1.
    fn bool_normalize(&mut self) {}
    /// Round a `double` accumulator down to single precision and back.
    fn f32_round(&mut self) {}
    /// Allocate `acc` bytes (rounded to 16) on the stack; acc = new stack ptr.
    fn alloca(&mut self);
    /// Restore stack pointer to the address held in `acc`.
    fn stack_restore(&mut self);

    fn push(&mut self);
    fn pop_second(&mut self);
    fn drop_slots(&mut self, n: usize);
    fn peek(&mut self);

    /// Add `delta` to a local slot. Backends may lower this to a
    /// single memory-destination instruction.
    fn add_const_to(&mut self, slot: usize, delta: i64) {
        self.local_load(slot);
        self.push();
        self.imm(delta);
        self.pop_second();
        self.binop(crate::ast::BinOp::Add, false, &crate::ast::Type::I64);
        self.local_store(slot);
    }

    fn binop(&mut self, op: crate::ast::BinOp, double: bool, ty: &Type);
    fn compare(&mut self, op: crate::ast::BinOp, double: bool, ty: &Type);
    fn neg(&mut self, ty: &Type);
    fn logical_not(&mut self);
    fn bit_not(&mut self);
    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type);
    fn assign_op(&mut self, op: crate::ast::AssignOp, ty: &Type);
    /// Copy `size` bytes from `second` to `acc`, then `acc` = destination.
    /// On entry: acc = dst, second = src.
    fn copy_ind(&mut self, ty: &Type);
    fn cast(&mut self, from: &Type, to: &Type);

    fn label(&mut self, l: &str);
    fn jmp(&mut self, l: &str);
    fn jmp_acc(&mut self);
    fn jump_if_zero(&mut self, l: &str);
    fn jump_if_nonzero(&mut self, l: &str);

    /// Reserve stack space for outgoing stack arguments. Returns reserved bytes.
    fn call_pre(&mut self, args: &[Arg], sp_off: usize, varargs: bool, indirect: bool) -> usize;
    fn call_direct(&mut self, name: &str, args: &[Arg], varargs: bool);
    /// Callee value was pushed before call_pre().
    fn call_indirect(&mut self, args: &[Arg], varargs: bool);
    fn after_call(&mut self, ret: &Type);
    fn ret(&mut self, ret: &Type);
    fn finish(&mut self) {}

    // ---- x87 `long double` (80-bit) support, used only when supported ----
    /// True when `Type::F80` is a real 80-bit x87 value. `long double`
    /// values live in 16-byte stack temporaries addressed by the accumulator.
    fn f80_supported(&self) -> bool {
        false
    }
    /// acc = address of an 80-bit value; allocate a 16-byte temporary copy and
    /// leave its address in acc.
    fn f80_copy_to_temp(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// Two addresses were pushed (left then right, each below its 16-byte
    /// temporary); consume both temporaries and leave one result temporary.
    fn f80_binop(&mut self, _op: crate::ast::BinOp) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// Same stack layout as `f80_binop`; leaves an `int` (0/1) in acc.
    fn f80_cmp(&mut self, _op: crate::ast::BinOp) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of an 80-bit temporary; negate it in place.
    fn f80_neg(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of an 80-bit temporary; add or subtract 1.0 in place.
    fn f80_inc(&mut self, _inc: bool) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = integer; leave an 80-bit temporary.
    fn f80_from_int(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = double bit pattern; leave an 80-bit temporary.
    fn f80_from_double(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of an 80-bit temporary; consume it, leave an integer.
    fn f80_to_int(&mut self, _signed: bool) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of an 80-bit temporary; consume it, leave double bits.
    fn f80_to_double(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = destination address; the source temporary address is on the
    /// stack and is popped. The result stays as the expression temporary.
    fn f80_store_ind(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of an 80-bit temporary (top of stack); replace it with
    /// the two 8-byte argument slots (low half first).
    fn f80_arg_push(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// acc = address of a temporary; load it into st0 and free the temporary.
    fn f80_return(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// st0 holds a return value; store it in a new temporary, address in acc.
    fn f80_after_call(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
    /// Store the result temporary (top of stack) through the address slot
    /// below it (at 16(%rsp)), then drop that slot.
    fn f80_store_below(&mut self) {
        panic!("80-bit long double (f80) not supported on this target")
    }
}
