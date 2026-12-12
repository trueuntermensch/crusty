#include <stdio.h>

/* The value of an assignment expression must remain in %rax even when the
   destination is a local variable (a peephole fold used to drop it). */

static long f(long *p, int n)
{
    long start;
    int bs = 5;
    if ((start = *p - bs) > n)
        return start;
    return -1;
}

int main(void)
{
    long v = 3278;
    long w = 3;
    printf("%ld %ld\n", f(&v, 10), f(&w, 10));
    printf("%d\n", (v = 7) + 1);
    return 0;
}
