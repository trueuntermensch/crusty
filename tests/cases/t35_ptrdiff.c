#include <stdio.h>
#include <stddef.h>

struct E { int x; char pad[12]; };
struct Big { double a, b, c; };

int main(void)
{
    struct E a[10];
    struct E *p = &a[2], *q = &a[9];
    struct Big b[10];
    struct Big *bp = &b[1], *bq = &b[8];
    int arr[100];
    int *i1 = &arr[3], *i2 = &arr[77];
    char s[64];
    char *c1 = s + 5, *c2 = s + 40;

    printf("%ld %ld %ld\n", (long)(p - q), (long)(q - p), (long)(bp - bq));
    printf("%ld %ld %ld\n", (long)(bq - bp), (long)(i2 - i1), (long)(c2 - c1));
    printf("%ld %ld\n", (long)(&a[7] - &a[1]), (long)(&arr[9] - &arr[2]));
    printf("%d\n", (int)(q - p));
    return 0;
}
