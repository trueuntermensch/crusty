#include <stdio.h>

struct N { int type; unsigned idx, idx_stream; };

static struct N pick(int c)
{
    return c ? (struct N){ .type = 3, .idx = 12, .idx_stream = 9 }
             : (struct N){ .type = 4, .idx = 13 };
}

static void take(struct N n)
{
    printf("take %d %u %u\n", n.type, n.idx, n.idx_stream);
}

static struct N g;

int main(void)
{
    struct N a = { .type = 11, .idx = 12, .idx_stream = 13 };
    struct N b = { .type = 14, .idx = 15, .idx_stream = 16 };
    struct N n;
    struct N *p = &n;
    int c = 1;

    *p = c ? (struct N){ .type = 1, .idx = 2, .idx_stream = 3 }
           : (struct N){ .type = 4, .idx = 5, .idx_stream = 6 };
    printf("assign %d %u %u\n", n.type, n.idx, n.idx_stream);

    struct N q = c ? a : b;
    printf("cond %d %u %u\n", q.type, q.idx, q.idx_stream);

    g = !c ? a : b;
    printf("global %d %u %u\n", g.type, g.idx, g.idx_stream);

    take(c ? a : b);

    struct N r = pick(0);
    printf("return %d %u %u\n", r.type, r.idx, r.idx_stream);

    printf("field %u\n", (c ? a : b).idx_stream);
    return 0;
}
