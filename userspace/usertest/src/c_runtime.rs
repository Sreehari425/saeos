//! Exercise C exports from a Rust executable using the Rust startup ABI.
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicUsize, Ordering};

unsafe extern "C" {
    fn pthread_mutex_init(p: *mut usize, attr: *const c_void) -> c_int;
    fn pthread_mutex_lock(p: *mut usize) -> c_int;
    fn pthread_mutex_unlock(p: *mut usize) -> c_int;
    fn pthread_mutex_destroy(p: *mut usize) -> c_int;
    fn pthread_cond_signal(p: *mut usize) -> c_int;
    fn pthread_cond_destroy(p: *mut usize) -> c_int;
    fn pthread_rwlock_rdlock(p: *mut usize) -> c_int;
    fn pthread_rwlock_unlock(p: *mut usize) -> c_int;
    fn pthread_rwlock_destroy(p: *mut usize) -> c_int;
    fn pthread_create(
        p: *mut usize,
        attr: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(id: usize, out: *mut *mut c_void) -> c_int;
    fn pthread_key_create(p: *mut u32, d: Option<extern "C" fn(*mut c_void)>) -> c_int;
    fn pthread_setspecific(key: u32, value: *const c_void) -> c_int;
    fn pthread_key_delete(key: u32) -> c_int;
    fn getaddrinfo(
        node: *const c_char,
        service: *const c_char,
        hints: *const c_void,
        out: *mut *mut c_void,
    ) -> c_int;
    fn freeaddrinfo(p: *mut c_void);
    fn getenv(name: *const c_char) -> *const c_char;
    fn putenv(entry: *mut c_char) -> c_int;
    fn malloc(size: usize) -> *mut u8;
    fn free(pointer: *mut u8);
    fn atexit(callback: extern "C" fn()) -> c_int;
    fn fputs(text: *const c_char, file: *mut c_void) -> c_int;
    static mut stdout: *mut c_void;
}

static EXITS: AtomicUsize = AtomicUsize::new(0);
static DESTRUCTORS: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn thread_destructor(value: *mut c_void) {
    if value as usize == 42 {
        DESTRUCTORS.fetch_add(1, Ordering::SeqCst);
    }
}

struct DropProbe;
impl Drop for DropProbe {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

extern "C" fn first() {
    if EXITS.load(Ordering::SeqCst) != 1 {
        libsaeos::raw::exit_now(99);
    }
    // This lacks a newline: normal Rust exit must flush C stdio after handlers.
    unsafe { fputs(c"usertest: C exit handlers PASS".as_ptr(), stdout) };
}

extern "C" fn second() {
    EXITS.fetch_add(1, Ordering::SeqCst);
}

pub fn run() -> i32 {
    if !unsafe { allocation_failures() } {
        return 97;
    }
    libsaeos::println!("usertest: allocation failure rollback PASS");
    unsafe {
        let path = getenv(c"PATH".as_ptr());
        if path.is_null() || *path == 0 {
            return 91;
        }
        // putenv retains its caller's storage, so keep it alive through exit.
        static mut VARIABLE: [u8; 24] = *b"SAEOS_C_RUNTIME=working\0";
        if putenv((&raw mut VARIABLE).cast()) != 0 {
            return 92;
        }
        let value = getenv(c"SAEOS_C_RUNTIME".as_ptr());
        if value.is_null() || core::slice::from_raw_parts(value.cast::<u8>(), 8) != b"working\0" {
            return 93;
        }
        let pointer = malloc(64);
        if pointer.is_null() || pointer as usize % 16 != 0 {
            return 94;
        }
        pointer.cast::<u8>().write(42);
        free(pointer);
        if atexit(first) != 0 || atexit(second) != 0 {
            return 95;
        }
    }
    let mut key = 0;
    if unsafe { pthread_key_create(&mut key, Some(thread_destructor)) } != 0 {
        return 98;
    }
    let child = libsaeos::thread::spawn(move || unsafe {
        let p = malloc(32);
        if p.is_null() {
            return false;
        }
        free(p);
        pthread_setspecific(key, 42usize as *const c_void) == 0
    });
    if !child.is_ok_and(|thread| thread.join())
        || DESTRUCTORS.load(Ordering::SeqCst) != 1
        || unsafe { pthread_key_delete(key) } != 0
    {
        return 96;
    }
    libsaeos::println!("usertest: C runtime PASS");
    0
}

extern "C" fn identity(arg: *mut c_void) -> *mut c_void {
    arg
}

unsafe fn allocation_failures() -> bool {
    use libsaeos::test_hooks as fault;
    macro_rules! check {
        ($condition:expr) => {
            if !$condition {
                fault::clear();
                libsaeos::println!("allocation rollback check failed at line {}", line!());
                return false;
            }
        };
    }
    unsafe {
        let mut key = 0;
        fault::fail_allocation_after(0);
        check!(pthread_key_create(&mut key, None) == 12);
        check!(pthread_key_create(&mut key, None) == 0);
        fault::fail_allocation_after(0);
        check!(pthread_setspecific(key, 1usize as *const c_void) == 12);
        check!(pthread_setspecific(key, 1usize as *const c_void) == 0);
        check!(pthread_key_delete(key) == 0);
        // Prune deleted-key storage before snapshots.
        check!(pthread_key_create(&mut key, None) == 0);
        check!(pthread_setspecific(key, core::ptr::null()) == 0);
        check!(pthread_key_delete(key) == 0);
        let mut mutex = 0usize;
        let before = fault::resources();
        fault::fail_allocation_after(0);
        check!(pthread_mutex_init(&mut mutex, core::ptr::null()) == 12 && mutex == 0);
        fault::fail_allocation_after(0);
        check!(pthread_mutex_lock(&mut mutex) == 12 && mutex == 0);
        check!(pthread_mutex_lock(&mut mutex) == 0);
        check!(pthread_mutex_unlock(&mut mutex) == 0);
        check!(pthread_mutex_destroy(&mut mutex) == 0);
        let mut cond = 0usize;
        fault::fail_allocation_after(0);
        check!(pthread_cond_signal(&mut cond) == 12 && cond == 0);
        check!(pthread_cond_signal(&mut cond) == 0);
        check!(pthread_cond_destroy(&mut cond) == 0);
        let mut rw = 0usize;
        fault::fail_allocation_after(0);
        check!(pthread_rwlock_rdlock(&mut rw) == 12 && rw == 0);
        check!(pthread_rwlock_rdlock(&mut rw) == 0);
        check!(pthread_rwlock_unlock(&mut rw) == 0);
        check!(pthread_rwlock_destroy(&mut rw) == 0);
        for fail in 0..2 {
            let mut address = 1usize as *mut c_void;
            fault::fail_allocation_after(fail);
            check!(
                getaddrinfo(
                    c"127.0.0.1".as_ptr(),
                    c"443".as_ptr(),
                    core::ptr::null(),
                    &mut address
                ) == -10
            );
            check!(address.is_null() && fault::resources() == before);
        }
        let mut address = core::ptr::null_mut();
        fault::fail_allocation_after(0);
        check!(
            getaddrinfo(
                c"test.invalid".as_ptr(),
                c"443".as_ptr(),
                core::ptr::null(),
                &mut address
            ) == -10
        );
        check!(address.is_null() && fault::resources() == before);
        let mut address = core::ptr::null_mut();
        check!(
            getaddrinfo(
                c"127.0.0.1".as_ptr(),
                c"443".as_ptr(),
                core::ptr::null(),
                &mut address
            ) == 0
        );
        freeaddrinfo(address);
        check!(fault::resources() == before);
        // First create must roll back a failed registry reserve as well.
        let mut tid = 0;
        fault::fail_allocation_after(0);
        check!(
            pthread_create(&mut tid, core::ptr::null(), identity, core::ptr::null_mut()) == 12
                && tid == 0
        );
        check!(pthread_create(&mut tid, core::ptr::null(), identity, core::ptr::null_mut()) == 0);
        check!(pthread_join(tid, core::ptr::null_mut()) == 0);
        let before = fault::resources();
        for _ in 0..64 {
            for fail in 0..2 {
                fault::fail_allocation_after(fail);
                check!(
                    pthread_create(&mut tid, core::ptr::null(), identity, core::ptr::null_mut())
                        == 12
                );
                check!(fault::resources() == before);
            }
            // Stack mmap, guard mprotect, TLS mmap, and clone failure.
            for stage in 1..=4 {
                fault::fail_thread_stage(stage);
                check!(
                    pthread_create(&mut tid, core::ptr::null(), identity, core::ptr::null_mut())
                        == 12
                );
                check!(fault::resources() == before);
            }
        }
        check!(
            pthread_create(
                &mut tid,
                core::ptr::null(),
                identity,
                77usize as *mut c_void
            ) == 0
        );
        let mut value = core::ptr::null_mut();
        check!(pthread_join(tid, &mut value) == 0 && value as usize == 77);
        check!(fault::resources() == before);
        // Rust closures may own resources even though C launch closures do not.
        // Every failed launch must drop that ownership exactly once.
        for failure in 0..3 {
            let probe = DropProbe;
            if failure < 2 {
                fault::fail_allocation_after(failure);
            } else {
                fault::fail_thread_stage(4);
            }
            let result = libsaeos::thread::spawn(move || {
                drop(probe);
                7usize
            });
            check!(result.is_err());
            check!(DROPPED.load(Ordering::SeqCst) == failure + 1);
            check!(fault::resources() == before);
        }
    }
    true
}
