int printf(const char *, ...);
int main(void) {
    unsigned int u = 0xFFFFFFFFu;
    printf("%u %u %u\n", u, u+1, u>>4);
    printf("%x %o %d\n", 255, 8, 0x10);
    unsigned char c = 200;
    c += 100;
    printf("%d\n", c);
    int x = 1; x <<= 31;
    printf("%d\n", x);
    printf("%d %d\n", 5 & 3, 5 | 3);
    printf("%d\n", -8 >> 1);
    return 0;
}
