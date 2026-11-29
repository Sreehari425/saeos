//! Unprivileged SSH protocol endpoint and authentication request decoder.
use crate::channel;
use crate::ipc;
use crate::policy::{MAX_PASSWORD, MAX_USER};
use crate::privilege::{LAST_REJECTION, PERMITTED, REJECTED};
use crate::stream::Bytes;
use crate::transport::Transport;
use crate::wire::{self, Reader};
use libsaeos::{Errno, Result, process, time};

pub fn run(
    uid: u32,
    gid: u32,
    socket: u32,
    master: u32,
    request: u32,
    reply: u32,
    methods: &[u8],
) -> Result<()> {
    if process::uid() != 0 || uid == 0 || gid == 0 {
        return Err(Errno::EPERM);
    }
    process::set_groups(&[])?;
    process::set_gid(gid)?;
    process::set_uid(uid)?;
    let auth_until = time::now() + 30 * time::NANOS_PER_SECOND;
    let mut transport = Transport::connect(socket, request, reply, auth_until)?;
    authenticate(&mut transport, methods, auth_until)?;
    channel::serve(transport, master, time::now() + 15 * time::NANOS_PER_SECOND)
}

fn authenticate(transport: &mut Transport, methods: &[u8], deadline: u64) -> Result<()> {
    let request = transport.receive_until(deadline)?;
    let mut packet = Reader::new(&request.0);
    if packet.byte() != Some(5)
        || packet.string(64) != Some(b"ssh-userauth")
        || packet.end().is_none()
    {
        return Err(Errno::EINVAL);
    }
    let mut response = alloc::vec![6];
    wire::string(&mut response, b"ssh-userauth");
    transport.send(&response, deadline)?;
    transport.flush_until(deadline)?;
    for _ in 0..24 {
        let request = transport.receive_until(deadline)?;
        let mut packet = Reader::new(&request.0);
        if packet.byte() != Some(50) {
            return Err(Errno::EINVAL);
        }
        let user = packet.string(MAX_USER).ok_or(Errno::EINVAL)?;
        if packet.string(64) != Some(b"ssh-connection") {
            return Err(Errno::EINVAL);
        }
        let method = packet.string(64).ok_or(Errno::EINVAL)?;
        let result = match method {
            b"publickey" => public_key(transport, user, &mut packet, deadline)?,
            b"password" => password(transport, user, &mut packet, deadline)?,
            _ => Authentication::Rejected,
        };
        match result {
            Authentication::Accepted => {
                transport.send(&[52], deadline)?;
                return transport.flush_until(deadline);
            }
            Authentication::Probe => {}
            Authentication::Rejected | Authentication::FinalRejection => {
                let mut response = alloc::vec![51];
                wire::string(&mut response, methods);
                response.push(0); // Partial success.
                transport.send(&response, deadline)?;
                if matches!(result, Authentication::FinalRejection) {
                    let mut disconnect = alloc::vec![1];
                    wire::number(&mut disconnect, 14); // no more authentication methods
                    wire::string(&mut disconnect, b"Authentication failed");
                    wire::string(&mut disconnect, b"");
                    transport.send(&disconnect, deadline)?;
                    transport.flush_until(deadline)?;
                    return Err(Errno::EACCES);
                }
            }
        }
        transport.flush_until(deadline)?;
    }
    Err(Errno::EACCES)
}

enum Authentication {
    Accepted,
    Probe,
    Rejected,
    FinalRejection,
}

fn response(response: &Bytes) -> Result<Authentication> {
    match response.0.as_slice() {
        [PERMITTED] => Ok(Authentication::Accepted),
        [LAST_REJECTION] => Ok(Authentication::FinalRejection),
        [REJECTED] => Ok(Authentication::Rejected),
        _ => Err(Errno::EIO),
    }
}

fn public_key(
    transport: &mut Transport,
    user: &[u8],
    packet: &mut Reader<'_>,
    deadline: u64,
) -> Result<Authentication> {
    let signed = packet.boolean().ok_or(Errno::EINVAL)?;
    if packet.string(128) != Some(wire::KEY_ALG) {
        return Ok(Authentication::Rejected);
    }
    let key = packet.string(128).ok_or(Errno::EINVAL)?;
    if wire::public_key(key).is_none() {
        return Ok(Authentication::Rejected);
    }
    let signature = if signed {
        let blob = packet.string(128).ok_or(Errno::EINVAL)?;
        let Some(signature) = wire::signature(blob) else {
            return Ok(Authentication::Rejected);
        };
        Some(signature)
    } else {
        None
    };
    packet.end().ok_or(Errno::EINVAL)?;
    let mut message = alloc::vec![ipc::AUTH_KEY];
    wire::string(&mut message, user);
    wire::string(&mut message, key);
    message.push(u8::from(signed));
    if let Some(signature) = signature {
        message.extend_from_slice(signature);
    }
    let result = response(&transport.broker(&message, deadline)?)?;
    if !signed && matches!(result, Authentication::Accepted) {
        let mut reply = alloc::vec![60];
        wire::string(&mut reply, wire::KEY_ALG);
        wire::string(&mut reply, key);
        transport.send(&reply, deadline)?;
        return Ok(Authentication::Probe);
    }
    Ok(result)
}

fn password(
    transport: &Transport,
    user: &[u8],
    packet: &mut Reader<'_>,
    deadline: u64,
) -> Result<Authentication> {
    if packet.boolean() != Some(false) {
        return Ok(Authentication::Rejected);
    }
    let Some(candidate) = packet.string(MAX_PASSWORD) else {
        return Ok(Authentication::Rejected);
    };
    packet.end().ok_or(Errno::EINVAL)?;
    let mut ipc = Bytes(alloc::vec![ipc::AUTH_PASSWORD]);
    ipc.0.reserve(8 + user.len() + candidate.len());
    wire::string(&mut ipc.0, user);
    wire::string(&mut ipc.0, candidate);
    response(&transport.broker(&ipc.0, deadline)?)
}
