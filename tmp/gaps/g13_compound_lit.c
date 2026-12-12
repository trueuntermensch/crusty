int printf(const char *, ...);
struct P { int x, y; };
int main(void) {
    struct P p = (struct P){1,2};
    printf("%d %d\n", p.x, p.y);
    return 0;
}
