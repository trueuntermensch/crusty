int printf(const char *, ...);
struct Point { int x, y; };
struct Rect { struct Point tl, br; };
union U { int i; char c[4]; };
enum Color { RED, GREEN = 5, BLUE };
int main(void) {
    struct Point p; p.x = 3; p.y = 4;
    struct Point *pp = &p; pp->x = 10;
    printf("%d %d %d\n", p.x, pp->y, (int)sizeof(struct Point));
    struct Rect r; r.tl.x = 1; r.tl.y = 2; r.br.x = 3; r.br.y = 4;
    printf("%d %d\n", r.br.x - r.tl.x, r.br.y - r.tl.y);
    union U u; u.i = 0x41424344;
    printf("%d %d %d %d\n", u.c[0], u.c[1], u.c[2], u.c[3]);
    printf("%d %d %d\n", RED, GREEN, BLUE);
    struct Point pts[3];
    for (int i = 0; i < 3; i++) { pts[i].x = i; pts[i].y = i*2; }
    printf("%d %d\n", pts[2].x, pts[2].y);
    return 0;
}
