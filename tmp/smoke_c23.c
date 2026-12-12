int printf(const char *, ...);
/* C11/C23 + mini-preprocessor smoke */
#define MAX(a, b) ((a) > (b) ? (a) : (b))
#define STR(x) #x
#define PASTE(a, b) a##b
#define LOG(fmt, ...) printf(fmt __VA_OPT__(, __VA_ARGS__))
_Static_assert(sizeof(int) == 4, "int32");
_Static_assert(1 + 2 * 3 == 7);
enum { A = 5, B = A + 1 };
int main(void) {
    printf("MAX=%d PASTE=%d STR=%s B=%d align=%d\n",
           MAX(3, 7), PASTE(1, 2), STR(hello), B, _Alignof(double));
    LOG("ok\n");
    LOG("x=%d\n", 9);
    return 0;
}
