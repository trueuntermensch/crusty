#include <stdio.h>
#include <stdint.h>
#include <string.h>

static int cleanup_log = 0;
static void on_clean(int *p) {
    cleanup_log = cleanup_log * 10 + *p;
}

static int test_cleanup(int mode) {
    cleanup_log = 0;
    {
        int a __attribute__((cleanup(on_clean))) = 1;
        int b __attribute__((cleanup(on_clean))) = 2;
        if (mode == 1) return a + b;
        for (int i = 0; i < 3; i++) {
            int c __attribute__((cleanup(on_clean))) = 3 + i;
            if (mode == 2 && i == 1) break;
        }
    }
    return cleanup_log;
}

typedef int s8_t __attribute__((mode(__QI__)));
typedef unsigned int u16_t __attribute__((mode(__HI__)));
typedef int s32_t __attribute__((mode(__SI__)));

union tu_arg {
    int *p;
    long v;
} __attribute__((transparent_union));

static long take_tu(union tu_arg u) {
    return u.v;
}

static int ctor_ran = 0;
__attribute__((constructor)) static void my_ctor(void) {
    ctor_ran = 42;
}

__attribute__((visibility("hidden"))) int vis_fn(int x) { return x + 1; }
[[gnu::noinline]] static int noinl_fn(int x) { return x * 2; }
[[gnu::always_inline]] static inline int alw_fn(int x) { return x + 3; }

#pragma pack(push, 1)
struct Packed1 {
    char a;
    int b;
    short c;
};
#pragma pack(pop)
struct Unpacked {
    char a;
    int b;
    short c;
};
_Pragma("pack(push, 2)")
struct Packed2 {
    char a;
    int b;
};
_Pragma("pack(pop)")

int kr_sum(a, b)
int a;
int b;
{
    return a + b;
}

typedef int my_t;
typedef int my_t;

static int test_syntax(int x) {
    __label__ done;
    int my_t = 10;
    int arr[5] = { [1 ... 3] = 7, [4] = 9 };
    int nested(int k) { return k * 3; }
    int r = 0;
    switch (x) {
        case 1 ... 5: r = 100; break;
        case 6 ... 9: r = 200; break;
        default: r = 1; break;
    }
    if (r == 100) goto done;
    r += 1000;
done:
    return r + my_t + arr[1] + arr[2] + arr[3] + arr[4] + nested(4);
}

static int test_asm_ext(int a, int b) {
    int eq = 0;
    __asm__("cmpl %2, %1" : "=@cce"(eq) : "r"(a), "r"(b) : "cc");
#ifdef __x86_64__
    int jumped = 0;
    __asm__ goto("testl %0, %0; jz %l1" : : "r"(a) : "cc" : is_zero);
    jumped = 1;
    goto out;
is_zero:
    jumped = 2;
out:
    return eq * 10 + jumped;
#else
    return eq * 10 + (a == 0 ? 2 : 1);
#endif
}

int main(void) {
    int c1 = test_cleanup(1);
    int c2 = cleanup_log;
    int c3 = test_cleanup(2);
    printf("cleanup=%d %d %d\n", c1, c2, c3);
    printf("mode=%zu %zu %zu\n", sizeof(s8_t), sizeof(u16_t), sizeof(s32_t));
    int iv = 77;
    printf("tu=%ld %d\n", take_tu(&iv) != 0 ? 1L : 0L, take_tu(123L) == 123L);
    printf("ctor=%d vis=%d inl=%d\n", ctor_ran, vis_fn(4), noinl_fn(alw_fn(2)));
    printf("pack=%zu %zu %zu\n", sizeof(struct Packed1), sizeof(struct Packed2), sizeof(struct Unpacked));
    printf("kr=%d syn=%d\n", kr_sum(13, 29), test_syntax(3));

    volatile int v = 0x18;
    printf("bits=%d %d %d %d %u\n",
           __builtin_ffs(v), __builtin_parity(0x7), __builtin_clrsb(0x0fffffff),
           __builtin_ctz(v), __builtin_bswap32(0x12345678u));
    printf("has=%d %d\n", __has_builtin(__builtin_ffs), __has_feature(c_attributes));

    _BitInt(16) bres = 0;
    int bovf = __builtin_add_overflow((_BitInt(16))32000, (_BitInt(16))1000, &bres);
    __int128 ires = 0;
    unsigned __int128 umax = ~((unsigned __int128)0);
    int uovf = __builtin_add_overflow(umax, (unsigned __int128)1, (unsigned __int128 *)&ires);
    printf("ovf=%d %d\n", bovf, uovf);

    char buf[16];
    char dst[16];
    __builtin_memset(buf, 'A', 4);
    buf[4] = '\0';
    __builtin___memcpy_chk(dst, buf, 5, __builtin_object_size(dst, 0));
    printf("chk=%s %zu\n", dst, __builtin_object_size(dst, 0));

    printf("asm=%d %d\n", test_asm_ext(5, 5), test_asm_ext(0, 1));

    /* Exact single-precision float: 16777216.0f + 0.75f + 0.75f:
     * With double-rounding: (16777216.0 + 0.75) = 16777216.75 -> rounds to 16777216.0f? No, 16777216.0f + 0.51f:
     * 16777216.0f + (1.0f + 0.5f): 16777216.0 + 0.5000001 -> in float, 16777216.0f + 0.5f == 16777216.0f,
     * while (float)(16777216.0 + 0.5) in round-to-even is 16777216.0f;
     * Classic double-rounding counterexample:
     * a = 1.0f + 0x1.0p-23f (1 + 2^-23), b = 0x1.0p-24f + 0x1.0p-47f ->
     * Let's use volatile float: (16777217.0f + 0.5f) = 16777218.0f, and (0x1.fffffep23f + 0.5f) */
    volatile float f1 = 1.0f;
    volatile float f2 = 0x1.0p-24f;
    volatile float f3 = 0x1.0p-25f;
    float fres = f1 + (f2 + f3);
    printf("f32=%a\n", (double)fres);
    return 0;
}
