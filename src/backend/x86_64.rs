// src/backend/x86_64.rs - x86-64 System V backend (AT&T syntax)
use super::{is_sse, Arg, Backend};
use crate::ast::*;

const REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

struct Plan {
    int: Vec<Option<usize>>,
    sse: Vec<Option<usize>>,
    stack: Vec<Option<usize>>,
    nstack: usize,
    ic: usize,
    sc: usize,
}

fn plan(args: &[Arg]) -> Plan {
    let n = args.len();
    let mut p = Plan {
        int: vec![None; n],
        sse: vec![None; n],
        stack: vec![None; n],
        nstack: 0,
        ic: 0,
        sc: 0,
    };
    let (mut ic, mut sc, mut st) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < n {
        if args[i].mem {
            p.stack[i] = Some(st);
            st += 1;
            i += 1;
            continue;
        }
        if args[i].group != 0 {
            // One by-value aggregate: SysV requires all its eightbytes to go
            // in registers or, if they do not all fit, all of them on the
            // stack (never split across register and stack).
            let g = args[i].group;
            let mut j = i;
            let (mut ni, mut ns) = (0usize, 0usize);
            while j < n && args[j].group == g {
                if is_sse(&args[j].ty) || matches!(args[j].ty, Type::F32) {
                    ns += 1;
                } else {
                    ni += 1;
                }
                j += 1;
            }
            if ic + ni <= 6 && sc + ns <= 8 {
                for k in i..j {
                    if is_sse(&args[k].ty) || matches!(args[k].ty, Type::F32) {
                        p.sse[k] = Some(sc);
                        sc += 1;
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
            if sc < 8 {
                p.sse[i] = Some(sc);
                sc += 1;
            } else {
                p.stack[i] = Some(st);
                st += 1;
            }
        } else if ic < 6 {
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
    p.sc = sc;
    p
}

pub struct X86_64 {
    pub asm: Vec<String>,
    /// Position-independent code: address globals through the GOT.
    pub pic: bool,
    frame: usize,
    nregs: usize,
    nfregs: usize,
    va_seq: u32,
    seq: usize,
    reserved_stack: Vec<usize>,
    reg_param_plan: Vec<(usize, Option<usize>, Option<usize>)>,
    nconst_regs: usize,
    no_frame: bool,
    va_gp: u32,
    va_fp: u32,
    va_stack: usize,
}

const CREGS: [&str; 4] = ["%r12", "%r13", "%r14", "%r15"];
const FREGS: [&str; 4] = ["%xmm8", "%xmm9", "%xmm10", "%xmm11"];

/// Truncate `%rdx` to a `_BitInt(N)` value (sign-extend when signed).
fn truncate_rdx(b: &mut X86_64, ty: &Type) {
    if let Type::BitInt(bits, signed) = ty {
        let n = (*bits).min(64) as u32;
        if n > 0 && n < 64 {
            if *signed {
                let sh = 64 - n;
                b.e(format!("shlq ${}, %rdx", sh));
                b.e(format!("sarq ${}, %rdx", sh));
            } else {
                let mask = (1u64 << n) - 1;
                b.e(format!("movabsq ${}, %r11", mask));
                b.e("andq %r11, %rdx");
            }
        }
    }
}

impl X86_64 {
    pub fn new() -> Self {
        Self::with_pic(false)
    }

    pub fn with_pic(pic: bool) -> Self {
        X86_64 {
            asm: vec![],
            pic,
            frame: 0,
            nregs: 0,
            nfregs: 0,
            va_seq: 0,
            seq: 0,
            reserved_stack: Vec::new(),
            reg_param_plan: Vec::new(),
            nconst_regs: 0,
            no_frame: false,
            va_gp: 0,
            va_fp: 0,
            va_stack: 0,
        }
    }
    fn e(&mut self, s: impl Into<String>) {
        self.asm.push(s.into());
    }

    /// Post-pass peephole optimiser. All patterns are local and
    /// side-effect free, so a few fixed-point iterations are enough.
    fn peephole(&mut self) {
        for _ in 0..4 {
            let src = std::mem::take(&mut self.asm);
            let mut out: Vec<String> = Vec::with_capacity(src.len());
            let mut i = 0;
            let mut changed = false;
            while i < src.len() {
                let l = &src[i];

                // Duplicate consecutive sign-extension: second is a no-op.
                if (l.starts_with("movslq %")
                    || l.starts_with("movsbq %")
                    || l.starts_with("movswq %"))
                    && i + 1 < src.len()
                    && src[i + 1] == *l
                {
                    out.push(l.clone());
                    i += 2;
                    changed = true;
                    continue;
                }
                // Self-move: movq %rX, %rX
                if let Some((a, b)) = l.strip_prefix("movq ").and_then(|s| s.split_once(", ")) {
                    if a == b && a.starts_with('%') {
                        i += 1;
                        changed = true;
                        continue;
                    }
                }

                // movq A, %rcx; movq $C, %rax; xchgq; sarq/shrq %cl, %rax
                if i + 3 < src.len() && src[i + 2] == "xchgq %rax, %rcx" {
                    if let Some(a) = src[i]
                        .strip_prefix("movq ")
                        .and_then(|s| s.strip_suffix(", %rcx"))
                    {
                        if let Some(c) = src[i + 1]
                            .strip_prefix("movq $")
                            .and_then(|s| s.strip_suffix(", %rax"))
                        {
                            if let Ok(n) = c.parse::<u32>() {
                                if n < 64
                                    && (src[i + 3] == "sarq %cl, %rax"
                                        || src[i + 3] == "shrq %cl, %rax")
                                {
                                    out.push(format!("movq {}, %rax", a));
                                    out.push(format!("{} ${}, %rax", &src[i + 3][..4], n));
                                    i += 4;
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                }

                // NOTE: imulq $2^n -> shlq is NOT done: flags differ
                // (imul CF/OF on overflow vs shl CF=last bit out).

                // movq %xmmN, %rcx; movq %rcx, %xmm0 -> movq %xmmN, %xmm0
                if i + 1 < src.len() && src[i + 1] == "movq %rcx, %xmm0" {
                    if let Some(srcxmm) = l
                        .strip_prefix("movq ")
                        .and_then(|s| s.strip_suffix(", %rcx"))
                    {
                        if srcxmm.starts_with("%xmm") {
                            out.push(format!("movq {}, %xmm0", srcxmm));
                            i += 2;
                            changed = true;
                            continue;
                        }
                    }
                }
                // movq %xmm0, %rcx; movq %rcx, %xmm0 -> nothing (xmm0 unchanged)
                if l == "movq %xmm0, %rcx" && i + 1 < src.len() && src[i + 1] == "movq %rcx, %xmm0"
                {
                    i += 2;
                    changed = true;
                    continue;
                }

                // movq %xmm0, %REG ... movq %REG, %xmm0  (xmm0 unchanged)
                if let Some(reg) = l.strip_prefix("movq %xmm0, ") {
                    if reg.starts_with('%') && !reg.starts_with("%xmm") {
                        let mut j = i + 1;
                        let mut ok = true;
                        while j < src.len() && j < i + 8 {
                            if src[j] == format!("movq {}, %xmm0", reg) {
                                break;
                            }
                            // A label may be the target of a jump that skips
                            // `movq %xmm0, reg`, so the pair is only
                            // equivalent on the fallthrough path.
                            if src[j].contains("%xmm0")
                                || src[j].contains(reg)
                                || reg_partials(reg).iter().any(|pr| src[j].contains(pr))
                                || src[j].starts_with("call")
                                || src[j].ends_with(':')
                            {
                                ok = false;
                                break;
                            }
                            j += 1;
                        }
                        if ok
                            && j < src.len()
                            && j < i + 8
                            && src[j] == format!("movq {}, %xmm0", reg)
                        {
                            for s in &src[i..j] {
                                out.push(s.clone());
                            }
                            i = j + 1;
                            changed = true;
                            continue;
                        }
                    }
                }

                // movq A, %rcx; movq B, %rax; cmpq %rax, %rcx
                if i + 2 < src.len() && src[i + 2] == "cmpq %rax, %rcx" {
                    if let Some(a) = src[i]
                        .strip_prefix("movq ")
                        .and_then(|s| s.strip_suffix(", %rcx"))
                    {
                        if let Some(b) = src[i + 1]
                            .strip_prefix("movq ")
                            .and_then(|s| s.strip_suffix(", %rax"))
                        {
                            let a_mem = a.contains('(');
                            let b_mem = b.contains('(');
                            if !a.starts_with('$') && !(a_mem && b_mem) && !b.contains("%rcx") {
                                out.push(format!("cmpq {}, {}", b, a));
                                i += 3;
                                changed = true;
                                continue;
                            }
                        }
                    }
                }

                // cmpq / setcc / movzbq / testq / je|jne  ->  cmpq / jcc
                if l.starts_with("cmpq ") && i + 4 < src.len() {
                    if let Some(cc) = src[i + 1]
                        .strip_prefix("set")
                        .and_then(|s| s.strip_suffix(" %al"))
                    {
                        if src[i + 2] == "movzbq %al, %rax" && src[i + 3] == "testq %rax, %rax" {
                            let j = &src[i + 4];
                            if let Some(lbl) = j.strip_prefix("je ") {
                                if let Some(inv) = inv_cc(cc) {
                                    out.push(l.clone());
                                    out.push(format!("j{} {}", inv, lbl));
                                    i += 5;
                                    changed = true;
                                    continue;
                                }
                            } else if let Some(lbl) = j.strip_prefix("jne ") {
                                out.push(l.clone());
                                out.push(format!("j{} {}", cc, lbl));
                                i += 5;
                                changed = true;
                                continue;
                            }
                        }
                    }
                }

                // testq / sete / movzbq / testq / je|jne  (logical not)
                if l == "testq %rax, %rax"
                    && i + 4 < src.len()
                    && src[i + 1] == "sete %al"
                    && src[i + 2] == "movzbq %al, %rax"
                    && src[i + 3] == "testq %rax, %rax"
                {
                    let j = &src[i + 4];
                    if let Some(lbl) = j.strip_prefix("je ") {
                        out.push(l.clone());
                        out.push(format!("jne {}", lbl));
                        i += 5;
                        changed = true;
                        continue;
                    }
                    if let Some(lbl) = j.strip_prefix("jne ") {
                        out.push(l.clone());
                        out.push(format!("je {}", lbl));
                        i += 5;
                        changed = true;
                        continue;
                    }
                }

                // NOTE: movq $0,%rax -> xorl is NOT done: xorl sets flags.

                // pushq %rax; movq 0(%rsp), %reg; addq $8, %rsp
                if l == "pushq %rax" && i + 2 < src.len() {
                    if let Some(reg) = src[i + 1].strip_prefix("movq 0(%rsp), ") {
                        if src[i + 2] == "addq $8, %rsp"
                            && reg.starts_with('%')
                            && !matches!(reg, "%rax" | "%rsp")
                        {
                            out.push(format!("movq %rax, {}", reg));
                            i += 3;
                            changed = true;
                            continue;
                        }
                    }
                }

                // pushq %rax; popq %rcx
                if l == "pushq %rax" && i + 1 < src.len() && src[i + 1] == "popq %rcx" {
                    out.push("movq %rax, %rcx".into());
                    i += 2;
                    changed = true;
                    continue;
                }

                // movq %rA, %rax; pushq %rax; <seq>; popq %rcx;
                // addq %rcx, %rax; movq %rax, %rA
                //   -> <seq>; addq %rax, %rA; movq %rA, %rax
                if let Some(dst) = l
                    .strip_prefix("movq %")
                    .and_then(|s| s.strip_suffix(", %rax"))
                    .filter(|d| ["r12", "r13", "r14", "r15"].contains(d))
                {
                    if i + 1 < src.len() && src[i + 1] == "pushq %rax" {
                        let mut j = i + 2;
                        let mut ok = true;
                        while j < src.len() && j < i + 12 && src[j] != "popq %rcx" {
                            let s = &src[j];
                            if s.contains(&format!("%{}", dst))
                                || reads_reg(s, "%rax")
                                || reads_reg(s, "%eax")
                                || s.contains("%rsp")
                                || s.contains("%esp")
                                || s.starts_with("call")
                                || s.starts_with('j')
                                || s.ends_with(':')
                                || s.starts_with("ret")
                            {
                                ok = false;
                                break;
                            }
                            j += 1;
                        }
                        if ok && j + 2 < src.len() && src[j] == "popq %rcx" {
                            let op = match src[j + 1].as_str() {
                                "addq %rcx, %rax" => Some("addq"),
                                "xorq %rcx, %rax" => Some("xorq"),
                                "orq %rcx, %rax" => Some("orq"),
                                "andq %rcx, %rax" => Some("andq"),
                                _ => None,
                            };
                            if let Some(op) = op {
                                if src[j + 2] == format!("movq %rax, %{}", dst) {
                                    for s in &src[i + 2..j] {
                                        out.push(s.clone());
                                    }
                                    out.push(format!("{} %rax, %{}", op, dst));
                                    out.push(format!("movq %{}, %rax", dst));
                                    i = j + 3;
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                }

                // mov SRC, %rax; pushq %rax; <pure rax seq>; popq %rcx
                // -> mov SRC, %rcx; <pure rax seq>
                if let Some((op, a)) = split_mov(l).filter(|(_, a)| !a.contains("%rax")) {
                    if i + 1 < src.len() && src[i + 1] == "pushq %rax" {
                        let mut j = i + 2;
                        let mut ok = true;
                        while j < src.len() && j < i + 8 && src[j] != "popq %rcx" {
                            let s = &src[j];
                            if s.contains("%rcx")
                                || s.contains("%ecx")
                                || s.contains("%cx")
                                || s.contains("%cl")
                                || s.contains("%rsp")
                                || s.contains("%esp")
                                || s.starts_with("call")
                                || s.starts_with("push")
                                || s.starts_with("pop")
                                || s.starts_with('j')
                                || s.ends_with(':')
                                || s.starts_with("ret")
                            {
                                ok = false;
                                break;
                            }
                            j += 1;
                        }
                        if ok
                            && j > i + 2
                            && j < src.len()
                            && src[j] == "popq %rcx"
                            && src[j - 1].contains("%rax")
                        {
                            out.push(format!("{} {}, %rcx", op, a));
                            for s in &src[i + 2..j] {
                                out.push(s.clone());
                            }
                            i = j + 1;
                            changed = true;
                            continue;
                        }
                    }
                }

                // store X; load X back into the same register
                if i + 1 < src.len() && l.starts_with("movq ") {
                    if let Some((reg, dst)) = l[5..].split_once(", ") {
                        if (dst.contains("%rsp") || dst.contains("%rbp"))
                            && src[i + 1] == format!("movq {}, {}", dst, reg)
                        {
                            out.push(l.clone());
                            i += 2;
                            changed = true;
                            continue;
                        }
                    }
                }

                out.push(l.clone());
                i += 1;
            }
            self.asm = out;
            if !changed {
                break;
            }
        }
    }
}

impl Default for X86_64 {
    fn default() -> Self {
        Self::new()
    }
}

// Sub-register names aliasing the same physical register (for peephole
// guards: a write to %eax/%ax/%al/%ah clobbers %rax).
fn reg_partials(reg: &str) -> Vec<&'static str> {
    match reg {
        "%rax" => vec!["%eax", "%ax", "%al", "%ah"],
        "%rbx" => vec!["%ebx", "%bx", "%bl", "%bh"],
        "%rcx" => vec!["%ecx", "%cx", "%cl", "%ch"],
        "%rdx" => vec!["%edx", "%dx", "%dl", "%dh"],
        "%rsi" => vec!["%esi", "%si", "%sil"],
        "%rdi" => vec!["%edi", "%di", "%dil"],
        "%rbp" => vec!["%ebp", "%bp", "%bpl"],
        "%rsp" => vec!["%esp", "%sp", "%spl"],
        "%r8" => vec!["%r8d", "%r8w", "%r8b"],
        "%r9" => vec!["%r9d", "%r9w", "%r9b"],
        "%r10" => vec!["%r10d", "%r10w", "%r10b"],
        "%r11" => vec!["%r11d", "%r11w", "%r11b"],
        "%r12" => vec!["%r12d", "%r12w", "%r12b"],
        "%r13" => vec!["%r13d", "%r13w", "%r13b"],
        "%r14" => vec!["%r14d", "%r14w", "%r14b"],
        "%r15" => vec!["%r15d", "%r15w", "%r15b"],
        _ => Vec::new(),
    }
}

// True if `s` (one asm line) reads register `reg` as a source operand.
// Conservative: any occurrence counts except a sole trailing destination
// (the final ", <reg>" in two-operand AT&T form) and partial-register
// spellings handled by the caller explicitly.
fn reads_reg(s: &str, reg: &str) -> bool {
    if let Some(rest) = s.rsplit_once(", ").filter(|(_, d)| *d == reg) {
        rest.0.contains(reg)
    } else {
        s.contains(reg)
    }
}

fn split_mov(line: &str) -> Option<(&'static str, &str)> {
    for op in ["movq", "movabsq", "leaq"] {
        if let Some(rest) = line.strip_prefix(op) {
            if let Some(src) = rest
                .strip_prefix(' ')
                .and_then(|r| r.strip_suffix(", %rax"))
            {
                return Some((op, src));
            }
        }
    }
    None
}

fn inv_cc(cc: &str) -> Option<&'static str> {
    Some(match cc {
        "e" => "ne",
        "ne" => "e",
        "l" => "ge",
        "ge" => "l",
        "le" => "g",
        "g" => "le",
        "b" => "ae",
        "ae" => "b",
        "be" => "a",
        "a" => "be",
        "s" => "ns",
        "ns" => "s",
        "p" => "np",
        "np" => "p",
        _ => return None,
    })
}

impl X86_64 {
    fn append_i128_helpers(&mut self) {
        self.emit_i128_mul();
        self.emit_i128_divmod("__crc_udivmod128", false);
        self.e(".type __crc_udivmod128, @function");
        self.e(".size __crc_udivmod128, .-__crc_udivmod128");
        self.emit_i128_divmod("__crc_sdivmod128", true);
        self.e(".type __crc_sdivmod128, @function");
        self.e(".size __crc_sdivmod128, .-__crc_sdivmod128");
        self.e(".type __crc_udiv128, @function");
        self.e("__crc_udiv128:");
        self.e("jmp __crc_udivmod128");
        self.e(".size __crc_udiv128, .-__crc_udiv128");
        self.e(".type __crc_umod128, @function");
        self.e("__crc_umod128:");
        self.e("subq $8, %rsp");
        self.e("call __crc_udivmod128");
        self.e("addq $8, %rsp");
        self.e("movq %r8, %rax");
        self.e("movq %r9, %rdx");
        self.e("ret");
        self.e(".size __crc_umod128, .-__crc_umod128");
        self.e(".type __crc_sdiv128, @function");
        self.e("__crc_sdiv128:");
        self.e("jmp __crc_sdivmod128");
        self.e(".size __crc_sdiv128, .-__crc_sdiv128");
        self.e(".type __crc_smod128, @function");
        self.e("__crc_smod128:");
        self.e("subq $8, %rsp");
        self.e("call __crc_sdivmod128");
        self.e("addq $8, %rsp");
        self.e("movq %r8, %rax");
        self.e("movq %r9, %rdx");
        self.e("ret");
        self.e(".size __crc_smod128, .-__crc_smod128");
        for (lbl, kind) in [
            ("__crc_ashl128", 0),
            ("__crc_lshr128", 1),
            ("__crc_ashr128", 2),
        ] {
            self.emit_i128_shift(lbl, kind);
            self.e(format!(".type {}, @function", lbl));
            self.e(format!(".size {}, .-{}", lbl, lbl));
        }
        for (lbl, signed) in [("__crc_fixdfti", true), ("__crc_fixunsdfti", false)] {
            self.emit_i128_fix_double(lbl, signed);
            self.e(format!(".type {}, @function", lbl));
            self.e(format!(".size {}, .-{}", lbl, lbl));
        }
        for (lbl, signed) in [("__crc_floattidf", true), ("__crc_floatuntidf", false)] {
            self.emit_i128_float_i128(lbl, signed);
            self.e(format!(".type {}, @function", lbl));
            self.e(format!(".size {}, .-{}", lbl, lbl));
        }
    }

    fn emit_i128_mul(&mut self) {
        // rdi:rsi * rdx:rcx -> low 128 bits in rax:rdx (signedness irrelevant).
        self.e(".type __crc_mul128, @function");
        self.e("__crc_mul128:");
        self.e("movq %rdx, %r8");
        self.e("movq %rdi, %rax");
        self.e("mulq %r8");
        self.e("movq %rax, %r9");
        self.e("movq %rdx, %r10");
        self.e("movq %rdi, %rax");
        self.e("mulq %rcx");
        self.e("addq %rax, %r10");
        self.e("movq %rsi, %rax");
        self.e("mulq %r8");
        self.e("addq %rax, %r10");
        self.e("movq %r9, %rax");
        self.e("movq %r10, %rdx");
        self.e("ret");
        self.e(".size __crc_mul128, .-__crc_mul128");
    }

    fn emit_i128_divmod(&mut self, label: &str, signed: bool) {
        let lp = format!("{}_loop", label);
        let sub = format!("{}_sub", label);
        let nosub = format!("{}_nosub", label);
        self.e(format!("{}:", label));
        if signed {
            let apos = format!("{}_apos", label);
            let bpos = format!("{}_bpos", label);
            self.e("subq $8, %rsp");
            self.e("movq %rsi, %r10");
            self.e("shrq $63, %r10");
            self.e("movq %rcx, %r11");
            self.e("shrq $63, %r11");
            self.e("movq %r10, %rax");
            self.e("shlq $1, %r11");
            self.e("orq %r11, %rax");
            self.e("movq %rax, (%rsp)");
            self.e("testq %r10, %r10");
            self.e(format!("je {}", apos));
            self.e("notq %rdi");
            self.e("notq %rsi");
            self.e("addq $1, %rdi");
            self.e("adcq $0, %rsi");
            self.e(format!("{}:", apos));
            self.e("testq $2, %r11");
            self.e(format!("je {}", bpos));
            self.e("notq %rdx");
            self.e("notq %rcx");
            self.e("addq $1, %rdx");
            self.e("adcq $0, %rcx");
            self.e(format!("{}:", bpos));
        }
        self.e("movq %rdx, %r10");
        self.e("movq %rcx, %r11");
        self.e("movq %rdi, %rax");
        self.e("movq %rsi, %rdx");
        self.e("movq %r10, %rdi");
        self.e("movq %r11, %rsi");
        self.e("xorq %r8, %r8");
        self.e("xorq %r9, %r9");
        self.e("movl $128, %r10d");
        self.e(format!("{}:", lp));
        self.e("movq %rdx, %r11");
        self.e("shrq $63, %r11");
        self.e("addq %rax, %rax");
        self.e("adcq %rdx, %rdx");
        self.e("addq %r8, %r8");
        self.e("adcq %r9, %r9");
        self.e("setb %cl");
        self.e("orq %r11, %r8");
        self.e("movzbq %cl, %rcx");
        self.e("testq %rcx, %rcx");
        self.e(format!("jne {}", sub));
        self.e("cmpq %rsi, %r9");
        self.e(format!("jb {}", nosub));
        self.e(format!("ja {}", sub));
        self.e("cmpq %rdi, %r8");
        self.e(format!("jb {}", nosub));
        self.e(format!("{}:", sub));
        self.e("subq %rdi, %r8");
        self.e("sbbq %rsi, %r9");
        self.e("orq $1, %rax");
        self.e(format!("{}:", nosub));
        self.e("decl %r10d");
        self.e(format!("jne {}", lp));
        if signed {
            let qpos = format!("{}_qpos", label);
            let rpos = format!("{}_rpos", label);
            self.e("movq (%rsp), %rcx");
            self.e("addq $8, %rsp");
            self.e("movq %rcx, %r10");
            self.e("shrq $1, %r10");
            self.e("xorq %rcx, %r10");
            self.e("testq $1, %r10");
            self.e(format!("je {}", qpos));
            self.e("notq %rax");
            self.e("notq %rdx");
            self.e("addq $1, %rax");
            self.e("adcq $0, %rdx");
            self.e(format!("{}:", qpos));
            self.e("testq $1, %rcx");
            self.e(format!("je {}", rpos));
            self.e("notq %r8");
            self.e("notq %r9");
            self.e("addq $1, %r8");
            self.e("adcq $0, %r9");
            self.e(format!("{}:", rpos));
        }
        self.e("ret");
    }

    fn emit_i128_shift(&mut self, label: &str, kind: u8) {
        // A in rdi:rsi, count in edx (ABI int); result rax:rdx.
        let done = format!("{}_done", label);
        let high = format!("{}_ge64", label);
        let zero = format!("{}_zero", label);
        self.e(format!("{}:", label));
        self.e("movl %edx, %ecx");
        self.e("movq %rsi, %rdx");
        self.e("movq %rdi, %rax");
        self.e("testl %ecx, %ecx");
        self.e(format!("je {}", done));
        if kind == 2 {
            self.e("cmpl $128, %ecx");
            self.e(format!("jb {}", high));
            self.e("sarq $63, %rdx");
            self.e("movq %rdx, %rax");
            self.e("ret");
            self.e(format!("{}:", high));
            self.e("cmpl $64, %ecx");
            let lt64 = format!("{}_lt64", label);
            self.e(format!("jb {}", lt64));
            self.e("movq %rdx, %rax");
            self.e("sarq $63, %rdx");
            self.e("subl $64, %ecx");
            self.e("sarq %cl, %rax");
            self.e("ret");
            self.e(format!("{}:", lt64));
        } else {
            self.e("cmpl $128, %ecx");
            self.e(format!("jae {}", zero));
            self.e("cmpl $64, %ecx");
            self.e(format!("jae {}", high));
        }
        self.e("movq %rax, %r8");
        if kind == 0 {
            self.e("shlq %cl, %rax");
            self.e("shlq %cl, %rdx");
            self.e("movl $64, %r9d");
            self.e("subl %ecx, %r9d");
            self.e("movl %r9d, %ecx");
            self.e("shrq %cl, %r8");
            self.e("orq %r8, %rdx");
        } else if kind == 1 {
            self.e("movq %rdx, %r8");
            self.e("shrq %cl, %rax");
            self.e("shrq %cl, %rdx");
            self.e("movl $64, %r9d");
            self.e("subl %ecx, %r9d");
            self.e("movl %r9d, %ecx");
            self.e("shlq %cl, %r8");
            self.e("orq %r8, %rax");
        } else {
            self.e("movq %rdx, %r8");
            self.e("shrq %cl, %rax");
            self.e("sarq %cl, %rdx");
            self.e("movl $64, %r9d");
            self.e("subl %ecx, %r9d");
            self.e("movl %r9d, %ecx");
            self.e("shlq %cl, %r8");
            self.e("orq %r8, %rax");
        }
        self.e("ret");
        if kind != 2 {
            self.e(format!("{}:", zero));
            self.e("xorl %eax, %eax");
            self.e("xorl %edx, %edx");
            self.e("ret");
            self.e(format!("{}:", high));
            self.e("subl $64, %ecx");
            if kind == 0 {
                self.e("shlq %cl, %rax");
                self.e("movq %rax, %rdx");
                self.e("xorl %eax, %eax");
            } else {
                self.e("shrq %cl, %rdx");
                self.e("movq %rdx, %rax");
                self.e("xorl %edx, %edx");
            }
        }
        self.e(format!("{}:", done));
        self.e("ret");
    }

    fn emit_i128_fix_double(&mut self, label: &str, signed: bool) {
        // xmm0 double -> integer in rax:rdx (truncation toward zero).
        let zero = format!("{}_zero", label);
        let special = format!("{}_special", label);
        let overflow = format!("{}_overflow", label);
        let ovpos = format!("{}_ovpos", label);
        let ovneg = format!("{}_ovneg", label);
        let large = format!("{}_large", label);
        let ge64 = format!("{}_ge64", label);
        let have = format!("{}_have", label);
        let neg = format!("{}_neg", label);
        let negsafe = format!("{}_negsafe", label);
        self.e(format!("{}:", label));
        self.e("movq %xmm0, %rax");
        self.e("movq %rax, %r10");
        self.e("shrq $63, %r10");
        self.e("movq %rax, %rcx");
        self.e("shrq $52, %rcx");
        self.e("andq $2047, %rcx");
        self.e("movabsq $4503599627370495, %r11");
        self.e("movq %rax, %rdx");
        self.e("andq %r11, %rdx");
        self.e("movabsq $4503599627370496, %r11");
        self.e("orq %r11, %rdx");
        self.e("testq %rcx, %rcx");
        self.e(format!("je {}", zero));
        self.e("cmpl $2047, %ecx");
        self.e(format!("je {}", special));
        if !signed {
            self.e("testq %r10, %r10");
            self.e(format!("jne {}", zero));
        }
        self.e("subl $1023, %ecx");
        self.e(format!("jl {}", zero));
        self.e("cmpl $128, %ecx");
        self.e(format!("jge {}", overflow));
        self.e("cmpl $52, %ecx");
        self.e(format!("jg {}", large));
        self.e("movl $52, %r11d");
        self.e("subl %ecx, %r11d");
        self.e("movl %r11d, %ecx");
        self.e("movq %rdx, %rax");
        self.e("shrq %cl, %rax");
        self.e("xorq %rdx, %rdx");
        self.e(format!("jmp {}", have));
        self.e(format!("{}:", large));
        self.e("subl $52, %ecx");
        self.e("cmpl $64, %ecx");
        self.e(format!("jge {}", ge64));
        self.e("movl %ecx, %r9d");
        self.e("movl $64, %ecx");
        self.e("subl %r9d, %ecx");
        self.e("movq %rdx, %r8");
        self.e("shrq %cl, %r8");
        self.e("movl %r9d, %ecx");
        self.e("movq %rdx, %rax");
        self.e("shlq %cl, %rax");
        self.e("movq %r8, %rdx");
        self.e(format!("jmp {}", have));
        self.e(format!("{}:", ge64));
        self.e("subl $64, %ecx");
        self.e("movq %rdx, %rax");
        self.e("shlq %cl, %rax");
        self.e("movq %rax, %rdx");
        self.e("xorq %rax, %rax");
        self.e(format!("{}:", have));
        if signed {
            self.e("testq %r10, %r10");
            self.e(format!("jne {}", neg));
            self.e("testq %rdx, %rdx");
            self.e(format!("js {}", ovpos));
            self.e("ret");
            self.e(format!("{}:", neg));
            self.e("testq %rdx, %rdx");
            self.e(format!("jns {}", negsafe));
            self.e("movabsq $0x8000000000000000, %r11");
            self.e("cmpq %r11, %rdx");
            self.e(format!("jne {}", ovneg));
            self.e("testq %rax, %rax");
            self.e(format!("jne {}", ovneg));
            self.e(format!("{}:", negsafe));
            self.e("notq %rax");
            self.e("notq %rdx");
            self.e("addq $1, %rax");
            self.e("adcq $0, %rdx");
            self.e("ret");
        } else {
            self.e("ret");
        }
        self.e(format!("{}:", zero));
        self.e("xorl %eax, %eax");
        self.e("xorl %edx, %edx");
        self.e("ret");
        self.e(format!("{}:", overflow));
        if signed {
            self.e("testq %r10, %r10");
            self.e(format!("jne {}", ovneg));
            self.e(format!("{}:", ovpos));
            self.e("movq $-1, %rax");
            self.e("movabsq $0x7fffffffffffffff, %rdx");
            self.e("ret");
            self.e(format!("{}:", ovneg));
            self.e("xorl %eax, %eax");
            self.e("movabsq $0x8000000000000000, %rdx");
            self.e("ret");
        } else {
            self.e("movq $-1, %rax");
            self.e("movq $-1, %rdx");
            self.e("ret");
        }
        self.e(format!("{}:", special));
        self.e("movabsq $4503599627370496, %r11");
        self.e("cmpq %r11, %rdx");
        if signed {
            let nan = format!("{}_nan", label);
            self.e(format!("jne {}", nan));
            self.e("testq %r10, %r10");
            self.e(format!("jne {}", ovneg));
            self.e(format!("jmp {}", ovpos));
            self.e(format!("{}:", nan));
            self.e(format!("jmp {}", zero));
        } else {
            self.e(format!("jne {}", zero));
            self.e("testq %r10, %r10");
            self.e(format!("jne {}", zero));
            self.e(format!("jmp {}", overflow));
        }
    }

    fn emit_i128_float_i128(&mut self, label: &str, signed: bool) {
        // A in rdi:rsi -> double bits in rax and xmm0.
        let zero = format!("{}_zero", label);
        let norm = format!("{}_norm", label);
        let normdone = format!("{}_normdone", label);
        let rdone = format!("{}_rdone", label);
        let inc = format!("{}_inc", label);
        self.e(format!("{}:", label));
        if signed {
            let nosign = format!("{}_nosign", label);
            self.e("xorl %edx, %edx");
            self.e("testq %rsi, %rsi");
            self.e(format!("jns {}", nosign));
            self.e("movl $1, %edx");
            self.e("notq %rdi");
            self.e("notq %rsi");
            self.e("addq $1, %rdi");
            self.e("adcq $0, %rsi");
            self.e(format!("{}:", nosign));
        } else {
            self.e("xorl %edx, %edx");
        }
        self.e("movq %rdi, %r8");
        self.e("movq %rsi, %r9");
        self.e("movq %r8, %rax");
        self.e("orq %r9, %rax");
        self.e(format!("je {}", zero));
        self.e("xorl %r10d, %r10d");
        self.e(format!("{}:", norm));
        self.e("testq %r9, %r9");
        self.e(format!("js {}", normdone));
        self.e("addq %r8, %r8");
        self.e("adcq %r9, %r9");
        self.e("incl %r10d");
        self.e(format!("jmp {}", norm));
        self.e(format!("{}:", normdone));
        self.e("movq %r9, %rax");
        self.e("shrq $11, %rax");
        self.e("movq %r9, %rcx");
        self.e("shrq $10, %rcx");
        self.e("andq $1, %rcx");
        self.e("testq %rcx, %rcx");
        self.e(format!("je {}", rdone));
        self.e("movq %r9, %r11");
        self.e("andq $1023, %r11");
        self.e("orq %r8, %r11");
        self.e("testq %r11, %r11");
        self.e(format!("jne {}", inc));
        self.e("testq $1, %rax");
        self.e(format!("je {}", rdone));
        self.e(format!("{}:", inc));
        self.e("addq $1, %rax");
        self.e(format!("{}:", rdone));
        self.e("movq %rax, %rcx");
        self.e("shrq $53, %rcx");
        self.e("movl $1150, %esi");
        self.e("subl %r10d, %esi");
        self.e("addl %ecx, %esi");
        self.e("movabsq $4503599627370495, %r11");
        self.e("andq %r11, %rax");
        self.e("shlq $52, %rsi");
        self.e("orq %rsi, %rax");
        self.e("shlq $63, %rdx");
        self.e("orq %rdx, %rax");
        self.e("movq %rax, %xmm0");
        self.e("ret");
        self.e(format!("{}:", zero));
        self.e("xorl %eax, %eax");
        self.e("movq %rax, %xmm0");
        self.e("ret");
    }
}

impl Backend for X86_64 {
    fn emit(&mut self, s: String) {
        self.asm.push(s);
    }
    fn asm(&self) -> &Vec<String> {
        &self.asm
    }
    fn finish(&mut self) {
        self.peephole();
        self.append_i128_helpers();
    }
    fn slot(&self) -> usize {
        8
    }
    fn frame_align(&self) -> usize {
        16
    }
    fn asm_canonical_reg(&self, r: &str) -> String {
        let s = r.trim().trim_start_matches('%').to_ascii_lowercase();
        match s.as_str() {
            "eax" | "ax" | "al" | "ah" => "rax".into(),
            "ebx" | "bx" | "bl" | "bh" => "rbx".into(),
            "ecx" | "cx" | "cl" | "ch" => "rcx".into(),
            "edx" | "dx" | "dl" | "dh" => "rdx".into(),
            "esi" | "si" | "sil" => "rsi".into(),
            "edi" | "di" | "dil" => "rdi".into(),
            "ebp" | "bp" | "bpl" => "rbp".into(),
            "esp" | "sp" | "spl" => "rsp".into(),
            _ => {
                if s.starts_with('r') && s.len() >= 3 && s.as_bytes()[1].is_ascii_digit() {
                    let bytes = s.as_bytes();
                    let mut end = 1;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    if end < bytes.len() && matches!(bytes[end], b'd' | b'w' | b'b') {
                        return s[..end].to_string();
                    }
                }
                s
            }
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
        let names: (&str, &str, &str, &str) = match canon.as_str() {
            "rax" => ("rax", "eax", "ax", "al"),
            "rbx" => ("rbx", "ebx", "bx", "bl"),
            "rcx" => ("rcx", "ecx", "cx", "cl"),
            "rdx" => ("rdx", "edx", "dx", "dl"),
            "rsi" => ("rsi", "esi", "si", "sil"),
            "rdi" => ("rdi", "edi", "di", "dil"),
            "rbp" => ("rbp", "ebp", "bp", "bpl"),
            "rsp" => ("rsp", "esp", "sp", "spl"),
            "r8" => ("r8", "r8d", "r8w", "r8b"),
            "r9" => ("r9", "r9d", "r9w", "r9b"),
            "r10" => ("r10", "r10d", "r10w", "r10b"),
            "r11" => ("r11", "r11d", "r11w", "r11b"),
            "r12" => ("r12", "r12d", "r12w", "r12b"),
            "r13" => ("r13", "r13d", "r13w", "r13b"),
            "r14" => ("r14", "r14d", "r14w", "r14b"),
            "r15" => ("r15", "r15d", "r15w", "r15b"),
            other => panic!("inline asm: unknown x86-64 register {}", other),
        };
        if modc == Some('h') {
            let hi = match canon.as_str() {
                "rax" => "ah",
                "rbx" => "bh",
                "rcx" => "ch",
                "rdx" => "dh",
                _ => panic!("inline asm: register %{} has no high-byte part", canon),
            };
            return format!("%{}", hi);
        }
        let bits = match modc {
            Some('b') => 8,
            Some('w') => 16,
            Some('k') => 32,
            Some('q') => 64,
            _ => default_bits,
        };
        let nm = match bits {
            64 => names.0,
            32 => names.1,
            16 => names.2,
            _ => names.3,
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
        format!("movq %{}, %rax", reg)
    }
    fn asm_move_acc_to_reg(&self, reg: &str) -> Option<String> {
        if reg == "rax" {
            None
        } else {
            Some(format!("movq %rax, %{}", reg))
        }
    }
    fn vec16_load_from_acc(&mut self) {
        self.emit("movups (%rax), %xmm0".into());
    }

    fn func_begin(&mut self, name: &str, frame: usize, is_static: bool) {
        self.frame = frame;
        if !is_static {
            self.e(format!(".globl {}", name));
        }
        self.e(format!(".type {}, %function", name));
        self.e(format!("{}:", name));
        if !self.no_frame {
            self.e("pushq %rbp");
            self.e("movq %rsp, %rbp");
            if frame > 0 {
                self.e(format!("subq ${}, %rsp", frame));
            }
        }
        // Keep the frame pointer relative slots below %rbp; saved
        // callee registers go under them, so the epilogue must reset
        // %rsp to the bottom of the saved block.
        if self.nregs > 0 {
            for r in CREGS.iter().take(self.nregs) {
                self.e(format!("pushq {}", r));
            }
        }
        // Save callee-saved xmm const registers (loop-invariant FP consts).
        for i in 0..self.nconst_regs {
            self.e("subq $16, %rsp");
            self.e(format!("movups %xmm{}, (%rsp)", 12 + i));
        }
        if self.nconst_regs > 0 {
            self.e(format!("subq ${}, %rsp", 16 * self.nconst_regs));
        }
    }

    fn func_end(&mut self, name: &str) {
        self.e(format!(".size {}, .-{}", name, name));
    }

    fn reg_param_plan(&mut self, plan: &[(usize, Option<usize>, Option<usize>)]) {
        self.reg_param_plan = plan.to_vec();
    }

    fn set_nconst_regs(&mut self, n: usize) {
        self.nconst_regs = n;
    }
    fn fconst_save(&mut self) {
        let base = self.frame + 8 * self.nregs + 16 * self.nconst_regs;
        for i in 0..self.nconst_regs {
            self.e(format!(
                "movups %xmm{}, -{}(%rbp)",
                12 + i,
                base + 16 * (i + 1)
            ));
        }
    }
    fn fconst_restore(&mut self) {
        let base = self.frame + 8 * self.nregs + 16 * self.nconst_regs;
        for i in 0..self.nconst_regs {
            self.e(format!(
                "movups -{}(%rbp), %xmm{}",
                base + 16 * (i + 1),
                12 + i
            ));
        }
    }

    fn set_no_frame(&mut self, on: bool) {
        self.no_frame = on;
    }

    fn params(&mut self, params: &[(usize, Arg)], _varargs: bool) {
        let args: Vec<Arg> = params.iter().map(|(_, a)| a.clone()).collect();
        let p = plan(&args);
        self.va_gp = p.ic.min(6) as u32;
        self.va_fp = p.sc.min(8) as u32;
        self.va_stack = p.nstack * 8;
        let plan_map: std::collections::HashMap<usize, (Option<usize>, Option<usize>)> = self
            .reg_param_plan
            .iter()
            .map(|(k, c, f)| (*k, (*c, *f)))
            .collect();
        for (k, (slot, ty)) in params.iter().enumerate() {
            if matches!(ty.ty, Type::Decimal128)
                || (matches!(ty.ty, Type::Vector(..)) && crate::ast::type_size(&ty.ty) == 16)
            {
                // Single 128-bit SSE lane: store the whole register.
                if let Some(si) = p.sse[k] {
                    self.e(format!("movups %xmm{}, -{}(%rbp)", si, slot));
                } else if let Some(st) = p.stack[k] {
                    self.e(format!("movq {}(%rbp), %rax", 16 + 8 * st));
                    self.e(format!("movq %rax, -{}(%rbp)", slot));
                    self.e(format!("movq {}(%rbp), %rax", 24 + 8 * st));
                    self.e(format!("movq %rax, -{}(%rbp)", slot - 8));
                }
                continue;
            }
            if let Some(r) = p.int[k] {
                self.e(format!("movq %{}, %rax", REGS[r]));
            } else if let Some(si) = p.sse[k] {
                self.e(format!("movq %xmm{}, %rax", si));
            } else if let Some(st) = p.stack[k] {
                self.e(format!("movq {}(%rbp), %rax", 16 + 8 * st));
            }
            if let Some((creg, freg)) = plan_map.get(&k) {
                // Direct move into the allocated callee register; the
                // stack slot is never written for this parameter.
                if let Some(r) = creg {
                    match ty.ty {
                        Type::I32 => self.e("movslq %eax, %rax"),
                        Type::I16 => self.e("movswq %ax, %rax"),
                        Type::I8 => self.e("movsbq %al, %rax"),
                        _ => {}
                    }
                    self.e(format!("movq %rax, {}", CREGS[*r]));
                } else if let Some(r) = freg {
                    self.e(format!("movq %rax, {}", FREGS[*r]));
                }
                continue;
            }
            if matches!(ty.ty, Type::F32) && ty.group == 0 {
                // Incoming value is a packed float (SysV: low half of an
                // %xmm register, moved to %rax above); widen to the
                // internal double representation and store a real float.
                // Struct lanes (group != 0) keep the full eightbyte.
                // Scratch %xmm15: %xmm1 may still hold a later incoming
                // float argument not yet spilled by this loop.
                self.e("movq %rax, %xmm15");
                self.e("cvtss2sd %xmm15, %xmm15");
                self.e("cvtsd2ss %xmm15, %xmm15");
                self.e(format!("movss %xmm15, -{}(%rbp)", slot));
            } else {
                self.e(format!("movq %rax, -{}(%rbp)", slot));
            }
        }
    }

    fn va_save_regs(&mut self, area: usize) {
        for (i, r) in REGS.iter().enumerate() {
            self.e(format!("movq %{}, -{}(%rbp)", r, area - 8 * i));
        }
        for i in 0..8 {
            self.e(format!("movups %xmm{}, -{}(%rbp)", i, area - (48 + 16 * i)));
        }
    }

    fn va_start_state(&mut self, _state: usize, _gp: u32, _fp: u32, area: usize) {
        self.e("movq %rax, %rdx");
        self.e(format!("movl ${}, (%rdx)", self.va_gp * 8));
        self.e(format!("movl ${}, 4(%rdx)", 48 + self.va_fp * 16));
        self.e(format!("leaq {}(%rbp), %rcx", 16 + self.va_stack));
        self.e("movq %rcx, 8(%rdx)");
        self.e(format!("leaq -{}(%rbp), %rcx", area));
        self.e("movq %rcx, 16(%rdx)");
    }

    fn va_copy_state(&mut self, _state: usize) {
        // %rcx = source va_list ptr, %rax = destination va_list ptr.
        self.e("movq (%rcx), %r8");
        self.e("movq 8(%rcx), %r9");
        self.e("movq 16(%rcx), %r10");
        self.e("movq %r8, (%rax)");
        self.e("movq %r9, 8(%rax)");
        self.e("movq %r10, 16(%rax)");
    }

    fn va_arg_fetch(&mut self, ty: &Type) {
        self.va_seq += 1;
        let over = format!(".Lvaover{}", self.va_seq);
        let done = format!(".Lvadone{}", self.va_seq);
        self.e("movq %rax, %rdx");
        if is_sse(ty) {
            self.e("movl 4(%rdx), %ecx");
            self.e("cmpl $176, %ecx");
            self.e(format!("jae {}", over));
            self.e("movq 16(%rdx), %rax");
            self.e("addq %rcx, %rax");
            self.e("addl $16, 4(%rdx)");
        } else {
            self.e("movl (%rdx), %ecx");
            self.e("cmpl $48, %ecx");
            self.e(format!("jae {}", over));
            self.e("movq 16(%rdx), %rax");
            self.e("addq %rcx, %rax");
            self.e("addl $8, (%rdx)");
        }
        self.e(format!("jmp {}", done));
        self.e(format!("{}:", over));
        self.e("movq 8(%rdx), %rax");
        self.e("leaq 8(%rax), %rcx");
        self.e("movq %rcx, 8(%rdx)");
        self.e(format!("{}:", done));
        self.load_ind(ty);
    }

    fn imm(&mut self, v: i64) {
        if (-(1i64 << 31)..(1i64 << 31)).contains(&v) {
            self.e(format!("movq ${}, %rax", v));
        } else {
            self.e(format!("movabsq ${}, %rax", v));
        }
    }

    fn imm_bits(&mut self, v: u64) {
        self.e(format!("movabsq ${}, %rax", v as i64));
    }

    fn str_addr(&mut self, label: &str) {
        self.e(format!("leaq {}(%rip), %rax", label));
    }
    fn local_addr(&mut self, slot: usize) {
        self.e(format!("leaq -{}(%rbp), %rax", slot));
    }
    fn local_addr_aligned(&mut self, slot: usize, n: usize) {
        self.e(format!("leaq -{}(%rbp), %rax", slot));
        self.e(format!("andq $-{}, %rax", n));
    }
    fn global_addr(&mut self, name: &str) {
        if self.pic {
            self.e(format!("movq {}@GOTPCREL(%rip), %rax", name));
        } else {
            self.e(format!("leaq {}(%rip), %rax", name));
        }
    }
    fn func_addr(&mut self, name: &str) {
        self.e(format!("movq {}@GOTPCREL(%rip), %rax", name));
    }
    fn local_load(&mut self, slot: usize) {
        self.e(format!("movq -{}(%rbp), %rax", slot));
    }
    fn local_store(&mut self, slot: usize) {
        self.e(format!("movq %rax, -{}(%rbp)", slot));
    }
    fn global_load(&mut self, name: &str) {
        if self.pic {
            self.e(format!("movq {}@GOTPCREL(%rip), %rcx", name));
            self.e("movq (%rcx), %rax");
        } else {
            self.e(format!("movq {}(%rip), %rax", name));
        }
    }
    fn global_store(&mut self, name: &str) {
        if self.pic {
            self.e(format!("movq {}@GOTPCREL(%rip), %rcx", name));
            self.e("movq %rax, (%rcx)");
        } else {
            self.e(format!("movq %rax, {}(%rip)", name));
        }
    }

    fn add_const(&mut self, off: usize) {
        if off > 0 {
            self.e(format!("addq ${}, %rax", off));
        }
    }

    fn add_scaled(&mut self, scale: usize) {
        if scale != 1 {
            self.e(format!("imulq ${}, %rax, %rax", scale));
        }
        self.e("addq %rcx, %rax");
    }

    fn load_ind(&mut self, ty: &Type) {
        match ty {
            Type::I32 => self.e("movslq (%rax), %rax"),
            Type::U32 => self.e("movl (%rax), %eax"),
            Type::I16 => self.e("movswq (%rax), %rax"),
            Type::U16 => self.e("movzwq (%rax), %rax"),
            Type::I8 => self.e("movsbq (%rax), %rax"),
            Type::U8 | Type::Bool => self.e("movzbq (%rax), %rax"),
            Type::F32 => {
                // `float` objects are 4 bytes in memory; the internal value
                // representation is a rounded double.
                self.e("movss (%rax), %xmm1");
                self.e("cvtss2sd %xmm1, %xmm1");
                self.e("movq %xmm1, %rax");
            }
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.load_ind(&st);
            }
            _ => self.e("movq (%rax), %rax"),
        }
    }

    fn copy_ind(&mut self, ty: &Type) {
        // rax = dst, rcx = src
        let size = crate::ast::type_size(ty);
        self.e("movq %rax, %r10");
        let mut off = 0usize;
        while off < size {
            let rem = size - off;
            if rem >= 8 {
                self.e(format!("movq {}(%rcx), %r11", off));
                self.e(format!("movq %r11, {}(%r10)", off));
                off += 8;
            } else if rem >= 4 {
                self.e(format!("movl {}(%rcx), %r11d", off));
                self.e(format!("movl %r11d, {}(%r10)", off));
                off += 4;
            } else if rem >= 2 {
                self.e(format!("movzwl {}(%rcx), %r11d", off));
                self.e(format!("movw %r11w, {}(%r10)", off));
                off += 2;
            } else {
                self.e(format!("movzbl {}(%rcx), %r11d", off));
                self.e(format!("movb %r11b, {}(%r10)", off));
                off += 1;
            }
        }
        self.e("movq %r10, %rax");
    }
    fn store_ind(&mut self, ty: &Type) {
        match ty {
            Type::I32 | Type::U32 => self.e("movl %ecx, (%rax)"),
            Type::F32 => {
                self.e("movq %rcx, %xmm1");
                self.e("cvtsd2ss %xmm1, %xmm1");
                self.e("movss %xmm1, (%rax)");
            }
            Type::I16 | Type::U16 => self.e("movw %cx, (%rax)"),
            Type::I8 | Type::U8 | Type::Bool => self.e("movb %cl, (%rax)"),
            Type::BitInt(..) => {
                let st = crate::ast::bitint_storage(ty);
                self.store_ind(&st);
            }
            _ => self.e("movq %rcx, (%rax)"),
        }
    }

    fn store_ind_addr_top(&mut self, ty: &Type) {
        self.pop_second();
        self.e("xchgq %rax, %rcx");
        self.store_ind(ty);
    }

    fn stack_addr(&mut self) {
        self.e("leaq (%rsp), %rax");
    }

    fn tls_addr(&mut self, name: &str) {
        if self.pic {
            // General-dynamic TLS for shared libraries / PIC (`dlopen` safe).
            self.e("movq %rsp, %rax");
            self.e("andq $-16, %rsp");
            self.e("subq $16, %rsp");
            self.e("movq %rax, (%rsp)");
            self.e("subq $16, %rsp");
            self.e("movups %xmm0, (%rsp)");
            for r in ["rdi", "rsi", "rdx", "rcx", "r8", "r9", "r10", "r11"] {
                self.e(format!("pushq %{}", r));
            }
            self.e(".byte 0x66");
            self.e(format!("leaq {}@TLSGD(%rip), %rdi", name));
            self.e(".byte 0x66");
            self.e(".byte 0x66");
            self.e(".byte 0x48");
            self.e("call __tls_get_addr@PLT");
            for r in ["r11", "r10", "r9", "r8", "rcx", "rdx", "rsi", "rdi"] {
                self.e(format!("popq %{}", r));
            }
            self.e("movups (%rsp), %xmm0");
            self.e("addq $16, %rsp");
            self.e("movq (%rsp), %rsp");
        } else {
            // Initial-exec model: TP-relative offset via GOT.
            self.e(format!("movq {}@GOTTPOFF(%rip), %rax", name));
            self.e("addq %fs:0, %rax");
        }
    }

    fn i128_libcall(&mut self, name: &str, shift: bool) {
        if shift {
            // acc = count, [rsp] = operand a address (consumed).
            self.e("movq (%rsp), %r11");
            self.e("movq (%r11), %rdi");
            self.e("movq 8(%r11), %rsi");
            self.e("movq %rax, %rdx");
            self.e("addq $8, %rsp");
        } else {
            // acc = operand b address; operand a address is below the
            // b temp at [rsp+16] (consumed with the b temp below).
            self.e("movq 16(%rsp), %r11");
            self.e("movq (%r11), %rdi");
            self.e("movq 8(%r11), %rsi");
            self.e("movq (%rax), %rdx");
            self.e("movq 8(%rax), %rcx");
            self.e("addq $24, %rsp");
        }
        self.e(format!("call {}", super::i128_helper_label(name)));
        self.e("movq %rax, %r10");
        self.e("movq %rdx, %rax");
        self.e("pushq %rax");
        self.e("movq %r10, %rax");
        self.e("pushq %rax");
        self.e("leaq (%rsp), %rax");
    }

    fn i128_from_double(&mut self, signed: bool) {
        self.e("movq %rax, %xmm0");
        self.e(format!(
            "call {}",
            if signed {
                "__crc_fixdfti"
            } else {
                "__crc_fixunsdfti"
            }
        ));
        self.e("movq %rax, %r10");
        self.e("movq %rdx, %rax");
        self.e("pushq %rax");
        self.e("movq %r10, %rax");
        self.e("pushq %rax");
        self.e("leaq (%rsp), %rax");
    }

    fn i128_to_double(&mut self, signed: bool) {
        self.e("movq 8(%rax), %rsi");
        self.e("movq (%rax), %rdi");
        self.e(format!(
            "call {}",
            if signed {
                "__crc_floattidf"
            } else {
                "__crc_floatuntidf"
            }
        ));
        self.e("movq %xmm0, %rax");
    }

    fn atomic_load(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            8 => self.e("movq (%rax), %rax"),
            4 => self.e("movl (%rax), %eax"),
            2 => self.e("movzwl (%rax), %eax"),
            1 => self.e("movzbl (%rax), %eax"),
            n => panic!("atomic load of {}-byte type is not supported", n),
        }
    }

    fn atomic_store(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            8 => self.e("movq %rcx, (%rax)"),
            4 => self.e("movl %ecx, (%rax)"),
            2 => self.e("movw %cx, (%rax)"),
            1 => self.e("movb %cl, (%rax)"),
            n => panic!("atomic store of {}-byte type is not supported", n),
        }
    }

    fn atomic_exchange(&mut self, ty: &Type) {
        match crate::ast::type_size(ty) {
            8 => {
                self.e("xchgq %rcx, (%rax)");
                self.e("movq %rcx, %rax");
            }
            4 => {
                self.e("xchgl %ecx, (%rax)");
                self.e("movl %ecx, %eax");
            }
            2 => {
                self.e("xchgw %cx, (%rax)");
                self.e("movzwl %cx, %eax");
            }
            1 => {
                self.e("xchgb %cl, (%rax)");
                self.e("movzbl %cl, %eax");
            }
            n => panic!("atomic exchange of {}-byte type is not supported", n),
        }
    }

    fn atomic_fetch_op(&mut self, op: BinOp, ty: &Type) {
        let size = crate::ast::type_size(ty);
        let (xadd_op, res_op): (&str, &str) = match size {
            8 => ("lock xaddq %rcx, (%rax)", "movq %rcx, %rax"),
            4 => ("lock xaddl %ecx, (%rax)", "movl %ecx, %eax"),
            2 => ("lock xaddw %cx, (%rax)", "movzwl %cx, %eax"),
            1 => ("lock xaddb %cl, (%rax)", "movzbl %cl, %eax"),
            n => panic!("atomic fetch-op of {}-byte type is not supported", n),
        };
        match op {
            BinOp::Add => {
                self.e(xadd_op);
                self.e(res_op);
            }
            BinOp::Sub => {
                match size {
                    8 => self.e("negq %rcx"),
                    4 => self.e("negl %ecx"),
                    2 => self.e("negw %cx"),
                    _ => self.e("negb %cl"),
                }
                self.e(xadd_op);
                self.e(res_op);
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                self.seq += 1;
                let lab = format!(".Lat{}", self.seq);
                let (load_old, op_reg, cmpx) = match size {
                    8 => ("movq (%r8), %rax", "%rsi", "lock cmpxchgq %rsi, (%r8)"),
                    4 => ("movl (%r8), %eax", "%esi", "lock cmpxchgl %esi, (%r8)"),
                    2 => ("movzwl (%r8), %eax", "%si", "lock cmpxchgw %si, (%r8)"),
                    _ => ("movzbl (%r8), %eax", "%sil", "lock cmpxchgb %sil, (%r8)"),
                };
                let alu = match op {
                    BinOp::BitAnd => match size {
                        8 => "andq %rdx, %rsi",
                        4 => "andl %edx, %esi",
                        2 => "andw %dx, %si",
                        _ => "andb %dl, %sil",
                    },
                    BinOp::BitOr => match size {
                        8 => "orq %rdx, %rsi",
                        4 => "orl %edx, %esi",
                        2 => "orw %dx, %si",
                        _ => "orb %dl, %sil",
                    },
                    _ => match size {
                        8 => "xorq %rdx, %rsi",
                        4 => "xorl %edx, %esi",
                        2 => "xorw %dx, %si",
                        _ => "xorb %dl, %sil",
                    },
                };
                let _ = op_reg;
                self.e("movq %rax, %r8");
                self.e("movq %rcx, %rdx");
                self.e(format!("{}:", lab));
                self.e(load_old);
                self.e("movq %rax, %rsi");
                self.e(alu);
                self.e(cmpx);
                self.e(format!("jne {}", lab));
            }
            _ => panic!("atomic fetch-op {:?} is not supported", op),
        }
    }

    fn atomic_cas(&mut self, ty: &Type) {
        let size = crate::ast::type_size(ty);
        let (load_exp, cmpx, store_act) = match size {
            8 => (
                "movq (%rsi), %rax",
                "lock cmpxchgq %rdx, (%r8)",
                "movq %rax, (%rsi)",
            ),
            4 => (
                "movl (%rsi), %eax",
                "lock cmpxchgl %edx, (%r8)",
                "movl %eax, (%rsi)",
            ),
            2 => (
                "movzwl (%rsi), %eax",
                "lock cmpxchgw %dx, (%r8)",
                "movw %ax, (%rsi)",
            ),
            1 => (
                "movzbl (%rsi), %eax",
                "lock cmpxchgb %dl, (%r8)",
                "movb %al, (%rsi)",
            ),
            n => panic!(
                "atomic compare-exchange of {}-byte type is not supported",
                n
            ),
        };
        self.seq += 1;
        let ok = format!(".Lcasok{}", self.seq);
        let done = format!(".Lcasdone{}", self.seq);
        self.e("movq %rax, %r8");
        self.e("movq (%rsp), %rsi");
        self.e("movq %rcx, %rdx");
        self.e(load_exp);
        self.e(cmpx);
        self.e(format!("je {}", ok));
        self.e(store_act);
        self.e("xorl %eax, %eax");
        self.e(format!("jmp {}", done));
        self.e(format!("{}:", ok));
        self.e("movl $1, %eax");
        self.e(format!("{}:", done));
    }

    fn push(&mut self) {
        self.e("pushq %rax");
    }
    fn pop_second(&mut self) {
        self.e("popq %rcx");
    }
    fn drop_slots(&mut self, n: usize) {
        if n > 0 {
            self.e(format!("addq ${}, %rsp", 8 * n));
        }
    }
    fn peek(&mut self) {
        self.e("movq (%rsp), %rax");
    }
    fn add_const_to(&mut self, slot: usize, delta: i64) {
        match delta {
            1 => self.e(format!("incq -{}(%rbp)", slot)),
            -1 => self.e(format!("decq -{}(%rbp)", slot)),
            _ => self.e(format!("addq ${}, -{}(%rbp)", delta, slot)),
        }
    }

    fn binop(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("movq %rcx, %xmm0");
            self.e("movq %rax, %xmm1");
            if matches!(ty, Type::F32) {
                self.e("cvtsd2ss %xmm0, %xmm0");
                self.e("cvtsd2ss %xmm1, %xmm1");
                let ins = match op {
                    BinOp::Add => "addss",
                    BinOp::Sub => "subss",
                    BinOp::Mul => "mulss",
                    BinOp::Div | BinOp::Mod => "divss",
                    _ => "addss",
                };
                self.e(format!("{} %xmm1, %xmm0", ins));
                self.e("cvtss2sd %xmm0, %xmm0");
            } else {
                let ins = match op {
                    BinOp::Add => "addsd",
                    BinOp::Sub => "subsd",
                    BinOp::Mul => "mulsd",
                    BinOp::Div | BinOp::Mod => "divsd",
                    _ => "addsd",
                };
                self.e(format!("{} %xmm1, %xmm0", ins));
            }
            self.e("movq %xmm0, %rax");
            return;
        }
        let is32 = matches!(ty, Type::I32 | Type::U32);
        match op {
            BinOp::Add => self.e(if is32 {
                "addl %ecx, %eax"
            } else {
                "addq %rcx, %rax"
            }),
            BinOp::Sub => {
                self.e(if is32 {
                    "subl %eax, %ecx"
                } else {
                    "subq %rax, %rcx"
                });
                self.e(if is32 {
                    "movl %ecx, %eax"
                } else {
                    "movq %rcx, %rax"
                });
            }
            BinOp::Mul => self.e(if is32 {
                "imull %ecx, %eax"
            } else {
                "imulq %rcx, %rax"
            }),
            BinOp::Div | BinOp::Mod => {
                let signed = is_signed_ty(ty);
                if is32 {
                    self.e("movl %eax, %r10d");
                    self.e("movl %ecx, %eax");
                    if signed {
                        self.e("cdq");
                        self.e("idivl %r10d");
                    } else {
                        self.e("xorl %edx, %edx");
                        self.e("divl %r10d");
                    }
                    if matches!(op, BinOp::Mod) {
                        self.e("movl %edx, %eax");
                    }
                } else {
                    self.e("movq %rax, %r10");
                    self.e("movq %rcx, %rax");
                    if signed {
                        self.e("cqo");
                        self.e("idivq %r10");
                    } else {
                        self.e("xorq %rdx, %rdx");
                        self.e("divq %r10");
                    }
                    if matches!(op, BinOp::Mod) {
                        self.e("movq %rdx, %rax");
                    }
                }
            }
            BinOp::BitAnd => self.e("andq %rcx, %rax"),
            BinOp::BitOr => self.e("orq %rcx, %rax"),
            BinOp::BitXor => self.e("xorq %rcx, %rax"),
            BinOp::Shl => {
                self.e("xchgq %rax, %rcx");
                self.e(if is32 {
                    "shll %cl, %eax"
                } else {
                    "shlq %cl, %rax"
                });
            }
            BinOp::Shr => {
                self.e("xchgq %rax, %rcx");
                match (is32, is_signed_ty(ty)) {
                    (true, true) => self.e("sarl %cl, %eax"),
                    (true, false) => self.e("shrl %cl, %eax"),
                    (false, true) => self.e("sarq %cl, %rax"),
                    (false, false) => self.e("shrq %cl, %rax"),
                }
            }
            _ => {}
        }
    }

    fn compare(&mut self, op: BinOp, double: bool, ty: &Type) {
        if double {
            self.e("movq %rcx, %xmm0");
            self.e("movq %rax, %xmm1");
            self.e("ucomisd %xmm1, %xmm0");
            match op {
                BinOp::Eq => {
                    self.e("sete %al");
                    self.e("setnp %cl");
                    self.e("andb %cl, %al");
                }
                BinOp::Ne => {
                    self.e("setne %al");
                    self.e("setp %cl");
                    self.e("orb %cl, %al");
                }
                BinOp::Lt => {
                    self.e("setb %al");
                    self.e("setnp %cl");
                    self.e("andb %cl, %al");
                }
                BinOp::Le => {
                    self.e("setbe %al");
                    self.e("setnp %cl");
                    self.e("andb %cl, %al");
                }
                BinOp::Gt => self.e("seta %al"),
                BinOp::Ge => self.e("setae %al"),
                _ => {}
            }
        } else {
            let is32 = matches!(ty, Type::I32 | Type::U32);
            self.e(if is32 {
                "cmpl %eax, %ecx"
            } else {
                "cmpq %rax, %rcx"
            });
            let signed = is_signed_ty(ty);
            match op {
                BinOp::Eq => self.e("sete %al"),
                BinOp::Ne => self.e("setne %al"),
                BinOp::Lt => self.e(if signed { "setl %al" } else { "setb %al" }),
                BinOp::Le => self.e(if signed { "setle %al" } else { "setbe %al" }),
                BinOp::Gt => self.e(if signed { "setg %al" } else { "seta %al" }),
                BinOp::Ge => self.e(if signed { "setge %al" } else { "setae %al" }),
                _ => {}
            }
        }
        self.e("movzbq %al, %rax");
    }

    fn neg(&mut self, ty: &Type) {
        if is_double_ty(ty) {
            self.e("movq %rax, %xmm0");
            self.e("mulsd .LCneg(%rip), %xmm0");
            self.e("movq %xmm0, %rax");
        } else {
            self.e("negq %rax");
        }
    }

    fn logical_not(&mut self) {
        self.e("testq %rax, %rax");
        self.e("sete %al");
        self.e("movzbq %al, %rax");
    }

    fn bit_not(&mut self) {
        self.e("notq %rax");
    }

    fn incdec(&mut self, inc: bool, pre: bool, ty: &Type) {
        if is_sse(ty) {
            self.e("movq %rax, %r10");
            if matches!(ty, Type::F32) {
                self.e("movss (%r10), %xmm0");
                self.e("cvtss2sd %xmm0, %xmm2");
                self.e("movq %xmm2, %rcx");
                self.e("movl $1065353216, %r11d"); // 1.0f
                self.e("movd %r11d, %xmm1");
                self.e(format!(
                    "{} %xmm1, %xmm0",
                    if inc { "addss" } else { "subss" }
                ));
                self.e("movss %xmm0, (%r10)");
                self.e("cvtss2sd %xmm0, %xmm0");
                self.e("movq %xmm0, %rdx");
                self.e(format!("movq %{}, %rax", if pre { "rdx" } else { "rcx" }));
                return;
            }
            self.e("movq (%r10), %rdx");
            self.e("movq %rdx, %rcx");
            self.e("movq %rdx, %xmm0");
            self.e("movabsq $4607182418800017408, %r11"); // 1.0
            self.e("movq %r11, %xmm1");
            self.e(format!(
                "{} %xmm1, %xmm0",
                if inc { "addsd" } else { "subsd" }
            ));
            self.e("movq %xmm0, %rdx");
            self.e("movq %rdx, (%r10)");
            self.e(format!("movq %{}, %rax", if pre { "rdx" } else { "rcx" }));
            return;
        }
        self.e("movq %rax, %r10");
        // Integer lvalues must be loaded/stored at their declared width:
        // `s->streams[s->nb_streams++] = st` next to `max_streams` in the
        // same struct word would otherwise corrupt the following field.
        let narrow = match ty {
            Type::I8 => Some((
                "movsbq (%r10), %rdx",
                "movb %dl, (%r10)",
                "movsbq %dl, %rax",
                "movsbq %cl, %rax",
            )),
            Type::U8 | Type::Bool => Some((
                "movzbq (%r10), %rdx",
                "movb %dl, (%r10)",
                "movzbq %dl, %rax",
                "movzbq %cl, %rax",
            )),
            Type::I16 => Some((
                "movswq (%r10), %rdx",
                "movw %dx, (%r10)",
                "movswq %dx, %rax",
                "movswq %cx, %rax",
            )),
            Type::U16 => Some((
                "movzwq (%r10), %rdx",
                "movw %dx, (%r10)",
                "movzwq %dx, %rax",
                "movzwq %cx, %rax",
            )),
            Type::I32 => Some((
                "movslq (%r10), %rdx",
                "movl %edx, (%r10)",
                "movslq %edx, %rax",
                "movslq %ecx, %rax",
            )),
            Type::U32 => Some((
                "movl (%r10), %edx",
                "movl %edx, (%r10)",
                "movl %edx, %eax",
                "movl %ecx, %eax",
            )),
            _ => None,
        };
        if let Some((ld, st, ext_pre, ext_post)) = narrow {
            self.e(ld);
            self.e("movq %rdx, %rcx");
            let step = pointed_size(ty);
            self.e(format!(
                "{}q ${}, %rdx",
                if inc { "add" } else { "sub" },
                step
            ));
            self.e(st);
            self.e(if pre { ext_pre } else { ext_post });
            return;
        }
        self.e("movq (%r10), %rdx");
        self.e("movq %rdx, %rcx");
        let step = pointed_size(ty);
        self.e(format!(
            "{}q ${}, %rdx",
            if inc { "add" } else { "sub" },
            step
        ));
        self.e("movq %rdx, (%r10)");
        self.e(format!("movq %{}, %rax", if pre { "rdx" } else { "rcx" }));
    }

    fn assign_op(&mut self, op: AssignOp, ty: &Type) {
        if matches!(op, AssignOp::Set) {
            self.store_ind(ty);
            self.e("movq %rcx, %rax");
            return;
        }
        self.e("movq %rax, %r10"); // address
        if is_double_ty(ty) {
            if matches!(ty, Type::F32) {
                self.e("movss (%r10), %xmm2");
                self.e("movq %rcx, %xmm1");
                self.e("cvtsd2ss %xmm1, %xmm1");
                let ins = match op {
                    AssignOp::Add => "addss",
                    AssignOp::Sub => "subss",
                    AssignOp::Mul => "mulss",
                    AssignOp::Div => "divss",
                    _ => "addss",
                };
                self.e(format!("{} %xmm1, %xmm2", ins));
                self.e("movss %xmm2, (%r10)");
                self.e("cvtss2sd %xmm2, %xmm2");
            } else {
                self.e("movq (%r10), %rdx");
                self.e("movq %rdx, %xmm2");
                self.e("movq %rcx, %xmm1");
                let ins = match op {
                    AssignOp::Add => "addsd",
                    AssignOp::Sub => "subsd",
                    AssignOp::Mul => "mulsd",
                    AssignOp::Div => "divsd",
                    _ => "addsd",
                };
                self.e(format!("{} %xmm1, %xmm2", ins));
                self.e("movq %xmm2, (%r10)");
            }
            self.e("movq %xmm2, %rax");
            return;
        }
        match type_size(ty) {
            1 => {
                if is_signed_ty(ty) {
                    self.e("movsbq (%r10), %rdx");
                } else {
                    self.e("movzbq (%r10), %rdx");
                }
            }
            2 => {
                if is_signed_ty(ty) {
                    self.e("movswq (%r10), %rdx");
                } else {
                    self.e("movzwq (%r10), %rdx");
                }
            }
            4 => {
                if is_signed_ty(ty) {
                    self.e("movslq (%r10), %rdx");
                } else {
                    self.e("movl (%r10), %edx");
                }
            }
            _ => self.e("movq (%r10), %rdx"),
        }
        match op {
            AssignOp::Add => self.e("addq %rcx, %rdx"),
            AssignOp::Sub => self.e("subq %rcx, %rdx"),
            AssignOp::Mul => self.e("imulq %rcx, %rdx"),
            AssignOp::BitAnd => self.e("andq %rcx, %rdx"),
            AssignOp::BitOr => self.e("orq %rcx, %rdx"),
            AssignOp::BitXor => self.e("xorq %rcx, %rdx"),
            AssignOp::Shl => self.e("shlq %cl, %rdx"),
            AssignOp::Shr => {
                if is_signed_ty(ty) {
                    self.e("sarq %cl, %rdx");
                } else {
                    self.e("shrq %cl, %rdx");
                }
            }
            AssignOp::Div | AssignOp::Mod => {
                self.e("movq %rdx, %rax");
                if is_signed_ty(ty) {
                    self.e("cqo");
                    self.e("idivq %rcx");
                } else {
                    self.e("xorq %rdx, %rdx");
                    self.e("divq %rcx");
                }
                if matches!(op, AssignOp::Mod) {
                    self.e("movq %rdx, %rax");
                } else {
                    self.e("movq %rax, %rdx");
                }
                truncate_rdx(self, ty);
                self.e("movq %r10, %rax");
                self.e("movq %rdx, %rcx");
                self.store_ind(ty);
                self.e("movq %rdx, %rax");
                return;
            }
            AssignOp::Set => {}
        }
        truncate_rdx(self, ty);
        self.e("movq %r10, %rax");
        self.e("movq %rdx, %rcx");
        self.store_ind(ty);
        self.e("movq %rdx, %rax");
    }

    fn cast(&mut self, from: &Type, to: &Type) {
        let from_d = is_double_ty(from);
        let to_d = is_double_ty(to);
        match (from_d, to_d) {
            (true, false) if matches!(to, Type::Bool) => {
                // Floating value -> _Bool: true unless it compares equal to 0.
                self.e("movq %rax, %xmm0");
                self.e("pxor %xmm1, %xmm1");
                self.e("ucomisd %xmm1, %xmm0");
                self.e("setne %al");
                self.e("setp %cl");
                self.e("orb %cl, %al");
                self.e("movzbq %al, %rax");
            }
            (true, false) => {
                self.e("movq %rax, %xmm0");
                self.e("cvttsd2si %xmm0, %rax");
            }
            (true, true) => {}
            (false, true) => {
                self.e("cvtsi2sd %rax, %xmm0");
                self.e("movq %xmm0, %rax");
            }
            (false, false) => match to {
                Type::I8 => self.e("movsbq %al, %rax"),
                Type::U8 => self.e("movzbq %al, %rax"),
                Type::I16 => self.e("movswq %ax, %rax"),
                Type::U16 => self.e("movzwq %ax, %rax"),
                Type::I32 => self.e("movslq %eax, %rax"),
                Type::U32 => self.e("movl %eax, %eax"),
                Type::I64 | Type::U64 | Type::Ptr(_) => match from {
                    Type::I8 => self.e("movsbq %al, %rax"),
                    Type::U8 | Type::Bool => self.e("movzbq %al, %rax"),
                    Type::I16 => self.e("movswq %ax, %rax"),
                    Type::U16 => self.e("movzwq %ax, %rax"),
                    Type::I32 => self.e("movslq %eax, %rax"),
                    Type::U32 => self.e("movl %eax, %eax"),
                    _ => {}
                },
                _ => {}
            },
        }
    }

    fn label(&mut self, l: &str) {
        self.e(format!("{}:", l));
    }
    fn jmp(&mut self, l: &str) {
        self.e(format!("jmp {}", l));
    }
    fn jmp_acc(&mut self) {
        self.e("jmp *%rax");
    }
    fn jump_if_zero(&mut self, l: &str) {
        self.e("testq %rax, %rax");
        self.e(format!("je {}", l));
    }
    fn jump_if_nonzero(&mut self, l: &str) {
        self.e("testq %rax, %rax");
        self.e(format!("jne {}", l));
    }

    fn call_pre(&mut self, args: &[Arg], sp_off: usize, _varargs: bool, _indirect: bool) -> usize {
        let stack = plan(args).nstack * 8;
        // `sp_off` counts bytes already pushed by enclosing expressions/calls
        // (e.g. an earlier argument of an outer call). Reserve the outgoing
        // stack arguments plus as much padding as needed so that %rsp is
        // 16-byte aligned at the `call` instruction. Saved callee registers
        // pushed in the prologue shift the base by (8*nregs) mod 16.
        let base = (8 * self.nregs) % 16 + if self.no_frame { 8 } else { 0 };
        let pad = (sp_off + base + 16 - (stack % 16)) % 16;
        let r = stack + pad;
        self.reserved_stack.push(r);
        if r > 0 {
            self.e(format!("subq ${}, %rsp", r));
        }
        r
    }

    fn call_direct(&mut self, name: &str, args: &[Arg], _varargs: bool) {
        let p = plan(args);
        let n = args.len();
        // Lane sizes: _Decimal128 is one 16-byte SSE lane, others 8.
        let sizes: Vec<usize> = args
            .iter()
            .map(|a| {
                if matches!(a.ty, Type::Decimal128)
                    || (matches!(a.ty, Type::Vector(..)) && crate::ast::type_size(&a.ty) == 16)
                {
                    16
                } else {
                    8
                }
            })
            .collect();
        let total: usize = sizes.iter().sum();
        let mut off = total;
        for i in 0..n {
            off -= sizes[i];
            let src = off;
            if let Some(k) = p.sse[i] {
                if matches!(args[i].ty, Type::Decimal128)
                    || (matches!(args[i].ty, Type::Vector(..))
                        && crate::ast::type_size(&args[i].ty) == 16)
                {
                    self.e(format!("movups {}(%rsp), %xmm{}", src, k));
                } else {
                    self.e(format!("movq {}(%rsp), %xmm{}", src, k));
                }
            } else if let Some(k) = p.int[i] {
                self.e(format!("movq {}(%rsp), %{}", src, REGS[k]));
            } else if let Some(j) = p.stack[i] {
                self.e(format!("movq {}(%rsp), %rax", src));
                self.e(format!("movq %rax, {}(%rsp)", total + 8 * j));
            }
        }
        if total > 0 {
            self.e(format!("addq ${}, %rsp", total));
        }
        let nsse = p.sse.iter().filter(|x| x.is_some()).count();
        if nsse > 0 {
            self.e(format!("movb ${}, %al", nsse));
        }
        self.e(format!("call {}", name));
        let r = self.reserved_stack.pop().unwrap_or(0);
        if r > 0 {
            self.e(format!("addq ${}, %rsp", r));
        }
    }

    fn call_indirect(&mut self, args: &[Arg], _varargs: bool) {
        let p = plan(args);
        let n = args.len();
        let sizes: Vec<usize> = args
            .iter()
            .map(|a| {
                if matches!(a.ty, Type::Decimal128)
                    || (matches!(a.ty, Type::Vector(..)) && crate::ast::type_size(&a.ty) == 16)
                {
                    16
                } else {
                    8
                }
            })
            .collect();
        let total: usize = sizes.iter().sum();
        let mut off = total;
        for i in 0..n {
            off -= sizes[i];
            let src = off;
            if let Some(k) = p.sse[i] {
                if matches!(args[i].ty, Type::Decimal128)
                    || (matches!(args[i].ty, Type::Vector(..))
                        && crate::ast::type_size(&args[i].ty) == 16)
                {
                    self.e(format!("movups {}(%rsp), %xmm{}", src, k));
                } else {
                    self.e(format!("movq {}(%rsp), %xmm{}", src, k));
                }
            } else if let Some(k) = p.int[i] {
                self.e(format!("movq {}(%rsp), %{}", src, REGS[k]));
            } else if let Some(j) = p.stack[i] {
                self.e(format!("movq {}(%rsp), %rax", src));
                self.e(format!("movq %rax, {}(%rsp)", total + 8 * j));
            }
        }
        if total > 0 {
            self.e(format!("addq ${}, %rsp", total));
        }
        let r = self.reserved_stack.pop().unwrap_or(0);
        self.e(format!("movq {}(%rsp), %r11", r));
        let nsse = p.sse.iter().filter(|x| x.is_some()).count();
        if nsse > 0 {
            self.e(format!("movb ${}, %al", nsse));
        }
        self.e("call *%r11");
        self.e(format!("addq ${}, %rsp", r + 8));
    }

    fn after_call(&mut self, ret: &Type) {
        if matches!(ret, Type::Vector(..)) {
            // Result already in %xmm0.
            return;
        }
        if matches!(ret, Type::Decimal128) {
            self.e("subq $16, %rsp");
            self.e("movups %xmm0, (%rsp)");
            self.e("movq %rsp, %rax");
            return;
        }
        if matches!(ret, Type::Decimal64) {
            self.e("movq %xmm0, %rax");
            return;
        }
        if matches!(ret, Type::Decimal32) {
            self.e("movd %xmm0, %eax");
            return;
        }
        if matches!(ret, Type::I128 | Type::U128) {
            self.e("pushq %rdx");
            self.e("pushq %rax");
            self.e("leaq (%rsp), %rax");
            return;
        }
        if let Type::Complex(el) = ret {
            // Result pair in %xmm0/%xmm1 (or packed %xmm0 for float
            // complex): materialize a stack temp, acc = its address.
            match el.as_ref() {
                Type::F64 => {
                    self.e("movq %xmm1, %rax");
                    self.e("pushq %rax");
                    self.e("movq %xmm0, %rax");
                    self.e("pushq %rax");
                    self.e("leaq (%rsp), %rax");
                }
                Type::F32 => {
                    self.e("movq %xmm0, %rax");
                    self.e("pushq %rax");
                    self.e("leaq (%rsp), %rax");
                }
                Type::F80 => {
                    // SysV: real in %st(0), imag in %st(1) on return.
                    self.e("subq $32, %rsp");
                    self.e("fstpt (%rsp)");
                    self.e("fstpt 16(%rsp)");
                    self.e("movq %rsp, %rax");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
            return;
        }
        if matches!(ret, Type::F80) {
            self.f80_after_call();
            return;
        }
        if is_sse(ret) {
            self.e("movq %xmm0, %rax");
        } else if matches!(ret, Type::F32) {
            // SysV returns `float` as a 32-bit value in %xmm0.
            self.e("cvtss2sd %xmm0, %xmm0");
            self.e("movq %xmm0, %rax");
        }
    }

    fn ret(&mut self, ret: &Type) {
        if matches!(ret, Type::Struct { .. }) {
            // Register-returned struct: acc = address of the value.
            // Return registers: INTEGER lanes in %rax/%rdx, SSE in %xmm.
            let lanes = crate::ast::type_size(ret).div_ceil(8);
            let (mut si, mut ic) = (0usize, 0usize);
            self.e("movq %rax, %r10");
            for k in 0..lanes {
                if crate::ast::chunk_float_ty(ret, k).is_some() {
                    self.e(format!("movq {}(%r10), %xmm{}", 8 * k, si));
                    si += 1;
                } else {
                    // Register-returned structs have at most two INTEGER
                    // lanes; ignore extras rather than panic.
                    if ic < 2 {
                        let reg = ["%rax", "%rdx"][ic];
                        self.e(format!("movq {}(%r10), {}", 8 * k, reg));
                    }
                    ic += 1;
                }
            }
        } else if matches!(ret, Type::I128 | Type::U128) {
            self.e("movq 8(%rax), %rdx");
            self.e("movq (%rax), %rax");
        } else if matches!(ret, Type::Vector(..)) {
            // Value already in %xmm0.
        } else if matches!(ret, Type::Decimal128) {
            self.e("movups (%rax), %xmm0");
        } else if matches!(ret, Type::Decimal64) {
            self.e("movq %rax, %xmm0");
        } else if matches!(ret, Type::Decimal32) {
            self.e("movd %eax, %xmm0");
        } else if let Type::Complex(el) = ret {
            // acc = address of the complex temp.
            match el.as_ref() {
                Type::F64 => {
                    self.e("movq 8(%rax), %xmm1");
                    self.e("movq (%rax), %xmm0");
                }
                Type::F32 => {
                    self.e("movq (%rax), %rax");
                    self.e("movq %rax, %xmm0");
                }
                Type::F80 => {
                    // SysV: real in %st(0), imag in %st(1) on return.
                    self.e("fldt (%rax)");
                    self.e("fldt 16(%rax)");
                    self.e("fxch %st(1)");
                }
                _ => panic!("complex return of this element type is not supported"),
            }
        } else if is_sse(ret) {
            self.e("movq %rax, %xmm0");
        } else if matches!(ret, Type::F32) {
            self.e("movq %rax, %xmm0");
            self.e("cvtsd2ss %xmm0, %xmm0");
        }
        if self.no_frame {
            for i in (0..self.nconst_regs).rev() {
                self.e(format!("movups (%rsp), %xmm{}", 12 + i));
                self.e("addq $16, %rsp");
            }
            for r in CREGS.iter().take(self.nregs).rev() {
                self.e(format!("popq {}", r));
            }
        } else if self.nregs > 0 || self.nconst_regs > 0 {
            self.e(format!(
                "leaq -{}(%rbp), %rsp",
                self.frame + 8 * self.nregs + 16 * self.nconst_regs
            ));
            for i in (0..self.nconst_regs).rev() {
                self.e(format!("movups (%rsp), %xmm{}", 12 + i));
                self.e("addq $16, %rsp");
            }
            for r in CREGS.iter().take(self.nregs).rev() {
                self.e(format!("popq {}", r));
            }
            // Saved registers live below the locals, so just drop the
            // whole frame.
            self.e("movq %rbp, %rsp");
        } else {
            self.e("movq %rbp, %rsp");
        }
        if !self.no_frame {
            self.e("popq %rbp");
        }
        self.e("ret");
    }

    fn nregs(&self) -> usize {
        CREGS.len()
    }
    fn supports_tail_call(&self) -> bool {
        true
    }
    fn tail_call(&mut self, name: &str) {
        if self.no_frame {
            for i in (0..self.nconst_regs).rev() {
                self.e(format!("movups (%rsp), %xmm{}", 12 + i));
                self.e("addq $16, %rsp");
            }
            for r in CREGS.iter().take(self.nregs).rev() {
                self.e(format!("popq {}", r));
            }
        } else if self.nregs > 0 || self.nconst_regs > 0 {
            self.e(format!(
                "leaq -{}(%rbp), %rsp",
                self.frame + 8 * self.nregs + 16 * self.nconst_regs
            ));
            for i in (0..self.nconst_regs).rev() {
                self.e(format!("movups (%rsp), %xmm{}", 12 + i));
                self.e("addq $16, %rsp");
            }
            for r in CREGS.iter().take(self.nregs).rev() {
                self.e(format!("popq {}", r));
            }
            self.e("movq %rbp, %rsp");
        } else {
            self.e("movq %rbp, %rsp");
        }
        if !self.no_frame {
            self.e("popq %rbp");
        }
        self.e(format!("jmp {}@PLT", name));
    }
    fn nfregs(&self) -> usize {
        FREGS.len()
    }
    fn set_nregs(&mut self, n: usize) {
        self.nregs = n;
    }
    fn set_nfregs(&mut self, n: usize) {
        self.nfregs = n;
    }
    fn reg_load(&mut self, i: usize) {
        self.e(format!("movq {}, %rax", CREGS[i]));
    }
    fn reg_store(&mut self, i: usize) {
        self.e(format!("movq %rax, {}", CREGS[i]));
    }
    fn reg_add_const(&mut self, i: usize, delta: i64) {
        match delta {
            1 => self.e(format!("incq {}", CREGS[i])),
            -1 => self.e(format!("decq {}", CREGS[i])),
            _ => self.e(format!("addq ${}, {}", delta, CREGS[i])),
        }
    }

    fn freg_load(&mut self, i: usize) {
        self.e(format!("movq {}, %rax", FREGS[i]));
    }
    fn freg_store(&mut self, i: usize) {
        self.e(format!("movq %rax, {}", FREGS[i]));
    }
    fn freg_save(&mut self, i: usize, slot: usize) {
        self.e(format!("movq {}, -{}(%rbp)", FREGS[i], slot));
    }
    fn freg_restore(&mut self, i: usize, slot: usize) {
        self.e(format!("movq -{}(%rbp), {}", slot, FREGS[i]));
    }
    fn alloca(&mut self) {
        self.e("addq $15, %rax");
        self.e("andq $-16, %rax");
        self.e("subq %rax, %rsp");
        self.e("movq %rsp, %rax");
    }
    fn stack_restore(&mut self) {
        self.e("movq %rax, %rsp");
    }

    fn f32_round(&mut self) {
        self.e("movq %rax, %xmm0");
        self.e("cvtsd2ss %xmm0, %xmm0");
        self.e("cvtss2sd %xmm0, %xmm0");
        self.e("movq %xmm0, %rax");
    }

    fn bool_normalize(&mut self) {
        self.e("testq %rax, %rax");
        self.e("setne %al");
        self.e("movzbq %al, %rax");
    }
    // ---- x87 long double ----
    fn f80_supported(&self) -> bool {
        true
    }

    fn f80_copy_to_temp(&mut self) {
        self.e("subq $16, %rsp");
        self.e("movq (%rax), %rcx");
        self.e("movq %rcx, (%rsp)");
        self.e("movq 8(%rax), %rcx");
        self.e("movq %rcx, 8(%rsp)");
        self.e("movq %rsp, %rax");
    }

    fn f80_binop(&mut self, op: BinOp) {
        // Layout: [rhs_addr][rhs_temp 16][lhs_addr][lhs_temp 16].
        // GNU as names the explicit-operand x87 forms with the operands
        // reversed relative to Intel, so load rhs first then lhs; fsubp and
        // fdivp then compute lhs - rhs and lhs / rhs.
        self.e("movq (%rsp), %rax");
        self.e("fldt (%rax)");
        self.e("movq 24(%rsp), %rax");
        self.e("fldt (%rax)");
        let ins = match op {
            BinOp::Add => "faddp %st, %st(1)",
            BinOp::Sub => "fsubp %st, %st(1)",
            BinOp::Mul => "fmulp %st, %st(1)",
            BinOp::Div => "fdivp %st, %st(1)",
            _ => "faddp %st, %st(1)",
        };
        self.e(ins);
        self.e("addq $48, %rsp");
        self.e("subq $16, %rsp");
        self.e("fstpt (%rsp)");
        self.e("movq %rsp, %rax");
    }

    fn f80_cmp(&mut self, op: BinOp) {
        self.e("movq 24(%rsp), %rax");
        self.e("fldt (%rax)");
        self.e("movq (%rsp), %rax");
        self.e("fldt (%rax)");
        // st0 = rhs, st1 = lhs: flags describe rhs ? lhs.
        self.e("fucomip %st(1), %st");
        self.e("fstp %st(0)");
        match op {
            BinOp::Lt => self.e("seta %al"),
            BinOp::Le => self.e("setae %al"),
            BinOp::Gt => self.e("setb %al"),
            BinOp::Ge => self.e("setbe %al"),
            BinOp::Eq => {
                self.e("sete %al");
                self.e("setnp %cl");
                self.e("andb %cl, %al");
            }
            BinOp::Ne => {
                self.e("setne %al");
                self.e("setp %cl");
                self.e("orb %cl, %al");
            }
            _ => self.e("setne %al"),
        }
        self.e("movzbq %al, %rax");
        self.e("addq $48, %rsp");
    }

    fn f80_neg(&mut self) {
        self.e("fldt (%rax)");
        self.e("fchs");
        self.e("fstpt (%rax)");
    }

    fn f80_inc(&mut self, inc: bool) {
        self.e("fldt (%rax)");
        self.e("fld1");
        if !inc {
            self.e("fchs");
        }
        self.e("faddp %st, %st(1)");
        self.e("fstpt (%rax)");
    }

    fn f80_from_int(&mut self) {
        self.e("subq $16, %rsp");
        self.e("movq %rax, (%rsp)");
        self.e("fildq (%rsp)");
        self.e("fstpt (%rsp)");
        self.e("movq %rsp, %rax");
    }

    fn f80_from_double(&mut self) {
        self.e("subq $16, %rsp");
        self.e("movq %rax, (%rsp)");
        self.e("fldl (%rsp)");
        self.e("fstpt (%rsp)");
        self.e("movq %rsp, %rax");
    }

    fn f80_to_int(&mut self, _signed: bool) {
        self.e("fldt (%rax)");
        self.e("subq $8, %rsp");
        self.e("fisttpq (%rsp)");
        self.e("movq (%rsp), %rax");
        self.e("addq $8, %rsp");
        self.e("addq $16, %rsp");
    }

    fn f80_to_double(&mut self) {
        self.e("fldt (%rax)");
        self.e("subq $8, %rsp");
        self.e("fstpl (%rsp)");
        self.e("movq (%rsp), %rax");
        self.e("addq $8, %rsp");
        self.e("addq $16, %rsp");
    }

    fn f80_store_ind(&mut self) {
        // acc = dst; (%rsp) = source temporary address
        self.e("movq (%rsp), %rcx");
        self.e("fldt (%rcx)");
        self.e("fstpt (%rax)");
        self.e("addq $8, %rsp");
        self.e("movq %rsp, %rax");
    }

    fn f80_arg_push(&mut self) {
        // acc = temp address == %rsp
        self.e("movq (%rax), %rcx");
        self.e("movq 8(%rax), %rdx");
        self.e("addq $16, %rsp");
        self.e("pushq %rcx");
        self.e("pushq %rdx");
    }

    fn f80_return(&mut self) {
        self.e("fldt (%rax)");
        self.e("addq $16, %rsp");
    }

    fn f80_after_call(&mut self) {
        self.e("subq $16, %rsp");
        self.e("fstpt (%rsp)");
        self.e("movq %rsp, %rax");
    }

    fn f80_store_below(&mut self) {
        // [result_temp 16][dst_addr 8]
        self.e("movq 16(%rsp), %rax");
        self.e("fldt (%rsp)");
        self.e("fstpt (%rax)");
        self.e("movq (%rsp), %rcx");
        self.e("movq 8(%rsp), %rdx");
        self.e("addq $8, %rsp");
        self.e("movq %rcx, (%rsp)");
        self.e("movq %rdx, 8(%rsp)");
        self.e("movq %rsp, %rax");
    }
}
