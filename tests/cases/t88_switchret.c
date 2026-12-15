#include <stdio.h>
struct E { int op; int x; };
static int f(struct E *e) {
  switch (e->op) {
    case 172: return 1;
    case 59: return 2;
    case 167: if (e->x) return 3; return 4;
    default: return 0;
  }
}
static int g(int n) {
  switch (n) {
    case 1:
      switch (n + 10) {
        case 11: return 11;
        default: return 12;
      }
    case 2: return 22;
    default: return 33;
  }
}
static int h(void) {
  int s = 0;
  for (int i = 0; i < 10; i++) {
    switch (i) {
      case 3: continue;
      case 5: break;
      default: s += i;
    }
    s += 100;
  }
  return s;
}
int main(void) {
  struct E a = {117, 0}, b = {172, 0}, c = {59, 0}, d = {167, 1}, e2 = {167, 0};
  int ok = f(&a) == 0 && f(&b) == 1 && f(&c) == 2 && f(&d) == 3 && f(&e2) == 4;
  ok = ok && g(1) == 11 && g(2) == 22 && g(9) == 33 && h() == 937;
  printf("%s\n", ok ? "ok" : "bad");
  return ok ? 0 : 1;
}
