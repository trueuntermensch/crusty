.globl _start
_start:
	mov $5, %edi
	call f
	mov %eax, %edi
	mov $60, %eax
	syscall
