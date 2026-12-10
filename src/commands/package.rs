//! Assemble a self-contained deployment package (`cargo teeny package`).
//!
//! Combines two things `build` and `aot` already do independently:
//!   1. Cross-compile the target binary/example for the board — delegates to
//!      `commands::build::run`.
//!   2. AOT-compile its kernels on the host for the given `--device`/`--options`,
//!      writing straight into `<dest>/cache` — delegates to `commands::aot::run`
//!      with `--cache-dir` forced to `<dest>/cache` so the package is
//!      self-contained (nothing outside `<dest>` is needed at runtime).
//!
//! The cross-compiled binary is then copied into `<dest>/bin`, and a
//! provenance marker is written to `<dest>/conf`. Each `--model <tag>` is
//! prepared by running the binary on the host with `--model <tag>
//! --prepare-only`, which prints the folder of weights ready to load and then
//! the files in it that loading reads; those files (the whole folder, when it
//! lists none) are hard-linked, or copied, into
//! `<dest>/data/models/<tag>/<folder>`.
//! The folder keeps its own name, which names its revision or converter
//! version, so a redeploy with `deploy`'s default `--ignore-existing` never
//! mixes old files with new ones.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::cli::{AotArgs, BuildArgs, PackageArgs};
use crate::commands::aot::{self, HostTarget, host_command};
use crate::commands::build::{self, CrossVerb, built_artifact_path};
use crate::profiles::{board_profile, board_type_cli_name};
use crate::workspace;

const MARKER: &str = ".cargo-teeny-package";
const MARKER_VERSION: u32 = 2;

pub fn run(args: PackageArgs) -> Result<()> {
    // Either one or more `--bin <name>` (repeatable), or a single `--example <name>` —
    // clap's `conflicts_with` guarantees these aren't mixed.
    let names: Vec<String> = if !args.bin.is_empty() {
        args.bin.clone()
    } else if let Some(ref name) = args.example {
        vec![name.clone()]
    } else {
        bail!("`cargo teeny package` requires --bin <name> (repeatable) or --example <name>");
    };
    let is_bin = !args.bin.is_empty();
    let release = !args.no_release;
    let profile = board_profile(args.target);
    let profile_options = profile.aot_options();
    let (device, options) = aot_device_options(
        profile.device,
        &profile_options,
        args.device.as_deref(),
        args.options.as_deref(),
    );
    // `--plan`: the plans `cargo teeny tune` copied back limit the groups' kernels to the
    // placed ones (the binary's `plans=` AOT option).
    let plan_cache = match &args.plan {
        Some(plan) => Some(plan_cache(plan)?),
        None => None,
    };
    let options = match (&plan_cache, options) {
        (Some(cache), Some(options)) => Some(format!("{options},plans={}", cache.display())),
        (Some(cache), None) => Some(format!("plans={}", cache.display())),
        (None, options) => options,
    };

    // Canonicalize `--dest` before deriving `cache_dir`: the host AOT-compile step (run via
    // plain `cargo run`, so it inherits our cwd) hands `--cache-dir` down into the `teenyc`
    // compiler pipeline, which internally changes its working directory while compiling
    // kernels — a *relative* cache dir silently breaks once that happens (rustc then fails
    // to find `.rs` sources it just wrote, under the now-stale relative path), while an
    // absolute one keeps resolving correctly throughout.
    fs::create_dir_all(&args.dest).with_context(|| format!("create {}", args.dest.display()))?;
    let dest = args
        .dest
        .canonicalize()
        .with_context(|| format!("canonicalize {}", args.dest.display()))?;

    let bin_dir = dest.join("bin");
    let cache_dir = dest.join("cache");
    if let Some(plans) = &plan_cache {
        ensure_fresh_cache(&cache_dir, plans)?;
    }
    let conf_dir = dest.join("conf");
    let data_dir = dest.join("data");
    for dir in [&bin_dir, &cache_dir, &conf_dir, &data_dir] {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }

    // `cross build` writes into `target/` under the *workspace* root, not necessarily next
    // to this crate's own manifest (e.g. a demo that's a workspace member) — resolve the same
    // root `build::run` used. Same root for every name in `names`, so resolve once.
    let cwd = env::current_dir().context("get current directory")?;
    let (_manifest, cross_root, _manifest_rel) = workspace::resolve(&cwd, args.package.as_deref())?;

    for name in &names {
        // ── 1. Cross-compile the deployment binary ──────────────────────────
        build::run(
            BuildArgs {
                target: args.target,
                package: args.package.clone(),
                cuda_path: args.cuda_path.clone(),
                no_release: args.no_release,
                features: args.features.clone(),
                no_default_features: args.no_default_features,
                examples: false,
                example: if is_bin { None } else { Some(name.clone()) },
                bin: if is_bin { Some(name.clone()) } else { None },
                extra: Vec::new(),
            },
            CrossVerb::Build,
        )?;

        let built_path =
            built_artifact_path(&cross_root, profile.cross_triple, release, is_bin, name);
        let dest_bin = bin_dir.join(name);
        fs::copy(&built_path, &dest_bin)
            .with_context(|| format!("copy {} -> {}", built_path.display(), dest_bin.display()))?;
        make_executable(&dest_bin)?;

        // ── 2. AOT-compile kernels on the host into <dest>/cache ────────────
        aot::run(AotArgs {
            package: args.package.clone(),
            bin: if is_bin { Some(name.clone()) } else { None },
            example: if is_bin { None } else { Some(name.clone()) },
            no_release: args.no_release,
            features: args.features.clone(),
            no_default_features: args.no_default_features,
            device: device.clone(),
            options: options.clone(),
            cache_dir: Some(cache_dir.clone()),
            force: args.force,
        })?;
    }

    // The plans and the Tune DB go with the package, so the board loads the plans
    // without tuning again.
    if let Some(plans) = &plan_cache {
        for what in ["plans", "tune"] {
            copy_tree(&plans.join(what), &cache_dir.join(what))?;
        }
    }

    // ── 3. Models, prepared on the host into <dest>/data/models ─────────────
    let mut models = Vec::new();
    for tag in &args.models {
        let host = HostTarget {
            package: args.package.as_deref(),
            bin: is_bin.then(|| names[0].as_str()),
            example: (!is_bin).then(|| names[0].as_str()),
            no_release: args.no_release,
            features: args.features.as_deref(),
            no_default_features: args.no_default_features,
        };
        let (prepared, files) = prepare_model(&host, tag)?;
        let folder = prepared
            .file_name()
            .with_context(|| format!("{} has no folder name", prepared.display()))?;
        let rel = Path::new("data")
            .join("models")
            .join(model_dir_name(tag))
            .join(folder);
        eprintln!(
            "cargo-teeny: adding {tag} from {} as {}",
            prepared.display(),
            rel.display()
        );
        link_or_copy(&prepared, &files, &dest.join(&rel))?;
        models.push((tag.clone(), rel));
    }

    // ── 4. Provenance marker ─────────────────────────────────────────────────
    write_marker(
        &conf_dir,
        &args,
        is_bin,
        &names,
        &device,
        options.as_deref(),
        &models,
    )?;

    eprintln!("cargo-teeny: package assembled at {}", args.dest.display());
    for (tag, rel) in &models {
        eprintln!(
            "cargo-teeny: run {tag} on the board with --model {tag} --model-dir <package>/{}",
            rel.display()
        );
    }
    Ok(())
}

/// The kernel cache `--plan` names: a package's `cache/`, or that folder itself; it must
/// hold `plans/`.
fn plan_cache(plan: &Path) -> Result<PathBuf> {
    let cache = if plan.join("cache").join("plans").is_dir() {
        plan.join("cache")
    } else {
        plan.to_path_buf()
    };
    if !cache.join("plans").is_dir() {
        bail!(
            "--plan {}: no plans/ there; run `cargo teeny tune --package {}` first",
            plan.display(),
            plan.display()
        );
    }
    cache
        .canonicalize()
        .with_context(|| format!("canonicalize {}", cache.display()))
}

/// A placed package is built into an empty cache: which kernels a pass compiles is told
/// by the files it adds, so a cache that already holds kernels, or is the tuned one, can't
/// be pruned.
fn ensure_fresh_cache(cache_dir: &Path, plans: &Path) -> Result<()> {
    let dir = cache_dir
        .canonicalize()
        .with_context(|| format!("canonicalize {}", cache_dir.display()))?;
    if dir == plans {
        bail!("--dest is the package --plan names; build the placed package into a new --dest");
    }
    if holds_kernels(&dir)? {
        bail!(
            "{} already holds kernels; --plan builds into an empty package (a new --dest)",
            dir.display()
        );
    }
    Ok(())
}

/// Whether `dir`, or any folder under it, holds a compiled kernel. teenygrad keeps each
/// backend's and CPU's kernels in a folder of their own (`x86/znver4/`), and older
/// releases kept them at the top, so both are looked at.
fn holds_kernels(dir: &Path) -> Result<bool> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if holds_kernels(&path)? {
                return Ok(true);
            }
        } else if path.extension().is_some_and(|x| x == "so" || x == "o") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copies the files under `src` into `dst`, if `src` exists.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)
                .with_context(|| format!("copy {} -> {}", entry.path().display(), to.display()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions();
    perms.set_mode(perms.mode() | 0o755);
    fs::set_permissions(path, perms).with_context(|| format!("chmod {}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// Resolves the AOT `--device`/`--options`: explicit values win; otherwise the board profile's
/// defaults. The profile's options only apply to its own device — an explicitly different
/// `--device` gets no default options, since they wouldn't parse for another backend.
fn aot_device_options(
    profile_device: &str,
    profile_options: &str,
    device: Option<&str>,
    options: Option<&str>,
) -> (String, Option<String>) {
    let device = device.unwrap_or(profile_device);
    let options = match options {
        Some(options) => Some(options),
        None if device == profile_device => Some(profile_options),
        None => None,
    };
    (device.to_owned(), options.map(str::to_owned))
}

fn write_marker(
    conf_dir: &Path,
    args: &PackageArgs,
    is_bin: bool,
    names: &[String],
    device: &str,
    options: Option<&str>,
    models: &[(String, PathBuf)],
) -> Result<()> {
    let kind = if is_bin { "BIN" } else { "EXAMPLE" };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let commit = git_commit().unwrap_or_else(|| "unknown".to_string());
    let names_joined = names.join(",");

    let mut body = marker_body(
        &board_type_cli_name(args.target),
        kind,
        &names_joined,
        device,
        options.unwrap_or(""),
        ts,
        &commit,
    );
    for (tag, rel) in models {
        body.push_str(&format!("MODEL={tag}={}\n", rel.display()));
    }

    let marker_path = conf_dir.join(MARKER);
    fs::write(&marker_path, body).with_context(|| format!("write {}", marker_path.display()))
}

#[allow(clippy::too_many_arguments)]
fn marker_body(
    target: &str,
    kind: &str,
    name: &str,
    device: &str,
    options: &str,
    build_unix_time: u64,
    source_commit: &str,
) -> String {
    format!(
        "{MARKER_VERSION}\n\
         TARGET={target}\n\
         {kind}={name}\n\
         DEVICE={device}\n\
         OPTIONS={options}\n\
         BUILD_UNIX_TIME={build_unix_time}\n\
         SOURCE_COMMIT={source_commit}\n"
    )
}

/// Runs the host build of the packaged binary with `--model <tag> --prepare-only` and returns
/// the folder and files it prints ([`parse_prepared`]). Its stderr (progress, which can run
/// for minutes while a model downloads and converts) passes straight through.
fn prepare_model(host: &HostTarget<'_>, tag: &str) -> Result<(PathBuf, Vec<String>)> {
    let mut cmd = host_command(host)?;
    cmd.args(["--model", tag, "--prepare-only"]);
    cmd.stderr(std::process::Stdio::inherit());
    let output = cmd
        .output()
        .with_context(|| format!("spawn `cargo run` to prepare {tag}"))?;
    if !output.status.success() {
        bail!(
            "preparing {tag} failed ({}); the binary must accept `--model <tag> --prepare-only` \
             (teeny-llm's `chat` example does)",
            output.status
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_prepared(&stdout)
        .with_context(|| format!("preparing {tag} printed no folder on stdout; got {stdout:?}"))
}

/// A `--prepare-only` run's stdout: the folder on its first non-empty line, which must be an
/// existing directory, then the files to ship from it, one per line (none means all of it).
fn parse_prepared(stdout: &str) -> Option<(PathBuf, Vec<String>)> {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let dir = PathBuf::from(lines.next()?);
    let files = lines.map(str::to_owned).collect();
    dir.is_dir().then_some((dir, files))
}

/// [`link_or_copy_dir`] for just `files` of `src`, or all of it when `files` is empty.
fn link_or_copy(src: &Path, files: &[String], dst: &Path) -> Result<()> {
    if files.is_empty() {
        return link_or_copy_dir(src, dst);
    }
    fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for file in files {
        let rel = Path::new(file);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            bail!(
                "the prepared file list names {file}, outside {}",
                src.display()
            );
        }
        let to = dst.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        link_or_copy_file(&src.join(rel), &to)?;
    }
    Ok(())
}

/// A model tag as a folder name: `inkling2:mini` -> `inkling2-mini`.
fn model_dir_name(tag: &str) -> String {
    tag.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Puts the files of `src` (following symlinks, as the Hugging Face cache uses) into `dst`:
/// hard links where both are on one filesystem, so a 25 GB model costs no extra disk, copies
/// otherwise. A file already in `dst` at the same size is kept.
fn link_or_copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry.with_context(|| format!("read {}", src.display()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = fs::metadata(&from).with_context(|| format!("stat {}", from.display()))?;
        if meta.is_dir() {
            link_or_copy_dir(&from, &to)?;
            continue;
        }
        link_or_copy_file(&from, &to)?;
    }
    Ok(())
}

/// Puts the file `from` (following symlinks) at `to`: a hard link, else a copy. A file
/// already at `to` with the same size is kept.
fn link_or_copy_file(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::metadata(from).with_context(|| format!("stat {}", from.display()))?;
    if fs::metadata(to).is_ok_and(|m| m.len() == meta.len()) {
        return Ok(());
    }
    let _ = fs::remove_file(to);
    let real = fs::canonicalize(from).with_context(|| format!("resolve {}", from.display()))?;
    if fs::hard_link(&real, to).is_err() {
        fs::copy(&real, to)
            .with_context(|| format!("copy {} -> {}", real.display(), to.display()))?;
    }
    Ok(())
}

fn git_commit() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_string())
}

#[cfg(test)]
mod tests {

    #[test]
    fn test_package_plan_needs_plans_and_a_fresh_cache() {
        let root = std::env::temp_dir().join(format!("cargo-teeny-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tuned = root.join("tuned");
        fs::create_dir_all(tuned.join("cache")).unwrap();
        let err = super::plan_cache(&tuned).unwrap_err().to_string();
        assert!(err.contains("cargo teeny tune"), "{err}");
        fs::create_dir_all(tuned.join("cache/plans")).unwrap();
        let cache = super::plan_cache(&tuned).unwrap();
        assert!(cache.ends_with("cache"));
        // Building into the tuned package, or a cache with kernels, is refused.
        let err = super::ensure_fresh_cache(&tuned.join("cache"), &cache).unwrap_err();
        assert!(err.to_string().contains("new --dest"), "{err}");
        let fresh = root.join("placed/cache");
        fs::create_dir_all(&fresh).unwrap();
        super::ensure_fresh_cache(&fresh, &cache).unwrap();
        // Tuned timings and plans aren't kernels.
        fs::create_dir_all(fresh.join("tune")).unwrap();
        fs::write(fresh.join("tune/db.json"), b"{}").unwrap();
        super::ensure_fresh_cache(&fresh, &cache).unwrap();
        // A kernel in a backend's and CPU's own folder, as teenygrad keeps them, is found.
        fs::create_dir_all(fresh.join("riscv/spacemit-x100")).unwrap();
        fs::write(fresh.join("riscv/spacemit-x100/k_abc.so"), b"").unwrap();
        assert!(super::ensure_fresh_cache(&fresh, &cache).is_err());
        // So is one at the top, where older releases kept them.
        fs::remove_dir_all(fresh.join("riscv")).unwrap();
        fs::write(fresh.join("k_abc.so"), b"").unwrap();
        assert!(super::ensure_fresh_cache(&fresh, &cache).is_err());
        let _ = fs::remove_dir_all(&root);
    }
    use super::*;

    #[test]
    fn marker_body_contains_expected_fields() {
        let body = marker_body(
            "jetson-orin-nano",
            "EXAMPLE",
            "yolo26",
            "cuda",
            "capability=sm_87",
            1700000000,
            "deadbeef",
        );
        assert!(body.starts_with(&format!("{MARKER_VERSION}\n")));
        assert!(body.contains("TARGET=jetson-orin-nano"));
        assert!(body.contains("EXAMPLE=yolo26"));
        assert!(body.contains("DEVICE=cuda"));
        assert!(body.contains("OPTIONS=capability=sm_87"));
        assert!(body.contains("BUILD_UNIX_TIME=1700000000"));
        assert!(body.contains("SOURCE_COMMIT=deadbeef"));
    }

    #[test]
    fn model_dir_name_replaces_separators() {
        assert_eq!(model_dir_name("inkling2:mini"), "inkling2-mini");
        assert_eq!(model_dir_name(" functiongemma3 "), "functiongemma3");
        assert_eq!(model_dir_name("org/model@v1"), "org-model-v1");
    }

    #[test]
    fn parse_prepared_reads_the_folder_then_its_files() {
        let dir = std::env::temp_dir();
        let out = format!("\n{}\nconfig.json\nmodel.safetensors\n\n", dir.display());
        let files = vec!["config.json".to_string(), "model.safetensors".to_string()];
        assert_eq!(parse_prepared(&out), Some((dir.clone(), files)));
        assert_eq!(
            parse_prepared(&format!("{}\n", dir.display())),
            Some((dir, vec![]))
        );
        assert_eq!(parse_prepared("/no/such/folder\n"), None);
        assert_eq!(parse_prepared(""), None);
    }

    #[test]
    fn link_or_copy_ships_only_the_listed_files() {
        let root = std::env::temp_dir().join(format!("cargo-teeny-ship-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        for f in ["config.json", "model.safetensors", "README.md"] {
            fs::write(src.join(f), f).unwrap();
        }
        let files = vec!["config.json".to_string(), "model.safetensors".to_string()];
        link_or_copy(&src, &files, &dst).unwrap();
        assert_eq!(
            fs::read(dst.join("model.safetensors")).unwrap(),
            b"model.safetensors"
        );
        assert!(dst.join("config.json").is_file());
        assert!(!dst.join("README.md").exists());
        assert!(link_or_copy(&src, &["../escape".to_string()], &dst).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn link_or_copy_dir_follows_links_and_keeps_existing_files() {
        let root = std::env::temp_dir().join(format!("cargo-teeny-pkg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(root.join("blob"), b"weights").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("blob"), src.join("model.safetensors")).unwrap();
        #[cfg(not(unix))]
        fs::write(src.join("model.safetensors"), b"weights").unwrap();
        fs::write(src.join("sub").join("config.json"), b"{}").unwrap();

        link_or_copy_dir(&src, &dst).unwrap();
        let shipped = dst.join("model.safetensors");
        assert_eq!(fs::read(&shipped).unwrap(), b"weights");
        assert!(
            !fs::symlink_metadata(&shipped)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read(dst.join("sub").join("config.json")).unwrap(),
            b"{}"
        );
        link_or_copy_dir(&src, &dst).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn aot_device_options_default_from_profile() {
        let (device, options) = aot_device_options("riscv", "capability=spacemit-k3", None, None);
        assert_eq!(device, "riscv");
        assert_eq!(options.as_deref(), Some("capability=spacemit-k3"));
    }

    #[test]
    fn aot_device_options_explicit_options_win() {
        let (device, options) =
            aot_device_options("cuda", "capability=sm_87", None, Some("capability=sm_90"));
        assert_eq!(device, "cuda");
        assert_eq!(options.as_deref(), Some("capability=sm_90"));
    }

    #[test]
    fn aot_device_options_other_device_gets_no_default_options() {
        let (device, options) = aot_device_options("cuda", "capability=sm_87", Some("riscv"), None);
        assert_eq!(device, "riscv");
        assert_eq!(options, None);
    }
}
