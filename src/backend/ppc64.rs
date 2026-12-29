// src/backend/ppc64.rs - PowerPC 64-bit Little-Endian (ELFv2 ABI) backend.
//
// Register / frame convention:
//   r3         integer accumulator (and double bit-carrier between codegen & backend)
//   r11        second operand popped from stack (pop_second)
//   r12        scratch / call target (ELFv2 ABI: holds entry point on indirect calls)
//   r0         scratch (only zero in base-register position / addi r, 0, imm)
//   r1         stack pointer (16-byte aligned; 32-byte ELFv2 ABI save header)
//   r2         TOC pointer
//   r31        frame pointer; locals live at negative offsets from r31
//   f1/f2      FP scratch & return registers (f1..f13 arg regs)
//   r3..r10    integer arg regs (8 GP args)

use crate::ast::{type_align, type_size, AssignOp, BinOp, Type};
use crate::backend::{Arg, Backend};

const PPC_CREGS: [&str; 4] = ["18", "19", "20", "21"];
const PPC_FREGS: [&str; 4] = ["18", "19", "20", "21"];
const PPC_FCONST: [&str; 4] = ["22", "23", "24", "25"];

pub struct Ppc64 {
    out: Vec<String>,
    lbl: usize,
    va_save: usize,
    va_gp: usize,
    pic: bool,
    nregs: usize,
    nfregs: usize,
    nconst_regs: usize,
    extra_off: usize,
    no_frame: bool,
    frameless: bool,
    need_i128_helpers: bool,
}

impl Ppc64 {
    pub fn new() -> Ppc64 {
        Self::with_pic(false)
    }
    pub fn with_pic(pic: bool) -> Ppc64 {
        Ppc64 {
            out: Vec::new(),
            lbl: 0,
            va_save: 0,
            va_gp: 0,
            pic,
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
    fn local_off(&self, slot: usize) -> isize {
        -(slot as isize) - self.extra_off as isize
    }
    fn save_callee_regs(&mut self) {
        for i in 0..self.nregs {
            self.emit(format!("std {}, -{}(31)", PPC_CREGS[i], 8 * (i + 1)));
        }
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        for i in 0..self.nfregs {
            self.emit(format!("stfd {}, -{}(31)", PPC_FREGS[i], g + 8 * (i + 1)));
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
                "stfd {}, -{}(31)",
                PPC_FCONST[i],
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
            self.emit(format!(
                "lfd {}, -{}(31)",
                PPC_FCONST[i],
                g + f + 8 * (i + 1)
            ));
        }
        for i in 0..self.nfregs {
            self.emit(format!("lfd {}, -{}(31)", PPC_FREGS[i], g + 8 * (i + 1)));
        }
        for i in 0..self.nregs {
            self.emit(format!("ld {}, -{}(31)", PPC_CREGS[i], 8 * (i + 1)));
        }
    }

    fn fresh(&mut self, pfx: &str) -> String {
        let id = self.lbl;
        self.lbl += 1;
        format!(".Lppc_{}_{}", pfx, id)
    }

    fn imm_to(&mut self, reg: &str, v: i64) {
        if (-32768..=32767).contains(&v) {
            self.emit(format!("li {}, {}", reg, v));
            return;
        }
        let u = v as u64;
        if (u & 0xffff_ffff_0000_0000) == 0 || (v >= i32::MIN as i64 && v <= i32::MAX as i64) {
            let lo = u & 0xffff;
            let hi = ((u >> 16) & 0xffff) as i16;
            self.emit(format!("lis {}, {}", reg, hi));
            if lo != 0 {
                self.emit(format!("ori {}, {}, {}", reg, reg, lo));
            }
            return;
        }
        let b3 = ((u >> 48) & 0xffff) as i16;
        let b2 = (u >> 32) & 0xffff;
        let b1 = (u >> 16) & 0xffff;
        let b0 = u & 0xffff;
        self.emit(format!("lis {}, {}", reg, b3));
        if b2 != 0 {
            self.emit(format!("ori {}, {}, {}", reg, reg, b2));
        }
        self.emit(format!("sld {}, {}, 32", reg, reg));
        if b1 != 0 {
            self.emit(format!("oris {}, {}, {}", reg, reg, b1));
        }
        if b0 != 0 {
            self.emit(format!("ori {}, {}, {}", reg, reg, b0));
        }
    }

    fn fp_load_off(&mut self, dst: &str, off: isize) {
        if (-32768..=32767).contains(&(off as i64)) {
            self.emit(format!("ld {}, {}(31)", dst, off));
        } else {
            self.imm_to("12", off as i64);
            self.emit(format!("ldx {}, 31, 12", dst));
        }
    }

    fn fp_store_off(&mut self, src: &str, off: isize) {
        if (-32768..=32767).contains(&(off as i64)) {
            self.emit(format!("std {}, {}(31)", src, off));
        } else {
            self.imm_to("12", off as i64);
            self.emit(format!("stdx {}, 31, 12", src));
        }
    }

    fn load_typed_at(&mut self, base: &str, off: isize, ty: &Type) {
        let ins = match ty {
            Type::I8 => "lbz",
            Type::U8 | Type::Bool => "lbz",
            Type::I16 => "lha",
            Type::U16 => "lhz",
            Type::I32 => "lwa",
            Type::U32 => "lwz",
            Type::F32 => {
                self.emit(format!("lfs 1, {}({})", off, base));
                self.emit("mffprd 3, 1".into());
                return;
            }
            Type::F64 => {
                self.emit(format!("lfd 1, {}({})", off, base));
                self.emit("mffprd 3, 1".into());
                return;
            }
            _ => "ld",
        };
        if (-32768..=32767).contains(&(off as i64)) {
            self.emit(format!("{} 3, {}({})", ins, off, base));
        } else {
            self.imm_to("12", off as i64);
            let xins = match ins {
                "lbz" => "lbzx",
                "lha" => "lhax",
                "lhz" => "lhzx",
                "lwa" => "lwax",
                "lwz" => "lwzx",
                _ => "ldx",
            };
            self.emit(format!("{} 3, {}, {}", xins, base, "12"));
        }
        if matches!(ty, Type::I8) {
            self.emit("extsb 3, 3".into());
        }
    }

    fn store_typed_at(&mut self, base: &str, off: isize, ty: &Type) {
        if matches!(ty, Type::F32) {
            self.emit("mtfprd 1, 3".into());
            self.emit(format!("stfs 1, {}({})", off, base));
            return;
        }
        if matches!(ty, Type::F64) {
            self.emit("mtfprd 1, 3".into());
            self.emit(format!("stfd 1, {}({})", off, base));
            return;
        }
        let ins = match ty {
            Type::I8 | Type::U8 | Type::Bool => "stb",
            Type::I16 | Type::U16 => "sth",
            Type::I32 | Type::U32 => "stw",
            _ => "std",
        };
        if (-32768..=32767).contains(&(off as i64)) {
            self.emit(format!("{} 3, {}({})", ins, off, base));
        } else {
            self.imm_to("12", off as i64);
            let xins = match ins {
                "stb" => "stbx",
                "sth" => "sthx",
                "stw" => "stwx",
                _ => "stdx",
            };
            self.emit(format!("{} 3, {}, 12", xins, base));
        }
    }
}

impl Default for Ppc64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for Ppc64 {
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
        root.trim_start_matches('r')
            .trim_start_matches('$')
            .trim_start_matches('%')
            .to_string()
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("0({})", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        v.to_string()
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("mr 3, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "3" || reg == "r3" {
            None
        } else {
            Some(format!("mr {}, 3", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("lfd 1, 0(3)".into());
        self.emit("lfd 2, 8(3)".into());
    }

    fn set_va_save(&mut self, bytes: usize) {
        self.va_save = bytes;
    }

    fn nregs(&self) -> usize {
        PPC_CREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n.min(PPC_CREGS.len());
        self.update_extra_off();
    }
    fn reg_load(&mut self, i: usize) {
        self.emit(format!("mr 3, {}", PPC_CREGS[i]));
    }
    fn reg_store(&mut self, i: usize) {
        self.emit(format!("mr {}, 3", PPC_CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        let r = PPC_CREGS[i];
        if delta == 0 {
            return;
        }
        if (-32768..=32767).contains(&delta) {
            self.emit(format!("addi {}, {}, {}", r, r, delta));
        } else {
            self.imm_to("12", delta);
            self.emit(format!("add {}, {}, 12", r, r));
        }
    }
    fn nfregs(&self) -> usize {
        PPC_FREGS.len()
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n.min(PPC_FREGS.len());
        self.update_extra_off();
    }
    fn freg_load(&mut self, i: usize) {
        self.emit(format!("mffprd 3, {}", PPC_FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.emit(format!("mtfprd {}, 3", PPC_FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        let off = self.local_off(slot);
        self.emit(format!("stfd {}, {}(31)", PPC_FREGS[i], off));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        let off = self.local_off(slot);
        self.emit(format!("lfd {}, {}(31)", PPC_FREGS[i], off));
    }
    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n.min(PPC_FCONST.len());
        self.update_extra_off();
    }
    fn fconst_save(&mut self) {
        // f22..f25 are callee-saved in ELFv2 (saved/restored in prologue/epilogue).
    }
    fn fconst_restore(&mut self) {
        // f22..f25 are callee-saved in ELFv2.
    }
    fn va_save_regs(&mut self, area: usize) {
        let base = self.local_off(area);
        for i in 0..8 {
            self.fp_store_off(&(3 + i).to_string(), base + (i * 8) as isize);
        }
    }
    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, area: usize) {
        let base = self.local_off(area) + (self.va_gp.min(8) * 8) as isize;
        if (-32768..=32767).contains(&(base as i64)) {
            self.emit(format!("addi 12, 31, {}", base));
        } else {
            self.imm_to("12", base as i64);
            self.emit("add 12, 31, 12".into());
        }
        self.emit("std 12, 0(3)".into());
    }
    fn va_copy_state(&mut self, _state: usize) {
        self.emit("std 11, 0(3)".into());
    }
    fn va_arg_fetch(&mut self, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::Ppc64, ty);
        let step = ((sz + 7) & !7).max(8);
        self.emit("ld 12, 0(3)".into());
        self.emit(format!("addi 10, 12, {}", step));
        self.emit("std 10, 0(3)".into());
        self.emit("mr 3, 12".into());
        self.load_ind(ty);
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
            self.emit("addi 1, 31, 16".into());
            self.emit("ld 0, 16(1)".into());
            self.emit("mtlr 0".into());
            self.emit("ld 31, -8(1)".into());
        }
        self.emit(format!("b {}", name));
    }
    fn tls_addr(&mut self, name: &str) {
        self.emit(format!("addis 3, 13, {}@tprel@ha", name));
        self.emit(format!("addi 3, 3, {}@tprel@l", name));
    }

    fn atomic_load(&mut self, ty: &Type) {
        self.emit("sync".into());
        self.load_ind(ty);
        self.emit("lwsync".into());
    }

    fn atomic_store(&mut self, ty: &Type) {
        self.emit("lwsync".into());
        let sz = crate::ast::type_size_for(crate::backend::Target::Ppc64, ty);
        match sz {
            1 => self.emit("stb 11, 0(3)".into()),
            2 => self.emit("sth 11, 0(3)".into()),
            4 => self.emit("stw 11, 0(3)".into()),
            _ => self.emit("std 11, 0(3)".into()),
        }
        self.emit("sync".into());
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::Ppc64, ty);
        let (lx, sx) = match sz {
            1 => ("lbarx", "stbcx."),
            2 => ("lharx", "sthcx."),
            4 => ("lwarx", "stwcx."),
            _ => ("ldarx", "stdcx."),
        };
        let lp = self.fresh("xchg");
        self.emit("lwsync".into());
        self.emit(format!("{}:", lp));
        self.emit(format!("{} 10, 0, 3", lx));
        self.emit(format!("{} 11, 0, 3", sx));
        self.emit(format!("bne {}", lp));
        self.emit("isync".into());
        self.emit("mr 3, 10".into());
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::Ppc64, ty);
        let (lx, sx) = match sz {
            1 => ("lbarx", "stbcx."),
            2 => ("lharx", "sthcx."),
            4 => ("lwarx", "stwcx."),
            _ => ("ldarx", "stdcx."),
        };
        let insn = match op {
            BinOp::Add => "add 9, 10, 11",
            BinOp::Sub => "subf 9, 11, 10",
            BinOp::BitAnd => "and 9, 10, 11",
            BinOp::BitOr => "or 9, 10, 11",
            BinOp::BitXor => "xor 9, 10, 11",
            _ => return,
        };
        let lp = self.fresh("fop");
        self.emit("lwsync".into());
        self.emit(format!("{}:", lp));
        self.emit(format!("{} 10, 0, 3", lx));
        self.emit(insn.into());
        self.emit(format!("{} 9, 0, 3", sx));
        self.emit(format!("bne {}", lp));
        self.emit("isync".into());
        self.emit("mr 3, 10".into());
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::Ppc64, ty);
        let (lx, sx, ld_exp, st_exp, cmp) = match sz {
            1 => ("lbarx", "stbcx.", "lbz", "stb", "cmpw"),
            2 => ("lharx", "sthcx.", "lhz", "sth", "cmpw"),
            4 => ("lwarx", "stwcx.", "lwz", "stw", "cmpw"),
            _ => ("ldarx", "stdcx.", "ld", "std", "cmpd"),
        };
        let lp = self.fresh("cas");
        let fail = self.fresh("casf");
        let done = self.fresh("casd");
        self.emit("ld 8, 0(1)".into()); // expected addr (not consumed)
        self.emit(format!("{} 9, 0(8)", ld_exp));
        self.emit("lwsync".into());
        self.emit(format!("{}:", lp));
        self.emit(format!("{} 10, 0, 3", lx));
        self.emit(format!("{} 10, 9", cmp));
        self.emit(format!("bne {}", fail));
        self.emit(format!("{} 11, 0, 3", sx));
        self.emit(format!("bne {}", lp));
        self.emit("isync".into());
        self.emit("li 3, 1".into());
        self.emit(format!("b {}", done));
        self.emit(format!("{}:", fail));
        self.emit(format!("{} 10, 0(8)", st_exp));
        self.emit("li 3, 0".into());
        self.emit(format!("{}:", done));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        self.emit(".text".into());
        if !is_static {
            self.emit(format!(".globl {}", name));
        }
        self.emit(format!(".type {}, @function", name));
        self.emit(format!("{}:", name));
        self.frameless = self.no_frame
            && frame == 0
            && self.va_save == 0
            && self.nregs == 0
            && self.nfregs == 0
            && self.nconst_regs == 0;
        if self.frameless {
            return;
        }
        let total = (frame + self.extra_off + self.va_save + 48).div_ceil(16) * 16;
        self.emit("mflr 0".into());
        self.emit("std 0, 16(1)".into());
        self.emit("std 31, -8(1)".into());
        self.imm_to("12", -(total as i64));
        self.emit("stdux 1, 1, 12".into());
        self.imm_to("31", total as i64 - 16);
        self.emit("add 31, 31, 1".into());
        self.save_callee_regs();
    }

    fn func_end(&mut self, name: &str) {
        self.emit(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let mut gp = 0usize;
        let mut fp = 0usize;
        for (slot, arg) in params {
            let off = self.local_off(*slot);
            if matches!(arg.ty, Type::F32 | Type::F64) && !arg.mem && fp < 13 {
                let freg = 1 + fp;
                self.emit(format!("mffprd 3, {}", freg));
                self.fp_store_off("3", off);
                fp += 1;
            } else if !arg.mem && gp < 8 {
                let rreg = 3 + gp;
                self.fp_store_off(&rreg.to_string(), off);
                gp += 1;
            } else {
                // Incoming stack arg above caller's 32-byte ELFv2 header + 64-byte parameter save area.
                let caller_off = 16 + 32 + 64 + ((gp.saturating_sub(8)) as isize) * 8;
                self.fp_load_off("3", caller_off);
                self.fp_store_off("3", off);
                gp += 1;
            }
        }
        self.va_gp = gp;
    }

    fn trap(&mut self) {
        self.emit("trap".into());
    }

    fn imm(&mut self, v: i64) {
        self.imm_to("3", v);
    }

    fn imm_bits(&mut self, v: u64) {
        self.imm_to("3", v as i64);
    }

    fn str_addr(&mut self, label: &str) {
        self.global_addr(label);
    }

    fn local_addr(&mut self, slot: usize) {
        let off = self.local_off(slot);
        if (-32768..=32767).contains(&(off as i64)) {
            self.emit(format!("addi 3, 31, {}", off));
        } else {
            self.imm_to("12", off as i64);
            self.emit("add 3, 31, 12".into());
        }
    }

    fn global_addr(&mut self, name: &str) {
        if self.pic {
            self.emit(format!("addis 3, 2, {}@toc@ha", name));
            self.emit(format!("ld 3, {}@toc@l(3)", name));
        } else {
            self.emit(format!("lis 3, {}@ha", name));
            self.emit(format!("addi 3, 3, {}@l", name));
        }
    }
    fn func_addr(&mut self, name: &str) {
        self.global_addr(name);
    }

    fn local_load(&mut self, slot: usize) {
        self.fp_load_off("3", -(slot as isize));
    }

    fn local_store(&mut self, slot: usize) {
        self.fp_store_off("3", -(slot as isize));
    }

    fn global_load(&mut self, name: &str) {
        self.global_addr(name);
        self.emit("ld 3, 0(3)".into());
    }

    fn global_store(&mut self, name: &str) {
        self.emit("mr 12, 3".into());
        self.global_addr(name);
        self.emit("std 12, 0(3)".into());
        self.emit("mr 3, 12".into());
    }

    fn add_const(&mut self, off: usize) {
        if off == 0 {
            return;
        }
        if off <= 32767 {
            self.emit(format!("addi 3, 3, {}", off));
        } else {
            self.imm_to("12", off as i64);
            self.emit("add 3, 3, 12".into());
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        self.imm_to("12", scale as i64);
        self.emit("mulld 3, 3, 12".into());
        self.emit("add 3, 11, 3".into());
    }

    fn load_ind(&mut self, ty: &Type) {
        self.load_typed_at("3", 0, ty);
    }

    fn store_ind(&mut self, ty: &Type) {
        // Entry: r3 = dst addr, r11 = value
        self.emit("mr 12, 3".into());
        self.emit("mr 3, 11".into());
        self.store_typed_at("12", 0, ty);
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.emit("mr 12, 3".into());
        self.emit("mr 3, 11".into());
        self.emit("mr 11, 12".into());
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.emit("mr 3, 1".into());
    }

    fn alloca(&mut self) {
        self.emit("addi 3, 3, 15".into());
        self.emit("li 12, -16".into());
        self.emit("and 3, 3, 12".into());
        self.emit("subf 3, 3, 1".into());
        self.emit("ld 12, 0(1)".into());
        self.emit("mr 1, 3".into());
        self.emit("std 12, 0(1)".into());
        self.emit("addi 3, 1, 32".into());
    }

    fn stack_restore(&mut self) {
        self.emit("mr 1, 3".into());
    }

    fn push(&mut self) {
        self.emit("stdu 3, -8(1)".into());
    }

    fn pop_second(&mut self) {
        self.emit("ld 11, 0(1)".into());
        self.emit("addi 1, 1, 8".into());
    }

    fn drop_slots(&mut self, n: usize) {
        if n > 0 {
            let b = (n * 8) as i64;
            if b <= 32767 {
                self.emit(format!("addi 1, 1, {}", b));
            } else {
                self.imm_to("12", b);
                self.emit("add 1, 1, 12".into());
            }
        }
    }

    fn peek(&mut self) {
        self.emit("ld 3, 0(1)".into());
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.emit("mtfprd 1, 11".into());
            self.emit("mtfprd 2, 3".into());
            let f32 = matches!(ty, Type::F32);
            let ins = match (op, f32) {
                (BinOp::Add, true) => "fadds",
                (BinOp::Sub, true) => "fsubs",
                (BinOp::Mul, true) => "fmuls",
                (BinOp::Div, true) => "fdivs",
                (BinOp::Add, false) => "fadd",
                (BinOp::Sub, false) => "fsub",
                (BinOp::Mul, false) => "fmul",
                _ => "fdiv",
            };
            self.emit(format!("{} 1, 1, 2", ins));
            self.emit("mffprd 3, 1".into());
            return;
        }
        let is32 = matches!(ty, Type::I32 | Type::U32);
        let signed = matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64);
        match op {
            BinOp::Add => self.emit("add 3, 11, 3".into()),
            BinOp::Sub => self.emit("subf 3, 3, 11".into()),
            BinOp::Mul => self.emit(
                if is32 {
                    "mullw 3, 11, 3"
                } else {
                    "mulld 3, 11, 3"
                }
                .into(),
            ),
            BinOp::Div => {
                let ins = match (is32, signed) {
                    (true, true) => "divw",
                    (true, false) => "divwu",
                    (false, true) => "divd",
                    (false, false) => "divdu",
                };
                self.emit(format!("{} 3, 11, 3", ins));
            }
            BinOp::Mod => {
                let (d_ins, m_ins) = match (is32, signed) {
                    (true, true) => ("divw", "mullw"),
                    (true, false) => ("divwu", "mullw"),
                    (false, true) => ("divd", "mulld"),
                    (false, false) => ("divdu", "mulld"),
                };
                self.emit(format!("{} 12, 11, 3", d_ins));
                self.emit(format!("{} 12, 12, 3", m_ins));
                self.emit("subf 3, 12, 11".into());
            }
            BinOp::BitAnd => self.emit("and 3, 11, 3".into()),
            BinOp::BitOr => self.emit("or 3, 11, 3".into()),
            BinOp::BitXor => self.emit("xor 3, 11, 3".into()),
            BinOp::Shl => self.emit(if is32 { "slw 3, 11, 3" } else { "sld 3, 11, 3" }.into()),
            BinOp::Shr => {
                let ins = match (is32, signed) {
                    (true, true) => "sraw",
                    (true, false) => "srw",
                    (false, true) => "srad",
                    (false, false) => "srd",
                };
                self.emit(format!("{} 3, 11, 3", ins));
            }
            _ => {}
        }
        if is32 && signed {
            self.emit("extsw 3, 3".into());
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        let t_lbl = self.fresh("cmpt");
        let e_lbl = self.fresh("cmpe");
        if double {
            self.emit("mtfprd 1, 11".into());
            self.emit("mtfprd 2, 3".into());
            self.emit("fcmpu 0, 1, 2".into());
            let br = match op {
                BinOp::Eq => "beq",
                BinOp::Ne => "bne",
                BinOp::Lt => "blt",
                BinOp::Le => "ble",
                BinOp::Gt => "bgt",
                BinOp::Ge => "bge",
                _ => "bne",
            };
            self.emit(format!("{} {}", br, t_lbl));
        } else {
            let is32 = matches!(ty, Type::I32 | Type::U32);
            let signed = matches!(ty, Type::I8 | Type::I16 | Type::I32 | Type::I64);
            let cmp = match (is32, signed) {
                (true, true) => "cmpw",
                (true, false) => "cmplw",
                (false, true) => "cmpd",
                (false, false) => "cmpld",
            };
            self.emit(format!("{} 0, 11, 3", cmp));
            let br = match op {
                BinOp::Eq => "beq",
                BinOp::Ne => "bne",
                BinOp::Lt => "blt",
                BinOp::Le => "ble",
                BinOp::Gt => "bgt",
                BinOp::Ge => "bge",
                _ => "bne",
            };
            self.emit(format!("{} {}", br, t_lbl));
        }
        self.emit("li 3, 0".into());
        self.emit(format!("b {}", e_lbl));
        self.emit(format!("{}:", t_lbl));
        self.emit("li 3, 1".into());
        self.emit(format!("{}:", e_lbl));
    }

    fn neg(&mut self, ty: &Type) {
        if matches!(ty, Type::F32 | Type::F64) {
            self.emit("mtfprd 1, 3".into());
            self.emit("fneg 1, 1".into());
            self.emit("mffprd 3, 1".into());
        } else {
            self.emit("neg 3, 3".into());
        }
    }

    fn logical_not(&mut self) {
        let t_lbl = self.fresh("lnt");
        let e_lbl = self.fresh("lne");
        self.emit("cmpdi 0, 3, 0".into());
        self.emit(format!("beq {}", t_lbl));
        self.emit("li 3, 0".into());
        self.emit(format!("b {}", e_lbl));
        self.emit(format!("{}:", t_lbl));
        self.emit("li 3, 1".into());
        self.emit(format!("{}:", e_lbl));
    }

    fn bit_not(&mut self) {
        self.emit("nor 3, 3, 3".into());
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        self.emit("mr 11, 3".into());
        self.load_typed_at("11", 0, ty);
        self.emit("mr 12, 3".into());
        self.emit(format!("addi 3, 3, {}", if inc { 1 } else { -1 }));
        self.store_typed_at("11", 0, ty);
        if !pre {
            self.emit("mr 3, 12".into());
        }
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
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
            AssignOp::Set => return,
        };
        let is_fp = matches!(ty, Type::F32 | Type::F64);
        self.binop(bop, is_fp, ty);
    }

    fn copy_ind(&mut self, ty: &Type) {
        let sz = type_size(ty);
        let _ = type_align(ty);
        let mut off = 0usize;
        while off + 8 <= sz {
            self.emit(format!("ld 12, {}(11)", off));
            self.emit(format!("std 12, {}(3)", off));
            off += 8;
        }
        while off < sz {
            self.emit(format!("lbz 12, {}(11)", off));
            self.emit(format!("stb 12, {}(3)", off));
            off += 1;
        }
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let f_fp = matches!(from, Type::F32 | Type::F64);
        let t_fp = matches!(to, Type::F32 | Type::F64);
        match (f_fp, t_fp) {
            (false, true) => {
                self.emit("mtfprd 1, 3".into());
                if matches!(
                    from,
                    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Bool
                ) {
                    self.emit("fcfidu 1, 1".into());
                } else {
                    self.emit("fcfid 1, 1".into());
                }
                if matches!(to, Type::F32) {
                    self.emit("frsp 1, 1".into());
                }
                self.emit("mffprd 3, 1".into());
            }
            (true, false) => {
                self.emit("mtfprd 1, 3".into());
                if matches!(
                    to,
                    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::Bool
                ) {
                    self.emit("fctiduz 1, 1".into());
                } else {
                    self.emit("fctidz 1, 1".into());
                }
                self.emit("mffprd 3, 1".into());
            }
            (true, true) => {
                if matches!(to, Type::F32) {
                    self.emit("mtfprd 1, 3".into());
                    self.emit("frsp 1, 1".into());
                    self.emit("mffprd 3, 1".into());
                }
            }
            (false, false) => match to {
                Type::I8 => self.emit("extsb 3, 3".into()),
                Type::U8 => self.emit("andi. 3, 3, 255".into()),
                Type::I16 => self.emit("extsh 3, 3".into()),
                Type::U16 => self.emit("andi. 3, 3, 65535".into()),
                Type::I32 => self.emit("extsw 3, 3".into()),
                Type::Bool => {
                    let t_lbl = self.fresh("bt");
                    let e_lbl = self.fresh("be");
                    self.emit("cmpdi 0, 3, 0".into());
                    self.emit(format!("bne {}", t_lbl));
                    self.emit("li 3, 0".into());
                    self.emit(format!("b {}", e_lbl));
                    self.emit(format!("{}:", t_lbl));
                    self.emit("li 3, 1".into());
                    self.emit(format!("{}:", e_lbl));
                }
                _ => {}
            },
        }
    }

    fn bool_normalize(&mut self) {
        self.cast(&Type::I64, &Type::Bool);
    }

    fn f32_round(&mut self) {
        self.emit("mtfprd 1, 3".into());
        self.emit("frsp 1, 1".into());
        self.emit("mffprd 3, 1".into());
    }

    fn label(&mut self, l: &str) {
        self.emit(format!("{}:", l));
    }

    fn jmp(&mut self, l: &str) {
        self.emit(format!("b {}", l));
    }
    fn jmp_acc(&mut self) {
        self.emit("mtctr 3".into());
        self.emit("bctr".into());
    }

    fn jump_if_zero(&mut self, l: &str) {
        self.emit("cmpdi 0, 3, 0".into());
        self.emit(format!("beq {}", l));
    }

    fn jump_if_nonzero(&mut self, l: &str) {
        self.emit("cmpdi 0, 3, 0".into());
        self.emit(format!("bne {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, _varargs: bool, indirect: bool) -> usize {
        // Reserve 16-byte aligned ELFv2 parameter save area (minimum 96 bytes).
        let n = args.len();
        let bytes = (n.max(8) * 8 + 32).div_ceil(16) * 16;
        let _ = indirect;
        self.imm_to("12", -(bytes as i64));
        self.emit("stdux 1, 1, 12".into());
        bytes
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let mut gp = 0usize;
        let mut fp = 0usize;
        let n = args.len();
        for (i, a) in args.iter().enumerate() {
            let slot_off = (n - 1 - i) * 8;
            if matches!(a.ty, Type::F32 | Type::F64) && !a.mem && fp < 13 {
                self.emit(format!("lfd {}, {}(1)", 1 + fp, slot_off));
                fp += 1;
            } else if !a.mem && gp < 8 {
                self.emit(format!("ld {}, {}(1)", 3 + gp, slot_off));
                gp += 1;
            }
        }
        self.emit(format!("bl {}", name));
        self.emit("nop".into());
    }

    fn call_indirect(&mut self, args: &[Arg], varargs: bool) {
        let _ = varargs;
        self.emit("ld 12, 0(1)".into());
        self.emit("addi 1, 1, 8".into());
        let mut gp = 0usize;
        let mut fp = 0usize;
        let n = args.len();
        for (i, a) in args.iter().enumerate() {
            let slot_off = (n - 1 - i) * 8;
            if matches!(a.ty, Type::F32 | Type::F64) && !a.mem && fp < 13 {
                self.emit(format!("lfd {}, {}(1)", 1 + fp, slot_off));
                fp += 1;
            } else if !a.mem && gp < 8 {
                self.emit(format!("ld {}, {}(1)", 3 + gp, slot_off));
                gp += 1;
            }
        }
        self.emit("mtctr 12".into());
        self.emit("bctrl".into());
        self.emit("ld 2, 24(1)".into());
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        self.need_i128_helpers = true;
        self.emit("ld 10, 0(1)".into());
        self.emit("addi 1, 1, 8".into());
        if shift {
            self.emit("mr 5, 3".into());
            self.emit("ld 3, 0(10)".into());
            self.emit("ld 4, 8(10)".into());
        } else {
            self.emit("mr 9, 3".into());
            self.emit("ld 3, 0(10)".into());
            self.emit("ld 4, 8(10)".into());
            self.emit("ld 5, 0(9)".into());
            self.emit("ld 6, 8(9)".into());
        }
        self.emit(format!("bl {}", super::i128_helper_label(name)));
        self.emit("addi 1, 1, -16".into());
        self.emit("std 3, 0(1)".into());
        self.emit("std 4, 8(1)".into());
        self.emit("mr 3, 1".into());
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.need_i128_helpers = true;
        self.emit("mtfprd 1, 3".into());
        self.emit(format!(
            "bl {}",
            if signed {
                ".Lcrc_fixdfti"
            } else {
                ".Lcrc_fixunsdfti"
            }
        ));
        self.emit("addi 1, 1, -16".into());
        self.emit("std 3, 0(1)".into());
        self.emit("std 4, 8(1)".into());
        self.emit("mr 3, 1".into());
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.need_i128_helpers = true;
        self.emit("ld 4, 8(3)".into());
        self.emit("ld 3, 0(3)".into());
        self.emit(format!(
            "bl {}",
            if signed {
                ".Lcrc_floattidf"
            } else {
                ".Lcrc_floatuntidf"
            }
        ));
        self.emit("mffprd 3, 1".into());
    }

    fn after_call(&mut self, ret: &Type) {
        if matches!(ret, Type::I128 | Type::U128) {
            self.emit("addi 1, 1, -16".into());
            self.emit("std 3, 0(1)".into());
            self.emit("std 4, 8(1)".into());
            self.emit("mr 3, 1".into());
            return;
        }
        if matches!(ret, Type::F32 | Type::F64) {
            self.emit("mffprd 3, 1".into());
        }
    }

    fn ret(&mut self, ret: &Type) {
        if matches!(ret, Type::I128 | Type::U128) {
            self.emit("ld 4, 8(3)".into());
            self.emit("ld 3, 0(3)".into());
        } else if matches!(ret, Type::F32 | Type::F64) {
            self.emit("mtfprd 1, 3".into());
        }
        if !self.frameless {
            self.restore_callee_regs();
            self.emit("addi 1, 31, 16".into());
            self.emit("ld 0, 16(1)".into());
            self.emit("mtlr 0".into());
            self.emit("ld 31, -8(1)".into());
        }
        self.emit("blr".into());
    }

    fn finish(&mut self) {
        if !self.need_i128_helpers {
            return;
        }
        self.emit(".text".into());
        self.emit(".balign 4".into());
        for l in [
            // mul128: (r3:r4) * (r5:r6) -> (r3:r4)
            ".Lcrc_mul128:",
            "mulld 7, 3, 5",
            "mulhdu 8, 3, 5",
            "mulld 9, 3, 6",
            "mulld 10, 4, 5",
            "add 4, 8, 9",
            "add 4, 4, 10",
            "mr 3, 7",
            "blr",
            // ashl128: (r3:r4) << (r5 & 127) -> (r3:r4)
            ".Lcrc_ashl128:",
            "andi. 5, 5, 127",
            "beq 2f",
            "cmpdi 5, 64",
            "blt 1f",
            "addi 7, 5, -64",
            "sld 4, 3, 7",
            "li 3, 0",
            "blr",
            "1:",
            "subfic 7, 5, 64",
            "sld 8, 4, 5",
            "srd 9, 3, 7",
            "or 4, 8, 9",
            "sld 3, 3, 5",
            "2:",
            "blr",
            // lshr128: (r3:r4) >>u (r5 & 127) -> (r3:r4)
            ".Lcrc_lshr128:",
            "andi. 5, 5, 127",
            "beq 2f",
            "cmpdi 5, 64",
            "blt 1f",
            "addi 7, 5, -64",
            "srd 3, 4, 7",
            "li 4, 0",
            "blr",
            "1:",
            "subfic 7, 5, 64",
            "srd 8, 3, 5",
            "sld 9, 4, 7",
            "or 3, 8, 9",
            "srd 4, 4, 5",
            "2:",
            "blr",
            // ashr128: (r3:r4) >>s (r5 & 127) -> (r3:r4)
            ".Lcrc_ashr128:",
            "andi. 5, 5, 127",
            "beq 2f",
            "cmpdi 5, 64",
            "blt 1f",
            "addi 7, 5, -64",
            "srad 3, 4, 7",
            "sradi 4, 4, 63",
            "blr",
            "1:",
            "subfic 7, 5, 64",
            "srd 8, 3, 5",
            "sld 9, 4, 7",
            "or 3, 8, 9",
            "srad 4, 4, 5",
            "2:",
            "blr",
            // udivmod128: (r3:r4) / (r5:r6) -> q=(r3:r4), r=(r5:r6)
            ".Lcrc_udivmod128:",
            "mr 7, 3",
            "mr 8, 4",
            "li 3, 0",
            "li 4, 0",
            "li 9, 0",
            "li 10, 0",
            "li 0, 128",
            "mtctr 0",
            "1:",
            "srdi 11, 8, 63",
            "srdi 12, 7, 63",
            "sldi 8, 8, 1",
            "or 8, 8, 12",
            "sldi 7, 7, 1",
            "srdi 12, 9, 63",
            "sldi 10, 10, 1",
            "or 10, 10, 12",
            "sldi 9, 9, 1",
            "or 9, 9, 11",
            "srdi 11, 3, 63",
            "sldi 4, 4, 1",
            "or 4, 4, 11",
            "sldi 3, 3, 1",
            "cmpld 10, 6",
            "blt 2f",
            "bgt 3f",
            "cmpld 9, 5",
            "blt 2f",
            "3:",
            "subfc 9, 5, 9",
            "subfe 10, 6, 10",
            "ori 3, 3, 1",
            "2:",
            "bdnz 1b",
            "mr 5, 9",
            "mr 6, 10",
            "blr",
            ".Lcrc_udiv128:",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -32(1)",
            "bl .Lcrc_udivmod128",
            "addi 1, 1, 32",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
            ".Lcrc_umod128:",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -32(1)",
            "bl .Lcrc_udivmod128",
            "mr 3, 5",
            "mr 4, 6",
            "addi 1, 1, 32",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
            ".Lcrc_sdiv128:",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -48(1)",
            "xor 12, 4, 6",
            "std 12, 32(1)",
            "cmpdi 4, 0",
            "bge 1f",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "1:",
            "cmpdi 6, 0",
            "bge 2f",
            "subfic 5, 5, 0",
            "subfze 6, 6",
            "2:",
            "bl .Lcrc_udivmod128",
            "ld 12, 32(1)",
            "cmpdi 12, 0",
            "bge 3f",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "3:",
            "addi 1, 1, 48",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
            ".Lcrc_smod128:",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -48(1)",
            "std 4, 32(1)",
            "cmpdi 4, 0",
            "bge 1f",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "1:",
            "cmpdi 6, 0",
            "bge 2f",
            "subfic 5, 5, 0",
            "subfze 6, 6",
            "2:",
            "bl .Lcrc_udivmod128",
            "mr 3, 5",
            "mr 4, 6",
            "ld 12, 32(1)",
            "cmpdi 12, 0",
            "bge 3f",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "3:",
            "addi 1, 1, 48",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
            // u128/i128 -> double
            ".Lcrc_floatuntidf:",
            "mtfprd 1, 3",
            "fcfidu 1, 1",
            "cmpdi 4, 0",
            "beq 1f",
            "mtfprd 2, 4",
            "fcfidu 2, 2",
            "lis 12, 0x43f0",
            "sldi 12, 12, 32",
            "mtfprd 3, 12",
            "fmadd 1, 2, 3, 1",
            "1:",
            "blr",
            ".Lcrc_floattidf:",
            "cmpdi 4, 0",
            "bge .Lcrc_floatuntidf",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -32(1)",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "bl .Lcrc_floatuntidf",
            "fneg 1, 1",
            "addi 1, 1, 32",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
            // double -> u128/i128
            ".Lcrc_fixunsdfti:",
            "fctiduz 2, 1",
            "mffprd 3, 2",
            "li 4, 0",
            "lis 12, 0x43f0",
            "sldi 12, 12, 32",
            "mtfprd 2, 12",
            "fcmpu 0, 1, 2",
            "blt 1f",
            "fdiv 3, 1, 2",
            "fctiduz 4, 3",
            "mffprd 4, 4",
            "mtfprd 3, 4",
            "fcfidu 3, 3",
            "fmsub 3, 3, 2, 1",
            "fctiduz 3, 3",
            "mffprd 3, 3",
            "1:",
            "blr",
            ".Lcrc_fixdfti:",
            "mffprd 12, 1",
            "cmpdi 12, 0",
            "bge .Lcrc_fixunsdfti",
            "mflr 0",
            "std 0, 16(1)",
            "stdu 1, -32(1)",
            "fneg 1, 1",
            "bl .Lcrc_fixunsdfti",
            "subfic 3, 3, 0",
            "subfze 4, 4",
            "addi 1, 1, 32",
            "ld 0, 16(1)",
            "mtlr 0",
            "blr",
        ] {
            self.emit(l.into());
        }
    }
}
