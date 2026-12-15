#include <stdio.h>

struct S { int a; double b; };
static int arrg[3] = {10, 20, 30};
static const int ci = 5;
int f(void) { return 7; }
auto gx = 11;

int main(void)
{
    auto a = 5;
    auto b = 5.5;
    auto p = &a;
    auto pa = arrg;
    auto fn = f;
    auto s = (struct S){1, 2.5};
    auto str = "hi";
    auto x = ci;
    auto e = 1 + 2.5;
    auto sz = sizeof(a);
    x = 6;
    for (auto i = 0; i < 3; i++) {
        a += i;
    }
    printf("%d %f %d %d %d %d %s %f %d\n", a, b, *p, pa[1], fn(), s.a, str, s.b + e, (int)sz);
    printf("%d %d %d\n", x, gx, (int)(sizeof(str) == sizeof(char *)));
    return 0;
}
