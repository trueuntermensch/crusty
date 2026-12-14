#include <stdio.h>
static __int128 twice(__int128 x){ return x * 2; }
int main(void){
    __int128 a = ((__int128)1 << 100) + 12345;
    __int128 b = twice(a);
    unsigned __int128 u = (__int128)3 << 120;
    _BitInt(65) small = (_BitInt(65))(((unsigned __int128)1 << 64) + 5);
    printf("%d %d %d %d %d\n", (int)sizeof(a), (int)(b >> 100), (int)(b & 1), (int)(u >> 120), (int)(small >> 64));
    printf("%d %d %f\n", a > b, a < b, (double)(a / 1000000));
    return 0;
}
