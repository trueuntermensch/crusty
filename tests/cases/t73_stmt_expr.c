#include <stdio.h>
int main(void){
    int x = __extension__ ({ int y = 41; y + 1; });
    __auto_type d = 1.5;
    double r = __extension__ ({ double t = d * 2.0; t + 0.25; });
    printf("%d %g\n", x, r);
    return 0;
}
