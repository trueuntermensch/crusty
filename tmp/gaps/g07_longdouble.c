int printf(const char *, ...);
int main(void) {
    long double x = 1.5L;
    printf("%d %.1f\n", (int)sizeof(long double), (double)x);
    return 0;
}
