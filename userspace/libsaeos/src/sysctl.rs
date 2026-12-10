//! Runtime kernel settings. Loading reports each error and keeps valid updates.
pub use crate::sysctl_parse::{assignment, path};
use crate::{Errno, Result, fs, io::File};
use alloc::{format, string::String, vec::Vec};

pub fn read(key: &str) -> Result<String> {
    fs::read_to_string(&path(key).map_err(|_| Errno::EINVAL)?)
}
pub fn write(key: &str, value: &str) -> Result<()> {
    if value.len() > crate::sysctl_parse::MAX_VALUE {
        return Err(Errno::E2BIG);
    }
    // One complete write. A short control write is an error, never a continuation.
    let mut file = File::open_read_write(&path(key).map_err(|_| Errno::EINVAL)?)?;
    let value = if value.is_empty() { "\n" } else { value };
    if file.write(value.as_bytes())? != value.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}
/// Missing files are errors here; init separately chooses to use defaults.
pub fn load(file: &str, mut report: impl FnMut(usize, &str, Errno)) -> Result<()> {
    let mut input = File::open(file)?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let count = input.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        if data.len() + count > crate::sysctl_parse::MAX_FILE {
            return Err(Errno::E2BIG);
        }
        data.extend_from_slice(&chunk[..count]);
    }
    let text = core::str::from_utf8(&data).map_err(|_| Errno::EINVAL)?;
    crate::sysctl_parse::apply(text, write, &mut report, Errno::EINVAL)
}
pub fn keys() -> Result<Vec<String>> {
    fn visit(path: &str, prefix: &str, output: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let key = if prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{prefix}.{}", entry.name)
            };
            let child = format!("{path}/{}", entry.name);
            if fs::metadata(&child)?.file_type == fs::FileType::Directory {
                visit(&child, &key, output)?;
            } else {
                output.push(key);
            }
        }
        Ok(())
    }
    let mut output = Vec::new();
    visit("/proc/sys", "", &mut output)?;
    output.sort();
    Ok(output)
}
