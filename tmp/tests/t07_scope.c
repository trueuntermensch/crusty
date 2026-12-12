int printf(const char *, ...);
int g = 100;
int main(void) {
    int x = 1;
    {
        int x = 2;
        printf("%d\n", x);
        {
            int x = 3;
            printf("%d\n", x);
        }
        printf("%d\n", x);
    }
    printf("%d\n", x);
    for (int x = 10; x < 12; x++) printf("%d\n", x);
    printf("%d\n", x);
    printf("%d\n", g);
    return 0;
}
