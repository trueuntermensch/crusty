#include <stdio.h>
int add3(void *p, int op, int r, int a, int b) { return (p != 0) + op + r + a + b; }
#define ADD1(P, OP, R) add3(P, OP, R, 0, 0)
void f2(void *p, int r) { ADD1(p, 68, r); }
void f3(void *p, int r) { add3(p, 68, r, 0, 0); }
typedef struct Vdbe Vdbe;
int addop3(Vdbe *p, int op, int r, int a, int b) { return (p != 0) + op + r + a + b; }
#define ADDOP1(P, OP, R) addop3(P, OP, R, 0, 0)
void f4(Vdbe *v, int regYield) { ADDOP1(v, 68, regYield); }
static volatile void *sink;
int main(void) {
  long keep = 0x12345678L;
  f2(0, 1); f3(0, 2); f4(0, 3);
  sink = (void *)(keep == 0x12345678L ? 42 : 0);
  int ok = keep == 0x12345678L;
  printf("%s\n", ok ? "ok" : "bad");
  return ok ? 0 : 1;
}
