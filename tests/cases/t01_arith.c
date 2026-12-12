int printf(const char *, ...);
int main(void) {
    int a = 17, b = 5;
    printf("%d %d %d %d %d\n", a+b, a-b, a*b, a/b, a%b);
    printf("%d %d %d %d %d\n", a&b, a|b, a^b, ~a, a<<2);
    printf("%d %d %d\n", a>>1, -a, !a);
    printf("%d %d %d %d\n", a>b, a<b, a==b, a!=b);
    printf("%d %d\n", (a>0 && b>0), (a<0 || b>0));
    printf("%d\n", a > b ? 100 : 200);
    int c = 2; c += 3; c *= 2; c -= 1; c /= 3; c %= 4;
    printf("%d\n", c);
    printf("%d %d\n", 10/3, -10/3);
    return 0;
}
