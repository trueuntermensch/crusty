#include <stdio.h>
#include <stdint.h>

static int bss_arr[16];
const int ro_const = 12345;

static long long sum_tail(long long n, long long acc) {
    if (n <= 0) return acc;
    return sum_tail(n - 1, acc + n);
}

static unsigned int strength_u(unsigned int u) {
    return (u * 8u) + (u / 4u) + (u % 8u);
}

static int strength_s(int x) {
    return x * 16;
}

int main(void) {
    long long s = sum_tail(100000, 0);
    printf("tail=%lld\n", s);
    printf("ro=%d bss0=%d\n", ro_const, bss_arr[0]);
    printf("su=%u ss=%d\n", strength_u(29u), strength_s(-3));
    return 0;
}
