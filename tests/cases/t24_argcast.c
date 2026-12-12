int printf(const char *, ...);

static double scale(double x, int n) { return x * n; }
static long half(long v) { return v / 2; }

int main(void)
{
    long big = 1234;
    float f = 2.5f;

    /* Integer argument converted to a double parameter. */
    printf("scale=%f %f\n", scale(2, 3), scale(big, 2));
    /* Integer parameter from a wider integer argument. */
    printf("half=%ld\n", half(big));

    /* Variadic float is promoted to double (needs SSE register). */
    printf("f=%f twice=%f\n", f, 2.0 * f);

    /* Integer-to-double in a variadic call. */
    printf("vd=%f\n", (double)7);
    return 0;
}
