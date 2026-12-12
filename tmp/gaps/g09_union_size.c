int printf(const char *, ...);
union U { int i; char c[4]; };
int main(void) {
    printf("%d\n", (int)sizeof(union U));
    return 0;
}
