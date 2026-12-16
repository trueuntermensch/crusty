// _Complex long double: literals (incl. imaginary suffix typing),
// arithmetic (division via __divxc3), conversions, function
// arguments/return, struct fields, global init, __real__/__imag__
// compound assignment, and scaled complex division (no overflow).
#include <stdio.h>

_Complex long double make(void) { return 1.0L + 2.0Li; }
double parts(_Complex long double z) {
  return (double)__real__ z + (double)__imag__ z;
}
_Complex long double ginit = 1.0L + 2.0Li;
struct S { _Complex long double z; int n; };

int main(void) {
  _Complex long double a = 3.0L + 1.0Li;
  _Complex long double b = 1.0L - 1.0Li;
  _Complex long double c = a / b;
  printf("%.2Lf %.2Lf\n", __real__ c, __imag__ c);
  printf("%zu %.1Lf %.1Lf\n", sizeof(a), __real__ make(), __imag__ make());
  printf("%.1f\n", parts(a));
  printf("%.1Lf %.1Lf\n", __real__ ginit, __imag__ ginit);
  struct S s = {1.0L + 2.0Li, 40};
  printf("%.1Lf %d %.1f\n", __real__ s.z, s.n, parts(s.z));
  a += 2.0L;
  __imag__ a *= 3.0L;
  printf("%.1Lf %.1Lf\n", __real__ a, __imag__ a);
  _Complex double d = 1e200 + 1e200i;
  _Complex double q = d / 1e200;
  printf("%.1f %.1f\n", __real__ q, __imag__ q);
  printf("%zu %zu %zu\n", sizeof(2.0Li), sizeof(2.0fi), sizeof(2.0i));
  return 0;
}
