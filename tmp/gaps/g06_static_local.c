int printf(const char *, ...);
int counter(void) { static int n = 0; n++; return n; }
int main(void) {
    printf("%d ", counter());
    printf("%d\n", counter());
    return 0;
}
