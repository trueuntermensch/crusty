// __int128 runtime ops must not depend on libgcc helpers (__multi3,
// __divti3, __udivti3, __modti3, __umodti3, __ashlti3, __lshrti3,
// __ashrti3, __fixdfti, __fixunsdfti, __floattidf, __floatuntidf).
#include <stdio.h>

typedef __int128 i128;
typedef unsigned __int128 u128;

static void pu(const char *tag, u128 v) {
    printf("%s %016llx%016llx\n", tag,
           (unsigned long long)(v >> 64), (unsigned long long)v);
}

static void pfor(const char *tag, i128 v) {
    printf("%s %016llx%016llx\n", tag,
           (unsigned long long)((u128)v >> 64), (unsigned long long)(u128)v);
}

static __attribute__((noinline)) u128 umul(u128 a, u128 b) { return a * b; }
static __attribute__((noinline)) i128 smul(i128 a, i128 b) { return a * b; }
static __attribute__((noinline)) u128 udiv(u128 a, u128 b) { return a / b; }
static __attribute__((noinline)) u128 umod(u128 a, u128 b) { return a % b; }
static __attribute__((noinline)) i128 sdiv(i128 a, i128 b) { return a / b; }
static __attribute__((noinline)) i128 smod(i128 a, i128 b) { return a % b; }
static __attribute__((noinline)) u128 ushl(u128 a, int n) { return a << n; }
static __attribute__((noinline)) u128 ushr(u128 a, int n) { return a >> n; }
static __attribute__((noinline)) i128 sshr(i128 a, int n) { return a >> n; }
static __attribute__((noinline)) double utod(u128 a) { return (double)a; }
static __attribute__((noinline)) double itod(i128 a) { return (double)a; }
static __attribute__((noinline)) i128 dtos(double d) { return (i128)d; }
static __attribute__((noinline)) u128 dtou(double d) { return (u128)d; }

#define U(hi, lo) (((u128)(unsigned long long)(hi) << 64) | (unsigned long long)(lo))
#define S(hi, lo) ((i128)U(hi, lo))

int main(void) {
    static const unsigned long long uv[][2] = {
        {0, 0}, {0, 1}, {0, 7}, {0, 0xffffffffffffffffULL},
        {1, 0}, {0x8000000000000000ULL, 0},
        {0x7fffffffffffffffULL, 0xffffffffffffffffULL},
        {0x0123456789abcdefULL, 0xfedcba9876543210ULL},
    };
    static const unsigned long long sv[][2] = {
        {0, 0}, {0, 1}, {0xffffffffffffffffULL, 0xffffffffffffffffULL},
        {0, 0x8000000000000000ULL}, {0xffffffffffffffffULL, 0x7fffffffffffffffULL},
        {0x7fffffffffffffffULL, 0xffffffffffffffffULL},
        {0x8000000000000000ULL, 0},
        {0x0123456789abcdefULL, 0xfedcba9876543210ULL},
        {0xfedcba9876543210ULL, 0x0f1e2d3c4b5a6978ULL},
    };
    int nun = (int)(sizeof(uv) / sizeof(uv[0]));
    int nsn = (int)(sizeof(sv) / sizeof(sv[0]));
    int i, j;

    for (i = 0; i < nun; i++) {
        for (j = 0; j < nun; j++) {
            pu("umul", umul(U(uv[i][0], uv[i][1]), U(uv[j][0], uv[j][1])));
        }
    }
    for (i = 0; i < nsn; i++) {
        for (j = 0; j < nsn; j += 2) {
            pfor("smul", smul(S(sv[i][0], sv[i][1]), S(sv[j][0], sv[j][1])));
        }
    }
    for (i = 0; i < nun; i++) {
        for (j = 1; j < nun; j++) {
            pu("udiv", udiv(U(uv[i][0], uv[i][1]), U(uv[j][0], uv[j][1])));
            pu("umod", umod(U(uv[i][0], uv[i][1]), U(uv[j][0], uv[j][1])));
        }
    }
    for (i = 0; i < nsn; i++) {
        i128 a = S(sv[i][0], sv[i][1]);
        for (j = 1; j < nsn; j++) {
            if (j == 2) continue;
            pfor("sdiv", sdiv(a, S(sv[j][0], sv[j][1])));
            pfor("smod", smod(a, S(sv[j][0], sv[j][1])));
        }
        pfor("sdiv-1", sdiv(a, (i128)-1));
        pfor("smod-1", smod(a, (i128)-1));
    }

    static const unsigned long long shv[][2] = {
        {0, 1}, {0x0123456789abcdefULL, 0xfedcba9876543210ULL},
        {0x8000000000000000ULL, 0}, {0xffffffffffffffffULL, 0xffffffffffffffffULL},
    };
    static const int shc[] = {0, 1, 7, 31, 32, 63, 64, 65, 100, 126, 127};
    for (i = 0; i < (int)(sizeof(shv) / sizeof(shv[0])); i++) {
        for (j = 0; j < (int)(sizeof(shc) / sizeof(shc[0])); j++) {
            u128 v = U(shv[i][0], shv[i][1]);
            pu("shl", ushl(v, shc[j]));
            pu("lshr", ushr(v, shc[j]));
            pu("ashr", (u128)sshr((i128)v, shc[j]));
        }
    }

    for (i = 0; i < nsn; i++) {
        printf("itod %a\n", itod(S(sv[i][0], sv[i][1])));
    }
    for (i = 0; i < nun; i++) {
        printf("utod %a\n", utod(U(uv[i][0], uv[i][1])));
    }
    static const double dpos[] = {
        0.0, 1.0, 1.9, 123456789.75, 1e18, 1e30, 1e38, 3.0e38,
    };
    static const double dneg[] = {
        -1.0, -1.9, -123456789.75, -1e18, -1e30, -1e38, -1.5e38,
    };
    for (i = 0; i < (int)(sizeof(dpos) / sizeof(dpos[0])); i++) {
        pu("dtou", dtou(dpos[i]));
        if (dpos[i] < 1.7e38)
            pfor("dtos", dtos(dpos[i]));
    }
    for (i = 0; i < (int)(sizeof(dneg) / sizeof(dneg[0])); i++) {
        pfor("dtos", dtos(dneg[i]));
    }
    return 0;
}
