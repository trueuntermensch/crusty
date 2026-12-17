struct S { int b : 3; };
int main(void) {
    struct S s = { 1 };
    return (long)&s.b;
}
