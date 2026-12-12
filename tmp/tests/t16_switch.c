int printf(const char *, ...);
int classify(int x) {
    switch (x) {
        case -1: return 100;
        case 0:
        case 1: return 200;
        case 2: return 300;
        default: return 400;
    }
}
int main(void) {
    printf("%d %d %d %d %d\n", classify(-1), classify(0), classify(1), classify(2), classify(9));
    int i = 0, s = 0;
    while (1) { i++; if (i > 5) break; if (i == 3) continue; s += i; }
    printf("%d\n", s);
    return 0;
}
