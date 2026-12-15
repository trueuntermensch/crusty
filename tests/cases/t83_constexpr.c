#include <stdio.h>

constexpr int gx = 40;
constexpr double gd = 1.5 * 2.0;

int main(void)
{
    constexpr int n = 3;
    constexpr int m = n * 2 + gx;
    constexpr double d = gd + 0.5;
    constexpr int carr[3] = {n, m, 7};
    constexpr char *np = 0;
    int arr[n];
    arr[0] = carr[2];
    arr[1] = carr[0];
    arr[2] = carr[1];
    static constexpr int sc = 9;
    printf("%d %f %d %d %d %d\n", m, d, arr[0], arr[1], arr[2], sc + (np == 0));
    switch (m) {
    case 46:
        printf("case-ok\n");
        break;
    default:
        printf("case-bad\n");
        break;
    }
    return 0;
}
