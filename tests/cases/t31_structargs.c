#include <stdio.h>

struct P { int x, y; };
struct Q { int a, b, c, d, e; };
struct D { double x, y; };
struct M { int a; double b; };

struct P make_p(int x, int y) { struct P p; p.x = x; p.y = y; return p; }
struct Q make_q(int n) { struct Q q = { n, n + 1, n + 2, n + 3, n + 4 }; return q; }
int sum_p(struct P p, int k) { return p.x + p.y + k; }
int sum_q(struct Q q, int k) { return q.a + q.b + q.c + q.d + q.e + k; }
double sum_d(struct D d) { return d.x + d.y; }
double sum_m(struct M m) { return m.a + m.b; }
int mix(int a, int b, int c, int d, struct P p, int k)
{
    return a + b + c + d + p.x + p.y + k;
}
int spill(int a, int b, int c, int d, int e, struct Q q)
{
    return a + b + c + d + e + q.a + q.b + q.c + q.d + q.e;
}

int main(void)
{
    struct P p = make_p(3, 4);
    struct Q q = make_q(10);
    struct D d = { 1.5, 2.25 };
    struct M m = { 3, 4.5 };

    printf("%d %d %d\n", p.x, p.y, sum_p(p, 5));
    printf("%d %d %d %d %d %d\n", q.a, q.b, q.c, q.d, q.e, sum_q(q, 100));
    printf("%.2f %.2f\n", sum_d(d), sum_m(m));
    printf("%d %d\n", mix(1, 2, 3, 4, p, 10), spill(1, 2, 3, 4, 5, q));

    p = make_p(7, 8);
    struct P copy = p;
    printf("%d\n", copy.x + copy.y);
    return 0;
}
