int printf(const char *, ...);
int main(void) {
    int x = _Generic(1, int: 10, default: 20);
    double y = _Generic(1.0, double: 30, default: 40);
    printf("%d %.1f\n", x, y);
    printf("%d %.1f\n", _Generic(1, int: 10, default: 20), _Generic(1.0, double: 30, default: 40));
    return 0;
}
