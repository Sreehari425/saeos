//! Classic x86-64 PLT. At entry, rsp points to [object ID, PLT index, return PC].
//! SaeOS enables x87/SSE and saves exactly the FXSAVE64 state across switches.
use super::*;
use object::{Object, Rela};

global_asm!(
    r#"
.hidden saeos_resolve
.hidden saeos_trampoline
.type saeos_trampoline,@function
saeos_trampoline:
    push rax
    push rdi
    push rsi
    push rdx
    push rcx
    push r8
    push r9
    push r10
    push r11
    sub rsp,512
    fxsave64 [rsp]
    mov rdi,[rsp+584]
    mov rsi,[rsp+592]
    call saeos_resolve
    mov [rsp+592],rax
    fxrstor64 [rsp]
    add rsp,512
    pop r11
    pop r10
    pop r9
    pop r8
    pop rcx
    pop rdx
    pop rsi
    pop rdi
    pop rax
    add rsp,16
    jmp qword ptr [rsp-8]
.size saeos_trampoline,.-saeos_trampoline
"#
);
unsafe extern "C" {
    fn saeos_trampoline();
}

#[unsafe(no_mangle)]
extern "C" fn saeos_resolve(id: usize, index: usize) -> usize {
    let mut guard = Guard::lock();
    let _target = namespace::handle(&mut guard, id);
    let state = guard.state();
    let start = state.debug.time();
    state.debug.entries += 1;
    let addr = state.resolve_plt(id, index).unwrap_or_else(|e| fatal(&e));
    state.debug.resolver_ns += state.debug.time().saturating_sub(start);
    addr
}

#[derive(Clone, Copy)]
pub struct Slot {
    pub rela: Rela,
    pub bound: Option<usize>,
}

pub fn install(obj: &Object, entries: &[Rela]) -> Result<Vec<Slot>> {
    const BAD: &str = "invalid lazy PLT layout";
    let got = obj.tag(3);
    let size = (entries.len() + 3) * 8;
    let base = obj.base.checked_add(got).ok_or(BAD)?;
    if got == 0
        || !base.is_multiple_of(8)
        || !obj.contains(base, size, 2)
        || obj.overlaps_relro(got, size)?
    {
        return Err(BAD.into());
    }
    let mut slots = Vec::with_capacity(entries.len());
    // Validate before changing any GOT word. The initial slot points just
    // past its indirect jump, to push imm32; jmp PLT0.
    let words = obj.table::<usize>(got, size)?;
    for (i, &r) in entries.iter().enumerate() {
        if r.info as u32 != 7 || r.info >> 32 == 0 || r.addend != 0 || r.offset != got + (i + 3) * 8
        {
            return Err(BAD.into());
        }
        let sym = obj.symbol(r.info >> 32)?;
        obj.text(sym.name as usize)?;
        if !matches!(sym.info & 15, 0 | 2) {
            return Err("unsupported PLT symbol type".into());
        }
        let stub = words[i + 3];
        let start = stub.checked_sub(6).ok_or(BAD)?;
        let code = obj.table::<u8>(start, 16)?;
        if !obj.contains(obj.base + start, 16, 1) || !ldso::valid_stub(code, stub, r.offset, i) {
            return Err(BAD.into());
        }
        let plt0 = stub - 6 - 16 * (i + 1);
        let head = obj.table::<u8>(plt0, 12)?;
        if !obj.contains(obj.base + plt0, 12, 1) || !ldso::valid_plt0(head, plt0, got) {
            return Err(BAD.into());
        }
        slots.push(Slot {
            rela: r,
            bound: None,
        });
    }
    // The object is private to the loader until link completes.
    unsafe {
        let p = base as *mut usize;
        p.add(1).write(obj.id);
        p.add(2).write(saeos_trampoline as *const () as usize);
        for i in 0..entries.len() {
            let slot = p.add(i + 3);
            slot.write(obj.base + slot.read());
        }
    }
    Ok(slots)
}
