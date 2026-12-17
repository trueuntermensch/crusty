#include <stdio.h>

struct BF0 {
    unsigned a : 20;
    unsigned b : 20;
};

struct BFZero {
    unsigned char a : 3;
    unsigned : 0;
    unsigned char b : 2;
};

struct __attribute__((packed)) BFPacked {
    unsigned a : 20;
    unsigned b : 20;
};

int main(void) {
    _BitInt(16) x = 123wb;
    unsigned _BitInt(8) y = 255uwb;
    unsigned _BitInt(128) z = 0x1000000000000000000000000uwb;
    printf("wb=%d %u %llu\n", (int)x, (unsigned)y, (unsigned long long)(z >> 96));
    printf("bf=%zu %zu %zu\n", sizeof(struct BF0), sizeof(struct BFZero), sizeof(struct BFPacked));
    printf("void=%zu\n", sizeof(void));
    return 0;
}
