.section .text._start,"ax",@progbits
.globl _start
.type _start,@function
_start:
    mov %rsp, %rdi
    lea main(%rip), %rsi
    xor %ebp,%ebp
    and $-16,%rsp
    call __saeos_dynamic_start@PLT
    ud2
.size _start,.-_start
.section .note.GNU-stack,"",@progbits
