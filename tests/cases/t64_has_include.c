#include <stdio.h>
#if __has_include(<stdio.h>) && !__has_include(<no_such_header_xyz.h>) && __has_embed("embed.bin") && !__has_embed("no_such_file_xyz.bin") && __has_c_attribute(noreturn) && !__has_c_attribute(bogus_attribute_xyz)
int main(void){printf("has ok\n"); return 0;}
#else
int main(void){printf("has FAIL\n"); return 1;}
#endif
