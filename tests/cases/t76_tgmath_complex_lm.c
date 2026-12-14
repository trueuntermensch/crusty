#include <stdio.h>
#include <tgmath.h>
#include <complex.h>
int main(void){ double _Complex z = 1.0 + 2.0*_Complex_I; double _Complex w = sin(z); printf("%f %f\n", creal(w), cimag(w)); return 0; }
