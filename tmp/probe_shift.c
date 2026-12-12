int printf(const char *, ...);
int main(void){ unsigned int u=0xFFFFFFFFu; unsigned int v=u>>4; printf("%u %u\n", u, v); printf("%u\n", u>>4); return 0; }
