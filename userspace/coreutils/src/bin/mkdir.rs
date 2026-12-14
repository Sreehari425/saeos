//! Create directories and optionally any missing parents.

#![no_std]
#![no_main]

use libsaeos::errno::{Errno, Result};
use libsaeos::{Args, entry, fs};

entry!(main);

fn create(path: &str, parents: bool) -> Result<()> {
    if parents {
        for (end, _) in path.match_indices('/') {
            if end != 0 {
                create_one(&path[..end], true)?;
            }
        }
    }
    create_one(path, parents)
}

fn create_one(path: &str, parents: bool) -> Result<()> {
    if parents && fs::metadata(path).is_ok_and(|meta| meta.file_type == fs::FileType::Directory) {
        return Ok(());
    }
    match fs::create_dir(path) {
        Err(Errno::EEXIST)
            if parents && fs::metadata(path)?.file_type == fs::FileType::Directory =>
        {
            Ok(())
        }
        result => result,
    }
}

fn main(_args: Args) -> i32 {
    let arguments = coreutils::arguments();
    let (parents, operands) = match arguments.as_slice() {
        ["-p", "--", rest @ ..] | ["-p", rest @ ..] => (true, rest),
        ["--", rest @ ..] | rest => (false, rest),
    };
    let mut status = 0;
    for path in operands {
        if let Err(error) = create(path, parents) {
            status = coreutils::report("mkdir", path, error);
        }
    }
    status
}
