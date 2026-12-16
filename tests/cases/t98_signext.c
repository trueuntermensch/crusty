// Sign-extension audit (0.10.12): narrow ++/-- must wrap at the type's
// width (register and slot homes), pointer-aliased writes must not leak
// stale upper bytes, aligned objects and pointer parameters stay exact,
// _BitInt compound assignment/inc keep their width.
#include <stdint.h>
#include <stdio.h>

static long sum8(int8_t *p, int n) { long s = 0; for (int i = 0; i < n; i++) s += p[i]; return s; }
static long sum16(int16_t *p, int n) { long s = 0; for (int i = 0; i < n; i++) s += p[i]; return s; }
static unsigned long usum8(uint8_t *p, int n) { unsigned long s = 0; for (int i = 0; i < n; i++) s += p[i]; return s; }

struct A { _Alignas(16) int x; int y; };

int main(void) {
  short s = 32767; s++;
  char c = 127; c++;
  unsigned char uc = 255; uc++;
  unsigned short us = 65535; us++;
  printf("%d %d %d %d\n", s, c, uc, us);

  // same in loops (register allocation was the failing path)
  short s2 = 32767; char c2 = 127; unsigned char u2 = 255;
  for (int k = 0; k < 2; k++) { s2++; c2++; u2++; }
  printf("%d %d %d\n", s2, c2, u2);

  // narrow signed loop counter wraps at its width
  int trips = 0;
  for (char cc = 120; cc < 126; cc++) trips++;
  printf("%d\n", trips);

  // writes through aliasing pointers then 64-bit reads
  short t = 1; short *p = &t; *p = -2; long v1 = t;
  int u = 1; int *q = &u; *q = -5; long v2 = u;
  char z = 1; char *r = &z; *r = -3; long v3 = z;
  printf("%ld %ld %ld\n", v1, v2, v3);

  // aligned objects and struct members
  _Alignas(16) int a = 5;
  _Alignas(32) short b = -7;
  struct A st; st.x = 11; st.y = 22;
  int *ap = &a; *ap += 3;
  printf("%d %d %d %d %zu\n", a, b, st.x, st.y, _Alignof(struct A));

  // narrow pointer parameters
  int8_t ar8[3] = {-1, -2, 127};
  int16_t ar16[3] = {-1000, -2, 32767};
  uint8_t arU8[3] = {255, 1, 2};
  printf("%ld %ld %lu\n", sum8(ar8, 3), sum16(ar16, 3), usum8(arU8, 3));

  // _BitInt width and compound assignment
  _BitInt(12) bx = 2047; bx++; long b1 = bx;
  _BitInt(12) by = -1; long b2 = by;
  _BitInt(96) bw = ((_BitInt(96))1 << 90) + 7; bw -= 7; long b3 = bw > 0;
  _BitInt(96) bq = 10; bq *= 3; bq += 2; long b4 = (long)bq;
  unsigned _BitInt(128) bu = 1; bu <<= 100; long b5 = (bu >> 100) == 1;
  printf("%ld %ld %ld %ld %ld\n", b1, b2, b3, b4, b5);
  return 0;
}
