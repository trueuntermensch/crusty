int printf(const char *, ...);
int main(void) {
    float f = 1.0f / 3.0f;
    printf("%.9f %d\n", (double)f, (int)sizeof(float));
    return 0;
}
