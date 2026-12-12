int printf(const char *, ...);
int main(void) {
    printf("%d %d %d %d %d %d %d %d %d\n", 1,2,3,4,5,6,7,8,9);
    printf("%.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f\n",
           1.0,2.0,3.0,4.0,5.0,6.0,7.0,8.0,9.0);
    printf("%d %.1f %d %.1f %d %.1f %d %.1f %d\n",
           1,2.0,3,4.0,5,6.0,7,8.0,9);
    return 0;
}
