// _Complex long double is unsupported: must be a clean error (rc 1),
// not a panic (rc 101).
int main(void) {
  _Complex long double z = 1.0L + 2.0Li;
  return (int)__real__ z;
}
