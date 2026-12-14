int printf(const char *, ...);
int main(void) {
    _Alignas(64) int a = 1;
    _Alignas(64) int b = 2;
    printf("%d %d\n", (int)((unsigned long)&a % 64), (int)((unsigned long)&b % 64));
    return 0;
}
