int printf(const char *, ...);
int main(void){ int a[5]; for(int i=0;i<5;i++) a[i]=i*i; printf("A %d %d %d\n", *a, a[3], *(a+4)); return 0; }
