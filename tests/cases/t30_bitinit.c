#include <stdio.h>
#include <string.h>

/* Bitfield initializers must pack bits the same way member access reads
   them, and later members must keep the layout computed for access. */

struct Flags {
    long tag;
    unsigned lo : 8;
    unsigned mid : 12;
    unsigned hi : 4;
    unsigned one : 1;
    int after;
    void *ptr;
};

struct Flags g1 = { .tag = 7, .lo = 0xab, .mid = 0x5cd, .hi = 0x9, .one = 1,
                    .after = -3 };
struct Flags g2 = { 1, 0x11, 0x222, 0x3, 1, 42, (void *)0 };

static void show(const char *n, struct Flags *f)
{
    unsigned word;
    memcpy(&word, (char *)f + sizeof(long), sizeof(word));
    printf("%s tag=%ld word=%08x lo=%u mid=%u hi=%u one=%u after=%d ptr=%d\n",
           n, f->tag, word, f->lo, f->mid, f->hi, f->one, f->after, f->ptr == 0);
}

int main(void)
{
    struct Flags l1 = { .tag = 9, .lo = 0x12, .mid = 0x345, .hi = 0x6,
                        .one = 1, .after = 8 };
    struct Flags l2 = { 2, 0x77, 0x123, 0x4, 1, -1, (void *)0 };
    show("g1", &g1);
    show("g2", &g2);
    show("l1", &l1);
    show("l2", &l2);
    printf("size=%zu after_off=%zu\n", sizeof(struct Flags),
           __builtin_offsetof(struct Flags, after));
    return 0;
}
