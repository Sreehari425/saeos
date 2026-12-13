//! Generate the SaeOS C SDK header tree (`target/saeos-sdk/include/`) from
//! `#[c_api(...)]`-annotated Rust items in `userspace/libsaeos/src/` and
//! shared ABI modules like `shared/graphics/display_public.rs`, and optionally
//! verify that every declared symbol is exported by `libc.a`.

mod templates;

use saeos_c_api_core::{
    ALLOWED_HEADERS, CDecl, find_c_api_attr, has_raw_export_attr, render_item, render_plain_const,
    render_plain_struct,
};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use syn::{Item, Visibility};

/// Non-header runtime entry symbols in `libsaeos` that are intentionally
/// exported via Rust or assembly without `#[c_api(...)]`.
const INTERNAL_EXPORTS: &[&str] = &[
    "_start",
    "__saeos_start_c",
    "__saeos_dynamic_start",
    "__saeos_loader_allocations",
    "__tls_get_addr",
    "dlopen",
    "dlclose",
    "dlsym",
    "dlvsym",
    "dlmopen",
    "dl_iterate_namespaces",
    "dladdr",
    "dladdr1",
    "dl_iterate_phdr",
    "dlinfo",
    "dlerror",
    "saeos_main",
    "saeos_sigreturn",
    "__cxa_atexit",
    "__cxa_thread_atexit",
    "_Unwind_GetIP",
    "_Unwind_SetIP",
    "_Unwind_SetGR",
    "_Unwind_GetRegionStart",
    "_Unwind_GetLanguageSpecificData",
    "strtold",
];

/// Prototypes emitted statically in `string.h` and provided by
/// `compiler-builtins` (`compiler-builtins-mem`) rather than `libsaeos`.
const COMPILER_BUILTINS_SYMBOLS: &[(&str, &str)] = &[
    ("memcpy", "string.h"),
    ("memmove", "string.h"),
    ("memset", "string.h"),
    ("memcmp", "string.h"),
    ("bcmp", "strings.h"),
];

#[derive(Default)]
struct HeaderBuckets {
    typedefs: Vec<String>,
    structs: Vec<String>,
    consts: Vec<(String, String)>,
    statics: Vec<String>,
    functions: Vec<String>,
    exported_symbols: Vec<String>,
}

impl HeaderBuckets {
    fn push(&mut self, decl: CDecl) {
        match decl {
            CDecl::Typedef(s) => self.typedefs.push(s),
            CDecl::Struct(s) => self.structs.push(s),
            CDecl::Const { name, value } => self.consts.push((name, value)),
            CDecl::Static { name, decl } => {
                self.exported_symbols.push(name);
                self.statics.push(decl);
            }
            CDecl::Function { name, decl } => {
                self.exported_symbols.push(name);
                self.functions.push(decl);
            }
        }
    }
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mut output: Option<PathBuf> = None;
    let mut exports = false;
    let mut verify_archive: Option<PathBuf> = None;
    let mut nm_tool = env::var("SAEOS_NM").unwrap_or_else(|_| "llvm-nm".into());
    let mut root = PathBuf::from(".");

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--output" | "-o" => {
                let Some(path) = args.next() else {
                    eprintln!("mkheaders: missing argument for {arg}");
                    return ExitCode::FAILURE;
                };
                output = Some(PathBuf::from(path));
            }
            "--exports" => exports = true,
            "--verify-archive" => {
                let Some(path) = args.next() else {
                    eprintln!("mkheaders: missing argument for --verify-archive");
                    return ExitCode::FAILURE;
                };
                verify_archive = Some(PathBuf::from(path));
            }
            "--nm" => {
                let Some(tool) = args.next() else {
                    eprintln!("mkheaders: missing argument for --nm");
                    return ExitCode::FAILURE;
                };
                nm_tool = tool;
            }
            "--root" => {
                let Some(path) = args.next() else {
                    eprintln!("mkheaders: missing argument for --root");
                    return ExitCode::FAILURE;
                };
                root = PathBuf::from(path);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: mkheaders [--output <include-dir>] [--verify-archive <libc.a>] [--nm <llvm-nm>] [--root <repo-root>]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("mkheaders: unknown argument `{other}`");
                return ExitCode::FAILURE;
            }
        }
    }

    if !exports && output.is_none() && verify_archive.is_none() {
        eprintln!("mkheaders: pass --output <include-dir> and/or --verify-archive <libc.a>");
        return ExitCode::FAILURE;
    }

    let headers = match collect_workspace_headers(&root) {
        Ok(headers) => headers,
        Err(error) => {
            eprintln!("mkheaders: {error}");
            return ExitCode::FAILURE;
        }
    };

    if exports {
        for (name, _) in declared_header_symbols(&headers) {
            println!("{name}");
        }
        for &name in INTERNAL_EXPORTS {
            if !matches!(
                name,
                "_start" | "__saeos_start_c" | "saeos_main" | "saeos_sigreturn"
            ) {
                println!("{name}")
            }
        }
    }
    if let Some(output_dir) = &output {
        match write_headers(&headers, output_dir) {
            Ok(count) => {
                if env::var_os("MKHEADERS_VERBOSE").is_some() {
                    eprintln!(
                        "mkheaders: generated {count} headers in {}",
                        output_dir.display()
                    );
                }
            }
            Err(error) => {
                eprintln!("mkheaders: {error}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Some(archive_path) = &verify_archive {
        match verify_archive_symbols(&headers, archive_path, &nm_tool) {
            Ok(count) => {
                if env::var_os("MKHEADERS_VERBOSE").is_some() {
                    eprintln!(
                        "mkheaders: verified {count} header symbols in {}",
                        archive_path.display()
                    );
                }
            }
            Err(error) => {
                eprintln!("mkheaders: {error}");
                return ExitCode::FAILURE;
            }
        }
    }

    ExitCode::SUCCESS
}

fn collect_workspace_headers(root: &Path) -> Result<BTreeMap<&'static str, HeaderBuckets>, String> {
    let mut headers: BTreeMap<&'static str, HeaderBuckets> = ALLOWED_HEADERS
        .iter()
        .map(|&name| (name, HeaderBuckets::default()))
        .collect();

    let libsaeos_src = root.join("userspace/libsaeos/src");
    let mut rust_files = Vec::new();
    collect_rs_files(&libsaeos_src, &mut rust_files)?;
    rust_files.sort();

    for file in &rust_files {
        scan_c_api_file(file, &mut headers)?;
    }

    let display_public = root.join("shared/graphics/display_public.rs");
    scan_plain_abi_file(&display_public, "saeos/abi.h", &mut headers)?;

    Ok(headers)
}

fn write_headers(
    headers: &BTreeMap<&'static str, HeaderBuckets>,
    output_dir: &Path,
) -> Result<usize, String> {
    if output_dir.exists() {
        fs::remove_dir_all(output_dir)
            .map_err(|e| format!("failed to clean {}: {e}", output_dir.display()))?;
    }
    fs::create_dir_all(output_dir)
        .map_err(|e| format!("failed to create {}: {e}", output_dir.display()))?;

    let mut written = 0;
    for (&header_name, buckets) in headers {
        let content = render_header_file(header_name, buckets);
        let dest = output_dir.join(header_name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        if fs::read_to_string(&dest).ok().as_deref() != Some(content.as_str()) {
            fs::write(&dest, content)
                .map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
        }
        written += 1;
    }

    Ok(written)
}

fn declared_header_symbols(
    headers: &BTreeMap<&'static str, HeaderBuckets>,
) -> Vec<(String, String)> {
    let mut declared = Vec::new();
    for (&header, buckets) in headers {
        for sym in &buckets.exported_symbols {
            declared.push((sym.clone(), header.to_string()));
        }
    }
    for &(sym, header) in COMPILER_BUILTINS_SYMBOLS {
        declared.push((sym.to_string(), header.to_string()));
    }
    declared
}

fn verify_archive_symbols(
    headers: &BTreeMap<&'static str, HeaderBuckets>,
    archive: &Path,
    nm_tool: &str,
) -> Result<usize, String> {
    let output = Command::new(nm_tool)
        .args(["--defined-only", "--extern-only"])
        .arg(archive)
        .output()
        .map_err(|e| format!("failed to run `{nm_tool}` on {}: {e}", archive.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`{nm_tool}` failed on {}: {}",
            archive.display(),
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let defined = parse_nm_defined_symbols(&stdout);
    let declared = declared_header_symbols(headers);
    verify_symbols_present(&declared, &defined)?;
    Ok(declared.len())
}

fn parse_nm_defined_symbols(nm_output: &str) -> BTreeSet<String> {
    let mut symbols = BTreeSet::new();
    for line in nm_output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // `nm` output formats: `<addr> <type> <name>` or `<type> <name>`.
        let (kind, name) = match fields.as_slice() {
            [_, kind, name] => (*kind, *name),
            [kind, name] if kind.len() == 1 => (*kind, *name),
            _ => continue,
        };
        if matches!(kind, "T" | "D" | "B" | "R" | "W" | "V" | "C" | "S" | "G") {
            symbols.insert(name.to_string());
        }
    }
    symbols
}

fn verify_symbols_present(
    declared: &[(String, String)],
    defined: &BTreeSet<String>,
) -> Result<(), String> {
    let missing: Vec<String> = declared
        .iter()
        .filter(|(sym, _)| !defined.contains(sym))
        .map(|(sym, header)| format!("{sym} ({header})"))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} header-declared symbol(s) missing from libc.a: {}",
            missing.len(),
            missing.join(", ")
        ));
    }
    Ok(())
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn scan_c_api_file(
    path: &Path,
    headers: &mut BTreeMap<&'static str, HeaderBuckets>,
) -> Result<(), String> {
    let source =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let syntax =
        syn::parse_file(&source).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    scan_items(path, &syntax.items, headers)
}

fn scan_items(
    path: &Path,
    items: &[Item],
    headers: &mut BTreeMap<&'static str, HeaderBuckets>,
) -> Result<(), String> {
    for item in items {
        if let Item::Mod(module) = item {
            if let Some((_, inner)) = &module.content {
                scan_items(path, inner, headers)?;
            }
            continue;
        }

        let attrs = item_attrs(item);
        let c_api_attr = find_c_api_attr(attrs)
            .map_err(|e| format!("{}: invalid `#[c_api]` attribute: {e}", path.display()))?;

        if let Some(attr) = c_api_attr {
            let decls = render_item(&attr, item).map_err(|e| format!("{}: {e}", path.display()))?;
            let buckets = headers
                .get_mut(attr.header.as_str())
                .ok_or_else(|| format!("{}: unknown header `{}`", path.display(), attr.header))?;
            for decl in decls {
                buckets.push(decl);
            }
        } else if let Some(raw_export) = has_raw_export_attr(attrs) {
            let symbol = item_name(item).unwrap_or_else(|| "<unnamed>".into());
            if !INTERNAL_EXPORTS.contains(&symbol.as_str()) {
                return Err(format!(
                    "{}: exported symbol `{symbol}` uses `{raw_export}` without `#[c_api(header = \"...\")]`",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn scan_plain_abi_file(
    path: &Path,
    header: &'static str,
    headers: &mut BTreeMap<&'static str, HeaderBuckets>,
) -> Result<(), String> {
    let source =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let syntax =
        syn::parse_file(&source).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    let buckets = headers
        .get_mut(header)
        .ok_or_else(|| format!("unknown header `{header}`"))?;

    for item in &syntax.items {
        match item {
            Item::Const(c) if matches!(c.vis, Visibility::Public(_)) => {
                let decl = render_plain_const(c).map_err(|e| format!("{}: {e}", path.display()))?;
                buckets.push(decl);
            }
            Item::Struct(s) if matches!(s.vis, Visibility::Public(_)) => {
                let decl =
                    render_plain_struct(s).map_err(|e| format!("{}: {e}", path.display()))?;
                buckets.push(decl);
            }
            _ => {}
        }
    }
    Ok(())
}

fn item_attrs(item: &Item) -> &[syn::Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::TraitAlias(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

fn item_name(item: &Item) -> Option<String> {
    match item {
        Item::Fn(f) => Some(f.sig.ident.to_string()),
        Item::Static(s) => Some(s.ident.to_string()),
        Item::Struct(s) => Some(s.ident.to_string()),
        Item::Const(c) => Some(c.ident.to_string()),
        Item::Type(t) => Some(t.ident.to_string()),
        _ => None,
    }
}

fn render_header_file(header_name: &str, buckets: &HeaderBuckets) -> String {
    let tpl = templates::template_for(header_name);
    let mut out = String::new();

    if let Some(guard) = tpl.guard {
        out.push_str(&format!("#ifndef {guard}\n#define {guard}\n\n"));
    }
    out.push_str("/* Generated by mkheaders from Rust sources. Do not edit. */\n");

    if !tpl.includes.is_empty() {
        out.push('\n');
        for inc in tpl.includes {
            out.push_str(&format!("#include {inc}\n"));
        }
    }

    out.push_str("\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n");

    if !tpl.pre_decls.is_empty() {
        out.push('\n');
        out.push_str(tpl.pre_decls);
        out.push('\n');
    }

    if !buckets.typedefs.is_empty() {
        out.push('\n');
        for td in &buckets.typedefs {
            out.push_str(td);
            out.push('\n');
        }
    }

    if !buckets.structs.is_empty() {
        out.push('\n');
        for (idx, st) in buckets.structs.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(st);
            out.push('\n');
        }
    }

    if !buckets.consts.is_empty() {
        out.push('\n');
        for (name, value) in &buckets.consts {
            out.push_str(&format!("#define {name} {value}\n"));
        }
    }

    if !tpl.mid_macros.is_empty() {
        out.push('\n');
        out.push_str(tpl.mid_macros);
        out.push('\n');
    }

    if !buckets.statics.is_empty() {
        out.push('\n');
        for st in &buckets.statics {
            out.push_str(st);
            out.push('\n');
        }
    }

    if !buckets.functions.is_empty() {
        out.push('\n');
        for func in &buckets.functions {
            if let Some(declaration) = func.strip_prefix("_Noreturn ") {
                out.push_str("__attribute__((__noreturn__)) ");
                out.push_str(declaration);
            } else {
                out.push_str(func);
            }
            out.push('\n');
        }
    }

    out.push_str("\n#ifdef __cplusplus\n}\n#endif\n");

    if !tpl.post_macros.is_empty() {
        out.push('\n');
        out.push_str(tpl.post_macros);
        out.push('\n');
    }

    if let Some(guard) = tpl.guard {
        out.push_str(&format!("\n#endif /* {guard} */\n"));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use saeos_c_api_core::{parse_attr, render_item};

    fn render_snippet(attr: &str, code: &str) -> Vec<CDecl> {
        let parsed_attr = parse_attr(attr.parse().unwrap()).unwrap();
        let item: Item = syn::parse_str(code).unwrap();
        render_item(&parsed_attr, &item).unwrap()
    }

    #[test]
    fn renders_pointers_and_variadics() {
        assert_eq!(
            render_snippet(
                r#"header = "unistd.h""#,
                r#"pub unsafe extern "C" fn execve(p: *const c_char, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int { 0 }"#,
            ),
            vec![CDecl::Function {
                name: "execve".into(),
                decl: "int execve(const char *, char *const *, char *const *);".into(),
            }]
        );
        assert_eq!(
            render_snippet(
                r#"header = "stdio.h""#,
                r#"pub unsafe extern "C" fn snprintf(buf: *mut c_char, n: usize, fmt: *const c_char, args: ...) -> c_int { 0 }"#,
            ),
            vec![CDecl::Function {
                name: "snprintf".into(),
                decl: "int snprintf(char *, size_t, const char *, ...);".into(),
            }]
        );
        assert_eq!(
            render_snippet(
                r#"header = "stdio.h""#,
                r#"pub unsafe extern "C" fn vfprintf(f: *mut File, fmt: *const c_char, args: VaList<'_>) -> c_int { 0 }"#,
            ),
            vec![CDecl::Function {
                name: "vfprintf".into(),
                decl: "int vfprintf(FILE *, const char *, va_list);".into(),
            }]
        );
        assert_eq!(
            render_snippet(
                r#"header = "stdlib.h""#,
                r#"pub extern "C" fn abort() -> ! { loop {} }"#,
            ),
            vec![CDecl::Function {
                name: "abort".into(),
                decl: "_Noreturn void abort(void);".into(),
            }]
        );
    }

    #[test]
    fn renders_function_pointer_parameters() {
        assert_eq!(
            render_snippet(
                r#"header = "stdlib.h""#,
                r#"pub extern "C" fn atexit(handler: extern "C" fn()) -> c_int { 0 }"#,
            ),
            vec![CDecl::Function {
                name: "atexit".into(),
                decl: "int atexit(void (*)(void));".into(),
            }]
        );
        assert_eq!(
            render_snippet(
                r#"header = "stdlib.h""#,
                r#"pub unsafe extern "C" fn qsort(base: *mut c_void, n: usize, sz: usize, cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int) {}"#,
            ),
            vec![CDecl::Function {
                name: "qsort".into(),
                decl: "void qsort(void *, size_t, size_t, int (*)(const void *, const void *));"
                    .into(),
            }]
        );
    }

    #[test]
    fn renders_nullable_c_callbacks() {
        assert_eq!(
            render_snippet(
                r#"header = "pthread.h""#,
                r#"pub extern "C" fn callback(d: Option<extern "C" fn(*mut c_void)>) {}"#,
            ),
            vec![CDecl::Function {
                name: "callback".into(),
                decl: "void callback(void (*)(void *));".into()
            }]
        );
    }

    #[test]
    fn renders_structs_and_constants() {
        assert_eq!(
            render_snippet(
                r#"header = "dirent.h", name = "dirent""#,
                r#"#[repr(C)] pub struct Dirent { pub d_ino: ino_t, pub d_name: [c_char; 256] }"#,
            ),
            vec![CDecl::Struct(
                "struct dirent {\n    ino_t d_ino;\n    char d_name[256];\n};".into()
            )]
        );
        assert_eq!(
            render_snippet(
                r#"header = "errno.h""#,
                r#"impl Errno { pub const ENOENT: Self = Self(2); pub const ENOTSUP: Self = Self::EOPNOTSUPP; }"#,
            ),
            vec![
                CDecl::Const {
                    name: "ENOENT".into(),
                    value: "2".into(),
                },
                CDecl::Const {
                    name: "ENOTSUP".into(),
                    value: "EOPNOTSUPP".into(),
                },
            ]
        );
        assert_eq!(
            render_snippet(
                r#"header = "fcntl.h""#,
                r#"pub const O_CREAT: c_int = 0o00000100;"#,
            ),
            vec![CDecl::Const {
                name: "O_CREAT".into(),
                value: "00000100".into(),
            }]
        );
    }

    #[test]
    fn rejects_untagged_no_mangle() {
        let mut headers: BTreeMap<&'static str, HeaderBuckets> = ALLOWED_HEADERS
            .iter()
            .map(|&name| (name, HeaderBuckets::default()))
            .collect();
        let file = syn::parse_file(
            r#"
            #[unsafe(no_mangle)]
            pub extern "C" fn sneaky() -> i32 { 0 }
            "#,
        )
        .unwrap();
        let err = scan_items(Path::new("test.rs"), &file.items, &mut headers).unwrap_err();
        assert!(err.contains("sneaky"), "unexpected error: {err}");
    }

    #[test]
    fn parses_nm_defined_external_symbols() {
        let sample = "\
libsaeos.o:
0000000000000000 T printf
0000000000000000 B environ
0000000000000000 D stdout
0000000000000000 W memcpy
0000000000000000 t local_helper
                 U undefined_sym
";
        let symbols = parse_nm_defined_symbols(sample);
        assert!(symbols.contains("printf"));
        assert!(symbols.contains("environ"));
        assert!(symbols.contains("stdout"));
        assert!(symbols.contains("memcpy"));
        assert!(!symbols.contains("local_helper"));
        assert!(!symbols.contains("undefined_sym"));
    }

    #[test]
    fn verify_symbols_reports_missing_exports() {
        let declared = vec![
            ("read".into(), "unistd.h".into()),
            ("missing_fn".into(), "stdio.h".into()),
        ];
        let mut defined = BTreeSet::new();
        defined.insert("read".into());
        let err = verify_symbols_present(&declared, &defined).unwrap_err();
        assert!(err.contains("missing_fn (stdio.h)"), "unexpected: {err}");

        defined.insert("missing_fn".into());
        assert!(verify_symbols_present(&declared, &defined).is_ok());
    }

    #[test]
    fn generates_workspace_headers() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let headers = collect_workspace_headers(repo_root).unwrap();
        let tmp = env::temp_dir().join(format!("saeos-mkheaders-test-{}", std::process::id()));
        let count = write_headers(&headers, &tmp).unwrap();
        assert_eq!(count, ALLOWED_HEADERS.len());
        let abi = fs::read_to_string(tmp.join("saeos/abi.h")).unwrap();
        assert!(abi.contains("#define ABI_VERSION 1"));
        assert!(abi.contains("#define FORMAT_BGRX8888 1"));
        assert!(abi.contains("#define FORMAT_RGBX8888 2"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
