#include <stdio.h>
#include <complex.h>
int main(void){
    double _Complex a = 1.0 + 2.0*_Complex_I;
    double _Complex b = 3.0 + 1.0*_Complex_I;
    double _Complex z = a * b;
    double _Complex w = z / 2.0;
    printf("%g %g %g %g\n", __real__ z, __imag__ z, __real__ w, __imag__ w);
    printf("%d %d\n", z == (1.0 + 7.0*_Complex_I), z != a);
    return 0;
}
