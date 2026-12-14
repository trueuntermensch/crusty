#include <stdio.h>

typedef struct {
    int num, den;
} Ratio;

typedef struct {
    long long ts;
    Ratio tb;
    char name[8];
} Stamp;

static Stamp make(int n)
{
    Ratio r = { n, n * 2 };
    return (Stamp){ .ts = n, .tb = r, .name = "mk" };
}

int main(void)
{
    Stamp a = (Stamp){ .ts = 7, .tb = (Ratio){ 1, 2 }, .name = "a" };
    printf("a %lld %d/%d %s\n", a.ts, a.tb.num, a.tb.den, a.name);

    Ratio r = { 3, 4 };
    Stamp b = { .ts = 9, .tb = r, .name = "b" };
    printf("b %lld %d/%d %s\n", b.ts, b.tb.num, b.tb.den, b.name);

    Stamp c = { 11, { 5, 6 }, "c" };
    printf("c %lld %d/%d %s\n", c.ts, c.tb.num, c.tb.den, c.name);

    Stamp d = { .ts = 13, .tb.num = 7, .tb.den = 8, .name = "d" };
    printf("d %lld %d/%d %s\n", d.ts, d.tb.num, d.tb.den, d.name);

    Ratio arr[2] = { { 1, 2 }, { 3, 4 } };
    Stamp e = { .ts = 15, .tb = arr[1], .name = "e" };
    printf("e %lld %d/%d %s\n", e.ts, e.tb.num, e.tb.den, e.name);

    Stamp f = make(21);
    Stamp g = f;
    printf("f %lld %d/%d %s\n", f.ts, f.tb.num, f.tb.den, f.name);
    printf("g %lld %d/%d %s\n", g.ts, g.tb.num, g.tb.den, g.name);

    Stamp h = { .tb = make(31).tb };
    printf("h %d/%d\n", h.tb.num, h.tb.den);
    return 0;
}
