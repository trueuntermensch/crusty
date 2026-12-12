int printf(const char *, ...);
struct P { int x, y; };
int main(void) {
    int a[3] = {1,2,3};
    struct P p = {4,5};
    printf("%d %d\n", a[1], p.y);
    return 0;
}
