int printf(const char *, ...);

int main(void) {
    int a = 11, b = 31;
    asm volatile ("nop");
    asm __volatile__ ("nop");
    asm volatile ("addl %1, %0" : "+r"(a) : "r"(b));
    printf("asm=%d\n", a);
    return 0;
}
