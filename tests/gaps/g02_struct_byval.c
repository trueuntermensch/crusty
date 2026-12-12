int printf(const char *, ...);
struct P { int x, y; };
struct P make(int x, int y) { struct P p; p.x = x; p.y = y; return p; }
int sum(struct P p) { return p.x + p.y; }
int main(void) {
    struct P p = make(3, 4);
    printf("%d %d %d\n", p.x, p.y, sum(p));
    return 0;
}
