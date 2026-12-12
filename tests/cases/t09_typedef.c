int printf(const char *, ...);
typedef int myint;
typedef struct Pair { int a; int b; } Pair;
typedef int (*BinOp)(int, int);
int add(int a, int b) { return a + b; }
int mul(int a, int b) { return a * b; }
int run(BinOp f, int a, int b) { return f(a, b); }
int main(void) {
    myint x = 10;
    Pair p; p.a = 3; p.b = 4;
    printf("%d %d %d\n", x, p.a + p.b, run(add, 2, 3));
    printf("%d\n", run(mul, 2, 3));
    return 0;
}
