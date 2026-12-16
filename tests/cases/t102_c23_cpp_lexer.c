#include <stdio.h>
#include <float.h>

#define GET_CNT __COUNTER__
#define GET_LINE() __LINE__

int tbl[] = {
#include "inc_tbl.inc"
};

unsigned char emb_data[] = {
#embed "embed.bin" prefix(9,) suffix(,8) limit(1 + 2)
};

int main(void) {
    int ok_if = (
#if 0xffffffffffffffffULL > 0 && 0b1010 == 10 && 1'000 == 1000 && !(0 && (1/0))
        1
#else
        0
#endif
    );
    int c0 = __COUNTER__, c1 = GET_CNT, c2 = __COUNTER__;
#line 500 "virtual.c"
    int l1 = __LINE__; const char *f1 = __FILE__;
    int l2 = GET_LINE();
    double hx = 0x1.00000000000000000000000000000001p-950;
    double sn1 = 0x1p-1074, sn2 = 0x1p-1075, sn3 = 0x1.0000000000001p-1075;
    float f32 = 16777218.999999999999f;
    printf("if=%d has=%d cnt=%d %d %d\n", ok_if, __has_attribute(__aligned__), c0, c1, c2);
    printf("line=%d %s %d ldbl=%d %d\n", l1, f1, l2, __LDBL_MANT_DIG__, __LDBL_MAX_EXP__);
    printf("str=%zu:%02x u8=%zu:%02x %02x chr=%d\n",
           sizeof("\xff"), (unsigned char)"\xff"[0],
           sizeof("é"), (unsigned char)"é"[0], (unsigned char)"é"[1], '\xff');
    printf("ul=%zu:%d dec=%zu:%zu emb=%zu:%d:%d\n",
           sizeof(0x80000000UL),
           _Generic(0x80000000UL, unsigned long: 1, unsigned int: 2, default: 0),
           sizeof(2147483648), sizeof(0x1'0000'0000LL),
           sizeof(emb_data), emb_data[0], emb_data[sizeof(emb_data) - 1]);
    printf("fp=%.5e %a %a %a %a\n", hx, sn1, sn2, sn3, (double)f32);
    return 0;
}
