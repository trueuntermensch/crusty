int printf(const char *, ...);

/* Function-type typedef whose declarator is parenthesized. */
typedef int (ParenFn)(int, int);
/* Function-type typedef used directly as a parameter: decays to a pointer. */
typedef int BinOp(int, int);

static int add(int a, int b) { return a + b; }
static int mul(int a, int b) { return a * b; }

static int apply(BinOp f, int a, int b) { return f(a, b); }

/* Tentative definition completed later: must produce one symbol. */
static const int table[];
static const int table[] = { 3, 5, 7 };

static long sum7(long a, long b, long c, long d, long e, long f, long g)
{
    return a + b + c + d + e + f + g;
}
typedef long (*S7)(long, long, long, long, long, long, long);

int main(void)
{
    ParenFn *pf = mul;
    S7 s = sum7;

    printf("func=%s\n", __func__);
    printf("apply=%d mul=%d\n", apply(add, 2, 3), pf(4, 5));
    printf("table=%d %d %d n=%zu\n", table[0], table[1], table[2],
           sizeof table / sizeof table[0]);
    printf("sum7=%ld\n", s(1, 2, 3, 4, 5, 6, 7));
    return 0;
}
