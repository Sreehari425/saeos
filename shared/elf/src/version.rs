//! GNU ELF64 version records. All links are relative to their containing record.
pub const VERSYM: usize = 0x6ffffff0;
pub const VERDEF: usize = 0x6ffffffc;
pub const VERDEFNUM: usize = 0x6ffffffd;
pub const VERNEED: usize = 0x6ffffffe;
pub const VERNEEDNUM: usize = 0x6fffffff;
pub const HIDDEN: u16 = 0x8000;
pub const BASE: u16 = 1;
pub const WEAK: u16 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Verdef {
    pub revision: u16,
    pub flags: u16,
    pub index: u16,
    pub count: u16,
    pub hash: u32,
    pub aux: u32,
    pub next: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Verdaux {
    pub name: u32,
    pub next: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Verneed {
    pub revision: u16,
    pub count: u16,
    pub file: u32,
    pub aux: u32,
    pub next: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vernaux {
    pub hash: u32,
    pub flags: u16,
    pub index: u16,
    pub name: u32,
    pub next: u32,
}

pub fn advance<T>(at: usize, link: u32, more: bool) -> Option<usize> {
    if !more {
        return (link == 0).then_some(at);
    }
    if (link as usize) < size_of::<T>() || !link.is_multiple_of(4) {
        return None;
    }
    at.checked_add(link as usize)
}

pub fn matches(
    index: u16,
    requested: Option<&str>,
    offered: Option<&str>,
    interpose: bool,
) -> bool {
    if index == 0 {
        return false;
    }
    match requested {
        None => index & HIDDEN == 0,
        Some(name) => offered.map_or(interpose && index == 1, |v| v == name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checked_links() {
        assert_eq!(advance::<Verdef>(4, 20, true), Some(24));
        for link in [0, 4, 21] {
            assert!(advance::<Verdef>(0, link, true).is_none());
        }
        assert!(advance::<Verneed>(usize::MAX, 16, true).is_none());
        assert!(advance::<Vernaux>(0, 16, false).is_none());
    }
    #[test]
    fn matching() {
        let old = Some("V1");
        assert!(!matches(HIDDEN | 2, None, old, false));
        assert!(matches(HIDDEN | 2, old, old, false));
        assert!(!matches(3, old, Some("V2"), true));
        assert!(matches(1, old, None, true));
        assert!(!matches(1, old, None, false));
        assert!(!matches(0, None, None, true));
    }
}
