; Relocatable x86_64 Application Processor (AP) Startup Trampoline
;
; Assembled as a flat binary (`nasm -f bin`) and copied at runtime to a
; 4 KiB-aligned physical page below 0xA0000 (`trampoline_phys = vector << 12`).
; The BSP populates the mailbox at offset 0xF00 in that same page before
; sending INIT-SIPI-SIPI.
;
; Mailbox layout (within the 4 KiB trampoline page):
;   +0xF00 (u64): bootstrap_cr3  (< 4 GiB temporary PML4 physical address)
;   +0xF08 (u64): stack_top      (64-bit higher-half AP boot stack top)
;   +0xF10 (u64): entry_64       (64-bit higher-half `extern "sysv64" fn(u64) -> !`)
;   +0xF18 (u64): percpu_ptr     (64-bit higher-half `&'static PerCpu`)

org 0

MAILBOX_CR3    equ 0xF00
MAILBOX_STACK  equ 0xF08
MAILBOX_ENTRY  equ 0xF10
MAILBOX_PERCPU equ 0xF18

bits 16
ap_trampoline_start:
    cli
    cld

    ; Point data and stack segments at our SIPI code segment so local labels
    ; resolve relative to this 4 KiB page.
    mov ax, cs
    mov ds, ax
    mov es, ax
    mov ss, ax

    ; Compute the 32-bit physical base address of this page: ebx = CS << 4.
    xor ebx, ebx
    mov bx, cs
    shl ebx, 4

    ; Patch GDT descriptor base (ebx + gdt_start).
    mov eax, ebx
    add eax, gdt_start
    mov [gdt_ptr + 2], eax

    ; Patch 32-bit protected-mode far jump offset (ebx + ap_entry_32).
    mov eax, ebx
    add eax, ap_entry_32
    mov [pm32_far_ptr], eax

    ; Patch 64-bit long-mode far jump offset (ebx + ap_entry_64).
    mov eax, ebx
    add eax, ap_entry_64
    mov [lm64_far_ptr], eax

    ; Load temporary flat GDT and enter 32-bit Protected Mode (CR0.PE = 1).
    lgdt [gdt_ptr]
    mov eax, cr0
    or eax, 1
    mov cr0, eax

    ; Far jump to 32-bit code segment (selector 0x08).
    jmp dword far [pm32_far_ptr]

align 16
bits 32
ap_entry_32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax

    ; Enable PAE (CR4.PAE = bit 5).
    mov eax, cr4
    or eax, (1 << 5)
    mov cr4, eax

    ; Load temporary < 4 GiB bootstrap PML4 physical address.
    mov eax, [ebx + MAILBOX_CR3]
    mov cr3, eax

    ; Enable Long Mode (EFER.LME = bit 8) and No-Execute (EFER.NXE = bit 11).
    ; NXE must be enabled before CR0.PG because SaeOS page tables use bit 63.
    mov ecx, 0xC0000080
    rdmsr
    or eax, (1 << 8) | (1 << 11)
    wrmsr

    ; Enable Paging (CR0.PG = bit 31) and Write Protect (CR0.WP = bit 16).
    mov eax, cr0
    or eax, (1 << 31) | (1 << 16)
    mov cr0, eax

    ; Far jump to 64-bit long-mode code segment (selector 0x18).
    jmp dword far [ebx + lm64_far_ptr]

align 16
bits 64
ap_entry_64:
    ; Ensure upper 32 bits of rbx are zero.
    mov ebx, ebx

    mov ax, 0x10
    mov ss, ax
    xor eax, eax
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax

    ; Load 64-bit kernel stack top and establish System V ABI entry alignment
    ; (16-byte aligned before simulated `call` pushing a 0 return address).
    mov rsp, [rbx + MAILBOX_STACK]
    and rsp, -16
    push 0

    ; Pass PerCpu pointer in rdi (`extern "sysv64" fn(percpu_ptr: u64) -> !`).
    mov rdi, [rbx + MAILBOX_PERCPU]
    mov rax, [rbx + MAILBOX_ENTRY]
    jmp rax

align 8
gdt_start:
    dq 0x0000000000000000 ; 0x00: null descriptor
    dq 0x00CF9A000000FFFF ; 0x08: 32-bit flat code (Ring 0)
    dq 0x00CF92000000FFFF ; 0x10: flat data (Ring 0)
    dq 0x00209A0000000000 ; 0x18: 64-bit long-mode code (Ring 0)
gdt_end:

gdt_ptr:
    dw gdt_end - gdt_start - 1
    dd 0                  ; patched at runtime to ebx + gdt_start

pm32_far_ptr:
    dd 0                  ; patched at runtime to ebx + ap_entry_32
    dw 0x08

lm64_far_ptr:
    dd 0                  ; patched at runtime to ebx + ap_entry_64
    dw 0x18
