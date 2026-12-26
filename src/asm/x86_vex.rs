// src/asm/x86_vex.rs - VEX (AVX, AVX2, FMA3, F16C, BMI1/2, AES/PCLMUL VEX)
// and EVEX (AVX-512F/BW/DQ/VL/VPOPCNTDQ) encoder for the built-in x86 assembler.
//
// Operands are passed in AT&T order on x86-64 (src..., dst) and Intel order on
// i386 (dst, src...). Optional AVX-512 opmask/zeroing decorators `{k1}`..`{k7}`
// and `{z}` are parsed from the destination operand string.

use super::x86::{Disp, Mem, Op};
use super::{Asm, Expr};

/// VEX/EVEX prefix parameters.
#[derive(Clone, Copy)]
struct VexSpec {
    /// Opcode map: 1 = 0F, 2 = 0F38, 3 = 0F3A.
    map: u8,
    /// Mandatory legacy prefix: 0 = none, 1 = 0x66, 2 = 0xF3, 3 = 0xF2.
    pp: u8,
    /// REX.W / VEX.W / EVEX.W bit.
    w: u8,
    /// Primary opcode byte.
    op: u8,
    /// Force EVEX encoding even without zmm / ext regs / mask.
    force_evex: bool,
    /// Override L / L'L when not inferred from register width (Some(0)=128, Some(1)=256, Some(2)=512).
    force_l: Option<u8>,
}

const fn v(map: u8, pp: u8, w: u8, op: u8) -> VexSpec {
    VexSpec {
        map,
        pp,
        w,
        op,
        force_evex: false,
        force_l: None,
    }
}

const fn ve(map: u8, pp: u8, w: u8, op: u8) -> VexSpec {
    VexSpec {
        map,
        pp,
        w,
        op,
        force_evex: true,
        force_l: None,
    }
}

#[derive(Clone, Copy, Default)]
struct MaskDeco {
    /// Opmask register index `0..=7` (`0` = unmasked).
    k: u8,
    /// Zeroing-masking (`{z}`).
    z: bool,
    /// Broadcast (`{1to2}`..`{1to16}`) or SAE (`{sae}`, `{rn-sae}`, ...).
    b_bit: bool,
    /// Rounding-control override for EVEX L'L (`0..=3`).
    ll_override: Option<u8>,
}

/// Strip trailing `{kN}` / `{z}` / `{1toN}` / `{rn-sae}`-style decorators from an operand.
fn strip_deco(s: &str) -> (&str, MaskDeco) {
    let mut rest = s.trim();
    let mut deco = MaskDeco::default();
    loop {
        if let Some(open) = rest.rfind('{') {
            if rest.ends_with('}') && open < rest.len() - 1 {
                let inner = rest[open + 1..rest.len() - 1]
                    .trim()
                    .trim_start_matches('%');
                if inner == "z" {
                    deco.z = true;
                    rest = rest[..open].trim();
                    continue;
                }
                if matches!(inner, "1to2" | "1to4" | "1to8" | "1to16") {
                    deco.b_bit = true;
                    rest = rest[..open].trim();
                    continue;
                }
                match inner {
                    "sae" => {
                        deco.b_bit = true;
                        rest = rest[..open].trim();
                        continue;
                    }
                    "rn-sae" => {
                        deco.b_bit = true;
                        deco.ll_override = Some(0);
                        rest = rest[..open].trim();
                        continue;
                    }
                    "rd-sae" => {
                        deco.b_bit = true;
                        deco.ll_override = Some(1);
                        rest = rest[..open].trim();
                        continue;
                    }
                    "ru-sae" => {
                        deco.b_bit = true;
                        deco.ll_override = Some(2);
                        rest = rest[..open].trim();
                        continue;
                    }
                    "rz-sae" => {
                        deco.b_bit = true;
                        deco.ll_override = Some(3);
                        rest = rest[..open].trim();
                        continue;
                    }
                    _ => {}
                }
                if let Some(num) = inner.strip_prefix('k') {
                    if let Ok(kn) = num.parse::<u8>() {
                        if kn < 8 {
                            deco.k = kn;
                            rest = rest[..open].trim();
                            continue;
                        }
                    }
                }
            }
        }
        break;
    }
    (rest, deco)
}

/// Return `(reg_code_0_to_31, vec_len_l)` where `l` is `0` (128), `1` (256), `2` (512).
fn op_vec_info(op: &Op) -> Option<(u32, u8)> {
    match op {
        Op::Xmm(c) => Some((*c, 0)),
        Op::Ymm(c) => Some((*c, 1)),
        Op::Zmm(c) => Some((*c, 2)),
        _ => None,
    }
}

fn op_code(op: &Op) -> u32 {
    match op {
        Op::Reg(c, _) | Op::Xmm(c) | Op::Ymm(c) | Op::Zmm(c) | Op::K(c) => *c,
        _ => 0,
    }
}

fn op_is_mem(op: &Op) -> bool {
    matches!(op, Op::Mem(_))
}

fn need_evex(spec: VexSpec, ops: &[&Op], l: u8, deco: MaskDeco) -> bool {
    if spec.force_evex
        || l >= 2
        || deco.k != 0
        || deco.z
        || deco.b_bit
        || deco.ll_override.is_some()
    {
        return true;
    }
    for o in ops {
        match o {
            Op::Xmm(c) | Op::Ymm(c) | Op::Zmm(c) if *c >= 16 => return true,
            Op::Zmm(_) => return true,
            _ => {}
        }
    }
    false
}

/// Build ModRM (+ optional SIB) + disp bytes for VEX/EVEX encoding.
/// Returns `(rm_bytes, disp_fix, x_bit, b_bit)`.
fn build_vex_rm(reg: u32, rm: &Op) -> Result<(Vec<u8>, Option<(Disp, u32)>, bool, bool), String> {
    match rm {
        Op::Reg(code, _) | Op::Xmm(code) | Op::Ymm(code) | Op::Zmm(code) | Op::K(code) => {
            let b = (*code & 8) != 0;
            let m = 0xc0 | (((reg & 7) as u8) << 3) | ((*code & 7) as u8);
            Ok((vec![m], None, false, b))
        }
        Op::Mem(mem) => build_vex_mem(reg, mem),
        _ => Err("bad VEX/EVEX r/m operand".into()),
    }
}

fn build_vex_mem(
    reg: u32,
    mem: &Mem,
) -> Result<(Vec<u8>, Option<(Disp, u32)>, bool, bool), String> {
    let mut out = Vec::new();
    let mut x_bit = false;
    let mut b_bit = false;
    if mem.rip {
        let m = (((reg & 7) as u8) << 3) | 5;
        out.push(m);
        return Ok((out, Some((mem.disp.clone(), 4)), false, false));
    }
    let scale_bits: u8 = match mem.scale {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        _ => return Err("bad scale".into()),
    };
    let is_zero = matches!(mem.disp, Disp::Num(0));
    let disp_i8 = match mem.disp {
        Disp::Num(d) => d != 0 && (-128..=127).contains(&d),
        Disp::Sym(_, _) => false,
    };
    let base_code = mem.base.unwrap_or(u32::MAX);
    let idx_code = mem.index.unwrap_or(u32::MAX);
    if mem.base.is_some() && base_code >= 8 {
        b_bit = true;
    }
    if mem.index.is_some() && idx_code >= 8 {
        x_bit = true;
    }
    let needs_sib = mem.index.is_some()
        || mem.base.map(|b| (b & 7) == 4).unwrap_or(false)
        || mem.base.is_none();
    let base_is_bp = mem.base.map(|b| (b & 7) == 5).unwrap_or(false);
    let mod_bits: u8 = if mem.base.is_none() {
        0
    } else if is_zero && !base_is_bp {
        0
    } else if disp_i8 {
        1
    } else {
        2
    };
    let rm_field: u8 = if needs_sib { 4 } else { (base_code & 7) as u8 };
    out.push((mod_bits << 6) | (((reg & 7) as u8) << 3) | rm_field);
    if needs_sib {
        let i = if mem.index.is_some() {
            (idx_code & 7) as u8
        } else {
            4
        };
        let b = if mem.base.is_some() {
            (base_code & 7) as u8
        } else {
            5
        };
        out.push((scale_bits << 6) | (i << 3) | b);
    }
    let disp_info = if mem.base.is_none() {
        Some((mem.disp.clone(), 4))
    } else if mod_bits == 1 {
        if let Disp::Num(d) = mem.disp {
            out.push(d as i8 as u8);
        }
        None
    } else if mod_bits == 2 {
        Some((mem.disp.clone(), 4))
    } else {
        None
    };
    Ok((out, disp_info, x_bit, b_bit))
}

fn emit_disp_and_imm(a: &mut Asm, disp_off: u64, disp: Option<(Disp, u32)>, imm: Option<u8>) {
    if let Some((d, dl)) = disp {
        match d {
            Disp::Num(v) => {
                if dl == 4 {
                    a.emit(&(v as i32).to_le_bytes());
                }
            }
            Disp::Sym(e, kind) => {
                if dl == 4 {
                    a.emit(&[0, 0, 0, 0]);
                    let sym = e.sym.clone().unwrap_or_default();
                    let f = a.fix(disp_off, disp_off, 0, 32, kind, sym, e.add, 0);
                    a.add_fix(f);
                }
            }
        }
    }
    if let Some(im) = imm {
        a.emit(&[im]);
    }
}

/// Emit a VEX or EVEX encoded instruction.
fn emit_vex_or_evex(
    a: &mut Asm,
    spec: VexSpec,
    reg: u32,
    vvvv: u32,
    rm: &Op,
    l: u8,
    deco: MaskDeco,
    use_evex: bool,
    imm: Option<u8>,
) -> Result<(), String> {
    let seg_prefix = match rm {
        Op::Mem(m) if m.seg != 0 => Some(m.seg),
        _ => None,
    };
    let (mut rm_bytes, disp, x_bit, b_bit) = build_vex_rm(reg, rm)?;
    let r_bit = (reg & 8) != 0;
    let r_prime = (reg & 16) != 0;
    let b_ext = matches!(rm, Op::Reg(c, _) | Op::Xmm(c) | Op::Ymm(c) | Op::Zmm(c) if *c >= 16);

    // Compressed disp8*N in EVEX when displacement is an exact multiple of N
    // and fits in signed i8; otherwise upgrade mod=01 to mod=10 disp32.
    let mut evex_disp = disp;
    if use_evex && !rm_bytes.is_empty() && (rm_bytes[0] >> 6) == 1 {
        if let Op::Mem(mem) = rm {
            if let Disp::Num(d) = mem.disp {
                let n_scale: i64 = if deco.b_bit {
                    if spec.w != 0 {
                        8
                    } else {
                        4
                    }
                } else {
                    16i64 << (l.min(2))
                };
                if d % n_scale == 0 && (-128..=127).contains(&(d / n_scale)) {
                    let scaled = (d / n_scale) as i8 as u8;
                    if let Some(last) = rm_bytes.last_mut() {
                        *last = scaled;
                    }
                } else {
                    rm_bytes.pop(); // drop unscaled disp8
                    rm_bytes[0] = (rm_bytes[0] & 0x3f) | 0x80; // mod = 10
                    evex_disp = Some((Disp::Num(d), 4));
                }
            }
        }
    }

    let mut buf = Vec::with_capacity(16);
    if let Some(seg) = seg_prefix {
        buf.push(seg);
    }

    if use_evex {
        let r_inv = (!r_bit) as u8;
        let x_inv = (!x_bit && !b_ext) as u8;
        let b_inv = (!b_bit) as u8;
        let rp_inv = (!r_prime) as u8;
        let vp_inv = ((vvvv & 16) == 0) as u8;
        let vvvv_inv = ((!vvvv) & 0x0f) as u8;
        let eff_l = deco.ll_override.unwrap_or(l);
        let p0 = (r_inv << 7) | (x_inv << 6) | (b_inv << 5) | (rp_inv << 4) | (spec.map & 0x03);
        let p1 = ((spec.w & 1) << 7) | (vvvv_inv << 3) | (1 << 2) | (spec.pp & 0x03);
        let p2 = ((deco.z as u8) << 7)
            | ((eff_l & 0x03) << 5)
            | ((deco.b_bit as u8) << 4)
            | (vp_inv << 3)
            | (deco.k & 0x07);
        buf.push(0x62);
        buf.push(p0);
        buf.push(p1);
        buf.push(p2);
    } else {
        let r_inv = (!r_bit) as u8;
        let x_inv = (!x_bit) as u8;
        let b_inv = (!b_bit) as u8;
        let vvvv_inv = ((!vvvv) & 0x0f) as u8;
        let can_2byte = spec.map == 1 && spec.w == 0 && !x_bit && !b_bit;
        if can_2byte {
            let b1 = (r_inv << 7) | (vvvv_inv << 3) | ((l & 1) << 2) | (spec.pp & 0x03);
            buf.push(0xc5);
            buf.push(b1);
        } else {
            let b1 = (r_inv << 7) | (x_inv << 6) | (b_inv << 5) | (spec.map & 0x1f);
            let b2 = ((spec.w & 1) << 7) | (vvvv_inv << 3) | ((l & 1) << 2) | (spec.pp & 0x03);
            buf.push(0xc4);
            buf.push(b1);
            buf.push(b2);
        }
    }

    buf.push(spec.op);
    buf.extend_from_slice(&rm_bytes);
    let disp_off = a.off() + buf.len() as u64;
    a.emit(&buf);
    emit_disp_and_imm(a, disp_off, evex_disp, imm);
    Ok(())
}

/// Parse an immediate operand (`$N` or `N`) as `u8`.
fn parse_imm8(op: &Op) -> Result<u8, String> {
    match op {
        Op::Imm(Expr { sym: None, add }) => Ok(*add as u8),
        _ => Err("expected immediate byte".into()),
    }
}

/// Infer vector length `L` (`0`=128, `1`=256, `2`=512) from a slice of operands.
fn infer_l(spec: VexSpec, ops: &[&Op]) -> u8 {
    if let Some(fl) = spec.force_l {
        return fl;
    }
    let mut l = 0u8;
    for o in ops {
        if let Some((_, ol)) = op_vec_info(o) {
            if ol > l {
                l = ol;
            }
        }
    }
    l
}

/// Lookup table for standard 3-operand `(src2/rm, src1/vvvv, dst/reg)` AVX/AVX2/FMA/AVX-512 ops.
fn lookup_3op(mn: &str) -> Option<VexSpec> {
    Some(match mn {
        // FP arithmetic (packed & scalar)
        "vaddps" => v(1, 0, 0, 0x58),
        "vaddpd" => v(1, 1, 0, 0x58),
        "vaddss" => v(1, 2, 0, 0x58),
        "vaddsd" => v(1, 3, 0, 0x58),
        "vsubps" => v(1, 0, 0, 0x5c),
        "vsubpd" => v(1, 1, 0, 0x5c),
        "vsubss" => v(1, 2, 0, 0x5c),
        "vsubsd" => v(1, 3, 0, 0x5c),
        "vmulps" => v(1, 0, 0, 0x59),
        "vmulpd" => v(1, 1, 0, 0x59),
        "vmulss" => v(1, 2, 0, 0x59),
        "vmulsd" => v(1, 3, 0, 0x59),
        "vdivps" => v(1, 0, 0, 0x5e),
        "vdivpd" => v(1, 1, 0, 0x5e),
        "vdivss" => v(1, 2, 0, 0x5e),
        "vdivsd" => v(1, 3, 0, 0x5e),
        "vminps" => v(1, 0, 0, 0x5d),
        "vminpd" => v(1, 1, 0, 0x5d),
        "vminss" => v(1, 2, 0, 0x5d),
        "vminsd" => v(1, 3, 0, 0x5d),
        "vmaxps" => v(1, 0, 0, 0x5f),
        "vmaxpd" => v(1, 1, 0, 0x5f),
        "vmaxss" => v(1, 2, 0, 0x5f),
        "vmaxsd" => v(1, 3, 0, 0x5f),
        "vandps" => v(1, 0, 0, 0x54),
        "vandpd" => v(1, 1, 0, 0x54),
        "vandnps" => v(1, 0, 0, 0x55),
        "vandnpd" => v(1, 1, 0, 0x55),
        "vorps" => v(1, 0, 0, 0x56),
        "vorpd" => v(1, 1, 0, 0x56),
        "vxorps" => v(1, 0, 0, 0x57),
        "vxorpd" => v(1, 1, 0, 0x57),
        "vunpcklps" => v(1, 0, 0, 0x14),
        "vunpcklpd" => v(1, 1, 0, 0x14),
        "vunpckhps" => v(1, 0, 0, 0x15),
        "vunpckhpd" => v(1, 1, 0, 0x15),
        "vhaddps" => v(1, 3, 0, 0x7c),
        "vhaddpd" => v(1, 1, 0, 0x7c),
        "vhsubps" => v(1, 3, 0, 0x7d),
        "vhsubpd" => v(1, 1, 0, 0x7d),
        "vaddsubps" => v(1, 3, 0, 0xd0),
        "vaddsubpd" => v(1, 1, 0, 0xd0),
        "vsqrtss" => v(1, 2, 0, 0x51),
        "vsqrtsd" => v(1, 3, 0, 0x51),
        "vrcpss" => v(1, 2, 0, 0x53),
        "vrsqrtss" => v(1, 2, 0, 0x52),
        "vcvtss2sd" => v(1, 2, 0, 0x5a),
        "vcvtsd2ss" => v(1, 3, 0, 0x5a),
        "vmovhlps" => v(1, 0, 0, 0x12),
        "vmovlhps" => v(1, 0, 0, 0x16),
        "vmovlps" => v(1, 0, 0, 0x12),
        "vmovhps" => v(1, 0, 0, 0x16),
        "vmovlpd" => v(1, 1, 0, 0x12),
        "vmovhpd" => v(1, 1, 0, 0x16),

        // Integer SIMD (AVX / AVX2 / AVX-512)
        "vpaddb" => v(1, 1, 0, 0xfc),
        "vpaddw" => v(1, 1, 0, 0xfd),
        "vpaddd" => v(1, 1, 0, 0xfe),
        "vpaddq" => v(1, 1, 0, 0xd4),
        "vpaddsb" => v(1, 1, 0, 0xec),
        "vpaddsw" => v(1, 1, 0, 0xed),
        "vpaddusb" => v(1, 1, 0, 0xdc),
        "vpaddusw" => v(1, 1, 0, 0xdd),
        "vpsubb" => v(1, 1, 0, 0xf8),
        "vpsubw" => v(1, 1, 0, 0xf9),
        "vpsubd" => v(1, 1, 0, 0xfa),
        "vpsubq" => v(1, 1, 0, 0xfb),
        "vpsubsb" => v(1, 1, 0, 0xe8),
        "vpsubsw" => v(1, 1, 0, 0xe9),
        "vpsubusb" => v(1, 1, 0, 0xd8),
        "vpsubusw" => v(1, 1, 0, 0xd9),
        "vpmullw" => v(1, 1, 0, 0xd5),
        "vpmulld" => v(2, 1, 0, 0x40),
        "vpmullq" => ve(2, 1, 1, 0x40),
        "vpmulhw" => v(1, 1, 0, 0xe5),
        "vpmulhuw" => v(1, 1, 0, 0xe4),
        "vpmulhrsw" => v(2, 1, 0, 0x0b),
        "vpmuludq" => v(1, 1, 0, 0xf4),
        "vpmuldq" => v(2, 1, 0, 0x28),
        "vpmaddwd" => v(1, 1, 0, 0xf5),
        "vpmaddubsw" => v(2, 1, 0, 0x04),
        "vpand" => v(1, 1, 0, 0xdb),
        "vpandn" => v(1, 1, 0, 0xdf),
        "vpor" => v(1, 1, 0, 0xeb),
        "vpxor" => v(1, 1, 0, 0xef),
        "vpandd" => ve(1, 1, 0, 0xdb),
        "vpandq" => ve(1, 1, 1, 0xdb),
        "vpandnd" => ve(1, 1, 0, 0xdf),
        "vpandnq" => ve(1, 1, 1, 0xdf),
        "vpord" => ve(1, 1, 0, 0xeb),
        "vporq" => ve(1, 1, 1, 0xeb),
        "vpxord" => ve(1, 1, 0, 0xef),
        "vpxorq" => ve(1, 1, 1, 0xef),
        "vpavgb" => v(1, 1, 0, 0xe0),
        "vpavgw" => v(1, 1, 0, 0xe3),
        "vpminsb" => v(2, 1, 0, 0x38),
        "vpminsw" => v(1, 1, 0, 0xea),
        "vpminsd" => v(2, 1, 0, 0x39),
        "vpminsq" => ve(2, 1, 1, 0x39),
        "vpminub" => v(1, 1, 0, 0xda),
        "vpminuw" => v(2, 1, 0, 0x3a),
        "vpminud" => v(2, 1, 0, 0x3b),
        "vpminuq" => ve(2, 1, 1, 0x3b),
        "vpmaxsb" => v(2, 1, 0, 0x3c),
        "vpmaxsw" => v(1, 1, 0, 0xee),
        "vpmaxsd" => v(2, 1, 0, 0x3d),
        "vpmaxsq" => ve(2, 1, 1, 0x3d),
        "vpmaxub" => v(1, 1, 0, 0xde),
        "vpmaxuw" => v(2, 1, 0, 0x3e),
        "vpmaxud" => v(2, 1, 0, 0x3f),
        "vpmaxuq" => ve(2, 1, 1, 0x3f),
        "vpcmpeqb" => v(1, 1, 0, 0x74),
        "vpcmpeqw" => v(1, 1, 0, 0x75),
        "vpcmpeqd" => v(1, 1, 0, 0x76),
        "vpcmpeqq" => v(2, 1, 0, 0x29),
        "vpcmpgtb" => v(1, 1, 0, 0x64),
        "vpcmpgtw" => v(1, 1, 0, 0x65),
        "vpcmpgtd" => v(1, 1, 0, 0x66),
        "vpcmpgtq" => v(2, 1, 0, 0x37),
        "vpunpcklbw" => v(1, 1, 0, 0x60),
        "vpunpcklwd" => v(1, 1, 0, 0x61),
        "vpunpckldq" => v(1, 1, 0, 0x62),
        "vpunpcklqdq" => v(1, 1, 0, 0x6c),
        "vpunpckhbw" => v(1, 1, 0, 0x68),
        "vpunpckhwd" => v(1, 1, 0, 0x69),
        "vpunpckhdq" => v(1, 1, 0, 0x6a),
        "vpunpckhqdq" => v(1, 1, 0, 0x6d),
        "vpacksswb" => v(1, 1, 0, 0x63),
        "vpackssdw" => v(1, 1, 0, 0x6b),
        "vpackuswb" => v(1, 1, 0, 0x67),
        "vpackusdw" => v(2, 1, 0, 0x2b),
        "vpshufb" => v(2, 1, 0, 0x00),
        "vpermd" => v(2, 1, 0, 0x36),
        "vpermps" => v(2, 1, 0, 0x16),
        "vpermilps" => v(2, 1, 0, 0x0c),
        "vpermilpd" => v(2, 1, 0, 0x0d),
        "vpsllw" => v(1, 1, 0, 0xf1),
        "vpslld" => v(1, 1, 0, 0xf2),
        "vpsllq" => v(1, 1, 0, 0xf3),
        "vpsrlw" => v(1, 1, 0, 0xd1),
        "vpsrld" => v(1, 1, 0, 0xd2),
        "vpsrlq" => v(1, 1, 0, 0xd3),
        "vpsraw" => v(1, 1, 0, 0xe1),
        "vpsrad" => v(1, 1, 0, 0xe2),
        "vpsraq" => ve(1, 1, 1, 0xe2),
        "vpsllvd" => v(2, 1, 0, 0x47),
        "vpsllvq" => v(2, 1, 1, 0x47),
        "vpsrlvd" => v(2, 1, 0, 0x45),
        "vpsrlvq" => v(2, 1, 1, 0x45),
        "vpsravd" => v(2, 1, 0, 0x46),
        "vpsravq" => ve(2, 1, 1, 0x46),

        // FMA3 (0F 38, pp=1)
        "vfmaddsub132ps" => v(2, 1, 0, 0x96),
        "vfmaddsub132pd" => v(2, 1, 1, 0x96),
        "vfmsubadd132ps" => v(2, 1, 0, 0x97),
        "vfmsubadd132pd" => v(2, 1, 1, 0x97),
        "vfmadd132ps" => v(2, 1, 0, 0x98),
        "vfmadd132pd" => v(2, 1, 1, 0x98),
        "vfmadd132ss" => v(2, 1, 0, 0x99),
        "vfmadd132sd" => v(2, 1, 1, 0x99),
        "vfmsub132ps" => v(2, 1, 0, 0x9a),
        "vfmsub132pd" => v(2, 1, 1, 0x9a),
        "vfmsub132ss" => v(2, 1, 0, 0x9b),
        "vfmsub132sd" => v(2, 1, 1, 0x9b),
        "vfnmadd132ps" => v(2, 1, 0, 0x9c),
        "vfnmadd132pd" => v(2, 1, 1, 0x9c),
        "vfnmadd132ss" => v(2, 1, 0, 0x9d),
        "vfnmadd132sd" => v(2, 1, 1, 0x9d),
        "vfnmsub132ps" => v(2, 1, 0, 0x9e),
        "vfnmsub132pd" => v(2, 1, 1, 0x9e),
        "vfnmsub132ss" => v(2, 1, 0, 0x9f),
        "vfnmsub132sd" => v(2, 1, 1, 0x9f),

        "vfmaddsub213ps" => v(2, 1, 0, 0xa6),
        "vfmaddsub213pd" => v(2, 1, 1, 0xa6),
        "vfmsubadd213ps" => v(2, 1, 0, 0xa7),
        "vfmsubadd213pd" => v(2, 1, 1, 0xa7),
        "vfmadd213ps" => v(2, 1, 0, 0xa8),
        "vfmadd213pd" => v(2, 1, 1, 0xa8),
        "vfmadd213ss" => v(2, 1, 0, 0xa9),
        "vfmadd213sd" => v(2, 1, 1, 0xa9),
        "vfmsub213ps" => v(2, 1, 0, 0xaa),
        "vfmsub213pd" => v(2, 1, 1, 0xaa),
        "vfmsub213ss" => v(2, 1, 0, 0xab),
        "vfmsub213sd" => v(2, 1, 1, 0xab),
        "vfnmadd213ps" => v(2, 1, 0, 0xac),
        "vfnmadd213pd" => v(2, 1, 1, 0xac),
        "vfnmadd213ss" => v(2, 1, 0, 0xad),
        "vfnmadd213sd" => v(2, 1, 1, 0xad),
        "vfnmsub213ps" => v(2, 1, 0, 0xae),
        "vfnmsub213pd" => v(2, 1, 1, 0xae),
        "vfnmsub213ss" => v(2, 1, 0, 0xaf),
        "vfnmsub213sd" => v(2, 1, 1, 0xaf),

        "vfmaddsub231ps" => v(2, 1, 0, 0xb6),
        "vfmaddsub231pd" => v(2, 1, 1, 0xb6),
        "vfmsubadd231ps" => v(2, 1, 0, 0xb7),
        "vfmsubadd231pd" => v(2, 1, 1, 0xb7),
        "vfmadd231ps" => v(2, 1, 0, 0xb8),
        "vfmadd231pd" => v(2, 1, 1, 0xb8),
        "vfmadd231ss" => v(2, 1, 0, 0xb9),
        "vfmadd231sd" => v(2, 1, 1, 0xb9),
        "vfmsub231ps" => v(2, 1, 0, 0xba),
        "vfmsub231pd" => v(2, 1, 1, 0xba),
        "vfmsub231ss" => v(2, 1, 0, 0xbb),
        "vfmsub231sd" => v(2, 1, 1, 0xbb),
        "vfnmadd231ps" => v(2, 1, 0, 0xbc),
        "vfnmadd231pd" => v(2, 1, 1, 0xbc),
        "vfnmadd231ss" => v(2, 1, 0, 0xbd),
        "vfnmadd231sd" => v(2, 1, 1, 0xbd),
        "vfnmsub231ps" => v(2, 1, 0, 0xbe),
        "vfnmsub231pd" => v(2, 1, 1, 0xbe),
        "vfnmsub231ss" => v(2, 1, 0, 0xbf),
        "vfnmsub231sd" => v(2, 1, 1, 0xbf),

        // AES VEX
        "vaesenc" => v(2, 1, 0, 0xdc),
        "vaesenclast" => v(2, 1, 0, 0xdd),
        "vaesdec" => v(2, 1, 0, 0xde),
        "vaesdeclast" => v(2, 1, 0, 0xdf),

        // AVX-512
        "vpermi2d" => ve(2, 1, 0, 0x76),
        "vpermi2q" => ve(2, 1, 1, 0x76),
        "vpermt2d" => ve(2, 1, 0, 0x7e),
        "vpermt2q" => ve(2, 1, 1, 0x7e),
        "vpermi2ps" => ve(2, 1, 0, 0x77),
        "vpermi2pd" => ve(2, 1, 1, 0x77),
        "vpermt2ps" => ve(2, 1, 0, 0x7f),
        "vpermt2pd" => ve(2, 1, 1, 0x7f),
        "vplzcntd" => ve(2, 1, 0, 0x44),
        "vplzcntq" => ve(2, 1, 1, 0x44),
        // AVX-512 VNNI
        "vpdpbusd" => ve(2, 1, 0, 0x50),
        "vpdpbusds" => ve(2, 1, 0, 0x51),
        "vpdpwssd" => ve(2, 1, 0, 0x52),
        "vpdpwssds" => ve(2, 1, 0, 0x53),
        // AVX-512 BF16
        "vcvtne2ps2bf16" => ve(2, 3, 0, 0x72),
        "vdpbf16ps" => ve(2, 2, 0, 0x52),
        // AVX-512 FP16
        "vaddph" => ve(5, 0, 0, 0x58),
        "vaddsh" => ve(5, 2, 0, 0x58),
        "vsubph" => ve(5, 0, 0, 0x5c),
        "vsubsh" => ve(5, 2, 0, 0x5c),
        "vmulph" => ve(5, 0, 0, 0x59),
        "vmulsh" => ve(5, 2, 0, 0x59),
        "vdivph" => ve(5, 0, 0, 0x5e),
        "vdivsh" => ve(5, 2, 0, 0x5e),
        _ => return None,
    })
}

/// Lookup table for 3-operand + imm8 `(imm8, src2/rm, src1/vvvv, dst/reg)` ops.
fn lookup_3op_imm(mn: &str) -> Option<VexSpec> {
    Some(match mn {
        "vshufps" => v(1, 0, 0, 0xc6),
        "vshufpd" => v(1, 1, 0, 0xc6),
        "vcmpps" => v(1, 0, 0, 0xc2),
        "vcmppd" => v(1, 1, 0, 0xc2),
        "vcmpss" => v(1, 2, 0, 0xc2),
        "vcmpsd" => v(1, 3, 0, 0xc2),
        "vblendps" => v(3, 1, 0, 0x0c),
        "vblendpd" => v(3, 1, 0, 0x0d),
        "vpblendw" => v(3, 1, 0, 0x0e),
        "vpblendd" => v(3, 1, 0, 0x02),
        "vdpps" => v(3, 1, 0, 0x40),
        "vdppd" => v(3, 1, 0, 0x41),
        "vpalignr" => v(3, 1, 0, 0x0f),
        "vperm2i128" => VexSpec {
            map: 3,
            pp: 1,
            w: 0,
            op: 0x46,
            force_evex: false,
            force_l: Some(1),
        },
        "vperm2f128" => VexSpec {
            map: 3,
            pp: 1,
            w: 0,
            op: 0x06,
            force_evex: false,
            force_l: Some(1),
        },
        "vinserti128" => VexSpec {
            map: 3,
            pp: 1,
            w: 0,
            op: 0x38,
            force_evex: false,
            force_l: Some(1),
        },
        "vinsertf128" => VexSpec {
            map: 3,
            pp: 1,
            w: 0,
            op: 0x18,
            force_evex: false,
            force_l: Some(1),
        },
        "vinsertps" => v(3, 1, 0, 0x21),
        "vpclmulqdq" => v(3, 1, 0, 0x44),
        "vpternlogd" => ve(3, 1, 0, 0x25),
        "vpternlogq" => ve(3, 1, 1, 0x25),
        "vshuff32x4" => ve(3, 1, 0, 0x23),
        "vshuff64x2" => ve(3, 1, 1, 0x23),
        "vshufi32x4" => ve(3, 1, 0, 0x43),
        "vshufi64x2" => ve(3, 1, 1, 0x43),
        "vvalignd" => ve(3, 1, 0, 0x03),
        "vvalignq" => ve(3, 1, 1, 0x03),
        // AVX-512 compare to mask register
        "vpcmpb" => ve(3, 1, 0, 0x3f),
        "vpcmpub" => ve(3, 1, 0, 0x3e),
        "vpcmpw" => ve(3, 1, 1, 0x3f),
        "vpcmpuw" => ve(3, 1, 1, 0x3e),
        "vpcmpd" => ve(3, 1, 0, 0x1f),
        "vpcmpud" => ve(3, 1, 0, 0x1e),
        "vpcmpq" => ve(3, 1, 1, 0x1f),
        "vpcmpuq" => ve(3, 1, 1, 0x1e),
        _ => return None,
    })
}

/// Lookup table for 2-operand `(src/rm, dst/reg)` ops.
fn lookup_2op(mn: &str) -> Option<VexSpec> {
    Some(match mn {
        "vsqrtps" => v(1, 0, 0, 0x51),
        "vsqrtpd" => v(1, 1, 0, 0x51),
        "vrcpps" => v(1, 0, 0, 0x53),
        "vrsqrtps" => v(1, 0, 0, 0x52),
        "vcvtps2pd" => v(1, 0, 0, 0x5a),
        "vcvtpd2ps" => v(1, 1, 0, 0x5a),
        "vcvtps2dq" => v(1, 1, 0, 0x5b),
        "vcvtdq2ps" => v(1, 0, 0, 0x5b),
        "vcvtpd2dq" => v(1, 3, 0, 0xe6),
        "vcvtdq2pd" => v(1, 2, 0, 0xe6),
        "vcvttps2dq" => v(1, 2, 0, 0x5b),
        "vcvttpd2dq" => v(1, 1, 0, 0xe6),
        "vmovshdup" => v(1, 2, 0, 0x16),
        "vmovsldup" => v(1, 2, 0, 0x12),
        "vmovddup" => v(1, 3, 0, 0x12),
        "vpabsb" => v(2, 1, 0, 0x1c),
        "vpabsw" => v(2, 1, 0, 0x1d),
        "vpabsd" => v(2, 1, 0, 0x1e),
        "vpabsq" => ve(2, 1, 1, 0x1f),
        "vpmovsxbw" => v(2, 1, 0, 0x20),
        "vpmovsxbd" => v(2, 1, 0, 0x21),
        "vpmovsxbq" => v(2, 1, 0, 0x22),
        "vpmovsxwd" => v(2, 1, 0, 0x23),
        "vpmovsxwq" => v(2, 1, 0, 0x24),
        "vpmovsxdq" => v(2, 1, 0, 0x25),
        "vpmovzxbw" => v(2, 1, 0, 0x30),
        "vpmovzxbd" => v(2, 1, 0, 0x31),
        "vpmovzxbq" => v(2, 1, 0, 0x32),
        "vpmovzxwd" => v(2, 1, 0, 0x33),
        "vpmovzxwq" => v(2, 1, 0, 0x34),
        "vpmovzxdq" => v(2, 1, 0, 0x35),
        "vpbroadcastb" => v(2, 1, 0, 0x78),
        "vpbroadcastw" => v(2, 1, 0, 0x79),
        "vpbroadcastd" => v(2, 1, 0, 0x58),
        "vpbroadcastq" => v(2, 1, 0, 0x59),
        "vbroadcastss" => v(2, 1, 0, 0x18),
        "vbroadcastsd" => v(2, 1, 0, 0x19),
        "vbroadcasti128" => VexSpec {
            map: 2,
            pp: 1,
            w: 0,
            op: 0x5a,
            force_evex: false,
            force_l: Some(1),
        },
        "vbroadcastf128" => VexSpec {
            map: 2,
            pp: 1,
            w: 0,
            op: 0x1a,
            force_evex: false,
            force_l: Some(1),
        },
        "vptest" => v(2, 1, 0, 0x17),
        "vmovmskps" => v(1, 0, 0, 0x50),
        "vmovmskpd" => v(1, 1, 0, 0x50),
        "vpmovmskb" => v(1, 1, 0, 0xd7),
        "vaesimc" => v(2, 1, 0, 0xdb),
        "vcvtph2ps" => v(2, 1, 0, 0x13),
        "vpopcntd" => ve(2, 1, 0, 0x55),
        "vpopcntq" => ve(2, 1, 1, 0x55),
        // AVX-512 BF16 / FP16
        "vcvtneps2bf16" => ve(2, 2, 0, 0x72),
        "vsqrtph" => ve(5, 0, 0, 0x51),
        "vsqrtsh" => ve(5, 2, 0, 0x51),
        _ => return None,
    })
}

/// Lookup table for 2-operand + imm8 `(imm8, src/rm, dst/reg)` ops.
fn lookup_2op_imm(mn: &str) -> Option<VexSpec> {
    Some(match mn {
        "vpshufd" => v(1, 1, 0, 0x70),
        "vpshufhw" => v(1, 2, 0, 0x70),
        "vpshuflw" => v(1, 3, 0, 0x70),
        "vpermq" => v(3, 1, 1, 0x00),
        "vpermpd" => v(3, 1, 1, 0x01),
        "vroundps" => v(3, 1, 0, 0x08),
        "vroundpd" => v(3, 1, 0, 0x09),
        "vaeskeygenassist" => v(3, 1, 0, 0xdf),
        _ => return None,
    })
}

/// Lookup table for bidirectional load/store `vmov*` ops: `(load_op, store_op, pp, w, force_evex)`.
fn lookup_vmov(mn: &str) -> Option<(u8, u8, u8, u8, bool)> {
    Some(match mn {
        "vmovaps" => (0x28, 0x29, 0, 0, false),
        "vmovups" => (0x10, 0x11, 0, 0, false),
        "vmovapd" => (0x28, 0x29, 1, 0, false),
        "vmovupd" => (0x10, 0x11, 1, 0, false),
        "vmovdqa" => (0x6f, 0x7f, 1, 0, false),
        "vmovdqu" => (0x6f, 0x7f, 2, 0, false),
        "vmovdqa32" => (0x6f, 0x7f, 1, 0, true),
        "vmovdqa64" => (0x6f, 0x7f, 1, 1, true),
        "vmovdqu8" => (0x6f, 0x7f, 3, 0, true),
        "vmovdqu16" => (0x6f, 0x7f, 3, 1, true),
        "vmovdqu32" => (0x6f, 0x7f, 2, 0, true),
        "vmovdqu64" => (0x6f, 0x7f, 2, 1, true),
        _ => return None,
    })
}

/// Lookup table for vector immediate shifts `(map, pp, op, digit)`.
fn lookup_vshift_imm(mn: &str) -> Option<(u8, u8, u8, u32)> {
    Some(match mn {
        "vpsllw" => (1, 1, 0x71, 6),
        "vpslld" => (1, 1, 0x72, 6),
        "vpsllq" => (1, 1, 0x73, 6),
        "vpslldq" => (1, 1, 0x73, 7),
        "vpsrlw" => (1, 1, 0x71, 2),
        "vpsrld" => (1, 1, 0x72, 2),
        "vpsrlq" => (1, 1, 0x73, 2),
        "vpsrldq" => (1, 1, 0x73, 3),
        "vpsraw" => (1, 1, 0x71, 4),
        "vpsrad" => (1, 1, 0x72, 4),
        "vpsraq" => (1, 1, 0x72, 4),
        _ => return None,
    })
}

/// Encode BMI1/BMI2 scalar instructions.
fn encode_bmi(
    a: &mut Asm,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Option<Result<(), String>> {
    let (mn_base, suffix_w) = match mn.strip_suffix('q') {
        Some(b)
            if matches!(
                b,
                "andn"
                    | "bextr"
                    | "blsi"
                    | "blsmsk"
                    | "blsr"
                    | "bzhi"
                    | "mulx"
                    | "pdep"
                    | "pext"
                    | "rorx"
                    | "sarx"
                    | "shlx"
                    | "shrx"
            ) =>
        {
            (b, Some(1u8))
        }
        _ => match mn.strip_suffix('l') {
            Some(b)
                if matches!(
                    b,
                    "andn"
                        | "bextr"
                        | "blsi"
                        | "blsmsk"
                        | "blsr"
                        | "bzhi"
                        | "mulx"
                        | "pdep"
                        | "pext"
                        | "rorx"
                        | "sarx"
                        | "shlx"
                        | "shrx"
                ) =>
            {
                (b, Some(0u8))
            }
            _ => (mn, None),
        },
    };
    let is_bmi = matches!(
        mn_base,
        "andn"
            | "bextr"
            | "blsi"
            | "blsmsk"
            | "blsr"
            | "bzhi"
            | "mulx"
            | "pdep"
            | "pext"
            | "rorx"
            | "sarx"
            | "shlx"
            | "shrx"
    );
    if !is_bmi {
        return None;
    }

    let parse_all = || -> Result<Vec<Op>, String> { ops.iter().map(|s| parse(s)).collect() };
    let parsed = match parse_all() {
        Ok(p) => p,
        Err(e) => return Some(Err(e)),
    };
    let infer_w = |dst: &Op| -> u8 {
        if let Some(sw) = suffix_w {
            sw
        } else if let Op::Reg(_, sz) = dst {
            if *sz == 8 {
                1
            } else {
                0
            }
        } else if mode64 {
            1
        } else {
            0
        }
    };

    // 2-op single-register digit ops: blsi (/3), blsmsk (/2), blsr (/1)
    if matches!(mn_base, "blsi" | "blsmsk" | "blsr") {
        if parsed.len() != 2 {
            return Some(Err(format!("{} expects 2 operands", mn)));
        }
        let (src, dst) = if mode64 {
            (&parsed[0], &parsed[1])
        } else {
            (&parsed[1], &parsed[0])
        };
        let w = infer_w(dst);
        let digit = match mn_base {
            "blsr" => 1,
            "blsmsk" => 2,
            _ => 3,
        };
        let spec = v(2, 0, w, 0xf3);
        return Some(emit_vex_or_evex(
            a,
            spec,
            digit,
            op_code(dst),
            src,
            0,
            MaskDeco::default(),
            false,
            None,
        ));
    }

    // rorx: imm8, src/rm, dst/reg (0F 3A F2 /r ib)
    if mn_base == "rorx" {
        if parsed.len() != 3 {
            return Some(Err("rorx expects 3 operands".into()));
        }
        let (imm_op, src, dst) = if mode64 {
            (&parsed[0], &parsed[1], &parsed[2])
        } else {
            (&parsed[2], &parsed[1], &parsed[0])
        };
        let imm = match parse_imm8(imm_op) {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let w = infer_w(dst);
        let spec = v(3, 3, w, 0xf0);
        return Some(emit_vex_or_evex(
            a,
            spec,
            op_code(dst),
            0,
            src,
            0,
            MaskDeco::default(),
            false,
            Some(imm),
        ));
    }

    // 3-op BMI1/BMI2
    if parsed.len() != 3 {
        return Some(Err(format!("{} expects 3 operands", mn)));
    }
    let (a0, a1, dst) = if mode64 {
        (&parsed[0], &parsed[1], &parsed[2])
    } else {
        (&parsed[2], &parsed[1], &parsed[0])
    };
    let w = infer_w(dst);
    // Note: in AT&T order for bextr/bzhi/sarx/shlx/shrx, operands are (src_cnt_or_ctrl, rm, dst)
    // and hardware encodes rm in ModRM.rm and ctrl/cnt in vvvv.
    let (spec, vvvv, rm) = match mn_base {
        "andn" => (v(2, 0, w, 0xf2), op_code(a1), a0),
        "bextr" => (v(2, 0, w, 0xf7), op_code(a0), a1),
        "bzhi" => (v(2, 0, w, 0xf5), op_code(a0), a1),
        "mulx" => (v(2, 3, w, 0xf6), op_code(a1), a0),
        "pdep" => (v(2, 3, w, 0xf5), op_code(a1), a0),
        "pext" => (v(2, 2, w, 0xf5), op_code(a1), a0),
        "sarx" => (v(2, 2, w, 0xf7), op_code(a0), a1),
        "shlx" => (v(2, 1, w, 0xf7), op_code(a0), a1),
        "shrx" => (v(2, 3, w, 0xf7), op_code(a0), a1),
        _ => return None,
    };
    Some(emit_vex_or_evex(
        a,
        spec,
        op_code(dst),
        vvvv,
        rm,
        0,
        MaskDeco::default(),
        false,
        None,
    ))
}

/// Encode AVX-512 opmask instructions (`kmov*`, `kand*`, `kor*`, `kxor*`, `knot*`, `kadd*`, `ktest*`, `kortest*`, `kshiftl*`, `kshiftr*`).
fn encode_kmask(
    a: &mut Asm,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Option<Result<(), String>> {
    // 3-op bitwise / add: (map, pp, l, w, op)
    let k3 = match mn {
        "kandw" => Some((1, 0, 1, 0, 0x41)),
        "kandb" => Some((1, 1, 1, 0, 0x41)),
        "kandq" => Some((1, 0, 1, 1, 0x41)),
        "kandd" => Some((1, 1, 1, 1, 0x41)),
        "kandnw" => Some((1, 0, 1, 0, 0x42)),
        "kandnb" => Some((1, 1, 1, 0, 0x42)),
        "kandnq" => Some((1, 0, 1, 1, 0x42)),
        "kandnd" => Some((1, 1, 1, 1, 0x42)),
        "korw" => Some((1, 0, 1, 0, 0x45)),
        "korb" => Some((1, 1, 1, 0, 0x45)),
        "korq" => Some((1, 0, 1, 1, 0x45)),
        "kord" => Some((1, 1, 1, 1, 0x45)),
        "kxnorw" => Some((1, 0, 1, 0, 0x46)),
        "kxnorb" => Some((1, 1, 1, 0, 0x46)),
        "kxnorq" => Some((1, 0, 1, 1, 0x46)),
        "kxnord" => Some((1, 1, 1, 1, 0x46)),
        "kxorw" => Some((1, 0, 1, 0, 0x47)),
        "kxorb" => Some((1, 1, 1, 0, 0x47)),
        "kxorq" => Some((1, 0, 1, 1, 0x47)),
        "kxord" => Some((1, 1, 1, 1, 0x47)),
        "kaddw" => Some((1, 0, 1, 0, 0x4a)),
        "kaddb" => Some((1, 1, 1, 0, 0x4a)),
        "kaddq" => Some((1, 0, 1, 1, 0x4a)),
        "kaddd" => Some((1, 1, 1, 1, 0x4a)),
        _ => None,
    };
    if let Some((map, pp, l, w, op)) = k3 {
        if ops.len() != 3 {
            return Some(Err(format!("{} expects 3 operands", mn)));
        }
        let p0 = match parse(&ops[0]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p1 = match parse(&ops[1]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p2 = match parse(&ops[2]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let (src2, src1, dst) = if mode64 {
            (&p0, &p1, &p2)
        } else {
            (&p2, &p1, &p0)
        };
        let spec = v(map, pp, w, op);
        return Some(emit_vex_or_evex(
            a,
            spec,
            op_code(dst),
            op_code(src1),
            src2,
            l,
            MaskDeco::default(),
            false,
            None,
        ));
    }

    // 2-op: knot*, ktest*, kortest*
    let k2 = match mn {
        "knotw" => Some((1, 0, 0, 0, 0x44)),
        "knotb" => Some((1, 1, 0, 0, 0x44)),
        "knotq" => Some((1, 0, 0, 1, 0x44)),
        "knotd" => Some((1, 1, 0, 1, 0x44)),
        "kortestw" => Some((1, 0, 0, 0, 0x98)),
        "kortestb" => Some((1, 1, 0, 0, 0x98)),
        "kortestq" => Some((1, 0, 0, 1, 0x98)),
        "kortestd" => Some((1, 1, 0, 1, 0x98)),
        "ktestw" => Some((1, 0, 0, 0, 0x99)),
        "ktestb" => Some((1, 1, 0, 0, 0x99)),
        "ktestq" => Some((1, 0, 0, 1, 0x99)),
        "ktestd" => Some((1, 1, 0, 1, 0x99)),
        _ => None,
    };
    if let Some((map, pp, l, w, op)) = k2 {
        if ops.len() != 2 {
            return Some(Err(format!("{} expects 2 operands", mn)));
        }
        let p0 = match parse(&ops[0]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p1 = match parse(&ops[1]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let (src, dst) = if mode64 { (&p0, &p1) } else { (&p1, &p0) };
        let spec = v(map, pp, w, op);
        return Some(emit_vex_or_evex(
            a,
            spec,
            op_code(dst),
            0,
            src,
            l,
            MaskDeco::default(),
            false,
            None,
        ));
    }

    // kshiftl* / kshiftr* (imm8, k, k)
    let ksh = match mn {
        "kshiftlw" => Some((1, 1, 0x32)),
        "kshiftlb" => Some((1, 0, 0x32)),
        "kshiftlq" => Some((1, 1, 0x33)),
        "kshiftld" => Some((1, 0, 0x33)),
        "kshiftrw" => Some((1, 1, 0x30)),
        "kshiftrb" => Some((1, 0, 0x30)),
        "kshiftrq" => Some((1, 1, 0x31)),
        "kshiftrd" => Some((1, 0, 0x31)),
        _ => None,
    };
    if let Some((pp, w, op)) = ksh {
        if ops.len() != 3 {
            return Some(Err(format!("{} expects 3 operands", mn)));
        }
        let p0 = match parse(&ops[0]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p1 = match parse(&ops[1]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p2 = match parse(&ops[2]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let (imm_op, src, dst) = if mode64 {
            (&p0, &p1, &p2)
        } else {
            (&p2, &p1, &p0)
        };
        let imm = match parse_imm8(imm_op) {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let spec = v(3, pp, w, op);
        return Some(emit_vex_or_evex(
            a,
            spec,
            op_code(dst),
            0,
            src,
            0,
            MaskDeco::default(),
            false,
            Some(imm),
        ));
    }

    // kmov{b,w,d,q}
    let km = match mn {
        "kmovw" => Some((0, 0)),
        "kmovb" => Some((1, 0)),
        "kmovq" => Some((0, 1)),
        "kmovd" => Some((1, 1)),
        _ => None,
    };
    if let Some((pp, w)) = km {
        if ops.len() != 2 {
            return Some(Err(format!("{} expects 2 operands", mn)));
        }
        let p0 = match parse(&ops[0]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let p1 = match parse(&ops[1]) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let (src, dst) = if mode64 { (&p0, &p1) } else { (&p1, &p0) };
        let spec = match (src, dst) {
            (Op::K(_), Op::K(_)) | (Op::Mem(_), Op::K(_)) => v(1, pp, w, 0x90),
            (Op::K(_), Op::Mem(_)) => {
                return Some(emit_vex_or_evex(
                    a,
                    v(1, pp, w, 0x91),
                    op_code(src),
                    0,
                    dst,
                    0,
                    MaskDeco::default(),
                    false,
                    None,
                ))
            }
            (Op::Reg(_, _), Op::K(_)) => {
                let rpp = if mn == "kmovd" || mn == "kmovq" {
                    3
                } else {
                    pp
                };
                let rw = if mn == "kmovq" { 1 } else { 0 };
                v(1, rpp, rw, 0x92)
            }
            (Op::K(_), Op::Reg(_, _)) => {
                let rpp = if mn == "kmovd" || mn == "kmovq" {
                    3
                } else {
                    pp
                };
                let rw = if mn == "kmovq" { 1 } else { 0 };
                v(1, rpp, rw, 0x93)
            }
            _ => return Some(Err(format!("unsupported {} operands", mn))),
        };
        return Some(emit_vex_or_evex(
            a,
            spec,
            op_code(dst),
            0,
            src,
            0,
            MaskDeco::default(),
            false,
            None,
        ));
    }
    None
}

/// Main entry point called from `src/asm/x86.rs::encode`.
/// Returns `Some(Result)` if `mn` is handled by the VEX/EVEX encoder, `None` otherwise.
pub(crate) fn encode_vex_evex(
    a: &mut Asm,
    mn: &str,
    ops: &[String],
    mode64: bool,
    parse: &dyn Fn(&str) -> Result<Op, String>,
) -> Option<Result<(), String>> {
    // Zero-operand VEX instructions
    match mn {
        "vzeroupper" => {
            a.emit(&[0xc5, 0xf8, 0x77]);
            return Some(Ok(()));
        }
        "vzeroall" => {
            a.emit(&[0xc5, 0xfc, 0x77]);
            return Some(Ok(()));
        }
        _ => {}
    }

    // BMI1/BMI2 (non-v prefixed)
    if let Some(r) = encode_bmi(a, mn, ops, mode64, parse) {
        return Some(r);
    }

    // AVX-512 opmask instructions (`k*`)
    if mn.starts_with('k') {
        if let Some(r) = encode_kmask(a, mn, ops, mode64, parse) {
            return Some(r);
        }
    }

    if !mn.starts_with('v') {
        return None;
    }

    // Parse all operands, stripping `{kN}`, `{z}`, `{1toN}`, `{sae}`/`{rn-sae}` decorators.
    let mut parsed = Vec::with_capacity(ops.len());
    let mut deco = MaskDeco::default();
    for s in ops.iter() {
        let (clean, d) = strip_deco(s);
        if d.k != 0 {
            deco.k = d.k;
        }
        if d.z {
            deco.z = true;
        }
        if d.b_bit {
            deco.b_bit = true;
        }
        if d.ll_override.is_some() {
            deco.ll_override = d.ll_override;
        }
        if clean.is_empty() {
            continue;
        }
        match parse(clean) {
            Ok(op) => parsed.push(op),
            Err(_) => return None, // Let legacy SSE/error handling report if not ours.
        }
    }

    // ---- vmov* load/store ----
    if let Some((load_op, store_op, pp, w, force_evex)) = lookup_vmov(mn) {
        if parsed.len() != 2 {
            return Some(Err(format!("{} expects 2 operands", mn)));
        }
        let (src, dst) = if mode64 {
            (&parsed[0], &parsed[1])
        } else {
            (&parsed[1], &parsed[0])
        };
        let l = infer_l(v(1, pp, w, load_op), &[src, dst]);
        let evex = force_evex || need_evex(v(1, pp, w, load_op), &[src, dst], l, deco);
        return if op_is_mem(dst) {
            let spec = VexSpec {
                map: 1,
                pp,
                w,
                op: store_op,
                force_evex: evex,
                force_l: None,
            };
            Some(emit_vex_or_evex(
                a,
                spec,
                op_code(src),
                0,
                dst,
                l,
                deco,
                evex,
                None,
            ))
        } else {
            let spec = VexSpec {
                map: 1,
                pp,
                w,
                op: load_op,
                force_evex: evex,
                force_l: None,
            };
            Some(emit_vex_or_evex(
                a,
                spec,
                op_code(dst),
                0,
                src,
                l,
                deco,
                evex,
                None,
            ))
        };
    }

    // ---- vmovd / vmovq ----
    if mn == "vmovd" || mn == "vmovq" {
        if parsed.len() != 2 {
            return Some(Err(format!("{} expects 2 operands", mn)));
        }
        let (src, dst) = if mode64 {
            (&parsed[0], &parsed[1])
        } else {
            (&parsed[1], &parsed[0])
        };
        let is_q = mn == "vmovq";
        let (pp, w, load_op, store_op) = match (src, dst) {
            (Op::Reg(_, _), Op::Xmm(_)) | (Op::Mem(_), Op::Xmm(_)) if !is_q => (1, 0, 0x6e, 0x7e),
            (Op::Xmm(_), Op::Reg(_, _)) | (Op::Xmm(_), Op::Mem(_)) if !is_q => (1, 0, 0x7e, 0x7e),
            (Op::Reg(_, _), Op::Xmm(_)) => (1, 1, 0x6e, 0x7e),
            (Op::Xmm(_), Op::Reg(_, _)) => (1, 1, 0x7e, 0x7e),
            (Op::Xmm(_), Op::Xmm(_)) | (Op::Mem(_), Op::Xmm(_)) => (2, 0, 0x7e, 0xd6),
            (Op::Xmm(_), Op::Mem(_)) => (1, 0, 0xd6, 0xd6),
            _ => return Some(Err(format!("unsupported {} operands", mn))),
        };
        let evex = need_evex(v(1, pp, w, load_op), &[src, dst], 0, deco);
        let (reg, rm, op) = if matches!(src, Op::Xmm(_)) && !matches!(dst, Op::Xmm(_)) {
            (op_code(src), dst, store_op)
        } else {
            (op_code(dst), src, load_op)
        };
        let spec = v(1, pp, w, op);
        return Some(emit_vex_or_evex(a, spec, reg, 0, rm, 0, deco, evex, None));
    }

    // ---- vmovss / vmovsd ----
    if mn == "vmovss" || mn == "vmovsd" {
        let pp = if mn == "vmovss" { 2 } else { 3 };
        if parsed.len() == 2 {
            let (src, dst) = if mode64 {
                (&parsed[0], &parsed[1])
            } else {
                (&parsed[1], &parsed[0])
            };
            let evex = need_evex(v(1, pp, 0, 0x10), &[src, dst], 0, deco);
            return if op_is_mem(dst) {
                Some(emit_vex_or_evex(
                    a,
                    v(1, pp, 0, 0x11),
                    op_code(src),
                    0,
                    dst,
                    0,
                    deco,
                    evex,
                    None,
                ))
            } else {
                Some(emit_vex_or_evex(
                    a,
                    v(1, pp, 0, 0x10),
                    op_code(dst),
                    0,
                    src,
                    0,
                    deco,
                    evex,
                    None,
                ))
            };
        }
        if parsed.len() == 3 {
            let (src2, src1, dst) = if mode64 {
                (&parsed[0], &parsed[1], &parsed[2])
            } else {
                (&parsed[2], &parsed[1], &parsed[0])
            };
            let evex = need_evex(v(1, pp, 0, 0x10), &[src2, src1, dst], 0, deco);
            return Some(emit_vex_or_evex(
                a,
                v(1, pp, 0, 0x10),
                op_code(dst),
                op_code(src1),
                src2,
                0,
                deco,
                evex,
                None,
            ));
        }
    }

    // ---- vector immediate shifts (vpsll*, vpsrl*, vpsra*) ----
    if parsed.len() == 3 {
        let imm_candidate = if mode64 { &parsed[0] } else { &parsed[2] };
        if matches!(imm_candidate, Op::Imm(_)) {
            if let Some((map, pp, op, digit)) = lookup_vshift_imm(mn) {
                let (src, dst) = if mode64 {
                    (&parsed[1], &parsed[2])
                } else {
                    (&parsed[1], &parsed[0])
                };
                let imm = match parse_imm8(imm_candidate) {
                    Ok(i) => i,
                    Err(e) => return Some(Err(e)),
                };
                let l = infer_l(v(map, pp, 0, op), &[src, dst]);
                let w = if mn == "vpsraq" { 1 } else { 0 };
                let evex = mn == "vpsraq" || need_evex(v(map, pp, w, op), &[src, dst], l, deco);
                return Some(emit_vex_or_evex(
                    a,
                    v(map, pp, w, op),
                    digit,
                    op_code(dst),
                    src,
                    l,
                    deco,
                    evex,
                    Some(imm),
                ));
            }
        }
    }

    // ---- vextracti128 / vextractf128 (imm8, ymm, xmm/mem) ----
    if mn == "vextracti128" || mn == "vextractf128" {
        if parsed.len() != 3 {
            return Some(Err(format!("{} expects 3 operands", mn)));
        }
        let (imm_op, src, dst) = if mode64 {
            (&parsed[0], &parsed[1], &parsed[2])
        } else {
            (&parsed[2], &parsed[1], &parsed[0])
        };
        let imm = match parse_imm8(imm_op) {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let op = if mn == "vextracti128" { 0x39 } else { 0x19 };
        return Some(emit_vex_or_evex(
            a,
            v(3, 1, 0, op),
            op_code(src),
            0,
            dst,
            1,
            deco,
            false,
            Some(imm),
        ));
    }

    // ---- vblendvps / vblendvpd / vpblendvb (4 operands: mask, src2, src1, dst) ----
    if matches!(mn, "vblendvps" | "vblendvpd" | "vpblendvb") && parsed.len() == 4 {
        let (mask, src2, src1, dst) = if mode64 {
            (&parsed[0], &parsed[1], &parsed[2], &parsed[3])
        } else {
            (&parsed[3], &parsed[2], &parsed[1], &parsed[0])
        };
        let op = match mn {
            "vblendvps" => 0x4a,
            "vblendvpd" => 0x4b,
            _ => 0x4c,
        };
        let l = infer_l(v(3, 1, 0, op), &[src2, src1, dst]);
        let imm = ((op_code(mask) & 0x0f) << 4) as u8;
        return Some(emit_vex_or_evex(
            a,
            v(3, 1, 0, op),
            op_code(dst),
            op_code(src1),
            src2,
            l,
            MaskDeco::default(),
            false,
            Some(imm),
        ));
    }

    // ---- vcvtps2ph (imm8, src, dst) ----
    if mn == "vcvtps2ph" && parsed.len() == 3 {
        let (imm_op, src, dst) = if mode64 {
            (&parsed[0], &parsed[1], &parsed[2])
        } else {
            (&parsed[2], &parsed[1], &parsed[0])
        };
        let imm = match parse_imm8(imm_op) {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let l = infer_l(v(3, 1, 0, 0x1d), &[src, dst]);
        let evex = need_evex(v(3, 1, 0, 0x1d), &[src, dst], l, deco);
        return Some(emit_vex_or_evex(
            a,
            v(3, 1, 0, 0x1d),
            op_code(src),
            0,
            dst,
            l,
            deco,
            evex,
            Some(imm),
        ));
    }

    // ---- 3-operand + imm8 ----
    if parsed.len() == 4 {
        if let Some(spec) = lookup_3op_imm(mn) {
            let (imm_op, src2, src1, dst) = if mode64 {
                (&parsed[0], &parsed[1], &parsed[2], &parsed[3])
            } else {
                (&parsed[3], &parsed[2], &parsed[1], &parsed[0])
            };
            let imm = match parse_imm8(imm_op) {
                Ok(i) => i,
                Err(e) => return Some(Err(e)),
            };
            let l = infer_l(spec, &[src2, src1, dst]);
            let evex = need_evex(spec, &[src2, src1, dst], l, deco);
            return Some(emit_vex_or_evex(
                a,
                spec,
                op_code(dst),
                op_code(src1),
                src2,
                l,
                deco,
                evex,
                Some(imm),
            ));
        }
    }

    // ---- 3-operand ----
    if parsed.len() == 3 {
        if let Some(spec) = lookup_3op(mn) {
            let (src2, src1, dst) = if mode64 {
                (&parsed[0], &parsed[1], &parsed[2])
            } else {
                (&parsed[2], &parsed[1], &parsed[0])
            };
            let l = infer_l(spec, &[src2, src1, dst]);
            let evex = need_evex(spec, &[src2, src1, dst], l, deco);
            return Some(emit_vex_or_evex(
                a,
                spec,
                op_code(dst),
                op_code(src1),
                src2,
                l,
                deco,
                evex,
                None,
            ));
        }
    }

    // ---- 2-operand + imm8 ----
    if parsed.len() == 3 {
        if let Some(spec) = lookup_2op_imm(mn) {
            let (imm_op, src, dst) = if mode64 {
                (&parsed[0], &parsed[1], &parsed[2])
            } else {
                (&parsed[2], &parsed[1], &parsed[0])
            };
            let imm = match parse_imm8(imm_op) {
                Ok(i) => i,
                Err(e) => return Some(Err(e)),
            };
            let l = infer_l(spec, &[src, dst]);
            let evex = need_evex(spec, &[src, dst], l, deco);
            return Some(emit_vex_or_evex(
                a,
                spec,
                op_code(dst),
                0,
                src,
                l,
                deco,
                evex,
                Some(imm),
            ));
        }
    }

    // ---- 2-operand ----
    if parsed.len() == 2 {
        if let Some(spec) = lookup_2op(mn) {
            let (src, dst) = if mode64 {
                (&parsed[0], &parsed[1])
            } else {
                (&parsed[1], &parsed[0])
            };
            let l = infer_l(spec, &[src, dst]);
            let evex = need_evex(spec, &[src, dst], l, deco);
            return Some(emit_vex_or_evex(
                a,
                spec,
                op_code(dst),
                0,
                src,
                l,
                deco,
                evex,
                None,
            ));
        }
    }

    None
}
