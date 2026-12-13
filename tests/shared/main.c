#include <stdio.h>
int add_base(int);
int set_base(int);
long double scale(long double);
int main(void)
{
    printf("%d\n", add_base(2));
    printf("%d\n", set_base(5));
    printf("%d\n", add_base(10));
    printf("%.2f\n", (double)scale(1.25L));
    return 0;
}
