#include <stdio.h>

struct S { _BitInt(4) f; int pad; };

_BitInt(12) add12(_BitInt(12) a, _BitInt(12) b) { return a + b; }
_BitInt(40) add40(_BitInt(40) a, _BitInt(40) b) { return a + b; }

int main(void)
{
    _BitInt(4) a = 7, b = 2;
    _BitInt(4) d = a + b;
    unsigned _BitInt(4) u = 15;
    u += 3;
    _BitInt(7) s = 63;
    s += 1;
    printf("%d %d %u %d\n", (int)d, (int)(a + b), (unsigned)u, (int)s);
    printf("%zu %zu %zu %zu %zu\n", sizeof(_BitInt(4)), sizeof(_BitInt(9)),
           sizeof(_BitInt(17)), sizeof(_BitInt(33)), sizeof(a + b));

    _BitInt(12) x = 2047;
    x++;
    printf("%d\n", (int)x);
    _BitInt(12) y = -2048;
    y--;
    printf("%d\n", (int)y);

    struct S st;
    st.f = 7;
    st.pad = 42;
    st.f += 2;
    printf("%d %d\n", (int)st.f, st.pad);
    struct S *p = &st;
    p->f += 1;
    printf("%d %d\n", (int)p->f, st.pad);

    printf("%d\n", (int)add12(2047, 1));
    _BitInt(40) big = 549755813887LL;
    printf("%lld\n", (long long)add40(big, 1));
    _BitInt(8) f = 3.9;
    printf("%d\n", (int)f);
    unsigned _BitInt(12) w = 4095;
    w++;
    printf("%u\n", (unsigned)w);
    return 0;
}
