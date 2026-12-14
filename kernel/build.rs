use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = env::var("TARGET").unwrap_or_default();
    let arch_dir = manifest_dir.join("src/arch/x86_64");
    let context_dir = arch_dir.join("context");

    println!("cargo:rerun-if-changed=src/arch/x86_64/boot.asm");
    println!("cargo:rerun-if-changed=src/arch/x86_64/ap_trampoline.asm");
    println!("cargo:rerun-if-changed=src/arch/x86_64/linker.ld");
    println!("cargo:rerun-if-changed=src/arch/x86_64/context/switch.asm");
    println!("cargo:rerun-if-changed=src/arch/x86_64/context/interrupt.asm");
    println!("cargo:rerun-if-changed=vdso/vdso.rs");
    println!("cargo:rerun-if-changed=vdso/vdso.ld");
    println!("cargo:rerun-if-changed=vdso/vdso.version");
    println!("cargo:rerun-if-changed=../shared/vdso-abi/src/lib.rs");

    let (nasm_format, object_extension) = match target.as_str() {
        "x86_64-unknown-none" => ("elf64", "o"),
        "x86_64-unknown-uefi" => ("win64", "obj"),
        _ => return,
    };

    build_vdso(&manifest_dir, &out_dir);

    for source in ["switch.asm", "interrupt.asm"] {
        let source_path = context_dir.join(source);
        let object_path = out_dir.join(source.replace(".asm", object_extension));
        assemble_nasm(nasm_format, &source_path, &object_path);
        println!("cargo:rustc-link-arg={}", object_path.display());
    }

    let trampoline_bin = out_dir.join("ap_trampoline.bin");
    assemble_nasm("bin", &arch_dir.join("ap_trampoline.asm"), &trampoline_bin);

    if target == "x86_64-unknown-none" {
        let boot_obj = out_dir.join("boot.o");
        assemble_nasm(nasm_format, &arch_dir.join("boot.asm"), &boot_obj);
        println!("cargo:rustc-link-arg={}", boot_obj.display());

        let linker_script = arch_dir.join("linker.ld");
        println!("cargo:rustc-link-arg=-T{}", linker_script.display());
        println!("cargo:rustc-link-arg=-n");
        println!("cargo:rustc-link-arg=-no-pie");
    }
}

fn assemble_nasm(format: &str, source: &std::path::Path, object: &std::path::Path) {
    let mut command = Command::new("nasm");
    command.arg("-f").arg(format);
    let status = command
        .arg(source)
        .arg("-o")
        .arg(object)
        .status()
        .unwrap_or_else(|error| panic!("failed to run nasm for {}: {error}", source.display()));

    if !status.success() {
        panic!(
            "nasm failed for {} with exit code: {:?}",
            source.display(),
            status.code()
        );
    }
}

fn find_rust_lld(rustc: &str) -> Option<PathBuf> {
    let host = env::var("HOST").ok()?;
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sysroot = String::from_utf8(output.stdout).ok()?;
    let candidate = PathBuf::from(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/rust-lld");
    candidate.exists().then_some(candidate)
}

fn build_vdso(manifest_dir: &std::path::Path, out_dir: &std::path::Path) {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let vdso_dir = manifest_dir.join("vdso");
    let vdso_src = vdso_dir.join("vdso.rs");
    let vdso_ld = vdso_dir.join("vdso.ld");
    let vdso_ver = vdso_dir.join("vdso.version");
    let vdso_obj = out_dir.join("vdso.o");
    let vdso_so = out_dir.join("vdso.so");

    let status = Command::new(&rustc)
        .args([
            "--edition=2024",
            "--crate-name=saeos_vdso",
            "--crate-type=lib",
            "--target=x86_64-unknown-none",
            "--emit=obj",
            "-C",
            "relocation-model=pic",
            "-C",
            "code-model=small",
            "-C",
            "opt-level=2",
            "-C",
            "panic=abort",
            "-C",
            "force-frame-pointers=no",
            "-C",
            "target-feature=+sse,+sse2",
            "-o",
        ])
        .arg(&vdso_obj)
        .arg(&vdso_src)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke rustc for vDSO: {e}"));
    if !status.success() {
        panic!("rustc failed compiling vDSO with exit code: {:?}", status.code());
    }

    let mut link = if let Some(lld) = find_rust_lld(&rustc) {
        let mut cmd = Command::new(lld);
        cmd.args(["-flavor", "gnu"]);
        cmd
    } else {
        Command::new("ld.lld")
    };

    let status = link
        .args([
            "-shared",
            "-Bsymbolic",
            "--hash-style=both",
            "--soname=saeos-vdso.so.1",
            "-z",
            "max-page-size=4096",
            "-z",
            "common-page-size=4096",
            "--eh-frame-hdr",
            "--no-undefined",
            "--build-id=none",
        ])
        .arg(format!("-T{}", vdso_ld.display()))
        .arg(format!("--version-script={}", vdso_ver.display()))
        .arg("-o")
        .arg(&vdso_so)
        .arg(&vdso_obj)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke lld for vDSO: {e}"));
    if !status.success() {
        panic!("lld failed linking vDSO with exit code: {:?}", status.code());
    }

    validate_vdso_elf(&vdso_so);
}

fn validate_vdso_elf(path: &std::path::Path) {
    const VDSO_MAX_BYTES: usize = 8192;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const PF_W: u32 = 2;
    const PF_X: u32 = 1;
    const PF_R: u32 = 4;

    let bytes = std::fs::read(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    assert!(
        !bytes.is_empty() && bytes.len() <= VDSO_MAX_BYTES,
        "vDSO ELF size {} exceeds limit {} bytes",
        bytes.len(),
        VDSO_MAX_BYTES
    );
    assert_eq!(&bytes[0..4], b"\x7fELF", "vDSO missing ELF magic");
    assert_eq!(bytes[4], 2, "vDSO must be ELF64");
    assert_eq!(bytes[5], 1, "vDSO must be little-endian");
    let e_type = u16::from_le_bytes(bytes[16..18].try_into().unwrap());
    let e_machine = u16::from_le_bytes(bytes[18..20].try_into().unwrap());
    assert_eq!(e_type, 3, "vDSO must be ET_DYN");
    assert_eq!(e_machine, 62, "vDSO must be EM_X86_64");

    let phoff = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
    let phentsize = u16::from_le_bytes(bytes[54..56].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(bytes[56..58].try_into().unwrap()) as usize;
    assert_eq!(phentsize, 56, "unexpected ELF64 program header size");

    let mut load_count = 0usize;
    let mut dynamic_range: Option<(usize, usize)> = None;
    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let p_type = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        let p_flags = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        let p_offset = u64::from_le_bytes(bytes[off + 8..off + 16].try_into().unwrap()) as usize;
        let p_vaddr = u64::from_le_bytes(bytes[off + 16..off + 24].try_into().unwrap()) as usize;
        let p_filesz = u64::from_le_bytes(bytes[off + 32..off + 40].try_into().unwrap()) as usize;
        let p_memsz = u64::from_le_bytes(bytes[off + 40..off + 48].try_into().unwrap()) as usize;
        match p_type {
            PT_LOAD => {
                load_count += 1;
                assert_eq!(p_vaddr, 0, "vDSO PT_LOAD must start at vaddr 0");
                assert_eq!(p_offset, 0, "vDSO PT_LOAD must start at file offset 0");
                assert_eq!(
                    p_flags,
                    PF_R | PF_X,
                    "vDSO PT_LOAD must be R+X (not writable), got flags {p_flags:#x}"
                );
                assert!(
                    p_memsz <= VDSO_MAX_BYTES,
                    "vDSO PT_LOAD memsz {p_memsz} exceeds {VDSO_MAX_BYTES}"
                );
                assert_eq!(p_flags & PF_W, 0, "vDSO must not have writable PT_LOAD");
            }
            PT_DYNAMIC => {
                dynamic_range = Some((p_offset, p_filesz));
            }
            _ => {}
        }
    }
    assert_eq!(load_count, 1, "vDSO must have exactly 1 PT_LOAD segment");
    let (dyn_off, dyn_sz) = dynamic_range.expect("vDSO must have PT_DYNAMIC");

    let mut has_symtab = false;
    let mut has_strtab = false;
    let mut has_hash = false;
    let mut has_soname = false;
    let mut cursor = dyn_off;
    while cursor + 16 <= dyn_off + dyn_sz {
        let tag = u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().unwrap());
        let val = u64::from_le_bytes(bytes[cursor + 8..cursor + 16].try_into().unwrap());
        cursor += 16;
        match tag {
            0 => break, // DT_NULL
            4 | 0x6fff_fef5 => has_hash = true,
            5 => has_strtab = val != 0,
            6 => has_symtab = val != 0,
            14 => has_soname = true,
            7 | 8 | 17 | 18 | 22 | 23 | 36 => {
                panic!("vDSO must be relocation-free, found dynamic tag {tag} (val={val:#x})")
            }
            _ => {}
        }
    }
    assert!(has_symtab, "vDSO missing DT_SYMTAB");
    assert!(has_strtab, "vDSO missing DT_STRTAB");
    assert!(has_hash, "vDSO missing DT_HASH/DT_GNU_HASH");
    assert!(has_soname, "vDSO missing DT_SONAME");
}
