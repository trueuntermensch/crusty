int printf(const char *, ...);
static_assert(sizeof(int) == 4);
constexpr int K = 7;
int main(void) {
    typeof(K) x = K;
    int *p = nullptr;
    bool t = true, f = false;
    [[maybe_unused]] int unused = 0;
    printf("%d %d %d %d\n", x, p == 0, t, f);
    printf("%d\n", unused);
    return 0;
}
