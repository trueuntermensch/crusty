#include <stdio.h>

/* x87 80-bit long double: arithmetic, comparisons, conversions, calls. */

struct P { long double x; long double y; };

long double g = 2.5L;
long double arr[3] = { 1.25L, 2.5L, 3.75L };

long double mix(int a, long double b, int c, long double d)
{
    return a + b * c - d;
}

long double choose(int k, long double a, long double b)
{
    return k ? a : b;
}

int main(void)
{
    long double x = 1.5L, y = 2.25L, z;

    printf("%d %d\n", (int)sizeof(long double), (int)sizeof(x));
    z = x + y;  printf("%.3f\n", (double)z);
    z = x * y;  printf("%.3f\n", (double)z);
    z = y / x;  printf("%.3f\n", (double)z);
    z = y - x;  printf("%.3f\n", (double)z);
    printf("%d %d %d %d %d %d\n", x < y, x > y, x <= y, x >= y,
           x == 1.5L, x != y);
    printf("%.3f\n", (double)-x);
    printf("%.3f\n", (double)mix(3, 1.5L, 4, 2.5L));
    printf("%.2f %.2f\n", (double)choose(0, 1.0L, 9.0L),
           (double)choose(1, 1.0L, 9.0L));

    struct P s;
    s.x = 1.5L;
    s.y = 2.5L;
    printf("%.2f %.2f\n", (double)s.x, (double)s.y);
    s.x += s.y;
    printf("%.2f\n", (double)s.x);
    struct P *p = &s;
    p->y = p->x * 2.0L;
    printf("%.2f\n", (double)p->y);

    printf("%.2f\n", (double)g);
    g = g / 2.0L;
    printf("%.2f\n", (double)g);
    printf("%.2f %.2f %.2f\n", (double)arr[0], (double)arr[1], (double)arr[2]);
    arr[1] *= 4.0L;
    printf("%.2f\n", (double)arr[1]);

    z = 3;
    printf("%.3f\n", (double)z);
    z += 1.0L;
    printf("%.3f\n", (double)z);
    z++;
    printf("%.3f\n", (double)z);
    ++z;
    printf("%.3f\n", (double)z);

    double d = 3.25;
    long double q = d;
    printf("%.3f\n", (double)q);
    printf("%d %d\n", (int)(long double)65.7, (int)(y * 2));
    _Bool b0 = (long double)0, b1 = 0.5L;
    printf("%d %d\n", b0, b1);
    printf("%d %d\n", (int)(_Bool)0.5L, (int)(_Bool)(long double)0);

    long double t = 7.0L;
    printf("varargs %.3Lf\n", t);
    return 0;
}
