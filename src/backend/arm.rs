// src/backend/arm.rs - ARM32 (ARMv7-A, EABI hard-float) backend
//
// Value model: every scalar is a 64-bit value in the register pair r0:r1
// (low word in r0). The second operand of a binary operation is the pair
// r2:r3. Doubles use the same pair representation; VFP is used for
// arithmetic and for named double arguments.
use super::{Arg, Backend};
use crate::ast::*;

#[derive(Clone, Copy)]
enum Loc {
    Core(usize),
    Vfp(usize),
    Stack(usize),
}

struct Plan {
    loc: Vec<Loc>,
    width: Vec<usize>,
    stack_bytes: usize,
}

fn width_of(ty: &Type) -> usize {
    match ty {
        Type::I64 | Type::U64 | Type::F64 | Type::F80 => 2,
        _ => 1,
    }
}

fn align8(v: usize) -> usize {
    (v + 7) & !7
}

// AAPCS32 argument layout. `varargs` selects the base standard for
// floating-point arguments (passed in core register pairs).
fn plan(args: &[Arg], varargs: bool) -> Plan {
    let n = args.len();
    let mut p = Plan { loc: vec![Loc::Stack(0); n], width: vec![1; n], stack_bytes: 0 };
    let (mut core, mut vfp, mut st) = (0usize, 0usize, 0usize);
    for i in 0..n {
        let w = width_of(&args[i].ty);
        p.width[i] = w;
        if args[i].mem {
            st = align8(st);
            p.loc[i] = Loc::Stack(st);
            st += 8;
            continue;
        }
        if matches!(args[i].ty, Type::F64 | Type::F80) && !varargs {
            if vfp < 8 {
                p.loc[i] = Loc::Vfp(vfp);
                vfp += 1;
            } else {
                st = align8(st);
                p.loc[i] = Loc::Stack(st);
                st += 8;
            }
            continue;
        }
        if w == 2 {
            if core % 2 == 1 {
                core += 1;
            }
            if core + 2 <= 4 {
                p.loc[i] = Loc::Core(core);
                core += 2;
            } else {
                st = align8(st);
                p.loc[i] = Loc::Stack(st);
                st += 8;
            }
        } else if core < 4 {
            p.loc[i] = Loc::Core(core);
            core += 1;
        } else {
            p.loc[i] = Loc::Stack(st);
            st += 4;
        }
    }
    p.stack_bytes = st;
    p
}

fn reserved(p: &Plan) -> usize {
    align8(p.stack_bytes)
}

pub struct Arm {
    pub asm: Vec<String>,
    nlabel: usize,
}

impl Arm {
    pub fn new() -> Self {
        Arm {
            asm: vec![
                ".arch armv7-a".into(),
                ".fpu vfpv3-d16".into(),
                ".syntax unified".into(),
            ],
            nlabel: 0,
        }
    }
    fn e(&mut self, s: impl Into<String>) {
        self.asm.push(s.into());
    }
    fn lbl(&mut self) -> String {
        self.nlabel += 1;
        format!(".Lcrc{}", self.nlabel)
    }

    fn load_imm64(&mut self, v: u64) {
        let lo = v & 0xffff;
        let lo2 = (v >> 16) & 0xffff;
        let hi = (v >> 32) & 0xffff;
        let hi2 = (v >> 48) & 0xffff;
        self.e(format!("movw r0, #{}", lo));
        if lo2 != 0 {
            self.e(format!("movt r0, #{}", lo2));
        }
        if hi == 0 && hi2 == 0 {
            self.e("mov r1, #0");
        } else if hi == 0xffff && hi2 == 0xffff {
            self.e("asr r1, r0, #31");
        } else {
            self.e(format!("movw r1, #{}", hi));
            if hi2 != 0 {
                self.e(format!("movt r1, #{}", hi2));
            }
        }
    }

    fn addr_sym(&mut self, reg: &str, sym: &str) {
        self.e(format!("movw {}, #:lower16:{}", reg, sym));
        self.e(format!("movt {}, #:upper16:{}", reg, sym));
    }

    fn sub_imm(&mut self, dst: &str, base: &str, off: usize) {
        if off == 0 {
            self.e(format!("mov {}, {}", dst, base));
        } else if off <= 4095 {
            self.e(format!("sub {}, {}, #{}", dst, base, off));
        } else {
            self.e(format!("movw r9, #{}", off & 0xffff));
            self.e(format!("movt r9, #{}", (off >> 16) & 0xffff));
            self.e(format!("sub {}, {}, r9", dst, base));
        }
    }

    fn sub_sp(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if bytes <= 4095 {
            self.e(format!("sub sp, sp, #{}", bytes));
        } else {
            self.e(format!("movw r9, #{}", bytes & 0xffff));
            self.e(format!("movt r9, #{}", (bytes >> 16) & 0xffff));
            self.e("sub sp, sp, r9");
        }
    }

    fn add_sp(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if bytes <= 4095 {
            self.e(format!("add sp, sp, #{}", bytes));
        } else {
            self.e(format!("movw r9, #{}", bytes & 0xffff));
            self.e(format!("movt r9, #{}", (bytes >> 16) & 0xffff));
            self.e("add sp, sp, r9");
        }
    }

    fn branch(&mut self, cond: &str, l: &str) {
        if cond.is_empty() {
            self.e(format!("b {}", l));
        } else {
            self.e(format!("b{} {}", cond, l));
        }
    }

    // left = r2:r3, count = r0; result = r0:r1
    fn emit_shl(&mut self) {
        let big = self.lbl();
        let done = self.lbl();
        self.e("and r0, r0, #63");
        self.e("cmp r0, #32");
        self.branch("hs", &big);
        self.e("rsb r12, r0, #32");
        self.e("mov r4, r2, lsl r0");
        self.e("mov r5, r3, lsl r0");
        self.e("orr r5, r5, r2, lsr r12");
        self.branch("", &done);
        self.e(format!("{}:", big));
        self.e("sub r0, r0, #32");
        self.e("mov r4, #0");
        self.e("mov r5, r3, lsl r0");
        self.e(format!("{}:", done));
        self.e("mov r0, r4");
        self.e("mov r1, r5");
    }

    // left = r2:r3, count = r0; result = r0:r1
    fn emit_shr(&mut self, signed: bool) {
        let big = self.lbl();
        let done = self.lbl();
        self.e("and r0, r0, #63");
        self.e("cmp r0, #32");
        self.branch("hs", &big);
        self.e("rsb r12, r0, #32");
        self.e("mov r4, r2, lsr r0");
        self.e("orr r4, r4, r3, lsl r12");
        self.e(format!(
            "mov r5, r3, {} r0",
            if signed { "asr" } else { "lsr" }
        ));
        self.branch("", &done);
        self.e(format!("{}:", big));
        self.e("sub r0, r0, #32");
        self.e(format!(
            "mov r4, r3, {} r0",
            if signed { "asr" } else { "lsr" }
        ));
        if signed {
            self.e("mov r5, r3, asr #31");
        } else {
            self.e("mov r5, #0");
        }
        self.e(format!("{}:", done));
        self.e("mov r0, r4");
        self.e("mov r1, r5");
    }

    fn emit_divmod(&mut self, signed: bool, modulo: bool) {
        // dividend = left r2:r3, divisor = right r0:r1
        self.e("mov r4, r0");
        self.e("mov r5, r1");
        self.e("mov r0, r2");
        self.e("mov r1, r3");
        self.e("mov r2, r4");
        self.e("mov r3, r5");
        self.e(format!(
            "bl {}",
            if signed { ".Lcrc_sdivmod64" } else { ".Lcrc_udivmod64" }
        ));
        if modulo {
            self.e("mov r0, r2");
            self.e("mov r1, r3");
        }
    }

    fn setup_call(&mut self, args: &[Arg], varargs: bool) -> (usize, usize) {
        let p = plan(args, varargs);
        let n = args.len();
        let base = 8 * n;
        // Stack arguments first; r0/r1 are scratch here.
        for i in 0..n {
            let src = 8 * (n - 1 - i);
            if let Loc::Stack(off) = p.loc[i] {
                if p.width[i] == 2 {
                    self.e(format!("ldrd r0, r1, [sp, #{}]", src));
                    self.e(format!("strd r0, r1, [sp, #{}]", base + off));
                } else {
                    self.e(format!("ldr r0, [sp, #{}]", src));
                    self.e(format!("str r0, [sp, #{}]", base + off));
                }
            }
        }
        // Register arguments in reverse so that loads cannot clobber
        // arguments that have not been loaded yet.
        for i in (0..n).rev() {
            let src = 8 * (n - 1 - i);
            match p.loc[i] {
                Loc::Vfp(k) => self.e(format!("vldr d{}, [sp, #{}]", k, src)),
                Loc::Core(k) => {
                    if p.width[i] == 2 {
                        self.e(format!("ldrd r{}, r{}, [sp, #{}]", k, k + 1, src));
                    } else {
                        self.e(format!("ldr r{}, [sp, #{}]", k, src));
                    }
                }
                Loc::Stack(_) => {}
            }
        }
        (base, reserved(&p))
    }

    fn append_div_helpers(&mut self) {
        // dividend r0:r1, divisor r2:r3 -> quotient r0:r1, remainder r2:r3
        self.e(".Lcrc_udivmod64:");
        self.e("push {r4, r5, r6, r7, r8, r9, lr}");
        self.e("mov r4, #0");
        self.e("mov r5, #0");
        self.e("mov r6, #0");
        self.e("mov r7, #0");
        self.e("mov r8, #64");
        self.e(".Lcrc_udiv_loop:");
        // quotient <<= 1
        self.e("lsls r4, r4, #1");
        self.e("adcs r5, r5, r5");
        // remainder = remainder << 1 | MSB(dividend)
        self.e("mov r9, r1, lsr #31");
        self.e("lsls r6, r6, #1");
        self.e("adc r7, r7, r7");
        self.e("orr r6, r6, r9");
        // dividend <<= 1
        self.e("lsls r0, r0, #1");
        self.e("adc r1, r1, r1");
        // if remainder >= divisor: remainder -= divisor, quotient |= 1
        self.e("subs r12, r6, r2");
        self.e("sbcs r12, r7, r3");
        self.e("bcc .Lcrc_udiv_skip");
        self.e("subs r6, r6, r2");
        self.e("sbcs r7, r7, r3");
        self.e("orr r4, r4, #1");
        self.e(".Lcrc_udiv_skip:");
        self.e("subs r8, r8, #1");
        self.e("bne .Lcrc_udiv_loop");
        self.e("mov r0, r4");
        self.e("mov r1, r5");
        self.e("mov r2, r6");
        self.e("mov r3, r7");
        self.e("pop {r4, r5, r6, r7, r8, r9, lr}");
        self.e("bx lr");

        self.e(".Lcrc_sdivmod64:");
        self.e("push {r4, r5, r6, lr}");
        self.e("eor r4, r1, r3");
        self.e("mov r5, r1");
        let a = ".Lcrc_sdiv_a";
        let b = ".Lcrc_sdiv_b";
        let c = ".Lcrc_sdiv_c";
        let d = ".Lcrc_sdiv_d";
        self.e("cmp r1, #0");
        self.e(format!("bpl {}", a));
        self.e("rsbs r0, r0, #0");
        self.e("rsc r1, r1, #0");
        self.e(format!("{}:", a));
        self.e("cmp r3, #0");
        self.e(format!("bpl {}", b));
        self.e("rsbs r2, r2, #0");
        self.e("rsc r3, r3, #0");
        self.e(format!("{}:", b));
        self.e("bl .Lcrc_udivmod64");
        self.e("cmp r4, #0");
        self.e(format!("bpl {}", c));
        self.e("rsbs r0, r0, #0");
        self.e("rsc r1, r1, #0");
        self.e(format!("{}:", c));
        self.e("cmp r5, #0");
        self.e(format!("bpl {}", d));
        self.e("rsbs r2, r2, #0");
        self.e("rsc r3, r3, #0");
        self.e(format!("{}:", d));
        self.e("pop {r4, r5, r6, lr}");
        self.e("bx lr");
    }
}

impl Backend for Arm {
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

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        if !is_static { self.e(format!(".globl {}", name)); }
        self.e(format!(".type {}, %function", name));
        self.e(format!("{}:", name));
        // Align the frame pointer to 16 bytes (AAPCS only guarantees 8):
        // r12 holds the entry sp, sp is aligned down, then a 48-byte saved
        // block is pushed/stored (pad, entry sp at [r11,#12], caller fp at
        // [r11,#16], r4-r9, lr at [r11,#44]) so r11 (mov below) is
        // 16-aligned. The saved entry sp is the base of incoming stack
        // arguments (params()) and is restored into sp in ret().
        self.e("mov r12, sp");
        self.e("bic sp, sp, #15");
        self.e("push {r4, r5, r6, r7, r8, r9, lr}");
        self.e("str r11, [sp, #-4]!");
        self.e("str r12, [sp, #-4]!");
        self.e("sub sp, sp, #12");
        self.e("mov r11, sp");
        self.sub_sp(frame);
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], varargs: bool) {
        let p = plan(params.iter().map(|(_, a)| a.clone()).collect::<Vec<_>>().as_slice(), varargs);
        // Reverse order: the widening of 32-bit parameters uses r0/r1 as
        // scratch, and an earlier parameter may still live there.
        for i in (0..params.len()).rev() {
            let (slot, arg) = &params[i];
            let ty = &arg.ty;
            let off = *slot;
            match p.loc[i] {
                Loc::Vfp(k) => {
                    self.sub_imm("r12", "r11", off);
                    self.e(format!("vstr d{}, [r12]", k));
                }
                Loc::Core(k) => {
                    if p.width[i] == 2 {
                        self.sub_imm("r12", "r11", off);
                        self.e(format!("strd r{}, r{}, [r12]", k, k + 1));
                    } else {
                        // Widen via r8:r9; r0-r3 may still hold parameters
                        // that have not been stored yet.
                        self.e(format!("mov r8, r{}", k));
                        if is_signed_ty(ty) {
                            self.e("asr r9, r8, #31");
                        } else {
                            self.e("mov r9, #0");
                        }
                        self.sub_imm("r12", "r11", off);
                        self.e("strd r8, r9, [r12]");
                    }
                }
                Loc::Stack(soff) => {
                    // Incoming stack args are based at the saved entry sp,
                    // which bic on entry may have shifted by up to 8 bytes.
                    self.e("ldr r12, [r11, #12]");
                    let src = soff;
                    if p.width[i] == 2 {
                        self.e(format!("ldrd r8, r9, [r12, #{}]", src));
                    } else {
                        self.e(format!("ldr r8, [r12, #{}]", src));
                        if is_signed_ty(ty) {
                            self.e("asr r9, r8, #31");
                        } else {
                            self.e("mov r9, #0");
                        }
                    }
                    self.sub_imm("r12", "r11", off);
                    self.e("strd r8, r9, [r12]");
                }
            }
        }
    }

    fn imm(&mut self, v: i64) {
        self.load_imm64(v as u64);
    }
    fn imm_bits(&mut self, v: u64) {
        self.load_imm64(v);
    }

    fn str_addr(&mut self, label: &str) {
        self.addr_sym("r0", label);
    }
    fn local_addr(&mut self, slot: usize) {
        self.sub_imm("r0", "r11", slot);
    }
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        self.local_addr(slot);
        if n > 1 {
            self.e(format!("bic r0, r0, #{}", n - 1));
        }
    }
    fn global_addr(&mut self, name: &str) {
        self.addr_sym("r0", name);
    }
    fn local_load(&mut self, slot: usize) {
        self.sub_imm("r12", "r11", slot);
        self.e("ldrd r0, r1, [r12]");
    }
    fn local_store(&mut self, slot: usize) {
        self.sub_imm("r12", "r11", slot);
        self.e("strd r0, r1, [r12]");
    }
    fn global_load(&mut self, name: &str) {
        self.addr_sym("r12", name);
        self.e("ldrd r0, r1, [r12]");
    }
    fn global_store(&mut self, name: &str) {
        self.addr_sym("r12", name);
        self.e("strd r0, r1, [r12]");
    }

    fn add_const(&mut self, off: usize) {
        if off == 0 {
            return;
        }
        if off <= 4095 {
            self.e(format!("add r0, r0, #{}", off));
        } else {
            self.e(format!("movw r12, #{}", off & 0xffff));
            self.e(format!("movt r12, #{}", (off >> 16) & 0xffff));
            self.e("add r0, r0, r12");
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        if scale == 0 {
            self.e("mov r0, r2");
        } else if scale == 1 {
            self.e("add r0, r2, r0");
        } else if scale.is_power_of_two() {
            let sh = scale.trailing_zeros();
            self.e(format!("add r0, r2, r0, lsl #{}", sh));
        } else {
            self.e(format!("movw r12, #{}", scale & 0xffff));
            if scale >> 16 != 0 {
                self.e(format!("movt r12, #{}", (scale >> 16) & 0xffff));
            }
            self.e("mla r0, r0, r12, r2");
        }
        self.e("mov r1, r3");
    }

    fn load_ind(&mut self, ty: &Type) {
        match ty {
            Type::I8 => {
                self.e("ldrsb r0, [r0]");
                self.e("asr r1, r0, #31");
            }
            Type::U8 | Type::Bool => {
                self.e("ldrb r0, [r0]");
                self.e("mov r1, #0");
            }
            Type::I16 => {
                self.e("ldrsh r0, [r0]");
                self.e("asr r1, r0, #31");
            }
            Type::U16 => {
                self.e("ldrh r0, [r0]");
                self.e("mov r1, #0");
            }
            Type::I32 => {
                self.e("ldr r0, [r0]");
                self.e("asr r1, r0, #31");
            }
            Type::U32 | Type::F32 => {
                self.e("ldr r0, [r0]");
                self.e("mov r1, #0");
            }
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.load_ind(&st);
            }
            _ => {
                self.e("mov r12, r0");
                self.e("ldrd r0, r1, [r12]");
            }
        }
    }

    fn copy_ind(&mut self, ty: &Type) {
        // r0 = dst, r2 = src
        let size = crate::ast::type_size(ty);
        self.e("mov r12, r0");
        let mut off = 0usize;
        while off < size {
            let rem = size - off;
            if rem >= 4 {
                self.e(format!("ldr r3, [r2, #{}]", off));
                self.e(format!("str r3, [r12, #{}]", off));
                off += 4;
            } else if rem >= 2 {
                self.e(format!("ldrh r3, [r2, #{}]", off));
                self.e(format!("strh r3, [r12, #{}]", off));
                off += 2;
            } else {
                self.e(format!("ldrb r3, [r2, #{}]", off));
                self.e(format!("strb r3, [r12, #{}]", off));
                off += 1;
            }
        }
        self.e("mov r0, r12");
    }
    fn store_ind(&mut self, ty: &Type) {
        match ty {
            Type::I8 | Type::U8 | Type::Bool => self.e("strb r2, [r0]"),
            Type::I16 | Type::U16 => self.e("strh r2, [r0]"),
            Type::I32 | Type::U32 | Type::F32 => self.e("str r2, [r0]"),
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.store_ind(&st);
            }
            _ => self.e("strd r2, r3, [r0]"),
        }
    }

    fn stack_addr(&mut self) {
        self.e("mov r0, sp");
    }

    fn tls_addr(&mut self, name: &str) {
        // Global-dynamic model via __tls_get_addr.
        self.e(format!("movw r0, #:tls_gd_lo16:{}", name));
        self.e(format!("movt r0, #:tls_gd_hi16:{}", name));
        self.e("add r0, pc, r0");
        self.e("bl __tls_get_addr");
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        // AAPCS: first __int128 arg in r0-r3, second arg (16 bytes) on the
        // stack at [sp]; shift count likewise on stack after the first arg.
        // Result returns in r0-r3.
        if shift {
            // acc r0 = count, [sp] = addrA slot (consumed).
            self.e("str r0, [sp, #-8]!"); // count as outgoing stack arg
            self.e("ldr r12, [sp, #8]"); // addrA, now above the count slot
            self.e("ldrd r0, r1, [r12]");
            self.e("ldrd r2, r3, [r12, #8]");
            self.e(format!("bl {}", name));
            self.e("add sp, sp, #16"); // drop count slot + addrA slot
        } else {
            // acc r0 = addrB; B temp is at [sp] (the stack arg itself),
            // addrA slot is below it at [sp, #16] (both consumed).
            self.e("ldr r12, [sp, #16]");
            self.e("ldrd r0, r1, [r12]");
            self.e("ldrd r2, r3, [r12, #8]");
            self.e(format!("bl {}", name));
            self.e("add sp, sp, #24"); // drop B temp (16) + addrA slot (8)
        }
        self.e("strd r2, r3, [sp, #-8]!");
        self.e("strd r0, r1, [sp, #-8]!");
        self.e("mov r0, sp");
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.e("vmov d0, r0, r1");
        self.e(format!("bl {}", if signed { "__fixtfdi" } else { "__fixunstfdi" }));
        self.e("strd r2, r3, [sp, #-8]!");
        self.e("strd r0, r1, [sp, #-8]!");
        self.e("mov r0, sp");
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.e("mov r12, r0");
        self.e("ldrd r0, r1, [r12]");
        self.e("ldrd r2, r3, [r12, #8]");
        self.e(format!("bl {}", if signed { "__floattidf" } else { "__floatuntidf" }));
        self.e("vmov r0, r1, d0");
    }

    fn atomic_load(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            4 => self.e("ldr r0, [r0]"),
            2 => self.e("ldrh r0, [r0]"),
            1 => self.e("ldrb r0, [r0]"),
            n => panic!("atomic load of {}-byte type is not supported on ARM32", n),
        }
    }

    fn atomic_store(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            4 => self.e("str r2, [r0]"),
            2 => self.e("strh r2, [r0]"),
            1 => self.e("strb r2, [r0]"),
            n => panic!("atomic store of {}-byte type is not supported on ARM32", n),
        }
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let (ld, st) = match crate::ast::type_size(ty) {
            4 => ("ldrex r3, [r0]", "strex r12, r2, [r0]"),
            2 => ("ldrexh r3, [r0]", "strexh r12, r2, [r0]"),
            1 => ("ldrexb r3, [r0]", "strexb r12, r2, [r0]"),
            n => panic!("atomic exchange of {}-byte type is not supported on ARM32", n),
        };
        self.e("1:");
        self.e(ld);
        self.e(st);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("mov r0, r3");
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let (ld, st, alu) = match crate::ast::type_size(ty) {
            4 => ("ldrex r3, [r0]", "strex r12, r1, [r0]", match op {
                BinOp::Add => "add r1, r3, r2", BinOp::Sub => "sub r1, r3, r2",
                BinOp::BitAnd => "and r1, r3, r2", BinOp::BitOr => "orr r1, r3, r2",
                BinOp::BitXor => "eor r1, r3, r2",
                _ => panic!("atomic fetch-op {:?} is not supported", op),
            }),
            2 => ("ldrexh r3, [r0]", "strexh r12, r1, [r0]", match op {
                BinOp::Add => "add r1, r3, r2", BinOp::Sub => "sub r1, r3, r2",
                BinOp::BitAnd => "and r1, r3, r2", BinOp::BitOr => "orr r1, r3, r2",
                BinOp::BitXor => "eor r1, r3, r2",
                _ => panic!("atomic fetch-op {:?} is not supported", op),
            }),
            1 => ("ldrexb r3, [r0]", "strexb r12, r1, [r0]", match op {
                BinOp::Add => "add r1, r3, r2", BinOp::Sub => "sub r1, r3, r2",
                BinOp::BitAnd => "and r1, r3, r2", BinOp::BitOr => "orr r1, r3, r2",
                BinOp::BitXor => "eor r1, r3, r2",
                _ => panic!("atomic fetch-op {:?} is not supported", op),
            }),
            n => panic!("atomic fetch-op of {}-byte type is not supported on ARM32", n),
        };
        self.e("1:");
        self.e(ld);
        self.e(alu);
        self.e(st);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("mov r0, r3");
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let (ld_exp, ld_cur, st_cur, st_exp) = match crate::ast::type_size(ty) {
            4 => ("ldr r1, [r3]", "ldrex r12, [r0]", "strex r12, r2, [r0]", "str r12, [r3]"),
            2 => ("ldrh r1, [r3]", "ldrexh r12, [r0]", "strexh r12, r2, [r0]", "strh r12, [r3]"),
            1 => ("ldrb r1, [r3]", "ldrexb r12, [r0]", "strexb r12, r2, [r0]", "strb r12, [r3]"),
            n => panic!("atomic compare-exchange of {}-byte type is not supported on ARM32", n),
        };
        // r0 = ptr, r2 = desired, [sp] = expected address (-> r3).
        self.e("ldr r3, [sp]");
        self.e(ld_exp);
        self.e("1:");
        self.e(ld_cur);
        self.e("cmp r12, r1");
        self.e("bne 2f");
        self.e(st_cur);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("mov r0, #1");
        self.e("b 3f");
        self.e("2:");
        self.e(st_exp);
        self.e("mov r0, #0");
        self.e("3:");
    }

    fn push(&mut self) {
        self.e("strd r0, r1, [sp, #-8]!");
    }
    fn pop_second(&mut self) {
        self.e("ldrd r2, r3, [sp], #8");
    }
    fn drop_slots(&mut self, n: usize) {
        self.add_sp(8 * n);
    }
    fn peek(&mut self) {
        self.e("ldrd r0, r1, [sp]");
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("vmov d0, r0, r1");
            self.e("vmov d1, r2, r3");
            let ins = match op {
                BinOp::Add => "vadd.f64 d0, d1, d0",
                BinOp::Sub => "vsub.f64 d0, d1, d0",
                BinOp::Mul => "vmul.f64 d0, d1, d0",
                BinOp::Div | BinOp::Mod => "vdiv.f64 d0, d1, d0",
                _ => "vadd.f64 d0, d1, d0",
            };
            self.e(ins);
            self.e("vmov r0, r1, d0");
            return;
        }
        match op {
            BinOp::Add => {
                self.e("adds r0, r0, r2");
                self.e("adc r1, r1, r3");
            }
            BinOp::Sub => {
                self.e("subs r0, r2, r0");
                self.e("sbc r1, r3, r1");
            }
            BinOp::Mul => {
                self.e("umull r4, r5, r2, r0");
                self.e("mla r5, r2, r1, r5");
                self.e("mla r5, r3, r0, r5");
                self.e("mov r0, r4");
                self.e("mov r1, r5");
            }
            BinOp::Div => self.emit_divmod(is_signed_ty(ty), false),
            BinOp::Mod => self.emit_divmod(is_signed_ty(ty), true),
            BinOp::BitAnd => {
                self.e("and r0, r0, r2");
                self.e("and r1, r1, r3");
            }
            BinOp::BitOr => {
                self.e("orr r0, r0, r2");
                self.e("orr r1, r1, r3");
            }
            BinOp::BitXor => {
                self.e("eor r0, r0, r2");
                self.e("eor r1, r1, r3");
            }
            BinOp::Shl => self.emit_shl(),
            BinOp::Shr => self.emit_shr(is_signed_ty(ty)),
            _ => {}
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("vmov d0, r0, r1");
            self.e("vmov d1, r2, r3");
            self.e("vcmp.f64 d1, d0");
            self.e("vmrs APSR_nzcv, fpscr");
            let c = match op {
                BinOp::Eq => "eq",
                BinOp::Ne => "ne",
                BinOp::Lt => "mi",
                BinOp::Le => "le",
                BinOp::Gt => "gt",
                BinOp::Ge => "ge",
                _ => "eq",
            };
            self.e("mov r0, #0");
            self.e(format!("mov{} r0, #1", c));
        } else {
            let signed = is_signed_ty(ty);
            match op {
                BinOp::Eq | BinOp::Ne => {
                    // Z after sbcs only reflects the high word, so OR
                    // both halves to get the full 64-bit zero flag.
                    self.e("subs r2, r2, r0");
                    self.e("sbcs r3, r3, r1");
                    self.e("orrs r12, r2, r3");
                    let c = if matches!(op, BinOp::Eq) { "eq" } else { "ne" };
                    self.e("mov r0, #0");
                    self.e(format!("mov{} r0, #1", c));
                }
                _ => {
                    // GT/LE (and unsigned HI/LS) are evaluated in
                    // reversed order so only N/V or C matter; the
                    // 64-bit Z flag is not available after sbcs.
                    let (swap, c) = match (op, signed) {
                        (BinOp::Lt, true) => (false, "mi"),
                        (BinOp::Ge, true) => (false, "pl"),
                        (BinOp::Gt, true) => (true, "mi"),
                        (BinOp::Le, true) => (true, "pl"),
                        (BinOp::Lt, false) => (false, "cc"),
                        (BinOp::Ge, false) => (false, "cs"),
                        (BinOp::Gt, false) => (true, "cc"),
                        (BinOp::Le, false) => (true, "cs"),
                        _ => (false, "eq"),
                    };
                    if swap {
                        self.e("subs r12, r0, r2");
                        self.e("sbcs r12, r1, r3");
                    } else {
                        self.e("subs r12, r2, r0");
                        self.e("sbcs r12, r3, r1");
                    }
                    self.e("mov r0, #0");
                    self.e(format!("mov{} r0, #1", c));
                }
            }
        }
        self.e("mov r1, #0");
    }

    fn neg(&mut self, ty: &Type) {
        if matches!(ty, Type::F64) {
            self.e("vmov d0, r0, r1");
            self.e("vneg.f64 d0, d0");
            self.e("vmov r0, r1, d0");
        } else if matches!(ty, Type::F32) {
            self.e("vmov s0, r0");
            self.e("vneg.f32 s0, s0");
            self.e("vmov r0, s0");
            self.e("mov r1, #0");
        } else {
            self.e("rsbs r0, r0, #0");
            self.e("rsc r1, r1, #0");
        }
    }

    fn logical_not(&mut self) {
        self.e("orrs r12, r0, r1");
        self.e("moveq r0, #1");
        self.e("movne r0, #0");
        self.e("mov r1, #0");
    }

    fn bit_not(&mut self) {
        self.e("mvn r0, r0");
        self.e("mvn r1, r1");
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        self.e("mov r12, r0");
        self.e("ldrd r2, r3, [r12]");
        if matches!(ty, Type::F64) {
            self.e("vmov d0, r2, r3");
            self.e("mov r4, #0");
            self.e("movw r5, #0");
            self.e("movt r5, #16368");
            self.e("vmov d1, r4, r5");
            self.e(format!(
                "{} d0, d0, d1",
                if inc { "vadd.f64" } else { "vsub.f64" }
            ));
            self.e("vmov r4, r5, d0");
        } else if inc {
            self.e(format!("adds r4, r2, #{}", pointed_size(ty)));
            self.e("adc r5, r3, #0");
        } else {
            self.e(format!("subs r4, r2, #{}", pointed_size(ty)));
            self.e("sbc r5, r3, #0");
        }
        self.e("strd r4, r5, [r12]");
        if pre {
            self.e("mov r0, r4");
            self.e("mov r1, r5");
        } else {
            self.e("mov r0, r2");
            self.e("mov r1, r3");
        }
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        if matches!(op, AssignOp::Set) {
            self.store_ind(ty);
            self.e("mov r0, r2");
            self.e("mov r1, r3");
            return;
        }
        self.e("mov r6, r0");
        if matches!(ty, Type::F64) {
            self.e("vldr d0, [r6]");
            self.e("vmov d1, r2, r3");
            let ins = match op {
                AssignOp::Add => "vadd.f64 d0, d0, d1",
                AssignOp::Sub => "vsub.f64 d0, d0, d1",
                AssignOp::Mul => "vmul.f64 d0, d0, d1",
                AssignOp::Div => "vdiv.f64 d0, d0, d1",
                _ => "vadd.f64 d0, d0, d1",
            };
            self.e(ins);
            self.e("vstr d0, [r6]");
            self.e("vmov r0, r1, d0");
            return;
        }
        self.e("ldrd r4, r5, [r6]");
        match op {
            AssignOp::Add => {
                self.e("adds r4, r4, r2");
                self.e("adc r5, r5, r3");
            }
            AssignOp::Sub => {
                self.e("subs r4, r4, r2");
                self.e("sbc r5, r5, r3");
            }
            AssignOp::Mul => {
                self.e("umull r8, r9, r4, r2");
                self.e("mla r9, r4, r3, r9");
                self.e("mla r9, r5, r2, r9");
                self.e("mov r4, r8");
                self.e("mov r5, r9");
            }
            AssignOp::BitAnd => {
                self.e("and r4, r4, r2");
                self.e("and r5, r5, r3");
            }
            AssignOp::BitOr => {
                self.e("orr r4, r4, r2");
                self.e("orr r5, r5, r3");
            }
            AssignOp::BitXor => {
                self.e("eor r4, r4, r2");
                self.e("eor r5, r5, r3");
            }
            AssignOp::Shl | AssignOp::Shr => {
                self.e("mov r0, r2");
                self.e("mov r2, r4");
                self.e("mov r3, r5");
                if matches!(op, AssignOp::Shl) {
                    self.emit_shl();
                } else {
                    self.emit_shr(is_signed_ty(ty));
                }
                self.e("strd r0, r1, [r6]");
                return;
            }
            AssignOp::Div | AssignOp::Mod => {
                self.e("mov r0, r4");
                self.e("mov r1, r5");
                self.e(format!(
                    "bl {}",
                    if is_signed_ty(ty) {
                        ".Lcrc_sdivmod64"
                    } else {
                        ".Lcrc_udivmod64"
                    }
                ));
                if matches!(op, AssignOp::Mod) {
                    self.e("mov r0, r2");
                    self.e("mov r1, r3");
                }
                self.e("strd r0, r1, [r6]");
                return;
            }
            AssignOp::Set => unreachable!(),
        }
        self.e("strd r4, r5, [r6]");
        self.e("mov r0, r4");
        self.e("mov r1, r5");
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let from_d = matches!(from, Type::F64);
        let to_d = matches!(to, Type::F64);
        match (from_d, to_d) {
            (true, false) => {
                self.e("vmov d0, r0, r1");
                self.e("vcvt.s32.f64 s0, d0");
                self.e("vmov r0, s0");
                self.e("asr r1, r0, #31");
            }
            (true, true) => {}
            (false, true) => {
                self.e("vmov s0, r0");
                self.e("vcvt.f64.s32 d0, s0");
                self.e("vmov r0, r1, d0");
            }
            (false, false) => match to {
                Type::I8 => {
                    self.e("sxtb r0, r0");
                    self.e("asr r1, r0, #31");
                }
                Type::U8 | Type::Bool => {
                    self.e("uxtb r0, r0");
                    self.e("mov r1, #0");
                }
                Type::I16 => {
                    self.e("sxth r0, r0");
                    self.e("asr r1, r0, #31");
                }
                Type::U16 => {
                    self.e("uxth r0, r0");
                    self.e("mov r1, #0");
                }
                Type::I32 => self.e("asr r1, r0, #31"),
                Type::U32 | Type::F32 | Type::Ptr(_) => self.e("mov r1, #0"),
                Type::I64 | Type::U64 => {}
                _ => {}
            },
        }
    }

    fn label(&mut self, l: &str) {
        self.e(format!("{}:", l));
    }
    fn jmp(&mut self, l: &str) {
        self.e(format!("b {}", l));
    }
    fn jump_if_zero(&mut self, l: &str) {
        self.e("orrs r12, r0, r1");
        self.e(format!("beq {}", l));
    }
    fn jump_if_nonzero(&mut self, l: &str) {
        self.e("orrs r12, r0, r1");
        self.e(format!("bne {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, varargs: bool, _indirect: bool) -> usize {
        let r = reserved(&plan(args, varargs));
        self.sub_sp(r);
        r
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], varargs: bool) {
        let (base, r) = self.setup_call(args, varargs);
        self.add_sp(base);
        self.e(format!("bl {}", name));
        self.add_sp(r);
    }

    fn call_indirect(&mut self, args: &[Arg], varargs: bool) {
        let (base, r) = self.setup_call(args, varargs);
        self.add_sp(base);
        self.e(format!("ldr r12, [sp, #{}]", r));
        self.e("blx r12");
        self.add_sp(r + 8);
    }

    fn after_call(&mut self, ret: &Type) {
        if matches!(ret, Type::I128 | Type::U128) {
            self.e("strd r2, r3, [sp, #-8]!");
            self.e("strd r0, r1, [sp, #-8]!");
            self.e("mov r0, sp");
            return;
        }
        if matches!(ret, Type::Struct { .. }) {
            return;
        }
        if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("strd r2, r3, [sp, #-8]!");
                    self.e("strd r0, r1, [sp, #-8]!");
                }
                Type::F32 => {
                    self.e("vmov r2, s0");
                    self.e("vmov r3, s1");
                    self.e("strd r2, r3, [sp, #-8]!");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
            self.e("mov r0, sp");
            return;
        }
        match ret {
            Type::F64 => self.e("vmov r0, r1, d0"),
            Type::F32 => {
                self.e("vmov r0, s0");
                self.e("mov r1, #0");
            }
            // F80 here is the double approximation: acc pair already holds
            // the double bits (lo in r0, hi in r1); preserve both halves.
            Type::F80 => {}
            Type::I64 | Type::U64 => {}
            Type::Ptr(_) | Type::U32 | Type::U16 | Type::U8 | Type::Bool => {
                self.e("mov r1, #0")
            }
            _ => self.e("asr r1, r0, #31"),
        }
    }

    fn ret(&mut self, ret: &Type) {
        if matches!(ret, Type::Struct { .. }) {
            let lanes = (crate::ast::type_size(ret) + 7) / 8;
            for k in (0..lanes).rev() {
                self.e(format!("ldrd r{}, r{}, [r0, #{}]", 2 * k, 2 * k + 1, 8 * k));
            }
        } else if matches!(ret, Type::I128 | Type::U128) {
            self.e("ldrd r2, r3, [r0, #8]");
            self.e("ldrd r0, r1, [r0]");
        } else if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("mov r12, r0");
                    self.e("ldm r12, {r0, r1}");
                    self.e("ldr r2, [r12, #8]");
                    self.e("ldr r3, [r12, #12]");
                }
                Type::F32 => {
                    self.e("mov r12, r0");
                    self.e("ldr r2, [r12]");
                    self.e("vmov s0, r2");
                    self.e("ldr r2, [r12, #4]");
                    self.e("vmov s1, r2");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
        } else if matches!(ret, Type::F64) {
            self.e("vmov d0, r0, r1");
        } else if matches!(ret, Type::F32) {
            self.e("vmov s0, r0");
        }
        self.e("mov sp, r11");
        self.e("ldr r12, [r11, #12]");
        self.e("ldr lr, [r11, #44]");
        self.e("add sp, sp, #20");
        self.e("pop {r4, r5, r6, r7, r8, r9}");
        self.e("ldr r11, [r11, #16]");
        self.e("mov sp, r12");
        self.e("bx lr");
    }

    fn finish(&mut self) {
        self.append_div_helpers();
    }
    fn alloca(&mut self) {
        self.e("add r0, r0, #15");
        self.e("bic r0, r0, #15");
        self.e("sub sp, sp, r0");
        self.e("mov r0, sp");
    }

    fn bool_normalize(&mut self) {
        self.e("cmp r0, #0");
        self.e("movne r0, #1");
        self.e("moveq r0, #0");
    }
}
