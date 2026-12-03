//! VirtIO GPU control headers and completion validation.

pub(super) const HEADER_SIZE: u32 = 24;
pub(super) const FENCE: u32 = 1;

#[derive(Clone, Copy)]
pub(super) struct Response {
    pub kind: u32,
    pub size: u32,
}

impl Response {
    pub const fn new(kind: u32, payload_size: u32) -> Self {
        Self {
            kind,
            size: HEADER_SIZE + payload_size,
        }
    }
}

pub(super) struct Completion {
    pub descriptor: u32,
    pub len: u32,
    pub kind: u32,
    pub flags: u32,
    pub fence: u64,
    pub context: u32,
}

impl Completion {
    pub fn validate(
        &self,
        expected: Response,
        fence: u64,
        context: u32,
    ) -> Result<(), &'static str> {
        if self.descriptor != 0 || self.len < HEADER_SIZE || self.len > expected.size {
            return Err("invalid VirtIO GPU completion descriptor or length");
        }
        if self.flags != FENCE || self.fence != fence || self.context != context {
            return Err("invalid VirtIO GPU completion fence");
        }
        if self.kind != expected.kind || self.len != expected.size {
            return Err("unexpected VirtIO GPU control response");
        }
        Ok(())
    }
}
