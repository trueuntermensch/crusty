int printf(const char *, ...);
struct Big { int a, b, c; };
struct Big make(int x) { struct Big s; s.a=x; s.b=x+1; s.c=x+2; return s; }
int sum(struct Big s) { return s.a+s.b+s.c; }
int main(void) {
    struct Big s = make(10);
    printf("%d %d %d %d\n", s.a, s.b, s.c, sum(s));
    return 0;
}
