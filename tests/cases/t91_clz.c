#include <stdio.h>
int main(void) {
  int c = __builtin_clz(8);
  int t = __builtin_ctz(8);
  int p = __builtin_popcount(7);
  printf("%d %d %d\n", c, t, p);
  printf("%d %d %d %d\n", __builtin_clz(1), __builtin_clz(0x80000000u), __builtin_ctz(1), __builtin_popcount(0xff));
  long cl = __builtin_clzl(8L);
  long long cll = __builtin_clzll(8LL);
  printf("%ld %lld\n", cl, cll);
  return 0;
}
