//! Anchor relative syscall paths at the current directory. The VFS walks
//! each component and checks search permissions before interpreting dots.

use alloc::string::String;

pub fn resolve(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        String::from(path)
    } else {
        alloc::format!("{}/{path}", cwd.trim_end_matches('/'))
    }
}
