// src/backend/aarch64.rs - AArch64 (ARM64) backend, GNU assembler syntax
use super::{is_sse, Arg, Backend};
use crate::ast::*;

struct Plan {
    int: Vec<Option<usize>>,
    dbl: Vec<Option<usize>>,
    stack: Vec<Option<usize>>,
    nstack: usize,
    ic: usize,
    dc: usize,
}

fn plan(args: &[Arg]) -> Plan {
    let n = args.len();
    let mut p = Plan {
        int: vec![None; n],
        dbl: vec![None; n],
        stack: vec![None; n],
        nstack: 0,
        ic: 0,
        dc: 0,
    };
    let (mut ic, mut dc, mut st) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < n {
        if args[i].mem {
            p.stack[i] = Some(st);
            st += 1;
            i += 1;
            continue;
        }
        if args[i].group != 0 {
            // A composite either fits entirely in registers or goes entirely
            // on the stack (AAPCS64).
            let g = args[i].group;
            let mut j = i;
            let (mut ni, mut nd) = (0usize, 0usize);
            while j < n && args[j].group == g {
                if is_sse(&args[j].ty)
                    || matches!(args[j].ty, Type::F32 | Type::Decimal128 | Type::Vector(..))
                {
                    nd += 1;
                } else {
                    ni += 1;
                }
                j += 1;
            }
            if ic + ni <= 8 && dc + nd <= 8 {
                for k in i..j {
                    if is_sse(&args[k].ty)
                        || matches!(args[k].ty, Type::F32 | Type::Decimal128 | Type::Vector(..))
                    {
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
        if is_sse(&args[i].ty)
            || matches!(args[i].ty, Type::F32 | Type::Decimal128 | Type::Vector(..))
        {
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
    p.nstack = st;
    p.ic = ic;
    p.dc = dc;
    p
}

fn reserved(args: &[Arg]) -> usize {
    let s = plan(args).nstack;
    let r = s * 8;
    if !r.is_multiple_of(16) {
        r + 8
    } else {
        r
    }
}

const CREGS: [&str; 4] = ["x19", "x20", "x21", "x22"];
const FREGS: [&str; 4] = ["d8", "d9", "d10", "d11"];

pub struct Aarch64 {
    pub asm: Vec<String>,
    ctr: usize,
    va_gp: u32,
    va_fp: u32,
    va_stack: usize,
    pic: bool,
    no_frame: bool,
    nregs: usize,
    nfregs: usize,
    nconst_regs: usize,
    extra_off: usize,
    frameless: bool,
}

impl Aarch64 {
    pub fn new() -> Self {
        Self::with_pic(false)
    }
    pub fn with_pic(pic: bool) -> Self {
        Aarch64 {
            asm: vec![],
            ctr: 0,
            va_gp: 0,
            va_fp: 0,
            va_stack: 0,
            pic,
            no_frame: false,
            nregs: 0,
            nfregs: 0,
            nconst_regs: 0,
            extra_off: 0,
            frameless: false,
        }
    }
    fn save_callee_regs(&mut self) {
        if self.nregs > 0 {
            self.e("stp x19, x20, [x29, #-16]");
        }
        if self.nregs > 2 {
            self.e("stp x21, x22, [x29, #-32]");
        }
        let g = if self.nregs == 0 {
            0
        } else if self.nregs <= 2 {
            16
        } else {
            32
        };
        if self.nfregs > 0 {
            self.e(format!("stp d8, d9, [x29, #-{}]", g + 16));
            if self.nfregs > 2 {
                self.e(format!("stp d10, d11, [x29, #-{}]", g + 32));
            }
        }
        let f = if self.nfregs == 0 {
            0
        } else if self.nfregs <= 2 {
            16
        } else {
            32
        };
        if self.nconst_regs > 0 {
            self.e(format!("stp d12, d13, [x29, #-{}]", g + f + 16));
            if self.nconst_regs > 2 {
                self.e(format!("stp d14, d15, [x29, #-{}]", g + f + 32));
            }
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
        if self.nconst_regs > 0 {
            if self.nconst_regs > 2 {
                self.e(format!("ldp d14, d15, [x29, #-{}]", g + f + 32));
            }
            self.e(format!("ldp d12, d13, [x29, #-{}]", g + f + 16));
        }
        if self.nfregs > 0 {
            if self.nfregs > 2 {
                self.e(format!("ldp d10, d11, [x29, #-{}]", g + 32));
            }
            self.e(format!("ldp d8, d9, [x29, #-{}]", g + 16));
        }
        if self.nregs > 2 {
            self.e("ldp x21, x22, [x29, #-32]");
        }
        if self.nregs > 0 {
            self.e("ldp x19, x20, [x29, #-16]");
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
    fn lbl(&mut self) -> String {
        self.ctr += 1;
        format!(".La64_{}", self.ctr)
    }
    fn e(&mut self, s: impl Into<String>) {
        self.asm.push(s.into());
    }
    fn load_imm_reg(&mut self, reg: &str, v: u64) {
        if v <= 0xffff {
            self.e(format!("movz {}, #{}", reg, v));
            return;
        }
        self.e(format!("movz {}, #{}", reg, v & 0xffff));
        for sh in [16u32, 32, 48] {
            let part = (v >> sh) & 0xffff;
            if part != 0 {
                self.e(format!("movk {}, #{}, lsl #{}", reg, part, sh));
            }
        }
    }
    fn off_reg(&mut self, reg: &str, off: usize) {
        let off = off + self.extra_off;
        if off <= 4095 {
            self.e(format!("sub {}, x29, #{}", reg, off));
        } else {
            self.load_imm_reg("x9", off as u64);
            self.e(format!("sub {}, x29, x9", reg));
        }
    }
    fn add_sp(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if bytes <= 4095 {
            self.e(format!("add sp, sp, #{}", bytes));
        } else {
            self.load_imm_reg("x9", bytes as u64);
            self.e("add sp, sp, x9");
        }
    }
    fn arith(&mut self, op: BinOp, ty: &Type) -> String {
        let signed = is_signed_ty(ty);
        match op {
            BinOp::Add => "add x0, x1, x0".into(),
            BinOp::Sub => "sub x0, x1, x0".into(),
            BinOp::Mul => "mul x0, x1, x0".into(),
            BinOp::Div => format!("{} x0, x1, x0", if signed { "sdiv" } else { "udiv" }),
            BinOp::Mod => format!(
                "{} x2, x1, x0\n    msub x0, x2, x0, x1",
                if signed { "sdiv" } else { "udiv" }
            ),
            BinOp::BitAnd => "and x0, x1, x0".into(),
            BinOp::BitOr => "orr x0, x1, x0".into(),
            BinOp::BitXor => "eor x0, x1, x0".into(),
            BinOp::Shl => "lsl x0, x1, x0".into(),
            BinOp::Shr => format!("{} x0, x1, x0", if signed { "asr" } else { "lsr" }),
            _ => "nop".into(),
        }
    }

    fn append_i128_helpers(&mut self) {
        self.emit_i128_mul();
        self.emit_i128_divmod(".Lcrc_udivmod128", false);
        self.emit_i128_divmod(".Lcrc_sdivmod128", true);
        self.e(".Lcrc_udiv128:");
        self.e("b .Lcrc_udivmod128");
        self.e(".Lcrc_umod128:");
        self.e("stp x29, x30, [sp, #-16]!");
        self.e("bl .Lcrc_udivmod128");
        self.e("ldp x29, x30, [sp], #16");
        self.e("mov x0, x8");
        self.e("mov x1, x9");
        self.e("ret");
        self.e(".Lcrc_sdiv128:");
        self.e("b .Lcrc_sdivmod128");
        self.e(".Lcrc_smod128:");
        self.e("stp x29, x30, [sp, #-16]!");
        self.e("bl .Lcrc_sdivmod128");
        self.e("ldp x29, x30, [sp], #16");
        self.e("mov x0, x8");
        self.e("mov x1, x9");
        self.e("ret");
        self.emit_i128_shift(".Lcrc_ashl128", 0);
        self.emit_i128_shift(".Lcrc_lshr128", 1);
        self.emit_i128_shift(".Lcrc_ashr128", 2);
        self.emit_i128_fix_double(".Lcrc_fixdfti", true);
        self.emit_i128_fix_double(".Lcrc_fixunsdfti", false);
        self.emit_i128_float_i128(".Lcrc_floattidf", true);
        self.emit_i128_float_i128(".Lcrc_floatuntidf", false);
    }

    fn emit_i128_mul(&mut self) {
        // x0:x1 * x2:x3 -> low 128 bits in x0:x1.
        self.e(".Lcrc_mul128:");
        self.e("mul x9, x0, x2");
        self.e("umulh x10, x0, x2");
        self.e("madd x10, x0, x3, x10");
        self.e("madd x10, x1, x2, x10");
        self.e("mov x0, x9");
        self.e("mov x1, x10");
        self.e("ret");
    }

    fn emit_i128_divmod(&mut self, label: &str, signed: bool) {
        let lp = format!("{}_loop", label);
        let sub = format!("{}_sub", label);
        let nosub = format!("{}_nosub", label);
        self.e(format!("{}:", label));
        if signed {
            let apos = format!("{}_apos", label);
            let bpos = format!("{}_bpos", label);
            let qpos = format!("{}_qpos", label);
            let rpos = format!("{}_rpos", label);
            self.e("sub sp, sp, #16");
            self.e("lsr x11, x1, #63");
            self.e("lsr x12, x3, #63");
            self.e("lsl x12, x12, #1");
            self.e("orr x11, x11, x12");
            self.e("str x11, [sp]");
            self.e("tst x11, #1");
            self.e(format!("b.eq {}", apos));
            self.e("subs x0, xzr, x0");
            self.e("sbc x1, xzr, x1");
            self.e(format!("{}:", apos));
            self.e("tst x11, #2");
            self.e(format!("b.eq {}", bpos));
            self.e("subs x2, xzr, x2");
            self.e("sbc x3, xzr, x3");
            self.e(format!("{}:", bpos));
            let _ = (&qpos, &rpos);
        }
        self.e("mov x6, #0");
        self.e("mov x7, #0");
        self.e("mov x10, #128");
        self.e(format!("{}:", lp));
        self.e("lsr x11, x1, #63");
        self.e("mov x12, x0");
        self.e("lsl x0, x0, #1");
        self.e("lsl x1, x1, #1");
        self.e("orr x1, x1, x12, lsr #63");
        self.e("mov x13, x6");
        self.e("lsl x6, x6, #1");
        self.e("lsr x14, x7, #63");
        self.e("lsl x7, x7, #1");
        self.e("orr x7, x7, x13, lsr #63");
        self.e("orr x6, x6, x11");
        self.e("cbnz x14, ".to_string() + &sub);
        self.e("cmp x7, x3");
        self.e(format!("b.hi {}", sub));
        self.e(format!("b.lo {}", nosub));
        self.e("cmp x6, x2");
        self.e(format!("b.lo {}", nosub));
        self.e(format!("{}:", sub));
        self.e("subs x6, x6, x2");
        self.e("sbc x7, x7, x3");
        self.e("orr x0, x0, #1");
        self.e(format!("{}:", nosub));
        self.e("subs x10, x10, #1");
        self.e(format!("b.ne {}", lp));
        self.e("mov x8, x6");
        self.e("mov x9, x7");
        if signed {
            let qpos = format!("{}_qpos", label);
            let rpos = format!("{}_rpos", label);
            self.e("ldr x11, [sp]");
            self.e("add sp, sp, #16");
            self.e("eor x12, x11, x11, lsr #1");
            self.e("tst x12, #1");
            self.e(format!("b.eq {}", qpos));
            self.e("subs x0, xzr, x0");
            self.e("sbc x1, xzr, x1");
            self.e(format!("{}:", qpos));
            self.e("tst x11, #1");
            self.e(format!("b.eq {}", rpos));
            self.e("subs x8, xzr, x8");
            self.e("sbc x9, xzr, x9");
            self.e(format!("{}:", rpos));
        }
        self.e("ret");
    }

    fn emit_i128_shift(&mut self, label: &str, kind: u8) {
        let zero = format!("{}_zero", label);
        let done = format!("{}_done", label);
        let ge64 = format!("{}_ge64", label);
        let sign = format!("{}_sign", label);
        self.e(format!("{}:", label));
        self.e("and x2, x2, #255");
        if kind == 2 {
            self.e("cmp x2, #128");
            self.e(format!("b.hs {}", sign));
        } else {
            self.e("cmp x2, #128");
            self.e(format!("b.hs {}", zero));
        }
        self.e("cbz x2, ".to_string() + &done);
        self.e("cmp x2, #64");
        self.e(format!("b.hs {}", ge64));
        self.e("mov x3, #64");
        self.e("sub x3, x3, x2");
        match kind {
            0 => {
                self.e("lsr x3, x0, x3");
                self.e("lsl x1, x1, x2");
                self.e("orr x1, x1, x3");
                self.e("lsl x0, x0, x2");
            }
            1 => {
                self.e("lsl x3, x1, x3");
                self.e("lsr x0, x0, x2");
                self.e("orr x0, x0, x3");
                self.e("lsr x1, x1, x2");
            }
            _ => {
                self.e("lsl x3, x1, x3");
                self.e("lsr x0, x0, x2");
                self.e("orr x0, x0, x3");
                self.e("asr x1, x1, x2");
            }
        }
        self.e("ret");
        self.e(format!("{}:", ge64));
        self.e("sub x2, x2, #64");
        match kind {
            0 => {
                self.e("lsl x1, x0, x2");
                self.e("mov x0, #0");
            }
            1 => {
                self.e("lsr x0, x1, x2");
                self.e("mov x1, #0");
            }
            _ => {
                self.e("asr x0, x1, x2");
                self.e("asr x1, x1, #63");
            }
        }
        self.e("ret");
        if kind != 2 {
            self.e(format!("{}:", zero));
            self.e("mov x0, #0");
            self.e("mov x1, #0");
            self.e("ret");
        } else {
            self.e(format!("{}:", sign));
            self.e("asr x1, x1, #63");
            self.e("mov x0, x1");
            self.e("ret");
        }
        self.e(format!("{}:", done));
        self.e("ret");
    }

    fn emit_i128_fix_double(&mut self, label: &str, signed: bool) {
        // d0 double -> integer in x0:x1 (truncation toward zero).
        let zero = format!("{}_zero", label);
        let special = format!("{}_special", label);
        let overflow = format!("{}_overflow", label);
        let ovpos = format!("{}_ovpos", label);
        let ovneg = format!("{}_ovneg", label);
        let large = format!("{}_large", label);
        let ge64 = format!("{}_ge64", label);
        let have = format!("{}_have", label);
        let done = format!("{}_done", label);
        let topbit = format!("{}_topbit", label);
        self.e(format!("{}:", label));
        self.e("fmov x4, d0");
        self.e("lsr x5, x4, #63");
        self.e("lsr x6, x4, #52");
        self.e("and x6, x6, #2047");
        self.e("lsl x7, x4, #12");
        self.e("lsr x7, x7, #12");
        self.e("mov x8, #1");
        self.e("lsl x8, x8, #52");
        self.e("orr x7, x7, x8");
        self.e("cbz x6, ".to_string() + &zero);
        self.e("cmp x6, #2047");
        self.e(format!("b.eq {}", special));
        if !signed {
            self.e("cbnz x5, ".to_string() + &zero);
        }
        self.e("sub x6, x6, #1023");
        self.e("cmp x6, #0");
        self.e("b.lt ".to_string() + &zero);
        self.e("cmp x6, #128");
        self.e(format!("b.ge {}", overflow));
        self.e("cmp x6, #52");
        self.e(format!("b.gt {}", large));
        self.e("mov x9, #52");
        self.e("sub x9, x9, x6");
        self.e("lsr x0, x7, x9");
        self.e("mov x1, #0");
        self.e(format!("b {}", have));
        self.e(format!("{}:", large));
        self.e("sub x9, x6, #52");
        self.e("cmp x9, #64");
        self.e(format!("b.ge {}", ge64));
        self.e("lsl x0, x7, x9");
        self.e("mov x10, #64");
        self.e("sub x10, x10, x9");
        self.e("lsr x1, x7, x10");
        self.e(format!("b {}", have));
        self.e(format!("{}:", ge64));
        self.e("sub x9, x9, #64");
        self.e("lsl x1, x7, x9");
        self.e("mov x0, #0");
        self.e(format!("{}:", have));
        if signed {
            self.e("lsr x10, x1, #63");
            self.e("cbnz x10, ".to_string() + &topbit);
            self.e("cbz x5, ".to_string() + &done);
            self.e("subs x0, xzr, x0");
            self.e("sbc x1, xzr, x1");
            self.e("ret");
            self.e(format!("{}:", topbit));
            self.e("cbz x5, ".to_string() + &ovpos);
            self.e("mov x10, #1");
            self.e("lsl x10, x10, #63");
            self.e("cmp x1, x10");
            self.e("b.ne ".to_string() + &ovneg);
            self.e("cbnz x0, ".to_string() + &ovneg);
            self.e("subs x0, xzr, x0");
            self.e("sbc x1, xzr, x1");
            self.e("ret");
            self.e(format!("{}:", done));
            self.e("ret");
        } else {
            self.e("ret");
        }
        self.e(format!("{}:", zero));
        self.e("mov x0, #0");
        self.e("mov x1, #0");
        self.e("ret");
        self.e(format!("{}:", overflow));
        if signed {
            self.e("cbz x5, ".to_string() + &ovpos);
            self.e(format!("{}:", ovneg));
            self.e("mov x0, #0");
            self.e("mov x1, #1");
            self.e("lsl x1, x1, #63");
            self.e("ret");
            self.e(format!("{}:", ovpos));
            self.e("movn x0, #0");
            self.e("movn x1, #0");
            self.e("lsr x1, x1, #1");
            self.e("ret");
        } else {
            self.e("movn x0, #0");
            self.e("movn x1, #0");
            self.e("ret");
        }
        self.e(format!("{}:", special));
        self.e("mov x10, #1");
        self.e("lsl x10, x10, #52");
        self.e("cmp x7, x10");
        if signed {
            let nan = format!("{}_nan", label);
            self.e("b.ne ".to_string() + &nan);
            self.e("cbz x5, ".to_string() + &ovpos);
            self.e("b ".to_string() + &ovneg);
            self.e(format!("{}:", nan));
            self.e(format!("b {}", zero));
        } else {
            self.e("b.ne ".to_string() + &zero);
            self.e("cbnz x5, ".to_string() + &zero);
            self.e(format!("b {}", overflow));
        }
    }

    fn emit_i128_float_i128(&mut self, label: &str, signed: bool) {
        // x0:x1 -> double bits in d0.
        let zero = format!("{}_zero", label);
        let nosign = format!("{}_nosign", label);
        let norm = format!("{}_norm", label);
        let normdone = format!("{}_normdone", label);
        let rdone = format!("{}_rdone", label);
        let inc = format!("{}_inc", label);
        self.e(format!("{}:", label));
        if signed {
            self.e("lsr x2, x1, #63");
            self.e("cbz x2, ".to_string() + &nosign);
            self.e("subs x0, xzr, x0");
            self.e("sbc x1, xzr, x1");
        } else {
            self.e("mov x2, #0");
        }
        self.e(format!("{}:", nosign));
        self.e("mov x9, x0");
        self.e("orr x9, x9, x1");
        self.e("cbz x9, ".to_string() + &zero);
        self.e("mov x10, #0");
        self.e(format!("{}:", norm));
        self.e("lsr x9, x1, #63");
        self.e("cbnz x9, ".to_string() + &normdone);
        self.e("lsr x9, x0, #63");
        self.e("lsl x0, x0, #1");
        self.e("lsl x1, x1, #1");
        self.e("orr x1, x1, x9");
        self.e("add x10, x10, #1");
        self.e(format!("b {}", norm));
        self.e(format!("{}:", normdone));
        self.e("lsr x3, x1, #11");
        self.e("lsr x4, x1, #10");
        self.e("and x4, x4, #1");
        self.e("and x5, x1, #1023");
        self.e("orr x5, x5, x0");
        self.e("cbz x4, ".to_string() + &rdone);
        self.e("cbnz x5, ".to_string() + &inc);
        self.e("and x6, x3, #1");
        self.e("cbz x6, ".to_string() + &rdone);
        self.e(format!("{}:", inc));
        self.e("add x3, x3, #1");
        self.e(format!("{}:", rdone));
        self.e("lsr x6, x3, #53");
        self.e("mov x7, #1150");
        self.e("sub x7, x7, x10");
        self.e("add x7, x7, x6");
        self.e("lsl x7, x7, #52");
        self.e("lsl x3, x3, #12");
        self.e("lsr x3, x3, #12");
        self.e("orr x3, x3, x7");
        self.e("lsl x2, x2, #63");
        self.e("orr x3, x3, x2");
        self.e("fmov d0, x3");
        self.e("ret");
        self.e(format!("{}:", zero));
        self.e("mov x3, #0");
        self.e("fmov d0, x3");
        self.e("ret");
    }
}

impl Default for Aarch64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for Aarch64 {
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
    fn asm_gp_name(&self, root: &str, ty_size: usize, modc: Option<char>) -> String {
        let default_bits = match ty_size {
            1 => 8u8,
            2 => 16,
            4 => 32,
            _ => 64,
        };
        let root = root.trim_start_matches('%');
        let base = root.trim_start_matches('x').trim_start_matches('w');
        let is32 = match modc {
            Some('w') => true,
            Some('x') | Some('q') => false,
            _ => default_bits <= 32,
        };
        format!("%{}{}", if is32 { 'w' } else { 'x' }, base)
    }
    fn asm_mem_text(&self, scratch: &str) -> String {
        format!("[{}]", scratch)
    }
    fn asm_imm_text(&self, v: i128) -> String {
        format!("#{}", v)
    }
    fn asm_move_reg_to_acc(&self, reg: &str) -> String {
        format!("mov x0, {}", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "x0" {
            None
        } else {
            Some(format!("mov {}, x0", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("ldr q0, [x0]".into());
    }
    fn finish(&mut self) {
        self.append_i128_helpers();
    }

    fn nregs(&self) -> usize {
        CREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n.min(CREGS.len());
        self.update_extra_off();
    }
    fn nfregs(&self) -> usize {
        FREGS.len()
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n.min(FREGS.len());
        self.update_extra_off();
    }
    fn freg_load(&mut self, i: usize) {
        self.e(format!("fmov x0, {}", FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.e(format!("fmov {}, x0", FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        self.off_reg("x9", 16 + slot);
        self.e(format!("str {}, [x9]", FREGS[i]));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        self.off_reg("x9", 16 + slot);
        self.e(format!("ldr {}, [x9]", FREGS[i]));
    }
    fn reg_load(&mut self, i: usize) {
        self.e(format!("mov x0, {}", CREGS[i]));
    }
    fn reg_store(&mut self, i: usize) {
        self.e(format!("mov {}, x0", CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        let r = CREGS[i];
        if delta == 0 {
            return;
        }
        if delta > 0 && delta <= 4095 {
            self.e(format!("add {}, {}, #{}", r, r, delta));
        } else if delta < 0 && -delta <= 4095 {
            self.e(format!("sub {}, {}, #{}", r, r, -delta));
        } else {
            self.load_imm_reg("x9", delta as u64);
            self.e(format!("add {}, {}, x9", r, r));
        }
    }
    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n.min(4);
        self.update_extra_off();
    }
    fn fconst_save(&mut self) {
        // d12..d15 are callee-saved in AAPCS64 (saved/restored in prologue/epilogue).
    }
    fn fconst_restore(&mut self) {
        // d12..d15 are callee-saved in AAPCS64.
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
            self.e("mov sp, x29");
            self.e("ldp x29, x30, [sp], #16");
        }
        self.e(format!("b {}", name));
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        if !is_static {
            self.e(".globl ".to_string() + name);
        }
        self.e(format!(".type {}, %function", name));
        self.e(format!("{}:", name));
        self.frameless = self.no_frame
            && frame == 0
            && self.nregs == 0
            && self.nfregs == 0
            && self.nconst_regs == 0;
        if self.frameless {
            return;
        }
        self.e("stp x29, x30, [sp, #-16]!");
        self.e("mov x29, sp");
        // locals live at x29-(16+extra_off+slot); reserve saved-pair + callee-reg area
        let frame = frame + 16 + self.extra_off;
        if frame > 0 {
            if frame <= 4095 {
                self.e(format!("sub sp, sp, #{}", frame));
            } else {
                self.load_imm_reg("x9", frame as u64);
                self.e("sub sp, sp, x9");
            }
        }
        self.save_callee_regs();
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let args: Vec<Arg> = params.iter().map(|(_, a)| a.clone()).collect();
        let p = plan(&args);
        self.va_gp = p.ic.min(8) as u32;
        self.va_fp = p.dc.min(8) as u32;
        self.va_stack = p.nstack;
        for (k, (slot, ty)) in params.iter().enumerate() {
            let off = 16 + slot;
            if matches!(ty.ty, Type::Decimal128) || matches!(ty.ty, Type::Vector(..)) {
                if let Some(d) = p.dbl[k] {
                    self.off_reg("x9", off);
                    self.e(format!("str q{}, [x9]", d));
                } else if let Some(st) = p.stack[k] {
                    self.e(format!("ldr x0, [x29, #{}]", 16 + 8 * st));
                    self.off_reg("x9", off);
                    self.e("str x0, [x9]");
                    self.e(format!("ldr x0, [x29, #{}]", 24 + 8 * st));
                    self.e("str x0, [x9, #8]");
                }
            } else if let Some(r) = p.int[k] {
                self.off_reg("x9", off);
                self.e(format!("str x{}, [x9]", r));
            } else if let Some(d) = p.dbl[k] {
                self.off_reg("x9", off);
                self.e(format!("str d{}, [x9]", d));
            } else if let Some(st) = p.stack[k] {
                self.e(format!("ldr x0, [x29, #{}]", 16 + 8 * st));
                self.off_reg("x9", off);
                self.e("str x0, [x9]");
            }
        }
    }

    fn va_save_regs(&mut self, area: usize) {
        self.off_reg("x9", 16 + area);
        self.e("stp x0, x1, [x9]");
        self.e("stp x2, x3, [x9, #16]");
        self.e("stp x4, x5, [x9, #32]");
        self.e("stp x6, x7, [x9, #48]");
        for i in 0..8 {
            self.e(format!("str q{}, [x9, #{}]", i, 64 + 16 * i));
        }
    }

    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, area: usize) {
        let st_off = 16 + 8 * self.va_stack;
        self.e(format!("add x9, x29, #{}", st_off));
        self.e("str x9, [x0]");
        self.off_reg("x9", 16 + area);
        self.e("add x10, x9, #64");
        self.e("str x10, [x0, #8]");
        self.e("add x10, x9, #192");
        self.e("str x10, [x0, #16]");
        let gr_offs = -((8 - self.va_gp as i32) * 8);
        let vr_offs = -((8 - self.va_fp as i32) * 16);
        self.load_imm_reg("x9", gr_offs as i64 as u64);
        self.e("str w9, [x0, #24]");
        self.load_imm_reg("x9", vr_offs as i64 as u64);
        self.e("str w9, [x0, #28]");
    }

    fn va_copy_state(&mut self, _state: usize) {
        for off in [0usize, 8, 16, 24] {
            self.e(format!("ldr x9, [x1, #{}]", off));
            self.e(format!("str x9, [x0, #{}]", off));
        }
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        let over = self.lbl();
        let done = self.lbl();
        if is_sse(ty) || matches!(ty, Type::F32) {
            self.e("ldrsw x9, [x0, #28]");
            self.e("cmp w9, #0");
            self.e(format!("b.ge {}", over));
            self.e("add w10, w9, #16");
            self.e("str w10, [x0, #28]");
            self.e("ldr x10, [x0, #16]");
            self.e("add x0, x10, x9");
            self.e(format!("b {}", done));
        } else {
            self.e("ldrsw x9, [x0, #24]");
            self.e("cmp w9, #0");
            self.e(format!("b.ge {}", over));
            self.e("add w10, w9, #8");
            self.e("str w10, [x0, #24]");
            self.e("ldr x10, [x0, #8]");
            self.e("add x0, x10, x9");
            self.e(format!("b {}", done));
        }
        self.e(format!("{}:", over));
        self.e("ldr x9, [x0]");
        self.e("add x10, x9, #8");
        self.e("str x10, [x0]");
        self.e("mov x0, x9");
        self.e(format!("{}:", done));
        self.load_ind(ty);
    }

    fn trap(&mut self) {
        self.e("brk #0");
    }

    fn imm(&mut self, v: i64) {
        self.load_imm_reg("x0", v as u64);
    }
    fn imm_bits(&mut self, v: u64) {
        self.load_imm_reg("x0", v);
    }

    fn str_addr(&mut self, label: &str) {
        self.e(format!("adrp x0, {}", label));
        self.e(format!("add x0, x0, :lo12:{}", label));
    }
    fn local_addr(&mut self, slot: usize) {
        self.off_reg("x0", 16 + slot);
    }
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        self.local_addr(slot);
        if n > 1 {
            self.e(format!("bic x0, x0, #{}", n - 1));
        }
    }
    fn global_addr(&mut self, name: &str) {
        if self.pic {
            self.e(format!("adrp x0, :got:{}", name));
            self.e(format!("ldr x0, [x0, :got_lo12:{}]", name));
        } else {
            self.e(format!("adrp x0, {}", name));
            self.e(format!("add x0, x0, :lo12:{}", name));
        }
    }
    fn func_addr(&mut self, name: &str) {
        self.global_addr(name);
    }
    fn local_load(&mut self, slot: usize) {
        self.off_reg("x1", 16 + slot);
        self.e("ldr x0, [x1]");
    }
    fn local_store(&mut self, slot: usize) {
        self.off_reg("x1", 16 + slot);
        self.e("str x0, [x1]");
    }
    fn global_load(&mut self, name: &str) {
        if self.pic {
            self.e(format!("adrp x0, :got:{}", name));
            self.e(format!("ldr x0, [x0, :got_lo12:{}]", name));
            self.e("ldr x0, [x0]");
        } else {
            self.e(format!("adrp x0, {}", name));
            self.e(format!("ldr x0, [x0, :lo12:{}]", name));
        }
    }
    fn global_store(&mut self, name: &str) {
        if self.pic {
            self.e(format!("adrp x1, :got:{}", name));
            self.e(format!("ldr x1, [x1, :got_lo12:{}]", name));
            self.e("str x0, [x1]");
        } else {
            self.e(format!("adrp x1, {}", name));
            self.e(format!("str x0, [x1, :lo12:{}]", name));
        }
    }

    fn add_const(&mut self, off: usize) {
        if off == 0 {
            return;
        }
        if off <= 4095 {
            self.e(format!("add x0, x0, #{}", off));
        } else {
            self.load_imm_reg("x1", off as u64);
            self.e("add x0, x0, x1");
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        if scale.is_power_of_two() {
            let sh = scale.trailing_zeros();
            if sh == 0 {
                self.e("add x0, x1, x0");
            } else {
                self.e(format!("add x0, x1, x0, lsl #{}", sh));
            }
        } else {
            self.load_imm_reg("x2", scale as u64);
            self.e("madd x0, x0, x2, x1");
        }
    }

    fn load_ind(&mut self, ty: &Type) {
        match ty {
            Type::I8 => self.e("ldrsb x0, [x0]"),
            Type::U8 | Type::Bool => self.e("ldrb w0, [x0]"),
            Type::I16 => self.e("ldrsh x0, [x0]"),
            Type::U16 => self.e("ldrh w0, [x0]"),
            Type::I32 => self.e("ldrsw x0, [x0]"),
            Type::U32 => self.e("ldr w0, [x0]"),
            Type::F32 => {
                // Four-byte `float` object in memory, rounded double in x0.
                self.e("ldr s0, [x0]");
                self.e("fcvt d0, s0");
                self.e("fmov x0, d0");
            }
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.load_ind(&st);
            }
            _ => self.e("ldr x0, [x0]"),
        }
    }

    fn copy_ind(&mut self, ty: &Type) {
        // x0 = dst, x1 = src
        let size = crate::ast::type_size(ty);
        self.e("mov x9, x0");
        let mut off = 0usize;
        while off < size {
            let rem = size - off;
            if rem >= 8 {
                self.e(format!("ldr x10, [x1, #{}]", off));
                self.e(format!("str x10, [x9, #{}]", off));
                off += 8;
            } else if rem >= 4 {
                self.e(format!("ldr w10, [x1, #{}]", off));
                self.e(format!("str w10, [x9, #{}]", off));
                off += 4;
            } else if rem >= 2 {
                self.e(format!("ldrh w10, [x1, #{}]", off));
                self.e(format!("strh w10, [x9, #{}]", off));
                off += 2;
            } else {
                self.e(format!("ldrb w10, [x1, #{}]", off));
                self.e(format!("strb w10, [x9, #{}]", off));
                off += 1;
            }
        }
        self.e("mov x0, x9");
    }
    fn store_ind(&mut self, ty: &Type) {
        match ty {
            Type::I8 | Type::U8 | Type::Bool => self.e("strb w1, [x0]"),
            Type::I16 | Type::U16 => self.e("strh w1, [x0]"),
            Type::I32 | Type::U32 => self.e("str w1, [x0]"),
            Type::F32 => {
                self.e("fmov d0, x1");
                self.e("fcvt s0, d0");
                self.e("str s0, [x0]");
            }
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.store_ind(&st);
            }
            _ => self.e("str x1, [x0]"),
        }
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.e("mov x2, x0");
        self.e("mov x0, x1");
        self.e("mov x1, x2");
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.e("mov x0, sp");
    }

    fn tls_addr(&mut self, name: &str) {
        // Global-dynamic model via __tls_get_addr.
        self.e(format!("adrp x0, :tls_gd:{}", name));
        self.e(format!("add x0, x0, :tls_gd_lo12:{}", name));
        self.e("bl __tls_get_addr");
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        if shift {
            // acc x0 = count, [sp] = addrA (consumed)
            self.e("mov x9, x0");
            self.e("ldr x10, [sp]");
            self.e("ldr x0, [x10]");
            self.e("ldr x1, [x10, #8]");
            self.e("mov x2, x9");
            self.e("add sp, sp, #16");
        } else {
            // acc x0 = addrB (temp at [sp]), addrA slot below it at
            // [sp, #16] (both consumed).
            self.e("mov x9, x0");
            self.e("ldr x10, [sp, #16]");
            self.e("ldr x0, [x10]");
            self.e("ldr x1, [x10, #8]");
            self.e("ldr x2, [x9]");
            self.e("ldr x3, [x9, #8]");
            self.e("add sp, sp, #32");
        }
        self.e(format!("bl {}", super::i128_helper_label(name)));
        // Packed result layout (hi at +8), matching cx_load_part offsets;
        // the padding slot above keeps the 2-slot stack accounting.
        self.e("str xzr, [sp, #-16]!");
        self.e("str x0, [sp, #-16]!");
        self.e("str x1, [sp, #8]");
        self.e("mov x0, sp");
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.e("fmov d0, x0");
        self.e(format!(
            "bl {}",
            if signed {
                ".Lcrc_fixdfti"
            } else {
                ".Lcrc_fixunsdfti"
            }
        ));
        self.e("str xzr, [sp, #-16]!");
        self.e("str x0, [sp, #-16]!");
        self.e("str x1, [sp, #8]");
        self.e("mov x0, sp");
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.e("ldr x1, [x0, #8]");
        self.e("ldr x0, [x0]");
        self.e(format!(
            "bl {}",
            if signed {
                ".Lcrc_floattidf"
            } else {
                ".Lcrc_floatuntidf"
            }
        ));
        self.e("fmov x0, d0");
    }

    fn atomic_load(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            8 => self.e("ldar x0, [x0]"),
            4 => self.e("ldar w0, [x0]"),
            2 => self.e("ldarh w0, [x0]"),
            1 => self.e("ldarb w0, [x0]"),
            n => panic!("atomic load of {}-byte type is not supported", n),
        }
    }

    fn atomic_store(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            8 => self.e("stlr x1, [x0]"),
            4 => self.e("stlr w1, [x0]"),
            2 => self.e("stlrh w1, [x0]"),
            1 => self.e("stlrb w1, [x0]"),
            n => panic!("atomic store of {}-byte type is not supported", n),
        }
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        let (ld, st, r) = match crate::ast::type_size(ty) {
            8 => ("ldaxr x2, [x0]", "stlxr w3, x1, [x0]", "x2"),
            4 => ("ldaxr w2, [x0]", "stlxr w3, w1, [x0]", "w2"),
            2 => ("ldaxrh w2, [x0]", "stlxrh w3, w1, [x0]", "w2"),
            1 => ("ldaxrb w2, [x0]", "stlxrb w3, w1, [x0]", "w2"),
            n => panic!("atomic exchange of {}-byte type is not supported", n),
        };
        let _ = r;
        self.e("1:");
        self.e(ld);
        self.e(st);
        self.e("cbnz w3, 1b");
        self.e("mov x0, x2");
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let (ld, st, alu) = match crate::ast::type_size(ty) {
            8 => (
                "ldaxr x2, [x0]",
                "stlxr w3, x4, [x0]",
                match op {
                    BinOp::Add => "add x4, x2, x1",
                    BinOp::Sub => "sub x4, x2, x1",
                    BinOp::BitAnd => "and x4, x2, x1",
                    BinOp::BitOr => "orr x4, x2, x1",
                    BinOp::BitXor => "eor x4, x2, x1",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            4 => (
                "ldaxr w2, [x0]",
                "stlxr w3, w4, [x0]",
                match op {
                    BinOp::Add => "add w4, w2, w1",
                    BinOp::Sub => "sub w4, w2, w1",
                    BinOp::BitAnd => "and w4, w2, w1",
                    BinOp::BitOr => "orr w4, w2, w1",
                    BinOp::BitXor => "eor w4, w2, w1",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            2 => (
                "ldaxrh w2, [x0]",
                "stlxrh w3, w4, [x0]",
                match op {
                    BinOp::Add => "add w4, w2, w1",
                    BinOp::Sub => "sub w4, w2, w1",
                    BinOp::BitAnd => "and w4, w2, w1",
                    BinOp::BitOr => "orr w4, w2, w1",
                    BinOp::BitXor => "eor w4, w2, w1",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            1 => (
                "ldaxrb w2, [x0]",
                "stlxrb w3, w4, [x0]",
                match op {
                    BinOp::Add => "add w4, w2, w1",
                    BinOp::Sub => "sub w4, w2, w1",
                    BinOp::BitAnd => "and w4, w2, w1",
                    BinOp::BitOr => "orr w4, w2, w1",
                    BinOp::BitXor => "eor w4, w2, w1",
                    _ => panic!("atomic fetch-op {:?} is not supported", op),
                },
            ),
            n => panic!("atomic fetch-op of {}-byte type is not supported", n),
        };
        self.e("1:");
        self.e(ld);
        self.e(alu);
        self.e(st);
        self.e("cbnz w3, 1b");
        self.e("mov x0, x2");
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let (ld_exp, ld_cur, st_cur, st_exp, cur, exp) = match crate::ast::type_size(ty) {
            8 => (
                "ldr x3, [x2]",
                "ldaxr x4, [x0]",
                "stlxr w5, x1, [x0]",
                "str x4, [x2]",
                "x4",
                "x3",
            ),
            4 => (
                "ldr w3, [x2]",
                "ldaxr w4, [x0]",
                "stlxr w5, w1, [x0]",
                "str w4, [x2]",
                "w4",
                "w3",
            ),
            2 => (
                "ldrh w3, [x2]",
                "ldaxrh w4, [x0]",
                "stlxrh w5, w1, [x0]",
                "strh w4, [x2]",
                "w4",
                "w3",
            ),
            1 => (
                "ldrb w3, [x2]",
                "ldaxrb w4, [x0]",
                "stlxrb w5, w1, [x0]",
                "strb w4, [x2]",
                "w4",
                "w3",
            ),
            n => panic!(
                "atomic compare-exchange of {}-byte type is not supported",
                n
            ),
        };
        self.e("ldr x2, [sp]");
        self.e(ld_exp);
        self.e("1:");
        self.e(ld_cur);
        self.e(format!("cmp {}, {}", cur, exp));
        self.e("b.ne 2f");
        self.e(st_cur);
        self.e("cbnz w5, 1b");
        self.e("mov x0, #1");
        self.e("b 3f");
        self.e("2:");
        self.e(st_exp);
        self.e("mov x0, #0");
        self.e("3:");
    }

    fn push(&mut self) {
        self.e("str x0, [sp, #-16]!");
    }
    fn pop_second(&mut self) {
        self.e("ldr x1, [sp], #16");
    }
    fn drop_slots(&mut self, n: usize) {
        self.add_sp(16 * n);
    }
    fn peek(&mut self) {
        self.e("ldr x0, [sp]");
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("fmov d0, x0");
            self.e("fmov d1, x1");
            let ins = match op {
                BinOp::Add => "fadd d0, d1, d0",
                BinOp::Sub => "fsub d0, d1, d0",
                BinOp::Mul => "fmul d0, d1, d0",
                BinOp::Div | BinOp::Mod => "fdiv d0, d1, d0",
                _ => "fadd d0, d1, d0",
            };
            self.e(ins);
            self.e("fmov x0, d0");
            return;
        }
        let code = self.arith(op, ty);
        for line in code.split('\n') {
            self.e(line.trim().trim_start_matches("    ").to_string());
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("fmov d0, x0");
            self.e("fmov d1, x1");
            self.e("fcmp d1, d0");
            let c = match op {
                BinOp::Eq => "eq",
                BinOp::Ne => "ne",
                BinOp::Lt => "lt",
                BinOp::Le => "le",
                BinOp::Gt => "gt",
                BinOp::Ge => "ge",
                _ => "eq",
            };
            self.e(format!("cset x0, {}", c));
        } else {
            self.e("cmp x1, x0");
            let signed = is_signed_ty(ty);
            let c = match op {
                BinOp::Eq => "eq",
                BinOp::Ne => "ne",
                BinOp::Lt => {
                    if signed {
                        "lt"
                    } else {
                        "lo"
                    }
                }
                BinOp::Le => {
                    if signed {
                        "le"
                    } else {
                        "ls"
                    }
                }
                BinOp::Gt => {
                    if signed {
                        "gt"
                    } else {
                        "hi"
                    }
                }
                BinOp::Ge => {
                    if signed {
                        "ge"
                    } else {
                        "hs"
                    }
                }
                _ => "eq",
            };
            self.e(format!("cset x0, {}", c));
        }
    }

    fn neg(&mut self, ty: &Type) {
        if is_double_ty(ty) {
            self.e("fmov d0, x0");
            self.e("fneg d0, d0");
            self.e("fmov x0, d0");
        } else {
            self.e("neg x0, x0");
        }
    }

    fn logical_not(&mut self) {
        self.e("cmp x0, #0");
        self.e("cset x0, eq");
    }
    fn bit_not(&mut self) {
        self.e("mvn x0, x0");
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        self.e("mov x2, x0");
        if is_sse(ty) {
            self.e("ldr x3, [x2]");
            self.e("fmov d0, x3");
            self.e("fmov d1, #1.0");
            self.e(if inc {
                "fadd d0, d0, d1"
            } else {
                "fsub d0, d0, d1"
            });
            self.e("fmov x4, d0");
            self.e("str x4, [x2]");
            self.e(format!("mov x0, {}", if pre { "x4" } else { "x3" }));
            return;
        }
        self.e("ldr x3, [x2]");
        let step = pointed_size(ty);
        self.e(format!(
            "{} x4, x3, #{}",
            if inc { "add" } else { "sub" },
            step
        ));
        self.e("str x4, [x2]");
        self.e(format!("mov x0, {}", if pre { "x4" } else { "x3" }));
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        if matches!(op, AssignOp::Set) {
            self.store_ind(ty);
            self.e("mov x0, x1");
            return;
        }
        if is_double_ty(ty) {
            self.e("ldr x2, [x0]");
            self.e("fmov d2, x2");
            self.e("fmov d1, x1");
            let ins = match op {
                AssignOp::Add => "fadd d2, d2, d1",
                AssignOp::Sub => "fsub d2, d2, d1",
                AssignOp::Mul => "fmul d2, d2, d1",
                AssignOp::Div => "fdiv d2, d2, d1",
                _ => "fadd d2, d2, d1",
            };
            self.e(ins);
            self.e("fmov x2, d2");
            self.e("str x2, [x0]");
            self.e("mov x0, x2");
            return;
        }
        let signed = is_signed_ty(ty);
        self.e("ldr x2, [x0]");
        let line = match op {
            AssignOp::Add => "add x2, x2, x1".to_string(),
            AssignOp::Sub => "sub x2, x2, x1".to_string(),
            AssignOp::Mul => "mul x2, x2, x1".to_string(),
            AssignOp::Div => format!("{} x2, x2, x1", if signed { "sdiv" } else { "udiv" }),
            AssignOp::Mod => {
                self.e(format!(
                    "{} x3, x2, x1",
                    if signed { "sdiv" } else { "udiv" }
                ));
                "msub x2, x3, x1, x2".to_string()
            }
            AssignOp::BitAnd => "and x2, x2, x1".to_string(),
            AssignOp::BitOr => "orr x2, x2, x1".to_string(),
            AssignOp::BitXor => "eor x2, x2, x1".to_string(),
            AssignOp::Shl => "lsl x2, x2, x1".to_string(),
            AssignOp::Shr => format!("{} x2, x2, x1", if signed { "asr" } else { "lsr" }),
            AssignOp::Set => unreachable!(),
        };
        self.e(line);
        self.e("str x2, [x0]");
        self.e("mov x0, x2");
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let from_d = is_double_ty(from);
        let to_d = is_double_ty(to);
        match (from_d, to_d) {
            (true, false) => {
                self.e("fmov d0, x0");
                self.e("fcvtzs x0, d0");
            }
            (true, true) => {}
            (false, true) => {
                self.e("scvtf d0, x0");
                self.e("fmov x0, d0");
            }
            (false, false) => match to {
                Type::I8 => self.e("sxtb x0, w0"),
                Type::U8 => self.e("uxtb w0, w0"),
                Type::I16 => self.e("sxth x0, w0"),
                Type::U16 => self.e("uxth w0, w0"),
                Type::I32 => self.e("sxtw x0, w0"),
                Type::U32 => self.e("mov w0, w0"),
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
        self.e("br x0");
    }
    fn jump_if_zero(&mut self, l: &str) {
        self.e(format!("cbz x0, {}", l));
    }
    fn jump_if_nonzero(&mut self, l: &str) {
        self.e(format!("cbnz x0, {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], _sp_off: usize, _varargs: bool, _indirect: bool) -> usize {
        let r = reserved(args);
        if r > 0 {
            if r <= 4095 {
                self.e(format!("sub sp, sp, #{}", r));
            } else {
                self.load_imm_reg("x9", r as u64);
                self.e("sub sp, sp, x9");
            }
        }
        r
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let p = plan(args);
        let n = args.len();
        for i in 0..n {
            let src = 16 * (n - 1 - i);
            if let Some(k) = p.dbl[i] {
                if matches!(args[i].ty, Type::Decimal128) || matches!(args[i].ty, Type::Vector(..))
                {
                    self.e(format!("ldr q{}, [sp, #{}]", k, src));
                } else {
                    self.e(format!("ldr d{}, [sp, #{}]", k, src));
                }
            } else if let Some(k) = p.int[i] {
                self.e(format!("ldr x{}, [sp, #{}]", k, src));
            } else if let Some(j) = p.stack[i] {
                self.e(format!("ldr x9, [sp, #{}]", src));
                self.e(format!("str x9, [sp, #{}]", 16 * n + 8 * j));
            }
        }
        if n > 0 {
            self.add_sp(16 * n);
        }
        self.e(format!("bl {}", name));
        let r = reserved(args);
        self.add_sp(r);
    }

    fn call_indirect(&mut self, args: &[Arg], _varargs: bool) {
        let p = plan(args);
        let n = args.len();
        for i in 0..n {
            let src = 16 * (n - 1 - i);
            if let Some(k) = p.dbl[i] {
                if matches!(args[i].ty, Type::Decimal128) || matches!(args[i].ty, Type::Vector(..))
                {
                    self.e(format!("ldr q{}, [sp, #{}]", k, src));
                } else {
                    self.e(format!("ldr d{}, [sp, #{}]", k, src));
                }
            } else if let Some(k) = p.int[i] {
                self.e(format!("ldr x{}, [sp, #{}]", k, src));
            } else if let Some(j) = p.stack[i] {
                self.e(format!("ldr x9, [sp, #{}]", src));
                self.e(format!("str x9, [sp, #{}]", 16 * n + 8 * j));
            }
        }
        if n > 0 {
            self.add_sp(16 * n);
        }
        let r = reserved(args);
        self.e(format!("ldr x9, [sp, #{}]", r));
        self.e("blr x9");
        self.add_sp(r + 16);
    }

    fn after_call(&mut self, ret: &Type) {
        if matches!(ret, Type::Vector(..)) {
            // Result already in q0.
            return;
        }
        if matches!(ret, Type::Decimal128) {
            self.e("sub sp, sp, #32");
            self.e("str q0, [sp]");
            self.e("mov x0, sp");
            return;
        }
        if matches!(ret, Type::Decimal64) {
            self.e("fmov x0, d0");
            return;
        }
        if matches!(ret, Type::Decimal32) {
            self.e("fmov w0, s0");
            return;
        }
        if matches!(ret, Type::I128 | Type::U128) {
            // Packed result layout (hi at +8); padding slot keeps accounting.
            self.e("str xzr, [sp, #-16]!");
            self.e("str x0, [sp, #-16]!");
            self.e("str x1, [sp, #8]");
            self.e("mov x0, sp");
            return;
        }
        if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("sub sp, sp, #16");
                    self.e("str d0, [sp]");
                    self.e("str d1, [sp, #8]");
                }
                Type::F32 => {
                    self.e("sub sp, sp, #16");
                    self.e("str s0, [sp]");
                    self.e("str s1, [sp, #4]");
                }
                Type::F80 => {
                    // Double approximation in 16-byte part slots: value in
                    // the low half of each part.
                    self.e("sub sp, sp, #32");
                    self.e("str d0, [sp]");
                    self.e("str d1, [sp, #16]");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
            self.e("mov x0, sp");
            return;
        }
        if is_sse(ret) {
            self.e("fmov x0, d0");
        } else if matches!(ret, Type::F32) {
            self.e("fcvt d0, s0");
            self.e("fmov x0, d0");
        }
    }

    fn ret(&mut self, ret: &Type) {
        if matches!(ret, Type::Struct { .. }) {
            let lanes = crate::ast::type_size(ret).div_ceil(8);
            let (mut dc, mut ic) = (0usize, 0usize);
            // Reverse order: an integer lane may load into x0 (the base).
            let mut float_lanes: Vec<bool> = vec![];
            for k in 0..lanes {
                float_lanes.push(crate::ast::chunk_float_ty(ret, k).is_some());
            }
            for k in (0..lanes).rev() {
                if float_lanes[k] {
                    // d-register index = number of float lanes before k
                    let di = float_lanes[..k].iter().filter(|x| **x).count();
                    let _ = dc;
                    self.e(format!("ldr d{}, [x0, #{}]", di, 8 * k));
                    dc += 1;
                } else {
                    let ii = float_lanes[..k].iter().filter(|x| !**x).count();
                    let _ = ic;
                    self.e(format!("ldr x{}, [x0, #{}]", ii, 8 * k));
                    ic += 1;
                }
            }
        } else if matches!(ret, Type::I128 | Type::U128) {
            self.e("ldr x1, [x0, #8]");
            self.e("ldr x0, [x0]");
        } else if matches!(ret, Type::Vector(..)) {
            // Value already in q0.
        } else if matches!(ret, Type::Decimal128) {
            self.e("ldr q0, [x0]");
        } else if matches!(ret, Type::Decimal64) {
            self.e("fmov d0, x0");
        } else if matches!(ret, Type::Decimal32) {
            self.e("fmov s0, w0");
        } else if let Type::Complex(el) = ret {
            match el.as_ref() {
                Type::F64 => {
                    self.e("ldr d1, [x0, #8]");
                    self.e("ldr d0, [x0]");
                }
                Type::F32 => {
                    self.e("ldr s1, [x0, #4]");
                    self.e("ldr s0, [x0]");
                }
                Type::F80 => {
                    self.e("ldr d1, [x0, #16]");
                    self.e("ldr d0, [x0]");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
        } else if is_sse(ret) {
            self.e("fmov d0, x0");
        } else if matches!(ret, Type::F32) {
            self.e("fmov d0, x0");
            self.e("fcvt s0, d0");
        }
        if !self.frameless {
            self.restore_callee_regs();
            self.e("mov sp, x29");
            self.e("ldp x29, x30, [sp], #16");
        }
        self.e("ret");
    }
    fn alloca(&mut self) {
        self.e("add x0, x0, #15");
        self.e("and x0, x0, #-16");
        self.e("sub sp, sp, x0");
        self.e("mov x0, sp");
    }
    fn stack_restore(&mut self) {
        self.e("mov sp, x0");
    }

    fn f32_round(&mut self) {
        self.e("fmov d0, x0");
        self.e("fcvt s0, d0");
        self.e("fcvt d0, s0");
        self.e("fmov x0, d0");
    }

    fn bool_normalize(&mut self) {
        self.e("cmp x0, xzr");
        self.e("cset x0, ne");
    }
}
