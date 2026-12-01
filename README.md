# cargo-teeny

Cargo commands for the [teenygrad](https://github.com/teenygrad/teenygrad) toolchain: install the
custom `teenyc` compiler, cross-compile and package a project for a target board, ahead-of-time
compile its GPU or RISC-V vector (RVV) kernels, run RISC-V builds locally under QEMU, and deploy
the result over SSH.

## Board profiles

`--target` (and `sysroot --type`) select a board profile:

| Profile            | Rust target triple            | Default AOT `--device` / `--options` |
| ------------------ | ----------------------------- | ------------------------------------ |
| `jetson-orin-nano` | `aarch64-unknown-linux-gnu`   | `cuda` / `capability=sm_87`          |
| `riscv-rvv`        | `riscv64gc-unknown-linux-gnu` | `riscv` / `capability=generic-rvv1.0` |
| `spacemit-k3`      | `riscv64gc-unknown-linux-gnu` | `riscv` / `capability=spacemit-k3`   |

For the RISC-V profiles the host binary is plain RV64GC (no `+v`), so it runs on any RISC-V Linux
board; only the AOT-compiled kernels use RVV, selected via the `capability` option.

## Installation

```bash
cargo install --git https://github.com/teenygrad/cargo-teeny
```

Once installed, subcommands are invoked as `cargo teeny <subcommand>` (cargo strips the `cargo-`
prefix). Run `cargo teeny --help` or `cargo teeny <subcommand> --help` for the full flag
reference — this README covers the concepts and common invocations.

## `cargo teeny install-toolchain`

Installs the custom `teenyc` compiler from the spinorml CDN and registers it with rustup, so it
can be invoked directly (`rustup run teenyc teenyc …`, or via `rustup which --toolchain teenyc
teenyc` for the raw binary path) without going through `cargo`.

`rustup toolchain install` can't be used here — rustup only accepts `stable`/`beta`/`nightly` or a
bare version number as a toolchain name, checked before any network call. So this instead
downloads the package tarball named in the channel manifest, verifies its sha256, extracts it,
and registers it with `rustup toolchain link`.

The default package (`teenyc`) is compiler-only — no `std`/`cargo` — so it can run `teenyc
--version` or compile with `#![no_std]` but can't drive a normal `cargo build`. It is never set as
your rustup default unless you pass `--default`.

```bash
cargo teeny install-toolchain
```

Pass `--local-dir <path>` to install from a local staging directory (same layout the CDN serves)
instead of hitting the network — useful for testing a freshly built toolchain before publishing it.

## Cross-compilation: `build` / `check` / `clippy`

Cross-compiles the current crate for a target board via [`cross`](https://github.com/cross-rs/cross).

```bash
cargo teeny build --target jetson-orin-nano
cargo teeny check --target jetson-orin-nano          # type-check only, faster feedback
cargo teeny clippy --target jetson-orin-nano          # lint
cargo teeny build --target jetson-orin-nano --examples
cargo teeny build --target jetson-orin-nano --example yolo26
cargo teeny build --target jetson-orin-nano --no-release  # debug build
```

Automatically:
- Resolves the teenygrad workspace root from the invoking project's `[patch.crates-io]` entries
  and mounts it into the cross container — `cross` only auto-mounts individual crate directories,
  not the workspace root needed for `Cargo.toml` inheritance.
- For CUDA boards, mounts the host's CUDA aarch64 target directory (override with `--cuda-path`)
  at the path the board's cross image expects. RISC-V boards have no CUDA mount, and
  `--cuda-path` is rejected for them.
- Builds into `target/cross/` (artifacts in `target/cross/<triple>/<profile>/`), apart from
  native builds' `target/`. Build scripts run inside the cross container, and in a shared
  `target/` cargo would reuse ones last built natively, linked against the host's newer glibc.

```bash
cargo teeny build --target riscv-rvv --example relu
# a crate whose default features include `cuda`: build only its `riscv` backend
cargo teeny build --target riscv-rvv --example yolo26 --no-default-features --features riscv
```

`--no-default-features` is also accepted by `aot`, `package` and `run`.

## `cargo teeny sysroot`

Lays out an empty FHS-style sysroot tree for a board (GCC/Clang-style cross links), optionally
mirroring remote directories into it via `rsync`.

```bash
cargo teeny sysroot --host aarch64-unknown-linux-gnu --path ./sysroot --type jetson-orin-nano
# with an rsync pull from the device afterward:
cargo teeny sysroot --host aarch64-unknown-linux-gnu --path ./sysroot --type jetson-orin-nano \
  --rsync-from ubuntu@jetson
```

For the RISC-V profiles, `--rsync-from` mirrors `/usr/include` and `/usr/lib/riscv64-linux-gnu`,
and `lib/ld-linux-riscv64-lp64d.so.1` is linked to the mirrored dynamic linker so the tree can be
used directly as `cargo teeny run --sysroot`:

```bash
cargo teeny sysroot --host riscv64gc-unknown-linux-gnu --path ./sysroot-k3 --type spacemit-k3 \
  --rsync-from user@k3-board
```

A marker file (`.cargo-teeny-sysroot`) is written recording the version, host triple, type, and
(if used) rsync metadata.

## `cargo teeny aot`

Builds a binary/example for the **host** (not cross-compiled) and runs it to ahead-of-time compile
GPU kernels for a given device/config — unlike `build`/`check`/`clippy`, which target a board.

```bash
cargo teeny aot --example yolo26 --device cuda --options "capability=sm_87,ptx-version=82"
```

`--device`/`--options`/`--cache-dir`/`--force` are forwarded verbatim to the resulting binary;
cargo-teeny never parses them itself — the binary (typically linking `teeny-cli`) does.

## `cargo teeny package`

Assembles a self-contained deployment package for a board in one step: cross-compiles the
binary/example (delegating to `build`) and AOT-compiles its kernels on the host (delegating to
`aot`, with `--cache-dir` forced to `<dest>/cache`).

```bash
cargo teeny package \
  --target jetson-orin-nano \
  --example yolo26 \
  --dest ./dist/yolo26-orin \
  --device cuda \
  --options "capability=sm_87,ptx-version=82"
```

`--device`/`--options` default to the board profile (see [Board profiles](#board-profiles)), so for
a RISC-V board this is just:

```bash
cargo teeny package --target spacemit-k3 --example relu --dest ./dist/relu-k3
```

Passing a `--device` other than the profile's drops the default `--options`. Produces:

```text
dist/yolo26-orin/
  bin/       # cross-compiled binary/example
  cache/     # AOT-compiled GPU kernels
  conf/      # provenance marker (target/device/options/commit/build time, models)
  data/      # models from --model, else empty -- populate separately
```

`--model <tag>` (repeatable) also ships a model's weights. The packaged binary is run on the host
with `--model <tag> --prepare-only`; it finds, downloads or converts the weights as it needs to,
and prints the folder on stdout's first line, then the files in it to ship, one per line (none
means the whole folder). Those files are hard-linked, or copied, into
`data/models/<tag>/<folder>`, keeping the folder's own name so a new revision or conversion lands
beside the old one rather than over it (`deploy` skips files the board already has). teeny-llm's
`chat` example supports it:

```bash
cargo teeny package --target spacemit-k3 -p teeny-llm --example chat \
  --no-default-features --features inkling2,riscv --model inkling2 --dest ./dist/inkling2-k3
```

`package` ends by printing the `--model-dir` to run each model with on the board.

## `cargo teeny run`

Cross-compiles a binary/example for a RISC-V board (delegating to `build`) and runs it locally
under `qemu-riscv64 -cpu max` user-mode emulation (`max` enables the V extension). Arguments after
`--` go to the binary; its exit code is propagated.

```bash
cargo teeny run --target riscv-rvv --example relu -- --some-flag
cargo teeny run --target spacemit-k3 --bin demo --sysroot ./sysroot-k3
```

`--sysroot` (passed as `qemu-riscv64 -L`) defaults to `/usr/riscv64-linux-gnu`, the Debian/Ubuntu
cross libc (`apt install qemu-user libc6-dev-riscv64-cross`). Use a sysroot from `cargo teeny
sysroot --rsync-from` to run against the board's own libraries.

## `cargo teeny deploy`

Pushes a package directory (from `package`) to a remote host over `rsync`/SSH.

```bash
cargo teeny deploy --package ./dist/yolo26-orin --host ubuntu@jetson --dest /home/ubuntu/yolo26
```

- Uses `rsync -a -e <ssh>`; stdio is inherited, so an interactive password prompt (no key-based
  auth configured) passes straight through.
- By default only copies files that aren't already on the remote (`--ignore-existing`, safe to
  re-run after a partial transfer). Pass `--overwrite` to force a full re-sync.
- `--ssh "ssh -p 2222"` for a non-default port.
