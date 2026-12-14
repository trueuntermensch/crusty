#include <stdio.h>
#include <pthread.h>
_Thread_local int v = 41;
__thread int w;
static _Thread_local int hidden = 1;
void *f(void *p){ v = 99; w = 7; hidden = 5; return 0; }
int main(void){ v += 1; w = 3; hidden += 1; pthread_t t; pthread_create(&t,0,f,0); pthread_join(t,0); printf("%d %d %d\n", v, w, hidden); return 0; }
