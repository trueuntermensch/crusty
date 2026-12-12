typedef int *IP;
typedef int (*F)(int);
int inc(int x){return x+1;}
int main(void){ F f=inc; IP p=0; return f(1)+ (p==0); }
