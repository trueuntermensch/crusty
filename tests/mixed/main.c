#include <stdio.h>
struct SF { float a; float b; int i; };
float addf(float, float);
float sum_sf(struct SF);
struct SF make_sf(float);
int main(void){ struct SF s = make_sf(1.5f); printf("%f %f\n", addf(1.5f, 2.25f), sum_sf(s)); return 0; }
