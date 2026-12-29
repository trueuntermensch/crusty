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

fn arm_mod_imm(v: usize) -> bool {
    let Ok(u) = u32::try_from(v) else {
        return false;
    };
    (0..16).any(|r| u.rotate_left(2 * r) <= 0xff)
}

fn align8(v: usize) -> usize {
    (v + 7) & !7
}

// AAPCS32 argument layout. `varargs` selects the base standard for
// floating-point arguments (passed in core register pairs).
fn plan(args: &[Arg], varargs: bool) -> Plan {
    let n = args.len();
    let mut p = Plan {
        loc: vec![Loc::Stack(0); n],
        width: vec![1; n],
        stack_bytes: 0,
    };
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

const ARM_CREGS: [&str; 1] = ["r10"];
const ARM_FREGS: [&str; 4] = ["d8", "d9", "d10", "d11"];

pub struct Arm {
    pub asm: Vec<String>,
    nlabel: usize,
    va_save: usize,
    va_off: usize,
    pic: bool,
    nregs: usize,
    nfregs: usize,
    nconst_regs: usize,
    fp_save_off: usize,
    r10_save_off: usize,
    no_frame: bool,
    frameless: bool,
}

impl Arm {
    pub fn new() -> Self {
        Self::with_pic(false)
    }
    pub fn with_pic(pic: bool) -> Self {
        Arm {
            asm: vec![
                ".arch armv7-a".into(),
                ".fpu neon".into(),
                ".syntax unified".into(),
            ],
            nlabel: 0,
            va_save: 0,
            va_off: 0,
            pic,
            nregs: 0,
            nfregs: 0,
            nconst_regs: 0,
            fp_save_off: 0,
            r10_save_off: 0,
            no_frame: false,
            frameless: false,
        }
    }
    fn addr_sym_pic(&mut self, reg: &str, sym: &str) {
        let lp = self.lbl();
        let lg = self.lbl();
        let ls = self.lbl();
        let la = self.lbl();
        self.e("push {r3}");
        self.e(format!("ldr {}, {}", reg, lg));
        self.e(format!("{}:", lp));
        self.e(format!("add {}, pc, {}", reg, reg));
        self.e(format!("ldr r3, {}", ls));
        self.e(format!("ldr {}, [{}, r3]", reg, reg));
        self.e("pop {r3}");
        self.e(format!("b {}", la));
        self.e(".align 2");
        self.e(format!("{}:", lg));
        self.e(format!(".word _GLOBAL_OFFSET_TABLE_ - ({} + 8)", lp));
        self.e(format!("{}:", ls));
        self.e(format!(".word {}(GOT)", sym));
        self.e(format!("{}:", la));
    }
    fn emit_epilogue(&mut self) {
        if self.nregs > 0 {
            self.sub_imm("r12", "r11", self.r10_save_off);
            self.e("ldr r10, [r12]");
        }
        if self.nfregs > 0 || self.nconst_regs > 0 {
            self.sub_imm("r12", "r11", self.fp_save_off);
            if self.nfregs > 0 && self.nconst_regs > 0 {
                self.e("vldmia r12, {d8-d15}");
            } else if self.nfregs > 0 {
                self.e("vldmia r12, {d8-d11}");
            } else {
                self.e("vldmia r12, {d12-d15}");
            }
        }
        self.e("mov sp, r11");
        self.e("ldr r12, [r11, #12]");
        self.e("ldr lr, [r11, #44]");
        self.e("add sp, sp, #20");
        self.e("pop {r4, r5, r6, r7, r8, r9}");
        self.e("ldr r11, [r11, #16]");
        self.e("mov sp, r12");
        if self.va_save > 0 {
            self.e("add sp, sp, #16");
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
        } else if arm_mod_imm(off) {
            self.e(format!("sub {}, {}, #{}", dst, base, off));
        } else {
            self.e(format!("movw r9, #{}", off & 0xffff));
            if (off >> 16) != 0 {
                self.e(format!("movt r9, #{}", (off >> 16) & 0xffff));
            }
            self.e(format!("sub {}, {}, r9", dst, base));
        }
    }

    fn sub_sp(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if arm_mod_imm(bytes) {
            self.e(format!("sub sp, sp, #{}", bytes));
        } else {
            self.e(format!("movw r9, #{}", bytes & 0xffff));
            if (bytes >> 16) != 0 {
                self.e(format!("movt r9, #{}", (bytes >> 16) & 0xffff));
            }
            self.e("sub sp, sp, r9");
        }
    }

    fn add_sp(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if arm_mod_imm(bytes) {
            self.e(format!("add sp, sp, #{}", bytes));
        } else {
            self.e(format!("movw r9, #{}", bytes & 0xffff));
            if (bytes >> 16) != 0 {
                self.e(format!("movt r9, #{}", (bytes >> 16) & 0xffff));
            }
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
            if signed {
                ".Lcrc_sdivmod64"
            } else {
                ".Lcrc_udivmod64"
            }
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

    // armhf libgcc provides no TI-mode (__int128) helpers, so emit our own.
    // Conventions match the i128_libcall/from_double/to_double setups above:
    // non-shift: A in r0-r3, B in r4-r7; shift: A in r0-r3, count at [sp];
    // result in r0-r3.
    // from_double: d0 in, r0-r3 out. to_double: r0-r3 in, d0 out.
    fn emit_i128_mul(&mut self) {
        self.e(".Lcrc_mul128:");
        self.e("push {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("sub sp, sp, #16");
        self.e("mov r8, r4");
        self.e("mov r9, r5");
        self.e("mov r10, r6");
        self.e("mov r11, r7");
        self.e("mov r4, r0");
        self.e("mov r5, r1");
        self.e("mov r6, r2");
        self.e("mov r7, r3");
        self.e("mov r0, #0");
        self.e("mov r1, #0");
        self.e("strd r0, r1, [sp]");
        self.e("strd r0, r1, [sp, #8]");
        for i in 0..4 {
            self.e("mov r12, #0");
            for j in 0..4 {
                let idx = i + j;
                if idx > 3 {
                    continue;
                }
                self.e(format!("umull r0, r1, r{}, r{}", 4 + i, 8 + j));
                self.e(format!("ldr r2, [sp, #{}]", 4 * idx));
                self.e("adds r0, r0, r2");
                self.e("adc r0, r0, r12");
                self.e("adc r1, r1, #0");
                self.e(format!("str r0, [sp, #{}]", 4 * idx));
                self.e("mov r12, r1");
            }
        }
        self.e("ldrd r0, r1, [sp]");
        self.e("ldrd r2, r3, [sp, #8]");
        self.e("add sp, sp, #16");
        self.e("pop {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("bx lr");
    }

    fn emit_i128_div(&mut self, label: &str, signed: bool, remainder: bool) {
        let l = |s: &str| format!("{}_{}", label, s);
        self.e(format!("{}:", label));
        self.e("push {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        if signed {
            self.e("mov r8, r4");
            self.e("mov r9, r5");
            self.e("mov r10, r6");
            self.e("mov r11, r7");
            self.e("mov r4, r3, lsr #31");
            self.e("mov r5, r11, lsr #31");
            self.e("cmp r5, #0");
            self.e(format!("beq {}", l("nsb")));
            self.e("rsbs r8, r8, #0");
            self.e("rsc r9, r9, #0");
            self.e("rsc r10, r10, #0");
            self.e("rsc r11, r11, #0");
            self.e(format!("{}:", l("nsb")));
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("nsa")));
            self.e("rsbs r0, r0, #0");
            self.e("rsc r1, r1, #0");
            self.e("rsc r2, r2, #0");
            self.e("rsc r3, r3, #0");
            self.e(format!("{}:", l("nsa")));
            self.e("sub sp, sp, #48");
            self.e("str r4, [sp, #32]");
            self.e("str r5, [sp, #36]");
        } else {
            self.e("mov r8, r4");
            self.e("mov r9, r5");
            self.e("mov r10, r6");
            self.e("mov r11, r7");
            self.e("sub sp, sp, #48");
        }
        self.e("strd r0, r1, [sp]");
        self.e("strd r2, r3, [sp, #8]");
        self.e("mov r4, #0");
        self.e("mov r5, #0");
        self.e("mov r6, #0");
        self.e("mov r7, #0");
        self.e("mov r12, #128");
        self.e(format!("{}:", l("loop")));
        self.e("ldrd r0, r1, [sp, #16]");
        self.e("ldrd r2, r3, [sp, #24]");
        self.e("lsls r0, r0, #1");
        self.e("adcs r1, r1, r1");
        self.e("adcs r2, r2, r2");
        self.e("adcs r3, r3, r3");
        self.e("strd r0, r1, [sp, #16]");
        self.e("strd r2, r3, [sp, #24]");
        self.e("ldr r0, [sp, #12]");
        self.e("mov r1, r0, lsr #31");
        self.e("lsls r4, r4, #1");
        self.e("adcs r5, r5, r5");
        self.e("adcs r6, r6, r6");
        self.e("adcs r7, r7, r7");
        self.e("orr r4, r4, r1");
        self.e("ldrd r0, r1, [sp]");
        self.e("ldrd r2, r3, [sp, #8]");
        self.e("lsls r0, r0, #1");
        self.e("adcs r1, r1, r1");
        self.e("adcs r2, r2, r2");
        self.e("adcs r3, r3, r3");
        self.e("strd r0, r1, [sp]");
        self.e("strd r2, r3, [sp, #8]");
        self.e("subs r0, r4, r8");
        self.e("sbcs r0, r5, r9");
        self.e("sbcs r0, r6, r10");
        self.e("sbcs r0, r7, r11");
        self.e(format!("bcc {}", l("skip")));
        self.e("subs r4, r4, r8");
        self.e("sbcs r5, r5, r9");
        self.e("sbcs r6, r6, r10");
        self.e("sbcs r7, r7, r11");
        self.e("ldr r0, [sp, #16]");
        self.e("orr r0, r0, #1");
        self.e("str r0, [sp, #16]");
        self.e(format!("{}:", l("skip")));
        self.e("subs r12, r12, #1");
        self.e(format!("bne {}", l("loop")));
        if remainder {
            self.e("mov r0, r4");
            self.e("mov r1, r5");
            self.e("mov r2, r6");
            self.e("mov r3, r7");
        } else {
            self.e("ldrd r0, r1, [sp, #16]");
            self.e("ldrd r2, r3, [sp, #24]");
        }
        if signed {
            if remainder {
                self.e("ldr r4, [sp, #32]");
            } else {
                self.e("ldr r4, [sp, #32]");
                self.e("ldr r5, [sp, #36]");
                self.e("eor r4, r4, r5");
            }
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("done")));
            self.e("rsbs r0, r0, #0");
            self.e("rsc r1, r1, #0");
            self.e("rsc r2, r2, #0");
            self.e("rsc r3, r3, #0");
            self.e(format!("{}:", l("done")));
        }
        self.e("add sp, sp, #48");
        self.e("pop {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("bx lr");
    }

    fn emit_i128_shift(&mut self, label: &str, kind: u8) {
        // kind: 0 = ashl, 1 = lshr, 2 = ashr
        let l = |s: &str| format!("{}_{}", label, s);
        self.e(format!("{}:", label));
        self.e("push {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("ldr r4, [sp, #36]");
        self.e("mov r8, r0");
        self.e("mov r9, r1");
        self.e("mov r10, r2");
        self.e("mov r11, r3");
        self.e("cmp r4, #128");
        self.e(format!("bhs {}", l("big")));
        self.e("mov r5, r4, lsr #5");
        self.e("and r6, r4, #31");
        self.e("rsb r7, r6, #32");
        self.e("cmp r5, #0");
        self.e(format!("beq {}", l("c0")));
        self.e("cmp r5, #1");
        self.e(format!("beq {}", l("c1")));
        self.e("cmp r5, #2");
        self.e(format!("beq {}", l("c2")));
        self.e("cmp r5, #3");
        self.e(format!("beq {}", l("c3")));
        for ws in 0..4usize {
            self.e(format!("{}:", l(&format!("c{}", ws))));
            for k in 0..4usize {
                let dst = format!("r{}", k);
                match kind {
                    0 => {
                        let src = k as i32 - ws as i32;
                        if src < 0 {
                            self.e(format!("mov {}, #0", dst));
                        } else {
                            self.e(format!("mov {}, r{}, lsl r6", dst, 8 + src));
                            if src > 0 {
                                self.e(format!("mov r12, r{}, lsr r7", 8 + src - 1));
                                self.e(format!("orr {}, {}, r12", dst, dst));
                            }
                        }
                    }
                    1 => {
                        let src = k + ws;
                        if src > 3 {
                            self.e(format!("mov {}, #0", dst));
                        } else {
                            self.e(format!("mov {}, r{}, lsr r6", dst, 8 + src));
                            if src < 3 {
                                self.e(format!("mov r12, r{}, lsl r7", 8 + src + 1));
                                self.e(format!("orr {}, {}, r12", dst, dst));
                            }
                        }
                    }
                    _ => {
                        let src = k + ws;
                        if src > 3 {
                            self.e(format!("mov {}, r11, asr #31", dst));
                        } else if src == 3 {
                            self.e(format!("mov {}, r11, asr r6", dst));
                        } else {
                            self.e(format!("mov {}, r{}, lsr r6", dst, 8 + src));
                            self.e(format!("mov r12, r{}, lsl r7", 8 + src + 1));
                            self.e(format!("orr {}, {}, r12", dst, dst));
                        }
                    }
                }
            }
            self.e(format!("b {}", l("done")));
        }
        self.e(format!("b {}", l("done")));
        self.e(format!("{}:", l("big")));
        if kind == 2 {
            self.e("mov r0, r11, asr #31");
            self.e("mov r1, r0");
            self.e("mov r2, r0");
            self.e("mov r3, r0");
        } else {
            self.e("mov r0, #0");
            self.e("mov r1, #0");
            self.e("mov r2, #0");
            self.e("mov r3, #0");
        }
        self.e(format!("{}:", l("done")));
        self.e("pop {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("bx lr");
    }

    // .Lcrc_d2u32: d0 in [0,2^32) -> r0 = (u32)d0 (truncated).
    // .Lcrc_d2u64: d0 in [0,2^64) -> r0 = lo32, r1 = hi32.
    // Built on vcvt.s32.f64 only: 64-bit vcvt and __aeabi_d2l/d2ul are
    // unavailable on armv7+vfpv3-d16 / armhf libgcc.
    fn emit_d2u64_helpers(&mut self) {
        self.e(".Lcrc_d2u32:");
        self.e("movw r12, #0");
        self.e("movw r1, #0");
        self.e("movt r1, #16864");
        self.e("vmov d1, r12, r1");
        self.e("vcmp.f64 d0, d1");
        self.e("vmrs apsr_nzcv, fpscr");
        self.e("blt .Lcrc_d2u32s");
        self.e("vsub.f64 d0, d0, d1");
        self.e("vcvt.s32.f64 s0, d0");
        self.e("vmov r0, s0");
        self.e("movw r12, #0");
        self.e("movt r12, #32768");
        self.e("orr r0, r0, r12");
        self.e("bx lr");
        self.e(".Lcrc_d2u32s:");
        self.e("vcvt.s32.f64 s0, d0");
        self.e("vmov r0, s0");
        self.e("bx lr");
        self.e(".Lcrc_d2u64:");
        self.e("push {r4, r5, r6, r7, lr}");
        self.e("vmov r4, r5, d0");
        self.e("movw r6, #0");
        self.e("movw r7, #0");
        self.e("movt r7, #15856");
        self.e("vmov d1, r6, r7");
        self.e("vmul.f64 d0, d0, d1");
        self.e("bl .Lcrc_d2u32");
        self.e("mov r7, r0");
        self.e("mov r6, r7");
        self.e("movw r12, #0");
        self.e("movt r12, #32768");
        self.e("tst r6, r12");
        self.e("beq .Lcrc_d2u64s");
        self.e("bic r6, r6, r12");
        self.e("vmov s0, r6");
        self.e("vcvt.f64.s32 d0, s0");
        self.e("movw r12, #0");
        self.e("movw r6, #0");
        self.e("movt r6, #16864");
        self.e("vmov d1, r12, r6");
        self.e("vadd.f64 d0, d0, d1");
        self.e("b .Lcrc_d2u64d");
        self.e(".Lcrc_d2u64s:");
        self.e("vmov s0, r6");
        self.e("vcvt.f64.s32 d0, s0");
        self.e(".Lcrc_d2u64d:");
        self.e("movw r12, #0");
        self.e("movw r6, #0");
        self.e("movt r6, #17392");
        self.e("vmov d1, r12, r6");
        self.e("vmul.f64 d0, d0, d1");
        self.e("vmov d1, r4, r5");
        self.e("vsub.f64 d0, d1, d0");
        self.e("bl .Lcrc_d2u32");
        self.e("mov r1, r7");
        self.e("pop {r4, r5, r6, r7, lr}");
        self.e("bx lr");
    }

    fn emit_i128_from_double(&mut self, label: &str, signed: bool) {
        let l = |s: &str| format!("{}_{}", label, s);
        self.e(format!("{}:", label));
        self.e("push {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("vcmp.f64 d0, d0");
        self.e("vmrs r12, fpscr");
        self.e("tst r12, #0x10000000");
        self.e(format!("bne {}", l("zero")));
        self.e("vmov r0, r1, d0");
        self.e("mov r4, r1, lsr #31");
        if signed {
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("nosign")));
            self.e("vneg.f64 d0, d0");
            self.e(format!("{}:", l("nosign")));
        } else {
            self.e("cmp r4, #0");
            self.e(format!("bne {}", l("zero")));
        }
        self.e("movw r0, #0");
        self.e("movw r1, #0");
        self.e(format!("movt r1, #{}", if signed { 18336 } else { 18416 }));
        self.e("vmov d1, r0, r1");
        self.e("vcmp.f64 d0, d1");
        self.e("vmrs apsr_nzcv, fpscr");
        self.e(format!("bge {}", l("clamp")));
        // hi_u = (u64)(d * 2^-64) into r8:r9 (d1 holds d * 2^-64 here).
        // Signed inputs are < 2^63 after abs+clamp; unsigned may reach
        // 2^64-1, handled by converting via s64 with a 2^63 bias.
        // d1 = d * 2^-64, then hi_u = (u64)d1 into r8:r9 via AEABI
        // (vcvt to/from u64 is unavailable on this target; AEABI calls
        // take the double in d0, so shuffle through GP scratch pairs:
        // r10:r11 preserves A, r6:r7 is the transfer scratch).
        self.e("movw r0, #0");
        self.e("movw r1, #0");
        self.e("movt r1, #15344");
        self.e("vmov d1, r0, r1");
        self.e("vmul.f64 d1, d0, d1");
        self.e("vmov r10, r11, d0");
        self.e("vmov r6, r7, d1");
        self.e("vmov d0, r6, r7");
        self.e("bl .Lcrc_d2u64");
        self.e("mov r8, r0");
        self.e("mov r9, r1");
        // hi_double = (double)hi_u into d2; A restored into d0 afterwards.
        self.e("mov r0, r8");
        self.e("mov r1, r9");
        self.e(format!(
            "bl {}",
            if signed { ".Lcrc_l2d" } else { ".Lcrc_ul2d" }
        ));
        self.e("vmov d0, r0, r1");
        self.e("vmov r6, r7, d0");
        self.e("vmov d0, r10, r11");
        self.e("vmov d2, r6, r7");
        self.e("movw r10, #0");
        self.e("movw r11, #0");
        self.e("movt r11, #17392");
        self.e("vmov d1, r10, r11");
        self.e("vmul.f64 d2, d2, d1");
        self.e("vsub.f64 d2, d0, d2");
        // lo_u = (u64)rem (d2) via AEABI (rem moved into d0 via GP scratch).
        self.e("vmov r10, r11, d2");
        self.e("vmov d0, r10, r11");
        self.e("bl .Lcrc_d2u64");
        self.e("mov r2, r8");
        self.e("mov r3, r9");
        if signed {
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("done")));
            self.e("rsbs r0, r0, #0");
            self.e("rsc r1, r1, #0");
            self.e("rsc r2, r2, #0");
            self.e("rsc r3, r3, #0");
        }
        self.e(format!("{}:", l("done")));
        self.e("pop {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("bx lr");
        self.e(format!("{}:", l("zero")));
        self.e("mov r0, #0");
        self.e("mov r1, #0");
        self.e("mov r2, #0");
        self.e("mov r3, #0");
        self.e(format!("b {}", l("done")));
        self.e(format!("{}:", l("clamp")));
        self.e("cmp r4, #0");
        self.e(format!("beq {}", l("clamppos")));
        if signed {
            self.e("mov r0, #0");
            self.e("mov r1, #0");
            self.e("mov r2, #0");
            self.e("movw r3, #0");
            self.e("movt r3, #32768");
            self.e(format!("b {}", l("done")));
        }
        self.e(format!("{}:", l("clamppos")));
        self.e("mvn r0, #0");
        self.e("mvn r1, #0");
        self.e("mvn r2, #0");
        self.e("movw r3, #65535");
        self.e(format!("movt r3, #{}", if signed { 32767 } else { 65535 }));
        self.e(format!("b {}", l("done")));
    }

    fn emit_i128_to_double(&mut self, label: &str, signed: bool) {
        let l = |s: &str| format!("{}_{}", label, s);
        self.e(format!("{}:", label));
        self.e("push {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("mov r4, r3, lsr #31");
        if signed {
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("nosign")));
            self.e("rsbs r0, r0, #0");
            self.e("rsc r1, r1, #0");
            self.e("rsc r2, r2, #0");
            self.e("rsc r3, r3, #0");
            self.e(format!("{}:", l("nosign")));
        }
        // u64 halves -> f64 via AEABI __aeabi_ul2d (vcvt.*u64 unavailable
        // on this target): save lo pair in r6:r7 (r4 holds the sign),
        // convert hi first (r2:r3 -> r0:r1 arg), park its bits in
        // r10:r11 across the lo conversion, then move hi into d1.
        self.e("mov r6, r0");
        self.e("mov r7, r1");
        self.e("mov r0, r2");
        self.e("mov r1, r3");
        self.e("bl .Lcrc_ul2d");
        self.e("vmov d0, r0, r1");
        self.e("vmov r10, r11, d0");
        self.e("mov r0, r6");
        self.e("mov r1, r7");
        self.e("bl .Lcrc_ul2d");
        self.e("vmov d0, r0, r1");
        self.e("vmov d1, r10, r11");
        self.e("movw r10, #0");
        self.e("movw r11, #0");
        self.e("movt r11, #17392");
        self.e("vmov d2, r10, r11");
        self.e("vmul.f64 d1, d1, d2");
        self.e("vadd.f64 d0, d0, d1");
        if signed {
            self.e("cmp r4, #0");
            self.e(format!("beq {}", l("done")));
            self.e("vneg.f64 d0, d0");
            self.e(format!("{}:", l("done")));
        }
        self.e("pop {r4, r5, r6, r7, r8, r9, r10, r11, lr}");
        self.e("bx lr");
    }

    // Convert u64 (r0:r1) to IEEE double bits in r0:r1 without libgcc's
    // __aeabi_ul2d/__aeabi_l2d (vfpv3-d16 lacks 64-bit integer vcvt).
    fn emit_u64_to_double_helpers(&mut self) {
        self.e(".Lcrc_l2d:");
        self.e("mov r12, #0");
        self.e("cmp r1, #0");
        self.e("bpl .Lcrc_ul2d_go");
        self.e("mov r12, #1");
        self.e("rsbs r0, r0, #0");
        self.e("rsc r1, r1, #0");
        self.e("b .Lcrc_ul2d_go");
        self.e(".Lcrc_ul2d:");
        self.e("mov r12, #0");
        self.e(".Lcrc_ul2d_go:");
        self.e("orrs r3, r0, r1");
        self.e("bne .Lcrc_ul2d_nz");
        self.e("mov r0, #0");
        self.e("mov r1, #0");
        self.e("bx lr");
        self.e(".Lcrc_ul2d_nz:");
        self.e("mov r3, #0");
        self.e(".Lcrc_ul2d_norm:");
        self.e("tst r1, #0x80000000");
        self.e("bne .Lcrc_ul2d_normdone");
        self.e("movs r0, r0, lsl #1");
        self.e("adc r1, r1, r1");
        self.e("add r3, r3, #1");
        self.e("b .Lcrc_ul2d_norm");
        self.e(".Lcrc_ul2d_normdone:");
        self.e("mov r2, r1, lsl #21");
        self.e("orr r2, r2, r0, lsr #11");
        self.e("mov r1, r1, lsr #11");
        self.e("bic r1, r1, #0x100000");
        self.e("tst r0, #0x400");
        self.e("beq .Lcrc_ul2d_rdone");
        self.e("tst r0, #0x800");
        self.e("bne .Lcrc_ul2d_inc");
        self.e("movs r0, r0, lsl #22");
        self.e("bne .Lcrc_ul2d_inc");
        self.e("b .Lcrc_ul2d_rdone");
        self.e(".Lcrc_ul2d_inc:");
        self.e("adds r2, r2, #1");
        self.e("adc r1, r1, #0");
        self.e(".Lcrc_ul2d_rdone:");
        self.e("mov r0, r1, lsr #20");
        self.e("mov r1, r1, lsl #12");
        self.e("mov r1, r1, lsr #12");
        self.e("sub r3, r3, r0");
        self.e("movw r0, #1086");
        self.e("sub r0, r0, r3");
        self.e("mov r0, r0, lsl #20");
        self.e("orr r1, r1, r0");
        self.e("orr r1, r1, r12, lsl #31");
        self.e("mov r0, r2");
        self.e("bx lr");
    }

    fn append_i128_helpers(&mut self) {
        self.emit_d2u64_helpers();
        self.emit_u64_to_double_helpers();
        self.emit_i128_mul();
        self.emit_i128_div(".Lcrc_udiv128", false, false);
        self.emit_i128_div(".Lcrc_umod128", false, true);
        self.emit_i128_div(".Lcrc_sdiv128", true, false);
        self.emit_i128_div(".Lcrc_smod128", true, true);
        self.emit_i128_shift(".Lcrc_ashl128", 0);
        self.emit_i128_shift(".Lcrc_lshr128", 1);
        self.emit_i128_shift(".Lcrc_ashr128", 2);
        self.emit_i128_from_double(".Lcrc_fixtfdi", true);
        self.emit_i128_from_double(".Lcrc_fixunstfdi", false);
        self.emit_i128_to_double(".Lcrc_floattidf", true);
        self.emit_i128_to_double(".Lcrc_floatuntidf", false);
    }
}

impl Default for Arm {
    fn default() -> Self {
        Self::new()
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
    fn elf_type_prefix(&self) -> char {
        '%'
    }
    fn ptr_directive(&self) -> &'static str {
        ".long"
    }
    fn ptr_align(&self) -> usize {
        4
    }
    fn asm_gp_name(&self, root: &str, _ty_size: usize, _modc: Option<char>) -> String {
        format!("%{}", root.trim_start_matches('%'))
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("[{}]", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        format!("#{}", v)
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("mov r0, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "r0" {
            None
        } else {
            Some(format!("mov {}, r0", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("vld1.8 {q0}, [r0]".into());
    }

    fn set_va_save(&mut self, bytes: usize) {
        self.va_save = bytes;
    }

    fn nregs(&self) -> usize {
        ARM_CREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n.min(ARM_CREGS.len());
    }
    fn reg_load(&mut self, i: usize) {
        self.e(format!("mov r0, {}", ARM_CREGS[i]));
        self.e("mov r1, #0");
    }
    fn reg_store(&mut self, i: usize) {
        self.e(format!("mov {}, r0", ARM_CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        let r = ARM_CREGS[i];
        if delta == 0 {
            return;
        }
        if delta > 0 && arm_mod_imm(delta as usize) {
            self.e(format!("add {}, {}, #{}", r, r, delta));
        } else if delta < 0 && arm_mod_imm((-delta) as usize) {
            self.e(format!("sub {}, {}, #{}", r, r, -delta));
        } else {
            self.e(format!("movw r12, #{}", (delta as u32) & 0xffff));
            let hi = (delta as u32) >> 16;
            if hi != 0 {
                self.e(format!("movt r12, #{}", hi));
            }
            self.e(format!("add {}, {}, r12", r, r));
        }
    }
    fn nfregs(&self) -> usize {
        ARM_FREGS.len()
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n.min(ARM_FREGS.len());
    }
    fn freg_load(&mut self, i: usize) {
        self.e(format!("vmov r0, r1, {}", ARM_FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.e(format!("vmov {}, r0, r1", ARM_FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        self.sub_imm("r12", "r11", slot);
        self.e(format!("vstr {}, [r12]", ARM_FREGS[i]));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        self.sub_imm("r12", "r11", slot);
        self.e(format!("vldr {}, [r12]", ARM_FREGS[i]));
    }

    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n.min(4);
    }
    fn fconst_save(&mut self) {
        // d12..d15 are callee-saved in AAPCS32 (saved/restored in prologue/epilogue).
    }
    fn fconst_restore(&mut self) {
        // d12..d15 are callee-saved in AAPCS32.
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
        self.e(format!("b {}", name));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        if !is_static {
            self.e(format!(".globl {}", name));
        }
        self.e(format!(".type {}, %function", name));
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
        // Align the frame pointer to 16 bytes (AAPCS only guarantees 8):
        // r12 holds the entry sp, sp is aligned down, then a 48-byte saved
        // block is pushed/stored (pad, entry sp at [r11,#12], caller fp at
        // [r11,#16], r4-r9, lr at [r11,#44]) so r11 (mov below) is
        // 16-aligned. The saved entry sp is the base of incoming stack
        // arguments (params()) and is restored into sp in ret().
        if self.va_save > 0 {
            self.e("push {r0, r1, r2, r3}");
        }
        self.e("mov r12, sp");
        self.e("bic sp, sp, #15");
        self.e("push {r4, r5, r6, r7, r8, r9, lr}");
        self.e("str r11, [sp, #-4]!");
        self.e("str r12, [sp, #-4]!");
        self.e("sub sp, sp, #12");
        self.e("mov r11, sp");
        let fp_bytes = if self.nfregs > 0 && self.nconst_regs > 0 {
            64
        } else if self.nfregs > 0 || self.nconst_regs > 0 {
            32
        } else {
            0
        };
        let gp_bytes = if self.nregs > 0 { 8 } else { 0 };
        self.fp_save_off = frame + fp_bytes;
        self.r10_save_off = self.fp_save_off + gp_bytes;
        if fp_bytes > 0 || gp_bytes > 0 {
            self.sub_sp(self.r10_save_off);
            if fp_bytes > 0 {
                self.sub_imm("r12", "r11", self.fp_save_off);
                if self.nfregs > 0 && self.nconst_regs > 0 {
                    self.e("vstmia r12, {d8-d15}");
                } else if self.nfregs > 0 {
                    self.e("vstmia r12, {d8-d11}");
                } else {
                    self.e("vstmia r12, {d12-d15}");
                }
            }
            if gp_bytes > 0 {
                self.sub_imm("r12", "r11", self.r10_save_off);
                self.e("str r10, [r12]");
            }
        } else {
            self.sub_sp(frame);
        }
    }

    fn va_save_regs(&mut self, _area: usize) {
        // r0..r3 are saved at entry in func_begin when self.va_save > 0.
    }

    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, _area: usize) {
        self.e("ldr r12, [r11, #12]");
        if self.va_off > 0 {
            self.e(format!("add r12, r12, #{}", self.va_off));
        }
        self.e("str r12, [r0]");
    }

    fn va_copy_state(&mut self, _state: usize) {
        self.e("str r2, [r0]");
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        let sz = crate::ast::type_size_for(crate::backend::Target::Arm, ty);
        let align = crate::ast::type_align_for(crate::backend::Target::Arm, ty);
        let step = ((sz + 3) & !3).max(4);
        self.e("ldr r2, [r0]");
        if align >= 8 {
            self.e("add r2, r2, #7");
            self.e("bic r2, r2, #7");
        }
        self.e(format!("add r3, r2, #{}", step));
        self.e("str r3, [r0]");
        self.e("mov r0, r2");
        self.load_ind(ty);
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], varargs: bool) {
        let p = plan(
            params
                .iter()
                .map(|(_, a)| a.clone())
                .collect::<Vec<_>>()
                .as_slice(),
            varargs,
        );
        let mut core_used = 0usize;
        for loc in &p.loc {
            if let Loc::Core(k) = loc {
                let w = if p.width[0] == 2 { 2 } else { 1 };
                let _ = w;
                core_used = core_used.max(*k + 1);
            }
        }
        let mut max_core = 0usize;
        for (i, loc) in p.loc.iter().enumerate() {
            if let Loc::Core(k) = loc {
                max_core = max_core.max(*k + p.width[i]);
            }
        }
        self.va_off = if max_core < 4 {
            max_core * 4
        } else {
            16 + p.stack_bytes
        };
        let stack_base = if self.va_save > 0 { 16 } else { 0 };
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
                    let src = soff + stack_base;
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

    fn trap(&mut self) {
        self.e("udf #0");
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
        if self.pic {
            self.addr_sym_pic("r0", name);
        } else {
            self.addr_sym("r0", name);
        }
    }
    fn func_addr(&mut self, name: &str) {
        self.global_addr(name);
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
        if self.pic {
            self.addr_sym_pic("r12", name);
        } else {
            self.addr_sym("r12", name);
        }
        self.e("ldrd r0, r1, [r12]");
    }
    fn global_store(&mut self, name: &str) {
        if self.pic {
            self.addr_sym_pic("r12", name);
        } else {
            self.addr_sym("r12", name);
        }
        self.e("strd r0, r1, [r12]");
    }

    fn add_const(&mut self, off: usize) {
        if off == 0 {
            return;
        }
        if arm_mod_imm(off) {
            self.e(format!("add r0, r0, #{}", off));
        } else {
            self.e(format!("movw r12, #{}", off & 0xffff));
            if (off >> 16) != 0 {
                self.e(format!("movt r12, #{}", (off >> 16) & 0xffff));
            }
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
        let size = crate::ast::type_size_for(crate::backend::Target::Arm, ty);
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

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.e("mov r12, r0");
        self.e("mov r0, r2");
        self.e("mov r2, r12");
        self.e("mov r12, r1");
        self.e("mov r1, r3");
        self.e("mov r3, r12");
        self.store_ind(ty);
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
        // armhf libgcc has no TI-mode helpers; call our own (appended in
        // finish()) with the same register/stack setup as libgcc would use.
        let label = match name {
            "__multi3" => ".Lcrc_mul128",
            "__divti3" => ".Lcrc_sdiv128",
            "__udivti3" => ".Lcrc_udiv128",
            "__modti3" => ".Lcrc_smod128",
            "__umodti3" => ".Lcrc_umod128",
            "__ashlti3" => ".Lcrc_ashl128",
            "__lshrti3" => ".Lcrc_lshr128",
            "__ashrti3" => ".Lcrc_ashr128",
            other => other,
        };
        // AAPCS: first __int128 arg in r0-r3, second arg (16 bytes) on the
        // stack at [sp]; shift count likewise on stack after the first arg.
        // Result returns in r0-r3.
        if shift {
            // acc r0 = count, [sp] = addrA slot (consumed).
            self.e("str r0, [sp, #-8]!"); // count as outgoing stack arg
            self.e("ldr r12, [sp, #8]"); // addrA, now above the count slot
            self.e("ldrd r0, r1, [r12]");
            self.e("ldrd r2, r3, [r12, #8]");
            self.e(format!("bl {}", label));
            self.e("add sp, sp, #16"); // drop count slot + addrA slot
        } else {
            // acc r0 = addrB: load B into r4-r7 first (pointer load, like
            // A), then A from the addrA slot at [sp, #16]. Both the B temp
            // and the addrA slot are consumed by the add after the call.
            self.e("mov r12, r0");
            self.e("ldrd r4, r5, [r12]");
            self.e("ldrd r6, r7, [r12, #8]");
            self.e("ldr r12, [sp, #16]");
            self.e("ldrd r0, r1, [r12]");
            self.e("ldrd r2, r3, [r12, #8]");
            self.e(format!("bl {}", label));
            self.e("add sp, sp, #24"); // drop B temp (16) + addrA slot (8)
        }
        self.e("strd r2, r3, [sp, #-8]!");
        self.e("strd r0, r1, [sp, #-8]!");
        self.e("mov r0, sp");
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.e("vmov d0, r0, r1");
        self.e(format!(
            "bl {}",
            if signed {
                ".Lcrc_fixtfdi"
            } else {
                ".Lcrc_fixunstfdi"
            }
        ));
        self.e("strd r2, r3, [sp, #-8]!");
        self.e("strd r0, r1, [sp, #-8]!");
        self.e("mov r0, sp");
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.e("mov r12, r0");
        self.e("ldrd r0, r1, [r12]");
        self.e("ldrd r2, r3, [r12, #8]");
        self.e(format!(
            "bl {}",
            if signed {
                ".Lcrc_floattidf"
            } else {
                ".Lcrc_floatuntidf"
            }
        ));
        self.e("vmov r0, r1, d0");
    }

    fn atomic_load(&mut self, ty: &Type) {
        match crate::ast::type_size_for(crate::backend::Target::Arm, ty) {
            4 => self.e("ldr r0, [r0]"),
            2 => self.e("ldrh r0, [r0]"),
            1 => self.e("ldrb r0, [r0]"),
            n => panic!("atomic load of {}-byte type is not supported on ARM32", n),
        }
        self.e("dmb ish");
    }

    fn atomic_store(&mut self, ty: &Type) {
        self.e("dmb ish");
        match crate::ast::type_size_for(crate::backend::Target::Arm, ty) {
            4 => self.e("str r2, [r0]"),
            2 => self.e("strh r2, [r0]"),
            1 => self.e("strb r2, [r0]"),
            n => panic!("atomic store of {}-byte type is not supported on ARM32", n),
        }
        self.e("dmb ish");
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let (ld, st) = match crate::ast::type_size_for(crate::backend::Target::Arm, ty) {
            4 => ("ldrex r3, [r0]", "strex r12, r2, [r0]"),
            2 => ("ldrexh r3, [r0]", "strexh r12, r2, [r0]"),
            1 => ("ldrexb r3, [r0]", "strexb r12, r2, [r0]"),
            n => panic!(
                "atomic exchange of {}-byte type is not supported on ARM32",
                n
            ),
        };
        self.e("dmb ish");
        self.e("1:");
        self.e(ld);
        self.e(st);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("dmb ish");
        self.e("mov r0, r3");
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let (ld, st, alu) = match crate::ast::type_size_for(crate::backend::Target::Arm, ty) {
            4 => (
                "ldrex r3, [r0]",
                "strex r12, r1, [r0]",
                match op {
                    BinOp::Add => "add r1, r3, r2",
                    BinOp::Sub => "sub r1, r3, r2",
                    BinOp::BitAnd => "and r1, r3, r2",
                    BinOp::BitOr => "orr r1, r3, r2",
                    BinOp::BitXor => "eor r1, r3, r2",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            2 => (
                "ldrexh r3, [r0]",
                "strexh r12, r1, [r0]",
                match op {
                    BinOp::Add => "add r1, r3, r2",
                    BinOp::Sub => "sub r1, r3, r2",
                    BinOp::BitAnd => "and r1, r3, r2",
                    BinOp::BitOr => "orr r1, r3, r2",
                    BinOp::BitXor => "eor r1, r3, r2",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            1 => (
                "ldrexb r3, [r0]",
                "strexb r12, r1, [r0]",
                match op {
                    BinOp::Add => "add r1, r3, r2",
                    BinOp::Sub => "sub r1, r3, r2",
                    BinOp::BitAnd => "and r1, r3, r2",
                    BinOp::BitOr => "orr r1, r3, r2",
                    BinOp::BitXor => "eor r1, r3, r2",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            n => panic!(
                "atomic fetch-op of {}-byte type is not supported on ARM32",
                n
            ),
        };
        self.e("dmb ish");
        self.e("1:");
        self.e(ld);
        self.e(alu);
        self.e(st);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("dmb ish");
        self.e("mov r0, r3");
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let (ld_exp, ld_cur, st_cur, st_exp) =
            match crate::ast::type_size_for(crate::backend::Target::Arm, ty) {
                4 => (
                    "ldr r1, [r3]",
                    "ldrex r12, [r0]",
                    "strex r12, r2, [r0]",
                    "str r12, [r3]",
                ),
                2 => (
                    "ldrh r1, [r3]",
                    "ldrexh r12, [r0]",
                    "strexh r12, r2, [r0]",
                    "strh r12, [r3]",
                ),
                1 => (
                    "ldrb r1, [r3]",
                    "ldrexb r12, [r0]",
                    "strexb r12, r2, [r0]",
                    "strb r12, [r3]",
                ),
                n => panic!(
                    "atomic compare-exchange of {}-byte type is not supported on ARM32",
                    n
                ),
            };
        // r0 = ptr, r2 = desired, [sp] = expected address (-> r3).
        self.e("ldr r3, [sp]");
        self.e(ld_exp);
        self.e("dmb ish");
        self.e("1:");
        self.e(ld_cur);
        self.e("cmp r12, r1");
        self.e("bne 2f");
        self.e(st_cur);
        self.e("cmp r12, #0");
        self.e("bne 1b");
        self.e("dmb ish");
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
            self.e(format!(
                "adds r4, r2, #{}",
                pointed_size_for(crate::backend::Target::Arm, ty)
            ));
            self.e("adc r5, r3, #0");
        } else {
            self.e(format!(
                "subs r4, r2, #{}",
                pointed_size_for(crate::backend::Target::Arm, ty)
            ));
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
    fn jmp_acc(&mut self) {
        self.e("bx r0");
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
        if matches!(ret, Type::Decimal128) {
            self.e("sub sp, sp, #32");
            self.e("vst1.8 {q0, q1}, [sp]");
            self.e("mov r0, sp");
            return;
        }
        if matches!(ret, Type::Decimal64) {
            self.e("vmov r0, r1, d0");
            return;
        }
        if matches!(ret, Type::Decimal32) {
            self.e("vmov r0, s0");
            return;
        }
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
                Type::F80 => {
                    // Double approximation in 8-byte slots on ARM32.
                    self.e("sub sp, sp, #16");
                    self.e("strd r0, r1, [sp]");
                    self.e("strd r2, r3, [sp, #8]");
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
            Type::Ptr(_) | Type::U32 | Type::U16 | Type::U8 | Type::Bool => self.e("mov r1, #0"),
            _ => self.e("asr r1, r0, #31"),
        }
    }

    fn ret(&mut self, ret: &Type) {
        if matches!(ret, Type::Struct { .. }) {
            let lanes = crate::ast::type_size_for(crate::backend::Target::Arm, ret).div_ceil(8);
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
                Type::F80 => {
                    self.e("mov r12, r0");
                    self.e("ldm r12, {r0, r1}");
                    self.e("ldr r2, [r12, #8]");
                    self.e("ldr r3, [r12, #12]");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
        } else if matches!(ret, Type::Decimal128) {
            self.e("vld1.8 {q0, q1}, [r0]");
        } else if matches!(ret, Type::F64 | Type::Decimal64) {
            self.e("vmov d0, r0, r1");
        } else if matches!(ret, Type::F32 | Type::Decimal32) {
            self.e("vmov s0, r0");
        }
        if !self.frameless {
            self.emit_epilogue();
        }
        self.e("bx lr");
    }

    fn f32_round(&mut self) {
        self.e("vmov d0, r0, r1");
        self.e("vcvt.f32.f64 s0, d0");
        self.e("vcvt.f64.f32 d0, s0");
        self.e("vmov r0, r1, d0");
    }

    fn finish(&mut self) {
        self.append_div_helpers();
        self.append_i128_helpers();
    }
    fn alloca(&mut self) {
        self.e("add r0, r0, #15");
        self.e("bic r0, r0, #15");
        self.e("sub sp, sp, r0");
        self.e("mov r0, sp");
    }
    fn stack_restore(&mut self) {
        self.e("mov sp, r0");
    }

    fn bool_normalize(&mut self) {
        self.e("cmp r0, #0");
        self.e("movne r0, #1");
        self.e("moveq r0, #0");
    }
}
