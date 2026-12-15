	.globl _start
_start:
	push $5
	call f
	mov %eax, %ebx
	mov $1, %eax
	int $0x80
