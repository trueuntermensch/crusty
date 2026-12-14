#include <stdio.h>
#include <pthread.h>
_Atomic int counter;
static void *f(void *p){ for(int i=0;i<25000;i++) counter++; return 0; }
int main(void){ pthread_t t[4]; for(int i=0;i<4;i++) pthread_create(&t[i], 0, f, 0); for(int i=0;i<4;i++) pthread_join(t[i], 0); printf("%d\n", counter); return 0; }
