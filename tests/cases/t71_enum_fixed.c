#include <stdio.h>
enum E : unsigned char { A = 200 };
enum F { B = 3 };
int main(void){ enum E e = A; enum F f = B; printf("%d %d %d %d\n", (int)sizeof(e), (int)e, (int)(e + 42), (int)sizeof(f)); return 0; }
