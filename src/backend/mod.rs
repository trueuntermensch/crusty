// src/backend/mod.rs - target backends
use crate::ast::Type;

pub mod aarch64;
pub mod arm;
pub mod x86_64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    X86_64,
    Aarch64,
    Arm,
}

impl Target {
    pub fn parse(s: &str) -> Option<Target> {
        match s {
            "x86_64" | "x86-64" | "amd64" | "x86" => Some(Target::X86_64),
            "aarch64" | "arm64" => Some(Target::Aarch64),
            "arm" | "arm32" | "armv7" | "armv7a" => Some(Target::Arm),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Target::X86_64 => "x86_64",
            Target::Aarch64 => "aarch64",
            Target::Arm => "arm",
        }
    }
    pub fn default_linker(&self) -> &'static str {
        match self {
            Target::X86_64 => "cc",
            Target::Aarch64 => "aarch64-linux-gnu-gcc",
            Target::Arm => "arm-linux-gnueabihf-gcc",
        }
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
}

pub trait Backend {
    fn emit(&mut self, s: String);
    fn asm(&self) -> &Vec<String>;

    /// bytes per value pushed on the machine stack
    fn slot(&self) -> usize;
    /// required stack alignment of the function frame
    fn frame_align(&self) -> usize;

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool);
    fn func_end(&mut self, name: &str);
    fn params(&mut self, params: &[(usize, Arg)], varargs: bool);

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

    fn imm(&mut self, v: i64);
    fn imm_bits(&mut self, v: u64);
    fn str_addr(&mut self, label: &str);
    fn local_addr(&mut self, slot: usize);
    /// Address of a local aligned down to `n` bytes (x86-64 realigns; others = local_addr).
    fn local_addr_aligned(&mut self, slot: usize, n: usize) { let _ = n; self.local_addr(slot); }
    fn global_addr(&mut self, name: &str);
    /// Address of a function (PIE-safe: through the GOT where needed).
    fn func_addr(&mut self, name: &str) { self.global_addr(name); }
    fn local_load(&mut self, slot: usize);
    fn local_store(&mut self, slot: usize);
    fn global_load(&mut self, name: &str);
    fn global_store(&mut self, name: &str);

    fn add_const(&mut self, off: usize);
    fn add_scaled(&mut self, scale: usize);
    fn load_ind(&mut self, ty: &Type);
    fn store_ind(&mut self, ty: &Type);

    /// Number of callee-saved registers available for locals (0 = none).
    fn nregs(&self) -> usize {
        0
    }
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
}
