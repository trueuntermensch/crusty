int printf(const char *, ...);
int main(void){ int m[2][3]; for(int i=0;i<2;i++)for(int j=0;j<3;j++)m[i][j]=i*3+j; printf("B %d %d %d\n", m[0][0], m[1][2], *(*(m+1)+1)); return 0; }
