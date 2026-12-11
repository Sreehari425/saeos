//! System V x86-64 nonlocal jumps for C callers.

#![allow(clippy::missing_safety_doc)]

use core::arch::naked_asm;
use core::ffi::{c_int, c_ulong};
use saeos_c_api_macros::c_api;

#[c_api(header = "setjmp.h")]
#[unsafe(naked)]
pub unsafe extern "C" fn setjmp(_buffer: *mut c_ulong) -> c_int {
    naked_asm!(
        "mov [rdi], rbx",
        "mov [rdi + 8], rbp",
        "mov [rdi + 16], r12",
        "mov [rdi + 24], r13",
        "mov [rdi + 32], r14",
        "mov [rdi + 40], r15",
        "lea rax, [rsp + 8]",
        "mov [rdi + 48], rax",
        "mov rax, [rsp]",
        "mov [rdi + 56], rax",
        "stmxcsr [rdi + 64]",
        "fnstcw [rdi + 68]",
        "xor eax, eax",
        "ret",
    );
}

#[c_api(header = "setjmp.h")]
#[unsafe(naked)]
pub unsafe extern "C" fn _setjmp(_buffer: *mut c_ulong) -> c_int {
    naked_asm!("jmp {}", sym setjmp);
}

#[c_api(header = "setjmp.h")]
#[unsafe(naked)]
pub unsafe extern "C" fn longjmp(_buffer: *mut c_ulong, _value: c_int) -> ! {
    naked_asm!(
        "mov eax, esi",
        "test eax, eax",
        "jnz 2f",
        "inc eax",
        "2:",
        "mov rbx, [rdi]",
        "mov rbp, [rdi + 8]",
        "mov r12, [rdi + 16]",
        "mov r13, [rdi + 24]",
        "mov r14, [rdi + 32]",
        "mov r15, [rdi + 40]",
        "ldmxcsr [rdi + 64]",
        "fldcw [rdi + 68]",
        "mov rsp, [rdi + 48]",
        "jmp [rdi + 56]",
    );
}

#[c_api(header = "setjmp.h")]
#[unsafe(naked)]
pub unsafe extern "C" fn _longjmp(_buffer: *mut c_ulong, _value: c_int) -> ! {
    naked_asm!("jmp {}", sym longjmp);
}
