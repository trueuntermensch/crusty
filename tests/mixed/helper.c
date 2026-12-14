struct SF { float a; float b; int i; };
float addf(float a, float b){ return a + b; }
float sum_sf(struct SF s){ return s.a + s.b + (float)s.i; }
struct SF make_sf(float x){ struct SF s; s.a = x; s.b = x + 1.0f; s.i = 3; return s; }
