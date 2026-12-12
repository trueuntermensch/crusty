int printf(const char *, ...);

struct Inner {
    int a;
    long b;
};

struct Outer {
    int head;
    union {
        struct {
            int initialized;
            int streams_initialized;
        };
        struct {
            struct Inner pair;
            int size;
            int flags;
        };
    };
};

int main(void)
{
    struct Outer o;
    o.head = 1;
    o.initialized = 2;
    o.streams_initialized = 3;
    o.pair.a = 4;
    o.pair.b = 5;
    o.size = 6;
    o.flags = 7;

    printf("size=%u off=%u\n", (unsigned)sizeof(struct Outer),
           (unsigned)(__builtin_offsetof(struct Outer, pair.b)));
    printf("%d %d %d %d %ld %d %d\n", o.head, o.initialized,
           o.streams_initialized, o.pair.a, o.pair.b, o.size, o.flags);
    /* An anonymous union member is aliased with the first of its members. */
    printf("alias=%d %d\n", o.initialized, o.pair.a);
    return 0;
}
