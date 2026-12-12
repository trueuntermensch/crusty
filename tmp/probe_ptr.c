int printf(const char *, ...);
int main(void){
  int a[5]; for(int i=0;i<5;i++) a[i]=i*i;
  printf("A %d %d %d\n", *a, a[3], *(a+4));
  int m[2][3];
  for(int i=0;i<2;i++)for(int j=0;j<3;j++)m[i][j]=i*3+j;
  printf("B %d %d %d\n", m[0][0], m[1][2], *(*(m+1)+1));
  char *s="hello";
  printf("C %s %c %d\n", s, s[1], s[4]);
  int *q=&a[2]; q[1]=99;
  printf("D %d\n", a[3]);
  return 0;
}
