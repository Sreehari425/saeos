//! Typed runtime control registration. Mutation remains in subsystem setters.
use crate::fs::procfs::{Entry, Generator, Setter};
use crate::fs::{Errno, FsResult};
use alloc::vec::Vec;

pub enum ValueType {
    Boolean,
    Unsigned { min: usize, max: usize },
    Text,
}
pub struct Setting {
    pub name: &'static str,
    pub kind: ValueType,
    pub read: Generator,
    pub write: Setter,
}
#[derive(Default)]
pub struct Registry {
    settings: Vec<Setting>,
}
impl Registry {
    pub fn register(&mut self, setting: Setting) -> FsResult<()> {
        if setting.name.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }) {
            return Err(Errno::EINVAL);
        }
        if self.settings.iter().any(|s| {
            s.name == setting.name
                || s.name
                    .strip_prefix(setting.name)
                    .is_some_and(|tail| tail.starts_with('.'))
                || setting
                    .name
                    .strip_prefix(s.name)
                    .is_some_and(|tail| tail.starts_with('.'))
        }) {
            return Err(Errno::EEXIST);
        }
        self.settings.push(setting);
        Ok(())
    }
    pub fn into_entry(self) -> Entry {
        fn insert(entries: &mut Vec<(&'static str, Entry)>, name: &'static str, value: Entry) {
            if let Some((head, tail)) = name.split_once('.') {
                if let Some((_, Entry::Directory(children))) =
                    entries.iter_mut().find(|(n, _)| *n == head)
                {
                    insert(children, tail, value);
                } else {
                    let mut children = Vec::new();
                    insert(&mut children, tail, value);
                    entries.push((head, Entry::Directory(children)));
                }
            } else {
                entries.push((name, value));
            }
        }
        let mut entries = Vec::new();
        for setting in self.settings {
            let handler = setting.write;
            let kind = setting.kind;
            let write = alloc::sync::Arc::new(move |bytes: &[u8]| {
                let text = core::str::from_utf8(bytes)
                    .map_err(|_| Errno::EINVAL)?
                    .trim_ascii();
                match kind {
                    ValueType::Boolean if !matches!(text, "0" | "1") => return Err(Errno::EINVAL),
                    ValueType::Unsigned { min, max } => {
                        if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
                            return Err(Errno::EINVAL);
                        }
                        let n = text.parse::<usize>().map_err(|_| Errno::ERANGE)?;
                        if !(min..=max).contains(&n) {
                            return Err(Errno::ERANGE);
                        }
                    }
                    _ => {}
                }
                handler(bytes)
            });
            insert(
                &mut entries,
                setting.name,
                Entry::Setting {
                    read: setting.read,
                    write,
                },
            );
        }
        Entry::Directory(entries)
    }
}
