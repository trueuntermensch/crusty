	.globl _start
_start:
	mov r0, #5
	bl f
	mov r7, #1
	svc #0
