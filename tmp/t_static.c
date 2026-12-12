int printf(const char *, ...);
int counter(void) { static int n = 0; n++; return n; }
int fib(int k) { static int memo[8] = {0,1}; if (k < 2) return k; if (memo[k]) return memo[k]; return memo[k] = fib(k-1) + fib(k-2); }
struct S { int a; int b; };
struct S *get(void) { static struct S s = {.a = 7, .b = 8}; return &s; }
int main(void) {
    int a = counter(); int b = counter(); int c = counter();
    printf("%d %d %d\n", a, b, c);
    printf("%d %d\n", fib(7), fib(8));
    struct S *p = get();
    p->a = 70;
    printf("%d %d\n", get()->a, get()->b);
    static int z;
    printf("%d\n", z);
    return 0;
}
