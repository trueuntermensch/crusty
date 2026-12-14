#include <stdio.h>

struct S {
    long long a;
    int b;
    unsigned long long c;
    double d;
    _Bool f;
};

int main(void)
{
    struct S s;
    double v = 129408.0;
    long double lv = 42.9L;

    s.a = v;
    s.b = 42.9;
    s.c = 3000000000.0;
    printf("%lld %d %llu\n", s.a, s.b, s.c);

    struct S *p = &s;
    p->a = 7.75;
    p->b = -3.99;
    printf("%lld %d\n", p->a, p->b);

    s.a = lv;
    s.b = lv;
    printf("%lld %d\n", s.a, s.b);

    s.d = 12;
    s.f = 0.5;
    printf("%.1f %d\n", s.d, s.f);
    s.f = 0.0;
    printf("%d\n", s.f);

    long long x = 3.999;
    int y = 2.5;
    printf("%lld %d\n", x, y);
    return 0;
}
