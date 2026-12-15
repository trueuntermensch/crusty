#include <stdint.h>
int printf(const char *, ...);
struct T { int kind; int size; int align; };
struct T *g = &(struct T){3, 1, 1};
static uint32_t range[] = {0x41, 0x5A, 0x61, 0x7A, 0xFFFFFFFFu};
static int *gp = &(int){42};
static int f(void) { return *gp; }
static int in_range(uint32_t *r, uint32_t c) {
    for (int i = 0; r[i] != -1; i += 2)
        if (r[i] <= c && c <= r[i + 1]) return 1;
    return 0;
}
int main(void) {
    uint32_t u = 0xFFFFFFFFu;
    int32_t s = -8;
    printf("%d %d %d %d\n", u != -1, u == -1, s / 2u, (int32_t)(u / 2));
    u /= -1; printf("%u\n", u);
    uint32_t v = 5; v += -1; printf("%u %d\n", v, v < 0);
    printf("%d %d\n", -1 < 1u, -1 < 1);
    printf("%d %d\n", 0b1010, 0b11111111);
    printf("%d %d %d %d\n", g->kind, g->size, g->align, f());
    printf("%d %d %d\n", in_range(range, 'B'), in_range(range, '0'), in_range(range, 'a'));
    return 0;
}
