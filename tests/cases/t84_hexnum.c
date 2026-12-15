int printf(const char *, ...);
int main(void) {
    printf("%d %d %d %d\n", 0xe0, 0xdead, 0x1e5, 0xE0);
    printf("%.1f %.4f %.1f\n", 0x1.8p1, 0x1.5p-2, 0x1p4);
    double d = 0x1.fffffffffffffp1023;
    printf("%d\n", d > 0.0 ? 1 : 0);
    return 0;
}
