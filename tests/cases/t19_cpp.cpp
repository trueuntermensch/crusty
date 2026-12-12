int printf(const char *, ...);
class Point {
public:
    int x;
    int y;
private:
    int hidden;
protected:
    int p;
};
int main(void) {
    Point pt;
    pt.x = 3; pt.y = 4;
    bool ok = true;
    printf("x=%d y=%d ok=%d null=%d\n", pt.x, pt.y, ok, nullptr == 0 ? 1 : 0);
    return 0;
}
