//! Exercise graphical sessions and independent application buffers through the public APIs.
use libsaeos::display::{
    Damage, GpuDisplay, GpuUpdate, GraphicalSeat, MappedBuffer, PresentUpdate, SeatEvent,
};
use libsaeos::local::{LocalListener, LocalStream, SharedMemory};
use libsaeos::{Errno, descriptor, fs, io::File, println, process, raw, tty};

const DIRECTORY: &str = "/usertest-display";
const PATH: &str = "/usertest-display/tty1";
const RESUMED: &str = "/usertest-display/resumed";
const BINARY: &str = "/test/bin/usertest";
const WIDTH: usize = 1024;
const HEIGHT: usize = 768;
const HALF: usize = WIDTH / 2;
const SIZE: usize = HALF * HEIGHT * 4;

fn credentials(uid: u32) {
    process::set_gid(uid).unwrap();
    process::set_uid(uid).unwrap();
}

fn spawn(mode: &str, argument: &str) -> u64 {
    match process::fork().unwrap() {
        process::Fork::Child => panic!(
            "exec failed: {:?}",
            process::exec_inherit(BINARY, &["usertest", mode, argument])
        ),
        process::Fork::Parent(pid) => pid,
    }
}

fn read_exact(stream: &LocalStream, mut bytes: &mut [u8]) {
    while !bytes.is_empty() {
        let count = stream.read(bytes).unwrap();
        assert_ne!(count, 0);
        bytes = &mut bytes[count..];
    }
}

fn submit(gpu: &GpuDisplay, update: GpuUpdate, damage: Option<Damage>, cookie: u64) {
    let topology = gpu.topology().unwrap();
    gpu.submit(
        topology.generation,
        &[PresentUpdate::Frame { update, damage }],
        cookie,
    )
    .unwrap();
    let done = gpu.wait_present_result().unwrap();
    assert_eq!(done.cookie, cookie);
    assert_eq!(done.status, Ok(()));
}

fn read_layer(stream: &LocalStream, target: &MappedBuffer, x: usize) -> Damage {
    let (tag, memory) = stream.receive_shared().unwrap().unwrap();
    assert_eq!(tag, b'C');
    let pixels = memory.map(false).unwrap();
    assert_eq!(pixels.size(), SIZE);
    let mut record = [0; 17];
    read_exact(stream, &mut record);
    assert_eq!(record[0], b'P');
    let [left, top, width, height] = [0, 1, 2, 3].map(|index| {
        let start = 1 + index * 4;
        u32::from_le_bytes(record[start..start + 4].try_into().unwrap()) as usize
    });
    assert!(left + width <= HALF && top + height <= HEIGHT && x + left + width <= WIDTH);
    assert_eq!(target.info().mode.stride as usize, WIDTH * 4);
    for y in top..top + height {
        unsafe {
            core::ptr::copy_nonoverlapping(
                pixels.as_ptr().add((y * HALF + left) * 4),
                target.as_ptr().add((y * WIDTH + x + left) * 4),
                width * 4,
            );
        }
    }
    Damage {
        x: (x + left) as u32,
        y: top as u32,
        width: width as u32,
        height: height as u32,
    }
}

pub fn client(side: &[u8]) -> i32 {
    assert_eq!(process::uid(), 1000);
    let stream = LocalStream::connect(PATH).unwrap();
    let memory = SharedMemory::new(SIZE).unwrap();
    let pixels = memory.map(true).unwrap();
    let color: u32 = if side == b"left" { 0xff0000 } else { 0x00ff00 };
    for pixel in 0..HALF * HEIGHT {
        unsafe { pixels.as_ptr().cast::<u32>().add(pixel).write(color) };
    }
    stream.send_shared(b'C', &memory).unwrap();
    let mut update = [0; 17];
    update[0] = b'P';
    update[9..13].copy_from_slice(&(HALF as u32).to_le_bytes());
    update[13..17].copy_from_slice(&(HEIGHT as u32).to_le_bytes());
    assert_eq!(stream.write(&update).unwrap(), update.len());
    if side == b"right" {
        let mut reply = [0];
        read_exact(&stream, &mut reply);
        assert_eq!(reply, [b'R']);
        // Remain connected for a second damaged frame after the other client exits.
        unsafe { pixels.as_ptr().cast::<u32>().write(0x0000ff) };
        stream.send_shared(b'C', &memory).unwrap();
        update[9..13].copy_from_slice(&1u32.to_le_bytes());
        update[13..17].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(stream.write(&update).unwrap(), update.len());
        read_exact(&stream, &mut reply);
        assert_eq!(reply, [b'R']);
    }
    0
}

fn check_foreground_revocation(terminal: u32) {
    let seat = GraphicalSeat::acquire(terminal).unwrap();
    assert_eq!(seat.wait_event().unwrap(), SeatEvent::Activated);
    let group = tty::foreground_group(terminal).unwrap();
    let [reader, writer] = descriptor::pipe(0).unwrap();
    let child = match process::fork().unwrap() {
        process::Fork::Child => {
            raw::close(writer);
            assert_eq!(raw::read(reader, &mut [0]), 1);
            let replacement = GraphicalSeat::acquire(terminal).unwrap();
            assert_eq!(replacement.wait_event().unwrap(), SeatEvent::Activated);
            process::exit(0);
        }
        process::Fork::Parent(child) => child,
    };
    raw::close(reader);
    process::setpgid(child as i32, child as i32).unwrap();
    tty::set_foreground_group(terminal, child as i32).unwrap();
    assert!(matches!(seat.open_gpu(0), Err(Errno::EACCES)));
    assert!(matches!(
        GraphicalSeat::acquire(terminal),
        Err(Errno::EACCES)
    ));
    assert_eq!(raw::write(writer, b"C"), 1);
    raw::close(writer);
    assert!(process::wait(Some(child)).unwrap().1.success());
    tty::set_foreground_group(terminal, group).unwrap();
}

pub fn backlog() -> i32 {
    use libsaeos::descriptor::{POLLIN, PollFd, poll};
    const SOCKET: &str = "/usertest-backlog";
    let listener = LocalListener::bind(SOCKET).unwrap();
    let set_backlog =
        |size| unsafe { raw::syscall3(raw::nr::LISTEN, listener.fd().into(), size, 0) };
    assert_eq!(set_backlog(1), 0);
    let first = LocalStream::connect(SOCKET).unwrap();
    let [reader, writer] = descriptor::pipe(0).unwrap();
    let child = match process::fork().unwrap() {
        process::Fork::Child => {
            raw::close(reader);
            assert_eq!(raw::write(writer, b"W"), 1);
            let _second = LocalStream::connect(SOCKET).unwrap();
            assert_eq!(raw::write(writer, b"D"), 1);
            process::exit(0);
        }
        process::Fork::Parent(child) => child,
    };
    raw::close(writer);
    let mut ready = [0];
    assert_eq!(raw::read(reader, &mut ready), 1);
    assert_eq!(ready, *b"W");
    let mut fds = [PollFd::new(reader as i32, POLLIN)];
    assert_eq!(poll(&mut fds, 100), Ok(0));
    assert_eq!(set_backlog(2), 0);
    assert_eq!(poll(&mut fds, 1500), Ok(1));
    assert_eq!(raw::read(reader, &mut ready), 1);
    assert_eq!(ready, *b"D");
    assert!(process::wait(Some(child)).unwrap().1.success());
    raw::close(reader);
    drop(first);
    drop(listener);
    fs::remove_file(SOCKET).unwrap();
    println!("usertest: local backlog PASS");
    0
}

pub fn vt(number: &[u8]) -> i32 {
    let first = number == b"1";
    let mut tty_file =
        File::open_read_write(if first { "/dev/tty1" } else { "/dev/tty2" }).unwrap();
    descriptor::set_close_on_exec(tty_file.fd(), true).unwrap();
    process::setsid().unwrap();
    tty::attach_controlling(tty_file.fd()).unwrap();
    credentials(if first { 1000 } else { 1001 });
    if first {
        check_foreground_revocation(tty_file.fd());
    } else {
        assert!(matches!(LocalStream::connect(PATH), Err(Errno::EACCES)));
    }
    let seat = GraphicalSeat::acquire(tty_file.fd()).unwrap();
    if !first {
        println!("compositor: tty2 waiting");
    }
    assert_eq!(seat.wait_event().unwrap(), SeatEvent::Activated);
    let gpu = seat.open_gpu(0).unwrap();
    gpu.claim(&[0]).unwrap();
    let info = gpu.allocate(0, 0).unwrap();
    let mut target = gpu.map_buffer(info.info.handle).unwrap();
    let update = GpuUpdate {
        output: 0,
        mode: 0,
        buffer: info.info.handle,
    };

    if !first {
        target.fill(0x0000ff);
        submit(&gpu, update, None, 1);
        println!("compositor: tty2 frame");
        loop {
            if seat.wait_event().unwrap()
                == (SeatEvent::Key {
                    code: 0x2d,
                    pressed: true,
                })
            {
                break;
            }
        }
        println!("compositor: tty2 key");
        loop {
            if seat.wait_event().unwrap() == SeatEvent::Deactivated {
                break;
            }
        }
        assert_eq!(
            gpu.test_submit(
                gpu.topology().unwrap().generation,
                &[PresentUpdate::Frame {
                    update,
                    damage: None
                }]
            ),
            Err(Errno::EACCES)
        );
        gpu.release().unwrap();
        assert_eq!(gpu.wait_present_result(), Err(Errno::EACCES));
        return 0;
    }

    let listener = LocalListener::bind(PATH).unwrap();
    let left = spawn("compositor-client", "left");
    let left_stream = listener.accept().unwrap();
    let right = spawn("compositor-client", "right");
    let right_stream = listener.accept().unwrap();
    assert!(process::wait(Some(left)).unwrap().1.success());
    read_layer(&left_stream, &target, 0);
    read_layer(&right_stream, &target, HALF);
    submit(&gpu, update, None, 1);
    right_stream.write(b"R").unwrap();
    assert_eq!(left_stream.read(&mut [0]).unwrap(), 0);
    drop(left_stream);
    println!("compositor: tty1 clients");
    let mut switched = false;
    loop {
        match seat.wait_event().unwrap() {
            SeatEvent::Deactivated => switched = true,
            SeatEvent::Activated if switched => break,
            SeatEvent::Key { code: 0x2d, .. } => panic!("inactive VT received input"),
            _ => {}
        }
    }
    for y in 0..HEIGHT {
        unsafe {
            target.as_ptr().add(y * WIDTH * 4).write_bytes(0, HALF * 4);
        }
    }
    submit(&gpu, update, None, 2);
    let damage = read_layer(&right_stream, &target, HALF);
    assert_eq!(
        unsafe { target.as_ptr().cast::<u32>().add(HALF).read() },
        0x0000ff
    );
    submit(&gpu, update, Some(damage), 3);
    right_stream.write(b"R").unwrap();
    assert!(process::wait(Some(right)).unwrap().1.success());
    tty_file
        .write_all(b"tty1 text after compositor exit\n")
        .unwrap();
    println!("compositor: tty1 resumed");
    fs::write(RESUMED, b"ready").unwrap();
    loop {
        let _ = seat.wait_event();
    }
}

pub fn run() -> i32 {
    fs::create_dir(DIRECTORY).unwrap();
    fs::chmod(DIRECTORY, 0o700).unwrap();
    fs::chown(DIRECTORY, Some(1000), Some(1000)).unwrap();
    let first = spawn("compositor-vt", "1");
    let second = spawn("compositor-vt", "2");
    let deadline = libsaeos::time::now() + 10_000_000_000;
    while fs::metadata(RESUMED).is_err() {
        assert!(libsaeos::time::now() < deadline);
        libsaeos::time::sleep(10_000_000);
    }
    libsaeos::time::sleep(500_000_000);
    assert_eq!(unsafe { raw::syscall3(raw::nr::KILL, first, 9, 0) }, 0);
    assert_eq!(process::wait(Some(first)).unwrap().1.signal(), Some(9));
    assert!(process::wait(Some(second)).unwrap().1.success());
    let gpu = GpuDisplay::open("/dev/gpu/0/modeset").unwrap();
    let deadline = libsaeos::time::now() + 2_000_000_000;
    loop {
        match gpu.claim(&[0]) {
            Ok(()) => break,
            Err(Errno::EACCES) => {
                assert!(libsaeos::time::now() < deadline);
                libsaeos::time::sleep(10_000_000);
            }
            Err(error) => panic!("scanout unavailable after both sessions closed: {error:?}"),
        }
    }
    gpu.release().unwrap();
    println!("compositor: tty1 console restored");
    libsaeos::time::sleep(500_000_000);
    println!("usertest: compositor PASS");
    0
}
