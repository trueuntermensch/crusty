int printf(const char *, ...);
int main(void) {
    _Alignas(16) int a = 1;
    _Alignas(16) int b = 2;
    printf("%d %d\n", (int)((unsigned long)&a % 16), (int)((unsigned long)&b % 16));
    return 0;
}
