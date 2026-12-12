int printf(const char *, ...);
void bubble(int *a, int n) {
    for (int i = 0; i < n; i++)
        for (int j = 0; j < n-1-i; j++)
            if (a[j] > a[j+1]) { int t = a[j]; a[j] = a[j+1]; a[j+1] = t; }
}
int main(void) {
    int a[8];
    a[0]=5; a[1]=3; a[2]=8; a[3]=1; a[4]=9; a[5]=2; a[6]=7; a[7]=4;
    bubble(a, 8);
    for (int i = 0; i < 8; i++) printf("%d", a[i]);
    printf("\n");
    char sieve[100];
    for (int i = 0; i < 100; i++) sieve[i] = 1;
    sieve[0] = sieve[1] = 0;
    for (int i = 2; i*i < 100; i++)
        if (sieve[i]) for (int j = i*i; j < 100; j += i) sieve[j] = 0;
    int count = 0;
    for (int i = 0; i < 100; i++) if (sieve[i]) count++;
    printf("primes=%d\n", count);
    int m[2][2]; int r[2][2];
    m[0][0]=1; m[0][1]=2; m[1][0]=3; m[1][1]=4;
    for (int i = 0; i < 2; i++)
        for (int j = 0; j < 2; j++) {
            r[i][j] = 0;
            for (int k = 0; k < 2; k++) r[i][j] += m[i][k] * m[k][j];
        }
    printf("%d %d %d %d\n", r[0][0], r[0][1], r[1][0], r[1][1]);
    return 0;
}
