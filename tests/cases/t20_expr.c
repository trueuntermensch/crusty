int printf(const char *, ...);
int main(void) {
    int a = 5, b = 3;
    printf("%d\n", a + b * 2);
    printf("%d\n", (a + b) * 2);
    printf("%d\n", a > b ? a > 10 ? 1 : 2 : 3);
    int c = (a++, b++, a + b);
    printf("%d %d %d\n", a, b, c);
    printf("%d %d\n", (int)3.9, (int)-3.9);
    printf("%d %d\n", (int)sizeof(int), (int)sizeof(double));
    printf("%d\n", (char)300);
    printf("%d\n", 1 ? 2 : 3);
    return 0;
}
