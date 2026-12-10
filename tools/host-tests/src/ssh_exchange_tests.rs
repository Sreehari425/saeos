//! Exercise the production broker exchange with deterministic time and entropy.
use crate::{ssh_crypto as crypto, ssh_wire as wire};

mod libsaeos {
    #[derive(Debug, PartialEq, Eq)]
    pub struct Errno;
    impl Errno {
        pub const EINVAL: Self = Self;
    }
    pub type Result<T> = core::result::Result<T, Errno>;
    pub mod time {
        pub const NANOS_PER_SECOND: u64 = 1_000_000_000;
        // Every exchange completes at the same instant. No timing flakiness.
        pub fn now() -> u64 {
            NANOS_PER_SECOND
        }
    }
}

mod stream {
    pub struct Bytes(pub Vec<u8>);
    impl Drop for Bytes {
        fn drop(&mut self) {
            super::crypto::wipe(&mut self.0);
        }
    }
}

mod transport {
    pub struct Entropy(u8);
    impl Entropy {
        pub fn new() -> Self {
            Self(1)
        }
        pub fn fill(&mut self, bytes: &mut [u8], _: u64) -> super::libsaeos::Result<()> {
            for byte in bytes {
                *byte = self.0;
                self.0 = self.0.wrapping_add(1);
            }
            Ok(())
        }
    }
}

#[path = "../../../userspace/sshd/src/exchange.rs"]
mod exchange;

fn client_proposal(initial: bool) -> Vec<u8> {
    let mut proposal = wire::proposal(&[7; 16], initial);
    if initial {
        let offset = proposal.windows(5).position(|s| s == b"s-v00").unwrap();
        proposal[offset] = b'c';
    }
    proposal
}

#[test]
fn ssh_back_to_back_rekeys_do_not_disconnect_or_change_session_id() {
    let mut exchange = exchange::Exchange::default();
    let mut entropy = transport::Entropy::new();
    let host = crypto::SigningKey::new(&[0x42; 32]);
    let point = crypto::x25519_public(&[0x24; 32]);
    let mut session = None;
    for round in 0..4 {
        assert_eq!(exchange.ready(), round != 0);
        exchange.begin(wire::IDENT, &mut entropy).unwrap();
        assert!(!exchange.ready());
        // An overlapping exchange is still forbidden.
        assert!(exchange.begin(wire::IDENT, &mut entropy).is_err());
        let reply = exchange
            .finish(&client_proposal(round == 0), &point, &host, &mut entropy)
            .unwrap();
        assert_eq!(reply.0[128], 31);
        assert!(exchange.ready());
        let current = *exchange.session().unwrap();
        assert_eq!(*session.get_or_insert(current), current);
        // Removing the timing gate must not allow identity changes.
        assert!(exchange.begin(b"SSH-2.0-other", &mut entropy).is_err());
        assert!(exchange.ready());
    }
}
