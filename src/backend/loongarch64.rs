// src/backend/loongarch64.rs - LoongArch64 (LP64D) backend.
//
// Register / frame convention:
//   $a0        integer accumulator (and double bit-carrier between codegen & backend)
//   $t0        second operand popped from stack (pop_second)
//   $fa0/$fa1  FP scratch & return registers
//   $fp ($r22) frame pointer; locals live at negative offsets from $fp
//   $sp ($r3)  stack pointer; $ra ($r1) return address
//   Push/pop stack grows downward in 8-byte slots (16-byte aligned at calls).

use crate::ast::{type_align, type_size, AssignOp, BinOp, Type};
use crate::backend::{i128_helper_label, Arg, Backend};

const LA_CREGS: [&str; 4] = ["$s2", "$s3", "$s4", "$s5"];
const LA_FREGS: [&str; 4] = ["$fs0", "$fs1", "$fs2", "$fs3"];
const LA_FCONST: [&str; 4] = ["$fs4", "$fs5", "$fs6", "$fs7"];

pub struct LoongArch64 {
    out: Vec<String>,
    lbl: usize,
    va_save: usize,
    sp_save_off: isize,
    i128_helpers: bool,
    nregs: usize,
    nfregs: usize,
    nconst_regs: usize,
    extra_off: usize,
    no_frame: bool,
    frameless: bool,
}

impl LoongArch64 {
    pub fn new() -> LoongArch64 {
        LoongArch64 {
            out: Vec::new(),
            lbl: 0,
            va_save: 0,
            sp_save_off: 0,
            i128_helpers: false,
            nregs: 0,
            nfregs: 0,
            nconst_regs: 0,
            extra_off: 0,
            no_frame: false,
            frameless: false,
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
    fn local_off(&self, slot: usize) -> isize {
        -(slot as isize) - 16 - self.extra_off as isize
    }
    fn save_callee_regs(&mut self) {
        for i in 0..self.nregs {
            self.emit(format!(
                "st.d {}, $fp, {}",
                LA_CREGS[i],
                -16 - 8 * (i as isize + 1)
            ));
        }
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nfregs {
            self.emit(format!(
                "fst.d {}, $fp, {}",
                LA_FREGS[i],
                -16 - g - 8 * (i as isize + 1)
            ));
        }
        let f = if self.nfregs == 0 {
            0
        } else if self.nfregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nconst_regs {
            self.emit(format!(
                "fst.d {}, $fp, {}",
                LA_FCONST[i],
                -16 - g - f - 8 * (i as isize + 1)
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
            self.emit(format!(
                "fld.d {}, $fp, {}",
                LA_FCONST[i],
                -16 - g - f - 8 * (i as isize + 1)
            ));
        }
        for i in 0..self.nfregs {
            self.emit(format!(
                "fld.d {}, $fp, {}",
                LA_FREGS[i],
                -16 - g - 8 * (i as isize + 1)
            ));
        }
        for i in 0..self.nregs {
            self.emit(format!(
                "ld.d {}, $fp, {}",
                LA_CREGS[i],
                -16 - 8 * (i as isize + 1)
            ));
        }
    }

    fn fresh(&mut self, pfx: &str) -> String {
        let id = self.lbl;
        self.lbl += 1;
        format!(".Lla_{}_{}", pfx, id)
    }

    fn imm_to(&mut self, reg: &str, v: i64) {
        if (-2048..=2047).contains(&v) {
            self.emit(format!("addi.d {}, $zero, {}", reg, v));
            return;
        }
        if (0..=4095).contains(&v) {
            self.emit(format!("ori {}, $zero, {}", reg, v));
            return;
        }
        let u = v as u64;
        let b0 = u & 0xfff;
        let s1 = (((u >> 12) & 0xfffff) as i32) << 12 >> 12;
        self.emit(format!("lu12i.w {}, {}", reg, s1));
        if b0 != 0 {
            self.emit(format!("ori {}, {}, {}", reg, reg, b0));
        }
        let hi32_expected = if s1 < 0 { -1i32 } else { 0i32 };
        let hi32 = (u >> 32) as i32;
        if hi32 != hi32_expected {
            let s2 = (((u >> 32) & 0xfffff) as i32) << 12 >> 12;
            self.emit(format!("lu32i.d {}, {}", reg, s2));
            let hi12_expected = if s2 < 0 { 0xfffi32 } else { 0i32 };
            let hi12 = ((u >> 52) & 0xfff) as i32;
            if hi12 != hi12_expected {
                let s3 = (hi12 << 20) >> 20;
                self.emit(format!("lu52i.d {}, {}, {}", reg, reg, s3));
            }
        }
    }

    fn add_imm(&mut self, dst: &str, src: &str, off: isize) {
        if (-2048..=2047).contains(&(off as i64)) {
            self.emit(format!("addi.d {}, {}, {}", dst, src, off));
        } else {
            self.imm_to("$t1", off as i64);
            self.emit(format!("add.d {}, {}, $t1", dst, src));
        }
    }

    fn fp_load(&mut self, dst: &str, off: isize) {
        if (-2048..=2047).contains(&(off as i64)) {
            self.emit(format!("ld.d {}, $fp, {}", dst, off));
        } else {
            self.add_imm("$t1", "$fp", off);
            self.emit(format!("ld.d {}, $t1, 0", dst));
        }
    }

    fn fp_store(&mut self, src: &str, off: isize) {
        if (-2048..=2047).contains(&(off as i64)) {
            self.emit(format!("st.d {}, $fp, {}", src, off));
        } else {
            self.add_imm("$t1", "$fp", off);
            self.emit(format!("st.d {}, $t1, 0", src));
        }
    }

    fn load_typed_at(&mut self, base: &str, off: isize, ty: &Type) {
        let ins = match ty {
            Type::I8 => "ld.b",
            Type::U8 | Type::Bool => "ld.bu",
            Type::I16 => "ld.h",
            Type::U16 => "ld.hu",
            Type::I32 => "ld.w",
            Type::U32 => "ld.wu",
            Type::F32 => {
                if (-2048..=2047).contains(&(off as i64)) {
                    self.emit(format!("fld.s $fa0, {}, {}", base, off));
                } else {
                    self.add_imm("$t1", base, off);
                    self.emit("fld.s $fa0, $t1, 0".into());
                }
                self.emit("fcvt.d.s $fa0, $fa0".into());
                self.emit("movfr2gr.d $a0, $fa0".into());
                return;
            }
            Type::F64 => {
                if (-2048..=2047).contains(&(off as i64)) {
                    self.emit(format!("fld.d $fa0, {}, {}", base, off));
                } else {
                    self.add_imm("$t1", base, off);
                    self.emit("fld.d $fa0, $t1, 0".into());
                }
                self.emit("movfr2gr.d $a0, $fa0".into());
                return;
            }
            _ => "ld.d",
        };
        if (-2048..=2047).contains(&(off as i64)) {
            self.emit(format!("{} $a0, {}, {}", ins, base, off));
        } else {
            self.add_imm("$t1", base, off);
            self.emit(format!("{} $a0, $t1, 0", ins));
        }
    }

    fn store_typed_at(&mut self, base: &str, off: isize, ty: &Type) {
        let ins = match ty {
            Type::I8 | Type::U8 | Type::Bool => "st.b",
            Type::I16 | Type::U16 => "st.h",
            Type::I32 | Type::U32 => "st.w",
            Type::F32 => {
                self.emit("movgr2fr.d $fa0, $a0".into());
                self.emit("fcvt.s.d $fa0, $fa0".into());
                if (-2048..=2047).contains(&(off as i64)) {
                    self.emit(format!("fst.s $fa0, {}, {}", base, off));
                } else {
                    self.add_imm("$t1", base, off);
                    self.emit("fst.s $fa0, $t1, 0".into());
                }
                return;
            }
            Type::F64 => {
                self.emit("movgr2fr.d $fa0, $a0".into());
                if (-2048..=2047).contains(&(off as i64)) {
                    self.emit(format!("fst.d $fa0, {}, {}", base, off));
                } else {
                    self.add_imm("$t1", base, off);
                    self.emit("fst.d $fa0, $t1, 0".into());
                }
                return;
            }
            _ => "st.d",
        };
        if (-2048..=2047).contains(&(off as i64)) {
            self.emit(format!("{} $a0, {}, {}", ins, base, off));
        } else {
            self.add_imm("$t1", base, off);
            self.emit(format!("{} $a0, $t1, 0", ins));
        }
    }

    fn sym_addr_to(&mut self, reg: &str, name: &str) {
        if name.starts_with(".L") {
            self.emit(format!("pcalau12i {}, %pc_hi20({})", reg, name));
            self.emit(format!("addi.d {}, {}, %pc_lo12({})", reg, reg, name));
        } else {
            self.emit(format!("pcalau12i {}, %got_pc_hi20({})", reg, name));
            self.emit(format!("ld.d {}, {}, %got_pc_lo12({})", reg, reg, name));
        }
    }

    fn truncate_op_to(&mut self, reg: &str, ty: &Type) {
        match ty {
            Type::I8 => self.emit(format!("ext.w.b {}, {}", reg, reg)),
            Type::U8 | Type::Bool => self.emit(format!("andi {}, {}, 255", reg, reg)),
            Type::I16 => self.emit(format!("ext.w.h {}, {}", reg, reg)),
            Type::U16 => self.emit(format!("bstrpick.d {}, {}, 15, 0", reg, reg)),
            Type::I32 => self.emit(format!("addi.w {}, {}, 0", reg, reg)),
            Type::U32 => self.emit(format!("bstrpick.d {}, {}, 31, 0", reg, reg)),
            _ => {}
        }
    }

    fn load_call_regs(&mut self, args: &[Arg], off_base: usize) -> Vec<usize> {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let mut stack_slots: Vec<usize> = Vec::new();
        let n = args.len();
        let mut i = 0;
        while i < n {
            let g = args[i].group;
            let mut end = i + 1;
            if g != 0 {
                while end < n && args[end].group == g {
                    end += 1;
                }
            }
            let any_mem = (i..end).any(|k| args[k].mem);
            let need_gp = (i..end)
                .filter(|k| !matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            let need_fp = (i..end)
                .filter(|k| matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            if any_mem || gp + need_gp > 8 || fp + need_fp > 8 {
                for k in i..end {
                    stack_slots.push(k);
                }
            } else {
                for k in i..end {
                    let off = (off_base + (n - 1 - k) * 8) as isize;
                    if (-2048..=2047).contains(&(off as i64)) {
                        self.emit(format!("ld.d $t0, $sp, {}", off));
                    } else {
                        self.add_imm("$t1", "$sp", off);
                        self.emit("ld.d $t0, $t1, 0".into());
                    }
                    match &args[k].ty {
                        Type::F32 => {
                            self.emit(format!("movgr2fr.w $fa{}, $t0", fp));
                            fp += 1;
                        }
                        Type::F64 => {
                            self.emit(format!("movgr2fr.d $fa{}, $t0", fp));
                            fp += 1;
                        }
                        _ => {
                            self.emit(format!("move $a{}, $t0", gp));
                            gp += 1;
                        }
                    }
                }
            }
            i = end;
        }
        stack_slots
    }

    fn emit_i128_helpers(&mut self) {
        self.emit(".Lcrc_mul128:".into());
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $ra, $sp, 8".into());
        self.emit("mul.d $t0, $a0, $a2".into());
        self.emit("mulh.du $t1, $a0, $a2".into());
        self.emit("mul.d $t2, $a0, $a3".into());
        self.emit("mul.d $t3, $a1, $a2".into());
        self.emit("add.d $t1, $t1, $t2".into());
        self.emit("add.d $a1, $t1, $t3".into());
        self.emit("move $a0, $t0".into());
        self.emit("ld.d $ra, $sp, 8".into());
        self.emit("addi.d $sp, $sp, 16".into());
        self.emit("ret".into());

        self.emit(".Lcrc_udivmod128:".into());
        self.emit("addi.d $sp, $sp, -32".into());
        self.emit("st.d $ra, $sp, 24".into());
        self.emit("st.d $s0, $sp, 16".into());
        self.emit("st.d $s1, $sp, 8".into());
        self.emit("move $t0, $a0".into());
        self.emit("move $t1, $a1".into());
        self.emit("move $t2, $zero".into());
        self.emit("move $t3, $zero".into());
        self.emit("addi.d $s0, $zero, 128".into());
        self.emit(".Lcrc_udm_loop:".into());
        self.emit("srli.d $s1, $t1, 63".into());
        self.emit("slli.d $t3, $t3, 1".into());
        self.emit("srli.d $a4, $t2, 63".into());
        self.emit("or $t3, $t3, $a4".into());
        self.emit("slli.d $t2, $t2, 1".into());
        self.emit("or $t2, $t2, $s1".into());
        self.emit("srli.d $s1, $t0, 63".into());
        self.emit("slli.d $t1, $t1, 1".into());
        self.emit("or $t1, $t1, $s1".into());
        self.emit("slli.d $t0, $t0, 1".into());
        self.emit("bltu $t3, $a3, .Lcrc_udm_skip".into());
        self.emit("bne $t3, $a3, .Lcrc_udm_do".into());
        self.emit("bltu $t2, $a2, .Lcrc_udm_skip".into());
        self.emit(".Lcrc_udm_do:".into());
        self.emit("sltu $a4, $t2, $a2".into());
        self.emit("sub.d $t2, $t2, $a2".into());
        self.emit("sub.d $t3, $t3, $a3".into());
        self.emit("sub.d $t3, $t3, $a4".into());
        self.emit("ori $t0, $t0, 1".into());
        self.emit(".Lcrc_udm_skip:".into());
        self.emit("addi.d $s0, $s0, -1".into());
        self.emit("bne $s0, $zero, .Lcrc_udm_loop".into());
        self.emit("move $a0, $t0".into());
        self.emit("move $a1, $t1".into());
        self.emit("ld.d $s1, $sp, 8".into());
        self.emit("ld.d $s0, $sp, 16".into());
        self.emit("ld.d $ra, $sp, 24".into());
        self.emit("addi.d $sp, $sp, 32".into());
        self.emit("ret".into());

        self.emit(".Lcrc_udiv128:".into());
        self.emit("b .Lcrc_udivmod128".into());

        self.emit(".Lcrc_umod128:".into());
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $ra, $sp, 8".into());
        self.emit("bl .Lcrc_udivmod128".into());
        self.emit("move $a0, $t2".into());
        self.emit("move $a1, $t3".into());
        self.emit("ld.d $ra, $sp, 8".into());
        self.emit("addi.d $sp, $sp, 16".into());
        self.emit("ret".into());

        self.emit(".Lcrc_sdiv128:".into());
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $ra, $sp, 8".into());
        self.emit("xor $t5, $a1, $a3".into());
        self.emit("bge $a1, $zero, .Lcrc_sd_np".into());
        self.emit("sltu $a4, $zero, $a0".into());
        self.emit("sub.d $a0, $zero, $a0".into());
        self.emit("sub.d $a1, $zero, $a1".into());
        self.emit("sub.d $a1, $a1, $a4".into());
        self.emit(".Lcrc_sd_np:".into());
        self.emit("bge $a3, $zero, .Lcrc_sd_dp".into());
        self.emit("sltu $a4, $zero, $a2".into());
        self.emit("sub.d $a2, $zero, $a2".into());
        self.emit("sub.d $a3, $zero, $a3".into());
        self.emit("sub.d $a3, $a3, $a4".into());
        self.emit(".Lcrc_sd_dp:".into());
        self.emit("st.d $t5, $sp, 0".into());
        self.emit("bl .Lcrc_udivmod128".into());
        self.emit("ld.d $t5, $sp, 0".into());
        self.emit("bge $t5, $zero, .Lcrc_sd_done".into());
        self.emit("sltu $a4, $zero, $a0".into());
        self.emit("sub.d $a0, $zero, $a0".into());
        self.emit("sub.d $a1, $zero, $a1".into());
        self.emit("sub.d $a1, $a1, $a4".into());
        self.emit(".Lcrc_sd_done:".into());
        self.emit("ld.d $ra, $sp, 8".into());
        self.emit("addi.d $sp, $sp, 16".into());
        self.emit("ret".into());

        self.emit(".Lcrc_smod128:".into());
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $ra, $sp, 8".into());
        self.emit("st.d $a1, $sp, 0".into());
        self.emit("bge $a1, $zero, .Lcrc_sm_np".into());
        self.emit("sltu $a4, $zero, $a0".into());
        self.emit("sub.d $a0, $zero, $a0".into());
        self.emit("sub.d $a1, $zero, $a1".into());
        self.emit("sub.d $a1, $a1, $a4".into());
        self.emit(".Lcrc_sm_np:".into());
        self.emit("bge $a3, $zero, .Lcrc_sm_dp".into());
        self.emit("sltu $a4, $zero, $a2".into());
        self.emit("sub.d $a2, $zero, $a2".into());
        self.emit("sub.d $a3, $zero, $a3".into());
        self.emit("sub.d $a3, $a3, $a4".into());
        self.emit(".Lcrc_sm_dp:".into());
        self.emit("bl .Lcrc_udivmod128".into());
        self.emit("ld.d $t5, $sp, 0".into());
        self.emit("move $a0, $t2".into());
        self.emit("move $a1, $t3".into());
        self.emit("bge $t5, $zero, .Lcrc_sm_done".into());
        self.emit("sltu $a4, $zero, $a0".into());
        self.emit("sub.d $a0, $zero, $a0".into());
        self.emit("sub.d $a1, $zero, $a1".into());
        self.emit("sub.d $a1, $a1, $a4".into());
        self.emit(".Lcrc_sm_done:".into());
        self.emit("ld.d $ra, $sp, 8".into());
        self.emit("addi.d $sp, $sp, 16".into());
        self.emit("ret".into());

        // Shifts: ($a1:$a0) by $a2 & 127
        self.emit(".Lcrc_ashl128:".into());
        self.emit("andi $a2, $a2, 127".into());
        self.emit("beq $a2, $zero, .Lcrc_sh_done".into());
        self.emit("andi $t0, $a2, 64".into());
        self.emit("bne $t0, $zero, .Lcrc_ashl_ge64".into());
        self.emit("addi.d $t1, $zero, 64".into());
        self.emit("sub.d $t1, $t1, $a2".into());
        self.emit("srl.d $t2, $a0, $t1".into());
        self.emit("sll.d $a1, $a1, $a2".into());
        self.emit("or $a1, $a1, $t2".into());
        self.emit("sll.d $a0, $a0, $a2".into());
        self.emit("ret".into());
        self.emit(".Lcrc_ashl_ge64:".into());
        self.emit("sll.d $a1, $a0, $a2".into());
        self.emit("move $a0, $zero".into());
        self.emit("ret".into());

        self.emit(".Lcrc_lshr128:".into());
        self.emit("andi $a2, $a2, 127".into());
        self.emit("beq $a2, $zero, .Lcrc_sh_done".into());
        self.emit("andi $t0, $a2, 64".into());
        self.emit("bne $t0, $zero, .Lcrc_lshr_ge64".into());
        self.emit("addi.d $t1, $zero, 64".into());
        self.emit("sub.d $t1, $t1, $a2".into());
        self.emit("sll.d $t2, $a1, $t1".into());
        self.emit("srl.d $a0, $a0, $a2".into());
        self.emit("or $a0, $a0, $t2".into());
        self.emit("srl.d $a1, $a1, $a2".into());
        self.emit("ret".into());
        self.emit(".Lcrc_lshr_ge64:".into());
        self.emit("srl.d $a0, $a1, $a2".into());
        self.emit("move $a1, $zero".into());
        self.emit("ret".into());

        self.emit(".Lcrc_ashr128:".into());
        self.emit("andi $a2, $a2, 127".into());
        self.emit("beq $a2, $zero, .Lcrc_sh_done".into());
        self.emit("andi $t0, $a2, 64".into());
        self.emit("bne $t0, $zero, .Lcrc_ashr_ge64".into());
        self.emit("addi.d $t1, $zero, 64".into());
        self.emit("sub.d $t1, $t1, $a2".into());
        self.emit("sll.d $t2, $a1, $t1".into());
        self.emit("srl.d $a0, $a0, $a2".into());
        self.emit("or $a0, $a0, $t2".into());
        self.emit("sra.d $a1, $a1, $a2".into());
        self.emit("ret".into());
        self.emit(".Lcrc_ashr_ge64:".into());
        self.emit("sra.d $a0, $a1, $a2".into());
        self.emit("srai.d $a1, $a1, 63".into());
        self.emit(".Lcrc_sh_done:".into());
        self.emit("ret".into());
    }
}

impl Default for LoongArch64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for LoongArch64 {
    fn emit(&mut self, s: String) {
        self.out.push(s);
    }
    fn asm(&self) -> &Vec<String> {
        &self.out
    }
    fn slot(&self) -> usize {
        8
    }
    fn frame_align(&self) -> usize {
        16
    }
    fn asm_gp_name(&self, root: &str, _ty_size: usize, _modc: Option<char>) -> String {
        format!("${}", root.trim_start_matches('$').trim_start_matches('%'))
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("{}, 0", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        v.to_string()
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("move $a0, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "$a0" || reg == "a0" {
            None
        } else {
            Some(format!("move {}, $a0", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("fld.d $fa0, $a0, 0".into());
        self.emit("fld.d $fa1, $a0, 8".into());
    }

    fn set_va_save(&mut self, bytes: usize) {
        self.va_save = bytes;
    }

    fn nregs(&self) -> usize {
        LA_CREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n.min(LA_CREGS.len());
        self.update_extra_off();
    }
    fn reg_load(&mut self, i: usize) {
        self.emit(format!("move $a0, {}", LA_CREGS[i]));
    }
    fn reg_store(&mut self, i: usize) {
        self.emit(format!("move {}, $a0", LA_CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        let r = LA_CREGS[i];
        if delta == 0 {
            return;
        }
        self.add_imm(r, r, delta as isize);
    }
    fn nfregs(&self) -> usize {
        LA_FREGS.len()
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n.min(LA_FREGS.len());
        self.update_extra_off();
    }
    fn freg_load(&mut self, i: usize) {
        self.emit(format!("movfr2gr.d $a0, {}", LA_FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.emit(format!("movgr2fr.d {}, $a0", LA_FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        let off = self.local_off(slot);
        self.add_imm("$t0", "$fp", off);
        self.emit(format!("fst.d {}, $t0, 0", LA_FREGS[i]));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        let off = self.local_off(slot);
        self.add_imm("$t0", "$fp", off);
        self.emit(format!("fld.d {}, $t0, 0", LA_FREGS[i]));
    }
    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n.min(LA_FCONST.len());
        self.update_extra_off();
    }
    fn fconst_save(&mut self) {
        // $fs4..$fs7 are callee-saved in LP64D (saved/restored in prologue/epilogue).
    }
    fn fconst_restore(&mut self) {
        // $fs4..$fs7 are callee-saved in LP64D.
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
            self.add_imm("$sp", "$fp", -16);
            self.emit("ld.d $fp, $sp, 0".into());
            self.emit("ld.d $ra, $sp, 8".into());
            self.emit("addi.d $sp, $sp, 16".into());
        }
        self.emit(format!("b {}", name));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        self.frameless = self.no_frame
            && frame == 0
            && self.va_save == 0
            && self.nregs == 0
            && self.nfregs == 0
            && self.nconst_regs == 0;
        let mut f = (frame + self.extra_off + 16 + 15) & !15;
        if f < 16 {
            f = 16;
        }
        self.sp_save_off = f as isize - 16;
        self.emit(".text".into());
        self.emit(".balign 4".into());
        if !is_static {
            self.emit(format!(".globl {}", name));
        }
        self.emit(format!(".type {}, @function", name));
        self.emit(format!("{}:", name));
        if self.frameless {
            return;
        }
        self.add_imm("$sp", "$sp", -(f as isize));
        self.add_imm("$t0", "$sp", self.sp_save_off);
        self.emit("st.d $ra, $t0, 8".into());
        self.emit("st.d $fp, $t0, 0".into());
        self.add_imm("$fp", "$sp", f as isize);
        self.save_callee_regs();
    }

    fn func_end(&mut self, name: &str) {
        self.emit(format!(".Lret_{}:", name));
        if !self.frameless {
            self.restore_callee_regs();
            self.add_imm("$sp", "$fp", -16);
            self.emit("ld.d $fp, $sp, 0".into());
            self.emit("ld.d $ra, $sp, 8".into());
            self.emit("addi.d $sp, $sp, 16".into());
        }
        self.emit("ret".into());
        self.emit(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let mut st_off = 0isize;
        let n = params.len();
        let mut i = 0;
        while i < n {
            let g = params[i].1.group;
            let mut end = i + 1;
            if g != 0 {
                while end < n && params[end].1.group == g {
                    end += 1;
                }
            }
            let any_mem = (i..end).any(|k| params[k].1.mem);
            let need_gp = (i..end)
                .filter(|k| !matches!(params[*k].1.ty, Type::F32 | Type::F64))
                .count();
            let need_fp = (i..end)
                .filter(|k| matches!(params[*k].1.ty, Type::F32 | Type::F64))
                .count();
            if any_mem || gp + need_gp > 8 || fp + need_fp > 8 {
                for k in i..end {
                    let (slot, arg) = &params[k];
                    self.fp_load("$t0", st_off);
                    if matches!(arg.ty, Type::F32) {
                        self.emit("movgr2fr.w $fa0, $t0".into());
                        self.emit("fcvt.d.s $fa0, $fa0".into());
                        self.emit("movfr2gr.d $t0, $fa0".into());
                    }
                    self.fp_store("$t0", self.local_off(*slot));
                    st_off += 8;
                }
            } else {
                for k in i..end {
                    let (slot, arg) = &params[k];
                    let off = self.local_off(*slot);
                    match &arg.ty {
                        Type::F32 => {
                            self.emit(format!("fcvt.d.s $fa0, $fa{}", fp));
                            self.emit("movfr2gr.d $a0, $fa0".into());
                            self.fp_store("$a0", off);
                            fp += 1;
                        }
                        Type::F64 => {
                            self.emit(format!("movfr2gr.d $a0, $fa{}", fp));
                            self.fp_store("$a0", off);
                            fp += 1;
                        }
                        _ => {
                            self.fp_store(&format!("$a{}", gp), off);
                            gp += 1;
                        }
                    }
                }
            }
            i = end;
        }
    }

    fn va_save_regs(&mut self, area: usize) {
        for i in 0..8 {
            self.fp_store(
                &format!("$a{}", i),
                -(area as isize) - 16 + (i as isize) * 8,
            );
        }
    }

    fn va_start_state(&mut self, _state: usize, gp: u32, _fp: u32, area: usize) {
        let off = -(area as isize) - 16 + (gp as isize) * 8;
        self.add_imm("$t0", "$fp", off);
        self.emit("st.d $t0, $a0, 0".into());
    }

    fn va_copy_state(&mut self, _state: usize) {
        self.emit("ld.d $t0, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        self.emit("ld.d $t1, $t0, 0".into());
        self.emit("st.d $t1, $a0, 0".into());
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        self.emit("move $t2, $a0".into());
        self.emit("ld.d $t0, $t2, 0".into());
        self.emit("addi.d $t1, $t0, 8".into());
        self.emit("st.d $t1, $t2, 0".into());
        if matches!(ty, Type::F32) {
            self.emit("fld.s $fa0, $t0, 0".into());
            self.emit("fcvt.d.s $fa0, $fa0".into());
            self.emit("movfr2gr.d $a0, $fa0".into());
        } else {
            self.load_typed_at("$t0", 0, ty);
        }
    }

    fn trap(&mut self) {
        self.emit("dbar 0".into());
    }

    fn imm(&mut self, v: i64) {
        self.imm_to("$a0", v);
    }

    fn imm_bits(&mut self, v: u64) {
        self.imm_to("$a0", v as i64);
    }

    fn str_addr(&mut self, label: &str) {
        self.sym_addr_to("$a0", label);
    }

    fn local_addr(&mut self, slot: usize) {
        self.add_imm("$a0", "$fp", self.local_off(slot));
    }

    fn global_addr(&mut self, name: &str) {
        self.sym_addr_to("$a0", name);
    }

    fn local_load(&mut self, slot: usize) {
        self.fp_load("$a0", self.local_off(slot));
    }

    fn local_store(&mut self, slot: usize) {
        self.fp_store("$a0", self.local_off(slot));
    }

    fn global_load(&mut self, name: &str) {
        self.sym_addr_to("$t0", name);
        self.emit("ld.d $a0, $t0, 0".into());
    }

    fn global_store(&mut self, name: &str) {
        self.sym_addr_to("$t0", name);
        self.emit("st.d $a0, $t0, 0".into());
    }

    fn add_const(&mut self, off: usize) {
        self.add_imm("$a0", "$a0", off as isize);
    }

    fn add_scaled(&mut self, scale: usize) {
        self.emit("ld.d $t0, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        self.imm_to("$t1", scale as i64);
        self.emit("mul.d $a0, $a0, $t1".into());
        self.emit("add.d $a0, $t0, $a0".into());
    }

    fn load_ind(&mut self, ty: &Type) {
        self.emit("move $t2, $a0".into());
        self.load_typed_at("$t2", 0, ty);
    }

    fn store_ind(&mut self, ty: &Type) {
        self.emit("ld.d $t2, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        self.store_typed_at("$t2", 0, ty);
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.emit("move $a0, $sp".into());
    }

    fn tls_addr(&mut self, name: &str) {
        self.emit(format!("pcalau12i $a0, %gd_pc_hi20({})", name));
        self.emit(format!("addi.d $a0, $a0, %got_pc_lo12({})", name));
        self.emit("bl __tls_get_addr".into());
    }

    fn atomic_load(&mut self, ty: &Type) {
        self.emit("move $t2, $a0".into());
        self.emit("dbar 0".into());
        self.load_typed_at("$t2", 0, ty);
        self.emit("dbar 0".into());
    }

    fn atomic_store(&mut self, ty: &Type) {
        self.emit("ld.d $t2, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        self.emit("dbar 0".into());
        self.store_typed_at("$t2", 0, ty);
        self.emit("dbar 0".into());
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        self.atomic_fetch_op(BinOp::LogAnd, ty); // sentinel? No, let's handle exchange cleanly via helper!
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        self.emit("move $t2, $a0".into());
        self.emit("move $t3, $t0".into());
        let is_xchg = matches!(op, BinOp::LogAnd);
        let is64 = matches!(ty, Type::I64 | Type::U64 | Type::Ptr(_));
        self.emit("dbar 0".into());
        if matches!(ty, Type::I8 | Type::U8 | Type::Bool | Type::I16 | Type::U16) {
            let bits = if matches!(ty, Type::I8 | Type::U8 | Type::Bool) {
                8
            } else {
                16
            };
            let mask_imm = if bits == 8 { 0xffi64 } else { 0xffffi64 };
            self.emit("andi $t4, $t2, 3".into());
            self.emit("slli.d $t4, $t4, 3".into());
            self.emit("addi.d $t5, $zero, -4".into());
            self.emit("and $t2, $t2, $t5".into());
            self.imm_to("$t5", mask_imm);
            self.emit("sll.w $t5, $t5, $t4".into());
            self.emit("nor $t5, $t5, $zero".into());
            let loop_l = self.fresh("armw12");
            self.emit(format!("{}:", loop_l));
            self.emit("ll.w $t0, $t2, 0".into());
            self.emit("srl.w $a0, $t0, $t4".into());
            self.truncate_op_to("$a0", ty);
            if is_xchg {
                self.emit("move $t1, $t3".into());
            } else {
                match op {
                    BinOp::Add => self.emit("add.w $t1, $a0, $t3".into()),
                    BinOp::Sub => self.emit("sub.w $t1, $a0, $t3".into()),
                    BinOp::BitAnd => self.emit("and $t1, $a0, $t3".into()),
                    BinOp::BitOr => self.emit("or $t1, $a0, $t3".into()),
                    BinOp::BitXor => self.emit("xor $t1, $a0, $t3".into()),
                    _ => self.emit("move $t1, $t3".into()),
                }
            }
            if bits == 8 {
                self.emit("andi $t1, $t1, 255".into());
            } else {
                self.emit("bstrpick.d $t1, $t1, 15, 0".into());
            }
            self.emit("sll.w $t1, $t1, $t4".into());
            self.emit("and $t0, $t0, $t5".into());
            self.emit("or $t1, $t0, $t1".into());
            self.emit("sc.w $t1, $t2, 0".into());
            self.emit(format!("beq $t1, $zero, {}", loop_l));
            self.emit("dbar 0".into());
            return;
        }
        let ll = if is64 { "ll.d" } else { "ll.w" };
        let sc = if is64 { "sc.d" } else { "sc.w" };
        let loop_l = self.fresh("armw");
        self.emit(format!("{}:", loop_l));
        self.emit(format!("{} $a0, $t2, 0", ll));
        if is_xchg {
            self.emit("move $t1, $t3".into());
        } else {
            match op {
                BinOp::Add => self.emit(if is64 {
                    "add.d $t1, $a0, $t3".into()
                } else {
                    "add.w $t1, $a0, $t3".into()
                }),
                BinOp::Sub => self.emit(if is64 {
                    "sub.d $t1, $a0, $t3".into()
                } else {
                    "sub.w $t1, $a0, $t3".into()
                }),
                BinOp::BitAnd => self.emit("and $t1, $a0, $t3".into()),
                BinOp::BitOr => self.emit("or $t1, $a0, $t3".into()),
                BinOp::BitXor => self.emit("xor $t1, $a0, $t3".into()),
                _ => self.emit("move $t1, $t3".into()),
            }
        }
        self.emit(format!("{} $t1, $t2, 0", sc));
        self.emit(format!("beq $t1, $zero, {}", loop_l));
        self.emit("dbar 0".into());
        self.truncate_op_to("$a0", ty);
    }

    fn atomic_cas(&mut self, ty: &Type) {
        self.emit("move $t2, $a0".into()); // obj_ptr
        self.emit("move $t4, $t0".into()); // desired
        self.emit("ld.d $t3, $sp, 0".into()); // expected_ptr (not consumed)
        let is64 = matches!(ty, Type::I64 | Type::U64 | Type::Ptr(_));
        self.emit("dbar 0".into());
        self.load_typed_at("$t3", 0, ty);
        self.emit("move $t5, $a0".into()); // expected
        if matches!(ty, Type::I8 | Type::U8 | Type::Bool | Type::I16 | Type::U16) {
            let bits = if matches!(ty, Type::I8 | Type::U8 | Type::Bool) {
                8
            } else {
                16
            };
            let mask_imm = if bits == 8 { 0xffi64 } else { 0xffffi64 };
            self.emit("andi $t6, $t2, 3".into());
            self.emit("slli.d $t6, $t6, 3".into());
            self.emit("addi.d $t7, $zero, -4".into());
            self.emit("and $t2, $t2, $t7".into());
            self.imm_to("$t7", mask_imm);
            self.emit("sll.w $t7, $t7, $t6".into());
            self.emit("nor $t7, $t7, $zero".into());
            let loop_l = self.fresh("acas12");
            let fail_l = self.fresh("acas12_f");
            let done_l = self.fresh("acas12_d");
            self.emit(format!("{}:", loop_l));
            self.emit("ll.w $t0, $t2, 0".into());
            self.emit("srl.w $a0, $t0, $t6".into());
            self.truncate_op_to("$a0", ty);
            self.emit(format!("bne $a0, $t5, {}", fail_l));
            if bits == 8 {
                self.emit("andi $t1, $t4, 255".into());
            } else {
                self.emit("bstrpick.d $t1, $t4, 15, 0".into());
            }
            self.emit("sll.w $t1, $t1, $t6".into());
            self.emit("and $t0, $t0, $t7".into());
            self.emit("or $t1, $t0, $t1".into());
            self.emit("sc.w $t1, $t2, 0".into());
            self.emit(format!("beq $t1, $zero, {}", loop_l));
            self.emit("dbar 0".into());
            self.emit("addi.d $a0, $zero, 1".into());
            self.emit(format!("b {}", done_l));
            self.emit(format!("{}:", fail_l));
            self.emit("dbar 0".into());
            self.store_typed_at("$t3", 0, ty);
            self.emit("move $a0, $zero".into());
            self.emit(format!("{}:", done_l));
            return;
        }
        let ll = if is64 { "ll.d" } else { "ll.w" };
        let sc = if is64 { "sc.d" } else { "sc.w" };
        let loop_l = self.fresh("acas");
        let fail_l = self.fresh("acas_f");
        let done_l = self.fresh("acas_d");
        self.emit(format!("{}:", loop_l));
        self.emit(format!("{} $t0, $t2, 0", ll));
        self.emit("move $a0, $t0".into());
        self.truncate_op_to("$a0", ty);
        self.emit(format!("bne $a0, $t5, {}", fail_l));
        self.emit("move $t1, $t4".into());
        self.emit(format!("{} $t1, $t2, 0", sc));
        self.emit(format!("beq $t1, $zero, {}", loop_l));
        self.emit("dbar 0".into());
        self.emit("addi.d $a0, $zero, 1".into());
        self.emit(format!("b {}", done_l));
        self.emit(format!("{}:", fail_l));
        self.emit("dbar 0".into());
        self.store_typed_at("$t3", 0, ty);
        self.emit("move $a0, $zero".into());
        self.emit(format!("{}:", done_l));
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        self.i128_helpers = true;
        self.emit("ld.d $t0, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        if shift {
            self.emit("move $a2, $a0".into());
            self.emit("ld.d $a0, $t0, 0".into());
            self.emit("ld.d $a1, $t0, 8".into());
        } else {
            self.emit("move $t1, $a0".into());
            self.emit("ld.d $a0, $t0, 0".into());
            self.emit("ld.d $a1, $t0, 8".into());
            self.emit("ld.d $a2, $t1, 0".into());
            self.emit("ld.d $a3, $t1, 8".into());
        }
        self.emit(format!("bl {}", i128_helper_label(name)));
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $a0, $sp, 0".into());
        self.emit("st.d $a1, $sp, 8".into());
        self.emit("move $a0, $sp".into());
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.i128_helpers = true;
        self.emit("movgr2fr.d $fa0, $a0".into());
        self.emit(format!(
            "bl {}",
            if signed {
                ".Lcrc_fixdfti"
            } else {
                ".Lcrc_fixunsdfti"
            }
        ));
        self.emit("addi.d $sp, $sp, -16".into());
        self.emit("st.d $a0, $sp, 0".into());
        self.emit("st.d $a1, $sp, 8".into());
        self.emit("move $a0, $sp".into());
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.i128_helpers = true;
        self.emit("ld.d $a1, $a0, 8".into());
        self.emit("ld.d $a0, $a0, 0".into());
        self.emit(format!(
            "bl {}",
            if signed {
                ".Lcrc_floattidf"
            } else {
                ".Lcrc_floatuntidf"
            }
        ));
        self.emit("movfr2gr.d $a0, $fa0".into());
    }

    fn bool_normalize(&mut self) {
        self.emit("sltu $a0, $zero, $a0".into());
    }

    fn f32_round(&mut self) {
        self.emit("movgr2fr.d $fa0, $a0".into());
        self.emit("fcvt.s.d $fa0, $fa0".into());
        self.emit("fcvt.d.s $fa0, $fa0".into());
        self.emit("movfr2gr.d $a0, $fa0".into());
    }

    fn alloca(&mut self) {
        self.emit("addi.d $a0, $a0, 15".into());
        self.emit("addi.d $t0, $zero, -16".into());
        self.emit("and $a0, $a0, $t0".into());
        self.emit("sub.d $sp, $sp, $a0".into());
        self.emit("move $a0, $sp".into());
    }

    fn stack_restore(&mut self) {
        self.emit("move $sp, $a0".into());
    }

    fn push(&mut self) {
        self.emit("addi.d $sp, $sp, -8".into());
        self.emit("st.d $a0, $sp, 0".into());
    }

    fn pop_second(&mut self) {
        self.emit("ld.d $t0, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
    }

    fn drop_slots(&mut self, n: usize) {
        if n > 0 {
            self.add_imm("$sp", "$sp", (n * 8) as isize);
        }
    }

    fn peek(&mut self) {
        self.emit("ld.d $a0, $sp, 0".into());
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double || matches!(ty, Type::F32 | Type::F64) {
            self.emit("movgr2fr.d $fa0, $t0".into());
            self.emit("movgr2fr.d $fa1, $a0".into());
            if matches!(ty, Type::F32) {
                self.emit("fcvt.s.d $fa0, $fa0".into());
                self.emit("fcvt.s.d $fa1, $fa1".into());
                match op {
                    BinOp::Add => self.emit("fadd.s $fa0, $fa0, $fa1".into()),
                    BinOp::Sub => self.emit("fsub.s $fa0, $fa0, $fa1".into()),
                    BinOp::Mul => self.emit("fmul.s $fa0, $fa0, $fa1".into()),
                    BinOp::Div => self.emit("fdiv.s $fa0, $fa0, $fa1".into()),
                    _ => {}
                }
                self.emit("fcvt.d.s $fa0, $fa0".into());
            } else {
                match op {
                    BinOp::Add => self.emit("fadd.d $fa0, $fa0, $fa1".into()),
                    BinOp::Sub => self.emit("fsub.d $fa0, $fa0, $fa1".into()),
                    BinOp::Mul => self.emit("fmul.d $fa0, $fa0, $fa1".into()),
                    BinOp::Div => self.emit("fdiv.d $fa0, $fa0, $fa1".into()),
                    _ => {}
                }
            }
            self.emit("movfr2gr.d $a0, $fa0".into());
            return;
        }
        let is32 = matches!(ty, Type::I32 | Type::U32);
        let uns = matches!(
            ty,
            Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Bool
        );
        match op {
            BinOp::Add => self.emit(
                (if is32 {
                    "add.w $a0, $t0, $a0"
                } else {
                    "add.d $a0, $t0, $a0"
                })
                .into(),
            ),
            BinOp::Sub => self.emit(
                (if is32 {
                    "sub.w $a0, $t0, $a0"
                } else {
                    "sub.d $a0, $t0, $a0"
                })
                .into(),
            ),
            BinOp::Mul => self.emit(
                (if is32 {
                    "mul.w $a0, $t0, $a0"
                } else {
                    "mul.d $a0, $t0, $a0"
                })
                .into(),
            ),
            BinOp::Div => self.emit(
                match (is32, uns) {
                    (true, true) => "div.wu $a0, $t0, $a0",
                    (true, false) => "div.w $a0, $t0, $a0",
                    (false, true) => "div.du $a0, $t0, $a0",
                    (false, false) => "div.d $a0, $t0, $a0",
                }
                .into(),
            ),
            BinOp::Mod => self.emit(
                match (is32, uns) {
                    (true, true) => "mod.wu $a0, $t0, $a0",
                    (true, false) => "mod.w $a0, $t0, $a0",
                    (false, true) => "mod.du $a0, $t0, $a0",
                    (false, false) => "mod.d $a0, $t0, $a0",
                }
                .into(),
            ),
            BinOp::BitAnd => self.emit("and $a0, $t0, $a0".into()),
            BinOp::BitOr => self.emit("or $a0, $t0, $a0".into()),
            BinOp::BitXor => self.emit("xor $a0, $t0, $a0".into()),
            BinOp::Shl => self.emit(
                (if is32 {
                    "sll.w $a0, $t0, $a0"
                } else {
                    "sll.d $a0, $t0, $a0"
                })
                .into(),
            ),
            BinOp::Shr => self.emit(
                match (is32, uns) {
                    (true, true) => "srl.w $a0, $t0, $a0",
                    (true, false) => "sra.w $a0, $t0, $a0",
                    (false, true) => "srl.d $a0, $t0, $a0",
                    (false, false) => "sra.d $a0, $t0, $a0",
                }
                .into(),
            ),
            _ => {}
        }
        if matches!(ty, Type::U32) {
            self.emit("bstrpick.d $a0, $a0, 31, 0".into());
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double || matches!(ty, Type::F32 | Type::F64) {
            self.emit("movgr2fr.d $fa0, $t0".into());
            self.emit("movgr2fr.d $fa1, $a0".into());
            match op {
                BinOp::Eq => {
                    self.emit("fcmp.ceq.d $fcc0, $fa0, $fa1".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                }
                BinOp::Ne => {
                    self.emit("fcmp.ceq.d $fcc0, $fa0, $fa1".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                    self.emit("xori $a0, $a0, 1".into());
                }
                BinOp::Lt => {
                    self.emit("fcmp.clt.d $fcc0, $fa0, $fa1".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                }
                BinOp::Le => {
                    self.emit("fcmp.cle.d $fcc0, $fa0, $fa1".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                }
                BinOp::Gt => {
                    self.emit("fcmp.clt.d $fcc0, $fa1, $fa0".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                }
                BinOp::Ge => {
                    self.emit("fcmp.cle.d $fcc0, $fa1, $fa0".into());
                    self.emit("movcf2gr $a0, $fcc0".into());
                }
                _ => {}
            }
            return;
        }
        let uns = matches!(
            ty,
            Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Ptr(_) | Type::Bool
        );
        match op {
            BinOp::Eq => {
                self.emit("xor $a0, $t0, $a0".into());
                self.emit("sltui $a0, $a0, 1".into());
            }
            BinOp::Ne => {
                self.emit("xor $a0, $t0, $a0".into());
                self.emit("sltu $a0, $zero, $a0".into());
            }
            BinOp::Lt => self.emit(
                (if uns {
                    "sltu $a0, $t0, $a0"
                } else {
                    "slt $a0, $t0, $a0"
                })
                .into(),
            ),
            BinOp::Ge => {
                self.emit(
                    (if uns {
                        "sltu $a0, $t0, $a0"
                    } else {
                        "slt $a0, $t0, $a0"
                    })
                    .into(),
                );
                self.emit("xori $a0, $a0, 1".into());
            }
            BinOp::Gt => self.emit(
                (if uns {
                    "sltu $a0, $a0, $t0"
                } else {
                    "slt $a0, $a0, $t0"
                })
                .into(),
            ),
            BinOp::Le => {
                self.emit(
                    (if uns {
                        "sltu $a0, $a0, $t0"
                    } else {
                        "slt $a0, $a0, $t0"
                    })
                    .into(),
                );
                self.emit("xori $a0, $a0, 1".into());
            }
            _ => {}
        }
    }

    fn neg(&mut self, ty: &Type) {
        if matches!(ty, Type::F32 | Type::F64) {
            self.emit("movgr2fr.d $fa0, $a0".into());
            self.emit("fneg.d $fa0, $fa0".into());
            self.emit("movfr2gr.d $a0, $fa0".into());
        } else if matches!(ty, Type::I32 | Type::U32) {
            self.emit("sub.w $a0, $zero, $a0".into());
            if matches!(ty, Type::U32) {
                self.emit("bstrpick.d $a0, $a0, 31, 0".into());
            }
        } else {
            self.emit("sub.d $a0, $zero, $a0".into());
        }
    }

    fn logical_not(&mut self) {
        self.emit("sltui $a0, $a0, 1".into());
    }

    fn bit_not(&mut self) {
        self.emit("nor $a0, $a0, $zero".into());
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        let delta: i64 = if inc { 1 } else { -1 };
        self.emit("move $t2, $a0".into());
        self.load_typed_at("$t2", 0, ty);
        self.emit("move $t0, $a0".into());
        if matches!(ty, Type::F32 | Type::F64) {
            self.imm_to("$t1", delta);
            self.emit("movgr2fr.d $fa0, $a0".into());
            self.emit("movgr2fr.d $fa1, $t1".into());
            self.emit("ffint.d.l $fa1, $fa1".into());
            self.emit("fadd.d $fa0, $fa0, $fa1".into());
            if matches!(ty, Type::F32) {
                self.emit("fcvt.s.d $fa0, $fa0".into());
                self.emit("fcvt.d.s $fa0, $fa0".into());
            }
            self.emit("movfr2gr.d $a0, $fa0".into());
        } else {
            self.add_imm("$a0", "$a0", delta as isize);
            self.truncate_op_to("$a0", ty);
        }
        self.store_typed_at("$t2", 0, ty);
        if !pre {
            self.emit("move $a0, $t0".into());
        }
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        self.emit("ld.d $t2, $sp, 0".into());
        self.emit("addi.d $sp, $sp, 8".into());
        if matches!(op, AssignOp::Set) {
            self.store_typed_at("$t2", 0, ty);
            return;
        }
        self.emit("move $t3, $a0".into());
        self.load_typed_at("$t2", 0, ty);
        self.emit("move $t0, $a0".into());
        self.emit("move $a0, $t3".into());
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
        self.binop(bop, matches!(ty, Type::F32 | Type::F64), ty);
        self.store_typed_at("$t2", 0, ty);
    }

    fn copy_ind(&mut self, ty: &Type) {
        let sz = type_size(ty).max(1);
        let al = type_align(ty).max(1);
        self.emit("ld.d $t0, $sp, 0".into()); // src
        self.emit("addi.d $sp, $sp, 8".into());
        self.emit("move $t1, $a0".into()); // dst
        let mut off = 0usize;
        if al >= 8 {
            while off + 8 <= sz {
                if (-2048..=2047).contains(&(off as i64)) {
                    self.emit(format!("ld.d $t2, $t0, {}", off));
                    self.emit(format!("st.d $t2, $t1, {}", off));
                } else {
                    self.add_imm("$t3", "$t0", off as isize);
                    self.emit("ld.d $t2, $t3, 0".into());
                    self.add_imm("$t3", "$t1", off as isize);
                    self.emit("st.d $t2, $t3, 0".into());
                }
                off += 8;
            }
        }
        while off < sz {
            if (-2048..=2047).contains(&(off as i64)) {
                self.emit(format!("ld.bu $t2, $t0, {}", off));
                self.emit(format!("st.b $t2, $t1, {}", off));
            } else {
                self.add_imm("$t3", "$t0", off as isize);
                self.emit("ld.bu $t2, $t3, 0".into());
                self.add_imm("$t3", "$t1", off as isize);
                self.emit("st.b $t2, $t3, 0".into());
            }
            off += 1;
        }
        self.emit("move $a0, $t1".into());
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let from_f = matches!(from, Type::F32 | Type::F64);
        let to_f = matches!(to, Type::F32 | Type::F64);
        if matches!(to, Type::Bool) {
            if from_f {
                self.emit("movgr2fr.d $fa0, $a0".into());
                self.emit("movgr2fr.d $fa1, $zero".into());
                self.emit("fcmp.ceq.d $fcc0, $fa0, $fa1".into());
                self.emit("movcf2gr $a0, $fcc0".into());
                self.emit("xori $a0, $a0, 1".into());
            } else {
                self.emit("sltu $a0, $zero, $a0".into());
            }
            return;
        }
        if from_f && to_f {
            if matches!(from, Type::F64) && matches!(to, Type::F32) {
                self.f32_round();
            }
            return;
        }
        if !from_f && to_f {
            if matches!(from, Type::U64) {
                let pos = self.fresh("u2d_pos");
                let done = self.fresh("u2d_done");
                self.emit(format!("bge $a0, $zero, {}", pos));
                self.emit("andi $t0, $a0, 1".into());
                self.emit("srli.d $a0, $a0, 1".into());
                self.emit("or $a0, $a0, $t0".into());
                self.emit("movgr2fr.d $fa0, $a0".into());
                self.emit("ffint.d.l $fa0, $fa0".into());
                self.emit("fadd.d $fa0, $fa0, $fa0".into());
                self.emit(format!("b {}", done));
                self.emit(format!("{}:", pos));
                self.emit("movgr2fr.d $fa0, $a0".into());
                self.emit("ffint.d.l $fa0, $fa0".into());
                self.emit(format!("{}:", done));
                if matches!(to, Type::F32) {
                    self.emit("fcvt.s.d $fa0, $fa0".into());
                    self.emit("fcvt.d.s $fa0, $fa0".into());
                }
                self.emit("movfr2gr.d $a0, $fa0".into());
                return;
            }
            if matches!(from, Type::U32) {
                self.emit("bstrpick.d $a0, $a0, 31, 0".into());
            }
            self.emit("movgr2fr.d $fa0, $a0".into());
            self.emit("ffint.d.l $fa0, $fa0".into());
            if matches!(to, Type::F32) {
                self.emit("fcvt.s.d $fa0, $fa0".into());
                self.emit("fcvt.d.s $fa0, $fa0".into());
            }
            self.emit("movfr2gr.d $a0, $fa0".into());
            return;
        }
        if from_f && !to_f {
            self.emit("movgr2fr.d $fa0, $a0".into());
            if matches!(to, Type::U64) {
                let small = self.fresh("d2u_small");
                let done = self.fresh("d2u_done");
                self.emit("lu52i.d $t0, $zero, 1086".into());
                self.emit("movgr2fr.d $fa1, $t0".into());
                self.emit("fcmp.clt.d $fcc0, $fa0, $fa1".into());
                self.emit(format!("bcnez $fcc0, {}", small));
                self.emit("fsub.d $fa0, $fa0, $fa1".into());
                self.emit("ftintrz.l.d $fa0, $fa0".into());
                self.emit("movfr2gr.d $a0, $fa0".into());
                self.emit("lu52i.d $t0, $zero, -2048".into());
                self.emit("xor $a0, $a0, $t0".into());
                self.emit(format!("b {}", done));
                self.emit(format!("{}:", small));
                self.emit("ftintrz.l.d $fa0, $fa0".into());
                self.emit("movfr2gr.d $a0, $fa0".into());
                self.emit(format!("{}:", done));
                return;
            }
            self.emit("ftintrz.l.d $fa0, $fa0".into());
            self.emit("movfr2gr.d $a0, $fa0".into());
            self.truncate_op_to("$a0", to);
            return;
        }
        self.truncate_op_to("$a0", to);
    }

    fn label(&mut self, l: &str) {
        self.emit(format!("{}:", l));
    }

    fn jmp(&mut self, l: &str) {
        self.emit(format!("b {}", l));
    }
    fn jmp_acc(&mut self) {
        self.emit("jr $a0".into());
    }

    fn jump_if_zero(&mut self, l: &str) {
        self.emit(format!("beq $a0, $zero, {}", l));
    }

    fn jump_if_nonzero(&mut self, l: &str) {
        self.emit(format!("bne $a0, $zero, {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, _varargs: bool, _indirect: bool) -> usize {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let mut sc = 0usize;
        let n = args.len();
        let mut i = 0;
        while i < n {
            let g = args[i].group;
            let mut end = i + 1;
            if g != 0 {
                while end < n && args[end].group == g {
                    end += 1;
                }
            }
            let any_mem = (i..end).any(|k| args[k].mem);
            let need_gp = (i..end)
                .filter(|k| !matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            let need_fp = (i..end)
                .filter(|k| matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            if any_mem || gp + need_gp > 8 || fp + need_fp > 8 {
                sc += end - i;
            } else {
                gp += need_gp;
                fp += need_fp;
            }
            i = end;
        }
        let stack_bytes = if sc > 0 {
            (sc * 8).div_ceil(16) * 16
        } else {
            0
        };
        if stack_bytes > 0 {
            self.add_imm("$sp", "$sp", -(stack_bytes as isize));
        }
        stack_bytes
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let mut stack_slots: Vec<usize> = Vec::new();
        let n = args.len();
        let mut i = 0;
        while i < n {
            let g = args[i].group;
            let mut end = i + 1;
            if g != 0 {
                while end < n && args[end].group == g {
                    end += 1;
                }
            }
            let any_mem = (i..end).any(|k| args[k].mem);
            let need_gp = (i..end)
                .filter(|k| !matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            let need_fp = (i..end)
                .filter(|k| matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            if any_mem || gp + need_gp > 8 || fp + need_fp > 8 {
                for k in i..end {
                    stack_slots.push(k);
                }
            } else {
                gp += need_gp;
                fp += need_fp;
            }
            i = end;
        }
        let stack_bytes = if !stack_slots.is_empty() {
            (stack_slots.len() * 8).div_ceil(16) * 16
        } else {
            0
        };
        let _ = self.load_call_regs(args, stack_bytes);
        for (idx, &k) in stack_slots.iter().enumerate() {
            let src_off = ((n - 1 - k) * 8 + stack_bytes) as isize;
            let dst_off = (idx * 8) as isize;
            if (-2048..=2047).contains(&(src_off as i64)) {
                self.emit(format!("ld.d $t0, $sp, {}", src_off));
            } else {
                self.add_imm("$t1", "$sp", src_off);
                self.emit("ld.d $t0, $t1, 0".into());
            }
            if (-2048..=2047).contains(&(dst_off as i64)) {
                self.emit(format!("st.d $t0, $sp, {}", dst_off));
            } else {
                self.add_imm("$t1", "$sp", dst_off);
                self.emit("st.d $t0, $t1, 0".into());
            }
        }
        self.emit(format!("bl {}", name));
    }

    fn call_indirect(&mut self, args: &[Arg], _varargs: bool) {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let mut stack_slots: Vec<usize> = Vec::new();
        let n = args.len();
        let mut i = 0;
        while i < n {
            let g = args[i].group;
            let mut end = i + 1;
            if g != 0 {
                while end < n && args[end].group == g {
                    end += 1;
                }
            }
            let any_mem = (i..end).any(|k| args[k].mem);
            let need_gp = (i..end)
                .filter(|k| !matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            let need_fp = (i..end)
                .filter(|k| matches!(args[*k].ty, Type::F32 | Type::F64))
                .count();
            if any_mem || gp + need_gp > 8 || fp + need_fp > 8 {
                for k in i..end {
                    stack_slots.push(k);
                }
            } else {
                gp += need_gp;
                fp += need_fp;
            }
            i = end;
        }
        let stack_bytes = if !stack_slots.is_empty() {
            (stack_slots.len() * 8).div_ceil(16) * 16
        } else {
            0
        };
        let _ = self.load_call_regs(args, stack_bytes);
        let fptr_off = (stack_bytes + n * 8) as isize;
        if (-2048..=2047).contains(&(fptr_off as i64)) {
            self.emit(format!("ld.d $t3, $sp, {}", fptr_off));
        } else {
            self.add_imm("$t1", "$sp", fptr_off);
            self.emit("ld.d $t3, $t1, 0".into());
        }
        for (idx, &k) in stack_slots.iter().enumerate() {
            let src_off = ((n - 1 - k) * 8 + stack_bytes) as isize;
            let dst_off = (idx * 8) as isize;
            if (-2048..=2047).contains(&(src_off as i64)) {
                self.emit(format!("ld.d $t0, $sp, {}", src_off));
            } else {
                self.add_imm("$t1", "$sp", src_off);
                self.emit("ld.d $t0, $t1, 0".into());
            }
            if (-2048..=2047).contains(&(dst_off as i64)) {
                self.emit(format!("st.d $t0, $sp, {}", dst_off));
            } else {
                self.add_imm("$t1", "$sp", dst_off);
                self.emit("st.d $t0, $t1, 0".into());
            }
        }
        self.emit("jirl $ra, $t3, 0".into());
    }

    fn after_call(&mut self, ret: &Type) {
        match ret {
            Type::F32 => {
                self.emit("fcvt.d.s $fa0, $fa0".into());
                self.emit("movfr2gr.d $a0, $fa0".into());
            }
            Type::F64 => {
                self.emit("movfr2gr.d $a0, $fa0".into());
            }
            _ => {}
        }
    }

    fn ret(&mut self, ret: &Type) {
        match ret {
            Type::F32 => {
                self.emit("movgr2fr.d $fa0, $a0".into());
                self.emit("fcvt.s.d $fa0, $fa0".into());
            }
            Type::F64 => {
                self.emit("movgr2fr.d $fa0, $a0".into());
            }
            _ => {}
        }
    }

    fn finish(&mut self) {
        if self.i128_helpers {
            self.emit(".text".into());
            self.emit(".balign 4".into());
            self.emit_i128_helpers();
            for l in [
                // u128/i128 -> double
                ".Lcrc_floatuntidf:",
                "movgr2fr.d $fa0, $a0",
                "ffint.d.l $fa0, $fa0",
                "beqz $a1, 1f",
                "movgr2fr.d $fa1, $a1",
                "ffint.d.l $fa1, $fa1",
                "lu52i.d $t0, $zero, 0x43f",
                "movgr2fr.d $fa2, $t0",
                "fmadd.d $fa0, $fa1, $fa2, $fa0",
                "1:",
                "ret",
                ".Lcrc_floattidf:",
                "bge $a1, $zero, .Lcrc_floatuntidf",
                "addi.d $sp, $sp, -16",
                "st.d $ra, $sp, 0",
                "sltui $t5, $a0, 1",
                "nor $a0, $a0, $zero",
                "nor $a1, $a1, $zero",
                "addi.d $a0, $a0, 1",
                "add.d $a1, $a1, $t5",
                "bl .Lcrc_floatuntidf",
                "fneg.d $fa0, $fa0",
                "ld.d $ra, $sp, 0",
                "addi.d $sp, $sp, 16",
                "ret",
                // double -> u128/i128
                ".Lcrc_fixunsdfti:",
                "ftintrz.l.d $fa2, $fa0",
                "movfr2gr.d $a0, $fa2",
                "move $a1, $zero",
                "lu52i.d $t0, $zero, 0x43f",
                "movgr2fr.d $fa1, $t0",
                "fcmp.clt.d $fcc0, $fa0, $fa1",
                "bcnez $fcc0, 1f",
                "fdiv.d $fa2, $fa0, $fa1",
                "ftintrz.l.d $fa3, $fa2",
                "movfr2gr.d $a1, $fa3",
                "ffint.d.l $fa3, $fa3",
                "fmsub.d $fa2, $fa3, $fa1, $fa0",
                "ftintrz.l.d $fa2, $fa2",
                "movfr2gr.d $a0, $fa2",
                "1:",
                "ret",
                ".Lcrc_fixdfti:",
                "movfr2gr.d $t2, $fa0",
                "bge $t2, $zero, .Lcrc_fixunsdfti",
                "addi.d $sp, $sp, -16",
                "st.d $ra, $sp, 0",
                "fneg.d $fa0, $fa0",
                "bl .Lcrc_fixunsdfti",
                "sltui $t5, $a0, 1",
                "nor $a0, $a0, $zero",
                "nor $a1, $a1, $zero",
                "addi.d $a0, $a0, 1",
                "add.d $a1, $a1, $t5",
                "ld.d $ra, $sp, 0",
                "addi.d $sp, $sp, 16",
                "ret",
            ] {
                self.emit(l.into());
            }
        }
    }
}
