#include <sys/wait.h>
#include <string.h>
#include <stdint.h>
#include <stddef.h>
int printf(const char *, ...);
struct Map { void *buckets; int capacity; int used; };
static uint64_t fnv_hash(char *s, int len) {
  uint64_t hash = 0xcbf29ce484222325ULL;
  for (int i = 0; i < len; i++) { hash *= 0x100000001b3ULL; hash ^= (unsigned char)s[i]; }
  return hash;
}
static int idx_of(struct Map *map, char *key, int keylen) {
  uint64_t hash = fnv_hash(key, keylen);
  for (int i = 0; i < map->capacity; i++) return (hash + i) % map->capacity;
  return -1;
}
int main(void) {
  int st;
  printf("%d %d %d\n", wait(&st) > 0, strcmp("a", "b") > 0, strcmp("b", "a") > 0);
  printf("%d %d\n", memcmp("a", "b", 1) < 0, memcmp("b", "a", 1) < 0);
  struct Map m; m.buckets = 0; m.capacity = 16; m.used = 0;
  printf("%d %d\n", idx_of(&m, "return", 6), (int)(sizeof((uint32_t)1 + (uint32_t)2)));
  return 0;
}
