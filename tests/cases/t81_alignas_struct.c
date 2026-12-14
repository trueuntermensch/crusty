#include <stdio.h>
#include <stdint.h>

struct S { _Alignas(16) char c; char d; };
_Alignas(16) struct V { char c; } v;
struct Inner { _Alignas(16) char x; };
struct Outer { char c; struct Inner in; char y; };
struct S gs;

int main(void)
{
    struct S s;
    struct Outer o;
    printf("%d %d %d %d\n", (int)sizeof(struct S), (int)_Alignof(struct S),
           (int)sizeof(struct V), (int)_Alignof(struct V));
    printf("%d %d %d %d\n", (int)((char*)&o.in - (char*)&o),
           (int)((char*)&o.y - (char*)&o), (int)sizeof(struct Outer),
           (int)_Alignof(struct Outer));
    printf("%d %d %d %d\n", (int)((uintptr_t)&v % 16 == 0),
           (int)((uintptr_t)&gs % 16 == 0), (int)((uintptr_t)&s % 16 == 0),
           (int)((uintptr_t)&o.in % 16 == 0));
    return 0;
}
