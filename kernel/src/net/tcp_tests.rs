use super::*;
use crate::net::{tcp_wire, wire::IpPacket};

const LOCAL: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const REMOTE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);

fn endpoints(port: u16) -> Endpoints {
    Endpoints {
        local: SocketAddrV4::new(LOCAL, port),
        remote: SocketAddrV4::new(REMOTE, 8080),
    }
}

fn segment(seq: u32, ack: u32, flags: u8, data: &[u8]) -> Segment<'_> {
    Segment {
        seq,
        ack,
        flags,
        window: BUFFER as u16,
        mss: None,
        data,
    }
}

type Packet = (Endpoints, u32, u32, u8, Vec<u8>);

fn capture(tcp: &mut Tcp, now: u64) -> Vec<Packet> {
    let mut packets = Vec::new();
    tcp.poll(now, |ends, seg| {
        packets.push((ends, seg.seq, seg.ack, seg.flags, seg.data.to_vec()));
        true
    });
    packets
}

fn input(tcp: &mut Tcp, ends: Endpoints, seg: &Segment<'_>, now: u64) {
    tcp.input(ends, seg, now, || Ok(123), |_, _| true);
}

fn connected(tcp: &mut Tcp) -> (Arc<Socket>, Endpoints) {
    let socket = tcp.open().unwrap();
    assert_eq!(
        tcp.connect(&socket, endpoints(0).remote, LOCAL, 0, || Ok(
            u32::MAX.into()
        )),
        Err(Errno::EINPROGRESS)
    );
    assert_eq!(
        tcp.connect(&socket, endpoints(0).remote, LOCAL, 0, || Err(
            Errno::ENODEV
        )),
        Err(Errno::EALREADY)
    );
    tcp.poll(0, |_, _| false);
    let packets = capture(tcp, 1);
    let (ends, seq, _, flags, _) = &packets[0];
    assert_eq!((*seq, *flags), (u32::MAX, SYN));
    input(tcp, *ends, &segment(500, 0, SYN | ACK, &[]), 11);
    assert_eq!(
        tcp.connect(&socket, ends.remote, LOCAL, 11, || Err(Errno::ENODEV)),
        Err(Errno::EISCONN)
    );
    assert_eq!(capture(tcp, 12)[0].3, ACK);
    (socket, *ends)
}

#[test]
fn active_retransmit_partial_io_and_wraparound() {
    let mut tcp = Tcp::default();
    let (socket, ends) = connected(&mut tcp);
    assert_eq!(tcp.write(&socket, &[0x61; BUFFER + 1]), Ok(BUFFER));
    assert_eq!(tcp.write(&socket, b"x"), Err(Errno::EAGAIN));
    let first = capture(&mut tcp, 13);
    assert_eq!(first[0].1, 0);
    assert!(capture(&mut tcp, 1012).is_empty());
    assert_eq!(capture(&mut tcp, 1013), first);
    input(&mut tcp, ends, &segment(501, 400, ACK, b"hello"), 1020);
    assert_eq!(
        tcp.read(&socket, 2, |_| Err::<(), _>(Errno::EFAULT)),
        Err(Errno::EFAULT)
    );
    assert_eq!(
        tcp.read(&socket, 2, |bytes| Ok(bytes.to_vec())).unwrap(),
        b"he"
    );
    assert_eq!(
        tcp.read(&socket, 8, |bytes| Ok(bytes.to_vec())).unwrap(),
        b"llo"
    );
    input(&mut tcp, ends, &segment(501, 400, ACK, b"hello"), 1021);
    input(&mut tcp, ends, &segment(600, 400, ACK, b"gap"), 1022);
    assert_eq!(tcp.read(&socket, 8, |_| Ok(())), Err(Errno::EAGAIN));
    assert_eq!(tcp.write(&socket, &[0x61; 401]), Ok(400));
}

#[test]
fn passive_backlog_and_accept_commit() {
    let mut tcp = Tcp::default();
    let listener = tcp.open().unwrap();
    let mut ends = endpoints(9000);
    tcp.bind(&listener, ends.local, LOCAL, || Err(Errno::ENODEV))
        .unwrap();
    tcp.listen(&listener, 1).unwrap();
    input(&mut tcp, ends, &segment(20, 0, SYN, &[]), 0);
    ends.remote.set_port(8081);
    input(&mut tcp, ends, &segment(30, 0, SYN, &[]), 1);
    let packets = capture(&mut tcp, 2);
    assert_eq!(packets.len(), 1);
    let (ends, seq, ack, flags, _) = packets[0];
    assert_eq!((seq, ack, flags), (123, 21, SYN | ACK));
    assert_eq!(tcp.accept(&listener, |_, _| Ok(())), Err(Errno::EAGAIN));
    input(&mut tcp, ends, &segment(21, 124, ACK | FIN, b"request"), 3);
    assert_eq!(
        tcp.accept(&listener, |_, _| Err::<(), _>(Errno::EMFILE)),
        Err(Errno::EMFILE)
    );
    let child = tcp
        .accept(&listener, |child, addr| {
            assert_eq!(addr, ends.remote);
            Ok(child)
        })
        .unwrap();
    drop(listener);
    assert_eq!(
        tcp.read(&child, 32, |bytes| Ok(bytes.to_vec())).unwrap(),
        b"request"
    );
    assert_eq!(tcp.read(&child, 32, |bytes| Ok(bytes.len())), Ok(0));
    assert_eq!(tcp.write(&child, b"reply"), Ok(5));
    let clone = child.clone();
    drop(child);
    let data = capture(&mut tcp, 4);
    assert_eq!(data[0].4, b"reply");
    assert_eq!(data[0].3, ACK);
    input(&mut tcp, ends, &segment(29, 129, ACK, &[]), 5);
    assert!(capture(&mut tcp, 5).is_empty());
    drop(clone);
    assert_eq!(capture(&mut tcp, 6)[0].3, ACK | FIN);
    input(&mut tcp, ends, &segment(29, 130, ACK, &[]), 7);
    capture(&mut tcp, 7);
    assert!(tcp.connections.is_empty());
}

#[test]
fn zero_window_reopens_and_active_close_enters_time_wait() {
    let mut tcp = Tcp::default();
    let (socket, ends) = connected(&mut tcp);
    let mut update = segment(501, 0, ACK, &[]);
    update.window = 0;
    input(&mut tcp, ends, &update, 20);
    tcp.write(&socket, b"ab").unwrap();
    assert!(capture(&mut tcp, 21).is_empty());
    let probe = &capture(&mut tcp, 1021)[0];
    assert_eq!(probe.1, 0);
    assert_eq!(probe.4, b"a");
    update.window = 100;
    update.ack = 1;
    input(&mut tcp, ends, &update, 1022);
    assert_eq!(capture(&mut tcp, 1023)[0].4, b"b");
    tcp.shutdown(&socket).unwrap();
    input(&mut tcp, ends, &segment(501, 2, ACK, &[]), 1024);
    assert_eq!(capture(&mut tcp, 1025)[0].3, ACK | FIN);
    input(&mut tcp, ends, &segment(501, 3, ACK | FIN, &[]), 1026);
    capture(&mut tcp, 1027);
    assert!(tcp.connections[0].phase == Phase::TimeWait);
    drop(socket);
    capture(&mut tcp, 1027 + TIME_WAIT_MS);
    assert!(tcp.connections.is_empty());
}

#[test]
fn handshake_timeout_and_address_removal() {
    let mut tcp = Tcp::default();
    let ends = endpoints(1234);
    let socket = tcp.open().unwrap();
    assert_eq!(
        tcp.connect(&socket, ends.remote, LOCAL, 0, || Err(Errno::ENODEV)),
        Err(Errno::ENODEV)
    );
    assert_eq!(
        tcp.connect(&socket, ends.remote, LOCAL, 0, || Ok(1)),
        Err(Errno::EINPROGRESS)
    );
    capture(&mut tcp, 1);
    capture(&mut tcp, HANDSHAKE_MS);
    assert_eq!(
        tcp.connect(&socket, ends.remote, LOCAL, HANDSHAKE_MS, || Err(
            Errno::ENODEV
        )),
        Err(Errno::ETIMEDOUT)
    );
    drop(socket);
    capture(&mut tcp, HANDSHAKE_MS + 1);
    assert!(tcp.connections.is_empty());
    let (socket, _) = connected(&mut tcp);
    tcp.address_changed();
    assert_eq!(tcp.read(&socket, 8, |_| Ok(())), Err(Errno::EADDRNOTAVAIL));
}

#[test]
fn tcp_wire_round_trip_and_checksum() {
    let ends = endpoints(9000);
    let mut syn = segment(77, 55, SYN | ACK, &[]);
    syn.mss = Some(1200);
    let mut bytes = syn.encode(ends);
    fn packet(payload: &[u8]) -> IpPacket<'_> {
        IpPacket {
            src: LOCAL,
            dst: REMOTE,
            protocol: tcp_wire::PROTOCOL,
            payload,
        }
    }
    let (reply, parsed) = tcp_wire::parse(&packet(&bytes)).unwrap();
    assert_eq!(reply.local, ends.remote);
    assert_eq!((parsed.seq, parsed.ack, parsed.mss), (77, 55, Some(1200)));
    bytes[23] ^= 1;
    assert!(tcp_wire::parse(&packet(&bytes)).is_none());
    assert!(tcp_wire::parse(&packet(&bytes[..19])).is_none());
}

#[test]
fn expired_unaccepted_stream_releases_backlog() {
    let mut tcp = Tcp::default();
    let listener = tcp.open().unwrap();
    let ends = endpoints(9000);
    tcp.bind(&listener, ends.local, LOCAL, || Err(Errno::ENODEV))
        .unwrap();
    tcp.listen(&listener, 1).unwrap();
    input(&mut tcp, ends, &segment(20, 0, SYN, &[]), 0);
    capture(&mut tcp, 1);
    input(&mut tcp, ends, &segment(21, 124, ACK, &[]), 2);
    assert_eq!(capture(&mut tcp, ACCEPT_MS + 2)[0].3, RST | ACK);
    assert_eq!(tcp.accept(&listener, |_, _| Ok(())), Err(Errno::EAGAIN));
    input(&mut tcp, ends, &segment(100, 0, SYN, &[]), ACCEPT_MS + 3);
    assert_eq!(capture(&mut tcp, ACCEPT_MS + 4)[0].2, 101);
}

#[test]
fn connection_cap_releases_records_after_timeout_and_close() {
    let mut tcp = Tcp::default();
    let remote = endpoints(0).remote;
    let sockets: Vec<_> = (0..MAX_CONNECTIONS)
        .map(|_| {
            let socket = tcp.open().unwrap();
            assert_eq!(
                tcp.connect(&socket, remote, LOCAL, 0, || Ok(1)),
                Err(Errno::EINPROGRESS)
            );
            socket
        })
        .collect();
    let extra = tcp.open().unwrap();
    assert_eq!(
        tcp.connect(&extra, remote, LOCAL, 0, || Ok(1)),
        Err(Errno::ENOBUFS)
    );
    capture(&mut tcp, HANDSHAKE_MS);
    drop(sockets);
    capture(&mut tcp, HANDSHAKE_MS + 1);
    assert_eq!(
        tcp.connect(&extra, remote, LOCAL, HANDSHAKE_MS + 1, || Ok(1)),
        Err(Errno::EINPROGRESS)
    );
}

#[test]
fn readiness_distinguishes_receive_eof_and_a_closed_write_side() {
    let mut tcp = Tcp::default();
    let (socket, ends) = connected(&mut tcp);
    assert_eq!(tcp.readiness(&socket), POLLOUT);
    assert_eq!(tcp.write(&socket, &[0; BUFFER]), Ok(BUFFER));
    assert_eq!(tcp.readiness(&socket), 0);
    assert!(!capture(&mut tcp, 13).is_empty());
    input(&mut tcp, ends, &segment(501, 1, ACK | FIN, b"last"), 14);
    assert_eq!(tcp.readiness(&socket), POLLIN | POLLOUT | POLLRDHUP);
    tcp.shutdown(&socket).unwrap();
    assert_eq!(tcp.readiness(&socket), POLLIN | POLLHUP | POLLRDHUP);
    assert_eq!(
        tcp.read(&socket, 9, |data| Ok(data.to_vec())).unwrap(),
        b"last"
    );
    assert_eq!(tcp.read(&socket, 9, |data| Ok(data.len())), Ok(0));
    assert_eq!(tcp.write(&socket, b"x"), Err(Errno::EPIPE));
}
