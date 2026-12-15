	.globl _start
_start:
	mov w0, #5
	bl f
	mov w8, #93
	svc #0
