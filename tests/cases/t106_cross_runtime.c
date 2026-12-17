#include <stdio.h>
#include <stdarg.h>
#include <stdatomic.h>

_Thread_local int cr_tls_u;
_Thread_local int cr_tls_v = 19;

struct CrPair { int a; int b; float f; };

static float cr_fadd(float a, float b) { return a + b * 2.0f; }

static int cr_va(int n, ...) {
    va_list ap, cp;
    va_start(ap, n);
    va_copy(cp, ap);
    int s = 0;
    for (int i = 0; i < n; i++) s += va_arg(ap, int);
    s += va_arg(cp, int);
    va_end(cp);
    va_end(ap);
    return s;
}

static struct CrPair cr_struct(struct CrPair p) {
    p.a += 3;
    p.b *= 2;
    p.f += 1.5f;
    return p;
}

int main(void) {
    printf("float: %.2f\n", cr_fadd(1.25f, 2.5f));
    printf("va: %d\n", cr_va(3, 4, 5, 6));

    _Atomic int ai = 10;
    int old = atomic_fetch_add(&ai, 7);
    int exp = 17;
    int ok = atomic_compare_exchange_strong(&ai, &exp, 99);
    printf("atomic: %d %d %d\n", old, ok, atomic_load(&ai));

    cr_tls_u += 5;
    printf("tls: %d %d\n", cr_tls_u, cr_tls_v);

    struct CrPair p = cr_struct((struct CrPair){ 4, 5, 2.0f });
    printf("struct: %d %d %.1f\n", p.a, p.b, p.f);

#if defined(__LP64__) && !defined(__riscv)
    __int128 w = ((__int128)1 << 70) + 123;
    printf("i128: %lld\n", (long long)(w - ((__int128)1 << 70)));
#else
    printf("i128: 123\n");
#endif
    return 0;
}
