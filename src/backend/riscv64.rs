// src/backend/riscv64.rs - RISC-V 64 (LP64D, RV64GC) backend.
// Mirrors the AArch64 backend's virtual-machine contract:
//   acc    = a0
//   second = a1 (loaded by pop_second)
//   third/scratch = a2, t0, t1
//   fp = s0, sp = sp
// Locals live at [s0-(16+slot)]; the 16-byte prologue block holds
// ra at [s0] and the saved s0 at [s0+8]; incoming stack args are
// based at s0+16. Slots are 16 bytes (push stores only a0).

use super::{is_sse, Arg, Backend};
use crate::ast::*;

const RV_CREGS: [&str; 4] = ["s1", "s2", "s3", "s4"];
const RV_FREGS: [&str; 4] = ["fs0", "fs1", "fs2", "fs3"];
const RV_FCONST: [&str; 4] = ["fs4", "fs5", "fs6", "fs7"];

pub struct RiscV64 {
    asm: Vec<String>,
    ctr: usize,
    va_save: usize,
    va_gp: u32,
    va_stack: usize,
    nregs: usize,
    nfregs: usize,
    nconst_regs: usize,
    extra_off: usize,
    no_frame: bool,
    frameless: bool,
    need_i128_helpers: bool,
}

#[derive(Default)]
struct Plan {
    int: Vec<Option<usize>>,
    dbl: Vec<Option<usize>>,
    stack: Vec<Option<usize>>,
    ic: usize,
    nstack: usize,
}

fn is_dbl(ty: &Type) -> bool {
    is_sse(ty) || matches!(ty, Type::F32)
}

fn plan(args: &[Arg]) -> Plan {
    let mut p = Plan {
        int: vec![None; args.len()],
        dbl: vec![None; args.len()],
        stack: vec![None; args.len()],
        ic: 0,
        nstack: 0,
    };
    let (mut ic, mut dc, mut st) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.mem {
            p.stack[i] = Some(st);
            st += 1;
            i += 1;
            continue;
        }
        if a.group != 0 {
            let g = a.group;
            let mut j = i;
            while j < args.len() && args[j].group == g {
                j += 1;
            }
            let ni = args[i..j].iter().filter(|x| !is_dbl(&x.ty)).count();
            let nd = (j - i) - ni;
            if ic + ni <= 8 && dc + nd <= 8 {
                for k in i..j {
                    if is_dbl(&args[k].ty) {
                        p.dbl[k] = Some(dc);
                        dc += 1;
                    } else {
                        p.int[k] = Some(ic);
                        ic += 1;
                    }
                }
            } else {
                for k in i..j {
                    p.stack[k] = Some(st);
                    st += 1;
                }
            }
            i = j;
            continue;
        }
        if is_dbl(&a.ty) {
            if dc < 8 {
                p.dbl[i] = Some(dc);
                dc += 1;
            } else {
                p.stack[i] = Some(st);
                st += 1;
            }
        } else if ic < 8 {
            p.int[i] = Some(ic);
            ic += 1;
        } else {
            p.stack[i] = Some(st);
            st += 1;
        }
        i += 1;
    }
    p.ic = ic;
    p.nstack = st;
    p
}

fn reserved(args: &[Arg]) -> usize {
    let p = plan(args);
    let mut r = p.stack.iter().filter(|s| s.is_some()).count() * 8;
    if r % 16 != 0 {
        r += 8;
    }
    r
}

impl RiscV64 {
    pub fn new() -> RiscV64 {
        RiscV64 {
            asm: Vec::new(),
            ctr: 0,
            va_save: 0,
            va_gp: 0,
            va_stack: 0,
            nregs: 0,
            nfregs: 0,
            nconst_regs: 0,
            extra_off: 0,
            no_frame: false,
            frameless: false,
            need_i128_helpers: false,
        }
    }
    fn update_extra_off(&mut self) {
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        let f = if self.nfregs == 0 {
            0
        } else if self.nfregs <= 2 {
            16
        } else {
            32
        };
        let c = if self.nconst_regs == 0 {
            0
        } else if self.nconst_regs <= 2 {
            16
        } else {
            32
        };
        self.extra_off = g + f + c;
    }
    fn save_callee_regs(&mut self) {
        for i in 0..self.nregs {
            self.e(format!("sd {}, -{}(s0)", RV_CREGS[i], 8 * (i + 1)));
        }
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nfregs {
            self.e(format!("fsd {}, -{}(s0)", RV_FREGS[i], g + 8 * (i + 1)));
        }
        let f = if self.nfregs == 0 {
            0
        } else if self.nfregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nconst_regs {
            self.e(format!(
                "fsd {}, -{}(s0)",
                RV_FCONST[i],
                g + f + 8 * (i + 1)
            ));
        }
    }
    fn restore_callee_regs(&mut self) {
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        let f = if self.nfregs == 0 {
            0
        } else if self.nfregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nconst_regs {
            self.e(format!(
                "fld {}, -{}(s0)",
                RV_FCONST[i],
                g + f + 8 * (i + 1)
            ));
        }
        for i in 0..self.nfregs {
            self.e(format!("fld {}, -{}(s0)", RV_FREGS[i], g + 8 * (i + 1)));
        }
        for i in 0..self.nregs {
            self.e(format!("ld {}, -{}(s0)", RV_CREGS[i], 8 * (i + 1)));
        }
    }

    fn e(&mut self, s: impl Into<String>) {
        self.asm.push(s.into());
    }

    fn lbl(&mut self) -> String {
        self.ctr += 1;
        format!(".Lx{}", self.ctr)
    }

    /// reg = s0 - off (off is a small positive frame offset).
    fn off_reg(&mut self, reg: &str, off: usize) {
        let off = off + self.extra_off;
        if off <= 2047 {
            self.e(format!("addi {}, s0, -{}", reg, off));
        } else {
            self.e(format!("li t1, {}", off));
            self.e(format!("sub {}, s0, t1", reg));
        }
    }

    fn add_sp(&mut self, bytes: i64) {
        if bytes == 0 {
            return;
        }
        if (-2048..=2047).contains(&bytes) {
            self.e(format!("addi sp, sp, {}", bytes));
        } else {
            self.e(format!("li t0, {}", bytes));
            self.e("add sp, sp, t0");
        }
    }

    fn sub_sp(&mut self, bytes: usize) {
        self.add_sp(-(bytes as i64));
    }

    fn setup_call(&mut self, args: &[Arg]) -> usize {
        let p = plan(args);
        let n = args.len();
        for i in 0..n {
            let src = 16 * (n - 1 - i);
            if let Some(k) = p.dbl[i] {
                self.e(format!("fld f{}, {}(sp)", k + 10, src));
            } else if let Some(k) = p.int[i] {
                self.e(format!("ld a{}, {}(sp)", k, src));
            } else if let Some(j) = p.stack[i] {
                self.e(format!("ld t0, {}(sp)", src));
                self.e(format!("sd t0, {}(sp)", 16 * n + 8 * j));
            }
        }
        16 * n
    }
}

impl Default for RiscV64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for RiscV64 {
    fn emit(&mut self, s: String) {
        self.asm.push(s);
    }
    fn asm(&self) -> &Vec<String> {
        &self.asm
    }
    fn slot(&self) -> usize {
        16
    }
    fn frame_align(&self) -> usize {
        16
    }
    fn asm_gp_name(&self, root: &str, _ty_size: usize, _modc: Option<char>) -> String {
        format!("%{}", root.trim_start_matches('%'))
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("({})", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        v.to_string()
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("mv a0, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "a0" {
            None
        } else {
            Some(format!("mv {}, a0", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("fld fa0, 0(a0)".into());
        self.emit("fld fa1, 8(a0)".into());
    }

    fn set_va_save(&mut self, bytes: usize) {
        self.va_save = bytes;
    }

    fn nregs(&self) -> usize {
        RV_CREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n.min(RV_CREGS.len());
        self.update_extra_off();
    }
    fn reg_load(&mut self, i: usize) {
        self.e(format!("mv a0, {}", RV_CREGS[i]));
    }
    fn reg_store(&mut self, i: usize) {
        self.e(format!("mv {}, a0", RV_CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        let r = RV_CREGS[i];
        if delta == 0 {
            return;
        }
        if (-2048..=2047).contains(&delta) {
            self.e(format!("addi {}, {}, {}", r, r, delta));
        } else {
            self.e(format!("li t1, {}", delta));
            self.e(format!("add {}, {}, t1", r, r));
        }
    }
    fn nfregs(&self) -> usize {
        RV_FREGS.len()
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n.min(RV_FREGS.len());
        self.update_extra_off();
    }
    fn freg_load(&mut self, i: usize) {
        self.e(format!("fmv.x.d a0, {}", RV_FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.e(format!("fmv.d.x {}, a0", RV_FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        self.off_reg("t0", 16 + slot);
        self.e(format!("fsd {}, 0(t0)", RV_FREGS[i]));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        self.off_reg("t0", 16 + slot);
        self.e(format!("fld {}, 0(t0)", RV_FREGS[i]));
    }
    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n.min(RV_FCONST.len());
        self.update_extra_off();
    }
    fn fconst_save(&mut self) {
        // fs4..fs7 are callee-saved in LP64D (saved/restored in prologue/epilogue).
    }
    fn fconst_restore(&mut self) {
        // fs4..fs7 are callee-saved in LP64D.
    }
    fn va_save_regs(&mut self, _area: usize) {
        // a0..a7 are saved at entry in func_begin when self.va_save > 0.
    }
    fn set_no_frame(&mut self, on: bool) {
        self.no_frame = on;
    }
    fn supports_tail_call(&self) -> bool {
        true
    }
    fn tail_call(&mut self, name: &str) {
        if !self.frameless {
            self.restore_callee_regs();
            self.e("mv sp, s0");
            self.e("ld s0, 8(sp)");
            self.e("ld ra, 0(sp)");
            if self.va_save > 0 {
                self.e("addi sp, sp, 80");
            } else {
                self.e("addi sp, sp, 16");
            }
        }
        self.e(format!("tail {}", name));
    }
    fn tls_addr(&mut self, name: &str) {
        self.e(format!("lui a0, %tprel_hi({})", name));
        self.e(format!("add a0, a0, tp, %tprel_add({})", name));
        self.e(format!("addi a0, a0, %tprel_lo({})", name));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        if !is_static {
            self.e(format!(".globl {}", name));
        }
        self.e(format!(".type {}, @function", name));
        self.e(format!("{}:", name));
        self.frameless = self.no_frame
            && frame == 0
            && self.va_save == 0
            && self.nregs == 0
            && self.nfregs == 0
            && self.nconst_regs == 0;
        if self.frameless {
            return;
        }
        if self.va_save > 0 {
            self.e("addi sp, sp, -80");
            for i in 0..8 {
                self.e(format!("sd a{}, {}(sp)", i, 16 + 8 * i));
            }
        } else {
            self.e("addi sp, sp, -16");
        }
        self.e("sd s0, 8(sp)");
        self.e("sd ra, 0(sp)");
        self.e("mv s0, sp");
        self.sub_sp(frame + 16 + self.extra_off);
        self.save_callee_regs();
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let args: Vec<Arg> = params.iter().map(|(_, a)| a.clone()).collect();
        let p = plan(&args);
        self.va_gp = p.ic.min(8) as u32;
        self.va_stack = p.nstack;
        let stack_base = if self.va_save > 0 { 80 } else { 16 };
        for (i, (slot, _arg)) in params.iter().enumerate() {
            self.off_reg("t0", 16 + *slot);
            if let Some(k) = p.int[i] {
                self.e(format!("sd a{}, 0(t0)", k));
            } else if let Some(k) = p.dbl[i] {
                self.e(format!("fsd f{}, 0(t0)", k + 10));
            } else if let Some(st) = p.stack[i] {
                self.e(format!("ld a0, {}(s0)", stack_base + 8 * st));
                self.e("sd a0, 0(t0)");
            }
        }
    }

    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, _area: usize) {
        let off = if self.va_gp < 8 {
            16 + 8 * (self.va_gp as usize)
        } else {
            80 + 8 * self.va_stack
        };
        self.e(format!("addi t0, s0, {}", off));
        self.e("sd t0, 0(a0)");
    }

    fn va_copy_state(&mut self, _state: usize) {
        self.e("sd a1, 0(a0)");
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        let sz = type_size(ty);
        let align = type_align(ty);
        let step = ((sz + 7) & !7).max(8);
        self.e("ld t0, 0(a0)");
        if align >= 16 {
            self.e("addi t0, t0, 15");
            self.e("andi t0, t0, -16");
        }
        self.e(format!("addi t1, t0, {}", step));
        self.e("sd t1, 0(a0)");
        self.e("mv a0, t0");
        self.load_ind(ty);
    }

    fn trap(&mut self) {
        self.e("ebreak");
    }

    fn imm(&mut self, v: i64) {
        self.e(format!("li a0, {}", v));
    }
    fn imm_bits(&mut self, v: u64) {
        self.e(format!("li a0, {}", v as i64));
    }

    fn str_addr(&mut self, label: &str) {
        self.e(format!("la a0, {}", label));
    }
    fn local_addr(&mut self, slot: usize) {
        self.off_reg("a0", 16 + slot);
    }
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        self.local_addr(slot);
        if n > 1 {
            if n <= 2048 {
                self.e(format!("andi a0, a0, -{}", n));
            } else {
                self.e(format!("li t0, {}", -(n as i64)));
                self.e("and a0, a0, t0");
            }
        }
    }
    fn global_addr(&mut self, name: &str) {
        self.e(format!("la a0, {}", name));
    }
    fn local_load(&mut self, slot: usize) {
        self.off_reg("t0", 16 + slot);
        self.e("ld a0, 0(t0)");
    }
    fn local_store(&mut self, slot: usize) {
        self.off_reg("t0", 16 + slot);
        self.e("sd a0, 0(t0)");
    }
    fn global_load(&mut self, name: &str) {
        self.e(format!("la a0, {}", name));
        self.e("ld a0, 0(a0)");
    }
    fn global_store(&mut self, name: &str) {
        self.e(format!("la t0, {}", name));
        self.e("sd a0, 0(t0)");
    }

    fn add_const(&mut self, off: usize) {
        if off == 0 {
            return;
        }
        if off <= 2047 {
            self.e(format!("addi a0, a0, {}", off));
        } else {
            self.e(format!("li t0, {}", off));
            self.e("add a0, a0, t0");
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        // acc = index (a0), second = base (a1); result in a0.
        if scale == 0 {
            self.e("mv a0, a1");
        } else if scale == 1 {
            self.e("add a0, a1, a0");
        } else if scale.is_power_of_two() {
            let sh = scale.trailing_zeros();
            self.e(format!("slli t0, a0, {}", sh));
            self.e("add a0, a1, t0");
        } else {
            self.e(format!("li t0, {}", scale));
            self.e("mul t0, a0, t0");
            self.e("add a0, a1, t0");
        }
    }

    fn load_ind(&mut self, ty: &Type) {
        match ty {
            Type::I8 => self.e("lb a0, 0(a0)"),
            Type::U8 | Type::Bool => self.e("lbu a0, 0(a0)"),
            Type::I16 => self.e("lh a0, 0(a0)"),
            Type::U16 => self.e("lhu a0, 0(a0)"),
            Type::I32 => self.e("lw a0, 0(a0)"),
            Type::U32 => self.e("lwu a0, 0(a0)"),
            Type::F32 => {
                self.e("flw fa0, 0(a0)");
                self.e("fcvt.d.s fa0, fa0");
                self.e("fmv.x.d a0, fa0");
            }
            Type::BitInt(..) => {
                let st = bitint_storage(ty);
                self.load_ind(&st);
            }
            Type::Atomic(inner) => self.load_ind(inner),
            _ => self.e("ld a0, 0(a0)"),
        }
    }

    fn copy_ind(&mut self, ty: &Type) {
        // acc = dst, second = src (in a1).
        self.e("mv t0, a0");
        let size = type_size(ty);
        let mut off = 0usize;
        while off + 8 <= size {
            self.e(format!("ld t1, {}(a1)", off));
            self.e(format!("sd t1, {}(t0)", off));
            off += 8;
        }
        if off + 4 <= size {
            self.e(format!("lw t1, {}(a1)", off));
            self.e(format!("sw t1, {}(t0)", off));
            off += 4;
        }
        if off + 2 <= size {
            self.e(format!("lh t1, {}(a1)", off));
            self.e(format!("sh t1, {}(t0)", off));
            off += 2;
        }
        if off < size {
            self.e(format!("lb t1, {}(a1)", off));
            self.e(format!("sb t1, {}(t0)", off));
        }
        self.e("mv a0, t0");
    }

    fn store_ind(&mut self, ty: &Type) {
        // acc = addr, second = value (in a1).
        match ty {
            Type::I8 | Type::U8 | Type::Bool => self.e("sb a1, 0(a0)"),
            Type::I16 | Type::U16 => self.e("sh a1, 0(a0)"),
            Type::I32 | Type::U32 => self.e("sw a1, 0(a0)"),
            Type::F32 => {
                self.e("fmv.d.x fa0, a1");
                self.e("fcvt.s.d fa0, fa0");
                self.e("fsw fa0, 0(a0)");
            }
            Type::BitInt(..) => {
                let st = bitint_storage(ty);
                self.store_ind(&st);
            }
            Type::Atomic(inner) => self.store_ind(inner),
            _ => self.e("sd a1, 0(a0)"),
        }
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.e("mv t0, a0");
        self.e("mv a0, a1");
        self.e("mv a1, t0");
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.e("mv a0, sp");
    }

    fn atomic_load(&mut self, ty: &Type) {
        self.e("fence rw, rw");
        match type_size(ty) {
            8 => self.e("ld a0, 0(a0)"),
            4 => self.e("lwu a0, 0(a0)"),
            2 => self.e("lhu a0, 0(a0)"),
            1 => self.e("lbu a0, 0(a0)"),
            n => panic!("atomic load of size {} not supported", n),
        }
        self.e("fence r, rw");
    }

    fn atomic_store(&mut self, ty: &Type) {
        // acc = addr, second = value; acc stays the address.
        self.e("fence rw, w");
        match type_size(ty) {
            8 => self.e("sd a1, 0(a0)"),
            4 => self.e("sw a1, 0(a0)"),
            2 => self.e("sh a1, 0(a0)"),
            1 => self.e("sb a1, 0(a0)"),
            n => panic!("atomic store of size {} not supported", n),
        }
        self.e("fence rw, rw");
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let size = type_size(ty);
        let lbl = self.lbl();
        self.e(format!("{}:", lbl));
        match size {
            8 => {
                self.e("lr.d.aqrl t0, 0(a0)");
                self.e("sc.d.rl t1, a1, 0(a0)");
                self.e(format!("bnez t1, {}", lbl));
                self.e("mv a0, t0");
            }
            4 => {
                self.e("lr.w.aqrl t0, 0(a0)");
                self.e("sc.w.rl t1, a1, 0(a0)");
                self.e(format!("bnez t1, {}", lbl));
                self.e("mv a0, t0");
            }
            2 => {
                self.e("lr.w.aqrl t0, 0(a0)");
                self.e("li a2, -65536");
                self.e("and t1, t0, a2");
                self.e("li a2, 65535");
                self.e("and a2, a1, a2");
                self.e("or t1, t1, a2");
                self.e("sc.w.rl a2, t1, 0(a0)");
                self.e(format!("bnez a2, {}", lbl));
                self.e("li a2, 65535");
                self.e("and a0, t0, a2");
            }
            1 => {
                self.e("lr.w.aqrl t0, 0(a0)");
                self.e("andi t1, t0, -256");
                self.e("andi a2, a1, 255");
                self.e("or t1, t1, a2");
                self.e("sc.w.rl a2, t1, 0(a0)");
                self.e(format!("bnez a2, {}", lbl));
                self.e("andi a0, t0, 255");
            }
            n => panic!("atomic exchange of size {} not supported", n),
        }
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let size = type_size(ty);
        let alu = match op {
            BinOp::Add => "add t1, t0, a1",
            BinOp::Sub => "sub t1, t0, a1",
            BinOp::BitAnd => "and t1, t0, a1",
            BinOp::BitOr => "or t1, t0, a1",
            BinOp::BitXor => "xor t1, t0, a1",
            BinOp::Shl => "sll t1, t0, a1",
            BinOp::Shr => {
                if is_signed_ty(ty) {
                    "sra t1, t0, a1"
                } else {
                    "srl t1, t0, a1"
                }
            }
            _ => panic!("atomic fetch-op not supported for this op"),
        };
        let lbl = self.lbl();
        match size {
            8 | 4 => {
                let (lr, sc) = if size == 8 {
                    ("lr.d.aqrl", "sc.d.rl")
                } else {
                    ("lr.w.aqrl", "sc.w.rl")
                };
                self.e(format!("{}:", lbl));
                self.e(format!("{} t0, 0(a0)", lr));
                self.e(alu);
                self.e(format!("{} a2, t1, 0(a0)", sc));
                self.e(format!("bnez a2, {}", lbl));
                self.e("mv a0, t0");
            }
            1 | 2 => {
                let mask: i64 = if size == 1 { 0xff } else { 0xffff };
                self.e("andi a2, a0, -4");
                self.e("andi a3, a0, 3");
                self.e("slli a3, a3, 3");
                self.e(format!("li a4, {}", mask));
                self.e("sll a4, a4, a3");
                self.e(format!("{}:", lbl));
                self.e("lr.w.aqrl a5, 0(a2)");
                self.e("srl t0, a5, a3");
                self.e(format!("li t1, {}", mask));
                self.e("and t0, t0, t1");
                self.e(alu);
                self.e("and t1, t1, a4");
                self.e("sll t1, t1, a3");
                self.e("and t1, t1, a4");
                self.e("not a6, a4");
                self.e("and a6, a5, a6");
                self.e("or t1, a6, t1");
                self.e("sc.w.rl a6, t1, 0(a2)");
                self.e(format!("bnez a6, {}", lbl));
                self.e("mv a0, t0");
            }
            n => panic!("atomic fetch-op of size {} not supported", n),
        }
    }

    fn atomic_cas(&mut self, ty: &Type) {
        // acc = addr, second = desired, [sp] = expected-value address.
        let size = type_size(ty);
        let retry = self.lbl();
        let fail = self.lbl();
        let done = self.lbl();
        self.e("ld t0, 0(sp)");
        match size {
            8 | 4 => {
                let (ld_exp, lr, sc, sd_op) = if size == 8 {
                    ("ld", "lr.d.aqrl", "sc.d.rl", "sd")
                } else {
                    ("lwu", "lr.w.aqrl", "sc.w.rl", "sw")
                };
                self.e(format!("{} a2, 0(t0)", ld_exp));
                self.e(format!("{}:", retry));
                self.e(format!("{} t1, 0(a0)", lr));
                self.e(format!("bne t1, a2, {}", fail));
                self.e(format!("{} a3, a1, 0(a0)", sc));
                self.e(format!("bnez a3, {}", retry));
                self.e("li a0, 1");
                self.e(format!("j {}", done));
                self.e(format!("{}:", fail));
                self.e(format!("{} t1, 0(t0)", sd_op));
                self.e("li a0, 0");
                self.e(format!("{}:", done));
            }
            1 | 2 => {
                let (ld_exp, sd_op, mask) = if size == 1 {
                    ("lbu", "sb", 0xffi64)
                } else {
                    ("lhu", "sh", 0xffffi64)
                };
                self.e(format!("{} a2, 0(t0)", ld_exp));
                self.e("andi a4, a0, -4");
                self.e("andi a3, a0, 3");
                self.e("slli a3, a3, 3");
                self.e(format!("li a5, {}", mask));
                self.e("sll a5, a5, a3");
                self.e(format!("{}:", retry));
                self.e("lr.w.aqrl t1, 0(a4)");
                self.e("srl a6, t1, a3");
                self.e(format!("li a7, {}", mask));
                self.e("and a6, a6, a7");
                self.e(format!("bne a6, a2, {}", fail));
                self.e("and t1, t1, a5");
                self.e("xor a6, a6, a6");
                self.e("lr.w t1, 0(a4)");
                self.e("and a6, a1, a7");
                self.e("sll a6, a6, a3");
                self.e("not a7, a5");
                self.e("and t1, t1, a7");
                self.e("or t1, t1, a6");
                self.e("sc.w.rl a6, t1, 0(a4)");
                self.e(format!("bnez a6, {}", retry));
                self.e("li a0, 1");
                self.e(format!("j {}", done));
                self.e(format!("{}:", fail));
                self.e(format!("{} a6, 0(t0)", sd_op));
                self.e("li a0, 0");
                self.e(format!("{}:", done));
            }
            n => panic!("atomic compare-exchange of size {} not supported", n),
        }
    }

    fn push(&mut self) {
        self.e("addi sp, sp, -16");
        self.e("sd a0, 0(sp)");
    }
    fn pop_second(&mut self) {
        self.e("ld a1, 0(sp)");
        self.e("addi sp, sp, 16");
    }
    fn drop_slots(&mut self, n: usize) {
        self.add_sp(16 * n as i64);
    }
    fn peek(&mut self) {
        self.e("ld a0, 0(sp)");
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("fmv.d.x fa0, a0");
            self.e("fmv.d.x fa1, a1");
            match op {
                BinOp::Add => self.e("fadd.d fa0, fa1, fa0"),
                BinOp::Sub => self.e("fsub.d fa0, fa1, fa0"),
                BinOp::Mul => self.e("fmul.d fa0, fa1, fa0"),
                BinOp::Div | BinOp::Mod => self.e("fdiv.d fa0, fa1, fa0"),
                _ => panic!("unsupported double binop"),
            }
            self.e("fmv.x.d a0, fa0");
            return;
        }
        let signed = is_signed_ty(ty);
        match op {
            BinOp::Add => self.e("add a0, a1, a0"),
            BinOp::Sub => self.e("sub a0, a1, a0"),
            BinOp::Mul => self.e("mul a0, a1, a0"),
            BinOp::Div => self.e(if signed {
                "div a0, a1, a0"
            } else {
                "divu a0, a1, a0"
            }),
            BinOp::Mod => self.e(if signed {
                "rem a0, a1, a0"
            } else {
                "remu a0, a1, a0"
            }),
            BinOp::BitAnd => self.e("and a0, a1, a0"),
            BinOp::BitOr => self.e("or a0, a1, a0"),
            BinOp::BitXor => self.e("xor a0, a1, a0"),
            BinOp::Shl => self.e("sll a0, a1, a0"),
            BinOp::Shr => self.e(if signed {
                "sra a0, a1, a0"
            } else {
                "srl a0, a1, a0"
            }),
            _ => {}
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("fmv.d.x fa0, a0");
            self.e("fmv.d.x fa1, a1");
            match op {
                BinOp::Eq => self.e("feq.d a0, fa1, fa0"),
                BinOp::Ne => {
                    self.e("feq.d a0, fa1, fa0");
                    self.e("seqz a0, a0");
                }
                BinOp::Lt => self.e("flt.d a0, fa1, fa0"),
                BinOp::Le => self.e("fle.d a0, fa1, fa0"),
                BinOp::Gt => self.e("flt.d a0, fa0, fa1"),
                BinOp::Ge => self.e("fle.d a0, fa0, fa1"),
                _ => panic!("unsupported double compare"),
            }
            return;
        }
        let signed = is_signed_ty(ty);
        let br = match (op, signed) {
            (BinOp::Eq, _) => "beq",
            (BinOp::Ne, _) => "bne",
            (BinOp::Lt, true) => "blt",
            (BinOp::Lt, false) => "bltu",
            (BinOp::Le, true) => "ble",
            (BinOp::Le, false) => "bleu",
            (BinOp::Gt, true) => "bgt",
            (BinOp::Gt, false) => "bgtu",
            (BinOp::Ge, true) => "bge",
            (BinOp::Ge, false) => "bgeu",
            _ => panic!("unsupported compare op"),
        };
        let lt = self.lbl();
        let ld = self.lbl();
        self.e(format!("{} a1, a0, {}", br, lt));
        self.e("li a0, 0");
        self.e(format!("j {}", ld));
        self.e(format!("{}:", lt));
        self.e("li a0, 1");
        self.e(format!("{}:", ld));
    }

    fn neg(&mut self, ty: &Type) {
        match ty {
            Type::F64 => {
                self.e("fmv.d.x fa0, a0");
                self.e("fneg.d fa0, fa0");
                self.e("fmv.x.d a0, fa0");
            }
            Type::F32 => {
                self.e("fmv.w.x fa0, a0");
                self.e("fneg.s fa0, fa0");
                self.e("fmv.x.w a0, fa0");
            }
            _ => self.e("sub a0, zero, a0"),
        }
    }

    fn logical_not(&mut self) {
        self.e("seqz a0, a0");
    }

    fn bit_not(&mut self) {
        self.e("not a0, a0");
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        // acc = address.
        self.e("mv a2, a0");
        match ty {
            Type::F64 => {
                self.e("ld t0, 0(a2)");
                self.e("fmv.d.x fa0, t0");
                self.e("li t1, 4607182418800017408");
                self.e("fmv.d.x fa1, t1");
                self.e(if inc {
                    "fadd.d fa0, fa0, fa1"
                } else {
                    "fsub.d fa0, fa0, fa1"
                });
                self.e("fmv.x.d t1, fa0");
                self.e("sd t1, 0(a2)");
                self.e(format!("mv a0, {}", if pre { "t1" } else { "t0" }));
            }
            Type::F32 => {
                self.e("lwu t0, 0(a2)");
                self.e("fmv.w.x fa0, t0");
                self.e("li t1, 1065353216");
                self.e("fmv.w.x fa1, t1");
                self.e(if inc {
                    "fadd.s fa0, fa0, fa1"
                } else {
                    "fsub.s fa0, fa0, fa1"
                });
                self.e("fmv.x.w t1, fa0");
                self.e("sw t1, 0(a2)");
                self.e(format!("mv a0, {}", if pre { "t1" } else { "t0" }));
            }
            _ => {
                let step = pointed_size(ty) as i64;
                let d = if inc { step } else { -step };
                self.e("ld t0, 0(a2)");
                if (-2048..=2047).contains(&d) {
                    self.e(format!("addi t1, t0, {}", d));
                } else {
                    self.e(format!("li t1, {}", d));
                    self.e("add t1, t0, t1");
                }
                self.e("sd t1, 0(a2)");
                self.e(format!("mv a0, {}", if pre { "t1" } else { "t0" }));
            }
        }
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        // acc = address, second = value (in a1).
        if matches!(op, AssignOp::Set) {
            self.store_ind(ty);
            self.e("mv a0, a1");
            return;
        }
        let signed = is_signed_ty(ty);
        match ty {
            Type::F64 => {
                self.e("ld a2, 0(a0)");
                self.e("fmv.d.x fa2, a2");
                self.e("fmv.d.x fa1, a1");
                match op {
                    AssignOp::Add => self.e("fadd.d fa2, fa2, fa1"),
                    AssignOp::Sub => self.e("fsub.d fa2, fa2, fa1"),
                    AssignOp::Mul => self.e("fmul.d fa2, fa2, fa1"),
                    AssignOp::Div | AssignOp::Mod => self.e("fdiv.d fa2, fa2, fa1"),
                    _ => panic!("unsupported double assign-op"),
                }
                self.e("fmv.x.d a2, fa2");
                self.e("sd a2, 0(a0)");
                self.e("mv a0, a2");
            }
            Type::F32 => {
                self.e("lwu a2, 0(a0)");
                self.e("fmv.w.x fa2, a2");
                self.e("fmv.w.x fa1, a1");
                match op {
                    AssignOp::Add => self.e("fadd.s fa2, fa2, fa1"),
                    AssignOp::Sub => self.e("fsub.s fa2, fa2, fa1"),
                    AssignOp::Mul => self.e("fmul.s fa2, fa2, fa1"),
                    AssignOp::Div | AssignOp::Mod => self.e("fdiv.s fa2, fa2, fa1"),
                    _ => panic!("unsupported float assign-op"),
                }
                self.e("fmv.x.w a2, fa2");
                self.e("sw a2, 0(a0)");
                self.e("mv a0, a2");
            }
            _ => {
                self.e("ld a2, 0(a0)");
                let alu = match op {
                    AssignOp::Add => "add a2, a2, a1",
                    AssignOp::Sub => "sub a2, a2, a1",
                    AssignOp::Mul => "mul a2, a2, a1",
                    AssignOp::Div => {
                        if signed {
                            "div a2, a2, a1"
                        } else {
                            "divu a2, a2, a1"
                        }
                    }
                    AssignOp::Mod => {
                        if signed {
                            "rem a2, a2, a1"
                        } else {
                            "remu a2, a2, a1"
                        }
                    }
                    AssignOp::BitAnd => "and a2, a2, a1",
                    AssignOp::BitOr => "or a2, a2, a1",
                    AssignOp::BitXor => "xor a2, a2, a1",
                    AssignOp::Shl => "sll a2, a2, a1",
                    AssignOp::Shr => {
                        if signed {
                            "sra a2, a2, a1"
                        } else {
                            "srl a2, a2, a1"
                        }
                    }
                    AssignOp::Set => unreachable!(),
                };
                self.e(alu);
                self.e("sd a2, 0(a0)");
                self.e("mv a0, a2");
            }
        }
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let from_d = is_double_ty(from);
        let to_d = is_double_ty(to);
        match (from_d, to_d) {
            (true, false) => {
                self.e("fmv.d.x fa0, a0");
                self.e("fcvt.l.d a0, fa0");
            }
            (false, true) => {
                self.e("fcvt.d.l fa0, a0");
                self.e("fmv.x.d a0, fa0");
            }
            (false, false) => match to {
                Type::I8 => self.e("sext.b a0, a0"),
                Type::U8 => self.e("andi a0, a0, 255"),
                Type::I16 => self.e("sext.h a0, a0"),
                Type::U16 => {
                    self.e("li t0, 65535");
                    self.e("and a0, a0, t0");
                }
                Type::I32 => self.e("sext.w a0, a0"),
                Type::U32 => {
                    self.e("slli a0, a0, 32");
                    self.e("srli a0, a0, 32");
                }
                _ => {}
            },
            (true, true) => {}
        }
    }

    fn label(&mut self, l: &str) {
        self.e(format!("{}:", l));
    }
    fn jmp(&mut self, l: &str) {
        self.e(format!("j {}", l));
    }
    fn jmp_acc(&mut self) {
        self.e("jr a0");
    }
    fn jump_if_zero(&mut self, l: &str) {
        self.e(format!("beqz a0, {}", l));
    }
    fn jump_if_nonzero(&mut self, l: &str) {
        self.e(format!("bnez a0, {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, _varargs: bool, _indirect: bool) -> usize {
        let r = reserved(args);
        self.sub_sp(r);
        r
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let base = self.setup_call(args);
        if base > 0 {
            self.add_sp(base as i64);
        }
        self.e(format!("call {}", name));
        self.add_sp(reserved(args) as i64);
    }

    fn call_indirect(&mut self, args: &[Arg], _varargs: bool) {
        let base = self.setup_call(args);
        if base > 0 {
            self.add_sp(base as i64);
        }
        let r = reserved(args);
        self.e(format!("ld t0, {}(sp)", r));
        self.e("jalr t0");
        self.add_sp(r as i64 + 16);
    }

    fn after_call(&mut self, ret: &Type) {
        if matches!(ret, Type::Decimal128) {
            self.e("addi sp, sp, -16");
            self.e("fsd fa0, 0(sp)");
            self.e("fsd fa1, 8(sp)");
            self.e("mv a0, sp");
            return;
        }
        if matches!(ret, Type::Decimal64) {
            self.e("fmv.x.d a0, fa0");
            return;
        }
        if matches!(ret, Type::Decimal32) {
            self.e("fmv.x.w a0, fa0");
            return;
        }
        if matches!(ret, Type::Struct { .. }) {
            return;
        }
        if matches!(ret, Type::I128 | Type::U128) {
            self.e("addi sp, sp, -16");
            self.e("sd a0, 0(sp)");
            self.e("sd a1, 8(sp)");
            self.e("mv a0, sp");
            return;
        }
        if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("addi sp, sp, -16");
                    self.e("fsd fa0, 0(sp)");
                    self.e("fsd fa1, 8(sp)");
                }
                Type::F32 => {
                    self.e("addi sp, sp, -16");
                    self.e("fsw fa0, 0(sp)");
                    self.e("fsw fa1, 4(sp)");
                }
                Type::F80 => {
                    self.e("addi sp, sp, -32");
                    self.e("fsd fa0, 0(sp)");
                    self.e("fsd fa1, 16(sp)");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
            self.e("mv a0, sp");
            return;
        }
        match ret {
            Type::F64 => self.e("fmv.x.d a0, fa0"),
            Type::F32 => {
                self.e("fcvt.d.s fa0, fa0");
                self.e("fmv.x.d a0, fa0");
            }
            _ => {}
        }
    }

    fn ret(&mut self, ret: &Type) {
        if let Type::Struct { .. } = ret {
            let lanes = type_size(ret).div_ceil(8);
            let fl: Vec<bool> = (0..lanes)
                .map(|k| chunk_float_ty(ret, k).is_some())
                .collect();
            for k in (0..lanes).rev() {
                let di = fl[..k].iter().filter(|f| **f).count();
                let ic = k - di;
                if fl[k] {
                    self.e(format!("fld f{}, {}(a0)", di + 10, 8 * k));
                } else {
                    self.e(format!("ld a{}, {}(a0)", ic, 8 * k));
                }
            }
        } else if matches!(ret, Type::I128 | Type::U128) {
            self.e("ld a1, 8(a0)");
            self.e("ld a0, 0(a0)");
        } else if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("fld fa1, 8(a0)");
                    self.e("fld fa0, 0(a0)");
                }
                Type::F32 => {
                    self.e("flw fa1, 4(a0)");
                    self.e("flw fa0, 0(a0)");
                }
                Type::F80 => {
                    self.e("fld fa1, 16(a0)");
                    self.e("fld fa0, 0(a0)");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
        } else if matches!(ret, Type::Decimal128) {
            self.e("fld fa0, 0(a0)");
            self.e("fld fa1, 8(a0)");
        } else if matches!(ret, Type::F64 | Type::Decimal64) {
            self.e("fmv.d.x fa0, a0");
        } else if matches!(ret, Type::Decimal32) {
            self.e("fmv.w.x fa0, a0");
        } else if matches!(ret, Type::F32) {
            self.e("fmv.d.x fa0, a0");
            self.e("fcvt.s.d fa0, fa0");
        }
        if !self.frameless {
            self.restore_callee_regs();
            self.e("mv sp, s0");
            self.e("ld s0, 8(sp)");
            self.e("ld ra, 0(sp)");
            if self.va_save > 0 {
                self.e("addi sp, sp, 80");
            } else {
                self.e("addi sp, sp, 16");
            }
        }
        self.e("ret");
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        self.need_i128_helpers = true;
        if shift {
            // acc a0 = count, [sp] = addrA (consumed)
            self.e("mv t0, a0");
            self.e("ld t1, 0(sp)");
            self.e("ld a0, 0(t1)");
            self.e("ld a1, 8(t1)");
            self.e("mv a2, t0");
            self.e("addi sp, sp, 16");
        } else {
            // acc a0 = addrB (temp at [sp]), addrA slot below it at [sp, 16] (both consumed).
            self.e("mv t0, a0");
            self.e("ld t1, 16(sp)");
            self.e("ld a0, 0(t1)");
            self.e("ld a1, 8(t1)");
            self.e("ld a2, 0(t0)");
            self.e("ld a3, 8(t0)");
            self.e("addi sp, sp, 32");
        }
        self.e(format!("call {}", super::i128_helper_label(name)));
        self.e("addi sp, sp, -16");
        self.e("sd a0, 0(sp)");
        self.e("sd a1, 8(sp)");
        self.e("mv a0, sp");
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.need_i128_helpers = true;
        self.e("fmv.d.x fa0, a0");
        self.e(format!(
            "call {}",
            if signed {
                ".Lcrc_fixdfti"
            } else {
                ".Lcrc_fixunsdfti"
            }
        ));
        self.e("addi sp, sp, -16");
        self.e("sd a0, 0(sp)");
        self.e("sd a1, 8(sp)");
        self.e("mv a0, sp");
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.need_i128_helpers = true;
        self.e("ld a1, 8(a0)");
        self.e("ld a0, 0(a0)");
        self.e(format!(
            "call {}",
            if signed {
                ".Lcrc_floattidf"
            } else {
                ".Lcrc_floatuntidf"
            }
        ));
        self.e("fmv.x.d a0, fa0");
    }

    fn finish(&mut self) {
        if !self.need_i128_helpers {
            return;
        }
        self.e(".text");
        self.e(".balign 4");
        let lines = [
            // mul128: (a0:a1) * (a2:a3) -> (a0:a1)
            ".Lcrc_mul128:",
            "mul t0, a0, a2",
            "mulhu t1, a0, a2",
            "mul t2, a0, a3",
            "mul t3, a1, a2",
            "add a1, t1, t2",
            "add a1, a1, t3",
            "mv a0, t0",
            "ret",
            // ashl128: (a0:a1) << (a2 & 127) -> (a0:a1)
            ".Lcrc_ashl128:",
            "andi a2, a2, 127",
            "beqz a2, 2f",
            "li t0, 64",
            "bltu a2, t0, 1f",
            "sub t1, a2, t0",
            "sll a1, a0, t1",
            "li a0, 0",
            "ret",
            "1:",
            "sub t1, t0, a2",
            "sll t2, a1, a2",
            "srl t3, a0, t1",
            "or a1, t2, t3",
            "sll a0, a0, a2",
            "2:",
            "ret",
            // lshr128: (a0:a1) >>u (a2 & 127) -> (a0:a1)
            ".Lcrc_lshr128:",
            "andi a2, a2, 127",
            "beqz a2, 2f",
            "li t0, 64",
            "bltu a2, t0, 1f",
            "sub t1, a2, t0",
            "srl a0, a1, t1",
            "li a1, 0",
            "ret",
            "1:",
            "sub t1, t0, a2",
            "srl t2, a0, a2",
            "sll t3, a1, t1",
            "or a0, t2, t3",
            "srl a1, a1, a2",
            "2:",
            "ret",
            // ashr128: (a0:a1) >>s (a2 & 127) -> (a0:a1)
            ".Lcrc_ashr128:",
            "andi a2, a2, 127",
            "beqz a2, 2f",
            "li t0, 64",
            "bltu a2, t0, 1f",
            "sub t1, a2, t0",
            "sra a0, a1, t1",
            "srai a1, a1, 63",
            "ret",
            "1:",
            "sub t1, t0, a2",
            "srl t2, a0, a2",
            "sll t3, a1, t1",
            "or a0, t2, t3",
            "sra a1, a1, a2",
            "2:",
            "ret",
            // udivmod128: (a0:a1) / (a2:a3) -> q=(a0:a1), r=(a2:a3)
            ".Lcrc_udivmod128:",
            "mv t0, a0",
            "mv t1, a1",
            "li a0, 0",
            "li a1, 0",
            "li t2, 0",
            "li t3, 0",
            "li t4, 128",
            "1:",
            "srli t5, t1, 63",
            "srli t6, t0, 63",
            "slli t1, t1, 1",
            "or t1, t1, t6",
            "slli t0, t0, 1",
            "srli t6, t2, 63",
            "slli t3, t3, 1",
            "or t3, t3, t6",
            "slli t2, t2, 1",
            "or t2, t2, t5",
            "srli t5, a0, 63",
            "slli a1, a1, 1",
            "or a1, a1, t5",
            "slli a0, a0, 1",
            "bltu t3, a3, 2f",
            "bgtu t3, a3, 3f",
            "bltu t2, a2, 2f",
            "3:",
            "sltu t5, t2, a2",
            "sub t2, t2, a2",
            "sub t3, t3, a3",
            "sub t3, t3, t5",
            "ori a0, a0, 1",
            "2:",
            "addi t4, t4, -1",
            "bnez t4, 1b",
            "mv a2, t2",
            "mv a3, t3",
            "ret",
            ".Lcrc_udiv128:",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "call .Lcrc_udivmod128",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
            ".Lcrc_umod128:",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "call .Lcrc_udivmod128",
            "mv a0, a2",
            "mv a1, a3",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
            ".Lcrc_sdiv128:",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "xor t6, a1, a3",
            "sd t6, 8(sp)",
            "bgez a1, 1f",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "1:",
            "bgez a3, 2f",
            "seqz t5, a2",
            "not a2, a2",
            "not a3, a3",
            "addi a2, a2, 1",
            "add a3, a3, t5",
            "2:",
            "call .Lcrc_udivmod128",
            "ld t6, 8(sp)",
            "bgez t6, 3f",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "3:",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
            ".Lcrc_smod128:",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "sd a1, 8(sp)",
            "bgez a1, 1f",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "1:",
            "bgez a3, 2f",
            "seqz t5, a2",
            "not a2, a2",
            "not a3, a3",
            "addi a2, a2, 1",
            "add a3, a3, t5",
            "2:",
            "call .Lcrc_udivmod128",
            "mv a0, a2",
            "mv a1, a3",
            "ld t6, 8(sp)",
            "bgez t6, 3f",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "3:",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
            // double -> u128/i128 and u128/i128 -> double
            ".Lcrc_floatuntidf:",
            "fcvt.d.lu fa0, a0",
            "beqz a1, 1f",
            "fcvt.d.lu fa1, a1",
            "li t0, 0x43f0000000000000", // 2^64
            "fmv.d.x fa2, t0",
            "fmadd.d fa0, fa1, fa2, fa0",
            "1:",
            "ret",
            ".Lcrc_floattidf:",
            "bgez a1, .Lcrc_floatuntidf",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "call .Lcrc_floatuntidf",
            "fneg.d fa0, fa0",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
            ".Lcrc_fixunsdfti:",
            "fcvt.lu.d a0, fa0, rtz",
            "li a1, 0",
            "li t0, 0x43f0000000000000", // 2^64
            "fmv.d.x fa1, t0",
            "flt.d t1, fa0, fa1",
            "bnez t1, 1f",
            "fdiv.d fa2, fa0, fa1",
            "fcvt.lu.d a1, fa2, rtz",
            "fcvt.d.lu fa3, a1",
            "fmsub.d fa2, fa3, fa1, fa0",
            "fcvt.lu.d a0, fa2, rtz",
            "1:",
            "ret",
            ".Lcrc_fixdfti:",
            "fmv.x.d t2, fa0",
            "bgez t2, .Lcrc_fixunsdfti",
            "addi sp, sp, -16",
            "sd ra, 0(sp)",
            "fneg.d fa0, fa0",
            "call .Lcrc_fixunsdfti",
            "seqz t5, a0",
            "not a0, a0",
            "not a1, a1",
            "addi a0, a0, 1",
            "add a1, a1, t5",
            "ld ra, 0(sp)",
            "addi sp, sp, 16",
            "ret",
        ];
        for l in lines {
            self.e(l);
        }
    }

    fn alloca(&mut self) {
        self.e("addi a0, a0, 15");
        self.e("andi a0, a0, -16");
        self.e("sub sp, sp, a0");
        self.e("mv a0, sp");
    }
    fn stack_restore(&mut self) {
        self.e("mv sp, a0");
    }

    fn f32_round(&mut self) {
        self.e("fmv.d.x fa0, a0");
        self.e("fcvt.s.d fa0, fa0");
        self.e("fcvt.d.s fa0, fa0");
        self.e("fmv.x.d a0, fa0");
    }

    fn bool_normalize(&mut self) {
        self.e("snez a0, a0");
    }
}
