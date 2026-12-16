// Audit regressions (0.10.11): peephole flag/partial-reg hazards,
// literal-bound unroll overflow, unroll with address-taken induction var.
// d3 (direct-call arg evaluation order) also covered.
#include <stdio.h>

static double g_d = 2.5;
static long g_l = 7;

static long ph_flags(void) {
  long x = 7; long out = 99;
  __asm__ volatile("movq %1, %%rax; cmpq $5, %%rax; movq $0, %%rax; sete %%al; movzbq %%al, %%rax; movq %%rax, %0" : "=r"(out) : "r"(x) : "rax", "cc");
  return out;
}

static unsigned long ph_imul_cf(void) {
  unsigned long x = 1UL << 63; unsigned long out = 99;
  __asm__ volatile("movq %1, %%rax; imulq $4, %%rax; setb %%al; movzbq %%al, %%rax; movq %%rax, %0" : "=r"(out) : "r"(x) : "rax", "cc");
  return out;
}

static double ph_partial(void) {
  double d = g_d;
  __asm__ volatile("movq %%xmm0, %%rax; movl $0, %%eax; movq %%rax, %%xmm0" : "+x"(d) : : "rax");
  return d;
}

static long ph_cmp_rcx(void) {
  long out = 0;
  __asm__ volatile("movq $99, %%rcx; movq g_l(%%rip), %%rcx; movq %%rcx, %%rax; cmpq %%rax, %%rcx; sete %%al; movzbq %%al, %%rax; movq %%rax, %0" : "=r"(out) : : "rax", "rcx", "cc");
  return out;
}

static long u_lim_f(void) { for (long i = 0; i <= 9223372036854775807L; i++) { if (i == 3) return 7; } return 0; }
static long u_lim_g(void) { for (long i = -9223372036854775807L; i < 9223372036854775807L; i++) { if (i == -9223372036854775800L) return 9; } return 0; }

static long u_ret(void) { long s = 0; for (long i = 0; i < 10; i++) { if (i == 4) return 42; s += i; } return s; }

static int g6(int a, int b, int c, int d, int e, int f) { return a * 100000 + b * 10000 + c * 1000 + d * 100 + e * 10 + f; }
static int h1(int x) { return x + 1; }

int main(void) {
  printf("%ld\n", ph_flags());
  printf("%lu\n", ph_imul_cf());
  printf("%.1f\n", ph_partial());
  printf("%ld\n", ph_cmp_rcx());
  printf("%ld %ld\n", u_lim_f(), u_lim_g());
  { long i = 0, sum = 0; long *p = &i; for (i = 0; i < 10; i++) { *p = 9; sum += i; } printf("%ld %ld\n", sum, i); }
  printf("%ld\n", u_ret());
  { int a = 1, b = 2, c = 3, d = 4, e = 5, f = 6;
    printf("%d\n", g6(h1(a), h1(b), c, d, h1(e), f));
    printf("%d\n", g6(a, b, h1(c), d, e, f));
    printf("%d\n", g6(h1(h1(a)), b, c, h1(d), e, h1(f))); }
  return 0;
}
