#include <stdio.h>
#include <stddef.h>
struct S { int n; int buf[]; };
int main(void){printf("%d %d\n", (int)sizeof(struct S), (int)offsetof(struct S, buf)); return 0;}
