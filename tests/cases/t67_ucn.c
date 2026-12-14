#include <stdio.h>
int main(void){const char *s="caf\u00e9"; int \u00e9x=42; printf("%d %d %d %d\n", (unsigned char)s[3], (unsigned char)s[4], (int)'\u00e9', \u00e9x); return 0;}
