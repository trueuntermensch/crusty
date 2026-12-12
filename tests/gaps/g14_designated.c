int printf(const char *, ...);
struct P { int x, y; };
int main(void) {
    struct P p = {.y = 9, .x = 4};
    printf("%d %d\n", p.x, p.y);
    return 0;
}
