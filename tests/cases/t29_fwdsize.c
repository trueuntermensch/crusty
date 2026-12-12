#include <stdio.h>

struct Later;
struct Holder { struct Later *p; long tag; };
struct Later { long a; int b; double c; char pad[64]; };

typedef struct T2 T2;
struct T2 { int x; long y; char z[24]; };

int main(void)
{
    struct Holder h;
    T2 t;
    printf("%zu %zu\n", sizeof(*h.p), sizeof(struct Later));
    printf("%zu %zu %zu\n", sizeof(T2), sizeof(t), sizeof(*&t));
    printf("%zu %zu\n", sizeof(h), sizeof(struct Holder));
    return 0;
}
