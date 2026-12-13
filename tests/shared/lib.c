static int base = 40;
int add_base(int x) { return x + base; }
int set_base(int v) { base = v; return base; }
long double scale(long double v) { return v * 2.0L + base; }
