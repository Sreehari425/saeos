bits 64
default rel

section .text

extern saeos_prepare_user_return
extern saeos_timer_interrupt_rust
extern saeos_reschedule_ipi_rust
extern saeos_page_fault_rust
extern saeos_exception_dispatch_rust
extern saeos_irq_dispatch_rust

; Swap GS between user (0) and kernel (PerCpu) if the interrupted frame came
; from Ring 3 (CS & 3 != 0). Argument is byte offset of saved CS from RSP.
%macro swapgs_if_user 1
    test byte [rsp + %1], 3
    jz %%no_swap
    swapgs
%%no_swap:
%endmacro

; Release the outgoing task's `on_cpu` flag (stored at PerCpu offset 24) once
; this CPU has switched onto the incoming task's stack. Clobbers r10.
%macro finish_task_switch 0
    mov r10, [gs:24]
    test r10, r10
    jz %%no_release
    mov qword [gs:24], 0
    mov byte [r10], 0
%%no_release:
%endmacro

; The selected task's mappings and FPU state are live. Call on its stack
; below the saved registers. Kernel frames can skip signal delivery.
%macro prepare_user_return 0
    test byte [rsp + 16 * 8], 3
    jz %%done
    mov rbx, rsp
    mov rdi, rsp
    and rsp, -16
    call saeos_prepare_user_return
    mov rsp, rbx
%%done:
%endmacro

; Common full-frame preemptive IRQ body (timer 0x20 and reschedule IPI 0xF0).
; Expects CS at [rsp + 8] on entry. Argument is the Rust handler symbol.
%macro preemptive_irq_entry 1
    swapgs_if_user 8
    push rax
    push rbx
    push rcx
    push rdx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    and rsp, -16
    cld
    call %1
    test rdx, rdx
    jnz saeos_restore_voluntary_from_irq
    mov rsp, rax
    finish_task_switch
    prepare_user_return
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rdx
    pop rcx
    pop rbx
    pop rax
    swapgs_if_user 8
    iretq
%endmacro

global saeos_timer_interrupt_entry
saeos_timer_interrupt_entry:
    preemptive_irq_entry saeos_timer_interrupt_rust

global saeos_reschedule_ipi_entry
saeos_reschedule_ipi_entry:
    preemptive_irq_entry saeos_reschedule_ipi_rust

saeos_restore_voluntary_from_irq:
    mov rsi, rax
    mov rax, [rsi + 64]
    btr rax, 9
    push rax
    popfq
    mov rsp, [rsi + 0]
    finish_task_switch
    mov rbx, [rsi + 16]
    mov rbp, [rsi + 24]
    mov r12, [rsi + 32]
    mov r13, [rsi + 40]
    mov r14, [rsi + 48]
    mov r15, [rsi + 56]
    mov r11, [rsi + 8]
    mov eax, 1
    jmp r11

; Start a task from a prepared kernel/user interrupt frame.
global saeos_start_interrupt_context
saeos_start_interrupt_context:
    mov rsp, rdi
    finish_task_switch
    prepare_user_return
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rdx
    pop rcx
    pop rbx
    pop rax
    swapgs_if_user 8
    iretq

; Page fault (#PF) entry. CPU pushed [err, rip, cs, rflags, rsp, ss].
global saeos_page_fault_entry
saeos_page_fault_entry:
    swapgs_if_user 16
    push rax
    push rbx
    push rcx
    push rdx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    mov rbx, rsp
%ifidn __OUTPUT_FORMAT__, elf64
    push qword [rsp + 16 * 8]
    push rbp
    mov rbp, rsp
%endif
    and rsp, -16
    cld
    call saeos_page_fault_rust
    mov rsp, rbx
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 8
    swapgs_if_user 8
    iretq

; Common entry for non-IST CPU exceptions (other than #PF).
; Stack on entry: [vec, err, rip, cs, rflags, rsp, ss] -> CS at [rsp + 24].
saeos_common_exception_entry:
    swapgs_if_user 24
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbp
    mov rdi, [rsp + 10 * 8]
    mov rsi, [rsp + 11 * 8]
    lea rdx, [rsp + 12 * 8]
    mov rbp, rsp
    and rsp, -16
    cld
    call saeos_exception_dispatch_rust
    mov rsp, rbp
    pop rbp
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    swapgs_if_user 8
    iretq

; Common entry for IST exceptions (#DF=8, NMI=2, #MC=18). These can arrive
; inside the tiny syscall/iretq window when CS is Ring 0 yet IA32_GS_BASE still
; holds the user GS, so check IA32_GS_BASE directly instead of CS.
saeos_ist_exception_entry:
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbp
    push r12
    xor r12d, r12d
    mov ecx, 0xc0000101
    rdmsr
    test edx, edx
    js .ist_gs_ok
    swapgs
    mov r12d, 1
.ist_gs_ok:
    mov rdi, [rsp + 11 * 8]
    mov rsi, [rsp + 12 * 8]
    lea rdx, [rsp + 13 * 8]
    mov rbp, rsp
    and rsp, -16
    cld
    call saeos_exception_dispatch_rust
    mov rsp, rbp
    test r12d, r12d
    jz .ist_no_swap_out
    swapgs
.ist_no_swap_out:
    pop r12
    pop rbp
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    iretq

; Common entry for hardware IRQs, MSI vectors, non-preemptive IPIs, spurious.
; Stack on entry: [vec, rip, cs, rflags, rsp, ss] -> CS at [rsp + 16].
saeos_common_irq_entry:
    swapgs_if_user 16
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbp
    mov rdi, [rsp + 10 * 8]
    mov rbp, rsp
    and rsp, -16
    cld
    call saeos_irq_dispatch_rust
    mov rsp, rbp
    pop rbp
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    add rsp, 8
    swapgs_if_user 8
    iretq

%macro exc_noerr 1
global saeos_exc_stub_%1
saeos_exc_stub_%1:
    push 0
    push %1
    jmp saeos_common_exception_entry
%endmacro

%macro exc_err 1
global saeos_exc_stub_%1
saeos_exc_stub_%1:
    push %1
    jmp saeos_common_exception_entry
%endmacro

%macro exc_ist_noerr 1
global saeos_exc_stub_%1
saeos_exc_stub_%1:
    push 0
    push %1
    jmp saeos_ist_exception_entry
%endmacro

%macro exc_ist_err 1
global saeos_exc_stub_%1
saeos_exc_stub_%1:
    push %1
    jmp saeos_ist_exception_entry
%endmacro

%macro irq_stub 1
global saeos_irq_stub_%1
saeos_irq_stub_%1:
    push %1
    jmp saeos_common_irq_entry
%endmacro

; CPU exception stubs (0..=30, excluding 14/#PF and reserved vectors).
exc_noerr 0
exc_noerr 1
exc_ist_noerr 2
exc_noerr 3
exc_noerr 4
exc_noerr 5
exc_noerr 6
exc_noerr 7
exc_ist_err 8
exc_noerr 9
exc_err 10
exc_err 11
exc_err 12
exc_err 13
exc_noerr 16
exc_err 17
exc_ist_noerr 18
exc_noerr 19
exc_noerr 20
exc_err 21
exc_noerr 28
exc_err 29
exc_err 30

; Legacy/fixed IRQ stubs (keyboard 0x21=33, serial 0x24=36) & IPI/spurious stubs.
irq_stub 33
irq_stub 36
irq_stub 241
irq_stub 254
irq_stub 255

; 32 dynamically allocated MSI vectors (0x40..=0x5F = 64..=95).
%assign i 64
%rep 32
    irq_stub i
%assign i i+1
%endrep

section .rodata
global saeos_msi_stub_table
saeos_msi_stub_table:
%assign i 64
%rep 32
    dq saeos_irq_stub_%+i
%assign i i+1
%endrep
