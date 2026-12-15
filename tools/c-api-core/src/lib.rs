//! Shared schema, attribute parsing, validation, and Rust-to-C rendering for
//! `#[c_api(...)]` declarations. Both `saeos-c-api-macros` (compile-time
//! validation) and `mkheaders` (header generation) use this crate so accepted
//! Rust signatures and emitted C headers cannot diverge.

use proc_macro2::TokenStream;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{
    Attribute, BareFnArg, Error, Expr, ExprLit, ExprUnary, FnArg, GenericArgument, Item, ItemConst,
    ItemFn, ItemImpl, ItemStatic, ItemStruct, ItemType, Lit, Meta, PathArguments, Result,
    ReturnType, Token, Type, UnOp, Visibility,
};

/// All headers the SaeOS C SDK is allowed to generate.
pub const ALLOWED_HEADERS: &[&str] = &[
    "alloca.h",
    "ar.h",
    "assert.h",
    "ctype.h",
    "dirent.h",
    "err.h",
    "errno.h",
    "fcntl.h",
    "fenv.h",
    "inttypes.h",
    "locale.h",
    "math.h",
    "setjmp.h",
    "pwd.h",
    "grp.h",
    "sched.h",
    "pthread.h",
    "sys/socket.h",
    "netinet/in.h",
    "netinet/tcp.h",
    "arpa/inet.h",
    "netdb.h",
    "paths.h",
    "poll.h",
    "sys/ioctl.h",
    "sys/mman.h",
    "sys/epoll.h",
    "sys/timerfd.h",
    "sys/eventfd.h",
    "sys/signalfd.h",
    "sys/file.h",
    "saeos/abi.h",
    "saeos/display.h",
    "signal.h",
    "stdio.h",
    "stdio_ext.h",
    "stdlib.h",
    "string.h",
    "strings.h",
    "sys/select.h",
    "sys/stat.h",
    "sys/sysmacros.h",
    "sys/auxv.h",
    "sys/time.h",
    "sys/types.h",
    "sys/uio.h",
    "sys/un.h",
    "sys/wait.h",
    "sysexits.h",
    "syslog.h",
    "nl_types.h",
    "langinfo.h",
    "glob.h",
    "dlfcn.h",
    "elf.h",
    "link.h",
    "limits.h",
    "sys/utsname.h",
    "sys/statvfs.h",
    "sys/vfs.h",
    "sys/resource.h",
    "sys/param.h",
    "termios.h",
    "time.h",
    "uchar.h",
    "utime.h",
    "unistd.h",
    "wchar.h",
    "wctype.h",
];

/// Parsed arguments of `#[c_api(...)]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapiAttr {
    pub header: String,
    pub name: Option<String>,
    pub opaque: bool,
    pub struct_tag: Option<String>,
    pub typedef: bool,
    pub c_typedef: Option<String>,
}

impl Parse for CapiAttr {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut header: Option<String> = None;
        let mut name: Option<String> = None;
        let mut opaque = false;
        let mut struct_tag: Option<String> = None;
        let mut typedef = false;
        let mut c_typedef: Option<String> = None;

        while !input.is_empty() {
            let ident: syn::Ident = input.parse()?;
            let key = ident.to_string();
            match key.as_str() {
                "header" => {
                    input.parse::<Token![=]>()?;
                    let lit: syn::LitStr = input.parse()?;
                    let value = lit.value();
                    if !ALLOWED_HEADERS.contains(&value.as_str()) {
                        return Err(Error::new(
                            lit.span(),
                            format!("unknown C SDK header `{value}`"),
                        ));
                    }
                    header = Some(value);
                }
                "name" => {
                    input.parse::<Token![=]>()?;
                    let lit: syn::LitStr = input.parse()?;
                    name = Some(lit.value());
                }
                "struct_tag" => {
                    input.parse::<Token![=]>()?;
                    let lit: syn::LitStr = input.parse()?;
                    struct_tag = Some(lit.value());
                }
                "c_typedef" => {
                    input.parse::<Token![=]>()?;
                    let lit: syn::LitStr = input.parse()?;
                    c_typedef = Some(lit.value());
                }
                "opaque" => {
                    opaque = true;
                }
                "typedef" => {
                    typedef = true;
                }
                _ => {
                    return Err(Error::new(
                        ident.span(),
                        format!("unknown `#[c_api]` argument `{key}`"),
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        let Some(header) = header else {
            return Err(Error::new(
                input.span(),
                "`#[c_api]` requires `header = \"...\"`",
            ));
        };

        Ok(Self {
            header,
            name,
            opaque,
            struct_tag,
            typedef,
            c_typedef,
        })
    }
}

/// Parse `#[c_api(...)]` arguments from raw tokens.
pub fn parse_attr(tokens: TokenStream) -> Result<CapiAttr> {
    syn::parse2(tokens)
}

/// Find and parse a `#[c_api(...)]` attribute on an item's attribute list.
pub fn find_c_api_attr(attrs: &[Attribute]) -> Result<Option<CapiAttr>> {
    for attr in attrs {
        let is_c_api = attr
            .path()
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "c_api");
        if is_c_api {
            let parsed = attr.parse_args::<CapiAttr>()?;
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

/// A single C declaration rendered from a Rust item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CDecl {
    Typedef(String),
    Struct(String),
    Const { name: String, value: String },
    Static { name: String, decl: String },
    Function { name: String, decl: String },
}

/// Validate a Rust item annotated with `#[c_api(...)]` and render its C
/// declaration(s).
pub fn render_item(attr: &CapiAttr, item: &Item) -> Result<Vec<CDecl>> {
    match item {
        Item::Fn(func) => Ok(vec![render_fn(attr, func)?]),
        Item::Static(item_static) => Ok(vec![render_static(attr, item_static)?]),
        Item::Struct(item_struct) => Ok(vec![render_struct(attr, item_struct)?]),
        Item::Type(item_type) => Ok(vec![CDecl::Typedef(render_type_alias(attr, item_type)?)]),
        Item::Const(item_const) => Ok(vec![render_const(attr, item_const)?]),
        Item::Impl(item_impl) => render_impl_consts(attr, item_impl),
        other => Err(Error::new(
            other.span(),
            "`#[c_api]` is only supported on `fn`, `static`, `struct`, `type`, `const`, and `impl` blocks",
        )),
    }
}

/// Render a `pub const` item without requiring `#[c_api]` (used for shared
/// ABI files like `shared/graphics/display_public.rs`).
pub fn render_plain_const(item_const: &ItemConst) -> Result<CDecl> {
    let attr = CapiAttr {
        header: String::new(),
        name: None,
        opaque: false,
        struct_tag: None,
        typedef: false,
        c_typedef: None,
    };
    render_const(&attr, item_const)
}

/// Render a `#[repr(C)] pub struct` item without requiring `#[c_api]`.
pub fn render_plain_struct(item_struct: &ItemStruct) -> Result<CDecl> {
    let attr = CapiAttr {
        header: String::new(),
        name: None,
        opaque: false,
        struct_tag: None,
        typedef: false,
        c_typedef: None,
    };
    render_struct(&attr, item_struct)
}

fn require_pub(vis: &Visibility, span: proc_macro2::Span, kind: &str) -> Result<()> {
    if !matches!(vis, Visibility::Public(_)) {
        return Err(Error::new(span, format!("`#[c_api]` {kind} must be `pub`")));
    }
    Ok(())
}

fn has_repr_c(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("repr") {
            return false;
        }
        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("C") {
                found = true;
            }
            Ok(())
        });
        found
    })
}

/// Check whether an attribute list already contains `no_mangle` or `export_name`.
pub fn has_raw_export_attr(attrs: &[Attribute]) -> Option<String> {
    for attr in attrs {
        match &attr.meta {
            Meta::Path(path) if path.is_ident("no_mangle") => {
                return Some("no_mangle".into());
            }
            Meta::NameValue(nv) if nv.path.is_ident("export_name") => {
                return Some("export_name".into());
            }
            Meta::List(list) if list.path.is_ident("unsafe") => {
                let mut hit = None;
                let _ = list.parse_nested_meta(|meta| {
                    if meta.path.is_ident("no_mangle") {
                        hit = Some("unsafe(no_mangle)".into());
                    } else if meta.path.is_ident("export_name") {
                        let _ = meta.value().and_then(|v| v.parse::<syn::LitStr>());
                        hit = Some("unsafe(export_name)".into());
                    }
                    Ok(())
                });
                if hit.is_some() {
                    return hit;
                }
            }
            Meta::List(list) if list.path.is_ident("cfg_attr") => {
                let text = list.tokens.to_string();
                if text.contains("no_mangle") || text.contains("export_name") {
                    return Some("cfg_attr(no_mangle/export_name)".into());
                }
            }
            _ => {}
        }
    }
    None
}

fn render_fn(attr: &CapiAttr, func: &ItemFn) -> Result<CDecl> {
    require_pub(&func.vis, func.sig.ident.span(), "function")?;

    let is_extern_c = func.sig.abi.as_ref().is_some_and(|abi| match &abi.name {
        Some(lit) => lit.value() == "C",
        None => true,
    });
    if !is_extern_c {
        return Err(Error::new(
            func.sig.fn_token.span(),
            "`#[c_api]` function must have `extern \"C\"` ABI",
        ));
    }
    if !func.sig.generics.params.is_empty() {
        return Err(Error::new(
            func.sig.generics.span(),
            "`#[c_api]` function cannot be generic",
        ));
    }

    let c_name = attr
        .name
        .clone()
        .unwrap_or_else(|| func.sig.ident.to_string());

    let mut params = Vec::new();
    for input in &func.sig.inputs {
        match input {
            FnArg::Receiver(r) => {
                return Err(Error::new(
                    r.span(),
                    "`#[c_api]` function cannot take `self`",
                ));
            }
            FnArg::Typed(pat_type) => {
                params.push(render_type_with_decl(&pat_type.ty, false, "")?);
            }
        }
    }
    if func.sig.variadic.is_some() {
        params.push("...".into());
    }
    let param_list = if params.is_empty() {
        "void".into()
    } else {
        params.join(", ")
    };

    let sig_decl = format!("{c_name}({param_list})");
    let decl = match &func.sig.output {
        ReturnType::Default => format!("void {sig_decl};"),
        ReturnType::Type(_, ret_ty) => {
            if matches!(ret_ty.as_ref(), Type::Never(_)) {
                format!("_Noreturn void {sig_decl};")
            } else {
                let rendered = render_type_with_decl(ret_ty, false, &sig_decl)?;
                format!("{rendered};")
            }
        }
    };
    Ok(CDecl::Function { name: c_name, decl })
}

fn render_static(attr: &CapiAttr, item_static: &ItemStatic) -> Result<CDecl> {
    require_pub(&item_static.vis, item_static.ident.span(), "static")?;
    let c_name = attr
        .name
        .clone()
        .unwrap_or_else(|| item_static.ident.to_string());
    let rendered = render_type_with_decl(&item_static.ty, false, &c_name)?;
    Ok(CDecl::Static {
        name: c_name,
        decl: format!("extern {rendered};"),
    })
}

fn render_struct(attr: &CapiAttr, item_struct: &ItemStruct) -> Result<CDecl> {
    require_pub(&item_struct.vis, item_struct.ident.span(), "struct")?;
    if !item_struct.generics.params.is_empty() {
        return Err(Error::new(
            item_struct.generics.span(),
            "`#[c_api]` struct cannot be generic",
        ));
    }

    let c_name = attr
        .name
        .clone()
        .unwrap_or_else(|| item_struct.ident.to_string());

    if attr.opaque {
        let tag = attr
            .struct_tag
            .clone()
            .unwrap_or_else(|| format!("__saeos_{}", c_name.to_lowercase()));
        return Ok(CDecl::Typedef(format!("typedef struct {tag} {c_name};")));
    }

    if !has_repr_c(&item_struct.attrs) {
        return Err(Error::new(
            item_struct.ident.span(),
            "non-opaque `#[c_api]` struct must have `#[repr(C)]`",
        ));
    }

    let syn::Fields::Named(fields) = &item_struct.fields else {
        return Err(Error::new(
            item_struct.fields.span(),
            "`#[c_api]` struct must have named fields",
        ));
    };

    let mut lines = Vec::new();
    if attr.typedef {
        lines.push("typedef struct {".into());
    } else {
        lines.push(format!("struct {c_name} {{"));
    }
    for field in &fields.named {
        let field_name = field
            .ident
            .as_ref()
            .expect("named field has ident")
            .to_string();
        let decl = render_type_with_decl(&field.ty, false, &field_name)?;
        lines.push(format!("    {decl};"));
    }
    if attr.typedef {
        lines.push(format!("}} {c_name};"));
    } else {
        lines.push("};".into());
    }

    Ok(CDecl::Struct(lines.join("\n")))
}

fn render_type_alias(attr: &CapiAttr, item_type: &ItemType) -> Result<String> {
    require_pub(&item_type.vis, item_type.ident.span(), "type alias")?;
    if !item_type.generics.params.is_empty() {
        return Err(Error::new(
            item_type.generics.span(),
            "`#[c_api]` type alias cannot be generic",
        ));
    }
    if let Some(raw) = &attr.c_typedef {
        return Ok(format!("typedef {raw};"));
    }
    let c_name = attr
        .name
        .clone()
        .unwrap_or_else(|| item_type.ident.to_string());
    let rendered = render_type_with_decl(&item_type.ty, false, &c_name)?;
    Ok(format!("typedef {rendered};"))
}

fn render_const(attr: &CapiAttr, item_const: &ItemConst) -> Result<CDecl> {
    require_pub(&item_const.vis, item_const.ident.span(), "const")?;
    let c_name = attr
        .name
        .clone()
        .unwrap_or_else(|| item_const.ident.to_string());
    let value = render_const_expr(&item_const.expr)?;
    if value == c_name {
        return Err(Error::new(
            item_const.expr.span(),
            format!("`#[c_api]` constant `{c_name}` cannot reference itself as a C `#define`"),
        ));
    }
    Ok(CDecl::Const {
        name: c_name,
        value,
    })
}

fn render_impl_consts(_attr: &CapiAttr, item_impl: &ItemImpl) -> Result<Vec<CDecl>> {
    let mut decls = Vec::new();
    for item in &item_impl.items {
        if let syn::ImplItem::Const(c) = item {
            if !matches!(c.vis, Visibility::Public(_)) {
                continue;
            }
            let c_name = c.ident.to_string();
            let value = render_const_expr(&c.expr)?;
            if value == c_name {
                return Err(Error::new(
                    c.expr.span(),
                    format!(
                        "`#[c_api]` constant `{c_name}` cannot reference itself as a C `#define`"
                    ),
                ));
            }
            decls.push(CDecl::Const {
                name: c_name,
                value,
            });
        }
    }
    if decls.is_empty() {
        return Err(Error::new(
            item_impl.span(),
            "`#[c_api]` on an `impl` block must contain at least one `pub const`",
        ));
    }
    Ok(decls)
}

/// Render a Rust constant expression to a C `#define` value.
pub fn render_const_expr(expr: &Expr) -> Result<String> {
    match expr {
        Expr::Lit(ExprLit { lit, .. }) => render_lit(lit),
        Expr::Unary(ExprUnary {
            op: UnOp::Neg(_),
            expr: inner,
            ..
        }) => {
            let val = render_const_expr(inner)?;
            Ok(format!("(-{val})"))
        }
        Expr::Paren(p) => render_const_expr(&p.expr),
        Expr::Group(g) => render_const_expr(&g.expr),
        Expr::Cast(cast) => render_const_expr(&cast.expr),
        // Support newtype wrappers like `Errno::ENOENT = Self(2)`.
        Expr::Call(call) if call.args.len() == 1 => {
            let is_newtype = matches!(&*call.func, Expr::Path(_));
            if is_newtype {
                render_const_expr(&call.args[0])
            } else {
                Err(Error::new(
                    call.span(),
                    "unsupported function call in `#[c_api]` constant",
                ))
            }
        }
        // Support constant aliases like `Self::EOPNOTSUPP` or `raw::O_CREAT`.
        Expr::Path(path) => {
            let ident = &path
                .path
                .segments
                .last()
                .ok_or_else(|| Error::new(path.span(), "empty constant path"))?
                .ident;
            Ok(ident.to_string())
        }
        other => Err(Error::new(
            other.span(),
            "unsupported constant expression for `#[c_api]` (use an integer literal, `-N`, `Self(N)`, or constant alias)",
        )),
    }
}

fn render_lit(lit: &Lit) -> Result<String> {
    match lit {
        Lit::Int(int_lit) => {
            let raw = int_lit.base10_digits();
            let token = int_lit.to_string();
            // Strip any Rust integer type suffix (e.g., `u32`, `i32`, `u64`, `usize`)
            // and underscores while preserving hex/octal prefix formatting.
            let stripped = token
                .strip_suffix(int_lit.suffix())
                .unwrap_or(&token)
                .replace('_', "");
            if let Some(octal) = stripped
                .strip_prefix("0o")
                .or_else(|| stripped.strip_prefix("0O"))
            {
                if octal.starts_with('0') {
                    Ok(octal.to_string())
                } else {
                    Ok(format!("0{octal}"))
                }
            } else if stripped.starts_with("0x") || stripped.starts_with("0X") {
                Ok(stripped)
            } else if stripped.starts_with("0b") || stripped.starts_with("0B") {
                Ok(raw.to_string())
            } else {
                Ok(stripped)
            }
        }
        Lit::Str(s) => Ok(format!("{:?}", s.value())),
        other => Err(Error::new(
            other.span(),
            "unsupported literal in `#[c_api]` constant",
        )),
    }
}

/// Render a Rust FFI type using C's inside-out declarator grammar.
pub fn render_type_with_decl(ty: &Type, is_const_here: bool, decl: &str) -> Result<String> {
    match ty {
        Type::Ptr(ptr) => {
            let child_const = ptr.const_token.is_some();
            let next_decl = if is_const_here {
                if decl.is_empty() {
                    "*const".into()
                } else {
                    format!("*const {decl}")
                }
            } else {
                format!("*{decl}")
            };
            render_type_with_decl(&ptr.elem, child_const, &next_decl)
        }
        Type::Array(arr) => {
            let len = render_const_expr(&arr.len)?;
            let next_decl = if decl.starts_with('*') {
                format!("({decl})[{len}]")
            } else {
                format!("{decl}[{len}]")
            };
            render_type_with_decl(&arr.elem, is_const_here, &next_decl)
        }
        Type::BareFn(bare_fn) => {
            let is_c = bare_fn.abi.as_ref().is_some_and(|abi| match &abi.name {
                Some(lit) => lit.value() == "C",
                None => true,
            });
            if !is_c {
                return Err(Error::new(
                    bare_fn.span(),
                    "function pointer in `#[c_api]` must use `extern \"C\"`",
                ));
            }
            let mut params = Vec::new();
            for BareFnArg { ty, .. } in &bare_fn.inputs {
                params.push(render_type_with_decl(ty, false, "")?);
            }
            if bare_fn.variadic.is_some() {
                params.push("...".into());
            }
            let param_list = if params.is_empty() {
                "void".into()
            } else {
                params.join(", ")
            };
            let ptr_part = if is_const_here {
                if decl.is_empty() {
                    "(*const)".into()
                } else {
                    format!("(*const {decl})")
                }
            } else {
                format!("(*{decl})")
            };
            let fn_decl = format!("{ptr_part}({param_list})");
            match &bare_fn.output {
                ReturnType::Default => Ok(format!("void {fn_decl}")),
                ReturnType::Type(_, ret) => render_type_with_decl(ret, false, &fn_decl),
            }
        }
        Type::Path(type_path) => {
            if type_path.qself.is_some() {
                return Err(Error::new(
                    type_path.span(),
                    "qualified self paths are not supported in `#[c_api]`",
                ));
            }
            let seg = type_path
                .path
                .segments
                .last()
                .ok_or_else(|| Error::new(type_path.span(), "empty type path"))?;
            let ident = seg.ident.to_string();

            // Nullable extern C function pointers have the same C declaration.
            if ident == "Option"
                && let PathArguments::AngleBracketed(args) = &seg.arguments
                && args.args.len() == 1
                && let Some(GenericArgument::Type(inner @ Type::BareFn(_))) = args.args.first()
            {
                return render_type_with_decl(inner, is_const_here, decl);
            }

            // Only `VaList<'_>` is allowed to carry generic lifetime arguments.
            match &seg.arguments {
                PathArguments::None => {}
                PathArguments::AngleBracketed(args)
                    if ident == "VaList"
                        && args
                            .args
                            .iter()
                            .all(|a| matches!(a, GenericArgument::Lifetime(_))) => {}
                _ => {
                    return Err(Error::new(
                        seg.arguments.span(),
                        format!("generic arguments on `{ident}` are not supported in `#[c_api]`"),
                    ));
                }
            }

            let c_base = map_named_type(&ident).ok_or_else(|| {
                Error::new(
                    seg.ident.span(),
                    format!("unsupported FFI type `{ident}` in `#[c_api]`"),
                )
            })?;
            let prefix = if is_const_here {
                format!("const {c_base}")
            } else {
                c_base.to_string()
            };
            if decl.is_empty() {
                Ok(prefix)
            } else {
                Ok(format!("{prefix} {decl}"))
            }
        }
        Type::Tuple(tuple) if tuple.elems.is_empty() => {
            if decl.is_empty() {
                Ok("void".into())
            } else {
                Ok(format!("void {decl}"))
            }
        }
        Type::Paren(paren) => render_type_with_decl(&paren.elem, is_const_here, decl),
        Type::Group(group) => render_type_with_decl(&group.elem, is_const_here, decl),
        other => Err(Error::new(
            other.span(),
            "unsupported Rust type in `#[c_api]` (use C FFI primitives, pointers, arrays, or `#[c_api]` types)",
        )),
    }
}

fn map_named_type(ident: &str) -> Option<&'static str> {
    Some(match ident {
        "pthread_t" => "pthread_t",
        "pthread_key_t" => "pthread_key_t",
        "pthread_mutex_t" => "pthread_mutex_t",
        "pthread_cond_t" => "pthread_cond_t",
        "pthread_rwlock_t" => "pthread_rwlock_t",
        "pthread_once_t" => "pthread_once_t",
        "pthread_condattr_t" => "pthread_condattr_t",
        "pthread_attr_t" => "pthread_attr_t",
        "pthread_mutexattr_t" => "pthread_mutexattr_t",
        "socklen_t" => "socklen_t",
        "sa_family_t" => "sa_family_t",
        "in_port_t" => "in_port_t",
        "in_addr_t" => "in_addr_t",
        "nfds_t" => "nfds_t",
        "Sockaddr" => "struct sockaddr",
        "SockaddrStorage" => "struct sockaddr_storage",
        "InAddr" => "struct in_addr",
        "SockaddrIn" => "struct sockaddr_in",
        "Pollfd" => "struct pollfd",
        "Hostent" => "struct hostent",
        "Servent" => "struct servent",
        "Addrinfo" => "struct addrinfo",
        "EpollEvent" => "struct epoll_event",
        "Itimerspec" => "struct itimerspec",
        "Msghdr" => "struct msghdr",
        "Iovec" => "struct iovec",
        "eventfd_t" => "eventfd_t",
        // core::ffi primitives
        "c_void" => "void",
        "c_char" => "char",
        "c_schar" => "signed char",
        "c_uchar" => "unsigned char",
        "c_short" => "short",
        "c_ushort" => "unsigned short",
        "c_int" => "int",
        "c_uint" => "unsigned int",
        "c_long" => "long",
        "c_ulong" => "unsigned long",
        "c_longlong" => "long long",
        "c_ulonglong" => "unsigned long long",
        // Rust primitives
        "usize" => "size_t",
        "isize" => "ssize_t",
        "f32" => "float",
        "f64" => "double",
        "i8" => "int8_t",
        "u8" => "uint8_t",
        "i16" => "int16_t",
        "u16" => "uint16_t",
        "i32" => "int32_t",
        "u32" => "uint32_t",
        "i64" => "int64_t",
        "u64" => "uint64_t",
        // C standard / POSIX typedefs
        "VaList" => "va_list",
        "ssize_t" => "ssize_t",
        "off_t" => "off_t",
        "time_t" => "time_t",
        "wchar_t" => "wchar_t",
        "wint_t" => "wint_t",
        "wctype_t" => "wctype_t",
        "MbState" => "mbstate_t",
        "pid_t" => "pid_t",
        "mode_t" => "mode_t",
        "uid_t" => "uid_t",
        "gid_t" => "gid_t",
        "dev_t" => "dev_t",
        "ino_t" => "ino_t",
        "nlink_t" => "nlink_t",
        "blksize_t" => "blksize_t",
        "blkcnt_t" => "blkcnt_t",
        "suseconds_t" => "suseconds_t",
        "clockid_t" => "clockid_t",
        "sig_atomic_t" => "sig_atomic_t",
        "sigset_t" => "sigset_t",
        "SigHandler" => "__saeos_sighandler_t",
        "intmax_t" => "intmax_t",
        "uintmax_t" => "uintmax_t",
        // C structs and opaque handles defined in libsaeos
        "File" => "FILE",
        "Directory" => "DIR",
        "Stat" => "struct stat",
        "Dirent" => "struct dirent",
        "Timespec" => "struct timespec",
        "CTermios" => "struct termios",
        "Timeval" => "struct timeval",
        "CalendarTime" => "struct tm",
        "LocaleConvention" => "struct lconv",
        "clock_t" => "clock_t",
        "fexcept_t" => "fexcept_t",
        "DivResult" => "div_t",
        "LdivResult" => "ldiv_t",
        "LldivResult" => "lldiv_t",
        "Sigaction" => "struct sigaction",
        "Siginfo" => "siginfo_t",
        "Passwd" => "struct passwd",
        "Group" => "struct group",
        "Utimbuf" => "struct utimbuf",
        "Statfs" => "struct statfs",
        "Rusage" => "struct rusage",
        "FdSet" => "fd_set",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_attr_err(attr: &str, needle: &str) {
        let err = parse_attr(attr.parse().unwrap()).unwrap_err().to_string();
        assert!(err.contains(needle), "expected `{needle}` in `{err}`");
    }

    fn expect_render_err(attr: &str, code: &str, needle: &str) {
        let parsed = parse_attr(attr.parse().unwrap()).unwrap();
        let item: Item = syn::parse_str(code).unwrap();
        let err = render_item(&parsed, &item).unwrap_err().to_string();
        assert!(err.contains(needle), "expected `{needle}` in `{err}`");
    }

    #[test]
    fn rejects_invalid_attributes() {
        expect_attr_err(r#"header = "nonexistent.h""#, "unknown C SDK header");
        expect_attr_err("opaque", "requires `header =");
        expect_attr_err(
            r#"header = "unistd.h", bogus = "1""#,
            "unknown `#[c_api]` argument",
        );
    }

    #[test]
    fn rejects_non_public_items() {
        expect_render_err(
            r#"header = "unistd.h""#,
            r#"extern "C" fn hidden() {}"#,
            "must be `pub`",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "static HIDDEN: c_int = 0;",
            "must be `pub`",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "#[repr(C)] struct Hidden { a: c_int }",
            "must be `pub`",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "const HIDDEN: c_int = 1;",
            "must be `pub`",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "type Hidden = c_int;",
            "must be `pub`",
        );
    }

    #[test]
    fn rejects_wrong_abi_and_generics() {
        expect_render_err(
            r#"header = "unistd.h""#,
            "pub fn rust_abi() {}",
            "extern \"C\"",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            r#"pub extern "Rust" fn rust_abi() {}"#,
            "extern \"C\"",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            r#"pub extern "C" fn generic<T>(x: *const T) {}"#,
            "cannot be generic",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "#[repr(C)] pub struct Generic<T> { x: *const T }",
            "cannot be generic",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "pub type Generic<T> = *const T;",
            "cannot be generic",
        );
        expect_render_err(
            r#"header = "stdlib.h""#,
            r#"pub extern "C" fn bad_cb(f: fn(c_int)) {}"#,
            "extern \"C\"",
        );
    }

    #[test]
    fn rejects_non_repr_c_and_tuple_structs() {
        expect_render_err(
            r#"header = "time.h""#,
            "pub struct MissingRepr { pub x: c_int }",
            "#[repr(C)]",
        );
        expect_render_err(
            r#"header = "time.h""#,
            "#[repr(C)] pub struct TupleStruct(pub c_int);",
            "named fields",
        );
    }

    #[test]
    fn rejects_non_ffi_rust_types() {
        for bad_ty in ["String", "&str", "&[u8]", "Option<c_int>", "Vec<u8>"] {
            let code = format!(r#"pub extern "C" fn bad(x: {bad_ty}) {{}}"#);
            let parsed = parse_attr(r#"header = "unistd.h""#.parse().unwrap()).unwrap();
            let item: Item = syn::parse_str(&code).unwrap();
            assert!(
                render_item(&parsed, &item).is_err(),
                "expected `{bad_ty}` to be rejected"
            );
        }
    }

    #[test]
    fn rejects_self_referential_and_complex_consts() {
        expect_render_err(
            r#"header = "fcntl.h""#,
            "pub const O_CREAT: c_int = raw::O_CREAT as c_int;",
            "cannot reference itself",
        );
        expect_render_err(
            r#"header = "fcntl.h""#,
            "pub const BAD: c_int = 1 + 2;",
            "unsupported constant expression",
        );
    }

    #[test]
    fn rejects_unsupported_item_kinds() {
        expect_render_err(
            r#"header = "unistd.h""#,
            "pub enum Bad { A }",
            "only supported on",
        );
        expect_render_err(
            r#"header = "unistd.h""#,
            "pub trait Bad {}",
            "only supported on",
        );
        expect_render_err(
            r#"header = "errno.h""#,
            "impl Errno { pub fn not_const() {} }",
            "at least one `pub const`",
        );
    }

    #[test]
    fn detects_raw_export_attributes() {
        for snippet in [
            "#[no_mangle] pub extern \"C\" fn a() {}",
            "#[unsafe(no_mangle)] pub extern \"C\" fn a() {}",
            "#[unsafe(export_name = \"foo\")] pub extern \"C\" fn a() {}",
            "#[cfg_attr(feature = \"c-sdk\", unsafe(no_mangle))] pub extern \"C\" fn a() {}",
        ] {
            let Item::Fn(func) = syn::parse_str(snippet).unwrap() else {
                panic!("expected fn");
            };
            assert!(
                has_raw_export_attr(&func.attrs).is_some(),
                "failed to detect raw export on `{snippet}`"
            );
        }
    }
}
