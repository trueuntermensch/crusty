	.globl _start
_start:
	li a0, 5
	call f
	li a7, 93
	ecall
