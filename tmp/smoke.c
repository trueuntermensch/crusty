int printf(const char *, ...);
struct P { int x; int y; };
int main(void) {
    int s = 0;
    for (int i = 0; i < 10; i++) s += i;
    struct P pt; pt.x = 3; pt.y = 4;
    double d = 1.5 * 2.0;
    _Bool b = 5;
    printf("s=%d\n", s);
    printf("x=%d y=%d\n", pt.x, pt.y);
    printf("d=%.1f\n", d);
    printf("b=%d\n", b);
    return (s == 45 && pt.x == 3 && b == 1) ? 0 : 1;
}
