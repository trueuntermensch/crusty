//! Self-contained IEEE 754 binary128 (`long double`) runtime helpers for
//! 64-bit targets without x87 (`aarch64`, `riscv64`, `loongarch64`, `ppc64le`).
//! Keeps generated objects 100% free of `libgcc` soft-fp dependencies.

pub const F128_RT_C: &str = r#"
typedef unsigned __int128 __crc_u128;

static __crc_u128 __crc_f128_pack(int sign, int exp, __crc_u128 mant113) {
    __crc_u128 s = ((__crc_u128)(sign & 1)) << 127;
    if (exp >= 0x7fff) {
        return s | (((__crc_u128)0x7fff) << 112);
    }
    if (exp <= 0) {
        if (exp < -112) return s;
        int sh = 1 - exp;
        __crc_u128 sub = mant113 >> sh;
        return s | sub;
    }
    __crc_u128 frac = mant113 & ((((__crc_u128)1) << 112) - 1);
    return s | (((__crc_u128)exp) << 112) | frac;
}

static void __crc_f128_unpack(__crc_u128 a, int *sign, int *exp, __crc_u128 *mant) {
    *sign = (int)(a >> 127);
    int e = (int)((a >> 112) & 0x7fff);
    __crc_u128 frac = a & ((((__crc_u128)1) << 112) - 1);
    if (e == 0) {
        *exp = 1;
        *mant = frac;
    } else if (e == 0x7fff) {
        *exp = e;
        *mant = frac;
    } else {
        *exp = e;
        *mant = (((__crc_u128)1) << 112) | frac;
    }
}

__crc_u128 __crc_f128_from_f64(double d) {
    union { double d; unsigned long u; } v;
    v.d = d;
    unsigned long u = v.u;
    int sign = (int)(u >> 63);
    int e = (int)((u >> 52) & 0x7ff);
    unsigned long f = u & ((1UL << 52) - 1);
    if (e == 0 && f == 0) return ((__crc_u128)sign) << 127;
    if (e == 0x7ff) {
        return (((__crc_u128)sign) << 127) | (((__crc_u128)0x7fff) << 112) | (((__crc_u128)f) << 60);
    }
    if (e == 0) {
        int exp = 16383 - 1022;
        __crc_u128 m = (__crc_u128)f;
        while ((m & ((__crc_u128)1 << 52)) == 0) { m <<= 1; exp--; }
        return __crc_f128_pack(sign, exp, m << 60);
    }
    int exp = e - 1023 + 16383;
    return (((__crc_u128)sign) << 127) | (((__crc_u128)exp) << 112) | (((__crc_u128)f) << 60);
}

double __crc_f128_to_f64(__crc_u128 a) {
    int sign, exp;
    __crc_u128 mant;
    __crc_f128_unpack(a, &sign, &exp, &mant);
    union { double d; unsigned long u; } v;
    if (exp == 0x7fff) {
        v.u = ((unsigned long)sign << 63) | (0x7ffUL << 52) | (unsigned long)(mant >> 60);
        return v.d;
    }
    if (mant == 0) {
        v.u = ((unsigned long)sign << 63);
        return v.d;
    }
    while ((mant & (((__crc_u128)1) << 112)) == 0) { mant <<= 1; exp--; }
    int e64 = exp - 16383 + 1023;
    if (e64 >= 0x7ff) {
        v.u = ((unsigned long)sign << 63) | (0x7ffUL << 52);
        return v.d;
    }
    if (e64 <= 0) {
        if (e64 < -52) { v.u = ((unsigned long)sign << 63); return v.d; }
        unsigned long sub = (unsigned long)(mant >> (60 + (1 - e64)));
        v.u = ((unsigned long)sign << 63) | sub;
        return v.d;
    }
    unsigned long f64 = (unsigned long)((mant >> 60) & ((1UL << 52) - 1));
    v.u = ((unsigned long)sign << 63) | ((unsigned long)e64 << 52) | f64;
    return v.d;
}

__crc_u128 __crc_f128_from_u64(unsigned long x) {
    if (x == 0) return 0;
    int msb = 63;
    while (msb > 0 && ((x >> msb) & 1UL) == 0) msb--;
    __crc_u128 mant = ((__crc_u128)x) << (112 - msb);
    return __crc_f128_pack(0, 16383 + msb, mant);
}

__crc_u128 __crc_f128_from_i64(long x) {
    if (x == 0) return 0;
    int sign = x < 0 ? 1 : 0;
    unsigned long ux = sign ? (unsigned long)(-(x + 1)) + 1UL : (unsigned long)x;
    return __crc_f128_from_u64(ux) | (((__crc_u128)sign) << 127);
}

unsigned long __crc_f128_to_u64(__crc_u128 a) {
    int sign, exp;
    __crc_u128 mant;
    __crc_f128_unpack(a, &sign, &exp, &mant);
    if (sign || exp < 16383) return 0;
    int e = exp - 16383;
    if (e >= 64) return ~0UL;
    return (unsigned long)(mant >> (112 - e));
}

long __crc_f128_to_i64(__crc_u128 a) {
    int sign, exp;
    __crc_u128 mant;
    __crc_f128_unpack(a, &sign, &exp, &mant);
    if (exp < 16383) return 0;
    int e = exp - 16383;
    if (e >= 63) return sign ? (-0x7fffffffffffffffL - 1L) : 0x7fffffffffffffffL;
    unsigned long mag = (unsigned long)(mant >> (112 - e));
    return sign ? -(long)mag : (long)mag;
}

__crc_u128 __crc_f128_add(__crc_u128 a, __crc_u128 b) {
    int sa, ea, sb, eb;
    __crc_u128 ma, mb;
    __crc_f128_unpack(a, &sa, &ea, &ma);
    __crc_f128_unpack(b, &sb, &eb, &mb);
    if (ea == 0x7fff) return a;
    if (eb == 0x7fff) return b;
    if (ma == 0) return b;
    if (mb == 0) return a;
    if (ea < eb || (ea == eb && ma < mb)) {
        int ts = sa; sa = sb; sb = ts;
        int te = ea; ea = eb; eb = te;
        __crc_u128 tm = ma; ma = mb; mb = tm;
    }
    int diff = ea - eb;
    if (diff > 115) return __crc_f128_pack(sa, ea, ma);
    mb >>= diff;
    __crc_u128 res;
    if (sa == sb) {
        res = ma + mb;
        if (res & (((__crc_u128)1) << 113)) {
            res >>= 1;
            ea++;
        }
    } else {
        res = ma - mb;
        if (res == 0) return 0;
        while ((res & (((__crc_u128)1) << 112)) == 0 && ea > 0) {
            res <<= 1;
            ea--;
        }
    }
    return __crc_f128_pack(sa, ea, res);
}

__crc_u128 __crc_f128_sub(__crc_u128 a, __crc_u128 b) {
    return __crc_f128_add(a, b ^ (((__crc_u128)1) << 127));
}

__crc_u128 __crc_f128_mul(__crc_u128 a, __crc_u128 b) {
    int sa, ea, sb, eb;
    __crc_u128 ma, mb;
    __crc_f128_unpack(a, &sa, &ea, &ma);
    __crc_f128_unpack(b, &sb, &eb, &mb);
    int sr = sa ^ sb;
    if (ea == 0x7fff || eb == 0x7fff) return (((__crc_u128)sr) << 127) | (((__crc_u128)0x7fff) << 112);
    if (ma == 0 || mb == 0) return ((__crc_u128)sr) << 127;
    while ((ma & (((__crc_u128)1) << 112)) == 0) { ma <<= 1; ea--; }
    while ((mb & (((__crc_u128)1) << 112)) == 0) { mb <<= 1; eb--; }
    unsigned long ah = (unsigned long)(ma >> 56);
    unsigned long al = (unsigned long)(ma & ((1UL << 56) - 1));
    unsigned long bh = (unsigned long)(mb >> 56);
    unsigned long bl = (unsigned long)(mb & ((1UL << 56) - 1));
    __crc_u128 prod = ((__crc_u128)ah * bh);
    __crc_u128 mid = ((__crc_u128)ah * bl) + ((__crc_u128)al * bh);
    __crc_u128 res = prod + (mid >> 56);
    int er = ea + eb - 16383;
    if (res & (((__crc_u128)1) << 113)) {
        res >>= 1;
        er++;
    }
    return __crc_f128_pack(sr, er, res);
}

__crc_u128 __crc_f128_div(__crc_u128 a, __crc_u128 b) {
    int sa, ea, sb, eb;
    __crc_u128 ma, mb;
    __crc_f128_unpack(a, &sa, &ea, &ma);
    __crc_f128_unpack(b, &sb, &eb, &mb);
    int sr = sa ^ sb;
    if (ea == 0x7fff) return (((__crc_u128)sr) << 127) | (((__crc_u128)0x7fff) << 112);
    if (mb == 0) return (((__crc_u128)sr) << 127) | (((__crc_u128)0x7fff) << 112);
    if (ma == 0) return ((__crc_u128)sr) << 127;
    while ((ma & (((__crc_u128)1) << 112)) == 0) { ma <<= 1; ea--; }
    while ((mb & (((__crc_u128)1) << 112)) == 0) { mb <<= 1; eb--; }
    int er = ea - eb + 16383;
    __crc_u128 q = 0;
    __crc_u128 rem = ma;
    for (int i = 112; i >= 0; i--) {
        if (rem >= mb) {
            rem -= mb;
            q |= ((__crc_u128)1) << i;
        }
        rem <<= 1;
    }
    if ((q & (((__crc_u128)1) << 112)) == 0) {
        q <<= 1;
        er--;
    }
    return __crc_f128_pack(sr, er, q);
}

int __crc_f128_cmp(__crc_u128 a, __crc_u128 b) {
    int sa, ea, sb, eb;
    __crc_u128 ma, mb;
    __crc_f128_unpack(a, &sa, &ea, &ma);
    __crc_f128_unpack(b, &sb, &eb, &mb);
    if ((ea == 0x7fff && ma != 0) || (eb == 0x7fff && mb != 0)) return 2;
    if (ma == 0 && mb == 0) return 0;
    if (sa != sb) return sa ? -1 : 1;
    if (a == b) return 0;
    int lt = (ea < eb) || (ea == eb && ma < mb);
    return sa ? (lt ? 1 : -1) : (lt ? -1 : 1);
}
"#;
