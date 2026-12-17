# Native C development, Lua, and Bash

`make dev BOOT=bios` boots the BIOS development image. Use `make dev` for
UEFI. The host needs Clang, LLD, LLVM archive tools, CMake, Ninja, GNU Make,
Perl, curl, patch, xz, QEMU, and the project's Rust toolchain. The first host build
downloads and builds the pinned tools. Use `SAEOS_LLVM_JOBS` to limit build
parallelism and `MEM` to override the default 2 GiB guest memory.

Both development runners default to `DEV_KERNEL_PROFILE=dev-kernel`. This
builds the kernel at optimization level 2 with debug information, debug
assertions and overflow checks. Set `DEV_KERNEL_PROFILE=dev` to single-step
an unoptimized kernel or `DEV_KERNEL_PROFILE=release` for a release build.

## Dynamic C programs

Guest `cc` builds PIE executables using `/lib/ld-saeos-x86_64.so.1` and
`/lib/libc.so.1`. Use `cc -static` for a self-contained executable, including
when compiling separate objects for a static link. Boot programs remain static.
The host's `make dynamic-sdk` installs both modes into `target/saeos-sdk`.
Its `saeos-cc` defaults to static and accepts `-pie` and `-shared`.

For a guest application that calls functions from a library in its directory,
run these commands from Bash with your own C sources.

```sh
cc -fPIC -shared physics.c -o libphysics.so
cc main.c -L. -lphysics -Wl,-rpath,'$ORIGIN' -o demo
ldd ./demo
./demo
```

The loader follows paths containing a slash directly. For bare names it checks
already loaded SONAMEs, `LD_LIBRARY_PATH`, the referencing object's RUNPATH,
`/lib`, then `/usr/lib`. Secure execution ignores environment paths and
RUNPATH. `ldd FILE` lists resolved dependencies without running constructors.
Startup failures print a diagnostic on stderr and exit with status 127.
Use `dlerror()` from `<dlfcn.h>` to retrieve a runtime loading error.

The dev image also provides `/lib/ld.so` as a short name for
`/lib/ld-saeos-x86_64.so.1`. From the Lua build directory, try

```sh
/lib/ld.so ./lua -v
/lib/ld.so --list ./lua
/lib/ld.so --library-path . --list ./game.so
/lib/ld.so --library-path . ./lua -e 'print(require("game").simulate(100))'
```

Direct execution loads a dynamic SaeOS PIE or fixed-address executable from
the given path. The loader passes everything after the program name through
as arguments. Use `--` before a path beginning with a dash. `--list` accepts
an executable or shared library and skips constructors and program startup.
`--library-path DIR:DIR` replaces the loader's `LD_LIBRARY_PATH` search for
this invocation, including later `dlopen` calls. It leaves the environment
unchanged and is ignored in secure mode.

The x86-64 loader uses SysV or GNU hashes and RELA relocations.
Build plugins with `-fPIC` to use dynamic
TLS. Initial-exec TLS needs startup allocation. Synchronize all callers before
closing the final handle. A library stays resident while another live object
depends on it or a registered destructor needs it. IFUNC,
packed relocations, TLSDESC and text relocations are unsupported.

### Lazy binding

Dynamic links default to eager resolution and full RELRO. To defer calls
through the traditional x86-64 procedure linkage table (PLT), pass
`-Wl,-z,lazy` when linking each eligible object. For example, in Bash:

```sh
cc -fPIC -shared -Wl,-z,lazy physics.c -o libphysics.so
cc -Wl,-z,lazy main.c -L. -lphysics -Wl,-rpath,'$ORIGIN' -o demo
LD_DEBUG=bindings,statistics ./demo
LD_BIND_NOW=1 ./demo
```

The host driver accepts the same linker options with `-pie` or `-shared`.
Use `-Wl,-z,now` to request eager resolution explicitly. Lazy links leave
PLT slots writable outside GNU RELRO for the object's lifetime. The loader
seals the declared RELRO pages in both modes and never makes code writable.
Forcing eager binding at runtime leaves the link-time page layout unchanged.

Libraries still load at startup. Only eligible function calls through PLT
slots are deferred. Data, TLS and non-PLT references resolve immediately.
The first call binds using the current global and local lookup scope, keeps
the provider mapped and caches the address for subsequent calls. The
trampoline supports the SaeOS x87/SSE ABI. AVX and alternate PLT layouts
are unsupported.

`dlopen(path, RTLD_LAZY)` permits deferred calls in eligible libraries.
`RTLD_NOW` resolves the group's remaining imports, including on reopen.
Failed promotion returns `NULL` with a `dlerror()` message and leaves
existing handles usable. Calling an unresolved required function with
no provider ends the process with status 127. Libraries linked with NOW,
including shared libc, always resolve eagerly.

### Loader diagnostics

Any nonempty `LD_BIND_NOW` forces eager binding process-wide. A nonempty
`LD_BIND_NOT` leaves lazy slots uncached so every call repeats the lookup.
Eager binding takes precedence. Secure execution forces eager binding and
ignores both variables and `LD_DEBUG`.

Use `LD_DEBUG=help ./demo` to list categories and exit. Separate categories
with commas, colons or whitespace. Diagnostics go to stderr. Unknown
categories produce a warning.

| Category | Events |
|---|---|
| `libs` | Dependency searches and selected files |
| `files` | Mapping, reuse and unmapping |
| `reloc` | Binding policy per object |
| `symbols` | Symbol lookup candidates |
| `bindings` | Caller, provider, symbol and binding mode |
| `versions` | Required versions, selected versions and providers |
| `audit` | Auditor startup, searches, object events, function bindings and redirects |
| `namespaces` | Public namespace creation, root loads, retirement and destruction |
| `statistics` | Startup and normal-exit summaries, audit timing, namespace counters and inspection counters |
| `all` | All diagnostics |

`plt` counts eager plus initially deferred slots. `published` counts first-call
updates, `promoted` counts updates on NOW promotion, and `repeated` counts
uncached resolutions. Concurrent callers can produce more resolver `entries`
than updates. `outstanding` excludes unloaded slots. `startup_ns` measures
loader setup after environment parsing through TLS installation, before
application startup. `resolver_ns` measures cumulative resolver work inside
the loader lock. Both use the guest monotonic clock.

### Preloading and symbol lookup

Use `LD_PRELOAD` in Bash to load libraries before ordinary dependencies.
Use `/lib/ld.so --preload LIST PROGRAM` to limit the override to one launch.
The command-line option leaves the environment unchanged, so a subsequent
`execve` only inherits preloads supplied through the environment. Both
`ldd FILE` and `--list` show preloads without running their constructors.

Separate names with colons or ASCII whitespace. Quote literal `$ORIGIN` to
refer to the main executable's directory. Bare names use the regular search
path. A missing environment preload produces a warning. A missing explicit
preload, malformed library, missing dependency or unresolved required import
stops startup with status 127. Secure execution ignores both preload sources.

The executable's exported definitions come first, followed by environment
preloads, repeated `--preload` lists in order, breadth-first startup dependencies
and later global libraries. Preloads stay mapped for the process lifetime.
Static programs and internally bound calls, including libc's `-Bsymbolic`
references, bypass interposition.

In a wrapper, use `dlsym(RTLD_NEXT, "name")` from `<dlfcn.h>` to find the next
visible definition after the calling library. Check `dlerror()` on failure.
A global wrapper cannot search unrelated local plugins. A local caller can
continue within its load group. Explicit handles still search the named
object and its dependencies.

### GNU symbol versions

Use a version script to publish multiple implementations under one symbol
name. In the Lua demo directory, `versions/physics.c` contains both aliases.

```c
int simulate_v1(int x) { return x + 1; }
int simulate_v2(int x) { return x * 2; }
__asm__(".symver simulate_v1,simulate@PHYSICS_1.0");
__asm__(".symver simulate_v2,simulate@@PHYSICS_2.0");
```

Save the following as `v2.map`.

```ld
PHYSICS_1.0 { global: simulate; local: *; };
PHYSICS_2.0 { global: simulate; } PHYSICS_1.0;
```

```sh
cc -shared -fPIC physics.c -Wl,-soname,libphysics.so,--version-script=v2.map -o libphysics.so
ldd -v game.so
/lib/ld.so --list-versions game2.so
```

The double `@@` selects the default for new links and ordinary `dlsym`.
A single `@` leaves an implementation available to existing versioned
consumers. Parent nodes document ABI history. Each symbol still needs the
requested version. The loader checks required nodes on the declared provider
before constructors, even with lazy binding. A missing weak requirement
alone does not prevent loading. An unresolved strong import can still fail
at relocation or first call.

Use `dlvsym(handle, "simulate", "PHYSICS_1.0")` from `<dlfcn.h>` to request
an exact definition. Explicit handles, `RTLD_DEFAULT` and caller-relative
`RTLD_NEXT` use the same scopes as `dlsym`. Check `dlerror()` on failure.
Unversioned preloads can wrap a versioned relocation. A versioned preload
must match the requested name and version. Explicit `dlvsym` skips unversioned
wrappers. Both inspection commands show dependencies, requirements and
definitions without invoking the target.

### Upgrading libc.so.1

Upgrade the interpreter and its copies at `/lib/ld.so` and `/bin/ldd` first.
The v1.5 loader supports v1.2, v1.3 and v1.4 libc through private ABIs 2, 3 and 4.
Then install the versioned `/lib/libc.so.1` and matching SDK. The v1.5 libc
advertises `SAEOS_RUNTIME_5` and retains `SAEOS_RUNTIME_3` and `SAEOS_RUNTIME_4`
for older loaders. A v1.4 loader can still run existing applications with the new
libc through ABI 4. Public linker namespaces (`dlmopen`, `dl_iterate_namespaces`)
and private namespace libc instances require the ABI 5 pair; calling them on an
older runtime returns a controlled `dlerror()` diagnostic. The public SONAME
remains unchanged.

For an unchanged v1.2 loader, install the host SDK artifact
`target/saeos-sdk/compat/v1.2/libc.so.1` as `/lib/libc.so.1` and keep using
unversioned applications and plugins. That loader rejects version metadata.
The compatibility build lacks `dlvsym`. Rebuild clients needing versioned
imports only after both loader and libc are upgraded.

The source manifests `userspace/c-sdk/SAEOS_1.0`, `SAEOS_1.1`, `SAEOS_1.2` and
`SAEOS_1.3` assign the 464 base exports, `dlvsym`, the four v1.4 introspection
exports, and `dlmopen` / `dl_iterate_namespaces` respectively. Preserve existing
assignments when adding a new manifest and extend `scripts/libc-abi.py` for the
next ABI node. The build checks generated headers and both shared export tables.
Run `make libc-abi-test` with Git revisions `e75f9a4`, `30de6e1` and `f9d01a2`
available locally. The test extracts the historical sources under
`target/ldso-history` and runs unchanged executables built with each release's SDK.

## Lua

To build and install Lua 5.4.9 directly inside SaeOS (dynamically linked PIE +
`liblua.so.5.4` by default, or static with `--static`), run:

```sh
/usr/share/saeos-dev/bootstrap-lua.sh --install-system
```

Or for a static `/bin/lua` and `/bin/luac`:

```sh
/usr/share/saeos-dev/bootstrap-lua.sh --static --install-system
```

When run as `sae`, `bootstrap-lua.sh --install-system` fetches, verifies,
builds, and stages Lua unprivileged, then automatically elevates via `/bin/doas`
(`--install-system-only`, root-only `uid=0, gid=0`) to install `/bin/lua`,
`/bin/luac`, `/lib/liblua.so.5.4` (dynamic) or `/usr/lib/liblua.a` (static), and
headers under `/usr/include/`. Pass `--install [PREFIX]` for a local install,
`--tarball FILE` for offline builds, or `--lazy` for lazy PLT binding.

For the full dynamic loader demo suite (preload, lazy binding, symbol versions,
auditing, and namespaces), from a writable guest directory such as `/home/sae`,
run

```sh
bash /usr/share/saeos-dev/lua.sh
```

The script downloads Lua 5.4.9 over HTTPS, checks its SHA-256 digest, builds
dynamic Lua and luac, and tests a native plugin with a TLS counter. It creates
`lua-native` in the current directory and refuses to overwrite an existing
build. Everything stays in RAM. No root login is needed.

```sh
cd lua-native
./lua
```

At the Lua prompt, try the following. Each new process starts its own counter.

```lua
game = require("game")
print(game.simulate(100))  -- 101
print(game.simulate(100))  -- 102
```

The bootstrap also builds two overrides. Exit Lua and try these from Bash in
`lua-native`. Each command runs the same plugin twice in a fresh process.

```sh
demo='local g=require("game"); print(g.simulate(100)); print(g.simulate(100))'
LD_PRELOAD=./override.so ./lua -e "$demo"                      # 9001, 9001
LD_PRELOAD=./wrapper.so ./lua -e "$demo"                       # 9001, 9002
/lib/ld.so --preload ./wrapper.so:./override.so ./lua -e "$demo" # 17901, 17901
/lib/ld.so --list --preload ./wrapper.so ./lua
./lua -e "$demo"                                               # 101, 102
```

`override.so` returns a constant. `wrapper.so` adds 8900 to the result from
`RTLD_NEXT`. Its explicit dependency on `libphysics.so` makes the original
available at startup even though Lua loads `game.so` locally.

### Watch Lua bind its first call

The bootstrap also builds `lua-lazy` with a separate runtime in `lazy/`.
Only this runtime uses a generated copy of Lua's `loadlib.c` that opens
plugins with `RTLD_LAZY`. The ordinary `lua` keeps upstream's `RTLD_NOW`.
Run the following in Bash from `lua-native`:

```sh
demo='local g=require("game"); print(g.simulate(100)); print(g.simulate(100))'
LD_DEBUG=bindings ./lua-lazy -e "$demo"
LD_DEBUG=bindings LD_BIND_NOW=1 ./lua-lazy -e "$demo"
LD_DEBUG=bindings LD_BIND_NOT=1 ./lua-lazy -e "$demo"
LD_DEBUG=bindings LD_PRELOAD=./wrapper.so ./lua-lazy -e "$demo"
LD_DEBUG=statistics ./lua-lazy -e "$demo"
```

Look for the `simulate` binding from `game.so`. It occurs once on first use,
during `require` under NOW, and twice with caching disabled. The wrapper
changes the results from 101 and 102 to 9001 and 9002.

On the host, `make ldso-lazy-test`, `make ldso-binding-test` and
`make ldso-debug-test` share the BIOS and UEFI loader suite.
`make ldso-bench` compares the same guest-built `lua-lazy` with and without
`LD_BIND_NOW`. It measures elapsed time from fork through process exit for
minimal startup, standard library use, module import, one simulation and
1,000 simulations. Each mode gets five warm-ups and 30 alternating timed
runs. Median and p95 are in nanoseconds. Separate untimed launches report
loader counters. The benchmark has no speed threshold.

### Two generations of Lua plugins

The same bootstrap creates `lua-native/versions`. It builds the old plugin,
replaces the provider, builds the new plugin and verifies the original
plugin's checksum. From `lua-native`, run these commands in Bash.

```sh
cd versions
both='print(require("game").simulate(100), require("game2").simulate(100))'
../lua -e "$both"                                      # 101  200
../lua-lazy -e "$both"                                 # 101  200
LD_PRELOAD=../override.so ../lua -e "$both"            # 9001 9001
/lib/ld.so --preload ./versioned-wrapper.so ../lua -e "$both"  # 101 9100
LD_DEBUG=versions,bindings ../lua-lazy -e "$both"
../lua -e 'p=require("multiphysics"); print(p.legacy(100), p.modern(100))'
LD_LIBRARY_PATH=./legacy ../lua -e 'require("game2")'   # missing PHYSICS_2.0
```

The wrapper exports only `simulate@PHYSICS_2.0` and calls that same version
through `dlvsym(RTLD_NEXT, ...)`. Its retained dependency keeps the provider
in startup scope. The downgrade affects just one process.

### Inspecting a running program

DynaSae v1.4 adds four exports in `SAEOS_1.2`. Include `<link.h>` for
the ELF records, audit callbacks and iterator. Include `<dlfcn.h>` for
handle and address queries. These APIs require a dynamic executable.

* `dl_iterate_phdr(callback, data)` visits the main program, interpreter
  and loaded libraries. It pins the current snapshot through the last
  callback. Returning a nonzero value ends iteration with that value.
  Nested iteration and loading are supported. A new snapshot sees later
  additions and removals. Check the size argument before reading extensions
  such as `dlpi_adds`, `dlpi_subs` and the calling thread's TLS fields.
* `dladdr(address, &info)` returns nonzero for a mapped image. The symbol
  may be absent even on success. `dladdr1` adds a pointer to the symbol
  record with `RTLD_DL_SYMENT` or the image with `RTLD_DL_LINKMAP`.
* Pass an open handle to `dlinfo`. Use `RTLD_DI_LINKMAP`, `RTLD_DI_LMID`,
  `RTLD_DI_ORIGIN` (provide a path-sized buffer), `RTLD_DI_TLS_MODID`,
  `RTLD_DI_TLS_DATA` or `RTLD_DI_PHDR`. The last request returns the
  header count. A TLS query can return null before the first TLS access.
  On failure check `dlerror()`.

Keep a handle open while using pointers into its image. Coordinate with
other threads before calling `dlclose`. Treat link maps as read-only.
Use the iterator to inspect a changing graph.

### Auditing Lua

After the bootstrap, run these commands from `lua-native`.

```sh
LD_AUDIT=./audit.so ./lua-lazy
```

```lua
localLoader = require("loader")
localLoader.modules()
game = require("game")
print(game.simulate(100), game.simulate(100))  -- 101 102
localLoader.modules()
print(localLoader.changes())
sym = localLoader.symbol("./libphysics.so", "simulate")
print(sym.library, localLoader.address(sym.address).symbol)
print(#localLoader.headers("./game.so"), localLoader.tls("./libphysics.so").module)
```

The first lazy call binds the function. The second uses the published target.
The inspector copies metadata into Lua tables. Addresses are valid only
while the corresponding module remains loaded. Exit Lua before trying
the other auditors.

```sh
run='print(require("game").simulate(100))'
LD_AUDIT=./search.so ./lua -e "$run"                             # 200
/lib/ld.so --audit ./redirect.so ./lua -e "$run"                 # 9001
LD_AUDIT=./redirect.so:./audit.so:./counter.so ./lua-lazy -e "$run"
LD_DEBUG=audit,statistics LD_AUDIT=./counter.so ./lua-lazy -e "$run"
cd versions
LD_AUDIT=./audit-v2.so ../lua-lazy -e 'print(require("game").simulate(100), require("game2").simulate(100))'  # 101 9001
```

The guest sources are in `/usr/share/saeos-dev/lua-audit.c` and
`lua-inspect.c`. The version-selective auditor uses the defining map's
version tables and the symbol index. It leaves the old implementation alone.

### Writing an auditor

Build a trusted shared object with `cc -fPIC -shared audit.c -o audit.so`.
The loader calls `la_version` before auditor constructors. Return
`LAV_CURRENT` (2) or the supported older revision 1. Other hooks are optional.

| Hook | Purpose |
| --- | --- |
| `la_activity` | Observe add, delete and consistent phases |
| `la_objsearch` | Return a candidate path, rewrite it or return null to reject it |
| `la_objopen` | Set per-object cookies and request `LA_FLG_BINDFROM` and/or `LA_FLG_BINDTO` |
| `la_preinit` | Observe the transition to the application with ABI 4 libc |
| `la_symbind64` | Return the supplied absolute function address or an executable replacement |
| `la_objclose` | Retire the cookie before unmapping |

A binding needs both the referring object's FROM and the defining object's
TO flags. Eager binding, first-use PLT resolution, `dlsym` and `dlvsym`
share this path. `LA_SYMB_DLSYM` marks explicit lookups. Later auditors
receive the preceding address and `LA_SYMB_ALTVALUE` after a redirect.
Data and TLS symbols are excluded. There are no per-call PLT entry/exit
callbacks. Use `LD_BIND_NOT=1` with lazy PLT calls to observe rebinding.

Colon-separated `LD_AUDIT` entries run before repeated `--audit` lists.
Duplicate files are skipped. Both loader names accept the option. It applies
to that invocation only. Environment failures warn and skip the auditor.
An invalid explicit request exits with status 127. Secure execution ignores
audit requests. Listing and version inspection never execute auditors.

Each accepted auditor and its eager dependencies live in a pinned private
graph with separate lookup, libc heap and TLS state. Its symbols are absent
from the application's search scope and debugger list. This isolates names
within one address space. Only run trusted code. Use private lookups and
read-only inspection inside hooks. Calls to `dlopen` and `dlclose` from
auditors fail. Avoid starting threads or waiting for other threads inside
callbacks. Audited startup TLS has a combined 16 MiB limit.

### Linker namespaces

DynaSae v1.5 adds `dlmopen` (in `<dlfcn.h>`) and `dl_iterate_namespaces` (in
`<link.h>`) under `SAEOS_1.3`. Up to 16 public namespaces can be live alongside
the base namespace (`LM_ID_BASE`), with monotonically increasing IDs so stale IDs
and closed handles never alias newly created namespaces.

```c
#include <dlfcn.h>
#include <link.h>

void *first = dlmopen(LM_ID_NEWLM, "./plugin.so", RTLD_NOW | RTLD_LOCAL);
Lmid_t id;
dlinfo(first, RTLD_DI_LMID, &id);
void *helper = dlmopen(id, "./helper.so", RTLD_NOW);
```

* **Visibility and lookup:** Each public namespace starts with its own dependency
  graph and does not inherit application exports or `LD_PRELOAD` libraries.
  `RTLD_GLOBAL`, `RTLD_DEFAULT` and `RTLD_NEXT` operate within the owning
  namespace. Explicit handles can be passed across namespaces and always resolve
  against their owning namespace's graph; lazy PLT slots carry process-wide
  object tokens so calls through foreign function pointers bind in their own
  namespace. Auditors observe public namespace IDs in `la_objopen`, can redirect
  searches and function bindings, and keep their own private graphs inaccessible
  to applications.
* **Private libc and ownership:** When a public namespace depends on `libc.so.1`,
  it gets an independent libc instance with its own mmap-backed heap, `errno`,
  stdio streams, environment copy and namespace-owned exit handlers. Memory must
  be freed by the runtime that allocated it, and `FILE *` streams are not
  interchangeable across libc instances. Exchange scalar values, caller-owned
  buffers or paired allocate/free callbacks across namespaces.
* **Threads and callback lifetime:** Thread creation, `pthread_join`,
  `pthread_exit` and pthread keys are coordinated process-wide so threads started
  inside a namespace can be joined from another namespace. Active thread entry
  points, registered TLS/pthread-key destructors, `dl_iterate_namespaces`
  snapshots and active callbacks pin a retiring namespace until released; once
  the last reference and pin drop, exit handlers and finalizers run once, private
  libc streams flush, TLS and heaps are reclaimed, and the slot becomes reusable.
  Callers must still synchronize raw exported function pointers with `dlclose`.
* **TLS limits:** Each dynamically linked thread reserves 256 KiB of demand-backed
  static TLS address space for late initial-exec modules (including private libc
  instances). Exceeding the reserve or alignment limit returns a controlled
  `dlerror()` failure without leaving partially registered objects. Dynamic TLS
  uses process-wide monotonic module IDs. Linker namespaces share one process
  address space and are not a security sandbox.

#### Namespace Lua demonstrations

`bash /usr/share/saeos-dev/lua.sh` builds four guest demonstrations under
`lua-native/namespaces` (`namespace.so`, `libphysics.so`, `legacy/`, `modern/`,
`nested/` and `demo.lua`) and verifies all of them automatically. Try them
interactively from `lua-native/namespaces`:

```sh
cd lua-native/namespaces
../lua demo.lua
LD_DEBUG=namespaces,statistics ../lua demo.lua
../lua -e '
  ns = require("namespace")
  a, b = ns.new(), ns.new()
  p1, p2 = a:load("./libphysics.so"), b:load("./libphysics.so")
  print(p1.simulate(100), p1.simulate(100), p2.simulate(100), p2.simulate(100))
  a:close(); b:close()
'
../lua -e '
  ns = require("namespace")
  earth = ns.lua("./legacy/libphysics.so.1")
  mars  = ns.lua("./modern/libphysics.so.1", true)
  earth:execute("counter = 42"); mars:execute("counter = 9001")
  print(earth:eval("counter"), mars:eval("counter"))
  earth:close(); mars:close()
'
```

The four demonstrations exercise independent copies of `libphysics.so`
(`101, 102` each), conflicting `libphysics.so.1` SONAMEs (`101` vs `200` in both
orders under eager, lazy and audited modes), atomic hot plugin replacement while
preserving existing mappings, and two isolated nested `liblua.so.5.4` runtimes
loading conflicting native modules with independent globals and TLS.

### Debugging and measuring the loader

The main executable's `DT_DEBUG` points to a version-2-compatible extended
rendezvous (`struct r_debug_extended`, preserving the `struct r_debug` prefix).
Base-namespace maps start at `r_map`, and public namespace rendezvous records
chain through `r_next` (excluding private auditors). Break on `r_brk` to observe
`RT_ADD`, `RT_DELETE` and `RT_CONSISTENT` transitions. Run `make ldso-gdb-test`
and `make ldso-namespace-gdb-test` with Python-enabled GDB and QEMU to observe
duplicate SONAMEs at distinct addresses and namespace teardown. The BIOS and UEFI
guest suites also cover `make dlmopen-test`, `make ldso-namespace-test`,
`make ldso-namespace-tls-test`, `make ldso-namespace-thread-test`,
`make ldso-namespace-audit-test`, `make ldso-namespace-stress-test`,
`make ldso-audit-test` and `make ldso-introspection-test`.

On an idle host, run `make ldso-perf-test` to compare v1.4 (`f9d01a2`) with v1.5
with auditing disabled. On each firmware and binding mode, the five-workload
geometric mean may increase by at most 5% and each individual median by at most
10%. Run `make ldso-namespace-bench` to measure base `dlopen` versus `dlmopen`
across 1, 2, 4, 8 and 16 simultaneous public namespaces in eager, lazy, uncached
and audited modes (publishing `target/ldso-v1.5-namespace-{time,memory,stats}.csv`).
Run `make ldso-audit-bench` for the separate v1.4 audit overhead comparison.

#### v1.5 acceptance measurements

With auditing disabled and demand-backed anonymous TLS reserves, the five-workload
geometric mean relative to v1.4 changed by **-0.03%** (lazy) and **-0.00%**
(eager) on BIOS, and **+0.08%** (lazy) and **-0.10%** (eager) on UEFI. The
largest individual median increase was +0.35% (`UEFI stdlib eager`).

Measured KVM medians from `make ldso-namespace-bench` (`BIOS` / `UEFI`, eager
mode, warm iterations):

| Live namespaces | Create (ms) | Foreign lookup (µs) | Local lookup (µs) | Repeat call (µs) | Destroy (µs) | Nested Lua eval (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 (base `dlopen`) | 0.37 / 2.51 | 8.4 / 9.1 | 8.0 / 8.1 | 0.04 / 0.04 | 59.1 / 77.9 | 47.3 / 55.0 |
| 1 | 9.09 / 8.11 | 8.6 / 8.9 | 8.1 / 7.9 | 0.04 / 0.04 | 233.3 / 257.7 | 50.6 / 50.5 |
| 4 | 12.71 / 12.97 | 8.7 / 9.0 | 8.1 / 7.9 | 0.04 / 0.04 | 2277.2 / 491.8 | 51.5 / 52.8 |
| 16 | 1108.43 / 948.85 | 40041.6 / 33033.5 | 12037.9 / 10008.0 | 0.04 / 0.04 | 232197.2 / 203587.8 | 60.7 / 58.5 |

All 16 public namespace slots reached `peak=16`, returned to `live=0` with
`tls_peak=16896` bytes, and held constant live loader allocations across all 30
measured cycles. See the host repository's `docs/ldso-v1.5-benchmark.csv`,
`docs/ldso-v1.5-namespace-time.csv`, `docs/ldso-v1.5-namespace-memory.csv` and
`docs/ldso-v1.5-namespace-stats.csv` for full timings, memory and diagnostic
counters.

#### v1.4 acceptance measurements

With auditing disabled, the geometric mean of elapsed times relative to
v1.3 fell by 6.27% (lazy) and 8.59% (eager) on BIOS, and by 3.12% (lazy)
and 2.28% (eager) on UEFI. The largest individual increase was 3.1% for
the BIOS lazy repeat workload. These are KVM measurements on one host.

The separate audit run measured these medians in milliseconds for launching
lazy Lua, importing the plugin, simulating once and exiting.

| Firmware | Disabled | No-op | Counting | No-op + counting | Redirect |
| --- | ---: | ---: | ---: | ---: | ---: |
| BIOS | 26.06 | 81.00 | 87.28 | 97.89 | 86.14 |
| UEFI | 22.15 | 67.32 | 72.66 | 84.46 | 73.92 |

Even a no-op auditor starts a private graph. For short-lived commands this
can dominate total elapsed time. Redirection also changes the function's
work. All 20 microbenchmark configurations finished with the same live
loader allocation count they had after warm-up. See the host repository's
`docs/ldso-v1.4-benchmark.csv`, `docs/ldso-v1.4-audit.csv` and
`docs/ldso-v1.4-micro.csv` for the timings and diagnostic counters.

### Reproducing the v1.3 comparison

Run `make ldso-perf-v12-test` on an idle host. Each release runs three rounds
of the five workloads per firmware. The test uses the v1.2 loader, libc and
bootstrap from Git for the baseline. Both releases use the same kernel,
toolchain, benchmark driver and acceleration mode. Each round uses the
warm-ups and alternating samples described above. The CSV in
`target/ldso-v1.3-benchmark.csv` reports the median of each metric across
rounds. Version 1.2 lacks allocation counters, so those cells are blank.

The gate requires the geometric mean of lazy plugin workload time ratios
to improve by at least 10%. Each lazy plugin workload and the aggregate
of all five eager workloads may regress at most 5%. The separate
`make dynamic-test` checks correctness and stress stability.

Measured KVM medians in milliseconds for the v1.3 acceptance run follow.
Each pair gives v1.2 and v1.3 elapsed time, including process launch and exit.

| Lazy workload | BIOS v1.2 | BIOS v1.3 | UEFI v1.2 | UEFI v1.3 |
|---|---:|---:|---:|---:|
| Import plugin | 76.96 | 23.03 | 66.10 | 19.03 |
| First simulation | 101.47 | 23.15 | 86.07 | 19.97 |
| 1,000 simulations | 113.10 | 32.73 | 98.13 | 27.02 |

The BIOS first simulation still performed 206 lookups. Resolver time fell
from 38.95 to 2.81 ms. Statistics count allocation requests, including those
served from a reusable 64 KiB loader arena. Excess allocations use private
mappings released on free. `scopes` and `reused` count local scope builds and
hits. `bloom`, `candidates`, `comparisons`, `mismatches` and `validation_ns`
report hash rejections, inspected chain entries, version checks, rejected
versions and dependency validation time. The host repository includes the
full timing and counter data in `docs/ldso-v1.3-benchmark.csv`.

### Static Lua

For a static Lua build in the guest, run the following commands.

```sh
cd /home/sae
curl https://www.lua.org/ftp/lua-5.4.9.tar.gz > lua-5.4.9.tar.gz
sha256sum -c /usr/share/saeos-dev/lua.sha256
tar -xzf lua-5.4.9.tar.gz
cd lua-5.4.9/src
make generic CC="cc -static" AR="ar rcu" RANLIB=ranlib MYCFLAGS="-DLUA_USE_POSIX"
./lua -e 'print("Hello from Lua built inside SaeOS")'
```

Check the result of each command before continuing. The compiler uses the
installed SaeOS SDK and produces static x86-64 executables. The guest builds
`lua`, `luac`, and `liblua.a` in the source tree. The standard libraries use
the C locale and UTC.
The guest's source tree and build output live in RAM and disappear on reboot.

On the host, `make native-dynamic-lua-test` boots BIOS and UEFI guests. Each
guest retrieves the pinned archive from the local HTTPS fixture and builds
`liblua.so.5.4`, `lua`, `luac`, `game.so` and `libphysics.so`. The test uses
Lua's `require` to load the plugin and verifies a replacement library in a new
process. The test runs `userspace/c-sdk/lua.sh` with the fixture URL and CA,
then checks system installation and replacement in `userspace/c-sdk/dynamic-lua.h`.
`make ldso-preload-test` and `make rtld-next-test` share the BIOS and UEFI
loader suite. `make dynamic-test` also runs the host ELF tests, static SDK tests, dynamic
runtime checks, and 10,000 launch and plugin reload cycles.

Lua 5.4.9 is distributed under the [Lua license](https://www.lua.org/license.html).
The checked-in checksum is from the [Lua release archive](https://www.lua.org/ftp/).
LLVM components use the Apache 2.0 license with LLVM exceptions. Their
license files are installed under `/usr/share/licenses/llvm`.

## GNU Bash

The BIOS and UEFI development images include GNU Bash 5.3.20. From the
normal SaeOS prompt, start it with `/bin/bash` or run a script with
`/bin/bash script.bash`. This port enables Bash scripting in the C locale.
Readline, job control, process substitution, command timing, network
redirections, translations, and loadable builtins are disabled.

To rebuild Bash inside SaeOS, start in a writable directory that has no
`bash-native` subdirectory:

```sh
cd /home/sae
/bin/bash /usr/share/saeos-dev/bash/native-build.sh
./bash-native/build/bash --version
```

The rebuild verifies the bundled source archive and uses the guest toolchain.
It can run offline. The files created in the guest are stored in RAM.

On the host, `make bash-port` builds and validates the static SaeOS ELF.
`make native-bash-test` boots the development image in BIOS QEMU, runs the
smoke script with the cross-built Bash, rebuilds Bash inside the guest,
and runs the same script with the resulting executable.

The native Bash recipe and the process benchmark use a single LLD worker.
When replacing an existing output, parallel LLD can call `pthread_detach`,
which the guest C library does not yet implement. The Bash recipe accepts
an explicit `LDFLAGS` override.

## Measuring process startup

Run a quick sample before committing to the full configure workload.

```sh
make process-bench PROCESS_BENCH_MODE=quick
make process-bench
```

The target reuses the existing development archive when available. Run
`make initramfs-dev` first if the guest tools have changed, or select an
existing archive with `PROCESS_BENCH_INITRAMFS`. The runner appends the test
files to a temporary copy. It boots three fresh BIOS guests with two CPUs
each by default. Override these counts with `PROCESS_BENCH_RUNS` and
`PROCESS_BENCH_SMP`.

Each workload reports its first invocation and the mean of the subsequent
iterations. The host prints medians across boots. Earlier workloads can
warm later ones, especially Clang before compilation. The link sample
includes the compiler driver's startup. Full mode times Bash configure
once per boot after source verification and extraction. Quick mode skips
configure and reduces the repetition counts.

Compare runs with the same guest binaries, profile, acceleration, CPU count
and memory. The guest measures elapsed time with `CLOCK_MONOTONIC`. The
`saeos.perf` boot flag enables kernel counters for the whole run. A
`user-test` kernel prints them on the serial console when PID 1 exits.

## How executable loading works

RAMFS gives the ELF loader a reference to a stable generation of a file.
The loader checks the ELF headers and records the segment layout before
switching address spaces. A write or truncate while an executable has a
reader creates a replacement generation. Both versions count against the
mount quota until the last reader releases the old one. Renaming or
unlinking the executable leaves the reader's view intact.

The kernel reserves the full 8 MiB user stack and initially backs the
argument block and four working pages. Stack growth and executable access
share a fault handler. It checks the region, prepares a frame outside the
address-space registry lock, then checks the source and permissions again
before installing it. A concurrent fault can win this race. The losing
fault releases its unused frame. Kernel copies to and from userspace and
DMA pinning can also populate these pages.

The executable cache indexes clean frames by file generation and virtual
page. The ELF validator rejects overlapping load segments, so this pair
identifies the exact bytes and zero padding. The cache owns a reference
separate from every process mapping. Writable mappings use copy-on-write,
and wholly uninitialized pages get private zeroed frames. Fork inherits the
image and shares populated ordinary pages. Untouched pages remain absent.

Four-way clock replacement limits cache data to the smaller of 128 MiB and
one eighth of usable RAM, rounded down to a whole set. Frame allocation
can reclaim cache-only frames. A cache allocation failure leaves demand
loading available with private frames. Add `saeos.exec.eager` to the kernel
command line to populate all ELF segments during exec and bypass the
cache. Stack allocation stays lazy in this mode.

The `exec_ns` counter covers preparation, including unsuccessful attempts.
It excludes later page faults. `exec_bytes` counts bytes copied into initial
stack and image frames, including fault-time fills. `exec_frames` tracks
those initial and demand allocations. Neither measures total memory
traffic. `resident` counts cache entries at exit. `shootdowns` counts
cross-CPU invalidation requests, including those outside the loader.

## Reference measurements

These measurements used the same development image and process benchmark
on QEMU 11.1.4 with KVM, two vCPUs, 4 GiB of RAM and a Ryzen 7 PRO 8840HS.
The first column uses the saved release kernel from before these changes.
The middle column includes direct ELF loading, batched heap invalidations
and lazy stacks. Both columns are single runs. The last column is the
median of three boots of the final release kernel. Other tests ran on the
host during parts of the measurements, so treat small differences as noise.

| Workload | Original | Direct loader | Demand paging and cache |
| --- | ---: | ---: | ---: |
| Fork, exit and wait | 0.46 ms | 0.19 ms | 0.21 ms |
| `/bin/true` | 1.46 ms | 0.20 ms | 0.24 ms |
| `clang --version` | 225.83 ms | 14.19 ms | 2.62 ms |
| Compile a small C file | 234.67 ms | 19.48 ms | 14.47 ms |
| Link its object with `cc` | 424.66 ms | 31.14 ms | 12.66 ms |
| Bash configure | 286.53 s | 19.02 s | 12.29 s |

The first five rows use warm iterations. The last row measures the entire
configure step. All kernels used the same single-worker linker setting.
Across the full workload the direct loader copied 93.3 GB into image and
initial stack frames. Demand paging reduced that to 44.2 MB with about
3 million cache hits and 9,835 misses. Hot launches still incur faults to
install translations, and a compile still needs private working memory.
The fork-only measurement does not justify another process creation API
for this workload.

## Self-hosted dynamic GNU Coreutils

The development image bundles a prepared GNU Coreutils 9.7 source archive
under `/usr/share/saeos-dev/coreutils/` and an in-guest bootstrap script at
`/usr/share/saeos-dev/bootstrap-coreutils.sh`. Every utility is configured and
compiled natively inside SaeOS with guest `cc` as a dynamically linked PIE
executable against `/lib/libc.so.1` and `/lib/ld-saeos-x86_64.so.1`.

Boot the development image (`make dev BOOT=bios`), then run:

```sh
cd /usr/share/saeos-dev
./bootstrap-coreutils.sh
```

Or build persistently on the VirtIO EXT2 disk so the compiled utilities survive
reboots:

```sh
cd /mnt/virtio
/usr/share/saeos-dev/bootstrap-coreutils.sh --install /mnt/virtio/usr/local
```

Supported flags:

- `--dir DIR` selects the build workspace (defaults to `./coreutils-native`, or
  `/tmp/coreutils-native` when invoked from read-only `/usr/share/saeos-dev`).
- `--jobs N` overrides build parallelism (default `2`).
- `--single-binary` builds a single dynamic `coreutils` PIE with symlinks
  (`--enable-single-binary=symlinks`).
- `--lazy` links utilities with deferred PLT binding (`-Wl,-z,lazy`).
- `--with-gnu-utils` also natively builds all 12 Phase 1 GNU utility suites
  (`diffutils`, `patch`, `gzip`, `gawk`, `which`, `time`, `bc`, `ed`, `m4`,
  `findutils`, `tar`, `cpio`) from `/usr/share/saeos-dev/gnu-utils/`.
- `--gnu-utils-only` builds only the Phase 1 GNU utilities (skipping Coreutils).
- `--gnu-utils LIST` builds a comma-separated subset of Phase 1 GNU utilities
  (e.g. `--gnu-utils-only --gnu-utils diffutils,patch,gzip,tar --install-system`).
- `--install [PREFIX]` installs the compiled utilities into `PREFIX`.
- `--install-system` performs a stage-2 bootstrap: builds and stages GNU
  Coreutils unprivileged with `--prefix=/usr --bindir=/bin --libexecdir=/usr/libexec`,
  verifies the staged binaries, and atomically replaces the pre-existing
  coreutils in `/bin` (plus `/usr/libexec/coreutils/libstdbuf.so`). When run as
  a non-root user such as `sae`, it automatically elevates via `/bin/doas` for
  the final root-only install step.
- `--install-system-only --dir DIR` is the root-only (`uid=0`, `gid=0`) apply
  step used by `--install-system` to install an already-staged `<dir>/stage`
  into `/bin`.

After the build completes, inspect and run the freshly self-hosted utilities:

```sh
cd /tmp/coreutils-native/build
ldd ./src/ls
LD_DEBUG=statistics ./src/ls -la src/
./src/sha256sum ./src/ls
```

On the host, `make native-coreutils-test` runs the full in-guest dynamic build
and smoke suite inside QEMU.

### Shipping dynamic GNU Coreutils by default (`GNU_CORE_UTILS=y`)

To boot SaeOS with dynamically linked GNU Coreutils 9.7 directly in `/bin`
(including GNU `tty`, `stty`, and `stdbuf` + `/usr/libexec/coreutils/libstdbuf.so`),
pass `GNU_CORE_UTILS=y` to any run target:

```sh
make run BOOT=bios GNU_CORE_UTILS=y
make run GNU_CORE_UTILS=y
make run BOOT=bios BUILD=debug GNU_CORE_UTILS=y
make dev BOOT=bios GNU_CORE_UTILS=y
```

When enabled, SaeOS skips its overlapping Rust coreutils (`ls`, `cat`, `echo`,
`mkdir`, `rm`, `mv`, `ln`, `sync`, `stat`, `true`, `false`, `sleep`, `id`, and
`sha256sum`/`tar` on dev images) and ships the DynaSae runtime (`/lib/ld-saeos-x86_64.so.1`,
`/lib/libc.so.1`, `/bin/ldd`) plus all dynamically linked GNU Coreutils and Phase 1
GNU utilities (`diff`, `cmp`, `diff3`, `sdiff`, `patch`, `gzip`, `gunzip`, `zcat`,
`gawk`, `awk`, `which`, `time`, `bc`, `dc`, `ed`, `red`, `m4`, `find`, `xargs`,
`tar`, `cpio`) in `/bin`.
Core system binaries (`/sbin/init`, `/bin/getty`, `/bin/login`, `/bin/sh`,
`/bin/sshd`, `/bin/mount`, `/bin/sysctl`, `/bin/lspci`, etc.) remain static
Rust binaries. On the host, `make gnu-coreutils-test` boots `target/initramfs-gnu.cpio`
and verifies Coreutils (`ls`, `ldd`, `tty`, `stty`, `stdbuf`), all 12 Phase 1 GNU
suites, and coexisting SaeOS tools.
