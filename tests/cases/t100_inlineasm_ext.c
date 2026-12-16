// Extended inline assembly (GCC syntax): matching constraints, operand
// modifiers, fixed-register constraints, named operands, immediate syntax,
// memory outputs, multiple outputs, float/vector x constraints, clobbers of
// callee-saved registers, and evaluation of call-containing operands.
#include <stdio.h>

typedef int v4si __attribute__((vector_size(16)));
struct S { int a; int b; };

static int add3(int x) { return x + 3; }

int main(void) {
  int a = 7, b = 3, r;
  __asm__("addl %2, %0" : "=r"(r) : "0"(a), "r"(b));
  printf("M %d\n", r);

  int x, y;
  __asm__("movl %2, %0; movl %3, %1"
          : "=&r"(x), "=&r"(y) : "r"(10), "r"(20));
  printf("O %d %d\n", x, y);

  int m;
  __asm__("movl %1, %0" : "=r"(m) : "i"(42));
  printf("I %d\n", m);

  int n;
  __asm__("movl $%n1, %0" : "=r"(n) : "i"(5));
  printf("N %d\n", n);

  int ci;
  __asm__("movl $%c1, %0" : "=r"(ci) : "i"(43));
  printf("C %d\n", ci);

  char ch;
  __asm__("movb %b1, %b0" : "=r"(ch) : "r"(a));
  printf("B %d\n", (int)ch);

  short w;
  __asm__("movw %w1, %w0" : "=r"(w) : "r"(0x12345678));
  printf("W %x\n", (unsigned)(unsigned short)w);

  int k;
  __asm__("movl %k1, %0" : "=r"(k) : "r"(0x11223344L));
  printf("K %x\n", k);

  long q;
  __asm__("movq %1, %0" : "=r"(q) : "r"(0x1122334455667788L));
  printf("Q %lx\n", q);

  int hb;
  __asm__("movzbl %h1, %0" : "=r"(hb) : "r"(0x1234));
  printf("H %x\n", hb);

  int nv = 5;
  __asm__("addl $2, %k[val]" : [val] "+r"(nv));
  printf("T %d\n", nv);

  int u1, u2;
  __asm__("jmp .Lu%=; .Lu%=:\n\tmovl $7, %0" : "=r"(u1));
  __asm__("jmp .Lu%=; .Lu%=:\n\tmovl $8, %0" : "=r"(u2));
  printf("U %d %d\n", u1, u2);

  int z = 0;
  __asm__("movl $44, %0" : "=m"(z));
  int arr[3] = {0, 0, 0};
  int idx = 1;
  __asm__("movl $77, %0" : "=r"(arr[idx]));
  struct S s = {1, 2};
  __asm__("movl $55, %0" : "=r"(s.b));
  int pv = 9;
  __asm__("addl $3, %0" : "+m"(pv));
  int arr2[3] = {7, 8, 9};
  int memr;
  __asm__("movl %1, %0" : "=r"(memr) : "m"(arr2[1]));
  __asm__("addl $1, %0" : "+m"(arr2[2]));
  printf("Z %d %d %d %d %d %d %d\n", z, arr[1], s.b, pv, memr, arr2[1], arr2[2]);

  int fa;
  __asm__("movl $21, %0" : "=a"(fa));
  int fd;
  __asm__("movl %%edx, %0" : "=r"(fd) : "d"(13));
  printf("R %d %d\n", fa, fd);

  int cr;
  __asm__("movl %1, %0; addl %2, %0" : "=&r"(cr) : "r"(a), "r"(add3(4)));
  printf("E %d\n", cr);

  float f1 = 2.5f, f2 = 1.5f, fo = 0;
  __asm__("movss %1, %0; addss %2, %0" : "=&x"(fo) : "x"(f1), "x"(f2));
  float fi = 4.0f;
  __asm__("addss %1, %0" : "+x"(fi) : "x"(f1));
  double d1 = 1.25, d2 = 2.5, do2 = 0;
  __asm__("movsd %1, %0; addsd %2, %0" : "=&x"(do2) : "x"(d1), "x"(d2));
  v4si va = {1, 2, 3, 4}, vb = {10, 20, 30, 40}, vc = {0, 0, 0, 0};
  __asm__("movaps %1, %0; paddd %2, %0" : "=&x"(vc) : "x"(va), "x"(vb));
  printf("F %.2f %.2f %.2f %d %d %d %d\n",
         (double)fo, (double)fi, do2, vc[0], vc[1], vc[2], vc[3]);

  int sum = 0;
  for (int i = 0; i < 5; i++) {
    __asm__ volatile("movq $12345, %%r12" : : : "r12", "r13", "r14", "r15", "rbx");
    sum += i;
  }
  int acc = 0;
  for (int i = 1; i <= 4; i++) {
    int t;
    __asm__("movl %1, %0; addl $10, %0" : "=&r"(t) : "r"(i));
    acc += t;
  }
  int ce;
  __asm__("movl $99, %%ecx; leal 1(%1), %0" : "=&r"(ce) : "r"(a) : "ecx");
  printf("L %d %d %d\n", sum, acc, ce);
  return 0;
}
