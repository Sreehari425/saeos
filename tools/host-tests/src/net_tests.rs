use crate::cmdline::Params;
use crate::dns_wire::{self, Answer, Name};
use crate::fs::{Errno, FileTable, OpenFlags, file::OpenFile};
use crate::net::{
    config::{Mode, Settings},
    dhcp::Client,
    socket::{Kind, Sockets},
    stack::Stack,
    wire::*,
};
use crate::ping_probe;
use core::net::{Ipv4Addr, SocketAddrV4};

const MAC: Mac = [0x52, 0x54, 0, 0, 0, 1];
const ROUTER_MAC: Mac = [0x52, 0x54, 0, 0, 0, 2];
const HOST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const ROUTER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);

#[test]
fn checksums_and_declared_ipv4_bounds() {
    assert_eq!(checksum(&[0, 1, 0xf2, 3, 0xf4, 0xf5, 0xf6, 0xf7]), 0x220d);
    let datagram = Datagram {
        src: 1234,
        dst: 4321,
        payload: b"odd",
    }
    .encode(HOST, ROUTER);
    let mut packet = IpPacket {
        src: HOST,
        dst: ROUTER,
        protocol: UDP,
        payload: &datagram,
    }
    .encode();
    for end in 0..packet.len() {
        assert!(IpPacket::parse(&packet[..end]).is_none());
    }
    packet.extend_from_slice(&[0; 16]);
    let ip = IpPacket::parse(&packet).unwrap();
    assert_eq!(Datagram::parse(&ip).unwrap().payload, b"odd");
    packet[28] ^= 1;
    assert!(Datagram::parse(&IpPacket::parse(&packet).unwrap()).is_none());
    packet[24] = 0; // UDP length is part of the validated payload envelope.
    packet[25] = 7;
    assert!(Datagram::parse(&IpPacket::parse(&packet).unwrap()).is_none());
    packet[6] = 0x20; // More Fragments.
    packet[10..12].fill(0);
    let check = checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&check.to_be_bytes());
    assert!(IpPacket::parse(&packet).is_none());
}

#[test]
fn routes_and_dns_override_follow_the_selected_mode() {
    let params = Params::parse(
        "net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2 net.dns=1.1.1.1,8.8.8.8",
    );
    let settings = Settings::parse(&params).unwrap();
    let Mode::Static(config) = settings.mode else {
        panic!()
    };
    assert_eq!(config.next_hop(DNS), Some(DNS));
    assert_eq!(config.next_hop(Ipv4Addr::new(192, 0, 2, 1)), Some(ROUTER));
    assert!(config.directed_broadcast(Ipv4Addr::new(10, 0, 2, 255)));
    assert_eq!(settings.effective_dns([Some(DNS), None]), config.dns);
    assert!(
        Settings::parse(&Params::parse(
            "net=static net.addr=10.0.2.15/24 net.gateway=192.0.2.1"
        ))
        .is_err()
    );
    let dhcp = Settings::parse(&Params::parse("")).unwrap();
    assert_eq!(dhcp.mode, Mode::Dhcp);
    assert_eq!(dhcp.effective_dns([Some(DNS), None]), [Some(DNS), None]);
}

fn dhcp_reply(xid: u32, kind: u8) -> Vec<u8> {
    let mut data = vec![0; 240];
    data[..3].copy_from_slice(&[2, 1, 6]);
    data[4..8].copy_from_slice(&xid.to_be_bytes());
    data[16..20].copy_from_slice(&HOST.octets());
    data[28..34].copy_from_slice(&MAC);
    data[236..].copy_from_slice(&[99, 130, 83, 99]);
    data.extend_from_slice(&[53, 1, kind, 54, 4, 10, 0, 2, 2]);
    data.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4, 10, 0, 2, 2, 6, 4, 10, 0, 2, 3]);
    data.extend_from_slice(&[
        51, 4, 0, 0, 0, 12, 58, 4, 0, 0, 0, 4, 59, 4, 0, 0, 0, 9, 255,
    ]);
    data
}

#[test]
fn dhcp_retries_checks_ack_and_renews_then_expires() {
    let mut client = Client::new(37, 0);
    assert_eq!(client.poll(0, MAC).unwrap().src, Ipv4Addr::UNSPECIFIED);
    assert!(client.poll(999, MAC).is_none());
    assert!(client.poll(1000, MAC).is_some());
    assert!(!client.receive(1005, MAC, HOST, &dhcp_reply(38, 2)));
    assert!(client.receive(1005, MAC, HOST, &dhcp_reply(37, 2)));
    assert!(client.poll(1005, MAC).is_some());
    assert!(client.config(1005).is_none());
    let ack = dhcp_reply(37, 5);
    assert!(!client.receive(1010, MAC, HOST, &ack[..ack.len() - 1]));
    assert!(client.receive(1010, MAC, HOST, &ack));
    let config = client.config(1010).unwrap();
    assert_eq!(config.ip, HOST);
    assert_eq!(config.dns, [Some(DNS), None]);
    assert!(client.poll(5009, MAC).is_none());
    let renewal = client.poll(5010, MAC).unwrap();
    assert_eq!((renewal.src, renewal.dst), (HOST, ROUTER));
    // An ACK in renewal extends the lease and makes the previous expiry irrelevant.
    assert!(client.receive(5020, MAC, HOST, &dhcp_reply(38, 5)));
    assert!(client.config(13010).is_some());
    assert_eq!(client.poll(9020, MAC).unwrap().dst, ROUTER);
    assert_eq!(client.poll(14020, MAC).unwrap().dst, Ipv4Addr::BROADCAST);
    assert!(client.config(17020).is_none());
    assert_eq!(client.poll(17020, MAC).unwrap().src, Ipv4Addr::UNSPECIFIED);
}

fn static_stack() -> Stack {
    let settings = Settings::parse(&Params::parse(
        "net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2",
    ))
    .unwrap();
    Stack::new(MAC, settings, 0, 0)
}

#[test]
fn arp_retries_are_bounded_and_unresolved_sends_expire() {
    let mut stack = static_stack();
    let socket = stack.sockets.open(Kind::Udp).unwrap();
    let destination = SocketAddrV4::new(ROUTER, 55);
    for _ in 0..32 {
        stack.send(&socket, destination, b"hi", 0).unwrap();
    }
    assert_eq!(
        stack.send(&socket, destination, b"full", 0),
        Err(Errno::EAGAIN)
    );
    for now in [0, 250, 500] {
        stack.poll(now);
        let frame = stack.front().unwrap();
        let (_, _, protocol, data) = ethernet(frame).unwrap();
        assert_eq!(protocol, ETH_ARP);
        assert_eq!(Arp::parse(data).unwrap().target_ip, ROUTER);
        stack.sent();
        assert!(stack.front().is_none());
    }
    stack.poll(750);
    assert!(stack.front().is_none());
    stack.poll(1000);
    assert_eq!(stack.dropped, 32);
    stack
        .send(&socket, destination, b"can send again", 1001)
        .unwrap();
    stack.poll(1001);
    assert!(stack.front().is_some());
}

#[test]
fn gateway_arp_then_udp_and_echo_use_the_right_endpoints() {
    let mut stack = static_stack();
    let socket = stack.sockets.open(Kind::Udp).unwrap();
    stack.bind(&socket, SocketAddrV4::new(HOST, 8000)).unwrap();
    let peer = Ipv4Addr::new(192, 0, 2, 12);
    let remote = SocketAddrV4::new(peer, 53);
    stack.send(&socket, remote, b"query", 0).unwrap();
    stack.poll(0);
    assert_eq!(ethernet(stack.front().unwrap()).unwrap().2, ETH_ARP);
    stack.sent();
    let arp = Arp {
        op: 2,
        mac: ROUTER_MAC,
        ip: ROUTER,
        target_mac: MAC,
        target_ip: HOST,
    };
    stack.receive(&frame(ROUTER_MAC, MAC, ETH_ARP, &arp.encode()), 1);
    stack.poll(1);
    let (dst, _, _, ip) = ethernet(stack.front().unwrap()).unwrap();
    assert_eq!(dst, ROUTER_MAC);
    let ip = IpPacket::parse(ip).unwrap();
    assert_eq!(ip.dst, peer);
    assert_eq!(Datagram::parse(&ip).unwrap().payload, b"query");
    stack.sent();

    let payload = Datagram {
        src: 53,
        dst: 8000,
        payload: b"answer",
    }
    .encode(peer, HOST);
    let ip = IpPacket {
        src: peer,
        dst: HOST,
        protocol: UDP,
        payload: &payload,
    }
    .encode();
    stack.receive(&frame(ROUTER_MAC, MAC, ETH_IPV4, &ip), 2);
    assert_eq!(
        socket
            .receive(|source, bytes| Ok((source, bytes.to_vec())))
            .unwrap(),
        (remote, b"answer".to_vec())
    );

    let socket = stack.sockets.open(Kind::Echo).unwrap();
    let destination = SocketAddrV4::new(peer, 0);
    let probe = ping_probe::request(1, 100);
    stack.send(&socket, destination, &probe, 3).unwrap();
    let (_, _, _, bytes) = ethernet(stack.front().unwrap()).unwrap();
    let mut echo = IpPacket::parse(bytes).unwrap().payload.to_vec();
    stack.sent();
    assert_eq!(echo[0], 8);
    assert_ne!(&echo[4..6], &[0, 0]);
    echo[0] = 0;
    echo_checksum(&mut echo);
    let reply = IpPacket {
        src: peer,
        dst: HOST,
        protocol: ICMP,
        payload: &echo,
    }
    .encode();
    stack.receive(&frame(ROUTER_MAC, MAC, ETH_IPV4, &reply), 4);
    assert!(
        socket
            .receive(|source, bytes| Ok(ping_probe::matches(peer, source, &probe, bytes)))
            .unwrap()
    );
    assert!(!ping_probe::matches(ROUTER, destination, &probe, &echo));
    assert_eq!(ping_probe::remaining(1000, 1500, 100), 100);
    assert_eq!(ping_probe::remaining(1500, 1500, 100), 0);
}

#[test]
fn socket_queue_preserves_datagrams_and_copy_failure_is_retryable() {
    let socket = Sockets::new().open(Kind::Udp).unwrap();
    let peer = SocketAddrV4::new(ROUTER, 53);
    for i in 0..8 {
        assert!(socket.enqueue(peer, &[i]));
    }
    assert!(!socket.enqueue(peer, b"overflow"));
    assert_eq!(
        socket.receive::<()>(|_, _| Err(Errno::EFAULT)),
        Err(Errno::EFAULT)
    );
    for i in 0..8 {
        assert_eq!(
            socket.receive(|from, bytes| Ok((from, bytes.to_vec()))),
            Ok((peer, vec![i]))
        );
    }
    assert_eq!(socket.receive(|_, _| Ok(())), Err(Errno::EAGAIN));
}

#[test]
fn socket_port_releases_after_last_file_description_reference() {
    let mut stack = static_stack();
    let socket = stack.sockets.open(Kind::Udp).unwrap();
    let port = SocketAddrV4::new(HOST, 8000);
    stack.bind(&socket, port).unwrap();
    let table = FileTable::new();
    let fd = table
        .insert(OpenFile::new(socket, OpenFlags::READ_WRITE))
        .unwrap();
    let dup = table.dup(fd).unwrap();
    let child = table.fork();
    table.remove(fd).unwrap();
    table.remove(dup).unwrap();
    let next = stack.sockets.open(Kind::Udp).unwrap();
    assert_eq!(stack.bind(&next, port), Err(Errno::EADDRINUSE));
    drop(child);
    stack.bind(&next, port).unwrap();
}

#[test]
fn dns_matches_question_and_checks_compressed_names() {
    let name = Name::parse("ping.test").unwrap();
    let mut response = dns_wire::query(&name, 321).unwrap();
    response[2] = 0x81;
    response[3] = 0x80;
    response[7] = 1;
    let question_size = response.len();
    response.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 192, 0, 2, 8]);
    assert_eq!(
        dns_wire::answer(&response, 321, &name),
        Some(Answer::Address(Ipv4Addr::new(192, 0, 2, 8)))
    );
    assert_eq!(dns_wire::answer(&response, 322, &name), None);
    assert_eq!(
        dns_wire::answer(&response, 321, &Name::parse("pong.test").unwrap()),
        None
    );
    response[question_size + 1] = question_size as u8;
    assert_eq!(dns_wire::answer(&response, 321, &name), None);
    response[2] |= 2;
    response.truncate(question_size);
    assert_eq!(
        dns_wire::answer(&response, 321, &name),
        Some(Answer::Truncated)
    );
}

#[test]
fn dns_follows_only_aliases_of_the_requested_name() {
    let name = Name::parse("ping.test").unwrap();
    let target = Name::parse("target.test").unwrap();
    let mut response = dns_wire::query(&name, 2).unwrap();
    response[2] = 0x81;
    response[7] = 1;
    response.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 30, 0, 9]);
    response.extend_from_slice(b"\x06target\xc0\x11");
    assert_eq!(
        dns_wire::answer(&response, 2, &name),
        Some(Answer::Alias(target))
    );
    response.truncate(response.len() - 9);
    let idx = response.len() - 1;
    response[idx] = 2;
    response.extend_from_slice(&[0xc0, 12]);
    assert_eq!(dns_wire::answer(&response, 2, &name), None);
}

#[test]
fn tcp_c_socket_status_endpoints_and_connection_error() {
    let mut tcp = crate::net::tcp::Tcp::default();
    let socket = tcp.open().unwrap();
    let file = OpenFile::new(socket.clone(), OpenFlags::READ_WRITE | OpenFlags::NONBLOCK);
    file.set_status_flags(false, false).unwrap();
    assert!(!file.nonblocking());
    file.set_status_flags(true, false).unwrap();
    assert!(file.nonblocking());
    assert!(!tcp.reuseaddr(&socket, None));
    assert!(tcp.reuseaddr(&socket, Some(true)));
    let local = SocketAddrV4::new(HOST, 4242);
    tcp.bind(&socket, local, HOST, || Ok(1)).unwrap();
    assert_eq!(tcp.endpoints(&socket).unwrap(), (local, None));
    let other = tcp.open().unwrap();
    tcp.reuseaddr(&other, Some(true));
    assert_eq!(
        tcp.bind(&other, local, HOST, || Ok(2)),
        Err(Errno::EADDRINUSE)
    );
    let remote = SocketAddrV4::new(ROUTER, 443);
    assert_eq!(
        tcp.connect(&socket, remote, HOST, 0, || Ok(3)),
        Err(Errno::EINPROGRESS)
    );
    assert_eq!(tcp.endpoints(&socket).unwrap().1, None);
    tcp.poll(20_000, |_, _| true);
    assert_eq!(tcp.endpoints(&socket).unwrap().1, None);
    assert_eq!(tcp.socket_error(&socket), Errno::ETIMEDOUT as i32);
    assert_eq!(tcp.socket_error(&socket), 0);
    assert_eq!(tcp.write(&socket, b"x"), Err(Errno::ETIMEDOUT));
}
