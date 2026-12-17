int main(void) {
    int n = 4;
    goto L;
    {
        int a[n];
    L:
        return a[0];
    }
}
