#include <stdio.h>

struct P { int a, b; };
struct D { double x, y; };

long take6(int a, int b, int c, int d, int e, int f, struct P p, int g)
{
    return a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6
         + p.a * 100 + p.b * 1000 + g * 7;
}

long take5(int a, int b, int c, int d, int e, struct P p, int q)
{
    return a + b * 2 + c * 3 + d * 4 + e * 5
         + p.a * 100 + p.b * 1000 + q * 7;
}

double take8d(double a, double b, double c, double d, double e, double f,
              double g, double h, struct D s, int k)
{
    return a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 + g * 7 + h * 8
         + s.x * 100 + s.y * 1000 + k * 9;
}

int main(void)
{
    struct P p = { 7, 9 };
    struct D d = { 1.5, 2.5 };
    printf("%ld\n", take6(1, 2, 3, 4, 5, 6, p, 8));
    printf("%ld\n", take5(1, 2, 3, 4, 5, p, 6));
    printf("%.2f\n", take8d(1, 2, 3, 4, 5, 6, 7, 8, d, 9));
    return 0;
}
