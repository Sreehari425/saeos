/* The kernel provides the initial SysV stack. Keep its address before aligning
 * the stack for a call into the shared Rust runtime. */
.section .text._start,"ax",@progbits
.globl _start
.type _start,@function
_start:
    movq %rsp, %rdi
    andq $-16, %rsp
    xorl %ebp, %ebp
    call __saeos_start_c
    ud2
.size _start, .-_start

.section .note.GNU-stack,"",@progbits
