int printf(const char *, ...);
int mystrlen(const char *s) { int n = 0; while (s[n]) n++; return n; }
void mystrcpy(char *d, const char *s) { while ((*d++ = *s++)) ; }
int main(void) {
    char buf[32];
    mystrcpy(buf, "hello, world");
    printf("%s %d\n", buf, mystrlen(buf));
    printf("%c %c %d\n", 'A', 'z', '\n');
    printf("esc: \t|\\|\"|%%\n");
    printf("%d %d\n", '\0', 'A');
    return 0;
}
