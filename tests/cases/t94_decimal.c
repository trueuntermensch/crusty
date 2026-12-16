// C23 decimal floating types: literals (df/dd/dl suffixes), arithmetic
// via libgcc BID helpers, comparisons, conversions, globals.
#include <stdio.h>

_Decimal64 g64 = 2.5dd;
_Decimal32 g32 = 1.25df;
_Decimal128 g128 = 3.5dl;

double via64(_Decimal64 x) { return (double)x; }

int main(void) {
  _Decimal64 a = 1.5dd;
  _Decimal32 b = 2.5df;
  _Decimal128 c = 3.5dl;
  printf("%zu %zu %zu\n", sizeof(a), sizeof(b), sizeof(c));
  printf("%.2f %.2f %.2f\n", (double)(a * b + c), (double)(a / 0.5dd), (double)(a - b));
  printf("%.2f %.2f\n", via64(a), via64(9.25dd));
  printf("%d %d %d %d\n", a < 2.0dd, a == 1.5dd, a >= b, a != b);
  printf("%d %d\n", (int)(a * 4.0dd), (int)(c * 2.0dl));
  printf("%.2f %.2f %.2f\n", (double)g64, (double)g32, (double)g128);
  printf("%.1f\n", (double)(1e200dd + 1e200dd) / 2e200);
  printf("%zu %zu %zu\n", sizeof(1.5df), sizeof(1.5dd), sizeof(1.5dl));
  printf("%.17g %.17g\n", (double)0.1dd, (double)1234567890123456.0dd);
  return 0;
}
