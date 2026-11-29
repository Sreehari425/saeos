//! Broker-side state. A worker cannot advance it by reporting its own result.

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Authenticating,
    Authorized,
    Shell,
}

#[derive(Default)]
pub struct Privilege {
    phase: Phase,
    requests: u8,
    failures: u8,
}

pub const REJECTED: u8 = 0;
pub const PERMITTED: u8 = 1;
pub const LAST_REJECTION: u8 = 2;
const ATTEMPTS: u8 = 3;
const MAX_AUTH_REQUESTS: u8 = 16;

impl Privilege {
    pub fn authentication_request(&mut self, exchanged: bool) -> bool {
        if !exchanged || self.phase != Phase::Authenticating || self.exhausted() {
            return false;
        }
        self.requests += 1;
        true
    }

    pub fn key_probe(&self, allowed: bool) -> u8 {
        if allowed && !self.exhausted() {
            PERMITTED
        } else if self.exhausted() {
            LAST_REJECTION
        } else {
            REJECTED
        }
    }

    pub fn authentication_result(&mut self, granted: bool) -> u8 {
        if granted {
            self.phase = Phase::Authorized;
            PERMITTED
        } else {
            self.failures += 1;
            self.key_probe(false)
        }
    }

    pub fn start_shell(&mut self, exchanged: bool) -> bool {
        if !exchanged || self.phase != Phase::Authorized {
            return false;
        }
        self.phase = Phase::Shell;
        true
    }

    pub fn started_shell(&self) -> bool {
        self.phase == Phase::Shell
    }

    fn exhausted(&self) -> bool {
        self.requests >= MAX_AUTH_REQUESTS || self.failures >= ATTEMPTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_authentication_requests_cannot_start_or_claim_a_shell() {
        let mut privilege = Privilege::default();
        assert!(!privilege.authentication_request(false));
        assert!(!privilege.start_shell(true));
        assert!(!privilege.started_shell());
        assert!(privilege.authentication_request(true));
        assert_eq!(privilege.key_probe(true), PERMITTED);
        assert!(!privilege.start_shell(true));
        assert!(!privilege.started_shell());
        assert!(privilege.authentication_request(true));
        assert_eq!(privilege.authentication_result(true), PERMITTED);
        assert!(!privilege.authentication_request(true));
        assert!(!privilege.start_shell(false));
        assert!(privilege.start_shell(true));
        assert!(privilege.started_shell());
        assert!(!privilege.start_shell(true));
    }

    #[test]
    fn repeated_denials_exhaust_the_connection() {
        let mut privilege = Privilege::default();
        for response in [REJECTED, REJECTED, LAST_REJECTION] {
            assert!(privilege.authentication_request(true));
            assert_eq!(privilege.authentication_result(false), response);
        }
        assert!(!privilege.authentication_request(true));
        assert!(!privilege.start_shell(true));
    }
}
