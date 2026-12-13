//! x86-64 C layout shared by the interpreter, audit modules and debugger.
use crate::RuntimeV3;

#[repr(C)]
#[derive(Default)]
pub struct LinkMap {
    pub addr: usize,
    pub name: usize,
    pub dynamic: usize,
    pub next: usize,
    pub prev: usize,
}
#[repr(C)]
#[derive(Default)]
pub struct Rendezvous {
    pub version: i32,
    pub map: usize,
    pub brk: usize,
    pub state: i32,
    pub base: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PhdrInfo {
    pub addr: usize,
    pub name: usize,
    pub headers: usize,
    pub count: u16,
    pub adds: u64,
    pub subs: u64,
    pub module: usize,
    pub data: usize,
}
pub type IteratorFn = extern "C" fn(*mut PhdrInfo, usize, usize) -> i32;
#[repr(C)]
pub struct RuntimeV4 {
    pub prefix: RuntimeV3,
    pub address: extern "C" fn(usize, *mut usize, *mut usize, i32) -> i32,
    pub info: extern "C" fn(usize, i32, *mut usize, *mut u8) -> i32,
    pub iterate: extern "C" fn(IteratorFn, usize) -> i32,
    pub preinit: extern "C" fn(),
}
pub const BIND_TO: u32 = 1;
pub const BIND_FROM: u32 = 2;
pub const DLSYM: u32 = 8;
pub const ALT: u32 = 16;
pub const CONSISTENT: i32 = 0;
pub const ADD: i32 = 1;
pub const DELETE: i32 = 2;
const _: () = {
    assert!(size_of::<LinkMap>() == 40 && core::mem::offset_of!(LinkMap, dynamic) == 16);
    assert!(size_of::<Rendezvous>() == 40 && core::mem::offset_of!(Rendezvous, state) == 24);
    assert!(size_of::<PhdrInfo>() == 64 && core::mem::offset_of!(PhdrInfo, adds) == 32);
    assert!(align_of::<LinkMap>() == 8 && align_of::<PhdrInfo>() == 8);
};
