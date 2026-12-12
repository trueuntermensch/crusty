int printf(const char *, ...);
int main(void) {
    double s = 0.0;
    for (int i = 1; i < 20000000; i++) s += 1.0 / (double)i;
    printf("%.6f\n", s);
    return 0;
}
