int printf(const char *, ...);

struct S {
    unsigned int n;
    unsigned int max;
    unsigned char c;
    signed char s;
    unsigned short u;
};

static void bump(unsigned int *p) { (*p)++; }

int main(void)
{
    struct S x;
    x.n = 1;
    x.max = 3;
    x.c = 255;
    x.s = 127;
    x.u = 65535;

    unsigned int old = x.n++;
    printf("old=%u n=%u max=%u\n", old, x.n, x.max);
    unsigned char co = x.c++;
    signed char so = x.s++;
    unsigned short uo = x.u++;
    printf("c=%u c=%u s=%d s=%d u=%u u=%u\n", co, x.c, so, x.s, uo, x.u);
    printf("pre=%u\n", ++x.n);
    bump(&x.n);
    bump(&x.n);
    printf("bump=%u max=%u\n", x.n, x.max);
    return 0;
}
