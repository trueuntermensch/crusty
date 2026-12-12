/* GNU/C builtins commonly used by portable projects. */
#include <stddef.h>
#include <stdio.h>

struct S {
    char a;
    int b;
    struct { short x; long y; } inner;
    int arr[4];
};

int main(void) {
    int v = __builtin_expect(5, 1);
    if (__builtin_constant_p(3)) v += 0;
    printf("%ld %ld %ld %ld %d %d\n",
           (long)__builtin_offsetof(struct S, b),
           (long)__builtin_offsetof(struct S, inner.y),
           (long)__builtin_offsetof(struct S, arr[2]),
           (long)offsetof(struct S, inner.x),
           __builtin_types_compatible_p(int, int),
           v);
    return 0;
}
