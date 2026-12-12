int printf(const char *, ...);
void swap(int *a, int *b) { int t = *a; *a = *b; *b = t; }
int main(void) {
    int a[5];
    for (int i = 0; i < 5; i++) a[i] = i * i;
    int *p = a;
    printf("%d %d %d\n", *p, p[3], *(p+4));
    p++;
    printf("%d\n", *p);
    int x = 1, y = 2; swap(&x, &y);
    printf("%d %d\n", x, y);
    int m[2][3];
    for (int i = 0; i < 2; i++) for (int j = 0; j < 3; j++) m[i][j] = i*3+j;
    printf("%d %d %d\n", m[0][0], m[1][2], *(*(m+1)+1));
    char *s = "hello";
    printf("%s %c %d\n", s, s[1], s[4]);
    int *q = &a[2]; q[1] = 99;
    printf("%d\n", a[3]);
    return 0;
}
