int printf(const char *, ...);
struct Big { int a; int b; int c; int d; int e; };
struct Big make(int k) { struct Big r; r.a=k; r.b=k+1; r.c=k+2; r.d=k+3; r.e=k+4; return r; }
struct Big passthrough(struct Big *x) { x->a += 100; return *x; }
struct Big identity(struct Big x);
int main(void) {
    struct Big b = make(5);
    printf("%d %d %d %d %d\n", b.a,b.b,b.c,b.d,b.e);
    struct Big c;
    c = make(10);
    printf("%d %d %d %d %d\n", c.a,c.b,c.c,c.d,c.e);
    struct Big d = passthrough(&b);
    printf("%d %d %d %d %d\n", d.a,d.b,d.c,d.d,d.e);
    printf("%d\n", make(7).c);
    printf("%d\n", make(1).e + make(2).a);
    return 0;
}
