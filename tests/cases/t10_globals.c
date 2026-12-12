int printf(const char *, ...);
int g = 42;
long gl = 1000000;
double gd = 2.5;
char gc = 'A';
char *gs = "global";
int ga[4];
int main(void) {
    ga[0] = 1; ga[1] = 2; ga[2] = 3; ga[3] = 4;
    g += 8;
    printf("%d %ld %.1f %c %s %d\n", g, gl, gd, gc, gs, ga[3]);
    return 0;
}
