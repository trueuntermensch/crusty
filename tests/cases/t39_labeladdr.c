#include <stdio.h>
#include <stdlib.h>

static void zap(char **p)
{
    free(*p);
    *p = NULL;
}

static int work(int n, int fail_now)
{
    char *buf = malloc(16);
    int sum = 0;

    if (!buf)
        return -1;

    for (int i = 0; i < n; i++)
        buf[i % 16] = (char)('a' + i % 26);
    for (int i = 0; i < 16; i++)
        sum += buf[i];

    if (fail_now) {
        printf("failing\n");
        goto fail;
    }

    printf("sum=%d\n", sum);

fail:
    /* The address of `buf` is only taken here, inside a labelled block. */
    zap(&buf);
    printf("done=%d\n", buf == NULL);
    return 0;
}

int main(void)
{
    work(16, 0);
    work(16, 1);
    return 0;
}
