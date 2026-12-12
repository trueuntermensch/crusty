int printf(const char *, ...);
double avg(double a, double b) { return (a + b) / 2.0; }
int main(void) {
    double a = 3.5, b = 2.0;
    printf("%.2f %.2f %.2f %.2f\n", a+b, a-b, a*b, a/b);
    printf("%.2f\n", avg(1.0, 2.0));
    int i = (int)(a*b);
    printf("%d\n", i);
    double d = 7;
    printf("%.1f\n", d/2);
    printf("%d %d\n", a>b, a==3.5);
    float f = 1.25f;
    printf("%.2f\n", (double)f);
    printf("%.3f\n", 1.0/3.0);
    return 0;
}
