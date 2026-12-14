#include <stdio.h>

struct S {
    float f;
    int i;
    float g;
};

float g_arr[3] = { 3.5f, 7.0f, -0.5f };
float g_mul = 3600 * 30;
float g_div = 1.0f / 4;
double g_dbl = 1.0 / 8;

static float addf(float a, float b) { return a + b; }
static float halff(float a) { return a / 2; }

int main(void)
{
    float l[3];
    struct S s;

    l[0] = 1.5f;
    l[1] = -2.25f;
    l[2] = l[0] + l[1];
    printf("l %f %f %f\n", l[0], l[1], l[2]);

    g_arr[1] = g_arr[0] * 2;
    g_arr[2] = -g_arr[2];
    printf("g %f %f %f\n", g_arr[0], g_arr[1], g_arr[2]);

    s.f = 1.25f;
    s.i = 7;
    s.g = -8.5f;
    printf("s %f %d %f\n", s.f, s.i, s.g);

    float y = addf(1.5f, 2.25f);
    printf("y %f %f\n", y, halff(y));

    float a = 2.5f, b = -1.25f;
    printf("n %f %f\n", -a, -b);
    printf("p %d %d\n", a * 3.0f == 7.5f, (int)(a * 3.0f));

    /* Single precision must be kept at single precision. */
    float tricky = 1LL * g_mul * 1000000;
    printf("c %f %f %f %f\n", g_mul, g_div, g_dbl, tricky);

    float z = (float)g_mul + 0.125f;
    printf("z %.3f %d\n", z, z > 1000.0f);
    return 0;
}
