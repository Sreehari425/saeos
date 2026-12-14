//! Standalone invocation of the interpreter and its inspection-only ldd copy.
use super::*;
use object::{Object, Program};
use startinfo::StartInfo;

const USAGE: &str = "usage: ld-saeos-x86_64.so.1 [--list|--list-versions] [--library-path PATH] [--preload LIST] [--audit LIST] [--] PROGRAM [ARGS...]";

pub fn run(
    state: &mut State,
    stack: *mut u64,
    info: StartInfo,
    base: usize,
) -> Result<(Object, usize)> {
    let invoked = string(info.aux(31).ok_or("missing executable path")? as *const u8)?;
    let ldd = invoked.rsplit('/').next() == Some("ldd");
    let arg = |index: usize| {
        if index >= info.argc {
            return Err(String::from(USAGE));
        }
        string(unsafe { *info.argv.add(index) })
    };
    let mut index = 1;
    let mut list = ldd;
    let mut versions = false;
    if ldd {
        if info.argc == 3 && arg(1)? == "-v" {
            versions = true;
            index += 1;
        } else if info.argc != 2 {
            return Err("usage: ldd [-v] FILE".into());
        }
    } else {
        loop {
            match arg(index)?.as_str() {
                "--list" => list = true,
                "--list-versions" => {
                    list = true;
                    versions = true;
                }
                "--audit" => {
                    index += 1;
                    state.request(&arg(index)?, true);
                }
                "--preload" => {
                    index += 1;
                    state.preload(&arg(index)?, true);
                }
                "--library-path" => {
                    index += 1;
                    let path = arg(index)?;
                    if !state.policy.secure {
                        state.search = path;
                    }
                }
                "--" => {
                    index += 1;
                    break;
                }
                "--help" => {
                    output(1, USAGE);
                    output(
                        1,
                        "\n  --list-versions      Inspect version requirements and definitions\n  --list               List dependencies without running PROGRAM\n  --library-path PATH  Use colon-separated PATH instead of LD_LIBRARY_PATH\n  --audit LIST         Audit with colon-separated modules\n  --preload LIST       Load colon- or space-separated libraries for this run\n",
                    );
                    exit(0)
                }
                option if option.starts_with('-') => {
                    return Err(format!("unknown option {option}\n{USAGE}"));
                }
                _ => break,
            }
            index += 1;
        }
    }
    let path = arg(index)?;
    if list {
        if index + 1 != info.argc {
            return Err(USAGE.into());
        }
        state.inspect(path, versions, base, info.aux(33).map(|v| v as usize))?;
        exit(0)
    }
    let program = Object::program(path)?;
    // SAFETY: boot supplies the original writable kernel stack. Only the
    // prefix before PROGRAM is removed, leaving all string storage intact.
    unsafe { prepare_stack(stack, info, index, base, &program) };
    Ok((program.object, program.entry))
}

unsafe fn prepare_stack(
    stack: *mut u64,
    info: StartInfo,
    skip: usize,
    base: usize,
    program: &Program,
) {
    unsafe {
        let target = *info.argv.add(skip);
        let mut aux = info.auxv.cast_mut();
        while (*aux)[0] != 0 {
            let [key, value] = *aux;
            (*aux)[1] = match key {
                3 => program.phdr as u64,
                4 => saeos_elf::PHENT as u64,
                5 => program.phnum as u64,
                7 => base as u64,
                9 => program.entry as u64,
                31 => target as u64,
                _ => value,
            };
            aux = aux.add(1);
        }
        // Slide argv, envp and auxv together to retain the original aligned rsp.
        let src = stack.add(1 + skip);
        let words = aux.add(1).cast::<u64>().offset_from_unsigned(src);
        ptr::copy(src, stack.add(1), words);
        *stack = (info.argc - skip) as u64;
    }
}
