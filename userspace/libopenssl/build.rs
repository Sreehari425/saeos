use std::{env, path::PathBuf, process::Command};
fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let prefix = env::var_os("SAEOS_OPENSSL_DIR")
        .map(PathBuf::from)
        .unwrap_or(root.join("target/saeos-ports/openssl/usr"));
    let sdk = root.join("target/saeos-sdk");
    assert!(
        prefix.join("lib/libssl.a").exists(),
        "build OpenSSL with make openssl-port first"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let status = Command::new(sdk.join("saeos-cc"))
        .args([
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-c",
            "src/bridge.c",
            "-o",
        ])
        .arg(out.join("bridge.o"))
        .arg("-I")
        .arg(prefix.join("include"))
        .status()
        .unwrap();
    assert!(status.success());
    let status = Command::new(env::var("SAEOS_AR").unwrap_or("llvm-ar".into()))
        .arg("rcs")
        .arg(out.join("libsaeos_tls_bridge.a"))
        .arg(out.join("bridge.o"))
        .status()
        .unwrap();
    assert!(status.success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    for lib in ["saeos_tls_bridge", "ssl", "crypto"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    println!("cargo:rerun-if-env-changed=SAEOS_OPENSSL_DIR");
    println!("cargo:rerun-if-env-changed=SAEOS_AR");
    for path in [
        prefix.join("lib/libssl.a"),
        prefix.join("lib/libcrypto.a"),
        prefix.join("include"),
        sdk.join("saeos-cc"),
        PathBuf::from("src/bridge.c"),
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
