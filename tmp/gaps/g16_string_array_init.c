int printf(const char *, ...);
int main(void) {
    char s[] = "hi";
    printf("%s %d\n", s, (int)sizeof(s));
    return 0;
}
