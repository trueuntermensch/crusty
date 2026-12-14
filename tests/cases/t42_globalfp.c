#include <stdio.h>

/* Global floating-point initializers made of constant expressions. */
float f_mul = 3600 * 30;
float f_div = 1.0f / 4;
float f_neg = -2.5f * 4;
double d_expr = 1.0 / 8 + 1;
long double ld_expr = 3 * 0.5L;
static float f_intdiv = 7 / 2;
float f_arr[3] = { 1 + 1, 2.0 * 3, -1 };

int main(void)
{
    printf("%f %f %f\n", f_mul, f_div, f_neg);
    printf("%f %Lf\n", d_expr, ld_expr);
    printf("%f %f %f %f\n", f_intdiv, f_arr[0], f_arr[1], f_arr[2]);
    printf("%d\n", (int)(f_mul / 1000));
    return 0;
}
