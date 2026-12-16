// Second audit round (0.10.13): narrow ++/-- wrap in register and slot
// homes, complex truthiness and conjugate `~`, wide (__int128) mul/div/mod
// with variable operands, double<->__int128 conversions, _Decimal->BitInt,
// float compare-exchange.
#include <stdio.h>

int main(void) {
  short s = 32767; s++;
  char c = 127; c++;
  unsigned char uc = 255; uc++;
  unsigned short us = 65535; us++;
  printf("%d %d %d %d\n", s, c, uc, us);

  short s2 = 32767; char c2 = 127; unsigned char u2 = 255;
  for (int k = 0; k < 2; k++) { s2++; c2++; u2++; }
  printf("%d %d %d\n", s2, c2, u2);

  short t = 1; short *p = &t; *p = -2; long v1 = t;
  int u = 1; int *q = &u; *q = -5; long v2 = u;
  printf("%ld %ld\n", v1, v2);

  _Complex double z0 = 0, z1 = 0.5i;
  printf("%d %d %d %d\n", !z0, z0 ? 1 : 2, !z1, z1 ? 1 : 0);
  _Complex double w = ~(1.5 + 2.5i);
  printf("%.1f %.1f\n", __real__ w, __imag__ w);

  __int128 a = 12, b = 3;
  __int128 m = a * b, d = a / b, r = a % b;
  printf("%lld %lld %lld\n", (long long)m, (long long)d, (long long)r);
  __int128 big = (__int128)1 << 90;
  printf("%d %d\n", big > 0, (long long)(big >> 90));

  double f = 10.0;
  __int128 from_f = f;
  double back = from_f;
  printf("%lld %.1f\n", (long long)from_f, back);

  _BitInt(70) bi = (_BitInt(70))1.5dd;
  printf("%ld\n", (long)bi);

  float cf = 1.0f, ce = 1.0f;
  int ok = __atomic_compare_exchange(&cf, &ce, &ce, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
  printf("%d %.1f\n", ok, (double)cf);

  _BitInt(96) bw = ((_BitInt(96))1 << 90) + 7; bw -= 7;
  _BitInt(96) bq = 10; bq *= 3; bq += 2;
  printf("%ld %ld\n", bw > 0, (long)bq);
  return 0;
}
