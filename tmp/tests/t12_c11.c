int printf(const char *, ...);
_Static_assert(sizeof(int) == 4, "int must be 4");
_Static_assert(sizeof(double) == 8);
_Static_assert(1 + 2 * 3 == 7);
struct attr { long long a __attribute__((aligned(8))); int b __attribute__((unused)); };
int main(void) {
    _Bool b = 42, z = 0;
    printf("%d %d %d\n", b, z, (int)sizeof(_Bool));
    printf("%d %d\n", _Alignof(char), _Alignof(double));
    int x = _Generic(1, int: 10, default: 20);
    double y = _Generic(1.0, double: 30, default: 40);
    printf("%d %.1f\n", x, y);
    printf("%d\n", (int)sizeof(struct attr));
    return 0;
}
