#include <stdint.h>
#include <limits.h>
int printf(const char *, ...);
static int i64_add_overflow(int64_t *pA, int64_t iB) {
  return __builtin_add_overflow(*pA, iB, pA);
}
static int i64_mul_overflow(int64_t *pA, int64_t iB) {
  return __builtin_mul_overflow(*pA, iB, pA);
}
int main(void) {
    int64_t r = INT64_MAX;
    int ov = i64_add_overflow(&r, 1);
    printf("%d %ld\n", ov, (long)r);
    r = INT64_MIN;
    ov = __builtin_sub_overflow(r, 1, &r);
    printf("%d %ld\n", ov, (long)r);
    r = (int64_t)1 << 40;
    ov = i64_mul_overflow(&r, (int64_t)1 << 40);
    printf("%d %ld\n", ov, (long)r);
    r = 40;
    ov = __builtin_add_overflow(r, 2, &r);
    printf("%d %ld\n", ov, (long)r);
    uint32_t u = 0;
    ov = __builtin_add_overflow(0xFFFFFFFFu, 1u, &u);
    printf("%d %u\n", ov, u);
    ov = __builtin_sub_overflow(0u, 1u, &u);
    printf("%d %u\n", ov, u);
    return 0;
}
