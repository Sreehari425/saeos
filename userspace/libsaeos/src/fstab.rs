//! `/etc/fstab` parser shared by `/sbin/init` and `/bin/mount`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FstabEntry {
    pub source: String,
    pub target: String,
    pub fstype: String,
    pub read_only: bool,
    pub noauto: bool,
    pub nofail: bool,
}

/// Parse an `/etc/fstab`-formatted document.
///
/// Format per line (comments starting with `#` and blank lines ignored):
/// `<source> <target> <fstype> [options] [dump] [pass]`
pub fn parse(contents: &str) -> Vec<FstabEntry> {
    let mut entries = Vec::new();
    for raw_line in contents.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(source), Some(target), Some(fstype)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let options = fields.next().unwrap_or("defaults");
        let mut read_only = false;
        let mut noauto = false;
        let mut nofail = false;
        for opt in options.split(',') {
            match opt.trim() {
                "ro" => read_only = true,
                "rw" => read_only = false,
                "noauto" => noauto = true,
                "nofail" => nofail = true,
                _ => {}
            }
        }
        entries.push(FstabEntry {
            source: source.to_string(),
            target: target.to_string(),
            fstype: fstype.to_string(),
            read_only,
            noauto,
            nofail,
        });
    }
    entries
}
