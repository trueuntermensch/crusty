#include <stdio.h>
int main(void){
    static const unsigned char d[] = {
#embed "embed.bin" prefix(9,) suffix(,7) limit(2)
    };
    printf("%d %d %d %d %d\n", (int)sizeof(d), d[0], d[1], d[2], d[3]);
    return 0;
}
