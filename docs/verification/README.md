# Formal verification

SaeOS combines bounded checks of production Rust with deductive proofs of
explicit models.

| Check | Coverage | Scope |
| --- | --- | --- |
| `kani` | Production sound-ring Rust. | Harness preconditions and unwind bounds. |
| `kani-mapping` | The production `range_chunks` iterator used by boot validation and page-table installation. | All aligned single steps below the four-level limit, complete symbolic walks of at most 8 KiB, fixed large-page cases, and boot frame rounding. |
| `kani-buddy` | Production `BuddyLists` using an array-backed `FrameStore` and an independent ownership bitmap. | An initially free 16-frame DMA32 arena. A single request covers symbolic orders 0–4. Separate sequences cover reuse of one of two live blocks and coalescing after a split. |
| `lean-check` | Exact coverage and leaf validity in the mapping model, boot frame rounding, frame ownership transitions, and selected address-space invariants. | The mathematical models under their stated preconditions. |
| `verus-check` | Executable allocator accounting and the shared Rust mapping step. | The accounting model and the aligned mapping-step contract. The iterator and hardware writes have separate obligations. |

## Commands

Run a tool independently:

```sh
make kani
make kani-mapping
make kani-buddy
make verus-check
make lean-check
```

Run all verification targets with:

```sh
make verify
```

The Make targets cap each run at 8 GiB of RAM with swap disabled. The cap
covers the verifier and its child processes, including compilers and solvers.
`make verify` runs the checks sequentially under one cap, even with `make -j`.
Each standalone target gets its own cap, so concurrent standalone runs can
use more memory in total. A check that exceeds the cap can fail with an
out-of-memory error.

The cap requires Linux cgroup v2 with the memory controller and a working
systemd user session. Set `VERIFY_MEMORY_MAX` to change the limit, or set it
to `off` to run without the cap on a host without systemd:

```sh
make verify VERIFY_MEMORY_MAX=6G
make lean-check VERIFY_MEMORY_MAX=off
```

These verification checks are opt-in and are not prerequisites of `make test`. The default Nix development shell supplies Kani and Verus but does not run proofs automatically.

## Tool setup

On supported `x86_64-linux` hosts, Kani and Verus are packaged directly in this project's Nix flake and included in the development shell:

```sh
nix develop .#verification
make kani
make verus-check
```

The flake pins Kani 0.68.0 and reads the Verus release pin from `verification/verus/VERUS_VERSION`. Kani's verifier bundle and matching Rust toolchain, and Verus's release bundle, solver, and matching Rust toolchain, are supplied by Nix; shell activation does not run `cargo kani setup` or install toolchains into the user's home directory. These package definitions currently target Linux x86_64 only.

Outside Nix, install the Kani Cargo subcommand and initialize its toolchain with `cargo install --locked kani-verifier` and `cargo kani setup`. Verus must be installed from the exact release in `verification/verus/VERUS_VERSION` and paired with the Rust toolchain required by that release.

The mapping harness checks the iterator directly. Its single-step check covers
nonempty page-aligned ranges with `end <= 2^47`. It checks page-size priority,
alignment, progress, and virtual-address conversion. Separate harnesses cover
invalid endpoints, the exact four-level limit, MMIO, and both states of the
1 GiB page capability. The boot-frame harness compares the production rounding
helper called by `frame::init` with full-page containment. The buddy harnesses
check allocation success against
the bitmap, alignment, disjointness, released ownership, and free-list counts.

### Lean 4

Install [Elan](https://lean-lang.org/install/) and Lake. From the repository
root, run the capped build. Elan uses the pin in
`verification/lean/lean-toolchain`.

```sh
make lean-check
```

`make lean-check` builds the proof modules and audits the named guarantees in
`SaeosVerification.lean`. The audit permits only `propext`, `Classical.choice`,
and `Quot.sound`. The build treats warnings as errors.

- `planRange_exactCoverage` proves exact contiguous coverage and valid leaves
  for ordered, page-aligned endpoints at or below the four-level physical
  limit. It covers both address modes and the MMIO base-page rule.
- `FrameOwnership` proves which complete nonzero frames fit in a usable range,
  metadata reservation, and selected transitions for holds and references.
- `AllocationGeometry` proves the interval properties used by buddy
  splits, heap alignment, DMA bounds, and guard regions.
- `AddressSpace` proves that modeled permission composition preserves W^X,
  user updates preserve the kernel half, a shared COW source stays live when
  one writer releases it, and device offsets survive VMA splits. It also
  bounds every byte in a validated user range and shows that a failed batch
  validation preserves the old translation map.

### Verus outside Nix

Install the prebuilt Verus release listed in `verification/verus/VERUS_VERSION` from the [official releases](https://github.com/verus-lang/verus/releases), then place its `verus` executable on `PATH`. Verus releases require a matching Rust toolchain: run the downloaded verifier once and follow the exact `rustup` toolchain instruction it prints. Keep that toolchain separate from SaeOS's `rust-toolchain.toml` unless a deliberate compatibility change is reviewed.

`make verus-check` invokes Verus on `verification/verus/Allocator.rs`. The version file records the intended verifier release; update it alongside the checked proof when upgrading Verus.

The same target checks `verification/verus/Mapping.rs`. Its contract runs the
step expression from `kernel/src/mm/mapping_step.rs`, also used by the production
iterator. The contract uses the Lean policy's byte sizes and alignment
conditions. It establishes the selected size, physical progress, and the
virtual extent for every valid aligned step.

## Memory-manager integration

`make boot-test user-test mm-guard-test mm-stress mm-stress-uefi` exercises the
hardware-facing paths. BIOS and UEFI tests complement the host tests and Miri.
The current target uses one active x86-64 CPU. Firmware memory validity, x86
instruction behavior, and driver quiescence before DMA buffer release are
platform or caller assumptions.

Host fault injection checks the permission batch used by `mprotect`. The
kernel validates every leaf while holding the address-space lock before it
changes any PTE, so a failed validation can restore the old VMA without
leaving a partially applied permission change.

The remaining implementation obligations include boot-map normalization and
reservations through the production allocator, allocator metadata, heap and
DMA contracts, page-table and TLB transitions, kernel-stack rollback, and the
full transaction between VMAs and page tables for process memory operations.
Fault injection and proofs of implementation correspondence are still needed
for those paths.

## Adding proofs

Prefer small pure functions and explicit invariants. Keep hardware access, interrupts, and unsafe pointer manipulation outside initial proof targets. For each proof, document the exact source/model, relevant preconditions, bounds, and any assumptions. Do not describe a proof of a model as a proof of production Rust until a correspondence argument exists and is checked.
