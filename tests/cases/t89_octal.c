#include <stdio.h>
int main(void) {
  const char *a = "\100\040\040";
  const char *b = "\060\070";
  const char *c = "X\0Y";
  printf("a: %d %d %d\n", (unsigned char)a[0], (unsigned char)a[1], (unsigned char)a[2]);
  printf("b: %d %d\n", (unsigned char)b[0], (unsigned char)b[1]);
  printf("c: %d %d %d %d\n", (unsigned char)c[0], (unsigned char)c[1], (unsigned char)c[2], (int)sizeof("\100\040\040"));
  printf("ch: %d %d\n", '\101', '\0' == 0);
  return 0;
}
