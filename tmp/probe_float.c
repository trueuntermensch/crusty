int printf(const char *, ...);
int main(void){
  double a=3.5,b=2.0;
  printf("A %.2f\n", a+b);
  double d=7;
  printf("B %.1f\n", d);
  printf("C %.1f\n", d/2);
  printf("D %d %d\n", a>b, a==3.5);
  return 0;
}
