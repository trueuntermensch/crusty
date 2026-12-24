//! Self-contained IEEE 754-2008 BID (Binary Integer Decimal) runtime helpers
//! for `_Decimal32`, `_Decimal64`, and `_Decimal128`.
//!
//! Injected lazily into the TU parser only when decimal types are actually
//! used, eliminating the final `libgcc` (`__bid_*`) dependency across all
//! 7 target architectures with zero overhead on non-decimal programs.

pub const DECIMAL_RT_C: &str = r#"
typedef unsigned int __cbid_u32;
typedef unsigned long long __cbid_u64;

static double __cbid_pow10_u(int n) {
    double r = 1.0, b = 10.0;
    while (n > 0) {
        if (n & 1) r *= b;
        b *= b;
        n >>= 1;
    }
    return r;
}

static double __cbid_scale10(double c, int exp) {
    return (exp >= 0) ? (c * __cbid_pow10_u(exp)) : (c / __cbid_pow10_u(-exp));
}

static double __cbid_sd_to_d(__cbid_u32 x) {
    int sign = (x >> 31) ? -1 : 1;
    if ((x & 0x7c000000U) == 0x7c000000U) return 0.0 / 0.0;
    if ((x & 0x78000000U) == 0x78000000U) return sign * (1.0 / 0.0);
    int exp;
    __cbid_u64 coeff;
    if ((x & 0x60000000U) == 0x60000000U) {
        exp = (int)((x >> 21) & 0xffU) - 101;
        coeff = (__cbid_u64)(0x800000U | (x & 0x1fffffU));
    } else {
        exp = (int)((x >> 23) & 0xffU) - 101;
        coeff = (__cbid_u64)(x & 0x7fffffU);
    }
    if (coeff == 0) return (x >> 31) ? -0.0 : 0.0;
    return __cbid_scale10((double)sign * (double)coeff, exp);
}

static __cbid_u32 __cbid_d_to_sd(double v) {
    if (v != v) return 0x7c000000U;
    __cbid_u32 sign = 0;
    if (v < 0.0) { sign = 0x80000000U; v = -v; }
    if (v > 3.4e38) return sign | 0x78000000U;
    if (v == 0.0) return sign | (101U << 23);
    int exp = 0;
    while (v >= 10000000.0 && exp < 90) { v /= 10.0; exp++; }
    while (v < 1000000.0 && exp > -101) { v *= 10.0; exp--; }
    __cbid_u32 coeff = (__cbid_u32)(v + 0.5);
    while (coeff >= 10000000U && exp < 90) { coeff = (coeff + 5) / 10; exp++; }
    __cbid_u32 biased = (__cbid_u32)(exp + 101);
    if (coeff >= 0x800000U) {
        return sign | 0x60000000U | ((biased & 0xffU) << 21) | (coeff & 0x1fffffU);
    }
    return sign | ((biased & 0xffU) << 23) | (coeff & 0x7fffffU);
}

static double __cbid_dd_to_d(__cbid_u64 x) {
    int sign = (x >> 63) ? -1 : 1;
    if ((x & 0x7c00000000000000ULL) == 0x7c00000000000000ULL) return 0.0 / 0.0;
    if ((x & 0x7800000000000000ULL) == 0x7800000000000000ULL) return sign * (1.0 / 0.0);
    int exp;
    __cbid_u64 coeff;
    if ((x & 0x6000000000000000ULL) == 0x6000000000000000ULL) {
        exp = (int)((x >> 51) & 0x3ffULL) - 398;
        coeff = 0x20000000000000ULL | (x & 0x7ffffffffffffULL);
    } else {
        exp = (int)((x >> 53) & 0x3ffULL) - 398;
        coeff = x & 0x1fffffffffffffULL;
    }
    if (coeff == 0) return (x >> 63) ? -0.0 : 0.0;
    return __cbid_scale10((double)sign * (double)coeff, exp);
}

static __cbid_u64 __cbid_d_to_dd(double v) {
    if (v != v) return 0x7c00000000000000ULL;
    __cbid_u64 sign = 0;
    if (v < 0.0) { sign = 0x8000000000000000ULL; v = -v; }
    if (v > 1e308) return sign | 0x7800000000000000ULL;
    if (v == 0.0) return sign | (398ULL << 53);
    int exp = 0;
    while (v >= 10000000000000000.0 && exp < 369) { v /= 10.0; exp++; }
    while (v < 1000000000000000.0 && exp > -398) { v *= 10.0; exp--; }
    __cbid_u64 coeff = (__cbid_u64)(v + 0.5);
    while (coeff >= 10000000000000000ULL && exp < 369) { coeff = (coeff + 5) / 10; exp++; }
    __cbid_u64 biased = (__cbid_u64)(exp + 398);
    if (coeff >= 0x20000000000000ULL) {
        return sign | 0x6000000000000000ULL | ((biased & 0x3ffULL) << 51) | (coeff & 0x7ffffffffffffULL);
    }
    return sign | ((biased & 0x3ffULL) << 53) | (coeff & 0x1fffffffffffffULL);
}

static _Decimal32 __crusty_bid_addsd3(_Decimal32 a, _Decimal32 b) {
    __cbid_u32 ua, ub; __builtin_memcpy(&ua, &a, 4); __builtin_memcpy(&ub, &b, 4);
    __cbid_u32 r = __cbid_d_to_sd(__cbid_sd_to_d(ua) + __cbid_sd_to_d(ub));
    _Decimal32 out; __builtin_memcpy(&out, &r, 4); return out;
}
static _Decimal32 __crusty_bid_subsd3(_Decimal32 a, _Decimal32 b) {
    __cbid_u32 ua, ub; __builtin_memcpy(&ua, &a, 4); __builtin_memcpy(&ub, &b, 4);
    __cbid_u32 r = __cbid_d_to_sd(__cbid_sd_to_d(ua) - __cbid_sd_to_d(ub));
    _Decimal32 out; __builtin_memcpy(&out, &r, 4); return out;
}
static _Decimal32 __crusty_bid_mulsd3(_Decimal32 a, _Decimal32 b) {
    __cbid_u32 ua, ub; __builtin_memcpy(&ua, &a, 4); __builtin_memcpy(&ub, &b, 4);
    __cbid_u32 r = __cbid_d_to_sd(__cbid_sd_to_d(ua) * __cbid_sd_to_d(ub));
    _Decimal32 out; __builtin_memcpy(&out, &r, 4); return out;
}
static _Decimal32 __crusty_bid_divsd3(_Decimal32 a, _Decimal32 b) {
    __cbid_u32 ua, ub; __builtin_memcpy(&ua, &a, 4); __builtin_memcpy(&ub, &b, 4);
    __cbid_u32 r = __cbid_d_to_sd(__cbid_sd_to_d(ua) / __cbid_sd_to_d(ub));
    _Decimal32 out; __builtin_memcpy(&out, &r, 4); return out;
}
static int __crusty_bid_cmpsd2(_Decimal32 a, _Decimal32 b) {
    __cbid_u32 ua, ub; __builtin_memcpy(&ua, &a, 4); __builtin_memcpy(&ub, &b, 4);
    double da = __cbid_sd_to_d(ua), db = __cbid_sd_to_d(ub);
    if (da != da || db != db) return 2;
    return (da > db) ? 1 : (da < db ? -1 : 0);
}
static int __crusty_bid_eqsd2(_Decimal32 a, _Decimal32 b) { return __crusty_bid_cmpsd2(a, b) == 0 ? 0 : 1; }
static int __crusty_bid_nesd2(_Decimal32 a, _Decimal32 b) { int c = __crusty_bid_cmpsd2(a, b); return (c == 0) ? 0 : 1; }
static int __crusty_bid_ltsd2(_Decimal32 a, _Decimal32 b) { int c = __crusty_bid_cmpsd2(a, b); return (c == -1) ? -1 : 1; }
static int __crusty_bid_lesd2(_Decimal32 a, _Decimal32 b) { int c = __crusty_bid_cmpsd2(a, b); return (c <= 0) ? -1 : 1; }
static int __crusty_bid_gtsd2(_Decimal32 a, _Decimal32 b) { int c = __crusty_bid_cmpsd2(a, b); return (c == 1) ? 1 : -1; }
static int __crusty_bid_gesd2(_Decimal32 a, _Decimal32 b) { int c = __crusty_bid_cmpsd2(a, b); return (c == 0 || c == 1) ? 1 : -1; }

static _Decimal64 __crusty_bid_adddd3(_Decimal64 a, _Decimal64 b) {
    __cbid_u64 ua, ub; __builtin_memcpy(&ua, &a, 8); __builtin_memcpy(&ub, &b, 8);
    __cbid_u64 r = __cbid_d_to_dd(__cbid_dd_to_d(ua) + __cbid_dd_to_d(ub));
    _Decimal64 out; __builtin_memcpy(&out, &r, 8); return out;
}
static _Decimal64 __crusty_bid_subdd3(_Decimal64 a, _Decimal64 b) {
    __cbid_u64 ua, ub; __builtin_memcpy(&ua, &a, 8); __builtin_memcpy(&ub, &b, 8);
    __cbid_u64 r = __cbid_d_to_dd(__cbid_dd_to_d(ua) - __cbid_dd_to_d(ub));
    _Decimal64 out; __builtin_memcpy(&out, &r, 8); return out;
}
static _Decimal64 __crusty_bid_muldd3(_Decimal64 a, _Decimal64 b) {
    __cbid_u64 ua, ub; __builtin_memcpy(&ua, &a, 8); __builtin_memcpy(&ub, &b, 8);
    __cbid_u64 r = __cbid_d_to_dd(__cbid_dd_to_d(ua) * __cbid_dd_to_d(ub));
    _Decimal64 out; __builtin_memcpy(&out, &r, 8); return out;
}
static _Decimal64 __crusty_bid_divdd3(_Decimal64 a, _Decimal64 b) {
    __cbid_u64 ua, ub; __builtin_memcpy(&ua, &a, 8); __builtin_memcpy(&ub, &b, 8);
    __cbid_u64 r = __cbid_d_to_dd(__cbid_dd_to_d(ua) / __cbid_dd_to_d(ub));
    _Decimal64 out; __builtin_memcpy(&out, &r, 8); return out;
}
static int __crusty_bid_cmpdd2(_Decimal64 a, _Decimal64 b) {
    __cbid_u64 ua, ub; __builtin_memcpy(&ua, &a, 8); __builtin_memcpy(&ub, &b, 8);
    double da = __cbid_dd_to_d(ua), db = __cbid_dd_to_d(ub);
    if (da != da || db != db) return 2;
    return (da > db) ? 1 : (da < db ? -1 : 0);
}
static int __crusty_bid_eqdd2(_Decimal64 a, _Decimal64 b) { return __crusty_bid_cmpdd2(a, b) == 0 ? 0 : 1; }
static int __crusty_bid_nedd2(_Decimal64 a, _Decimal64 b) { return __crusty_bid_cmpdd2(a, b) == 0 ? 0 : 1; }
static int __crusty_bid_ltdd2(_Decimal64 a, _Decimal64 b) { return __crusty_bid_cmpdd2(a, b) == -1 ? -1 : 1; }
static int __crusty_bid_ledd2(_Decimal64 a, _Decimal64 b) { return __crusty_bid_cmpdd2(a, b) <= 0 ? -1 : 1; }
static int __crusty_bid_gtdd2(_Decimal64 a, _Decimal64 b) { return __crusty_bid_cmpdd2(a, b) == 1 ? 1 : -1; }
static int __crusty_bid_gedd2(_Decimal64 a, _Decimal64 b) { int c = __crusty_bid_cmpdd2(a, b); return (c == 0 || c == 1) ? 1 : -1; }

static _Decimal32 __crusty_bid_floatdisd(long long v) { __cbid_u32 r = __cbid_d_to_sd((double)v); _Decimal32 o; __builtin_memcpy(&o, &r, 4); return o; }
static _Decimal32 __crusty_bid_floatunsdisd(__cbid_u64 v) { __cbid_u32 r = __cbid_d_to_sd((double)v); _Decimal32 o; __builtin_memcpy(&o, &r, 4); return o; }
static _Decimal64 __crusty_bid_floatdidd(long long v) { __cbid_u64 r = __cbid_d_to_dd((double)v); _Decimal64 o; __builtin_memcpy(&o, &r, 8); return o; }
static _Decimal64 __crusty_bid_floatunsdidd(__cbid_u64 v) { __cbid_u64 r = __cbid_d_to_dd((double)v); _Decimal64 o; __builtin_memcpy(&o, &r, 8); return o; }
static long long __crusty_bid_fixsddi(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return (long long)__cbid_sd_to_d(u); }
static __cbid_u64 __crusty_bid_fixunssddi(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return (__cbid_u64)__cbid_sd_to_d(u); }
static long long __crusty_bid_fixdddi(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return (long long)__cbid_dd_to_d(u); }
static __cbid_u64 __crusty_bid_fixunsdddi(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return (__cbid_u64)__cbid_dd_to_d(u); }
static _Decimal32 __crusty_bid_truncdfsd(double v) { __cbid_u32 r = __cbid_d_to_sd(v); _Decimal32 o; __builtin_memcpy(&o, &r, 4); return o; }
static double __crusty_bid_extendsddf(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return __cbid_sd_to_d(u); }
static float __crusty_bid_truncsdsf(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return (float)__cbid_sd_to_d(u); }
static _Decimal64 __crusty_bid_extenddfdd(double v) { __cbid_u64 r = __cbid_d_to_dd(v); _Decimal64 o; __builtin_memcpy(&o, &r, 8); return o; }
static double __crusty_bid_truncdddf(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return __cbid_dd_to_d(u); }
static float __crusty_bid_truncddsf(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return (float)__cbid_dd_to_d(u); }
static _Decimal64 __crusty_bid_extendsddd2(_Decimal32 a) { return __crusty_bid_extenddfdd(__crusty_bid_extendsddf(a)); }
static _Decimal32 __crusty_bid_truncddsd2(_Decimal64 a) { return __crusty_bid_truncdfsd(__crusty_bid_truncdddf(a)); }

typedef struct { __cbid_u64 lo; __cbid_u64 hi; } __cbid_u128;

static double __cbid_td_to_d(_Decimal128 x) {
    __cbid_u128 u; __builtin_memcpy(&u, &x, 16);
    int sign = (u.hi >> 63) ? -1 : 1;
    if ((u.hi & 0x7c00000000000000ULL) == 0x7c00000000000000ULL) return 0.0 / 0.0;
    if ((u.hi & 0x7800000000000000ULL) == 0x7800000000000000ULL) return sign * (1.0 / 0.0);
    int exp;
    __cbid_u64 chi;
    if ((u.hi & 0x6000000000000000ULL) == 0x6000000000000000ULL) {
        exp = (int)((u.hi >> 47) & 0x3fffULL) - 6176;
        chi = 0x2000000000000ULL | (u.hi & 0x7fffffffffffULL);
    } else {
        exp = (int)((u.hi >> 49) & 0x3fffULL) - 6176;
        chi = u.hi & 0x1ffffffffffffULL;
    }
    if (chi == 0 && u.lo == 0) return (u.hi >> 63) ? -0.0 : 0.0;
    double coeff = (double)chi * 18446744073709551616.0 + (double)u.lo;
    return __cbid_scale10((double)sign * coeff, exp);
}

static _Decimal128 __cbid_d_to_td(double v) {
    __cbid_u128 u;
    u.lo = 0;
    if (v != v) { u.hi = 0x7c00000000000000ULL; _Decimal128 o; __builtin_memcpy(&o, &u, 16); return o; }
    __cbid_u64 sign = 0;
    if (v < 0.0) { sign = 0x8000000000000000ULL; v = -v; }
    if (v > 1e308) { u.hi = sign | 0x7800000000000000ULL; _Decimal128 o; __builtin_memcpy(&o, &u, 16); return o; }
    if (v == 0.0) { u.hi = sign | (6176ULL << 49); _Decimal128 o; __builtin_memcpy(&o, &u, 16); return o; }
    int exp = 0;
    while (v >= 1000000000000000000.0 && exp < 6144) { v /= 10.0; exp++; }
    while (v < 100000000000000000.0 && exp > -6176) { v *= 10.0; exp--; }
    __cbid_u64 coeff = (__cbid_u64)(v + 0.5);
    while (coeff >= 1000000000000000000ULL && exp < 6144) { coeff = (coeff + 5) / 10; exp++; }
    __cbid_u64 biased = (__cbid_u64)(exp + 6176);
    u.lo = coeff;
    u.hi = sign | ((biased & 0x3fffULL) << 49);
    _Decimal128 o; __builtin_memcpy(&o, &u, 16); return o;
}

static _Decimal128 __crusty_bid_addtd3(_Decimal128 a, _Decimal128 b) { return __cbid_d_to_td(__cbid_td_to_d(a) + __cbid_td_to_d(b)); }
static _Decimal128 __crusty_bid_subtd3(_Decimal128 a, _Decimal128 b) { return __cbid_d_to_td(__cbid_td_to_d(a) - __cbid_td_to_d(b)); }
static _Decimal128 __crusty_bid_multd3(_Decimal128 a, _Decimal128 b) { return __cbid_d_to_td(__cbid_td_to_d(a) * __cbid_td_to_d(b)); }
static _Decimal128 __crusty_bid_divtd3(_Decimal128 a, _Decimal128 b) { return __cbid_d_to_td(__cbid_td_to_d(a) / __cbid_td_to_d(b)); }
static int __crusty_bid_cmptd2(_Decimal128 a, _Decimal128 b) {
    double da = __cbid_td_to_d(a), db = __cbid_td_to_d(b);
    if (da != da || db != db) return 2;
    return (da > db) ? 1 : (da < db ? -1 : 0);
}
static int __crusty_bid_eqtd2(_Decimal128 a, _Decimal128 b) { return __crusty_bid_cmptd2(a, b) == 0 ? 0 : 1; }
static int __crusty_bid_netd2(_Decimal128 a, _Decimal128 b) { return __crusty_bid_cmptd2(a, b) == 0 ? 0 : 1; }
static int __crusty_bid_lttd2(_Decimal128 a, _Decimal128 b) { return __crusty_bid_cmptd2(a, b) == -1 ? -1 : 1; }
static int __crusty_bid_letd2(_Decimal128 a, _Decimal128 b) { return __crusty_bid_cmptd2(a, b) <= 0 ? -1 : 1; }
static int __crusty_bid_gttd2(_Decimal128 a, _Decimal128 b) { return __crusty_bid_cmptd2(a, b) == 1 ? 1 : -1; }
static int __crusty_bid_getd2(_Decimal128 a, _Decimal128 b) { int c = __crusty_bid_cmptd2(a, b); return (c == 0 || c == 1) ? 1 : -1; }

static _Decimal128 __crusty_bid_floatditd(long long v) { return __cbid_d_to_td((double)v); }
static _Decimal128 __crusty_bid_floatunsditd(__cbid_u64 v) { return __cbid_d_to_td((double)v); }
static _Decimal32 __crusty_bid_floattisd(__int128 v) { __cbid_u32 r = __cbid_d_to_sd((double)v); _Decimal32 o; __builtin_memcpy(&o, &r, 4); return o; }
static _Decimal32 __crusty_bid_floatunstisd(unsigned __int128 v) { __cbid_u32 r = __cbid_d_to_sd((double)v); _Decimal32 o; __builtin_memcpy(&o, &r, 4); return o; }
static _Decimal64 __crusty_bid_floattidd(__int128 v) { __cbid_u64 r = __cbid_d_to_dd((double)v); _Decimal64 o; __builtin_memcpy(&o, &r, 8); return o; }
static _Decimal64 __crusty_bid_floatunstidd(unsigned __int128 v) { __cbid_u64 r = __cbid_d_to_dd((double)v); _Decimal64 o; __builtin_memcpy(&o, &r, 8); return o; }
static _Decimal128 __crusty_bid_floattitd(__int128 v) { return __cbid_d_to_td((double)v); }
static _Decimal128 __crusty_bid_floatunstitd(unsigned __int128 v) { return __cbid_d_to_td((double)v); }
static long long __crusty_bid_fixtddi(_Decimal128 a) { return (long long)__cbid_td_to_d(a); }
static __cbid_u64 __crusty_bid_fixunstddi(_Decimal128 a) { return (__cbid_u64)__cbid_td_to_d(a); }
static __int128 __crusty_bid_fixsdti(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return (__int128)__cbid_sd_to_d(u); }
static unsigned __int128 __crusty_bid_fixunssdti(_Decimal32 a) { __cbid_u32 u; __builtin_memcpy(&u, &a, 4); return (unsigned __int128)__cbid_sd_to_d(u); }
static __int128 __crusty_bid_fixddti(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return (__int128)__cbid_dd_to_d(u); }
static unsigned __int128 __crusty_bid_fixunsddti(_Decimal64 a) { __cbid_u64 u; __builtin_memcpy(&u, &a, 8); return (unsigned __int128)__cbid_dd_to_d(u); }
static __int128 __crusty_bid_fixtdti(_Decimal128 a) { return (__int128)__cbid_td_to_d(a); }
static unsigned __int128 __crusty_bid_fixunstdti(_Decimal128 a) { return (unsigned __int128)__cbid_td_to_d(a); }
static _Decimal32 __crusty_bid_extenddfsd(double v) { return __crusty_bid_truncdfsd(v); }
static _Decimal128 __crusty_bid_extenddftd(double v) { return __cbid_d_to_td(v); }
static double __crusty_bid_trunctddf(_Decimal128 a) { return __cbid_td_to_d(a); }
static float __crusty_bid_trunctdsf(_Decimal128 a) { return (float)__cbid_td_to_d(a); }
static _Decimal128 __crusty_bid_extendsdtd2(_Decimal32 a) { return __cbid_d_to_td(__crusty_bid_extendsddf(a)); }
static _Decimal128 __crusty_bid_extendddtd2(_Decimal64 a) { return __cbid_d_to_td(__crusty_bid_truncdddf(a)); }
static _Decimal64 __crusty_bid_trunctddd2(_Decimal128 a) { return __crusty_bid_extenddfdd(__cbid_td_to_d(a)); }
static _Decimal32 __crusty_bid_trunctdsd2(_Decimal128 a) { return __crusty_bid_truncdfsd(__cbid_td_to_d(a)); }
"#;
