#include <stdio.h>
#include <stdarg.h>
#include <immintrin.h>

_Thread_local int tls_uninit;
_Thread_local int tls_init = 42;
_Thread_local float tls_f = 2.5f;
_Thread_local long double tls_ld = 3.25L;

__attribute__((noinline))
static double clobber_xmm(double x) {
    return x * 7.0 + 13.0;
}

static int sum_va(int n, ...) {
    va_list ap, cp;
    va_start(ap, n);
    va_copy(cp, ap);
    int s = 0;
    for (int i = 0; i < n; i++) s += va_arg(ap, int);
    s += va_arg(cp, int);
    va_end(cp);
    va_end(ap);
    return s;
}

static int check_vla(int n) {
    int total = 0;
    for (int it = 0; it < 50; it++) {
        int a[2][n];
        for (int i = 0; i < 2; i++)
            for (int j = 0; j < n; j++)
                a[i][j] = i * 10 + j;
        if (it == 0) total += (int)sizeof(a);
        if (it == 49) total += a[1][n - 1];
    }
    return total;
}

__attribute__((noinline))
static int ret_42(void) { return 42; }

__attribute__((noinline))
static float ret_f7(void) { return 7.5f; }

int main(void) {
    printf("tls: %d %d %.1f %.2Lf\n", tls_uninit, tls_init, tls_f, tls_ld);

    double acc = 0.0;
    for (int i = 0; i < 4; i++) {
        acc += 1.5 + clobber_xmm(2.5) - 3.5;
    }
    printf("fp_const: %.1f\n", acc);

    printf("va: %zu %d\n", sizeof(va_list), sum_va(3, 10, 20, 30));
    printf("vla: %d\n", check_vla(4));

    __m128i vi = _mm_set_epi64x(0x1122334455667788LL, 0x0102030405060708LL);
    long long hi = 0;
    _mm_storel_epi64((__m128i *)&hi, _mm_unpackhi_epi64(vi, vi));
    printf("storeh: %llx\n", (unsigned long long)hi);

    double extra[1] = { 9.0 };
    __m128d vf = _mm_loadh_pd(_mm_set_pd(1.0, 4.0), extra);
    double dout[2];
    _mm_storeu_pd(dout, vf);
    printf("loadh_pd: %.0f %.0f\n", dout[0], dout[1]);

    __m128 cv1 = _mm_cvtsi32_ss(_mm_set1_ps(1.0f), ret_42());
    printf("cvtsi32_ss: %.0f\n", (double)_mm_cvtss_f32(cv1));
    __m128d cv2 = _mm_cvtsi32_sd(_mm_set1_pd(1.0), ret_42());
    printf("cvtsi32_sd: %.0f\n", _mm_cvtsd_f64(cv2));
    __m128 cv3 = _mm_cvtsd_ss(_mm_set1_ps(5.0f), _mm_set1_pd((double)ret_f7() + 0.5));
    printf("cvtsd_ss: %.0f\n", (double)_mm_cvtss_f32(cv3));
    return 0;
}
