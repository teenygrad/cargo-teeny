//! Host-arch build + run for AOT kernel compilation (`cargo teeny aot`).
//!
//! Unlike `build`/`check`/`clippy` (which cross-compile via `cross` for a
//! *target* board), this builds for the *host* triple via plain `cargo run`
//! and forwards `--device`/`--options`/`--cache-dir`/`--force` to the
//! resulting binary verbatim. cargo-teeny never parses those itself — the
//! binary (typically linking `teeny-cli`) does. [`host_command`] is shared with
//! `package --model`, which runs the binary the same way to prepare a model.

use std::process;

use anyhow::{Context, Result, bail};

use crate::cli::AotArgs;

pub fn run(args: AotArgs) -> Result<()> {
    let mut cmd = host_command(&HostTarget {
        package: args.package.as_deref(),
        bin: args.bin.as_deref(),
        example: args.example.as_deref(),
        no_release: args.no_release,
        features: args.features.as_deref(),
        no_default_features: args.no_default_features,
    })?;
    cmd.args(["--device", &args.device]);
    if let Some(ref options) = args.options {
        cmd.args(["--options", options]);
    }
    if let Some(ref cache_dir) = args.cache_dir {
        cmd.args(["--cache-dir", &cache_dir.display().to_string()]);
    }
    if args.force {
        cmd.arg("--force");
    }

    let status = cmd.status().context("spawn `cargo run`")?;
    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// A binary or example to build and run for the host.
pub struct HostTarget<'a> {
    pub package: Option<&'a str>,
    pub bin: Option<&'a str>,
    pub example: Option<&'a str>,
    pub no_release: bool,
    pub features: Option<&'a str>,
    pub no_default_features: bool,
}

/// `cargo run [-p <package>] [--release] --bin|--example <name> [features] --`, ready for the
/// binary's own arguments.
pub fn host_command(target: &HostTarget<'_>) -> Result<process::Command> {
    let mut cmd = process::Command::new("cargo");
    cmd.arg("run");
    if let Some(package) = target.package {
        cmd.args(["-p", package]);
    }
    if !target.no_release {
        cmd.arg("--release");
    }
    match (target.bin, target.example) {
        (Some(name), None) => {
            cmd.args(["--bin", name]);
        }
        (None, Some(name)) => {
            cmd.args(["--example", name]);
        }
        (None, None) => bail!("a host run needs --bin <name> or --example <name>"),
        (Some(_), Some(_)) => {
            unreachable!("clap enforces --bin/--example are mutually exclusive")
        }
    }
    if let Some(features) = target.features {
        cmd.args(["--features", features]);
    }
    if target.no_default_features {
        cmd.arg("--no-default-features");
    }
    cmd.arg("--");
    Ok(cmd)
}
