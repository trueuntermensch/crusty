#include <stdio.h>
static int x;
__asm__(".globl asm_marker\nasm_marker: .long 1234");
int main(void){
#if defined(__x86_64__)
    __asm__ volatile ("nop\n\tnop");
#elif defined(__aarch64__)
    __asm__ volatile ("nop");
#elif defined(__arm__)
    __asm__ volatile ("nop");
#endif
    __asm__ ("");
    printf("ok\n");
    return 0;
}
