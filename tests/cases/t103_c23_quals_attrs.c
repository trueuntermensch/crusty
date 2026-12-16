int printf(const char *, ...);

int ext_g = 123;
int ext_arr[3] = {10, 20, 30};

int loc_proto(int x) { return x * 2 + 1; }

int crusty_redir_target(int x) { return x * 3; }
int redir_fn(int x) __asm__("" "crusty_redir_target");

int crusty_redir_g = 77;
extern int redir_g __asm__("crusty_redir_g");

inline int inl_add(int a, int b) { return a + b; }
extern inline int inl_add(int a, int b);
static inline int sinl_mul(int a, int b) { return a * b; }

struct S_tag { int a; int b; };
static int S_tag(int S_tag) {
    struct S_tag v = { S_tag, S_tag + 1 };
    return v.a + v.b;
}

struct __attribute__((packed)) P1 { char a; int b; };
struct P2 { char a; int b __attribute__((packed)); };
struct __attribute__((packed)) P4 { unsigned a:3; unsigned b:10; unsigned c:3; };
struct P5 { char a; int b __attribute__((aligned(8))); };
struct P6 { char a; int b; } __attribute__((packed, aligned(8)));

#define OFFOF(T, m) ((unsigned long)&(((T *)0)->m))

int main(void) {
    /* double long / int long long */
    int dl_ok = sizeof(double long) == sizeof(long double);
    int ill_sz = (int)sizeof(int long long);
    printf("dl=%d ill=%d\n", dl_ok, ill_sz);

    /* unsigned long + _BitInt(40) */
    unsigned long ul = 1UL << 50;
    _BitInt(40) b40 = 5;
    int bi_gen = _Generic(ul + b40, unsigned long: 1, default: 0);
    unsigned long bi_sum = ul + b40;
    printf("bi_gen=%d hi=%lu lo=%lu\n", bi_gen, bi_sum >> 50, bi_sum & 0xff);

    /* sizeof(*&"hello") */
    printf("str_deref=%d\n", (int)sizeof(*&"hello"));

    /* complete_array brace elision */
    int a1[][2] = {1, 2, 3, 4};
    int a2[][2] = {1, 2, {3, 4}, 5};
    int a3[][2][3] = {1, 2, 3, 4, 5, 6, 7};
    struct P { int x, y; } ps[] = {1, 2, 3};
    char cs[][4] = {"ab", "cd", "ef"};
    printf("arrs=%d,%d,%d,%d,%d val=%d,%d\n",
        (int)(sizeof(a1) / sizeof(a1[0])),
        (int)(sizeof(a2) / sizeof(a2[0])),
        (int)(sizeof(a3) / sizeof(a3[0])),
        (int)(sizeof(ps) / sizeof(ps[0])),
        (int)(sizeof(cs) / sizeof(cs[0])),
        a2[2][0], ps[1].x);

    /* C tag vs ordinary identifier */
    int S_val = S_tag(5);
    int S_tag_var = 9;
    {
        struct S_tag loc = { S_tag_var, 1 };
        S_tag_var = loc.a + loc.b;
    }
    printf("tag=%d,%d\n", S_val, S_tag_var);

    /* volatile & *vp * 0 & __asm__ volatile */
    volatile int vx = 9;
    volatile int *vp = &vx;
    int z1 = *vp * 0;
    int z2 = vx - vx;
    __asm__ volatile ("nop");
    printf("vol=%d,%d,%d\n", (int)vx, z1, z2);

    /* typeof vs typeof_unqual & _Generic pointer qualifiers */
    const int ci = 5;
    typeof_unqual(ci) u = 1;
    u = 2;
    typedef int *IP;
    typeof_unqual(const IP) qp = &u;
    *qp = 4;
    int gptr = _Generic((const int *)0, const int *: 1, int *: 2, default: 0);
    printf("typeof=%d,%d\n", u, gptr);

    /* local extern & local prototype */
    int loc_res;
    {
        extern int ext_g;
        extern int ext_arr[];
        int loc_proto(int);
        loc_res = ext_g + ext_arr[2] + (int)sizeof(ext_arr) + loc_proto(4);
    }
    printf("ext=%d\n", loc_res);

    /* __asm__ redirection & inline helpers */
    printf("redir=%d,%d inl=%d,%d\n", redir_fn(14), redir_g, inl_add(3, 4), sinl_mul(5, 6));

    /* packed & aligned */
    struct P1 p1 = { 7, 0x123456 };
    struct P4 p4 = { 5, 300, 2 };
    printf("pack=%d/%d/%lu,%d/%d,%d/%d,%d/%d/%lu,%d/%d/%lu p1=%d:%x p4=%u:%u:%u\n",
        (int)sizeof(struct P1), (int)_Alignof(struct P1), OFFOF(struct P1, b),
        (int)sizeof(struct P2), (int)_Alignof(struct P2),
        (int)sizeof(struct P4), (int)_Alignof(struct P4),
        (int)sizeof(struct P5), (int)_Alignof(struct P5), OFFOF(struct P5, b),
        (int)sizeof(struct P6), (int)_Alignof(struct P6), OFFOF(struct P6, b),
        p1.a, p1.b, p4.a, p4.b, p4.c);
    return 0;
}
