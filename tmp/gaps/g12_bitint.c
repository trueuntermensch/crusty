int printf(const char *, ...);
int main(void) {
    _BitInt(8) x = 100;
    printf("%d %d\n", (int)sizeof(x), (int)x);
    return 0;
}
