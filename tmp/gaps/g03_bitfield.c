int printf(const char *, ...);
struct Flags { unsigned a : 1; unsigned b : 2; unsigned c : 3; };
int main(void) {
    struct Flags f;
    f.a = 1; f.b = 2; f.c = 5;
    printf("%u %u %u %d\n", f.a, f.b, f.c, (int)sizeof(struct Flags));
    return 0;
}
