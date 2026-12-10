#[cfg(test)]
use crate::ssh_exchange_tests::{crypto, libsaeos, stream, transport, wire};
#[cfg(not(test))]
use crate::{crypto, stream, transport, wire};
use alloc::vec::Vec;
use crypto::{Secret, SigningKey};
use libsaeos::{Errno, Result, time};
use stream::Bytes;
use transport::Entropy;

#[derive(Default)]
pub struct Exchange {
    peer: Vec<u8>,
    server: Option<Vec<u8>>,
    session: Option<[u8; 32]>,
}

impl Exchange {
    pub fn session(&self) -> Option<&[u8; 32]> {
        self.session.as_ref()
    }

    pub fn ready(&self) -> bool {
        self.session.is_some() && self.server.is_none()
    }

    pub fn begin(&mut self, ident: &[u8], entropy: &mut Entropy) -> Result<Bytes> {
        let initial = self.session.is_none();
        let now = time::now();
        if self.server.is_some() || !wire::ident_valid(ident) || (!initial && ident != self.peer) {
            return Err(Errno::EINVAL);
        }
        // A peer may immediately rekey after draining queued channel data.
        // Elapsed time is not a protocol validity check; server.is_some()
        // already prevents overlapping exchanges on this connection.
        self.peer = ident.to_vec();
        let mut cookie = [0; 16];
        entropy.fill(&mut cookie, now + time::NANOS_PER_SECOND)?;
        let proposal = wire::proposal(&cookie, initial);
        self.server = Some(proposal.clone());
        Ok(Bytes(proposal))
    }

    pub fn finish(
        &mut self,
        peer_proposal: &[u8],
        point: &[u8; 32],
        host: &SigningKey,
        entropy: &mut Entropy,
    ) -> Result<Bytes> {
        let proposal = self.server.take().ok_or(Errno::EINVAL)?;
        wire::negotiate(peer_proposal, self.session.is_none()).ok_or(Errno::EINVAL)?;
        let now = time::now();
        let mut scalar = Secret::new([0; 32]);
        entropy.fill(scalar.as_mut_bytes(), now + time::NANOS_PER_SECOND)?;
        let server_point = crypto::x25519_public(scalar.as_bytes());
        let shared = Secret::new(crypto::x25519(scalar.as_bytes(), point).ok_or(Errno::EINVAL)?);
        let public = wire::key_blob(&host.public);

        let mut transcript = Vec::new();
        for field in [
            &self.peer,
            wire::IDENT,
            peer_proposal,
            &proposal,
            &public,
            point,
            &server_point,
        ] {
            wire::string(&mut transcript, field);
        }
        let mut encoded = Bytes(Vec::with_capacity(37));
        wire::mpint(&mut encoded.0, shared.as_bytes());
        let hash = crypto::sha256(&[&transcript, &encoded.0]);
        let session = *self.session.get_or_insert(hash);
        let mut reply = Bytes(Vec::with_capacity(320));
        for letter in *b"CD" {
            let first = Secret::new(crypto::sha256(&[&encoded.0, &hash, &[letter], &session]));
            let second = Secret::new(crypto::sha256(&[&encoded.0, &hash, first.as_bytes()]));
            reply.0.extend_from_slice(first.as_bytes());
            reply.0.extend_from_slice(second.as_bytes());
        }
        reply.0.push(31);
        wire::string(&mut reply.0, &public);
        wire::string(&mut reply.0, &server_point);
        let mut signature = Vec::new();
        wire::string(&mut signature, wire::KEY_ALG);
        wire::string(&mut signature, &host.sign(&hash));
        wire::string(&mut reply.0, &signature);
        Ok(reply)
    }
}
