/* Declarator / compatibility fixes: implicit-int storage, for(;;),
   function-pointer arrays, abstract declarators in casts, attributes. */
#include <stdio.h>

struct P { int x, y; };

typedef struct __attribute__((unused)) {
    unsigned char a;
    int b;
} PK;

static implicit_int;          /* old-style implicit int with storage class */

int (*ops[2])(int, int);

int add(int a, int b) { return a + b; }
int mul(int a, int b) { return a * b; }

int main(void) {
    int n = 0;
    for (;;) {
        if (n >= 3) break;
        n++;
    }
    int v = ((int (*)(int, int))add)(4, 5);
    ops[0] = add;
    ops[1] = mul;
    printf("%d %d %d %d %d %d\n",
           n, v, ops[0](2, 3), ops[1](2, 3),
           (int)sizeof(PK), implicit_int);
    return 0;
}
