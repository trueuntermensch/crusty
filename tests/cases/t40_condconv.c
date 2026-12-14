#include <stdio.h>

int main(void)
{
    int c = 1, d = 0;

    double b1 = c ? 4096 * 8 / (250000 / 1000.0) : -1;
    double b2 = d ? 4096 * 8 / (250000 / 1000.0) : -1;
    printf("bitrate %.3f %.3f\n", b1, b2);

    double m = d ? 1.5 : -2;
    printf("mixed %.1f %.1f\n", c ? 1.5 : -2, m);

    int i = c ? 2.9 : -1;
    int j = d ? 2.9 : -1;
    printf("int %d %d\n", i, j);

    unsigned u = c ? 3000000000.0 : 1;
    printf("u %u\n", u);

    long long l = d ? -1 : 3.75;
    printf("ll %lld\n", l);

    float f = c ? 1 : 2.5f;
    printf("f %.2f\n", f);

    int a = 5, bb = 7;
    printf("ptr %d\n", *(c ? &a : &bb));
    printf("ptr2 %d\n", *(d ? &a : &bb));
    return 0;
}
