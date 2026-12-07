use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Cargo integration for the teeny compiler (`cargo teeny …`).
#[derive(Parser)]
#[command(name = "cargo-teeny", version, about, disable_help_subcommand = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Lay out an empty sysroot tree for a cross toolchain (`--sysroot=…`).
    Sysroot(SysrootArgs),
    /// Cross-compile the current crate using `cross build`.
    Build(BuildArgs),
    /// Type-check the current crate via `cross check`.
    Check(BuildArgs),
    /// Lint the current crate via `cross clippy`.
    Clippy(BuildArgs),
    /// Install the custom teenyc rustup toolchain from the spinorml CDN.
    InstallToolchain(InstallToolchainArgs),
    /// Build a binary/example for the host and run it to ahead-of-time compile
    /// kernels for a given device/config (`--device`/`--options`).
    Aot(AotArgs),
    /// Assemble a self-contained deployment package (bin/, cache/, conf/, data/)
    /// for a board: cross-compiles the binary/example and AOT-compiles its
    /// kernels for the given device/config into the same tree.
    Package(PackageArgs),
    /// Push a package directory (from `package`) to a remote host over rsync/ssh.
    Deploy(DeployArgs),
    /// Run a deployed package's binary on the board with `TEENY_PLACEMENT=auto`, so it tunes
    /// its kernels on each core group and writes placement plans, then copy the Tune DB
    /// (`cache/tune/`) and the plans (`cache/plans/`) back into the local package. A later
    /// `package --plan <package>` builds a package with only the placed variants.
    Tune(TuneArgs),
    /// Cross-compile a binary/example for a RISC-V board and run it locally under
    /// `qemu-riscv64` user-mode emulation.
    Run(RunArgs),
}

/// Board or environment profile shared by sysroot and build commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub enum BoardType {
    /// NVIDIA Jetson Orin Nano (aarch64 + CUDA).
    JetsonOrinNano,
    /// Generic RISC-V board with the RVV 1.0 vector extension (riscv64gc host binary).
    RiscvRvv,
    /// SpacemiT K3-based RISC-V board (riscv64gc host binary, K3-tuned RVV kernels).
    SpacemitK3,
}

#[derive(Parser)]
pub struct SysrootArgs {
    /// Host or target triple this sysroot is for (e.g. `aarch64-unknown-linux-gnu`).
    #[arg(long)]
    pub host: String,

    /// Root directory for the sysroot (created if it does not exist).
    #[arg(long)]
    pub path: PathBuf,

    /// Sysroot profile (fixed set; controls layout and marker metadata).
    #[arg(long = "type", value_enum)]
    pub sysroot_type: BoardType,

    /// When set (e.g. `ubuntu@jetson`), run `rsync` over SSH after scaffolding; remote paths
    /// depend on `--type` (see `sysroot_rsync_folders` in `commands/sysroot.rs`).
    #[arg(long)]
    pub rsync_from: Option<String>,

    /// Remote shell passed to `rsync -e` (e.g. `ssh` or `ssh -p 2222`).
    #[arg(long = "rsync-ssh", default_value = "ssh")]
    pub rsync_ssh: String,
}

#[derive(Parser)]
pub struct BuildArgs {
    /// Board profile — controls the Rust/cross target triple and default volume mounts.
    #[arg(long, value_enum)]
    pub target: BoardType,

    /// Workspace member to build by package name — lets this be invoked from the
    /// workspace root instead of the member's own directory. Defaults to whichever
    /// crate's manifest is nearest above the current directory.
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Host path to the CUDA aarch64 target directory (overrides the profile default).
    /// Only valid for boards with CUDA.
    #[arg(long)]
    pub cuda_path: Option<PathBuf>,

    /// Build in debug mode (omits `--release`; default is release).
    #[arg(long)]
    pub no_release: bool,

    /// Build all examples.
    #[arg(long)]
    pub examples: bool,

    /// Build a specific example by name.
    #[arg(long, conflicts_with = "examples")]
    pub example: Option<String>,

    /// Build a specific binary by name (mutually exclusive with `--example`/`--examples`).
    #[arg(long, conflicts_with_all = ["examples", "example"])]
    pub bin: Option<String>,

    /// Comma-separated cargo features to enable (forwarded to `cross`/`cargo` as `--features`).
    #[arg(long)]
    pub features: Option<String>,

    /// Disable the crate's default features (forwarded as `--no-default-features`) — e.g. to
    /// build a `riscv` feature without a default `cuda` one.
    #[arg(long)]
    pub no_default_features: bool,

    /// Extra arguments forwarded verbatim to `cross` after `--`.
    #[arg(last = true)]
    pub extra: Vec<String>,
}

#[derive(Parser)]
pub struct InstallToolchainArgs {
    /// Custom rustup distribution server hosting the channel manifest
    /// (`<dist-server>/dist/channel-rust-<channel>.toml`). Ignored when `--local-dir` is given.
    #[arg(long, default_value = "https://cdn.spinorml.com/teenyc")]
    pub dist_server: String,

    /// Install from a local staging directory instead of `--dist-server` (no network access).
    /// Must have the same layout the CDN serves: `<local-dir>/dist/channel-rust-<channel>.toml`
    /// and `<local-dir>/dist/<date>/<tarball>` — i.e. exactly what
    /// `publish-teenyc-runtime.sh`'s staging dir looks like before it gets scp'd out. Useful for
    /// testing a freshly built toolchain before (or without) publishing it anywhere.
    #[arg(long)]
    pub local_dir: Option<PathBuf>,

    /// Channel name (selects which `channel-rust-<channel>.toml` manifest to fetch).
    #[arg(long, default_value = "stable-teenyc")]
    pub channel: String,

    /// Package within that manifest to install (the compiler-only package, no std/cargo).
    #[arg(long, default_value = "teenyc")]
    pub package: String,

    /// Name to register the toolchain under with `rustup toolchain link` (defaults to
    /// `<channel>-<host-triple>`, matching the naming convention of a real rustup-managed
    /// toolchain, e.g. `stable-teenyc-x86_64-unknown-linux-gnu`). `rustup toolchain install`
    /// can't be used for a custom channel name — it only accepts stable/beta/nightly or a bare
    /// version number — so this links a locally extracted copy instead.
    #[arg(long)]
    pub name: Option<String>,

    /// Local directory to extract the toolchain into (defaults to
    /// `~/.cargo-teeny/toolchains/<name>`; wiped and replaced on reinstall).
    #[arg(long)]
    pub dest: Option<PathBuf>,

    /// Also set the linked toolchain as your rustup default (skipped by default so this
    /// doesn't silently change what plain `rustc`/`cargo build` use elsewhere).
    #[arg(long)]
    pub default: bool,
}

#[derive(Parser)]
pub struct AotArgs {
    /// Workspace member to build by package name — lets this be invoked from the
    /// workspace root instead of the member's own directory. Defaults to whichever
    /// crate's manifest is nearest above the current directory.
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Binary target to build and run (mutually exclusive with `--example`).
    #[arg(long)]
    pub bin: Option<String>,

    /// Example target to build and run (mutually exclusive with `--bin`).
    #[arg(long, conflicts_with = "bin")]
    pub example: Option<String>,

    /// Build in debug mode (omits `--release`; default is release).
    #[arg(long)]
    pub no_release: bool,

    /// Comma-separated cargo features to enable for the host build (forwarded to `cargo run`
    /// as `--features`).
    #[arg(long)]
    pub features: Option<String>,

    /// Disable the crate's default features (forwarded as `--no-default-features`) — e.g. to
    /// build a `riscv` feature without a default `cuda` one.
    #[arg(long)]
    pub no_default_features: bool,

    /// Target backend to compile for. Forwarded verbatim to the binary —
    /// cargo-teeny never parses this itself.
    #[arg(long)]
    pub device: String,

    /// Backend-specific compiler options. Forwarded verbatim to the binary.
    #[arg(long)]
    pub options: Option<String>,

    /// Cache directory. Forwarded verbatim to the binary.
    #[arg(long)]
    pub cache_dir: Option<PathBuf>,

    /// Recompile even if a cached artifact already exists. Forwarded verbatim to the binary.
    #[arg(long)]
    pub force: bool,
}

#[derive(Parser)]
pub struct PackageArgs {
    /// Board profile — controls the Rust/cross target triple and default volume mounts.
    #[arg(long, value_enum)]
    pub target: BoardType,

    /// Workspace member to build by package name — lets this be invoked from the
    /// workspace root instead of the member's own directory. Defaults to whichever
    /// crate's manifest is nearest above the current directory.
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Destination directory for the self-contained package (created if missing).
    /// Populated with bin/, cache/, conf/, data/ subdirectories.
    #[arg(long)]
    pub dest: PathBuf,

    /// Binary target to build and package. Repeatable — pass `--bin` multiple times to
    /// bundle several binaries into the same package (they share `cache/`/`conf`/`data`,
    /// each gets its own file under `bin/`). Mutually exclusive with `--example`.
    #[arg(long = "bin")]
    pub bin: Vec<String>,

    /// Example target to build and package (mutually exclusive with `--bin`).
    #[arg(long, conflicts_with = "bin")]
    pub example: Option<String>,

    /// Build in debug mode (omits `--release`; default is release).
    #[arg(long)]
    pub no_release: bool,

    /// Comma-separated cargo features to enable, for both the cross-compiled binary and the
    /// host AOT-compile step (forwarded to both `cross`/`cargo` as `--features`).
    #[arg(long)]
    pub features: Option<String>,

    /// Disable the crate's default features (forwarded as `--no-default-features`) — e.g. to
    /// build a `riscv` feature without a default `cuda` one.
    #[arg(long)]
    pub no_default_features: bool,

    /// Host path to the CUDA aarch64 target directory (overrides the profile default).
    /// Only valid for boards with CUDA.
    #[arg(long)]
    pub cuda_path: Option<PathBuf>,

    /// Target backend to AOT-compile kernels for (e.g. `cuda`, `riscv`). Forwarded verbatim
    /// to the host-run AOT compile step — cargo-teeny never parses this itself. Defaults to
    /// the board profile's backend.
    #[arg(long)]
    pub device: Option<String>,

    /// Backend-specific compiler options (e.g. `"capability=sm_87"` for Jetson Orin
    /// Nano). Forwarded verbatim. Defaults to the board profile's options when `--device` is
    /// the board's default backend.
    #[arg(long)]
    pub options: Option<String>,

    /// Recompile kernels even if a cached artifact already exists.
    #[arg(long)]
    pub force: bool,

    /// A model to ship in the package, by tag (e.g. `inkling2`, `functiongemma3:270m`).
    /// Repeatable. The packaged binary is run on the host with `--model <tag>
    /// --prepare-only`, which finds, downloads and converts the weights and prints the
    /// folder; that folder goes into `data/models/<tag>/`. With several `--bin`, the first
    /// one prepares the models.
    #[arg(long = "model")]
    pub models: Vec<String>,

    /// A package (or its `cache/`) that `cargo teeny tune` copied plans back into: compile
    /// every kernel of the board's reference unit, but of its other core groups only those
    /// the plans place, and ship the plans and the Tune DB. `--dest` must be a new package,
    /// not the one tuned.
    #[arg(long)]
    pub plan: Option<PathBuf>,
}

#[derive(Parser)]
pub struct TuneArgs {
    /// Local package directory the board runs (output of `cargo teeny package`, pushed with
    /// `cargo teeny deploy`); the tune's results are copied back into its `cache/`.
    #[arg(long)]
    pub package: PathBuf,

    /// Where the package is on the board (`deploy`'s `--dest`).
    #[arg(long)]
    pub dest: String,

    /// SSH target: `user@host` or just `host`.
    #[arg(long)]
    pub host: String,

    /// Remote shell, as for `deploy` (e.g. `ssh` or `ssh -p 2222`).
    #[arg(long, default_value = "ssh")]
    pub ssh: String,

    /// The binary in the package's `bin/` to run. Defaults to the only one there.
    #[arg(long)]
    pub bin: Option<String>,

    /// Seconds the board may spend tuning each shape (`TEENY_TUNE_BUDGET`).
    #[arg(long, default_value_t = 600)]
    pub budget: u64,

    /// The binary's arguments: what makes it load the model and run a prompt, for example
    /// `-- --model functiongemma3 --model-dir data/models/... --prompt "Hi" --max-tokens 4`.
    #[arg(last = true)]
    pub args: Vec<String>,
}

#[derive(Parser)]
pub struct DeployArgs {
    /// Local package directory to deploy (output of `cargo teeny package --dest ...`).
    #[arg(long)]
    pub package: PathBuf,

    /// Destination directory on the remote host (created by rsync if missing;
    /// its parent must already exist).
    #[arg(long)]
    pub dest: String,

    /// SSH target: `user@host` or just `host` (uses your local user / ssh config default).
    #[arg(long)]
    pub host: String,

    /// Remote shell passed to `rsync -e` (e.g. `ssh` or `ssh -p 2222`).
    #[arg(long, default_value = "ssh")]
    pub ssh: String,

    /// Overwrite files that already exist on the remote (default: leave them
    /// untouched and only copy files that aren't there yet).
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Parser)]
pub struct RunArgs {
    /// Board profile — must be a RISC-V board (controls the target triple and QEMU CPU model).
    #[arg(long, value_enum)]
    pub target: BoardType,

    /// Workspace member to build by package name — lets this be invoked from the
    /// workspace root instead of the member's own directory. Defaults to whichever
    /// crate's manifest is nearest above the current directory.
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Binary target to build and run (mutually exclusive with `--example`).
    #[arg(long)]
    pub bin: Option<String>,

    /// Example target to build and run (mutually exclusive with `--bin`).
    #[arg(long, conflicts_with = "bin")]
    pub example: Option<String>,

    /// Build in debug mode (omits `--release`; default is release).
    #[arg(long)]
    pub no_release: bool,

    /// Comma-separated cargo features to enable (forwarded to `cross` as `--features`).
    #[arg(long)]
    pub features: Option<String>,

    /// Disable the crate's default features (forwarded as `--no-default-features`) — e.g. to
    /// build a `riscv` feature without a default `cuda` one.
    #[arg(long)]
    pub no_default_features: bool,

    /// Target sysroot passed to `qemu-riscv64 -L` (where it finds the RISC-V dynamic linker and
    /// libc), e.g. one created by `cargo teeny sysroot`.
    #[arg(long, default_value = "/usr/riscv64-linux-gnu")]
    pub sysroot: PathBuf,

    /// QEMU user-mode emulator to run the binary with.
    #[arg(long, default_value = "qemu-riscv64")]
    pub qemu: String,

    /// Arguments passed to the binary after `--`.
    #[arg(last = true)]
    pub args: Vec<String>,
}
