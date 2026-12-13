.section .data.__dso_handle,"aw",@progbits
.globl __dso_handle
.hidden __dso_handle
.type __dso_handle,@object
.p2align 3
__dso_handle:
    .quad __dso_handle
.size __dso_handle, .-__dso_handle
.section .note.GNU-stack,"",@progbits
