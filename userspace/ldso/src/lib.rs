//! Loader policy and relocation arithmetic shared with host tests.
#![no_std]
extern crate alloc;
use alloc::vec::Vec;

/// Both command-line and environment preloads pass the same secure-mode gate.
pub fn preload_names(list: &str, secure: bool) -> impl Iterator<Item = &str> {
    list.split(|c: char| c == ':' || c.is_ascii_whitespace() || c == '\x0b')
        .filter(move |name| !secure && !name.is_empty())
}

/// The global prefix precedes the local group during relocation. A global
/// caller can only continue in that prefix. A local caller skips the prefix
/// entirely, including duplicates appearing later in its dependency graph.
pub fn next_scope(globals: &[usize], local: &[usize], caller: usize) -> Option<Vec<usize>> {
    if let Some(pos) = globals.iter().position(|&id| id == caller) {
        return Some(globals[pos + 1..].to_vec());
    }
    let pos = local.iter().position(|&id| id == caller)?;
    Some(
        local[pos + 1..]
            .iter()
            .copied()
            .filter(|id| !globals.contains(id))
            .collect(),
    )
}

/// RELA addends represent signed machine words. The x86_64 ABI uses modular
/// arithmetic, in particular for offsets below the variant II thread pointer.
pub fn relocation(
    kind: u32,
    base: usize,
    symbol: usize,
    addend: usize,
    module: usize,
    static_offset: usize,
) -> Result<usize, &'static str> {
    match kind {
        1 | 17 => Ok(symbol.wrapping_add(addend)), // 64, DTPOFF64
        6 | 7 => Ok(symbol),                       // GLOB_DAT, JUMP_SLOT
        8 => Ok(base.wrapping_add(addend)),        // RELATIVE
        16 => Ok(module),                          // DTPMOD64
        18 if static_offset != 0 => Ok(symbol.wrapping_add(addend).wrapping_sub(static_offset)),
        18 => Err("late initial-exec TLS unsupported"),
        _ => Err("unsupported relocation"),
    }
}

/// Iterative postorder bounds stack use even for a long chain of libraries.
/// Already initialized objects have no pending dependencies.
pub fn init_order<'a>(
    root: usize,
    dependencies: impl Fn(usize) -> Option<&'a [usize]>,
) -> Vec<usize> {
    let mut order = Vec::new();
    let mut seen = Vec::new();
    let mut stack = alloc::vec![(root, false)];
    while let Some((id, expanded)) = stack.pop() {
        if expanded {
            order.push(id);
        } else if !seen.contains(&id)
            && let Some(deps) = dependencies(id)
        {
            seen.push(id);
            stack.push((id, true));
            stack.extend(deps.iter().rev().map(|&dep| (dep, false)));
        }
    }
    order
}

/// Only traditional LLD x86-64 PLT stubs are supported. Check both RIP-relative
/// references as well as the immediate relocation index consumed by PLT0.
fn disp(bytes: &[u8]) -> isize {
    i32::from_le_bytes(bytes.try_into().unwrap()) as isize
}

pub fn valid_stub(code: &[u8], stub: usize, offset: usize, index: usize) -> bool {
    code.len() == 16
        && code[..2] == [0xff, 0x25]
        && code[6] == 0x68
        && code[11] == 0xe9
        && disp(&code[7..11]) as usize == index
        && stub.checked_add_signed(disp(&code[2..6])) == Some(offset)
        && stub >= 6 + 16 * (index + 1)
        && disp(&code[12..16]) == -16 * (index as isize + 2)
}
pub fn valid_plt0(code: &[u8], start: usize, got: usize) -> bool {
    code.len() == 12
        && code[..2] == [0xff, 0x35]
        && code[6..8] == [0xff, 0x25]
        && (start + 6).checked_add_signed(disp(&code[2..6])) == Some(got + 8)
        && (start + 12).checked_add_signed(disp(&code[8..12])) == Some(got + 16)
}

#[derive(Default, Clone, Copy)]
pub struct Policy {
    pub secure: bool,
    pub now: bool,
    pub no_cache: bool,
}
impl Policy {
    pub fn lazy(&self, object_now: bool, request_now: bool) -> bool {
        !(self.secure || self.now || object_now || request_now)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_policy_and_layout() {
        let mut p = Policy::default();
        assert!(p.lazy(false, false));
        assert!(!p.lazy(true, false) && !p.lazy(false, true));
        p.now = true;
        assert!(!p.lazy(false, false));
        p.now = false;
        p.secure = true;
        assert!(!p.lazy(false, false));
        let stub = [
            0xff, 0x25, 0x2a, 0x26, 0, 0, 0x68, 0, 0, 0, 0, 0xe9, 0xe0, 0xff, 0xff, 0xff,
        ];
        assert!(valid_stub(&stub, 0x5786, 0x7db0, 0));
        assert!(!valid_stub(&stub, 0x5786, 0x7db0, 1));
        assert!(!valid_stub(&stub, 0x5786, 0x7db8, 0));
        let head = [0xff, 0x35, 0x2a, 0x26, 0, 0, 0xff, 0x25, 0x2c, 0x26, 0, 0];
        assert!(valid_plt0(&head, 0x5770, 0x7d98));
        assert!(!valid_plt0(&head, 0x5770, 0x7d90));
    }
    #[test]
    fn search_after_caller() {
        let global = &[1, 4, 2];
        let local = &[7, 3, 4, 6];
        assert_eq!(next_scope(global, local, 4).unwrap(), [2]);
        assert_eq!(next_scope(global, local, 3).unwrap(), [6]);
        assert!(next_scope(global, local, 2).unwrap().is_empty());
        assert!(next_scope(global, local, 5).is_none());
    }

    #[test]
    fn preload_policy() {
        let list = " :a.so:: b.so\t./c.so\n";
        assert_eq!(
            preload_names(list, false).collect::<Vec<_>>(),
            ["a.so", "b.so", "./c.so"]
        );
        assert_eq!(preload_names(list, true).count(), 0);
    }

    #[test]
    fn cycles_diamonds_and_live_dependencies() {
        let deps: &[&[usize]] = &[&[1, 2], &[3], &[3, 4], &[1], &[]];
        assert_eq!(init_order(0, |id| Some(deps[id])), [3, 1, 4, 2, 0]);
        assert_eq!(
            init_order(0, |id| (id != 3).then_some(deps[id])),
            [1, 4, 2, 0]
        );
    }

    #[test]
    fn eager_relocations_and_negative_tls_offsets() {
        let resolve = |kind| relocation(kind, 0x4000, 0x110, usize::MAX, 7, 0x200);
        assert_eq!(resolve(8), Ok(0x3fff));
        assert_eq!(resolve(7), Ok(0x110));
        assert_eq!(resolve(1), Ok(0x10f));
        assert_eq!(resolve(16), Ok(7));
        assert_eq!(resolve(17), Ok(0x10f));
        assert_eq!(resolve(18), Ok((-241isize) as usize));
        assert!(relocation(18, 0, 0, 0, 1, 0).is_err());
        assert!(resolve(37).is_err());
    }
}

pub fn audit_names(list: &str, secure: bool) -> impl Iterator<Item = &str> {
    list.split(':').filter(move |s| !secure && !s.is_empty())
}
pub fn audit_version(v: u32) -> bool {
    matches!(v, 1 | 2)
}

#[test]
fn auditor_policy() {
    assert_eq!(audit_names("a::b", false).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(audit_names("a:b", true).count(), 0);
    assert!(audit_version(1) && audit_version(2) && !audit_version(0) && !audit_version(3));
}

/// First fit in sorted half-open ranges of Variant II TLS offsets.
pub fn static_slot(
    base: usize,
    reserve: usize,
    size: usize,
    align: usize,
    ranges: &[(usize, usize)],
) -> Option<(usize, usize)> {
    if size == 0 || !align.is_power_of_two() {
        return None;
    }
    let mut start = base;
    for (i, &(lo, hi)) in ranges.iter().enumerate() {
        let end = start.checked_add(size)?.checked_next_multiple_of(align)?;
        if end <= lo {
            return Some((i, end));
        }
        start = hi;
    }
    let end = start.checked_add(size)?.checked_next_multiple_of(align)?;
    (end <= base.checked_add(reserve)?).then_some((ranges.len(), end))
}
#[test]
fn late_tls_ranges() {
    assert_eq!(static_slot(17, 64, 9, 16, &[]), Some((0, 32)));
    assert_eq!(static_slot(17, 64, 9, 16, &[(23, 32)]), Some((1, 48)));
    assert_eq!(static_slot(17, 64, 9, 16, &[(39, 48)]), Some((0, 32)));
    assert_eq!(static_slot(17, 64, 65, 1, &[]), None);
    assert_eq!(static_slot(17, 64, usize::MAX, 8, &[]), None);
}
