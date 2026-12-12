typedef int (*BinOp)(int, int);
int add(int a,int b){return a+b;}
int main(void){ BinOp f=add; return f(2,3); }
