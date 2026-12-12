int printf(const char *, ...);
int main(void) {
    static const unsigned char data[] = {
#embed "embed.bin"
    };
    printf("%d %d %d\n", data[0], data[1], data[2]);
    return 0;
}
