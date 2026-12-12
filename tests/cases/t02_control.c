int printf(const char *, ...);
int main(void) {
    int s = 0, i = 0;
    while (i < 10) { i++; if (i % 2) continue; s += i; }
    printf("while=%d\n", s);
    int n = 0; do { n++; } while (n < 5);
    printf("do=%d\n", n);
    int f = 1; for (i = 1; i <= 5; i++) f *= i;
    printf("fact=%d\n", f);
    int k = 0; for (i = 0; i < 10; i++) { if (i == 6) break; k += i; }
    printf("break=%d\n", k);
    int sw = 0;
    for (i = 0; i < 4; i++) {
        switch (i) {
            case 0: sw += 1;
            case 1: sw += 10; break;
            case 2: sw += 100; break;
            default: sw += 1000;
        }
    }
    printf("switch=%d\n", sw);
    int a = 12, b = 18;
    while (b) { int t = a % b; a = b; b = t; }
    printf("gcd=%d\n", a);
    return 0;
}
