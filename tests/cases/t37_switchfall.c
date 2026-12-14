#include <stdio.h>

static int classify(int v)
{
    switch (v) {
    case 1:
    case 2:
    case 3:
        return 100;
    case 10:
        return 200;
    }
    return -1;
}

static int with_default(int v)
{
    switch (v) {
    case 5:
        return 50;
    default:
        return 7;
    }
}

static const char *name(int v)
{
    switch (v) {
    case 0: return "zero";
    case 1: return "one";
    }
    return "other";
}

int main(void)
{
    int vals[] = { 0, 1, 2, 3, 4, 10, 11, -1 };
    for (int i = 0; i < 8; i++)
        printf("%d:%d,%d,%s\n", vals[i], classify(vals[i]),
               with_default(vals[i]), name(vals[i]));
    return 0;
}
