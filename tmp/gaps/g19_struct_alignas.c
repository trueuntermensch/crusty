int printf(const char *, ...);
struct S { char c; _Alignas(16) int x; };
int main(void) {
    printf("%d %d\n", (int)sizeof(struct S), (int)((char*)&((struct S*)0)->x - (char*)0));
    return 0;
}
