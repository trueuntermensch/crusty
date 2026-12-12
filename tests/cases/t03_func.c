int printf(const char *, ...);
int fib(int n) { return n < 2 ? n : fib(n-1) + fib(n-2); }
int fact(int n) { return n <= 1 ? 1 : n * fact(n-1); }
int sumto(int n) { if (n == 0) return 0; return n + sumto(n-1); }
int add8(int a, int b, int c, int d, int e, int f, int g, int h) {
    return a+b+c+d+e+f+g+h;
}
int apply(int (*f)(int), int x) { return f(x); }
int dbl(int x) { return x * 2; }
void noop(void) { }
int main(void) {
    printf("%d %d %d\n", fib(10), fact(6), sumto(100));
    printf("%d\n", add8(1,2,3,4,5,6,7,8));
    noop();
    printf("%d\n", apply(dbl, 21));
    return 0;
}
