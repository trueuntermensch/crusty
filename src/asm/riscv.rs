// src/asm/riscv.rs - RISC-V assembler encoder for crusty-emitted assembly.

use super::{split_ops, Asm, Expr, Fix, Kind};
use crate::asm::parse_expr;

fn reg(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let v = match s {
        "zero" => 0,
        "ra" => 1,
        "sp" => 2,
        "gp" => 3,
        "tp" => 4,
        "t0" => 5,
        "t1" => 6,
        "t2" => 7,
        "s0" | "fp" => 8,
        "s1" => 9,
        "a0" => 10,
        "a1" => 11,
        "a2" => 12,
        "a3" => 13,
        "a4" => 14,
        "a5" => 15,
        "a6" => 16,
        "a7" => 17,
        "s2" => 18,
        "s3" => 19,
        "s4" => 20,
        "s5" => 21,
        "s6" => 22,
        "s7" => 23,
        "s8" => 24,
        "s9" => 25,
        "s10" => 26,
        "s11" => 27,
        "t3" => 28,
        "t4" => 29,
        "t5" => 30,
        "t6" => 31,
        _ => {
            if let Some(n) = s.strip_prefix('x').and_then(|t| t.parse::<u32>().ok()) {
                if n < 32 {
                    n
                } else {
                    return Err(format!("bad riscv reg {}", s));
                }
            } else {
                return Err(format!("bad riscv reg {}", s));
            }
        }
    };
    Ok(v)
}

fn freg(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let v = match s {
        "ft0" => 0,
        "ft1" => 1,
        "ft2" => 2,
        "ft3" => 3,
        "ft4" => 4,
        "ft5" => 5,
        "ft6" => 6,
        "ft7" => 7,
        "fs0" => 8,
        "fs1" => 9,
        "fa0" => 10,
        "fa1" => 11,
        "fa2" => 12,
        "fa3" => 13,
        "fa4" => 14,
        "fa5" => 15,
        "fa6" => 16,
        "fa7" => 17,
        "fs2" => 18,
        "fs3" => 19,
        "fs4" => 20,
        "fs5" => 21,
        "fs6" => 22,
        "fs7" => 23,
        "fs8" => 24,
        "fs9" => 25,
        "fs10" => 26,
        "fs11" => 27,
        "ft8" => 28,
        "ft9" => 29,
        "ft10" => 30,
        "ft11" => 31,
        _ => {
            if let Some(n) = s.strip_prefix('f').and_then(|t| t.parse::<u32>().ok()) {
                if n < 32 {
                    n
                } else {
                    return Err(format!("bad riscv fp reg {}", s));
                }
            } else {
                return Err(format!("bad riscv fp reg {}", s));
            }
        }
    };
    Ok(v)
}

fn imm12(s: &str) -> Result<i64, String> {
    super::parse_num(s).ok_or_else(|| format!("bad imm {}", s))
}

fn r(op: u32, rd: u32, f3: u32, rs1: u32, rs2: u32, f7: u32) -> u32 {
    (f7 << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}
fn i_type(op: u32, rd: u32, f3: u32, rs1: u32, imm: i64) -> u32 {
    (((imm as u32) & 0xfff) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}
fn s_type(op: u32, f3: u32, rs1: u32, rs2: u32, imm: i64) -> u32 {
    let imm = imm as u32;
    (((imm >> 5) & 0x7f) << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | ((imm & 0x1f) << 7) | op
}
fn b_type(f3: u32, rs1: u32, rs2: u32, imm: i64) -> u32 {
    let imm = imm as u32;
    (((imm >> 12) & 1) << 31)
        | (((imm >> 5) & 0x3f) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (f3 << 12)
        | (((imm >> 1) & 0xf) << 8)
        | (((imm >> 11) & 1) << 7)
        | 0x63
}
fn u_type(op: u32, rd: u32, imm20: u32) -> u32 {
    ((imm20 & 0xfffff) << 12) | (rd << 7) | op
}
fn j_type(rd: u32, imm: i64) -> u32 {
    let imm = imm as u32;
    (((imm >> 20) & 1) << 31)
        | (((imm >> 1) & 0x3ff) << 21)
        | (((imm >> 11) & 1) << 20)
        | (((imm >> 12) & 0xff) << 12)
        | (rd << 7)
        | 0x6f
}

fn mem_op(s: &str) -> Result<(i64, u32), String> {
    // "8(sp)" / "-16(s0)" / "(a0)"
    let s = s.trim();
    let p = s
        .find('(')
        .ok_or_else(|| format!("bad mem operand {}", s))?;
    let imm_s = s[..p].trim();
    let base = s[p + 1..].trim().trim_end_matches(')');
    let imm = if imm_s.is_empty() { 0 } else { imm12(imm_s)? };
    Ok((imm, reg(base)?))
}

fn hi20_of(v: i64) -> u32 {
    (((v as u64).wrapping_add(0x800) >> 12) & 0xfffff) as u32
}
fn lo12_of(v: i64) -> i64 {
    let lo = v & 0xfff;
    if lo >= 0x800 {
        lo - 0x1000
    } else {
        lo
    }
}

fn emit_li32(a: &mut Asm, rd: u32, v: i64) {
    // v is a sign-extended 32-bit value.
    if (-2048..2048).contains(&v) {
        a.emit_u32(i_type(0x13, rd, 0, 0, v));
    } else {
        a.emit_u32(u_type(0x37, rd, hi20_of(v)));
        let lo = lo12_of(v);
        if lo != 0 {
            a.emit_u32(i_type(0x13, rd, 0, rd, lo));
        }
    }
}

/// Emit an `li rd, v` expansion; returns nothing (1..n instructions).
fn emit_li(a: &mut Asm, rd: u32, v: i64) {
    if (-2048..2048).contains(&v) {
        a.emit_u32(i_type(0x13, rd, 0, 0, v));
        return;
    }
    let sext32 = (v as i32) as i64;
    if sext32 == v {
        emit_li32(a, rd, v);
        return;
    }
    // Trailing-zero shortcut (matches the common GNU-assembler shape):
    // load v >> tz (32-bit) then shift left once.
    let tz = (v as u64).trailing_zeros();
    if tz >= 1 {
        let shifted = v >> tz;
        if (shifted as i32) as i64 == shifted {
            emit_li32(a, rd, shifted);
            a.emit_u32(i_type(0x13, rd, 1, rd, tz as i64));
            return;
        }
    }
    // Signed base-4096 digits.
    let mut digits: Vec<i64> = Vec::new();
    let mut x = v as i128;
    while x != 0 {
        // least significant digit in -2048..2047
        // take low 12 bits as signed chunk with borrow:
        let low12 = (x & 0xfff) as i64;
        let d = if low12 >= 2048 { low12 - 4096 } else { low12 };
        digits.push(d);
        x = (x - d as i128) >> 12;
    }
    if digits.is_empty() {
        digits.push(0);
    }
    // Emit from the most significant digit.
    let mut it = digits.iter().rev();
    let top = *it.next().unwrap();
    a.emit_u32(i_type(0x13, rd, 0, 0, top));
    for d in it {
        a.emit_u32(i_type(0x13, rd, 1, rd, 12)); // slli rd, rd, 12
        if *d != 0 {
            a.emit_u32(i_type(0x13, rd, 0, rd, *d));
        }
    }
}

fn branch_fix(a: &mut Asm, off: u64, kind: Kind, target: &str) -> Result<(), String> {
    let e = parse_expr(target)?;
    let sym = e
        .sym
        .ok_or_else(|| format!("branch to immediate {}", target))?;
    let f = a.fix(off, off, 0, 32, kind, sym, e.add, 0);
    a.add_fix(f);
    Ok(())
}

pub fn encode(a: &mut Asm, mn: &str, ops: &[String], _line: &str) -> Result<(), String> {
    if mn.starts_with("c.") {
        if let Some(res) = encode_rvc(a, mn, ops) {
            return res;
        }
    }
    if mn == "fence" {
        let mask = |s: &str| -> u32 {
            let mut m = 0u32;
            for c in s.chars() {
                m |= match c {
                    'i' => 8,
                    'o' => 4,
                    'r' => 2,
                    'w' => 1,
                    _ => 0,
                };
            }
            m
        };
        let (pred, succ) = if ops.len() >= 2 {
            (mask(ops[0].trim()), mask(ops[1].trim()))
        } else {
            (0xf, 0xf)
        };
        a.emit_u32(0x0000000F | (pred << 24) | (succ << 20));
        return Ok(());
    }
    // R-type integer
    let r_int: Option<(u32, u32, u32)> = match mn {
        "add" => Some((0x33, 0, 0)),
        "sub" => Some((0x33, 0, 0x20)),
        "sll" => Some((0x33, 1, 0)),
        "slt" => Some((0x33, 2, 0)),
        "sltu" => Some((0x33, 3, 0)),
        "xor" => Some((0x33, 4, 0)),
        "srl" => Some((0x33, 5, 0)),
        "sra" => Some((0x33, 5, 0x20)),
        "or" => Some((0x33, 6, 0)),
        "and" => Some((0x33, 7, 0)),
        "mul" => Some((0x33, 0, 1)),
        "mulh" => Some((0x33, 1, 1)),
        "mulhsu" => Some((0x33, 2, 1)),
        "mulhu" => Some((0x33, 3, 1)),
        "div" => Some((0x33, 4, 1)),
        "divu" => Some((0x33, 5, 1)),
        "rem" => Some((0x33, 6, 1)),
        "remu" => Some((0x33, 7, 1)),
        "addw" => Some((0x3b, 0, 0)),
        "subw" => Some((0x3b, 0, 0x20)),
        "sllw" => Some((0x3b, 1, 0)),
        "srlw" => Some((0x3b, 5, 0)),
        "sraw" => Some((0x3b, 5, 0x20)),
        "mulw" => Some((0x3b, 0, 1)),
        "divw" => Some((0x3b, 4, 1)),
        "divuw" => Some((0x3b, 5, 1)),
        "remw" => Some((0x3b, 6, 1)),
        "remuw" => Some((0x3b, 7, 1)),
        _ => None,
    };
    if let Some((op, f3, f7)) = r_int {
        a.emit_u32(r(op, reg(&ops[0])?, f3, reg(&ops[1])?, reg(&ops[2])?, f7));
        return Ok(());
    }
    match mn {
        "addi" | "slti" | "sltiu" | "xori" | "ori" | "andi" => {
            let f3 = match mn {
                "addi" => 0,
                "slti" => 2,
                "sltiu" => 3,
                "xori" => 4,
                "ori" => 6,
                _ => 7,
            };
            let e = parse_expr(&ops[2])?;
            if !e.is_num() {
                return Err("symbolic imm in arithmetic".into());
            }
            a.emit_u32(i_type(0x13, reg(&ops[0])?, f3, reg(&ops[1])?, e.add));
            Ok(())
        }
        "addiw" => {
            a.emit_u32(i_type(
                0x1b,
                reg(&ops[0])?,
                0,
                reg(&ops[1])?,
                imm12(&ops[2])?,
            ));
            Ok(())
        }
        "slli" | "srli" | "srai" | "slliw" | "srliw" | "sraiw" => {
            let word = mn.ends_with('w');
            let sh = imm12(&ops[2])? as u32;
            let (op, f3) = if word {
                (0x1b, 1)
            } else if mn == "slli" {
                (0x13, 1)
            } else {
                (0x13, 5)
            };
            let top: u32 = if mn.starts_with("sra") { 0x400 } else { 0 };
            let imm = top | (sh & (if word { 0x1f } else { 0x3f }));
            a.emit_u32(i_type(op, reg(&ops[0])?, f3, reg(&ops[1])?, imm as i64));
            Ok(())
        }
        "lb" | "lh" | "lw" | "lbu" | "lhu" | "lwu" | "ld" => {
            let f3 = match mn {
                "lb" => 0,
                "lh" => 1,
                "lw" => 2,
                "ld" => 3,
                "lbu" => 4,
                "lhu" => 5,
                _ => 6,
            };
            let (imm, rs1) = mem_op(&ops[1])?;
            a.emit_u32(i_type(0x03, reg(&ops[0])?, f3, rs1, imm));
            Ok(())
        }
        "sb" | "sh" | "sw" | "sd" => {
            let f3 = match mn {
                "sb" => 0,
                "sh" => 1,
                "sw" => 2,
                _ => 3,
            };
            let (imm, rs1) = mem_op(&ops[1])?;
            a.emit_u32(s_type(0x23, f3, rs1, reg(&ops[0])?, imm));
            Ok(())
        }
        "beq" | "bne" | "blt" | "bge" | "bltu" | "bgeu" | "beqz" | "bnez" | "bgt" | "bgeu2"
        | "ble" | "bgtu" | "bleu" => {
            let (f3, rs1, rs2, tgt) = match mn {
                "beqz" => (0, reg(&ops[0])?, 0, &ops[1]),
                "bnez" => (1, reg(&ops[0])?, 0, &ops[1]),
                "bgt" => (4, reg(&ops[1])?, reg(&ops[0])?, &ops[2]),
                "ble" => (5, reg(&ops[1])?, reg(&ops[0])?, &ops[2]),
                "bgtu" => (6, reg(&ops[1])?, reg(&ops[0])?, &ops[2]),
                "bleu" => (7, reg(&ops[1])?, reg(&ops[0])?, &ops[2]),
                _ => {
                    let f3 = match mn {
                        "beq" => 0,
                        "bne" => 1,
                        "blt" => 4,
                        "bge" => 5,
                        "bltu" => 6,
                        _ => 7,
                    };
                    (f3, reg(&ops[0])?, reg(&ops[1])?, &ops[2])
                }
            };
            let off = a.emit_u32(b_type(f3, rs1, rs2, 0));
            branch_fix(a, off, Kind::RvBranch, tgt)
        }
        "jal" => {
            let (rd, tgt) = if ops.len() == 1 {
                (1, &ops[0])
            } else {
                (reg(&ops[0])?, &ops[1])
            };
            let off = a.emit_u32(j_type(rd, 0));
            branch_fix(a, off, Kind::RvJal, tgt)
        }
        "jalr" => {
            if ops.len() == 1 {
                a.emit_u32(i_type(0x67, 1, 0, reg(&ops[0])?, 0));
            } else if ops.len() == 2 {
                // `jalr rd, (rs)` GNU form not expected
                let (imm, rs1) = mem_op(&ops[1])?;
                a.emit_u32(i_type(0x67, reg(&ops[0])?, 0, rs1, imm));
            } else {
                a.emit_u32(i_type(
                    0x67,
                    reg(&ops[0])?,
                    0,
                    reg(&ops[1])?,
                    imm12(&ops[2])?,
                ));
            }
            Ok(())
        }
        "lui" | "auipc" => {
            let op = if mn == "lui" { 0x37 } else { 0x17 };
            a.emit_u32(u_type(op, reg(&ops[0])?, imm12(&ops[1])? as u32));
            Ok(())
        }
        "la" => {
            let rd = reg(&ops[0])?;
            let e = parse_expr(&ops[1])?;
            let sym = e.sym.ok_or("la needs symbol")?;
            let hi_off = a.emit_u32(u_type(0x17, rd, 0));
            let f1 = a.fix(
                hi_off,
                hi_off,
                12,
                20,
                Kind::RvPcrelHi20,
                sym.clone(),
                e.add,
                0,
            );
            a.add_fix(f1);
            let lo_off = a.emit_u32(i_type(0x13, rd, 0, rd, 0));
            let f2 = a.fix(
                lo_off,
                lo_off,
                20,
                12,
                Kind::RvPcrelLo12,
                sym,
                e.add,
                hi_off,
            );
            a.add_fix(f2);
            Ok(())
        }
        "call" => {
            let e = parse_expr(&ops[0])?;
            let sym = e.sym.ok_or("call needs symbol")?;
            let hi_off = a.emit_u32(u_type(0x17, 1, 0));
            let f = a.fix(hi_off, hi_off, 12, 20, Kind::RvCall, sym, e.add, 0);
            a.add_fix(f);
            a.emit_u32(i_type(0x67, 1, 0, 1, 0));
            Ok(())
        }
        "tail" => {
            let e = parse_expr(&ops[0])?;
            let sym = e.sym.ok_or("tail needs symbol")?;
            let hi_off = a.emit_u32(u_type(0x17, 6, 0));
            let f = a.fix(hi_off, hi_off, 12, 20, Kind::RvCall, sym, e.add, 0);
            a.add_fix(f);
            a.emit_u32(i_type(0x67, 0, 0, 6, 0));
            Ok(())
        }
        "j" => {
            let off = a.emit_u32(j_type(0, 0));
            branch_fix(a, off, Kind::RvJal, &ops[0])
        }
        "ret" => {
            a.emit_u32(i_type(0x67, 0, 0, 1, 0));
            Ok(())
        }
        "nop" => {
            a.emit_u32(i_type(0x13, 0, 0, 0, 0));
            Ok(())
        }
        "mv" => {
            a.emit_u32(i_type(0x13, reg(&ops[0])?, 0, reg(&ops[1])?, 0));
            Ok(())
        }
        "not" => {
            a.emit_u32(i_type(0x13, reg(&ops[0])?, 4, reg(&ops[1])?, -1));
            Ok(())
        }
        "neg" | "negw" => {
            let op = if mn == "negw" { 0x1b } else { 0x13 };
            a.emit_u32(r(op, reg(&ops[0])?, 0, 0, reg(&ops[1])?, 0x20));
            Ok(())
        }
        "seqz" => {
            a.emit_u32(i_type(0x13, reg(&ops[0])?, 3, reg(&ops[1])?, 1));
            Ok(())
        }
        "snez" => {
            a.emit_u32(r(0x33, reg(&ops[0])?, 3, 0, reg(&ops[1])?, 0));
            Ok(())
        }
        "sext.b" | "sext.h" => {
            let rd = reg(&ops[0])?;
            let rs = reg(&ops[1])?;
            a.emit_u32(i_type(0x13, rd, 1, rs, 56));
            a.emit_u32(i_type(0x13, rd, 5, rd, 0x400 | 56));
            Ok(())
        }
        "sext.w" => {
            a.emit_u32(i_type(0x1b, reg(&ops[0])?, 0, reg(&ops[1])?, 0));
            Ok(())
        }
        "zext.b" => {
            a.emit_u32(i_type(0x13, reg(&ops[0])?, 7, reg(&ops[1])?, 0xff));
            Ok(())
        }
        "zext.h" => {
            a.emit_u32(i_type(0x13, reg(&ops[0])?, 7, reg(&ops[1])?, 0xffff));
            Ok(())
        }
        "li" => {
            let rd = reg(&ops[0])?;
            let e = parse_expr(&ops[1])?;
            if e.is_num() {
                emit_li(a, rd, e.add);
                Ok(())
            } else {
                Err("li with symbol not supported".into())
            }
        }
        mn if mn.starts_with("lr.w")
            || mn.starts_with("lr.d")
            || mn.starts_with("sc.w")
            || mn.starts_with("sc.d") =>
        {
            // lr.{w,d}[.aq][.rl] rd, (rs1) ; sc.{w,d}[.aq][.rl] rd, rs2, (rs1)
            let mut parts = mn.split('.');
            let op_name = parts.next().unwrap();
            let sz_name = parts.next().unwrap();
            let ord = parts.next().unwrap_or("");
            let aq: u32 = if ord.contains("aq") { 2 } else { 0 };
            let rl: u32 = if ord.contains("rl") { 1 } else { 0 };
            let w = sz_name == "w";
            let f5 = if op_name == "lr" { 0x02 } else { 0x03 };
            let f3 = if w { 2 } else { 3 };
            let f7 = (f5 << 2) | aq | rl;
            if op_name == "sc" {
                let (_, rs1) = mem_op(&ops[2])?;
                a.emit_u32(r(0x2f, reg(&ops[0])?, f3, rs1, reg(&ops[1])?, f7));
            } else {
                let (_, rs1) = mem_op(&ops[1])?;
                a.emit_u32(r(0x2f, reg(&ops[0])?, f3, rs1, 0, f7));
            }
            Ok(())
        }
        // Floating point
        "fld" | "flw" => {
            let f3 = if mn == "fld" { 3 } else { 2 };
            let (imm, rs1) = mem_op(&ops[1])?;
            a.emit_u32(i_type(0x07, freg(&ops[0])?, f3, rs1, imm));
            Ok(())
        }
        "fsd" | "fsw" => {
            let f3 = if mn == "fsd" { 3 } else { 2 };
            let (imm, rs1) = mem_op(&ops[1])?;
            a.emit_u32(s_type(0x27, f3, rs1, freg(&ops[0])?, imm));
            Ok(())
        }
        "fadd.s" | "fadd.d" | "fsub.s" | "fsub.d" | "fmul.s" | "fmul.d" | "fdiv.s" | "fdiv.d" => {
            let (base, d) = mn.split_once('.').unwrap();
            let fmt: u32 = if d == "d" { 1 } else { 0 };
            let f7base = match base {
                "fadd" => 0,
                "fsub" => 0x04,
                "fmul" => 0x08,
                _ => 0x0c,
            };
            a.emit_u32(r(
                0x53,
                freg(&ops[0])?,
                7,
                freg(&ops[1])?,
                freg(&ops[2])?,
                f7base | fmt,
            ));
            Ok(())
        }
        "fneg.s" | "fneg.d" => {
            let fmt: u32 = if mn.ends_with('d') { 1 } else { 0 };
            let rs = freg(&ops[1])?;
            a.emit_u32(r(0x53, freg(&ops[0])?, 1, rs, rs, 0x10 | fmt));
            Ok(())
        }
        "feq.s" | "feq.d" | "flt.s" | "flt.d" | "fle.s" | "fle.d" => {
            let fmt: u32 = if mn.ends_with('d') { 1 } else { 0 };
            let f3 = match &mn[..3] {
                "fle" => 0,
                "flt" => 1,
                _ => 2,
            };
            a.emit_u32(r(
                0x53,
                reg(&ops[0])?,
                f3,
                freg(&ops[1])?,
                freg(&ops[2])?,
                0x50 | fmt,
            ));
            Ok(())
        }
        "fcvt.s.d" | "fcvt.d.s" => {
            let (out_fmt, in_fmt) = if mn == "fcvt.s.d" {
                (0u32, 1u32)
            } else {
                (1, 0)
            };
            let rm: u32 = if mn == "fcvt.d.s" { 0 } else { 7 };
            let word = (0x08u32 << 27)
                | (out_fmt << 25)
                | (in_fmt << 20)
                | (freg(&ops[1])? << 15)
                | (rm << 12)
                | (freg(&ops[0])? << 7)
                | 0x53;
            a.emit_u32(word);
            Ok(())
        }
        "fcvt.w.d" | "fcvt.w.s" | "fcvt.wu.d" | "fcvt.wu.s" | "fcvt.l.d" | "fcvt.l.s"
        | "fcvt.lu.d" | "fcvt.lu.s" | "fcvt.d.w" | "fcvt.d.wu" | "fcvt.d.l" | "fcvt.d.lu"
        | "fcvt.s.w" | "fcvt.s.wu" | "fcvt.s.l" | "fcvt.s.lu" => {
            // fcvt.X.Y: X = result type, Y = source type
            let parts: Vec<&str> = mn.trim_start_matches("fcvt.").split('.').collect();
            // mn here is like "fcvt.w.d" -> trim gives "w.d"
            let (to, from) = if parts.len() == 2 {
                (parts[0], parts[1])
            } else {
                ("", "")
            };
            let to_int = matches!(to, "w" | "wu" | "l" | "lu");
            let out_word = |rd: u32, rs: u32| -> u32 {
                if to_int {
                    let fmt: u32 = if from == "d" { 1 } else { 0 };
                    let tocode = match to {
                        "w" => 0,
                        "wu" => 1,
                        "l" => 2,
                        _ => 3,
                    };
                    // [31:27]=11000 [26:25]=fmt [24:20]=dest type [19:15]=rs [14:12]=rm(7=RTZ)
                    (0x18u32 << 27)
                        | (fmt << 25)
                        | (tocode << 20)
                        | (rs << 15)
                        | (7 << 12)
                        | (rd << 7)
                        | 0x53
                } else {
                    let fmt: u32 = if to == "d" { 1 } else { 0 };
                    let rs2 = match from {
                        "w" => 0,
                        "wu" => 1,
                        "l" => 2,
                        _ => 3,
                    };
                    // [31:27]=11010 [26:25]=fmt [24:20]=from [19:15]=rs1(int reg) [14:12]=rm(7)
                    (0x1au32 << 27)
                        | (fmt << 25)
                        | (rs2 << 20)
                        | (rs << 15)
                        | (7 << 12)
                        | (rd << 7)
                        | 0x53
                }
            };
            if to_int {
                a.emit_u32(out_word(reg(&ops[0])?, freg(&ops[1])?));
            } else {
                a.emit_u32(out_word(freg(&ops[0])?, reg(&ops[1])?));
            }
            Ok(())
        }
        "fmv.x.d" | "fmv.x.w" => {
            let fmt: u32 = if mn.ends_with('d') { 1 } else { 0 };
            let f7 = 0x38 << 1; // 11100 ..
            let _ = f7;
            // [31:25]=1110 00f? FMV.X: funct7 = 1110001 (d) / 1110000 (w)
            let w = ((0x70 | fmt) << 25) | (freg(&ops[1])? << 15) | (reg(&ops[0])? << 7) | 0x53;
            a.emit_u32(w);
            Ok(())
        }
        "fmv.d.x" | "fmv.s.x" | "fmv.w.x" => {
            let fmt: u32 = if mn.contains(".d.") { 1 } else { 0 };
            // FMV.X.D -> DNX: funct7 = 1111001 (d) / 1111000 (s/w)
            let w = ((0x78 | fmt) << 25) | (reg(&ops[1])? << 15) | (freg(&ops[0])? << 7) | 0x53;
            a.emit_u32(w);
            Ok(())
        }
        "fmv.d" | "fmv.s" => {
            let fmt: u32 = if mn.ends_with('d') { 1 } else { 0 };
            let rs = freg(&ops[1])?;
            // fsgnj.fmt rd, rs, rs (funct3=0)
            a.emit_u32(r(0x53, freg(&ops[0])?, 0, rs, rs, (0x10 << 1) | fmt));
            Ok(())
        }
        _ => Err(format!("unsupported riscv instruction {}", mn)),
    }
}

fn get_word(a: &Asm, sec: usize, off: u64) -> u32 {
    let d = &a.secs[sec].data;
    let o = off as usize;
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}
fn put_word(a: &mut Asm, sec: usize, off: u64, w: u32) {
    let o = off as usize;
    a.secs[sec].data[o..o + 4].copy_from_slice(&w.to_le_bytes());
}
fn set_bits(w: u32, bits: u32, len: u32, val: u32) -> u32 {
    let mask = (((1u64 << len) - 1) as u32) << bits;
    (w & !mask) | ((val << bits) & mask)
}

pub fn patch_local(a: &mut Asm, f: &Fix, target_off: u64) -> Result<bool, String> {
    let soff = (target_off as i64) + f.add;
    match f.kind {
        Kind::RvBranch => {
            let disp = (soff - f.off as i64) as u32;
            let mut w = get_word(a, f.sec, f.field_off);
            w = set_bits(w, 31, 1, (disp >> 12) & 1);
            w = set_bits(w, 25, 6, (disp >> 5) & 0x3f);
            w = set_bits(w, 8, 4, (disp >> 1) & 0xf);
            w = set_bits(w, 7, 1, (disp >> 11) & 1);
            put_word(a, f.sec, f.field_off, w);
            Ok(true)
        }
        Kind::RvJal => {
            let disp = (soff - f.off as i64) as u32;
            let mut w = get_word(a, f.sec, f.field_off);
            w = set_bits(w, 31, 1, (disp >> 20) & 1);
            w = set_bits(w, 21, 10, (disp >> 1) & 0x3ff);
            w = set_bits(w, 20, 1, (disp >> 11) & 1);
            w = set_bits(w, 12, 8, (disp >> 12) & 0xff);
            put_word(a, f.sec, f.field_off, w);
            Ok(true)
        }
        Kind::RvPcrelHi20 => {
            let v = soff - f.off as i64;
            let w = get_word(a, f.sec, f.field_off);
            put_word(a, f.sec, f.field_off, set_bits(w, 12, 20, hi20_of(v)));
            Ok(true)
        }
        Kind::RvPcrelLo12 => {
            let v = soff - f.aux as i64;
            let w = get_word(a, f.sec, f.field_off);
            put_word(
                a,
                f.sec,
                f.field_off,
                set_bits(w, 20, 12, (lo12_of(v) as u32) & 0xfff),
            );
            Ok(true)
        }
        Kind::RvCall => {
            let v = soff - f.off as i64;
            let w1 = get_word(a, f.sec, f.field_off);
            put_word(a, f.sec, f.field_off, set_bits(w1, 12, 20, hi20_of(v)));
            let w2 = get_word(a, f.sec, f.field_off + 4);
            put_word(
                a,
                f.sec,
                f.field_off + 4,
                set_bits(w2, 20, 12, (lo12_of(v) as u32) & 0xfff),
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn reloc(f: &Fix) -> (u32, i64) {
    match f.kind {
        Kind::Abs32 => (1, 0),
        Kind::Abs64 => (2, 0),
        Kind::PcRel32 => (57, 0), // R_RISCV_32_PCREL
        Kind::RvHi20 => (26, 0),
        Kind::RvLo12I => (27, 0),
        Kind::RvLo12S => (28, 0),
        Kind::RvPcrelHi20 => (23, 0),
        Kind::RvPcrelLo12 => (24, 0),
        Kind::RvCall => (19, 0),
        Kind::RvJal => (17, 0),
        Kind::RvBranch => (16, 0),
        _ => (0, 0),
    }
}

// silence unused helper warning for split_ops import in some builds
#[allow(dead_code)]
fn _unused(_: &[String]) {
    let _ = split_ops("");
    let _ = Expr::num(0);
}

fn rvc_creg(s: &str) -> Result<u32, String> {
    let r = reg(s)?;
    if (8..=15).contains(&r) {
        Ok(r - 8)
    } else {
        Err(format!(
            "RVC compressed register must be x8..x15, got {}",
            s
        ))
    }
}

fn rvc_imm(s: &str) -> Result<i64, String> {
    let t = s.trim();
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).map_err(|_| format!("bad RVC imm: {}", s))
    } else if let Some(h) = t.strip_prefix("-0x").or_else(|| t.strip_prefix("-0X")) {
        i64::from_str_radix(h, 16)
            .map(|v| -v)
            .map_err(|_| format!("bad RVC imm: {}", s))
    } else {
        t.parse::<i64>().map_err(|_| format!("bad RVC imm: {}", s))
    }
}

fn rvc_mem(s: &str) -> Result<(u32, i64), String> {
    let t = s.trim();
    let open = t.find('(').ok_or_else(|| format!("bad RVC mem: {}", s))?;
    let close = t.rfind(')').ok_or_else(|| format!("bad RVC mem: {}", s))?;
    let off_s = t[..open].trim();
    let off = if off_s.is_empty() { 0 } else { rvc_imm(off_s)? };
    let r = reg(&t[open + 1..close])?;
    Ok((r, off))
}

fn encode_rvc(a: &mut Asm, mn: &str, ops: &[String]) -> Option<Result<(), String>> {
    let emit16 = |a: &mut Asm, w: u16| -> Result<(), String> {
        a.emit(&w.to_le_bytes());
        Ok(())
    };
    Some(match mn {
        "c.nop" => emit16(a, 0x0001),
        "c.ebreak" => emit16(a, 0x9002),
        "c.jr" => (|| {
            let rs1 = reg(&ops[0])?;
            emit16(a, 0x8002 | ((rs1 as u16) << 7))
        })(),
        "c.jalr" => (|| {
            let rs1 = reg(&ops[0])?;
            emit16(a, 0x9002 | ((rs1 as u16) << 7))
        })(),
        "c.mv" => (|| {
            let rd = reg(&ops[0])?;
            let rs2 = reg(&ops[1])?;
            emit16(a, 0x8002 | ((rd as u16) << 7) | ((rs2 as u16) << 2))
        })(),
        "c.add" => (|| {
            let rd = reg(&ops[0])?;
            let rs2 = reg(&ops[1])?;
            emit16(a, 0x9002 | ((rd as u16) << 7) | ((rs2 as u16) << 2))
        })(),
        "c.sub" | "c.xor" | "c.or" | "c.and" => (|| {
            let rd = rvc_creg(&ops[0])? as u16;
            let rs2 = rvc_creg(&ops[1])? as u16;
            let f2 = match mn {
                "c.sub" => 0,
                "c.xor" => 1,
                "c.or" => 2,
                _ => 3,
            };
            emit16(a, 0x8c01 | (rd << 7) | (f2 << 5) | (rs2 << 2))
        })(),
        "c.li" | "c.addi" | "c.addiw" => (|| {
            let rd = reg(&ops[0])? as u16;
            let imm = rvc_imm(&ops[1])? as u16;
            let op3 = match mn {
                "c.addi" => 0u16,
                "c.addiw" => 1u16,
                _ => 2u16,
            };
            let b5 = (imm >> 5) & 1;
            let b4_0 = imm & 0x1f;
            emit16(a, (op3 << 13) | (b5 << 12) | (rd << 7) | (b4_0 << 2) | 0x1)
        })(),
        "c.lui" => (|| {
            let rd = reg(&ops[0])? as u16;
            let imm = rvc_imm(&ops[1])? as u16;
            let b17 = (imm >> 5) & 1;
            let b16_12 = imm & 0x1f;
            emit16(a, 0x6001 | (b17 << 12) | (rd << 7) | (b16_12 << 2))
        })(),
        "c.addi16sp" => (|| {
            let imm = rvc_imm(ops.last().map(|s| s.as_str()).unwrap_or("0"))? as u16;
            let nz9 = (imm >> 9) & 1;
            let nz4 = (imm >> 4) & 1;
            let nz6 = (imm >> 6) & 1;
            let nz8_7 = (imm >> 7) & 3;
            let nz5 = (imm >> 5) & 1;
            emit16(
                a,
                0x6101 | (nz9 << 12) | (nz4 << 6) | (nz6 << 5) | (nz8_7 << 3) | (nz5 << 2),
            )
        })(),
        "c.addi4spn" => (|| {
            let rd = rvc_creg(&ops[0])? as u16;
            let imm = rvc_imm(ops.last().map(|s| s.as_str()).unwrap_or("0"))? as u16;
            let u5_4 = (imm >> 4) & 3;
            let u9_6 = (imm >> 6) & 0xf;
            let u2 = (imm >> 2) & 1;
            let u3 = (imm >> 3) & 1;
            emit16(
                a,
                (u5_4 << 11) | (u9_6 << 7) | (u2 << 6) | (u3 << 5) | (rd << 2),
            )
        })(),
        "c.slli" => (|| {
            let rd = reg(&ops[0])? as u16;
            let sh = rvc_imm(&ops[1])? as u16;
            emit16(
                a,
                0x0002 | (((sh >> 5) & 1) << 12) | (rd << 7) | ((sh & 0x1f) << 2),
            )
        })(),
        "c.srli" | "c.srai" | "c.andi" => (|| {
            let rd = rvc_creg(&ops[0])? as u16;
            let imm = rvc_imm(&ops[1])? as u16;
            let f2 = match mn {
                "c.srli" => 0u16,
                "c.srai" => 1u16,
                _ => 2u16,
            };
            emit16(
                a,
                0x8001 | (((imm >> 5) & 1) << 12) | (f2 << 10) | (rd << 7) | ((imm & 0x1f) << 2),
            )
        })(),
        "c.lw" | "c.sw" => (|| {
            let rd = rvc_creg(&ops[0])? as u16;
            let (rs1_raw, off) = rvc_mem(&ops[1])?;
            if !(8..=15).contains(&rs1_raw) {
                return Err("RVC c.lw/c.sw base must be x8..x15".into());
            }
            let rs1 = (rs1_raw - 8) as u16;
            let u = off as u16;
            let op3 = if mn == "c.lw" { 2u16 } else { 6u16 };
            emit16(
                a,
                (op3 << 13)
                    | (((u >> 3) & 7) << 10)
                    | (rs1 << 7)
                    | (((u >> 2) & 1) << 6)
                    | (((u >> 6) & 1) << 5)
                    | (rd << 2),
            )
        })(),
        "c.ld" | "c.sd" => (|| {
            let rd = rvc_creg(&ops[0])? as u16;
            let (rs1_raw, off) = rvc_mem(&ops[1])?;
            if !(8..=15).contains(&rs1_raw) {
                return Err("RVC c.ld/c.sd base must be x8..x15".into());
            }
            let rs1 = (rs1_raw - 8) as u16;
            let u = off as u16;
            let op3 = if mn == "c.ld" { 3u16 } else { 7u16 };
            emit16(
                a,
                (op3 << 13)
                    | (((u >> 3) & 7) << 10)
                    | (rs1 << 7)
                    | (((u >> 6) & 3) << 5)
                    | (rd << 2),
            )
        })(),
        "c.lwsp" | "c.ldsp" => (|| {
            let rd = reg(&ops[0])? as u16;
            let (_, off) = rvc_mem(&ops[1])?;
            let u = off as u16;
            if mn == "c.lwsp" {
                emit16(
                    a,
                    0x4002
                        | (((u >> 5) & 1) << 12)
                        | (rd << 7)
                        | (((u >> 2) & 7) << 4)
                        | (((u >> 6) & 3) << 2),
                )
            } else {
                emit16(
                    a,
                    0x6002
                        | (((u >> 5) & 1) << 12)
                        | (rd << 7)
                        | (((u >> 3) & 3) << 5)
                        | (((u >> 6) & 7) << 2),
                )
            }
        })(),
        "c.swsp" | "c.sdsp" => (|| {
            let rs2 = reg(&ops[0])? as u16;
            let (_, off) = rvc_mem(&ops[1])?;
            let u = off as u16;
            if mn == "c.swsp" {
                emit16(
                    a,
                    0xc002 | (((u >> 2) & 0xf) << 9) | (((u >> 6) & 3) << 7) | (rs2 << 2),
                )
            } else {
                emit16(
                    a,
                    0xe002 | (((u >> 3) & 7) << 10) | (((u >> 6) & 7) << 7) | (rs2 << 2),
                )
            }
        })(),
        _ => return None,
    })
}
