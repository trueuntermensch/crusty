int printf(const char *, ...);
int main(void){ int a[5]; for(int i=0;i<5;i++) a[i]=i*i; int *q=&a[2]; q[1]=99; printf("D %d\n", a[3]); return 0; }
