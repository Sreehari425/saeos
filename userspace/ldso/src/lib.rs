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

#[cfg(test)]
mod tests {
    use super::*;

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
