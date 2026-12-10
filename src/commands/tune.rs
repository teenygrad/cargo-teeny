//! Tune a deployed package on its board (`cargo teeny tune`).
//!
//! Runs the package's binary over ssh with `TEENY_PLACEMENT=auto`: on a board with core
//! groups the runtime measures each kernel on each group, places the graph, and writes a
//! plan per shape under the package's kernel cache. Then the Tune DB (`cache/tune/`) and
//! the plans (`cache/plans/`) are copied back into the local package, for
//! `cargo teeny package --plan`, which keeps only the placed variants.

use std::path::Path;
use std::process::{self, Command};

use anyhow::{Context, Result, bail};

use crate::cli::TuneArgs;
use crate::commands::deploy::{validate_dest, validate_host, validate_package};

pub fn run(args: TuneArgs) -> Result<()> {
    validate_package(&args.package)?;
    validate_host(&args.host)?;
    validate_dest(&args.dest)?;
    let bin = match &args.bin {
        Some(bin) => bin.clone(),
        None => only_binary(&args.package.join("bin"))?,
    };
    let dest = args.dest.trim_end_matches('/');
    let remote = remote_command(dest, &bin, args.budget, &args.args);
    eprintln!("cargo-teeny: tuning on {}: {remote}", args.host);
    let mut ssh: Vec<&str> = args.ssh.split_whitespace().collect();
    let program = ssh.remove(0);
    let status = Command::new(program)
        .args(&ssh)
        .arg(&args.host)
        .arg(&remote)
        .status()
        .with_context(|| format!("spawn `{}`", args.ssh))?;
    if !status.success() {
        process::exit(status.code().unwrap_or(1));
    }

    let local_cache = args.package.join("cache");
    for what in ["tune", "plans"] {
        let src = format!("{}:{dest}/cache/{what}", args.host);
        let status = Command::new("rsync")
            .args(["-a", "--ignore-missing-args", "-e", &args.ssh])
            .arg(&src)
            .arg(format!("{}/", local_cache.display()))
            .status()
            .context("spawn `rsync`")?;
        if !status.success() {
            bail!("copying {src} back into {} failed", local_cache.display());
        }
    }
    let plans = local_cache.join("plans");
    let count = std::fs::read_dir(&plans).map(|d| d.count()).unwrap_or(0);
    eprintln!(
        "cargo-teeny: {count} plan files in {}; build the placed package with \
         `cargo teeny package --plan {} --dest <new dir> ...`",
        plans.display(),
        args.package.display()
    );
    Ok(())
}

/// The package's only binary in `bin/`.
fn only_binary(bin_dir: &Path) -> Result<String> {
    let names: Vec<String> = std::fs::read_dir(bin_dir)
        .with_context(|| format!("reading {}", bin_dir.display()))?
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    match names.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("{} holds no binary", bin_dir.display()),
        many => bail!(
            "{} holds {} binaries ({}); pick one with --bin",
            bin_dir.display(),
            many.len(),
            many.join(", ")
        ),
    }
}

/// The shell command the board runs: from the package's directory, the binary with
/// `TEENY_PLACEMENT=auto`, the budget, and the package's kernel cache.
fn remote_command(dest: &str, bin: &str, budget: u64, args: &[String]) -> String {
    let mut command = format!(
        "cd {dest} && TEENY_PLACEMENT=auto TEENY_TUNE_BUDGET={budget} \
         TEENYC_CACHE_DIR={dest}/cache ./bin/{}",
        quote(bin)
    );
    for arg in args {
        command.push(' ');
        command.push_str(&quote(arg));
    }
    command
}

/// `s` quoted for a POSIX shell.
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@+".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remote_command_runs_auto_in_the_package() {
        let got = remote_command(
            "/home/u/pkg",
            "chat",
            300,
            &[
                "--prompt".into(),
                "it's sunny".into(),
                "--max-tokens".into(),
                "4".into(),
            ],
        );
        assert_eq!(
            got,
            "cd /home/u/pkg && TEENY_PLACEMENT=auto TEENY_TUNE_BUDGET=300 \
             TEENYC_CACHE_DIR=/home/u/pkg/cache ./bin/chat --prompt 'it'\\''s sunny' \
             --max-tokens 4"
        );
    }

    #[test]
    fn test_only_binary_needs_exactly_one() {
        let dir = std::env::temp_dir().join(format!("cargo-teeny-tune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(only_binary(&dir).is_err());
        std::fs::write(dir.join("chat"), b"").unwrap();
        assert_eq!(only_binary(&dir).unwrap(), "chat");
        std::fs::write(dir.join("serve"), b"").unwrap();
        let err = only_binary(&dir).unwrap_err().to_string();
        assert!(err.contains("--bin"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
