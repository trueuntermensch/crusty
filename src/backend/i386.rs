// src/backend/i386.rs - 32-bit x86 (System V i386, cdecl) backend.
// Register map mirrors the ARM backend's virtual registers:
//   acc pair   eax:edx   (r0:r1)
//   second pair ecx:ebx  (r2:r3)
//   scratch    esi, edi  (r4, r5; saved in the prologue)
//   fp = ebp, sp = esp
// Locals live at [ebp-(slot+16)] (bias 16 covers the saved
// ebx/esi/edi at ebp-4..-12); incoming stack args at [ebp+8+off].
// Doubles move through x87 registers via memory temporaries; the
// x87 stack is empty between backend operations.

use super::{Arg, Backend};
use crate::ast::*;

pub struct I386 {
    asm: Vec<String>,
    ctr: usize,
    va_first_off: usize,
    pic: bool,
    no_frame: bool,
    frameless: bool,
}

fn width_of(ty: &Type) -> usize {
    match ty {
        Type::I64 | Type::U64 | Type::F64 | Type::F80 => 2,
        _ => 1,
    }
}

fn is_signed_int(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
    ) || matches!(ty, Type::BitInt(_, true))
}

fn storage_ty(bits: u16, signed: bool) -> Type {
    if bits <= 8 {
        if signed {
            Type::I8
        } else {
            Type::U8
        }
    } else if bits <= 16 {
        if signed {
            Type::I16
        } else {
            Type::U16
        }
    } else if bits <= 32 {
        if signed {
            Type::I32
        } else {
            Type::U32
        }
    } else if bits <= 64 {
        if signed {
            Type::I64
        } else {
            Type::U64
        }
    } else if signed {
        Type::I128
    } else {
        Type::U128
    }
}

/// Outgoing stack offsets for cdecl arguments (4 bytes per word).
fn plan(args: &[Arg]) -> (Vec<usize>, usize) {
    let mut offs = Vec::with_capacity(args.len());
    let mut off = 0usize;
    for a in args {
        offs.push(off);
        off += width_of(&a.ty) * 4;
    }
    (offs, off)
}

fn align16(x: usize) -> usize {
    (x + 15) & !15
}

impl I386 {
    pub fn new() -> I386 {
        Self::with_pic(false)
    }
    pub fn with_pic(pic: bool) -> I386 {
        I386 {
            asm: vec![".intel_syntax noprefix".to_string()],
            ctr: 0,
            va_first_off: 0,
            pic,
            no_frame: false,
            frameless: false,
        }
    }
    fn pic_got_load(&mut self, name: &str, dst: &str) {
        let lp = self.lbl();
        self.e(format!("call {}", lp));
        self.e(format!("{}:", lp));
        self.e("pop ebx");
        self.e(".att_syntax prefix");
        self.e(format!("addl $_GLOBAL_OFFSET_TABLE_+(. - {}), %ebx", lp));
        self.e(format!("movl {}@GOT(%ebx), %{}", name, dst));
        self.e(".intel_syntax noprefix");
    }

    fn emit_epilogue(&mut self) {
        self.e("lea esp, [ebp-12]");
        self.e("pop edi");
        self.e("pop esi");
        self.e("pop ebx");
        self.e("pop ebp");
    }

    fn e(&mut self, s: impl Into<String>) {
        self.asm.push(s.into());
    }

    fn lbl(&mut self) -> String {
        self.ctr += 1;
        format!(".Lx{}", self.ctr)
    }

    fn lea_local(&mut self, reg: &str, slot: usize) {
        self.e(format!("lea {}, [ebp-{}]", reg, slot + 16));
    }

    /// st(0) = double held in the acc pair.
    fn fld_acc(&mut self) {
        self.e("sub esp, 8");
        self.e("mov [esp], eax");
        self.e("mov [esp+4], edx");
        self.e("fld qword ptr [esp]");
        self.e("add esp, 8");
    }

    /// st(0) = double held in the second pair.
    fn fld_second(&mut self) {
        self.e("sub esp, 8");
        self.e("mov [esp], ecx");
        self.e("mov [esp+4], ebx");
        self.e("fld qword ptr [esp]");
        self.e("add esp, 8");
    }

    /// Store st(0) into the acc pair (pops it).
    fn fst_acc(&mut self) {
        self.e("sub esp, 8");
        self.e("fstp qword ptr [esp]");
        self.e("mov eax, [esp]");
        self.e("mov edx, [esp+4]");
        self.e("add esp, 8");
    }

    fn divmod_name(op: BinOp, ty: &Type) -> &'static str {
        let signed = is_signed_int(ty);
        match (op, signed) {
            (BinOp::Div, true) => ".Lcrc_sdivdi3",
            (BinOp::Div, false) => ".Lcrc_udivdi3",
            (BinOp::Mod, true) => ".Lcrc_smoddi3",
            _ => ".Lcrc_umoddi3",
        }
    }

    /// Sign-extend/shrink helper after a 32-bit fistp result in eax.
    fn widen32(&mut self, to: &Type) {
        if is_signed_int(to) {
            self.e("mov edx, eax");
            self.e("sar edx, 31");
        } else {
            self.e("mov edx, 0");
        }
    }

    fn setup_call(&mut self, args: &[Arg]) -> (usize, usize) {
        let (offs, total) = plan(args);
        let base = 8 * args.len();
        for i in 0..args.len() {
            let src = 8 * (args.len() - 1 - i);
            let dst = base + offs[i];
            if width_of(&args[i].ty) == 2 {
                self.e(format!("mov eax, [esp+{}]", src));
                self.e(format!("mov [esp+{}], eax", dst));
                self.e(format!("mov eax, [esp+{}]", src + 4));
                self.e(format!("mov [esp+{}], eax", dst + 4));
            } else {
                self.e(format!("mov eax, [esp+{}]", src));
                self.e(format!("mov [esp+{}], eax", dst));
            }
        }
        (base, total)
    }

    // Self-contained 64-bit division/modulo helpers (replace libgcc's
    // __divdi3/__udivdi3/__moddi3/__umoddi3 on i386).
    fn append_div_helpers(&mut self) {
        // Internal: eax:edx / esi:edi -> quotient eax:edx, remainder esi:edi;
        // clobbers ebx, ebp, ecx.
        self.e(".Lcrc_udivmod64:");
        self.e("xor ebx, ebx");
        self.e("xor ebp, ebp");
        self.e("mov ecx, 64");
        self.e(".Lcrc_udiv64_loop:");
        self.e("add eax, eax");
        self.e("adc edx, edx");
        self.e("jb .Lcrc_udiv64_top1");
        self.e("add ebx, ebx");
        self.e("adc ebp, ebp");
        self.e("jb .Lcrc_udiv64_sub0");
        self.e("cmp ebp, edi");
        self.e("jb .Lcrc_udiv64_nosub0");
        self.e("ja .Lcrc_udiv64_sub0");
        self.e("cmp ebx, esi");
        self.e("jb .Lcrc_udiv64_nosub0");
        self.e(".Lcrc_udiv64_sub0:");
        self.e("sub ebx, esi");
        self.e("sbb ebp, edi");
        self.e("or eax, 1");
        self.e(".Lcrc_udiv64_nosub0:");
        self.e("dec ecx");
        self.e("jne .Lcrc_udiv64_loop");
        self.e("jmp .Lcrc_udiv64_done");
        self.e(".Lcrc_udiv64_top1:");
        self.e("add ebx, ebx");
        self.e("adc ebp, ebp");
        self.e("jb .Lcrc_udiv64_sub1_or");
        self.e("or ebx, 1");
        self.e("cmp ebp, edi");
        self.e("jb .Lcrc_udiv64_nosub1");
        self.e("ja .Lcrc_udiv64_sub1");
        self.e("cmp ebx, esi");
        self.e("jb .Lcrc_udiv64_nosub1");
        self.e("jmp .Lcrc_udiv64_sub1");
        self.e(".Lcrc_udiv64_sub1_or:");
        self.e("or ebx, 1");
        self.e(".Lcrc_udiv64_sub1:");
        self.e("sub ebx, esi");
        self.e("sbb ebp, edi");
        self.e("or eax, 1");
        self.e(".Lcrc_udiv64_nosub1:");
        self.e("dec ecx");
        self.e("jne .Lcrc_udiv64_loop");
        self.e(".Lcrc_udiv64_done:");
        self.e("mov esi, ebx");
        self.e("mov edi, ebp");
        self.e("ret");

        self.e(".Lcrc_udivdi3:");
        self.e("push ebx");
        self.e("push esi");
        self.e("push edi");
        self.e("push ebp");
        self.e("mov eax, [esp+20]");
        self.e("mov edx, [esp+24]");
        self.e("mov esi, [esp+28]");
        self.e("mov edi, [esp+32]");
        self.e("call .Lcrc_udivmod64");
        self.e("pop ebp");
        self.e("pop edi");
        self.e("pop esi");
        self.e("pop ebx");
        self.e("ret");

        self.e(".Lcrc_umoddi3:");
        self.e("push ebx");
        self.e("push esi");
        self.e("push edi");
        self.e("push ebp");
        self.e("mov eax, [esp+20]");
        self.e("mov edx, [esp+24]");
        self.e("mov esi, [esp+28]");
        self.e("mov edi, [esp+32]");
        self.e("call .Lcrc_udivmod64");
        self.e("mov eax, esi");
        self.e("mov edx, edi");
        self.e("pop ebp");
        self.e("pop edi");
        self.e("pop esi");
        self.e("pop ebx");
        self.e("ret");

        for (name, is_mod) in [(".Lcrc_sdivdi3", false), (".Lcrc_smoddi3", true)] {
            let qpos = format!("{}_qpos", name);
            let bpos = format!("{}_bpos", name);
            let apos = format!("{}_apos", name);
            self.e(format!("{}:", name));
            self.e("push ebx");
            self.e("push esi");
            self.e("push edi");
            self.e("push ebp");
            self.e("sub esp, 4");
            self.e("mov eax, [esp+24]");
            self.e("mov edx, [esp+28]");
            self.e("mov esi, [esp+32]");
            self.e("mov edi, [esp+36]");
            self.e("mov ecx, edx");
            self.e("shr ecx, 31");
            self.e("mov ebx, edi");
            self.e("shr ebx, 31");
            self.e("shl ebx, 1");
            self.e("or ecx, ebx");
            self.e("mov [esp], ecx");
            self.e("test edx, edx");
            self.e(format!("jns {}", apos));
            self.e("not eax");
            self.e("not edx");
            self.e("add eax, 1");
            self.e("adc edx, 0");
            self.e(format!("{}:", apos));
            self.e("test edi, edi");
            self.e(format!("jns {}", bpos));
            self.e("not esi");
            self.e("not edi");
            self.e("add esi, 1");
            self.e("adc edi, 0");
            self.e(format!("{}:", bpos));
            self.e("call .Lcrc_udivmod64");
            if is_mod {
                self.e("mov eax, esi");
                self.e("mov edx, edi");
                self.e("mov ecx, [esp]");
                self.e("test ecx, 1");
                self.e(format!("je {}", qpos));
                self.e("not eax");
                self.e("not edx");
                self.e("add eax, 1");
                self.e("adc edx, 0");
                self.e(format!("{}:", qpos));
            } else {
                self.e("mov ecx, [esp]");
                self.e("mov ebx, ecx");
                self.e("shr ebx, 1");
                self.e("xor ecx, ebx");
                self.e("test ecx, 1");
                self.e(format!("je {}", qpos));
                self.e("not eax");
                self.e("not edx");
                self.e("add eax, 1");
                self.e("adc edx, 0");
                self.e(format!("{}:", qpos));
            }
            self.e("add esp, 4");
            self.e("pop ebp");
            self.e("pop edi");
            self.e("pop esi");
            self.e("pop ebx");
            self.e("ret");
        }
    }
}

impl Default for I386 {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for I386 {
    fn emit(&mut self, s: String) {
        self.asm.push(s);
    }
    fn asm(&self) -> &Vec<String> {
        &self.asm
    }
    fn slot(&self) -> usize {
        8
    }
    fn frame_align(&self) -> usize {
        16
    }
    fn ptr_directive(&self) -> &'static str {
        ".long"
    }
    fn ptr_align(&self) -> usize {
        4
    }
    fn asm_canonical_reg(&self, r: &str) -> String {
        let s = r.trim().trim_start_matches('%').to_ascii_lowercase();
        match s.as_str() {
            "al" | "ah" | "ax" => "eax".into(),
            "bl" | "bh" | "bx" => "ebx".into(),
            "cl" | "ch" | "cx" => "ecx".into(),
            "dl" | "dh" | "dx" => "edx".into(),
            "si" | "sil" => "esi".into(),
            "di" | "dil" => "edi".into(),
            _ => s,
        }
    }
    fn asm_gp_name(&self, root: &str, ty_size: usize, modc: Option<char>) -> String {
        let default_bits = match ty_size {
            1 => 8u8,
            2 => 16,
            4 => 32,
            _ => 64,
        };
        let canon = self.asm_canonical_reg(root);
        let bits = match modc {
            Some('b') => 8,
            Some('w') => 16,
            _ => default_bits.min(32),
        };
        let (r32, r16, r8lo, r8hi) = match canon.as_str() {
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
            match bits {
                8 => r8lo,
                16 => r16,
                _ => r32,
            }
        };
        format!("%{}", nm)
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("(%{})", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        format!("${}", v)
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("mov eax, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "eax" {
            None
        } else {
            Some(format!("mov {}, eax", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("movups xmm0, [eax]".into());
    }
    fn finish(&mut self) {
        self.append_div_helpers();
    }

    fn nregs(&self) -> usize {
        1
    }
    fn set_nregs(&mut self, _n: usize) {}
    fn reg_load(&mut self, _i: usize) {
        self.e("mov eax, edi");
        self.e("cdq");
    }
    fn reg_store(&mut self, _i: usize) {
        self.e("mov edi, eax");
    }
    fn reg_add_const(&mut self, _i: usize, delta: i64) {
        if delta != 0 {
            self.e(format!("add edi, {}", delta as i32));
        }
    }
    fn set_no_frame(&mut self, on: bool) {
        self.no_frame = on;
    }
    fn supports_tail_call(&self) -> bool {
        true
    }
    fn tail_call(&mut self, name: &str) {
        if !self.frameless {
            self.emit_epilogue();
        }
        self.e(format!("jmp {}", name));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        if !is_static {
            self.e(format!(".globl {}", name));
        }
        self.e(format!(".type {}, @function", name));
        self.e(format!("{}:", name));
        self.frameless = self.no_frame && frame == 0;
        if self.frameless {
            return;
        }
        self.e("push ebp");
        self.e("mov ebp, esp");
        self.e("push ebx");
        self.e("push esi");
        self.e("push edi");
        self.e("and esp, -16");
        self.e(format!("sub esp, {}", frame + 16));
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let (offs, total) = plan(&params.iter().map(|(_, a)| a.clone()).collect::<Vec<_>>());
        self.va_first_off = total;
        for (i, (slot, arg)) in params.iter().enumerate() {
            let soff = offs[i];
            if width_of(&arg.ty) == 2 {
                self.e(format!("mov edx, [ebp+{}]", 8 + soff + 4));
                self.e(format!("mov eax, [ebp+{}]", 8 + soff));
            } else {
                self.e(format!("mov eax, [ebp+{}]", 8 + soff));
                if is_signed_ty(&arg.ty) {
                    self.e("mov edx, eax");
                    self.e("sar edx, 31");
                } else {
                    self.e("mov edx, 0");
                }
            }
            self.lea_local("esi", *slot);
            self.e("mov [esi], eax");
            self.e("mov [esi+4], edx");
        }
    }

    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, _area: usize) {
        self.e("mov ecx, eax");
        self.e(format!("lea eax, [ebp+{}]", 8 + self.va_first_off));
        self.e("mov [ecx], eax");
        self.e("mov eax, ecx");
    }

    fn va_copy_state(&mut self, _state: usize) {
        // acc = dst va_list address, ecx = src va_list value.
        self.e("mov [eax], ecx");
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::X86, ty);
        let step = ((sz + 3) & !3).max(4);
        self.e("mov ecx, [eax]");
        self.e(format!("lea edx, [ecx+{}]", step));
        self.e("mov [eax], edx");
        self.e("mov eax, ecx");
        if width_of(ty) == 2 {
            self.e("mov edx, [eax+4]");
            self.e("mov eax, [eax]");
        } else {
            self.load_ind(ty);
        }
    }

    fn imm(&mut self, v: i64) {
        self.e(format!("mov eax, {}", v as u32));
        self.e(format!("mov edx, {}", (v >> 32) as u32));
    }
    fn imm_bits(&mut self, v: u64) {
        self.e(format!("mov eax, {}", v as u32));
        self.e(format!("mov edx, {}", (v >> 32) as u32));
    }

    fn str_addr(&mut self, label: &str) {
        if self.pic {
            let lp = self.lbl();
            self.e(format!("call {}", lp));
            self.e(format!("{}:", lp));
            self.e("pop eax");
            self.e(".att_syntax prefix");
            self.e(format!("addl $_GLOBAL_OFFSET_TABLE_+(. - {}), %eax", lp));
            self.e(format!("leal {}@GOTOFF(%eax), %eax", label));
            self.e(".intel_syntax noprefix");
        } else {
            self.e(format!("mov eax, OFFSET FLAT:{}", label));
        }
        self.e("mov edx, 0");
    }
    fn local_addr(&mut self, slot: usize) {
        self.lea_local("eax", slot);
        self.e("mov edx, 0");
    }
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        self.lea_local("eax", slot);
        if n > 1 {
            self.e(format!("and eax, {}", -(n as i64)));
        }
        self.e("mov edx, 0");
    }
    fn global_addr(&mut self, name: &str) {
        if self.pic {
            self.pic_got_load(name, "eax");
        } else {
            self.e(format!("mov eax, OFFSET FLAT:{}", name));
        }
        self.e("mov edx, 0");
    }
    fn func_addr(&mut self, name: &str) {
        self.global_addr(name);
    }
    fn local_load(&mut self, slot: usize) {
        self.lea_local("eax", slot);
        self.e("mov edx, [eax+4]");
        self.e("mov eax, [eax]");
    }
    fn local_store(&mut self, slot: usize) {
        self.lea_local("esi", slot);
        self.e("mov [esi], eax");
        self.e("mov [esi+4], edx");
    }
    fn global_load(&mut self, name: &str) {
        if self.pic {
            self.pic_got_load(name, "eax");
        } else {
            self.e(format!("mov eax, OFFSET FLAT:{}", name));
        }
        self.e("mov edx, [eax+4]");
        self.e("mov eax, [eax]");
    }
    fn global_store(&mut self, name: &str) {
        if self.pic {
            self.pic_got_load(name, "esi");
        } else {
            self.e(format!("mov esi, OFFSET FLAT:{}", name));
        }
        self.e("mov [esi], eax");
        self.e("mov [esi+4], edx");
    }

    fn add_const(&mut self, off: usize) {
        if off != 0 {
            self.e(format!("add eax, {}", off));
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        if scale == 0 {
            self.e("mov eax, ecx");
        } else if scale == 1 {
            self.e("add eax, ecx");
        } else if scale.is_power_of_two() {
            self.e(format!("shl eax, {}", scale.trailing_zeros()));
            self.e("add eax, ecx");
        } else {
            self.e(format!("imul eax, {}", scale));
            self.e("add eax, ecx");
        }
        self.e("mov edx, 0");
    }

    fn load_ind(&mut self, ty: &Type) {
        match ty {
            Type::BitInt(bits, signed) => {
                let st = storage_ty(*bits, *signed);
                self.load_ind(&st);
            }
            Type::Atomic(inner) => {
                let inner = (**inner).clone();
                self.load_ind(&inner);
            }
            Type::I8 => {
                self.e("movsx eax, byte ptr [eax]");
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U8 | Type::Bool => {
                self.e("movzx eax, byte ptr [eax]");
                self.e("mov edx, 0");
            }
            Type::I16 => {
                self.e("movsx eax, word ptr [eax]");
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U16 => {
                self.e("movzx eax, word ptr [eax]");
                self.e("mov edx, 0");
            }
            Type::I32 => {
                self.e("mov eax, [eax]");
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U32 | Type::F32 | Type::Ptr(_) => {
                self.e("mov eax, [eax]");
                self.e("mov edx, 0");
            }
            _ => {
                self.e("mov edx, [eax+4]");
                self.e("mov eax, [eax]");
            }
        }
    }

    fn store_ind(&mut self, ty: &Type) {
        match ty {
            Type::BitInt(bits, signed) => {
                let st = storage_ty(*bits, *signed);
                self.store_ind(&st);
                return;
            }
            Type::Atomic(inner) => {
                let inner = (**inner).clone();
                self.store_ind(&inner);
                return;
            }
            _ => {}
        }
        self.e("mov esi, eax");
        match ty {
            Type::I8 | Type::U8 | Type::Bool => self.e("mov byte ptr [esi], cl"),
            Type::I16 | Type::U16 => self.e("mov word ptr [esi], cx"),
            Type::I32 | Type::U32 | Type::F32 | Type::Ptr(_) => self.e("mov [esi], ecx"),
            _ => {
                self.e("mov [esi], ecx");
                self.e("mov [esi+4], ebx");
            }
        }
        self.e("mov eax, esi");
    }

    fn copy_ind(&mut self, ty: &Type) {
        self.e("push edi");
        self.e("mov esi, eax");
        self.e("mov edi, ecx");
        let size = type_size_for(crate::backend::Target::X86, ty);
        let mut off = 0usize;
        while off + 4 <= size {
            self.e(format!("mov eax, [edi+{}]", off));
            self.e(format!("mov [esi+{}], eax", off));
            off += 4;
        }
        if size - off >= 2 {
            self.e(format!("mov ax, [edi+{}]", off));
            self.e(format!("mov [esi+{}], ax", off));
            off += 2;
        }
        if off < size {
            self.e(format!("mov al, [edi+{}]", off));
            self.e(format!("mov [esi+{}], al", off));
        }
        self.e("mov eax, esi");
        self.e("mov edx, 0");
        self.e("pop edi");
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.e("xchg eax, ecx");
        self.e("xchg edx, ebx");
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }

    fn push(&mut self) {
        self.e("sub esp, 8");
        self.e("mov [esp], eax");
        self.e("mov [esp+4], edx");
    }
    fn pop_second(&mut self) {
        self.e("mov ecx, [esp]");
        self.e("mov ebx, [esp+4]");
        self.e("add esp, 8");
    }
    fn drop_slots(&mut self, n: usize) {
        if n > 0 {
            self.e(format!("add esp, {}", 8 * n));
        }
    }
    fn peek(&mut self) {
        self.e("mov eax, [esp]");
        self.e("mov edx, [esp+4]");
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.fld_second();
            self.fld_acc();
            // st0 = right, st1 = left
            match op {
                BinOp::Add => self.e("faddp st(1), st(0)"),
                BinOp::Sub => self.e("fsubp st(1), st(0)"),
                BinOp::Mul => self.e("fmulp st(1), st(0)"),
                BinOp::Div => self.e("fdivp st(1), st(0)"),
                _ => panic!("unsupported double binop"),
            }
            self.fst_acc();
            return;
        }
        // left = ecx:ebx, right = eax:edx
        match op {
            BinOp::Add => {
                self.e("add ecx, eax");
                self.e("adc ebx, edx");
                self.e("mov eax, ecx");
                self.e("mov edx, ebx");
            }
            BinOp::Sub => {
                self.e("sub ecx, eax");
                self.e("sbb ebx, edx");
                self.e("mov eax, ecx");
                self.e("mov edx, ebx");
            }
            BinOp::BitAnd => {
                self.e("and ecx, eax");
                self.e("and ebx, edx");
                self.e("mov eax, ecx");
                self.e("mov edx, ebx");
            }
            BinOp::BitOr => {
                self.e("or ecx, eax");
                self.e("or ebx, edx");
                self.e("mov eax, ecx");
                self.e("mov edx, ebx");
            }
            BinOp::BitXor => {
                self.e("xor ecx, eax");
                self.e("xor ebx, edx");
                self.e("mov eax, ecx");
                self.e("mov edx, ebx");
            }
            BinOp::Mul => {
                self.e("push edi");
                self.e("mov esi, eax");
                self.e("mov edi, edx");
                self.e("mov eax, ecx");
                self.e("mul esi");
                self.e("imul esi, ebx");
                self.e("imul edi, ecx");
                self.e("add edx, esi");
                self.e("add edx, edi");
                self.e("pop edi");
            }
            BinOp::Div | BinOp::Mod => {
                let name = Self::divmod_name(op, ty);
                self.e("push edi");
                self.e("push edx");
                self.e("push eax");
                self.e("push ebx");
                self.e("push ecx");
                self.e(format!("call {}", name));
                self.e("add esp, 16");
                self.e("pop edi");
            }
            BinOp::Shl => {
                let norm = self.lbl();
                let zero = self.lbl();
                let done = self.lbl();
                self.e("cmp eax, 32");
                self.e(format!("jb {}", norm));
                self.e("cmp eax, 64");
                self.e(format!("jae {}", zero));
                self.e("sub eax, 32");
                self.e("mov edx, ecx");
                self.e("mov ecx, eax");
                self.e("shl edx, cl");
                self.e("mov eax, 0");
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", zero));
                self.e("mov eax, 0");
                self.e("mov edx, 0");
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", norm));
                self.e("mov esi, ecx");
                self.e("mov ecx, eax");
                self.e("shld ebx, esi, cl");
                self.e("shl esi, cl");
                self.e("mov eax, esi");
                self.e("mov edx, ebx");
                self.e(format!("{}:", done));
            }
            BinOp::Shr => {
                let signed = is_signed_int(ty);
                let norm = self.lbl();
                let big = self.lbl();
                let done = self.lbl();
                self.e("cmp eax, 32");
                self.e(format!("jb {}", norm));
                self.e("cmp eax, 64");
                self.e(format!("jae {}", big));
                self.e("sub eax, 32");
                self.e("mov ecx, eax");
                if signed {
                    self.e("sar edx, cl");
                    self.e("mov eax, edx");
                    self.e("sar edx, 31");
                } else {
                    self.e("shr edx, cl");
                    self.e("mov eax, edx");
                    self.e("mov edx, 0");
                }
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", big));
                if signed {
                    self.e("mov eax, edx");
                    self.e("sar eax, 31");
                    self.e("mov edx, eax");
                } else {
                    self.e("mov eax, 0");
                    self.e("mov edx, 0");
                }
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", norm));
                self.e("mov esi, ecx");
                self.e("mov ecx, eax");
                self.e("shrd esi, ebx, cl");
                if signed {
                    self.e("sar ebx, cl");
                } else {
                    self.e("shr ebx, cl");
                }
                self.e("mov eax, esi");
                self.e("mov edx, ebx");
                self.e(format!("{}:", done));
            }
            _ => panic!("unsupported binop"),
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.fld_acc();
            self.fld_second();
            // st0 = left, st1 = right
            self.e("fsub st(1)");
            self.e("ftst");
            self.e("fnstsw ax");
            self.e("sahf");
            self.e("fstp st(0)");
            self.e("fstp st(0)");
            let cc = match op {
                BinOp::Eq => "sete",
                BinOp::Ne => "setne",
                BinOp::Lt => "setb",
                BinOp::Le => "setbe",
                BinOp::Gt => "seta",
                BinOp::Ge => "setae",
                _ => panic!("unsupported compare"),
            };
            self.e("mov eax, 0");
            self.e(format!("{} al", cc));
            self.e("mov edx, 0");
            return;
        }
        // left = ecx:ebx, right = eax:edx
        match op {
            BinOp::Eq => {
                let lf = self.lbl();
                let ld = self.lbl();
                self.e("cmp ebx, edx");
                self.e(format!("jne {}", lf));
                self.e("cmp ecx, eax");
                self.e(format!("jne {}", lf));
                self.e("mov eax, 1");
                self.e(format!("jmp {}", ld));
                self.e(format!("{}:", lf));
                self.e("mov eax, 0");
                self.e(format!("{}:", ld));
                self.e("mov edx, 0");
            }
            BinOp::Ne => {
                let lt = self.lbl();
                let ld = self.lbl();
                self.e("cmp ebx, edx");
                self.e(format!("jne {}", lt));
                self.e("cmp ecx, eax");
                self.e(format!("jne {}", lt));
                self.e("mov eax, 0");
                self.e(format!("jmp {}", ld));
                self.e(format!("{}:", lt));
                self.e("mov eax, 1");
                self.e(format!("{}:", ld));
                self.e("mov edx, 0");
            }
            BinOp::Lt | BinOp::Gt | BinOp::Ge | BinOp::Le => {
                let signed = is_signed_int(ty);
                let (a_hi, a_lo, b_hi, b_lo, cc) = match (op, signed) {
                    (BinOp::Lt, true) => ("ebx", "ecx", "edx", "eax", "setl"),
                    (BinOp::Lt, false) => ("ebx", "ecx", "edx", "eax", "setb"),
                    (BinOp::Gt, true) => ("edx", "eax", "ebx", "ecx", "setl"),
                    (BinOp::Gt, false) => ("edx", "eax", "ebx", "ecx", "setb"),
                    (BinOp::Ge, true) => ("ebx", "ecx", "edx", "eax", "setge"),
                    (BinOp::Ge, false) => ("ebx", "ecx", "edx", "eax", "setae"),
                    (BinOp::Le, true) => ("edx", "eax", "ebx", "ecx", "setge"),
                    _ => ("edx", "eax", "ebx", "ecx", "setae"),
                };
                let lhi = self.lbl();
                let ld = self.lbl();
                self.e(format!("cmp {}, {}", a_hi, b_hi));
                self.e(format!("jne {}", lhi));
                self.e(format!("cmp {}, {}", a_lo, b_lo));
                self.e("mov eax, 0");
                self.e(format!("{} al", cc));
                self.e(format!("jmp {}", ld));
                self.e(format!("{}:", lhi));
                self.e(format!("cmp {}, {}", a_hi, b_hi));
                self.e("mov eax, 0");
                self.e(format!("{} al", cc));
                self.e(format!("{}:", ld));
                self.e("mov edx, 0");
            }
            _ => panic!("unsupported compare"),
        }
    }

    fn neg(&mut self, ty: &Type) {
        match ty {
            Type::F64 => {
                self.e("sub esp, 8");
                self.e("mov [esp], eax");
                self.e("mov [esp+4], edx");
                self.e("fld qword ptr [esp]");
                self.e("fchs");
                self.e("fstp qword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, [esp+4]");
                self.e("add esp, 8");
            }
            Type::F32 => {
                self.e("sub esp, 8");
                self.e("mov [esp], eax");
                self.e("fld dword ptr [esp]");
                self.e("fchs");
                self.e("fstp dword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, 0");
                self.e("add esp, 8");
            }
            _ => {
                self.e("neg eax");
                self.e("not edx");
                self.e("sbb edx, -1");
            }
        }
    }

    fn logical_not(&mut self) {
        self.e("mov ecx, eax");
        self.e("or ecx, edx");
        self.e("test ecx, ecx");
        self.e("mov eax, 0");
        self.e("sete al");
        self.e("mov edx, 0");
    }

    fn bit_not(&mut self) {
        self.e("not eax");
        self.e("not edx");
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        self.e("mov esi, eax");
        match ty {
            Type::F64 => {
                self.e("sub esp, 8");
                self.e("fld qword ptr [esi]");
                self.e("fstp qword ptr [esp]");
                self.e("fld qword ptr [esp]");
                self.e("fld1");
                self.e(if inc {
                    "faddp st(1), st(0)"
                } else {
                    "fsubp st(1), st(0)"
                });
                self.e("fstp qword ptr [esi]");
                if pre {
                    self.e("mov eax, [esi]");
                    self.e("mov edx, [esi+4]");
                } else {
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                }
                self.e("add esp, 8");
            }
            Type::F32 => {
                self.e("sub esp, 8");
                self.e("fld dword ptr [esi]");
                self.e("fstp dword ptr [esp]");
                self.e("fld dword ptr [esp]");
                self.e("fld1");
                self.e(if inc {
                    "faddp st(1), st(0)"
                } else {
                    "fsubp st(1), st(0)"
                });
                self.e("fstp dword ptr [esi]");
                if pre {
                    self.e("mov eax, [esi]");
                } else {
                    self.e("mov eax, [esp]");
                }
                self.e("mov edx, 0");
                self.e("add esp, 8");
            }
            _ => {
                let step = pointed_size_for(crate::backend::Target::X86, ty);
                self.e("mov eax, [esi]");
                self.e("mov edx, [esi+4]");
                self.e("mov ecx, eax");
                self.e("mov ebx, edx");
                if inc {
                    self.e(format!("add eax, {}", step));
                    self.e("adc edx, 0");
                } else {
                    self.e(format!("sub eax, {}", step));
                    self.e("sbb edx, 0");
                }
                self.e("mov [esi], eax");
                self.e("mov [esi+4], edx");
                if !pre {
                    self.e("mov eax, ecx");
                    self.e("mov edx, ebx");
                }
            }
        }
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        if matches!(op, AssignOp::Set) {
            self.store_ind(ty);
            self.e("mov eax, ecx");
            self.e("mov edx, ebx");
            return;
        }
        // eax = addr, ecx:ebx = value; addr saved in edi
        self.e("push edi");
        self.e("mov edi, eax");
        match ty {
            Type::F64 => {
                self.e("fld qword ptr [edi]");
                self.e("sub esp, 8");
                self.e("mov [esp], ecx");
                self.e("mov [esp+4], ebx");
                self.e("fld qword ptr [esp]");
                self.e("add esp, 8");
                self.e(match op {
                    AssignOp::Add => "faddp st(1), st(0)",
                    AssignOp::Sub => "fsubp st(1), st(0)",
                    AssignOp::Mul => "fmulp st(1), st(0)",
                    AssignOp::Div => "fdivp st(1), st(0)",
                    _ => panic!("unsupported double assign-op"),
                });
                self.e("fstp qword ptr [edi]");
                self.e("mov eax, [edi]");
                self.e("mov edx, [edi+4]");
                self.e("pop edi");
                return;
            }
            Type::F32 => {
                self.e("fld dword ptr [edi]");
                self.e("sub esp, 8");
                self.e("mov [esp], ecx");
                self.e("fld dword ptr [esp]");
                self.e("add esp, 8");
                self.e(match op {
                    AssignOp::Add => "faddp st(1), st(0)",
                    AssignOp::Sub => "fsubp st(1), st(0)",
                    AssignOp::Mul => "fmulp st(1), st(0)",
                    AssignOp::Div => "fdivp st(1), st(0)",
                    _ => panic!("unsupported double assign-op"),
                });
                self.e("fstp dword ptr [edi]");
                self.e("mov eax, [edi]");
                self.e("mov edx, 0");
                self.e("pop edi");
                return;
            }
            _ => {}
        }
        // old value in eax:edx
        self.e("mov eax, [edi]");
        self.e("mov edx, [edi+4]");
        match op {
            AssignOp::Add => {
                self.e("add eax, ecx");
                self.e("adc edx, ebx");
            }
            AssignOp::Sub => {
                self.e("sub eax, ecx");
                self.e("sbb edx, ebx");
            }
            AssignOp::BitAnd => {
                self.e("and eax, ecx");
                self.e("and edx, ebx");
            }
            AssignOp::BitOr => {
                self.e("or eax, ecx");
                self.e("or edx, ebx");
            }
            AssignOp::BitXor => {
                self.e("xor eax, ecx");
                self.e("xor edx, ebx");
            }
            AssignOp::Mul => {
                self.e("mov esi, eax");
                self.e("mov eax, ecx");
                self.e("mul esi");
                self.e("imul esi, ebx");
                self.e("add edx, esi");
                self.e("mov esi, [edi+4]");
                self.e("imul esi, ecx");
                self.e("add edx, esi");
            }
            AssignOp::Div | AssignOp::Mod => {
                let name = Self::divmod_name(
                    match op {
                        AssignOp::Div => BinOp::Div,
                        _ => BinOp::Mod,
                    },
                    ty,
                );
                self.e("push ebx");
                self.e("push ecx");
                self.e("push edx");
                self.e("push eax");
                self.e(format!("call {}", name));
                self.e("add esp, 16");
            }
            AssignOp::Shl => {
                let norm = self.lbl();
                let zero = self.lbl();
                let done = self.lbl();
                self.e("cmp ecx, 32");
                self.e(format!("jb {}", norm));
                self.e("cmp ecx, 64");
                self.e(format!("jae {}", zero));
                self.e("sub ecx, 32");
                self.e("mov edx, eax");
                self.e("shl edx, cl");
                self.e("mov eax, 0");
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", zero));
                self.e("mov eax, 0");
                self.e("mov edx, 0");
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", norm));
                self.e("mov esi, eax");
                self.e("shld edx, esi, cl");
                self.e("shl esi, cl");
                self.e("mov eax, esi");
                self.e(format!("{}:", done));
            }
            AssignOp::Shr => {
                let signed = is_signed_int(ty);
                let norm = self.lbl();
                let big = self.lbl();
                let done = self.lbl();
                self.e("cmp ecx, 32");
                self.e(format!("jb {}", norm));
                self.e("cmp ecx, 64");
                self.e(format!("jae {}", big));
                self.e("sub ecx, 32");
                if signed {
                    self.e("sar edx, cl");
                    self.e("mov eax, edx");
                    self.e("sar edx, 31");
                } else {
                    self.e("shr edx, cl");
                    self.e("mov eax, edx");
                    self.e("mov edx, 0");
                }
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", big));
                if signed {
                    self.e("mov eax, edx");
                    self.e("sar eax, 31");
                    self.e("mov edx, eax");
                } else {
                    self.e("mov eax, 0");
                    self.e("mov edx, 0");
                }
                self.e(format!("jmp {}", done));
                self.e(format!("{}:", norm));
                self.e("mov esi, eax");
                self.e("shrd esi, edx, cl");
                if signed {
                    self.e("sar edx, cl");
                } else {
                    self.e("shr edx, cl");
                }
                self.e("mov eax, esi");
                self.e(format!("{}:", done));
            }
            _ => panic!("unsupported assign-op"),
        }
        self.e("mov [edi], eax");
        self.e("mov [edi+4], edx");
        self.e("pop edi");
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        if matches!(from, Type::F64) {
            if matches!(to, Type::F64) {
                return;
            }
            self.e("sub esp, 8");
            self.e("mov [esp], eax");
            self.e("mov [esp+4], edx");
            self.e("fld qword ptr [esp]");
            match to {
                Type::I64 | Type::U64 => {
                    self.e("fistp qword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                }
                Type::F32 => {
                    self.e("fstp dword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, 0");
                }
                _ => {
                    self.e("fistp dword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.widen32(to);
                }
            }
            self.e("add esp, 8");
            return;
        }
        if matches!(from, Type::F32) {
            if matches!(to, Type::F32) {
                return;
            }
            self.e("sub esp, 8");
            self.e("mov [esp], eax");
            if matches!(to, Type::F64) {
                self.e("fld dword ptr [esp]");
                self.e("fstp qword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, [esp+4]");
            } else if matches!(to, Type::I64 | Type::U64) {
                self.e("fld dword ptr [esp]");
                self.e("fistp qword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, [esp+4]");
            } else {
                self.e("fld dword ptr [esp]");
                self.e("fistp dword ptr [esp]");
                self.e("mov eax, [esp]");
                self.widen32(to);
            }
            self.e("add esp, 8");
            return;
        }
        if matches!(to, Type::F64) {
            match from {
                Type::I64 => {
                    self.e("sub esp, 8");
                    self.e("mov [esp], eax");
                    self.e("mov [esp+4], edx");
                    self.e("fild qword ptr [esp]");
                    self.e("fstp qword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                    self.e("add esp, 8");
                }
                Type::U64 => {
                    let done = self.lbl();
                    self.e("sub esp, 16");
                    self.e("mov [esp], eax");
                    self.e("mov [esp+4], edx");
                    self.e("fild qword ptr [esp]");
                    self.e("test edx, edx");
                    self.e(format!("jns {}", done));
                    self.e("mov dword ptr [esp+8], 0");
                    // 2^64 as double: hi word 0x43F00000
                    self.e("mov dword ptr [esp+12], 1137180672");
                    self.e("fld qword ptr [esp+8]");
                    self.e("faddp st(1), st(0)");
                    self.e(format!("{}:", done));
                    self.e("fstp qword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                    self.e("add esp, 16");
                }
                Type::U32 => {
                    let done = self.lbl();
                    self.e("sub esp, 16");
                    self.e("mov [esp], eax");
                    self.e("fild dword ptr [esp]");
                    self.e("test eax, eax");
                    self.e(format!("jns {}", done));
                    self.e("mov dword ptr [esp+8], 0");
                    // 2^32 as double: hi word 0x41F00000
                    self.e("mov dword ptr [esp+12], 1107296256");
                    self.e("fld qword ptr [esp+8]");
                    self.e("faddp st(1), st(0)");
                    self.e(format!("{}:", done));
                    self.e("fstp qword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                    self.e("add esp, 16");
                }
                _ => {
                    self.e("sub esp, 8");
                    self.e("mov [esp], eax");
                    self.e("fild dword ptr [esp]");
                    self.e("fstp qword ptr [esp]");
                    self.e("mov eax, [esp]");
                    self.e("mov edx, [esp+4]");
                    self.e("add esp, 8");
                }
            }
            return;
        }
        if matches!(to, Type::F32) && !matches!(from, Type::Complex(_)) {
            self.cast(from, &Type::F64);
            self.f32_round();
            return;
        }
        // int -> int
        match to {
            Type::I8 => {
                self.e("movsx eax, al");
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U8 | Type::Bool => {
                self.e("movzx eax, al");
                self.e("mov edx, 0");
            }
            Type::I16 => {
                self.e("movsx eax, ax");
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U16 => {
                self.e("movzx eax, ax");
                self.e("mov edx, 0");
            }
            Type::I32 => {
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
            Type::U32 | Type::Ptr(_) => {
                self.e("mov edx, 0");
            }
            _ => {}
        }
    }

    fn label(&mut self, l: &str) {
        self.e(format!("{}:", l));
    }
    fn jmp(&mut self, l: &str) {
        self.e(format!("jmp {}", l));
    }
    fn jmp_acc(&mut self) {
        self.e("jmp eax");
    }
    fn jump_if_zero(&mut self, l: &str) {
        self.e("mov ecx, eax");
        self.e("or ecx, edx");
        self.e("test ecx, ecx");
        self.e(format!("je {}", l));
    }
    fn jump_if_nonzero(&mut self, l: &str) {
        self.e("mov ecx, eax");
        self.e("or ecx, edx");
        self.e("test ecx, ecx");
        self.e(format!("jne {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, _varargs: bool, _indirect: bool) -> usize {
        let (_offs, total) = plan(args);
        let r = align16(total);
        if r > 0 {
            self.e(format!("sub esp, {}", r));
        }
        r
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let (base, total) = self.setup_call(args);
        if base > 0 {
            self.e(format!("add esp, {}", base));
        }
        self.e(format!("call {}", name));
        let r = align16(total);
        if r > 0 {
            self.e(format!("add esp, {}", r));
        }
    }

    fn call_indirect(&mut self, args: &[Arg], _varargs: bool) {
        let (base, total) = self.setup_call(args);
        let r = align16(total);
        if base > 0 {
            self.e(format!("add esp, {}", base));
        }
        self.e(format!("mov eax, [esp+{}]", r));
        self.e("call eax");
        self.e(format!("add esp, {}", r + 8));
    }

    fn after_call(&mut self, ret: &Type) {
        match ret {
            Type::Struct { .. } => {}
            Type::Complex(el) => match el.as_ref() {
                Type::F64 => {
                    self.e("sub esp, 16");
                    self.e("fstp qword ptr [esp]");
                    self.e("fstp qword ptr [esp+8]");
                    self.e("mov eax, esp");
                    self.e("mov edx, 0");
                }
                Type::F32 => {
                    self.e("sub esp, 8");
                    self.e("fstp dword ptr [esp]");
                    self.e("fstp dword ptr [esp+4]");
                    self.e("mov eax, esp");
                    self.e("mov edx, 0");
                }
                Type::F80 => {
                    // Double approximation in 12-byte long double slots on i386.
                    self.e("sub esp, 24");
                    self.e("fstp qword ptr [esp]");
                    self.e("fstp qword ptr [esp+12]");
                    self.e("mov eax, esp");
                    self.e("mov edx, 0");
                }
                _ => panic!("complex return of this element type is not supported"),
            },
            Type::F64 => {
                self.e("sub esp, 8");
                self.e("fstp qword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, [esp+4]");
                self.e("add esp, 8");
            }
            Type::F32 => {
                self.e("sub esp, 8");
                self.e("fstp dword ptr [esp]");
                self.e("mov eax, [esp]");
                self.e("mov edx, 0");
                self.e("add esp, 8");
            }
            Type::F80 => {}
            Type::Decimal128 => panic!("_Decimal128 return not supported on i386 yet"),
            Type::Decimal32 | Type::Decimal64 => {}
            Type::I64 | Type::U64 => {}
            Type::Ptr(_) | Type::U32 | Type::U16 | Type::U8 | Type::Bool => {
                self.e("mov edx, 0");
            }
            Type::I128 | Type::U128 => panic!("128-bit return not supported on i386 yet"),
            _ => {
                self.e("mov edx, eax");
                self.e("sar edx, 31");
            }
        }
    }

    fn ret(&mut self, ret: &Type) {
        match ret {
            Type::Struct { .. } => {
                let lanes = type_size_for(crate::backend::Target::X86, ret).div_ceil(8);
                self.e("mov ecx, eax");
                for k in (0..lanes).rev() {
                    self.e(format!("mov eax, [ecx+{}]", 8 * k));
                    self.e(format!("mov edx, [ecx+{}]", 8 * k + 4));
                }
            }
            Type::I128 | Type::U128 => panic!("128-bit return not supported on i386 yet"),
            Type::Decimal128 => panic!("_Decimal128 return not supported on i386 yet"),
            Type::Decimal32 | Type::Decimal64 => {}
            Type::Complex(el) => match el.as_ref() {
                Type::F64 => {
                    self.e("fld qword ptr [eax+8]");
                    self.e("fld qword ptr [eax]");
                }
                Type::F32 => {
                    self.e("fld dword ptr [eax+4]");
                    self.e("fld dword ptr [eax]");
                }
                Type::F80 => {
                    self.e("fld qword ptr [eax+12]");
                    self.e("fld qword ptr [eax]");
                }
                _ => panic!("complex return of this element type is not supported"),
            },
            Type::F64 => {
                self.e("sub esp, 8");
                self.e("mov [esp], eax");
                self.e("mov [esp+4], edx");
                self.e("fld qword ptr [esp]");
                self.e("add esp, 8");
            }
            Type::F32 => {
                self.e("sub esp, 8");
                self.e("mov [esp], eax");
                self.e("fld dword ptr [esp]");
                self.e("add esp, 8");
            }
            _ => {}
        }
        if !self.frameless {
            self.emit_epilogue();
        }
        self.e("ret");
    }

    fn tls_addr(&mut self, name: &str) {
        self.e("mov eax, gs:0");
        self.e(format!("lea eax, [eax+{}@ntpoff]", name));
        self.e("mov edx, 0");
    }

    fn atomic_load(&mut self, ty: &Type) {
        self.load_ind(ty);
    }

    fn atomic_store(&mut self, ty: &Type) {
        let sz = type_size_for(crate::backend::Target::X86, ty);
        match sz {
            1 => self.e("xchg byte ptr [eax], cl"),
            2 => self.e("xchg word ptr [eax], cx"),
            4 => self.e("xchg dword ptr [eax], ecx"),
            _ => panic!("atomic store of {}-byte type is not supported on i386", sz),
        }
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let sz = type_size_for(crate::backend::Target::X86, ty);
        let signed = is_signed_int(ty);
        match sz {
            1 => {
                self.e("xchg byte ptr [eax], cl");
                self.e(if signed {
                    "movsx eax, cl"
                } else {
                    "movzx eax, cl"
                });
            }
            2 => {
                self.e("xchg word ptr [eax], cx");
                self.e(if signed {
                    "movsx eax, cx"
                } else {
                    "movzx eax, cx"
                });
            }
            4 => {
                self.e("xchg dword ptr [eax], ecx");
                self.e("mov eax, ecx");
            }
            _ => panic!(
                "atomic exchange of {}-byte type is not supported on i386",
                sz
            ),
        }
        self.e(if signed { "cdq" } else { "xor edx, edx" });
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let sz = type_size_for(crate::backend::Target::X86, ty);
        let signed = is_signed_int(ty);
        let (ptr_kw, reg_r, reg_c) = match sz {
            1 => ("byte ptr", "al", "cl"),
            2 => ("word ptr", "ax", "cx"),
            4 => ("dword ptr", "eax", "ecx"),
            _ => panic!(
                "atomic fetch-op of {}-byte type is not supported on i386",
                sz
            ),
        };
        if matches!(op, BinOp::Add | BinOp::Sub) {
            if op == BinOp::Sub {
                self.e(format!("neg {}", reg_c));
            }
            self.e(format!("lock xadd {} [eax], {}", ptr_kw, reg_c));
            match sz {
                1 => self.e(if signed {
                    "movsx eax, cl"
                } else {
                    "movzx eax, cl"
                }),
                2 => self.e(if signed {
                    "movsx eax, cx"
                } else {
                    "movzx eax, cx"
                }),
                _ => self.e("mov eax, ecx"),
            }
            self.e(if signed { "cdq" } else { "xor edx, edx" });
            return;
        }
        let op_mn = match op {
            BinOp::BitAnd => "and",
            BinOp::BitOr => "or",
            BinOp::BitXor => "xor",
            _ => panic!("atomic fetch-op {:?} is not supported on i386", op),
        };
        let lp = self.lbl();
        self.e("push edi");
        self.e("mov esi, eax");
        self.e("mov edi, ecx");
        self.e(format!("mov {}, {} [esi]", reg_r, ptr_kw));
        self.e(format!("{}:", lp));
        self.e("mov ecx, eax");
        self.e(format!("{} ecx, edi", op_mn));
        self.e(format!("lock cmpxchg {} [esi], {}", ptr_kw, reg_c));
        self.e(format!("jne {}", lp));
        match sz {
            1 => self.e(if signed {
                "movsx eax, al"
            } else {
                "movzx eax, al"
            }),
            2 => self.e(if signed {
                "movsx eax, ax"
            } else {
                "movzx eax, ax"
            }),
            _ => {}
        }
        self.e(if signed { "cdq" } else { "xor edx, edx" });
        self.e("pop edi");
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let sz = type_size_for(crate::backend::Target::X86, ty);
        let (ptr_kw, reg_r, reg_c) = match sz {
            1 => ("byte ptr", "al", "cl"),
            2 => ("word ptr", "ax", "cx"),
            4 => ("dword ptr", "eax", "ecx"),
            _ => panic!(
                "atomic compare-exchange of {}-byte type is not supported on i386",
                sz
            ),
        };
        let fail = self.lbl();
        let done = self.lbl();
        self.e("push edi");
        self.e("mov esi, eax");
        self.e("mov edi, [esp+4]");
        self.e(format!("mov {}, {} [edi]", reg_r, ptr_kw));
        self.e(format!("lock cmpxchg {} [esi], {}", ptr_kw, reg_c));
        self.e(format!("jne {}", fail));
        self.e("mov eax, 1");
        self.e(format!("jmp {}", done));
        self.e(format!("{}:", fail));
        self.e(format!("mov {} [edi], {}", ptr_kw, reg_r));
        self.e("xor eax, eax");
        self.e(format!("{}:", done));
        self.e("xor edx, edx");
        self.e("pop edi");
    }

    fn alloca(&mut self) {
        self.e("add eax, 15");
        self.e("and eax, -16");
        self.e("sub esp, eax");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn stack_restore(&mut self) {
        self.e("mov esp, eax");
    }

    fn bool_normalize(&mut self) {
        self.e("mov ecx, eax");
        self.e("or ecx, edx");
        self.e("test ecx, ecx");
        self.e("mov eax, 0");
        self.e("setne al");
        self.e("mov edx, 0");
    }

    fn f32_round(&mut self) {
        self.e("sub esp, 8");
        self.e("mov [esp], eax");
        self.e("mov [esp+4], edx");
        self.e("fld qword ptr [esp]");
        self.e("fstp dword ptr [esp]");
        self.e("mov eax, [esp]");
        self.e("mov edx, 0");
        self.e("add esp, 8");
    }

    // ---- x87 long double (80-bit) ----
    fn f80_supported(&self) -> bool {
        true
    }
    fn f80_copy_to_temp(&mut self) {
        self.e("sub esp, 16");
        self.e("mov ecx, [eax]");
        self.e("mov [esp], ecx");
        self.e("mov ecx, [eax+4]");
        self.e("mov [esp+4], ecx");
        self.e("mov ecx, [eax+8]");
        self.e("mov [esp+8], ecx");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_binop(&mut self, op: BinOp) {
        self.e("mov eax, [esp]");
        self.e("fld tbyte ptr [eax]");
        self.e("mov eax, [esp+24]");
        self.e("fld tbyte ptr [eax]");
        let ins = match op {
            BinOp::Add => "faddp st(1), st",
            BinOp::Sub => "fsubp st(1), st",
            BinOp::Mul => "fmulp st(1), st",
            BinOp::Div => "fdivp st(1), st",
            _ => "faddp st(1), st",
        };
        self.e(ins);
        self.e("add esp, 48");
        self.e("sub esp, 16");
        self.e("fstp tbyte ptr [esp]");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_cmp(&mut self, op: BinOp) {
        self.e("mov eax, [esp+24]");
        self.e("fld tbyte ptr [eax]");
        self.e("mov eax, [esp]");
        self.e("fld tbyte ptr [eax]");
        self.e("fucomip st, st(1)");
        self.e("fstp st(0)");
        match op {
            BinOp::Lt => self.e("seta al"),
            BinOp::Le => self.e("setae al"),
            BinOp::Gt => self.e("setb al"),
            BinOp::Ge => self.e("setbe al"),
            BinOp::Eq => {
                self.e("sete al");
                self.e("setnp cl");
                self.e("and al, cl");
            }
            BinOp::Ne => {
                self.e("setne al");
                self.e("setp cl");
                self.e("or al, cl");
            }
            _ => self.e("setne al"),
        }
        self.e("movzx eax, al");
        self.e("xor edx, edx");
        self.e("add esp, 48");
    }
    fn f80_neg(&mut self) {
        self.e("fld tbyte ptr [eax]");
        self.e("fchs");
        self.e("fstp tbyte ptr [eax]");
    }
    fn f80_inc(&mut self, inc: bool) {
        self.e("fld tbyte ptr [eax]");
        self.e("fld1");
        if !inc {
            self.e("fchs");
        }
        self.e("faddp st(1), st");
        self.e("fstp tbyte ptr [eax]");
    }
    fn f80_from_int(&mut self) {
        self.e("sub esp, 16");
        self.e("mov [esp], eax");
        self.e("mov [esp+4], edx");
        self.e("fild qword ptr [esp]");
        self.e("fstp tbyte ptr [esp]");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_from_double(&mut self) {
        self.e("sub esp, 16");
        self.e("mov [esp], eax");
        self.e("mov [esp+4], edx");
        self.e("fld qword ptr [esp]");
        self.e("fstp tbyte ptr [esp]");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_to_int(&mut self, _signed: bool) {
        self.e("fld tbyte ptr [eax]");
        self.e("sub esp, 8");
        self.e("fisttp qword ptr [esp]");
        self.e("mov eax, [esp]");
        self.e("mov edx, [esp+4]");
        self.e("add esp, 24");
    }
    fn f80_to_double(&mut self) {
        self.e("fld tbyte ptr [eax]");
        self.e("sub esp, 8");
        self.e("fstp qword ptr [esp]");
        self.e("mov eax, [esp]");
        self.e("mov edx, [esp+4]");
        self.e("add esp, 24");
    }
    fn f80_store_ind(&mut self) {
        self.e("mov ecx, [esp]");
        self.e("fld tbyte ptr [ecx]");
        self.e("fstp tbyte ptr [eax]");
        self.e("add esp, 8");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_arg_push(&mut self) {
        self.e("mov ecx, [eax]");
        self.e("mov edx, [eax+4]");
        self.e("mov esi, [eax+8]");
        self.e("add esp, 16");
        self.e("push esi");
        self.e("push edx");
        self.e("push ecx");
    }
    fn f80_return(&mut self) {
        self.e("fld tbyte ptr [eax]");
        self.e("add esp, 16");
    }
    fn f80_after_call(&mut self) {
        self.e("sub esp, 16");
        self.e("fstp tbyte ptr [esp]");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
    fn f80_store_below(&mut self) {
        self.e("mov eax, [esp+16]");
        self.e("fld tbyte ptr [esp]");
        self.e("fstp tbyte ptr [eax]");
        self.e("mov ecx, [esp]");
        self.e("mov edx, [esp+4]");
        self.e("mov esi, [esp+8]");
        self.e("add esp, 8");
        self.e("mov [esp], ecx");
        self.e("mov [esp+4], edx");
        self.e("mov [esp+8], esi");
        self.e("mov eax, esp");
        self.e("mov edx, 0");
    }
}
