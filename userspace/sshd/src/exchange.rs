use crate::crypto::{self, Secret, SigningKey};
use crate::stream::Bytes;
use crate::transport::Entropy;
use crate::wire;
use alloc::vec::Vec;
use libsaeos::{Errno, Result, time};

#[derive(Default)]
pub struct Exchange {
    peer: Vec<u8>,
    server: Option<Vec<u8>>,
    session: Option<[u8; 32]>,
    last: u64,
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
        if self.server.is_some()
            || !wire::ident_valid(ident)
            || (!initial && (ident != self.peer || now - self.last < 50_000_000))
        {
            return Err(Errno::EINVAL);
        }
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
        let mut scalar = Secret([0; 32]);
        entropy.fill(&mut scalar.0, now + time::NANOS_PER_SECOND)?;
        let server_point = crypto::x25519_public(&scalar.0);
        let shared = Secret(crypto::x25519(&scalar.0, point).ok_or(Errno::EINVAL)?);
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
        wire::mpint(&mut encoded.0, &shared.0);
        let hash = crypto::sha256(&[&transcript, &encoded.0]);
        let session = *self.session.get_or_insert(hash);
        let mut reply = Bytes(Vec::with_capacity(320));
        for letter in *b"CD" {
            let first = Secret(crypto::sha256(&[&encoded.0, &hash, &[letter], &session]));
            let second = Secret(crypto::sha256(&[&encoded.0, &hash, &first.0]));
            reply.0.extend_from_slice(&first.0);
            reply.0.extend_from_slice(&second.0);
        }
        reply.0.push(31);
        wire::string(&mut reply.0, &public);
        wire::string(&mut reply.0, &server_point);
        let mut signature = Vec::new();
        wire::string(&mut signature, wire::KEY_ALG);
        wire::string(&mut signature, &host.sign(&hash));
        wire::string(&mut reply.0, &signature);
        self.last = now;
        Ok(reply)
    }
}
