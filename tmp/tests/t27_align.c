#include <stdio.h>

/* A nested call happens while an earlier argument of the outer call is
   already on the stack. The inner call must still align %rsp to 16 bytes
   before calling, otherwise glibc's snprintf faults on movaps. */

static char *num(char *b, double v)
{
    snprintf(b, 32, "%.2f", v);
    return b;
}

int main(void)
{
    char a[32], b[32], c[32];
    printf("%s\n", num(a, 1.5));
    printf("%s %s\n", num(b, 2.25), num(c, 0.125));
    return 0;
}
