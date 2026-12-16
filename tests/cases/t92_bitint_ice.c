// ICE evaluation: floating constants through integer casts and
// _BitInt(N>64)/__int128 values in integer constant expressions.
#include <stdio.h>

enum { E1 = (int)3.7, E2 = (int)(-3.7), E3 = (int)(1.5 + 1.5) };

_Static_assert((int)(1.5 < 2.5) == 1, "float cmp in ICE");
_Static_assert(((_BitInt(96))3 << 62) > 0, "BitInt(96) shift");
_Static_assert(((unsigned __int128)1 << 70) > 0, "u128 shift");
_Static_assert(((_BitInt(96))-8 >> 2) == -2, "BitInt(96) arithmetic shift");

struct Al { _Alignas((int)8.0) char c; int x; };
struct BF { int f : (int)3.7; int y; };

int main(void) {
  int a[(int)(1.5 + 1.5)];
  int d[4] = {[(int)2.9] = 7};
  printf("%d %d %d\n", E1, E2, E3);
  printf("%zu %zu %zu %d %zu\n", sizeof(a), _Alignof(struct Al),
         sizeof(struct BF), d[2], sizeof((_BitInt(96))1));
  if ((__int128)1 << 70)
    printf("wide\n");
  printf("%d\n", 0.5 ? 1 : 2);
  return 0;
}
