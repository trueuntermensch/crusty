int printf(const char *, ...);
int main(void) {
    int n = 5;
    int a[n];
    for (int i = 0; i < n; i++) a[i] = i + 1;
    int s = 0;
    for (int i = 0; i < n; i++) s += a[i];
    printf("%d\n", s);
    return 0;
}
