use super::*;

impl<'a> CodeGen<'a> {
    pub(super) fn gen_ia32_call(&mut self, canon: &str, args: &[Expr]) {
        if self.target != Target::X86_64 {
            panic!("x86 intrinsics are not supported on this target");
        }
        let imm = |this: &Self, e: &Expr| -> i64 { this.parser.const_eval_ice(e).unwrap_or(0) };
        // Load args[b] into %xmm1, then args[a] into %xmm0 (spilling b across eval(a)).
        let binop2 = |this: &mut Self, a: &Expr, b: &Expr, ins: &str| {
            this.eval(b);
            this.b.emit("subq $16, %rsp".into());
            this.sp_off += 16;
            this.b.emit("movups %xmm0, (%rsp)".into());
            this.eval(a);
            this.b.emit("movups (%rsp), %xmm1".into());
            this.b.emit("addq $16, %rsp".into());
            this.sp_off -= 16;
            this.b.emit(format!("{} %xmm1, %xmm0", ins));
        };
        let unop1 = |this: &mut Self, a: &Expr, ins: &str| {
            this.eval(a);
            this.b.emit(format!("{} %xmm0, %xmm0", ins));
        };
        let load_ptr = |this: &mut Self, a: &Expr, ins: &str| {
            this.eval(a);
            this.b.emit(format!("{} (%rax), %xmm0", ins));
        };
        let store_ptr = |this: &mut Self, p: &Expr, v: &Expr, ins: &str| {
            this.eval(p);
            this.push();
            this.eval(v);
            this.pop_second();
            this.b.emit(format!("{} %xmm0, (%rcx)", ins));
        };
        match canon {
            // ---- loads ----
            "load_ps" => load_ptr(self, &args[0], "movaps"),
            "loadu_ps" => load_ptr(self, &args[0], "movups"),
            "load_pd" => load_ptr(self, &args[0], "movapd"),
            "loadu_pd" => load_ptr(self, &args[0], "movupd"),
            "load_si128" => load_ptr(self, &args[0], "movdqa"),
            "loadu_si128" => load_ptr(self, &args[0], "movdqu"),
            "lddqu_si128" => load_ptr(self, &args[0], "movdqu"),
            "loadl_epi64" => load_ptr(self, &args[0], "movq"),
            "loadl_ps" => load_ptr(self, &args[0], "movlps"),
            "loadl_pd" => load_ptr(self, &args[0], "movlpd"),
            "loadh_epi64" => {
                self.eval(&args[1]);
                self.b.emit("movq (%rax), %xmm1".into());
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm1, (%rsp)".into());
                self.eval(&args[0]);
                self.b.emit("movups (%rsp), %xmm1".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("punpcklqdq %xmm1, %xmm0".into());
            }
            "loadh_ps" | "loadh_pd" => {
                let ins = if canon == "loadh_ps" {
                    "movhps"
                } else {
                    "movhpd"
                };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit(format!("{} (%rax), %xmm0", ins));
            }
            // ---- stores ----
            "store_ps" => store_ptr(self, &args[0], &args[1], "movaps"),
            "storeu_ps" => store_ptr(self, &args[0], &args[1], "movups"),
            "store_pd" => store_ptr(self, &args[0], &args[1], "movapd"),
            "storeu_pd" => store_ptr(self, &args[0], &args[1], "movupd"),
            "store_si128" => store_ptr(self, &args[0], &args[1], "movdqa"),
            "storeu_si128" => store_ptr(self, &args[0], &args[1], "movdqu"),
            "stream_ps" => store_ptr(self, &args[0], &args[1], "movntps"),
            "stream_pd" => store_ptr(self, &args[0], &args[1], "movntpd"),
            "stream_si128" => store_ptr(self, &args[0], &args[1], "movntdq"),
            "storel_epi64" => store_ptr(self, &args[0], &args[1], "movq"),
            "storel_ps" => store_ptr(self, &args[0], &args[1], "movlps"),
            "storel_pd" => store_ptr(self, &args[0], &args[1], "movlpd"),
            "storeh_epi64" => {
                self.eval(&args[0]);
                self.push();
                self.eval(&args[1]);
                self.pop_second();
                self.b.emit("punpckhqdq %xmm0, %xmm0".into());
                self.b.emit("movq %xmm0, (%rcx)".into());
            }
            "storeh_ps" => store_ptr(self, &args[0], &args[1], "movhps"),
            "storeh_pd" => store_ptr(self, &args[0], &args[1], "movhpd"),
            // ---- setzero ----
            "setzero_ps" => self.b.emit("xorps %xmm0, %xmm0".into()),
            "setzero_pd" => self.b.emit("xorpd %xmm0, %xmm0".into()),
            "setzero_si128" => self.b.emit("pxor %xmm0, %xmm0".into()),
            // ---- moves/casts between vector types (no-op: same reg) ----
            "castps_si128" | "castsi128_ps" | "castpd_ps" | "castps_pd" | "castsi128_pd"
            | "castpd_si128" | "mov_ps" | "mov_pd" => {
                self.eval(&args[0]);
            }
            "move_ss" => {
                binop2(self, &args[0], &args[1], "movss");
            }
            "move_sd" => {
                binop2(self, &args[0], &args[1], "movsd");
            }
            "movhl_ps" => binop2(self, &args[0], &args[1], "movhlps"),
            "movlh_ps" => binop2(self, &args[0], &args[1], "movlhps"),
            "movelh_ps" => binop2(self, &args[0], &args[1], "punpckldq"),
            // ---- set / setr / set1 ----
            "set_ss" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %xmm0".into());
                self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
            }
            "set_sd" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %xmm0".into());
            }
            _ if canon.starts_with("set_")
                || canon.starts_with("setr_")
                || canon.starts_with("set1_") =>
            {
                self.gen_ia32_set(canon, args);
            }
            // ---- float scalar/vector arithmetic ----
            _ if [
                "add_ps", "sub_ps", "mul_ps", "div_ps", "min_ps", "max_ps", "add_pd", "sub_pd",
                "mul_pd", "div_pd", "min_pd", "max_pd", "add_ss", "sub_ss", "mul_ss", "div_ss",
                "min_ss", "max_ss", "add_sd", "sub_sd", "mul_sd", "div_sd", "min_sd", "max_sd",
            ]
            .contains(&canon) =>
            {
                let ins = canon.replace('_', "");
                binop2(self, &args[0], &args[1], &ins);
            }
            _ if [
                "sqrt_ps", "rsqrt_ps", "rcp_ps", "sqrt_pd", "sqrt_ss", "rsqrt_ss", "rcp_ss",
                "sqrt_sd",
            ]
            .contains(&canon) =>
            {
                let ins = canon.replace('_', "");
                unop1(self, &args[0], &ins);
            }
            _ if canon.starts_with("cmp")
                && (canon.ends_with("_ps")
                    || canon.ends_with("_pd")
                    || canon.ends_with("_ss")
                    || canon.ends_with("_sd")) =>
            {
                let (base, immv) = canon.split_at(canon.rfind('_').unwrap());
                let code = match base {
                    "cmpeq" => 0,
                    "cmplt" => 1,
                    "cmple" => 2,
                    "cmpneq" => 4,
                    "cmpgt" => 5,
                    "cmpge" => 6,
                    _ => 0,
                };
                let ins = format!("cmp{} ${},", &canon[canon.rfind('_').unwrap() + 1..], code);
                let _ = immv;
                binop2(self, &args[0], &args[1], &ins);
            }
            // ---- integer arithmetic/logic/minmax (binop pattern) ----
            _ if [
                "add_epi8",
                "add_epi16",
                "add_epi32",
                "add_epi64",
                "sub_epi8",
                "sub_epi16",
                "sub_epi32",
                "sub_epi64",
                "mul_epu32",
                "mulhi_epu16",
                "mulhi_epi16",
                "mullo_epi32",
                "mullo_epi16",
                "mulhrs_epi16",
                "madd_epi16",
                "maddubs_epi16",
                "avg_epu8",
                "avg_epu16",
                "and_si128",
                "andnot_si128",
                "or_si128",
                "xor_si128",
                "cmpeq_epi8",
                "cmpeq_epi16",
                "cmpeq_epi32",
                "cmpeq_epi64",
                "cmpgt_epi8",
                "cmpgt_epi16",
                "cmpgt_epi32",
                "cmpgt_epi64",
                "min_epu8",
                "max_epu8",
                "min_epi8",
                "max_epi8",
                "min_epu16",
                "max_epu16",
                "min_epi16",
                "max_epi16",
                "min_epi32",
                "max_epi32",
                "sad_epu8",
                "sign_epi8",
                "sign_epi16",
                "sign_epi32",
                "shuffle_epi8",
                "hadd_ps",
                "hadd_pd",
                "hsub_ps",
                "hsub_pd",
                "addsub_ps",
                "addsub_pd",
                "unpacklo_ps",
                "unpackhi_ps",
                "unpacklo_pd",
                "unpackhi_pd",
                "unpacklo_epi8",
                "unpackhi_epi8",
                "unpacklo_epi16",
                "unpackhi_epi16",
                "unpacklo_epi32",
                "unpackhi_epi32",
                "unpacklo_epi64",
                "unpackhi_epi64",
                "packus_epi16",
                "packss_epi16",
                "packus_epi32",
                "packs_epi32",
                "packssdw",
            ]
            .contains(&canon) =>
            {
                let ins: &str = match canon {
                    "add_epi8" => "paddb",
                    "add_epi16" => "paddw",
                    "add_epi32" => "paddd",
                    "add_epi64" => "paddq",
                    "sub_epi8" => "psubb",
                    "sub_epi16" => "psubw",
                    "sub_epi32" => "psubd",
                    "sub_epi64" => "psubq",
                    "mul_epu32" => "pmuludq",
                    "mulhi_epu16" => "pmulhuw",
                    "mulhi_epi16" => "pmulhw",
                    "mullo_epi32" => "pmulld",
                    "mullo_epi16" => "pmullw",
                    "mulhrs_epi16" => "pmulhrsw",
                    "madd_epi16" => "pmaddwd",
                    "maddubs_epi16" => "pmaddubsw",
                    "avg_epu8" => "pavgb",
                    "avg_epu16" => "pavgw",
                    "and_si128" => "pand",
                    "andnot_si128" => "pandn",
                    "or_si128" => "por",
                    "xor_si128" => "pxor",
                    "cmpeq_epi8" => "pcmpeqb",
                    "cmpeq_epi16" => "pcmpeqw",
                    "cmpeq_epi32" => "pcmpeqd",
                    "cmpeq_epi64" => "pcmpeqq",
                    "cmpgt_epi8" => "pcmpgtb",
                    "cmpgt_epi16" => "pcmpgtw",
                    "cmpgt_epi32" => "pcmpgtd",
                    "cmpgt_epi64" => "pcmpgtq",
                    "min_epu8" => "pminub",
                    "max_epu8" => "pmaxub",
                    "min_epi8" => "pminsb",
                    "max_epi8" => "pmaxsb",
                    "min_epu16" => "pminuw",
                    "max_epu16" => "pmaxuw",
                    "min_epi16" => "pminsw",
                    "max_epi16" => "pmaxsw",
                    "min_epi32" => "pminsd",
                    "max_epi32" => "pmaxsd",
                    "sad_epu8" => "psadbw",
                    "sign_epi8" => "psignb",
                    "sign_epi16" => "psignw",
                    "sign_epi32" => "psignd",
                    "shuffle_epi8" => "pshufb",
                    "hadd_ps" => "haddps",
                    "hadd_pd" => "haddpd",
                    "hsub_ps" => "hsubps",
                    "hsub_pd" => "hsubpd",
                    "addsub_ps" => "addsubps",
                    "addsub_pd" => "addsubpd",
                    "unpacklo_ps" => "unpcklps",
                    "unpackhi_ps" => "unpckhps",
                    "unpacklo_pd" => "unpcklpd",
                    "unpackhi_pd" => "unpckhpd",
                    "unpacklo_epi8" => "punpcklbw",
                    "unpackhi_epi8" => "punpckhbw",
                    "unpacklo_epi16" => "punpcklwd",
                    "unpackhi_epi16" => "punpckhwd",
                    "unpacklo_epi32" => "punpckldq",
                    "unpackhi_epi32" => "punpckhdq",
                    "unpacklo_epi64" => "punpcklqdq",
                    "unpackhi_epi64" => "punpckhqdq",
                    "packus_epi16" => "packuswb",
                    "packss_epi16" => "packsswb",
                    "packus_epi32" => "packusdw",
                    "packs_epi32" | "packssdw" => "packssdw",
                    _ => unreachable!(),
                };
                binop2(self, &args[0], &args[1], ins);
            }
            _ if ["abs_epi8", "abs_epi16", "abs_epi32"].contains(&canon) => {
                let ins = match canon {
                    "abs_epi8" => "pabsb",
                    "abs_epi16" => "pabsw",
                    _ => "pabsd",
                };
                unop1(self, &args[0], ins);
            }
            // ---- shifts ----
            _ if canon.starts_with("sll")
                || canon.starts_with("srl")
                || canon.starts_with("sra")
                || canon.starts_with("slli")
                || canon.starts_with("srli")
                || canon.starts_with("srai") =>
            {
                let is_imm =
                    canon.contains("lli") || canon.contains("rli") || canon.contains("rai");
                let ins = match canon {
                    "slli_epi8" => "psllw",
                    "sll_epi8" => "psllw",
                    "slli_epi16" => "psllw",
                    "sll_epi16" => "psllw",
                    "slli_epi32" => "pslld",
                    "sll_epi32" => "pslld",
                    "slli_epi64" => "psllq",
                    "sll_epi64" => "psllq",
                    "srli_epi8" => "psrlw",
                    "srl_epi8" => "psrlw",
                    "srli_epi16" => "psrlw",
                    "srl_epi16" => "psrlw",
                    "srli_epi32" => "psrld",
                    "srl_epi32" => "psrld",
                    "srli_epi64" => "psrlq",
                    "srl_epi64" => "psrlq",
                    "srai_epi16" => "psraw",
                    "sra_epi16" => "psraw",
                    "srai_epi32" => "psrad",
                    "sra_epi32" => "psrad",
                    "slli_si128" => "pslldq",
                    "srli_si128" => "psrldq",
                    _ => unreachable!(),
                };
                if is_imm {
                    self.eval(&args[0]);
                    let iv = imm(self, &args[1]);
                    self.b.emit(format!("{} ${}, %xmm0", ins, iv));
                } else {
                    binop2(self, &args[0], &args[1], ins);
                }
            }
            // ---- shuffles/blends with immediate ----
            _ if [
                "shuffle_ps",
                "shuffle_pd",
                "shuffle_epi32",
                "shufflehi_epi16",
                "shufflelo_epi16",
                "blend_ps",
                "blend_pd",
                "alignr_epi8",
            ]
            .contains(&canon) =>
            {
                let (ins, unary) = match canon {
                    "shuffle_ps" => ("shufps", false),
                    "shuffle_pd" => ("shufpd", false),
                    "shuffle_epi32" => ("pshufd", true),
                    "shufflehi_epi16" => ("pshufhw", true),
                    "shufflelo_epi16" => ("pshuflw", true),
                    "blend_ps" => ("blendps", false),
                    "blend_pd" => ("blendpd", false),
                    _ => ("palignr", false),
                };
                let iv = imm(self, &args[args.len() - 1]);
                if unary {
                    self.eval(&args[0]);
                    self.b.emit(format!("{} ${}, %xmm0, %xmm0", ins, iv));
                } else {
                    binop2(self, &args[0], &args[1], &format!("{} ${},", ins, iv));
                }
            }
            _ if canon.starts_with("round_") => {
                let ins = canon.replace('_', "");
                let iv = imm(self, &args[args.len() - 1]);
                if args.len() == 3 {
                    binop2(self, &args[0], &args[1], &format!("{} ${},", ins, iv));
                } else {
                    self.eval(&args[0]);
                    self.b.emit(format!("{} ${}, %xmm0, %xmm0", ins, iv));
                }
            }
            // ---- conversions ----
            "cvtps_pd" => unop1(self, &args[0], "cvtps2pd"),
            "cvtpd_ps" => unop1(self, &args[0], "cvtpd2ps"),
            "cvttps_epi32" => unop1(self, &args[0], "cvttps2dq"),
            "cvtps_epi32" => unop1(self, &args[0], "cvtps2dq"),
            "cvttpd_epi32" => unop1(self, &args[0], "cvttpd2dq"),
            "cvtpd_epi32" => unop1(self, &args[0], "cvtpd2dq"),
            "cvtepi32_ps" => unop1(self, &args[0], "cvtdq2ps"),
            "cvtepi32_pd" => unop1(self, &args[0], "cvtdq2pd"),
            "cvtepi8_epi16" => unop1(self, &args[0], "pmovsxbw"),
            "cvtepi8_epi32" => unop1(self, &args[0], "pmovsxdq"),
            "cvtepi16_epi32" => unop1(self, &args[0], "pmovsxwd"),
            "cvtepi32_epi64" => unop1(self, &args[0], "pmovsxdq"),
            "cvtepu8_epi16" => unop1(self, &args[0], "pmovzxbw"),
            "cvtepu8_epi32" => unop1(self, &args[0], "pmovzxdq"),
            "cvtepu16_epi32" => unop1(self, &args[0], "pmovzxwd"),
            "cvtepu32_epi64" => unop1(self, &args[0], "pmovzxdq"),
            "cvtlo_pd" => binop2(self, &args[0], &args[1], "unpcklpd"),
            "cvthigh_pd" => binop2(self, &args[0], &args[1], "shufpd $1,"),
            "cvtlo_ps" => binop2(self, &args[0], &args[1], "unpcklps"),
            "cvthigh_ps" => binop2(self, &args[0], &args[1], "shufps $238,"),
            "cvtsi32_ss" | "cvtsi32_sd" => {
                let opcode = if canon == "cvtsi32_ss" {
                    "cvtsi2ss"
                } else {
                    "cvtsi2sd"
                };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("movaps %xmm0, %xmm1".into());
                self.b.emit(format!("{} %eax, %xmm1", opcode));
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                let merge = if canon == "cvtsi32_ss" {
                    "movss %xmm1, %xmm0"
                } else {
                    "movsd %xmm1, %xmm0"
                };
                self.b.emit(merge.into());
            }
            "cvtss_si32" => {
                self.eval(&args[0]);
                self.b.emit("cvtss2si %xmm0, %rax".into());
            }
            "cvttss_si32" => {
                self.eval(&args[0]);
                self.b.emit("cvttss2si %xmm0, %rax".into());
            }
            "cvtsd_si32" => {
                self.eval(&args[0]);
                self.b.emit("cvtsd2si %xmm0, %rax".into());
            }
            "cvttsd_si32" => {
                self.eval(&args[0]);
                self.b.emit("cvttsd2si %xmm0, %rax".into());
            }
            "cvtsd_ss" => {
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("cvtsd2ss %xmm0, %xmm1".into());
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("movss %xmm1, %xmm0".into());
            }
            "cvtss_sd" => {
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                self.b.emit("cvtss2sd %xmm0, %xmm1".into());
                self.b.emit("movups (%rsp), %xmm0".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit("movsd %xmm1, %xmm0".into());
            }
            "cvtss_f32" => {
                self.eval(&args[0]);
                self.b.emit("movd %xmm0, %eax".into());
                self.b.emit("movq %rax, %xmm0".into());
                self.b.emit("cvtss2sd %xmm0, %xmm0".into());
                self.b.emit("movq %xmm0, %rax".into());
            }
            "cvtsd_f64" => {
                self.eval(&args[0]);
                self.b.emit("movq %xmm0, %rax".into());
            }
            "cvtsi64_si128" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %xmm0".into());
            }
            "cvtsi32_si128" => {
                self.eval(&args[0]);
                self.b.emit("movd %eax, %xmm0".into());
            }
            "cvtsi128_si64" => {
                self.eval(&args[0]);
                self.b.emit("movq %xmm0, %rax".into());
            }
            "cvtsi128_si32" => {
                self.eval(&args[0]);
                self.b.emit("movd %xmm0, %eax".into());
            }
            "movemask_ps" => {
                self.eval(&args[0]);
                self.b.emit("movmskps %xmm0, %rax".into());
            }
            "movemask_pd" => {
                self.eval(&args[0]);
                self.b.emit("movmskpd %xmm0, %rax".into());
            }
            "movemask_epi8" => {
                self.eval(&args[0]);
                self.b.emit("pmovmskb %xmm0, %rax".into());
            }
            "extract_ps" | "extract_epi32" => {
                self.eval(&args[0]);
                let iv = imm(self, &args[1]);
                self.b.emit(format!("pextrd ${}, %xmm0, %eax", iv));
            }
            "insert_epi32" | "insert_epi16" => {
                let ins = if canon == "insert_epi16" {
                    "pinsrw"
                } else {
                    "pinsrd"
                };
                self.eval(&args[0]);
                self.b.emit("subq $16, %rsp".into());
                self.sp_off += 16;
                self.b.emit("movups %xmm0, (%rsp)".into());
                self.eval(&args[1]);
                let iv = imm(self, &args[2]);
                self.b.emit("movups (%rsp), %xmm1".into());
                self.b.emit("addq $16, %rsp".into());
                self.sp_off -= 16;
                self.b.emit(format!("{} ${}, %eax, %xmm1", ins, iv));
                self.b.emit("movaps %xmm1, %xmm0".into());
            }
            "bswap_si128" => {
                self.eval(&args[0]);
                let mask: [u8; 16] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];
                let label = self.f80_const_label(mask);
                self.b.emit(format!("movdqa {}(%rip), %xmm1", label));
                self.b.emit("pshufb %xmm1, %xmm0".into());
            }
            "popcnt_u32" => {
                self.eval(&args[0]);
                self.b.emit("popcnt %eax, %eax".into());
            }
            "popcnt_u64" => {
                self.eval(&args[0]);
                self.b.emit("popcnt %rax, %rax".into());
            }
            "lzcnt_u16" => {
                self.eval(&args[0]);
                self.b.emit("lzcntw %ax, %ax".into());
            }
            "lzcnt_u32" => {
                self.eval(&args[0]);
                self.b.emit("lzcntl %eax, %eax".into());
            }
            "lzcnt_u64" => {
                self.eval(&args[0]);
                self.b.emit("lzcntq %rax, %rax".into());
            }
            "tzcnt_u16" => {
                self.eval(&args[0]);
                self.b.emit("tzcntw %ax, %ax".into());
            }
            "tzcnt_u32" => {
                self.eval(&args[0]);
                self.b.emit("tzcntl %eax, %eax".into());
            }
            "tzcnt_u64" => {
                self.eval(&args[0]);
                self.b.emit("tzcntq %rax, %rax".into());
            }
            "pause" => self.b.emit("pause".into()),
            "sfence" => self.b.emit("sfence".into()),
            "mfence" => self.b.emit("mfence".into()),
            "lfence" => self.b.emit("lfence".into()),
            "empty" => self.b.emit("emms".into()),
            "prefetch" => {
                self.eval(&args[0]);
                let hint = imm(self, &args[1]);
                let ins = match hint {
                    0 => "prefetchnta",
                    1 => "prefetcht2",
                    2 => "prefetcht1",
                    _ => "prefetcht0",
                };
                self.b.emit(format!("{} (%rax)", ins));
            }
            "malloc" => {
                self.eval(&args[1]);
                self.push();
                self.eval(&args[0]);
                self.b.emit("movq %rax, %rdi".into());
                self.pop_second();
                self.b.emit("movq %rcx, %rsi".into());
                self.b.emit("call aligned_alloc".into());
            }
            "free" => {
                self.eval(&args[0]);
                self.b.emit("movq %rax, %rdi".into());
                self.b.emit("call free".into());
                self.b.imm(0);
            }
            _ => panic!("unsupported intrinsic {}", canon),
        }
    }

    pub(super) fn gen_ia32_set(&mut self, canon: &str, args: &[Expr]) {
        // set1_*: broadcast one scalar.
        if let Some(rest) = canon.strip_prefix("set1_") {
            let _ = rest;
            match canon {
                "set1_ps" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("cvtsd2ss %xmm0, %xmm0".into());
                    self.b.emit("unpcklps %xmm0, %xmm0".into());
                    self.b.emit("movlhps %xmm0, %xmm0".into());
                }
                "set1_pd" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("unpcklpd %xmm0, %xmm0".into());
                }
                "set1_epi64x" => {
                    self.eval(&args[0]);
                    self.b.emit("movq %rax, %xmm0".into());
                    self.b.emit("punpcklqdq %xmm0, %xmm0".into());
                }
                "set1_epi32" => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pshufd $0, %xmm0, %xmm0".into());
                }
                "set1_epi16" => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pshuflw $0, %xmm0, %xmm0".into());
                    self.b.emit("pshufhw $0, %xmm0, %xmm0".into());
                }
                _ => {
                    self.eval(&args[0]);
                    self.b.emit("movd %eax, %xmm0".into());
                    self.b.emit("pxor %xmm1, %xmm1".into());
                    self.b.emit("pshufb %xmm1, %xmm0".into());
                }
            }
            return;
        }
        // set_* / setr_*: build in a 16-byte temp, then load.
        let reversed = canon.starts_with("setr_");
        let elem_ty: Type = match canon {
            "set_ps" | "setr_ps" => Type::F32,
            "set_pd" | "setr_pd" => Type::F64,
            "set_epi64x" | "setr_epi64x" => Type::I64,
            "set_epi32" | "setr_epi32" => Type::I32,
            "set_epi16" | "setr_epi16" => Type::I16,
            _ => Type::I8,
        };
        let esz = self.type_size(&elem_ty);
        let mark = self.cx_new_temp(&Type::I64);
        let n = args.len();
        for (idx, a) in args.iter().enumerate() {
            let lane = if reversed { idx } else { n - 1 - idx };
            self.eval(a);
            let aty = self.parser.expr_type(a);
            if aty != elem_ty {
                self.cast_conv(&aty, &elem_ty);
            }
            self.cx_store_part(mark, lane * esz, &elem_ty);
        }
        self.cx_temp_addr(mark);
        self.b.emit("movups (%rax), %xmm0".into());
        self.drop_slots(2);
    }

    pub(super) fn try_tail_call(&mut self, e: &Expr, ret_ty: &Type) -> bool {
        if self.opt_level < 2
            || !self.b.supports_tail_call()
            || !self.vla_stack.is_empty()
            || self.cur_sret.is_some()
        {
            return false;
        }
        if matches!(
            ret_ty,
            Type::Struct { .. } | Type::Complex(_) | Type::BitInt(..)
        ) || is_wide_type(ret_ty)
            || self.is_f80(ret_ty)
            || is_double_ty(ret_ty)
        {
            return false;
        }
        let Expr::Call {
            callee,
            args,
            ret_buf: None,
        } = e
        else {
            return false;
        };
        let Expr::Ident(csym) = self.parser.expr_ref(*callee) else {
            return false;
        };
        let (varargs, ptypes, cret) = match self.parser.sym_ty(*csym) {
            Type::Func {
                varargs,
                params,
                ret,
                ..
            } => (*varargs, params.clone(), (**ret).clone()),
            _ => return false,
        };
        if matches!(
            cret,
            Type::Struct { .. } | Type::Complex(_) | Type::BitInt(..)
        ) || is_wide_type(&cret)
            || self.is_f80(&cret)
            || is_double_ty(&cret)
            || (matches!(ret_ty, Type::Bool) && !matches!(cret, Type::Bool))
            || (is_int_ty(ret_ty)
                && is_int_ty(&cret)
                && self.type_size(ret_ty) < self.type_size(&cret))
        {
            return false;
        }
        if varargs || args.len() > 6 || !self.addr_taken.is_empty() {
            return false;
        }
        let name = self.parser.syms[*csym].link_name().to_string();
        if name.starts_with("__crusty_") || name.starts_with("__builtin_") {
            return false;
        }
        let direct = Some(name);
        let targets: Vec<Type> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                ptypes
                    .get(i)
                    .map(|t| (**t).clone())
                    .unwrap_or_else(|| self.parser.expr_type(a))
            })
            .collect();
        if !self.direct_call_ok(&direct, &None, args, &targets) {
            return false;
        }
        let Some(name) = direct else {
            return false;
        };
        for i in [0usize, 1, 4, 5, 2, 3] {
            if i >= args.len() {
                continue;
            }
            let arg = &args[i];
            let from = self.parser.expr_type(arg);
            self.eval(arg);
            let to = &targets[i];
            let numeric = |t: &Type| {
                is_int_ty(t) || is_double_ty(t) || crate::ast::decimal_width(t).is_some()
            };
            if from != *to && numeric(&from) && numeric(to) {
                self.cast_conv(&from, to);
            }
            self.b.emit(format!(
                "movq %rax, %{}",
                ["rdi", "rsi", "rdx", "rcx", "r8", "r9"][i]
            ));
        }
        self.b.tail_call(&name);
        true
    }
}
