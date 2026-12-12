int printf(const char *, ...);
int main(void){
  printf("A %d\n", _Generic(1.0, double: 1, default: 2));
  printf("B %d\n", _Generic((double)1, double: 1, default: 2));
  printf("C %d\n", _Generic(1, int: 1, default: 2));
  printf("D %d\n", _Generic((int)1, int: 1, default: 2));
  return 0;
}
