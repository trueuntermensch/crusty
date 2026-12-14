#include <stdio.h>
#include <stdatomic.h>
int main(void){
    _Atomic int a = 40;
    a++;
    ++a;
    a += 2;
    atomic_int b;
    atomic_init(&b, 1);
    atomic_store(&b, 41);
    int old = atomic_fetch_add(&b, 1);
    printf("%d %d %d\n", a, atomic_load(&b), old);
    return 0;
}
