use crate::utils::{Paths, clean_build_command, paths, require_success, stable_version};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::Command};

mod apple;
mod dev;
mod dev_tag;
mod release;
mod utils;

const DEV_HUB_ENDPOINT: &str = "https://hub.coreinfra.ai/hub/api/wizard/release?channel=dev";
const DEV_ENDPOINT: &str = "https://coreinfraai.github.io/wizard/latest-dev.json";
const DEV_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEY5QkI4Q0FEN0QxNTZDNkIKUldScmJCVjlyWXk3K2Q1VERmZ01oMzdVVDZPdG41VExtdkI5N3pHbXZYc3dxSEtPT0dHYTRaeksK";

#[derive(Parser)]
/// The task runner
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run with the Tauri CLI and the dev updater channel.
    Run {
        /// Use the standard Cargo release profile.
        #[arg(long)]
        release: bool,
        /// Disable automatic Rust rebuilds and window restarts, keeping frontend HMR.
        #[arg(long)]
        no_watch: bool,
    },
    /// Launch the installed application, installing it first if missing.
    DevApp {
        /// Rebuild and replace the installed application.
        #[arg(long)]
        reinstall: bool,
        /// Use the standard Cargo release profile.
        #[arg(long)]
        release: bool,
        /// Run in the terminal and show application output.
        #[arg(long)]
        console: bool,
    },
    /// Check frontend types and run workspace formatting, compilation, lints, and tests.
    Ci,
    /// Find or create a GitHub draft release.
    CreateRelease {
        /// Create a development prerelease for the current workflow run.
        #[arg(long)]
        dev: bool,
    },
    /// Compile the stable Windows application without bundling it.
    ReleaseCompileWindows {
        /// Rust target triple to build.
        #[arg(long)]
        target: String,
    },
    /// Build, rename, and stage release artifacts.
    ReleaseBuild {
        /// Bundle the application already present in `target/<target>/release`.
        #[arg(long, conflicts_with = "dev")]
        prebuilt: bool,
        /// Build a development prerelease for the current workflow run.
        #[arg(long)]
        dev: bool,
        /// Version produced by `create-release --dev`.
        #[arg(long, requires = "dev")]
        version: Option<String>,
        /// Rust target triple to build.
        #[arg(long)]
        target: String,
        /// Directory in which to stage files for upload.
        #[arg(long)]
        output: PathBuf,
        /// Sign macOS bundles with the Apple Developer ID certificate, submit the disk
        /// image for notarization without waiting, and stage the disk image and the
        /// submission ID in this directory for `release-notarize` instead of `--output`.
        #[arg(long)]
        notarize_dir: Option<PathBuf>,
    },
    /// Create updater signatures for the Authenticode-signed Windows installers.
    SignWindowsUpdates {
        /// Directory containing the signed installers.
        #[arg(long)]
        directory: PathBuf,
    },
    /// Wait for the notarizations submitted by `release-build --notarize-dir`, then staple
    /// the disk images and upload them to a GitHub draft release.
    ReleaseNotarize {
        /// GitHub repository in `owner/name` format.
        #[arg(long)]
        repository: String,
        /// Numeric ID of the GitHub draft release containing the macOS updater archives.
        #[arg(long)]
        release_id: u64,
        /// Rust target triple of the bundles. Repeat for each macOS target.
        #[arg(long = "target", required = true, value_name = "TARGET")]
        targets: Vec<String>,
        /// Directory holding what `release-build --notarize-dir` staged for the targets.
        #[arg(long)]
        notarize_dir: PathBuf,
    },
    /// Generate and upload Tauri updater metadata for a GitHub draft release.
    LatestJson {
        /// Generate metadata for a development prerelease.
        #[arg(long)]
        dev: bool,
        /// GitHub repository in `owner/name` format.
        #[arg(long)]
        repository: String,
        /// Numeric ID of the GitHub draft release containing all updater assets.
        #[arg(long)]
        release_id: u64,
    },
    /// Print or check the current application version.
    Version {
        /// Require the application version to equal this value.
        #[arg(long)]
        check: Option<String>,
    },
}

fn main() -> Result<()> {
    let command = Cli::parse().command;
    let release = match &command {
        Commands::Run { release, .. } | Commands::DevApp { release, .. } => *release,
        Commands::Ci
        | Commands::CreateRelease { .. }
        | Commands::ReleaseCompileWindows { .. }
        | Commands::ReleaseBuild { .. }
        | Commands::SignWindowsUpdates { .. }
        | Commands::ReleaseNotarize { .. }
        | Commands::LatestJson { .. }
        | Commands::Version { .. } => false,
    };
    let paths = paths(release)?;

    match command {
        Commands::Run { release, no_watch } => dev::run(&paths, release, !no_watch),
        Commands::DevApp {
            reinstall,
            release,
            console,
        } => dev::dev_app(&paths, reinstall, console, release),
        Commands::Ci => run_ci(&paths),
        Commands::CreateRelease { dev } => release::create(&paths, dev),
        Commands::ReleaseCompileWindows { target } => release::compile_windows(&paths, &target),
        Commands::ReleaseBuild {
            prebuilt,
            dev,
            version,
            target,
            output,
            notarize_dir,
        } => release::build(
            &paths,
            dev,
            version.as_deref(),
            &target,
            &output,
            notarize_dir.as_deref(),
            prebuilt,
        ),
        Commands::SignWindowsUpdates { directory } => {
            release::sign_windows_updates(&paths, &directory)
        }
        Commands::ReleaseNotarize {
            repository,
            release_id,
            targets,
            notarize_dir,
        } => release::notarize(&paths, &repository, release_id, &targets, &notarize_dir),
        Commands::LatestJson {
            dev,
            repository,
            release_id,
        } => release::generate_latest_json(&paths, dev, &repository, release_id),
        Commands::Version { check } => version(check.as_deref()),
    }
}

/// Prints the application version or checks it against an expected value.
fn version(expected: Option<&str>) -> Result<()> {
    let actual = stable_version()?;
    if let Some(expected) = expected {
        if actual.to_string() != expected {
            anyhow::bail!("application version is {actual}, expected {expected}");
        }
    } else {
        println!("{actual}");
    }
    Ok(())
}

#[test]
fn verify_cli() {
    use clap::CommandFactory as _;
    Cli::command().debug_assert();
}

#[test]
fn notarize_dir_replaces_apple_sign() {
    let build = ["xtask", "release-build", "--target", "aarch64-apple-darwin"];
    let parse = |extra: &[&str]| Cli::try_parse_from(build.iter().chain(extra));
    assert!(parse(&["--output", "assets", "--notarize-dir", "notarize"]).is_ok());
    assert!(parse(&["--output", "assets"]).is_ok());
    assert!(parse(&["--output", "assets", "--apple-sign"]).is_err());
    assert!(parse(&["--notarize-dir", "notarize"]).is_err());

    let notarize = [
        "xtask",
        "release-notarize",
        "--repository",
        "owner/name",
        "--release-id",
        "1",
        "--target",
        "aarch64-apple-darwin",
    ];
    assert!(Cli::try_parse_from(notarize.iter().chain(&["--notarize-dir", "notarize"])).is_ok());
    assert!(Cli::try_parse_from(notarize).is_err());
}

#[test]
fn release_notarize_takes_every_macos_target() {
    let notarize = [
        "xtask",
        "release-notarize",
        "--repository",
        "owner/name",
        "--release-id",
        "1",
        "--notarize-dir",
        "notarize",
    ];
    let parse = |targets: &[&str]| Cli::try_parse_from(notarize.iter().chain(targets));
    let targets = [
        "--target",
        "aarch64-apple-darwin",
        "--target",
        "x86_64-apple-darwin",
    ];
    assert!(matches!(
        parse(&targets).map(|cli| cli.command),
        Ok(Commands::ReleaseNotarize { targets, .. }) if targets.len() == 2
    ));
    assert!(parse(&[]).is_err());
}

/// Runs the workspace checks used by continuous integration.
fn run_ci(paths: &Paths) -> Result<()> {
    let status = Command::new("node")
        .args(["node_modules/typescript/bin/tsc", "--noEmit"])
        .current_dir(paths.wizard.join("wizard-ui"))
        .status()?;
    require_success(
        status,
        "frontend TypeScript check (run npm ci in wizard-ui first)",
    )?;

    let status = clean_build_command("cargo")
        .args(["fmt", "--check"])
        .current_dir(&paths.workspace)
        .status()?;
    require_success(status, "cargo fmt --check")?;

    let status = clean_build_command("cargo")
        .args(["check", "--workspace", "--all-targets"])
        .current_dir(&paths.workspace)
        .status()?;
    require_success(status, "cargo check")?;

    let status = clean_build_command("cargo")
        .args([
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])
        .current_dir(&paths.workspace)
        .status()?;
    require_success(status, "cargo clippy")?;

    let status = clean_build_command("cargo")
        .args(["test", "--workspace"])
        .current_dir(&paths.workspace)
        .status()?;
    require_success(status, "cargo test")
}
