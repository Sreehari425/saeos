//! Descriptor-backed C streams. EOF and I/O errors are sticky per stream.

#![allow(clippy::missing_safety_doc)]

use crate::c::{c_bytes, close, free, malloc, open_mode, read, write};
use crate::c_fs::lseek;
use crate::c_types::{_IOFBF, _IOLBF, _IONBF, BUFSIZ, EOF, off_t};
use crate::errno::{Errno, errno, set_errno};
use crate::sync::{Mutex, MutexGuard, RawMutex};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_void};
use core::sync::atomic::{AtomicU32, Ordering};
use core::{ptr, slice};
use saeos_c_api_macros::c_api;

const BUFFER_SIZE: usize = BUFSIZ;
const FULL: c_int = _IOFBF;
const LINE: c_int = _IOLBF;
const NONE: c_int = _IONBF;

#[derive(PartialEq, Eq)]
enum Direction {
    Idle,
    Read,
    Write,
}

struct Buffer {
    fd: c_int,
    child: c_int,
    readable: bool,
    writable: bool,
    eof: bool,
    error: bool,
    direction: Direction,
    mode: c_int,
    start: usize,
    end: usize,
    pushed: Option<u8>,
    storage: [u8; BUFFER_SIZE],
    external: Option<(*mut u8, usize)>,
}

unsafe impl Send for Buffer {}

impl Buffer {
    const fn new(fd: c_int, readable: bool, writable: bool, mode: c_int) -> Self {
        Self {
            fd,
            child: 0,
            readable,
            writable,
            eof: false,
            error: false,
            direction: Direction::Idle,
            mode,
            start: 0,
            end: 0,
            pushed: None,
            storage: [0; BUFFER_SIZE],
            external: None,
        }
    }

    fn capacity(&self) -> usize {
        if self.mode == NONE {
            1
        } else {
            self.external.map_or(BUFFER_SIZE, |(_, size)| size)
        }
    }

    fn data(&mut self) -> &mut [u8] {
        match self.external {
            Some((address, size)) => unsafe { slice::from_raw_parts_mut(address, size) },
            None => &mut self.storage,
        }
    }

    fn flush(&mut self) -> bool {
        match self.direction {
            Direction::Write => {
                let fd = self.fd;
                while self.start < self.end {
                    let offset = self.start;
                    let count = self.end - offset;
                    let result =
                        unsafe { write(fd, self.data().as_ptr().add(offset).cast(), count) };
                    if result <= 0 {
                        if result == 0 {
                            set_errno(Errno::EIO);
                        }
                        self.error = true;
                        if self.start != 0 {
                            let end = self.end;
                            self.data().copy_within(offset..end, 0);
                            self.start = 0;
                            self.end = count;
                        }
                        return false;
                    }
                    self.start += result as usize;
                }
            }
            Direction::Read => {
                let unread = self.end - self.start + usize::from(self.pushed.is_some());
                if unread != 0 && lseek(self.fd, -(unread as c_long), 1) < 0 {
                    self.error = true;
                    return false;
                }
            }
            Direction::Idle => {}
        }
        self.start = 0;
        self.end = 0;
        self.pushed = None;
        self.direction = Direction::Idle;
        true
    }

    fn change_direction(&mut self, direction: Direction) -> bool {
        if self.direction != direction && !self.flush() {
            return false;
        }
        self.direction = direction;
        true
    }

    fn read(&mut self, mut output: &mut [u8]) -> usize {
        if !self.readable {
            set_errno(Errno::EBADF);
            self.error = true;
            return 0;
        }
        if !self.change_direction(Direction::Read) {
            return 0;
        }
        let size = output.len();
        if let Some(byte) = self.pushed.take() {
            output[0] = byte;
            output = &mut output[1..];
        }
        while !output.is_empty() {
            if self.start == self.end {
                if self.eof {
                    break;
                }
                let result = if self.mode == NONE || output.len() >= self.capacity() {
                    unsafe { read(self.fd, output.as_mut_ptr().cast(), output.len()) }
                } else {
                    let fd = self.fd;
                    let size = self.capacity();
                    let result = unsafe { read(fd, self.data().as_mut_ptr().cast(), size) };
                    if result > 0 {
                        self.start = 0;
                        self.end = result as usize;
                        continue;
                    }
                    result
                };
                if result <= 0 {
                    self.eof |= result == 0;
                    self.error |= result < 0;
                    break;
                }
                output = &mut output[result as usize..];
            } else {
                let start = self.start;
                let count = output.len().min(self.end - start);
                output[..count].copy_from_slice(&self.data()[start..start + count]);
                self.start += count;
                output = &mut output[count..];
            }
        }
        size - output.len()
    }

    fn write(&mut self, mut input: &[u8]) -> usize {
        if !self.writable {
            set_errno(Errno::EBADF);
            self.error = true;
            return 0;
        }
        if !self.change_direction(Direction::Write) {
            return 0;
        }
        let size = input.len();
        while !input.is_empty() {
            if self.mode == NONE {
                let result = unsafe { write(self.fd, input.as_ptr().cast(), input.len()) };
                if result <= 0 {
                    if result == 0 {
                        set_errno(Errno::EIO);
                    }
                    self.error = true;
                    break;
                }
                input = &input[result as usize..];
                continue;
            }
            let end = self.end;
            let mut count = input.len().min(self.capacity() - end);
            let newline = self.mode == LINE && input[..count].contains(&b'\n');
            if newline {
                count = input[..count]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .unwrap()
                    + 1;
            }
            self.data()[end..end + count].copy_from_slice(&input[..count]);
            self.end += count;
            if (newline || self.end == self.capacity()) && !self.change_direction_after_flush() {
                break;
            }
            input = &input[count..];
        }
        size - input.len()
    }

    fn change_direction_after_flush(&mut self) -> bool {
        if !self.flush() {
            return false;
        }
        self.direction = Direction::Write;
        true
    }

    fn tell(&self) -> c_long {
        let offset = lseek(self.fd, 0, 1);
        if offset < 0 {
            return offset;
        }
        let adjustment = match self.direction {
            Direction::Idle => 0,
            Direction::Read => {
                -((self.end - self.start + usize::from(self.pushed.is_some())) as c_long)
            }
            Direction::Write => (self.end - self.start) as c_long,
        };
        offset + adjustment
    }
}

#[c_api(header = "stdio.h", name = "FILE", opaque, struct_tag = "__saeos_file")]
pub struct File {
    buffer: Mutex<Buffer>,
    gate: RawMutex,
    owner: AtomicU32,
    depth: AtomicU32,
}

impl File {
    const fn new(buffer: Buffer) -> Self {
        Self {
            buffer: Mutex::new(buffer),
            gate: RawMutex::new(),
            owner: AtomicU32::new(0),
            depth: AtomicU32::new(0),
        }
    }

    fn acquire(&self) {
        let tid = crate::raw::gettid() as u32;
        if self.owner.load(Ordering::Relaxed) != tid {
            self.gate.lock();
            self.owner.store(tid, Ordering::Relaxed);
        }
        self.depth.fetch_add(1, Ordering::Relaxed);
    }

    fn release(&self) {
        if self.depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.owner.store(0, Ordering::Relaxed);
            self.gate.unlock();
        }
    }

    fn lock(&self) -> StreamGuard<'_> {
        self.acquire();
        StreamGuard {
            buffer: Some(self.buffer.lock()),
            file: self,
        }
    }
}

struct StreamGuard<'a> {
    buffer: Option<MutexGuard<'a, Buffer>>,
    file: &'a File,
}

impl core::ops::Deref for StreamGuard<'_> {
    type Target = Buffer;

    fn deref(&self) -> &Buffer {
        self.buffer.as_deref().unwrap()
    }
}

impl core::ops::DerefMut for StreamGuard<'_> {
    fn deref_mut(&mut self) -> &mut Buffer {
        self.buffer.as_deref_mut().unwrap()
    }
}

impl Drop for StreamGuard<'_> {
    fn drop(&mut self) {
        drop(self.buffer.take());
        self.file.release();
    }
}

static STDIN: File = File::new(Buffer::new(0, true, false, FULL));
static STDOUT: File = File::new(Buffer::new(1, false, true, LINE));
static STDERR: File = File::new(Buffer::new(2, false, true, NONE));

#[c_api(header = "stdio.h")]
pub static mut stdin: *mut File = (&raw const STDIN).cast_mut();
#[c_api(header = "stdio.h")]
pub static mut stdout: *mut File = (&raw const STDOUT).cast_mut();
#[c_api(header = "stdio.h")]
pub static mut stderr: *mut File = (&raw const STDERR).cast_mut();

// A stream stays in this list until fclose acquires the registry lock.
static STREAMS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn mode_flags(mode: &[u8]) -> Option<c_int> {
    let mut flags = match *mode.first()? {
        b'r' => 0,
        b'w' => 0o1101,
        b'a' => 0o2101,
        _ => return None,
    };
    for &flag in &mode[1..] {
        match flag {
            b'+' => flags = (flags & !3) | 2,
            b'b' | b't' => {}
            b'e' => flags |= 0o2000000,
            b'x' => flags |= 0o200,
            _ => return None,
        }
    }
    Some(flags)
}

fn new_stream(fd: c_int, flags: c_int) -> *mut File {
    let mut list = STREAMS.lock();
    if list.try_reserve(1).is_err() {
        set_errno(Errno::ENOMEM);
        return ptr::null_mut();
    }
    let pointer = malloc(size_of::<File>()).cast::<File>();
    if !pointer.is_null() {
        unsafe {
            pointer.write(File::new(Buffer::new(
                fd,
                flags & 3 != 1,
                flags & 3 != 0,
                FULL,
            )));
        }
        list.push(pointer.addr());
        // The registry reconstructs a raw pointer when flushing at exit.
        pointer.expose_provenance();
    }
    pointer
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut File {
    let Some(flags) = mode_flags(unsafe { c_bytes(mode) }) else {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    };
    let fd = unsafe { open_mode(path, flags, 0o666) };
    if fd < 0 {
        return ptr::null_mut();
    }
    let pointer = new_stream(fd, flags);
    if pointer.is_null() {
        close(fd);
    }
    pointer
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fdopen(fd: c_int, mode: *const c_char) -> *mut File {
    let Some(flags) = mode_flags(unsafe { c_bytes(mode) }) else {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    };
    let status = crate::c_fs::descriptor_flags(fd);
    if status < 0 {
        return ptr::null_mut();
    }
    if (flags & 3 != 1 && status & 3 == 1) || (flags & 3 != 0 && status & 3 == 0) {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    }
    if flags & 0o2000 != 0 && !crate::c_fs::set_append(fd, status) {
        return ptr::null_mut();
    }
    new_stream(fd, flags)
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fflush(stream: *mut File) -> c_int {
    if !stream.is_null() {
        return if unsafe { &*stream }.lock().flush() {
            0
        } else {
            EOF
        };
    }
    let streams = STREAMS.lock();
    let mut ok = true;
    for pointer in [&STDOUT, &STDERR].into_iter().chain(
        streams
            .iter()
            .map(|&address| unsafe { &*ptr::with_exposed_provenance::<File>(address) }),
    ) {
        let mut buffer = pointer.buffer.lock();
        if buffer.direction == Direction::Write {
            ok &= buffer.flush();
        }
    }
    if ok { 0 } else { EOF }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fclose(stream: *mut File) -> c_int {
    let mut buffer = unsafe { &*stream }.lock();
    let mut streams = STREAMS.lock();
    let flushed = buffer.direction != Direction::Write || buffer.flush();
    let saved_error = errno();
    let closed = close(buffer.fd) == 0;
    buffer.fd = -1;
    drop(buffer);
    if let Some(index) = streams.iter().position(|&address| address == stream.addr()) {
        streams.swap_remove(index);
        unsafe { free(stream.cast()) };
    }
    if !flushed {
        set_errno(saved_error);
    }
    if flushed && closed { 0 } else { EOF }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fileno(stream: *mut File) -> c_int {
    unsafe { &*stream }.lock().fd
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn feof(stream: *mut File) -> c_int {
    unsafe { &*stream }.lock().eof.into()
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn ferror(stream: *mut File) -> c_int {
    unsafe { &*stream }.lock().error.into()
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn clearerr(stream: *mut File) {
    let mut buffer = unsafe { &*stream }.lock();
    buffer.eof = false;
    buffer.error = false;
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fread(
    output: *mut c_void,
    size: usize,
    count: usize,
    stream: *mut File,
) -> usize {
    let Some(bytes) = size
        .checked_mul(count)
        .filter(|&length| length <= isize::MAX as usize)
    else {
        unsafe { &*stream }.lock().error = true;
        set_errno(Errno::EINVAL);
        return 0;
    };
    if bytes == 0 {
        return 0;
    }
    let mut buffer = unsafe { &*stream }.lock();
    // C input buffers may be uninitialized. Read through initialized chunks.
    let mut chunk = [0; BUFFER_SIZE];
    let mut filled = 0;
    while filled < bytes {
        let length = (bytes - filled).min(chunk.len());
        let got = buffer.read(&mut chunk[..length]);
        unsafe { ptr::copy_nonoverlapping(chunk.as_ptr(), output.cast::<u8>().add(filled), got) };
        filled += got;
        if got != length {
            break;
        }
    }
    filled / size
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fwrite(
    input: *const c_void,
    size: usize,
    count: usize,
    stream: *mut File,
) -> usize {
    let Some(bytes) = size
        .checked_mul(count)
        .filter(|&length| length <= isize::MAX as usize)
    else {
        unsafe { &*stream }.lock().error = true;
        set_errno(Errno::EINVAL);
        return 0;
    };
    if bytes == 0 {
        return 0;
    }
    unsafe { &*stream }
        .lock()
        .write(unsafe { slice::from_raw_parts(input.cast(), bytes) })
        / size
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fseeko(stream: *mut File, offset: off_t, whence: c_int) -> c_int {
    let mut buffer = unsafe { &*stream }.lock();
    if !buffer.flush() || lseek(buffer.fd, offset, whence) < 0 {
        return -1;
    }
    buffer.eof = false;
    0
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fseek(stream: *mut File, offset: c_long, whence: c_int) -> c_int {
    unsafe { fseeko(stream, offset, whence) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn ftello(stream: *mut File) -> off_t {
    unsafe { &*stream }.lock().tell()
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn ftell(stream: *mut File) -> c_long {
    unsafe { ftello(stream) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn rewind(stream: *mut File) {
    unsafe { fseeko(stream, 0, 0) };
    unsafe { clearerr(stream) };
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fgetc(stream: *mut File) -> c_int {
    let mut byte = [0];
    if unsafe { &*stream }.lock().read(&mut byte) == 1 {
        byte[0].into()
    } else {
        EOF
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn getc(stream: *mut File) -> c_int {
    unsafe { fgetc(stream) }
}

#[c_api(header = "stdio.h")]
pub extern "C" fn getchar() -> c_int {
    unsafe { fgetc(stdin) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn ungetc(byte: c_int, stream: *mut File) -> c_int {
    let mut buffer = unsafe { &*stream }.lock();
    if byte == EOF || buffer.pushed.is_some() || !buffer.change_direction(Direction::Read) {
        return EOF;
    }
    buffer.eof = false;
    buffer.pushed = Some(byte as u8);
    c_int::from(byte as u8)
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fgets(output: *mut c_char, size: c_int, stream: *mut File) -> *mut c_char {
    if size <= 0 {
        return ptr::null_mut();
    }
    let mut buffer = unsafe { &*stream }.lock();
    let mut count = 0;
    for index in 0..size as usize - 1 {
        let mut byte = [0];
        if buffer.read(&mut byte) == 0 {
            if count == 0 || buffer.error {
                return ptr::null_mut();
            }
            break;
        }
        unsafe { output.add(index).write(byte[0] as c_char) };
        count += 1;
        if byte[0] == b'\n' {
            break;
        }
    }
    unsafe { output.add(count).write(0) };
    output
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fputc(byte: c_int, stream: *mut File) -> c_int {
    if unsafe { &*stream }.lock().write(&[byte as u8]) == 1 {
        c_int::from(byte as u8)
    } else {
        EOF
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn putc(byte: c_int, stream: *mut File) -> c_int {
    unsafe { fputc(byte, stream) }
}

#[c_api(header = "stdio.h")]
pub extern "C" fn putchar(byte: c_int) -> c_int {
    unsafe { fputc(byte, stdout) }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn fputs(string: *const c_char, stream: *mut File) -> c_int {
    let bytes = unsafe { c_bytes(string) };
    if unsafe { &*stream }.lock().write(bytes) == bytes.len() {
        0
    } else {
        EOF
    }
}

pub(crate) unsafe fn puts(string: *const c_char) -> c_int {
    let mut buffer = unsafe { &*stdout }.lock();
    let bytes = unsafe { c_bytes(string) };
    if buffer.write(bytes) == bytes.len() && buffer.write(b"\n") == 1 {
        0
    } else {
        EOF
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn setvbuf(
    stream: *mut File,
    storage: *mut c_char,
    mode: c_int,
    size: usize,
) -> c_int {
    if !matches!(mode, FULL | LINE | NONE) || (!storage.is_null() && size == 0 && mode != NONE) {
        set_errno(Errno::EINVAL);
        return EOF;
    }
    let mut buffer = unsafe { &*stream }.lock();
    if !buffer.flush() {
        return EOF;
    }
    buffer.mode = mode;
    buffer.external = None;
    if mode != NONE && !storage.is_null() {
        // The C caller can provide uninitialized storage.
        unsafe { storage.write_bytes(0, size) };
        buffer.external = Some((storage.cast(), size));
    }
    0
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn setbuf(stream: *mut File, storage: *mut c_char) {
    let mode = if storage.is_null() { NONE } else { FULL };
    unsafe { setvbuf(stream, storage, mode, BUFFER_SIZE) };
}

pub(crate) unsafe fn write_formatted(stream: *mut File, output: &[u8]) -> bool {
    unsafe { &*stream }.lock().write(output) == output.len()
}

#[c_api(header = "stdio.h")]
pub extern "C" fn tmpfile() -> *mut File {
    let variable = unsafe { crate::c::getenv(c"TMPDIR".as_ptr()) };
    let parent = if variable.is_null() || unsafe { *variable == 0 } {
        b"/tmp".as_slice()
    } else {
        unsafe { c_bytes(variable) }
    };
    let suffix = b"/saeos.XXXXXX\0";
    let mut name = Vec::new();
    if name.try_reserve_exact(parent.len() + suffix.len()).is_err() {
        set_errno(Errno::ENOMEM);
        return ptr::null_mut();
    }
    name.extend_from_slice(parent);
    name.extend_from_slice(suffix);
    let name = name.as_mut_ptr().cast();
    let fd = unsafe { crate::c_std::mkstemp(name) };
    if fd < 0 {
        return ptr::null_mut();
    }
    if unsafe { crate::c_fs::unlink(name) } < 0 {
        let error = errno();
        close(fd);
        set_errno(error);
        return ptr::null_mut();
    }
    let file = new_stream(fd, 2);
    if file.is_null() {
        close(fd);
    }
    file
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn flockfile(stream: *mut File) {
    unsafe { &*stream }.acquire();
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn funlockfile(stream: *mut File) {
    unsafe { &*stream }.release();
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn getc_unlocked(stream: *mut File) -> c_int {
    // The caller owns the stream lock or guarantees exclusive access.
    let mut byte = [0];
    if unsafe { &*stream }.buffer.lock().read(&mut byte) == 0 {
        EOF
    } else {
        byte[0].into()
    }
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn freopen(
    path: *const c_char,
    mode: *const c_char,
    stream: *mut File,
) -> *mut File {
    let Some(flags) = mode_flags(unsafe { c_bytes(mode) }) else {
        set_errno(Errno::EINVAL);
        return ptr::null_mut();
    };
    if path.is_null() {
        set_errno(Errno::ENOTSUP);
        return ptr::null_mut();
    }
    let mut buffer = unsafe { &*stream }.lock();
    if buffer.direction == Direction::Write {
        let _ = buffer.flush();
    }
    let previous = buffer.fd;
    let next = unsafe { open_mode(path, flags, 0o666) };
    let saved = errno();
    if next < 0 {
        if previous >= 0 {
            close(previous);
        }
        buffer.fd = -1;
        set_errno(saved);
        return ptr::null_mut();
    }
    let fd = if previous >= 0 && next != previous {
        let result = crate::c_process::dup2(next, previous);
        let saved = errno();
        close(next);
        if result < 0 {
            close(previous);
            buffer.fd = -1;
            set_errno(saved);
            return ptr::null_mut();
        }
        if flags & crate::c_types::O_CLOEXEC != 0 {
            unsafe { crate::c_process::fcntl(result, crate::c_types::F_SETFD, 1 as c_int) };
        }
        result
    } else {
        next
    };
    let buffering = buffer.mode;
    *buffer = Buffer::new(fd, flags & 3 != 1, flags & 3 != 0, buffering);
    stream
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn popen(command: *const c_char, mode: *const c_char) -> *mut File {
    use crate::c_process::{dup2, fork, run_shell, wait_for_command};
    use crate::raw::{nr, syscall3};
    let reading = match unsafe { c_bytes(mode) } {
        b"r" => true,
        b"w" => false,
        _ => {
            set_errno(Errno::EINVAL);
            return ptr::null_mut();
        }
    };
    let mut ends = [0; 2];
    let result = unsafe {
        syscall3(
            nr::PIPE2,
            ends.as_mut_ptr() as u64,
            crate::c_types::O_CLOEXEC as u64,
            0,
        )
    };
    if crate::c::c_result(result) < 0 {
        return ptr::null_mut();
    }
    let [read, write] = ends;
    let (parent, child, standard, flags) = if reading {
        (read, write, 1, 0)
    } else {
        (write, read, 0, 1)
    };
    let pid = fork();
    if pid == 0 {
        close(parent);
        if child == standard {
            if unsafe { crate::c_process::fcntl(child, crate::c_types::F_SETFD, 0 as c_int) } < 0 {
                crate::c::_exit(127);
            }
        } else {
            if dup2(child, standard) < 0 {
                crate::c::_exit(127);
            }
            close(child);
        }
        unsafe { run_shell(command) };
    }
    let saved = errno();
    close(child);
    if pid < 0 {
        close(parent);
        set_errno(saved);
        return ptr::null_mut();
    }
    let stream = new_stream(parent, flags);
    if stream.is_null() {
        let saved = errno();
        close(parent);
        crate::c_process::kill(pid, 9);
        wait_for_command(pid);
        set_errno(saved);
    } else {
        unsafe { &*stream }.lock().child = pid;
    }
    stream
}

#[c_api(header = "stdio.h")]
pub unsafe extern "C" fn pclose(stream: *mut File) -> c_int {
    let pid = unsafe { &*stream }.lock().child;
    if pid <= 0 {
        set_errno(Errno::EINVAL);
        return -1;
    }
    let closed = unsafe { fclose(stream) };
    let saved = errno();
    let status = crate::c_process::wait_for_command(pid);
    if closed != 0 {
        set_errno(saved);
        return -1;
    }
    status
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __fpending(stream: *mut File) -> usize {
    let buffer = unsafe { &*stream }.lock();
    if buffer.direction == Direction::Write {
        buffer.end - buffer.start
    } else {
        0
    }
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __freading(stream: *mut File) -> c_int {
    let buffer = unsafe { &*stream }.lock();
    i32::from(!buffer.writable || buffer.direction == Direction::Read)
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __fwriting(stream: *mut File) -> c_int {
    let buffer = unsafe { &*stream }.lock();
    i32::from(!buffer.readable || buffer.direction == Direction::Write)
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __fseterr(stream: *mut File) {
    unsafe { &*stream }.lock().error = true;
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __fpurge(stream: *mut File) {
    let mut buffer = unsafe { &*stream }.lock();
    buffer.start = 0;
    buffer.end = 0;
    buffer.pushed = None;
    buffer.direction = Direction::Idle;
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __freadahead(stream: *mut File) -> usize {
    let buffer = unsafe { &*stream }.lock();
    let buffered = if buffer.direction == Direction::Read {
        buffer.end - buffer.start
    } else {
        0
    };
    buffered + usize::from(buffer.pushed.is_some())
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __freadptr(stream: *mut File, sizep: *mut usize) -> *const c_char {
    let mut buffer = unsafe { &*stream }.lock();
    if buffer.pushed.is_some() || buffer.direction != Direction::Read || buffer.start >= buffer.end
    {
        return ptr::null();
    }
    let avail = buffer.end - buffer.start;
    let start = buffer.start;
    unsafe { sizep.write(avail) };
    unsafe { buffer.data().as_ptr().add(start).cast::<c_char>() }
}

#[c_api(header = "stdio_ext.h")]
pub unsafe extern "C" fn __freadptrinc(stream: *mut File, increment: usize) {
    let mut buffer = unsafe { &*stream }.lock();
    if buffer.direction == Direction::Read {
        buffer.start = buffer.start.saturating_add(increment).min(buffer.end);
        if buffer.start == buffer.end {
            buffer.start = 0;
            buffer.end = 0;
        }
    }
}
