int printf(const char *, ...);
#define N 5
#define SQ(x) ((x)*(x))
#define MAX(a,b) ((a)>(b)?(a):(b))
#define STR(x) #x
#define CAT(a,b) a##b
#define SUM3(a,b,c) ((a)+(b)+(c))
#define LOG(fmt, ...) printf(fmt, __VA_ARGS__)
#define OPT(fmt, ...) printf(fmt __VA_OPT__(,) __VA_ARGS__)
#define TWICE(x) ((x)+(x))
#define LONG 1 + \
 2
#if defined(N) && N == 5
#define CHECK 1
#else
#define CHECK 0
#endif
#ifdef N
#undef N
#define N 6
#endif
int CAT(my,var) = 11;
int main(void) {
    printf("%d %d %d %s %d\n", N, SQ(4), MAX(3,9), STR(hello), CHECK);
    printf("%d %d\n", myvar, SUM3(1,2,3));
    LOG("log=%d\n", 7);
    OPT("opt\n");
    OPT("opt=%d\n", 8);
    printf("%d\n", TWICE(TWICE(2)));
    printf("%d\n", LONG);
    // this comment must be removed: #define BAD 99
    /* #define BAD2 100 */
    printf("url=%s\n", "http://example.com");
    return 0;
}
