// Inline asm with operands: register, memory and immediate constraints,
// named operands, multiple template statements, clobbers.
#include <stdio.h>

int main(void) {
  int x = 5;
  __asm__ volatile("incl %0" : "+r"(x));
  printf("%d\n", x);

  int a = 10, b = 3, r;
  __asm__("movl %1, %0; subl %2, %0" : "=r"(r) : "r"(a), "r"(b));
  printf("%d\n", r);

  int arr[3] = {7, 8, 9};
  int s = 0;
  __asm__ volatile("movl %1, %0" : "=r"(s) : "m"(arr[1]));
  printf("%d\n", s);

  int y;
  __asm__ volatile("movl $42, %0" : "=r"(y) : "i"(42));
  printf("%d\n", y);

  int m = 6, n = 7, p = m;
  __asm__ volatile("imull %1, %0" : "+r"(p) : "r"(n) : "cc", "memory");
  printf("%d\n", p);

  int z = 1;
  __asm__ volatile("addl $5, %[out]" : [out] "+r"(z));
  printf("%d\n", z);

  double d = 2.5, dr = d;
  __asm__ volatile("mulss %1, %0" : "+x"(dr) : "x"(d));
  printf("%.1f\n", dr);

  int w = 9;
  __asm__ volatile("decl %0" : "+r"(w) : : "memory");
  printf("%d\n", w);

  long q = 100;
  __asm__ volatile("addq $1, %0" : "+r"(q));
  printf("%ld\n", q);
  return 0;
}
