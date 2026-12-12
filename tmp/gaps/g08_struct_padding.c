int printf(const char *, ...);
struct S { char c; int x; };
int main(void) {
    struct S s;
    printf("%d %d\n", (int)sizeof(struct S), (int)((char*)&s.x - (char*)&s));
    return 0;
}
