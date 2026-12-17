use crate::utils::{
    Paths, clean_build_command, gh_api_bytes, gh_api_json, gh_release_upload, remove_path,
    require_success, required_env, stable_version,
};
use crate::{DEV_ENDPOINT, DEV_HUB_ENDPOINT, DEV_PUBLIC_KEY, apple, dev_tag};
use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use core::fmt::Write as _;
use minisign_verify::{PublicKey, Signature};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

const LINUX_PUBLIC_KEY: &str = "CoreInfra-Wizard-linux.asc";

fn linux_fingerprint() -> Result<String> {
    let fingerprint = required_env("LINUX_SIGNING_KEY_FINGERPRINT")?;
    if fingerprint.len() != 40 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("LINUX_SIGNING_KEY_FINGERPRINT must be a full OpenPGP v4 fingerprint");
    }
    Ok(fingerprint.to_ascii_uppercase())
}

/// Finds or creates the draft release used by the release workflow.
pub(crate) fn create(paths: &Paths, dev: bool) -> Result<()> {
    let repository = required_env("GITHUB_REPOSITORY")?;
    let commit = required_env("GITHUB_SHA")?;
    let fingerprint = linux_fingerprint()?;
    let version = if dev {
        dev_tag::get_or_create(&repository, &commit)?
    } else {
        stable_version()?
    };
    let expected_tag = format!("v{version}");
    let tag = if dev {
        expected_tag
    } else {
        let tag = required_env("GITHUB_REF_NAME")?;
        if tag != expected_tag {
            bail!("release tag is {tag}, expected {expected_tag}");
        }
        tag
    };

    let release_id = if let Some(release) = find_github_release_by_tag(&repository, &tag)? {
        if release["draft"].as_bool() != Some(true) {
            bail!("release {tag} is already published");
        }
        if release["prerelease"].as_bool() != Some(dev) {
            bail!("release {tag} has an unexpected prerelease status");
        }
        if !release["body"]
            .as_str()
            .unwrap_or_default()
            .contains(&fingerprint)
        {
            bail!(
                "draft release {tag} does not list Linux signing key fingerprint {fingerprint}; \
                 delete the draft or correct its notes"
            );
        }
        release["id"]
            .as_u64()
            .context("GitHub release has no numeric ID")?
    } else {
        let config: Value = serde_json::from_slice(&fs::read(&paths.tauri_config)?)?;
        let product_name = config["productName"]
            .as_str()
            .context("tauri.conf.json productName must be a string")?;
        let mut body = if dev {
            let branch = required_env("GITHUB_REF_NAME")?;
            format!(
                "Development build from commit `{commit}` on the `{branch}` branch.\n\n\
                 This prerelease may be unstable and is intended for testing only."
            )
        } else {
            "Release builds for Linux, macOS, and Windows.\n\n\
             See the generated release notes below for the complete list of changes."
                .to_owned()
        };
        let release_name = product_name.replace(' ', "-");
        body.push_str("\n\n| Платформа | Архитектура | Скачать |\n| --- | --- | --- |\n");
        // RELEASE_TARGETS: update when adding a release target.
        for (platform, architecture, label, suffix) in [
            ("macOS", "Apple Silicon", "DMG", "darwin-aarch64.dmg"),
            ("macOS", "Intel", "DMG", "darwin-x64.dmg"),
            ("Windows", "x64", "EXE", "windows-x64.exe"),
            ("Windows", "ARM64", "EXE", "windows-arm64.exe"),
            ("Linux", "x64", "DEB", "linux-amd64.deb"),
            ("Linux", "x64", "RPM", "linux-amd64.rpm"),
        ] {
            let url = release_asset_url(&repository, &tag, &format!("{release_name}-{suffix}"));
            writeln!(body, "| {platform} | {architecture} | [{label}]({url}) |")?;
        }
        let key_url = release_asset_url(&repository, &tag, LINUX_PUBLIC_KEY);
        writeln!(
            body,
            "\nLinux packages use this [OpenPGP public key]({key_url}) with fingerprint `{fingerprint}`. \
             Install on Fedora with `sudo dnf install ./{release_name}-linux-amd64.rpm` or \
             on Ubuntu with `sudo dpkg -i ./{release_name}-linux-amd64.deb`. \
             Wizard verifies RPM updates without a system-wide key import. \
             [Verification instructions](https://github.com/{repository}/blob/{tag}/crates/wizard-gui/linux/README.md)"
        )?;
        create_github_release(
            &repository,
            &tag,
            &commit,
            &format!("{product_name} {version}"),
            &body,
            dev,
        )?
    };

    let output_path = required_env("GITHUB_OUTPUT")?;
    let mut output = fs::OpenOptions::new()
        .append(true)
        .open(&output_path)
        .with_context(|| format!("failed to open {output_path}"))?;
    writeln!(output, "release_id={release_id}")?;
    writeln!(output, "version={version}")?;
    writeln!(output, "tag={tag}")?;
    Ok(())
}

fn create_github_release(
    repository: &str,
    tag: &str,
    commit: &str,
    name: &str,
    body: &str,
    prerelease: bool,
) -> Result<u64> {
    let output = Command::new("gh")
        .args([
            "api",
            "--method",
            "POST",
            &format!("repos/{repository}/releases"),
            "-f",
            &format!("tag_name={tag}"),
            "-f",
            &format!("target_commitish={commit}"),
            "-f",
            &format!("name={name}"),
            "-f",
            &format!("body={body}"),
            "-F",
            "draft=true",
            "-F",
            &format!("prerelease={prerelease}"),
            "-F",
            "generate_release_notes=true",
        ])
        .output()
        .context("failed to run gh api")?;
    if !output.status.success() {
        bail!(
            "failed to create release {tag}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let release: Value =
        serde_json::from_slice(&output.stdout).context("gh api returned invalid JSON")?;
    if release["tag_name"].as_str() != Some(tag) {
        bail!("created GitHub release has an unexpected tag");
    }
    release["id"]
        .as_u64()
        .context("created GitHub release has no numeric ID")
}

fn find_github_release_by_tag(repository: &str, tag: &str) -> Result<Option<Value>> {
    let mut page = 1_u64;
    loop {
        let releases = gh_api_json(&format!(
            "repos/{repository}/releases?per_page=100&page={page}"
        ))?;
        let releases = releases
            .as_array()
            .context("GitHub releases response must be an array")?;
        if let Some(release) = releases
            .iter()
            .find(|release| release["tag_name"].as_str() == Some(tag))
        {
            return Ok(Some(release.clone()));
        }
        if releases.len() < 100 {
            return Ok(None);
        }
        page = page
            .checked_add(1)
            .context("release page number overflow")?;
    }
}

fn release_version(dev: bool, version: Option<&str>) -> Result<semver::Version> {
    match (dev, version) {
        (true, Some(version)) => dev_tag::parse_version(version),
        (true, None) => bail!("--version must be set with --dev"),
        (false, Some(_)) => bail!("--version can only be used with --dev"),
        (false, None) => stable_version(),
    }
}

/// Returns the platform and the architecture as spelled in Tauri bundle names, which
/// release asset names reuse.
fn target_names(target: &str) -> Result<(&'static str, &'static str)> {
    // RELEASE_TARGETS: update when adding a release target.
    Ok(match target {
        "x86_64-unknown-linux-gnu" => ("linux", "amd64"),
        "aarch64-apple-darwin" => ("darwin", "aarch64"),
        "x86_64-apple-darwin" => ("darwin", "x64"),
        "x86_64-pc-windows-msvc" => ("windows", "x64"),
        "aarch64-pc-windows-msvc" => ("windows", "arm64"),
        _ => bail!("unsupported release target: {target}"),
    })
}

fn rpm_package_version(version: &semver::Version, stable_release: &str) -> (String, String) {
    if version.pre.is_empty() {
        (version.to_string(), stable_release.to_owned())
    } else {
        (
            format!("{}.{}.{}", version.major, version.minor, version.patch),
            format!("0.{}", version.pre),
        )
    }
}

fn rpm_package_name(
    product_name: &str,
    version: &semver::Version,
    release: &str,
    arch: &str,
) -> Result<String> {
    let arch = match arch {
        "amd64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        _ => bail!("unsupported RPM architecture: {arch}"),
    };
    let (version, release) = rpm_package_version(version, release);
    Ok(format!("{product_name}-{version}-{release}.{arch}.rpm"))
}

/// Returns the file that holds the notarization submission ID of a disk image. It is
/// named after the disk image so that one directory can hold every macOS target.
fn notary_submission_path(dmg: &Path) -> PathBuf {
    let mut path = dmg.as_os_str().to_os_string();
    path.push(".notary-submission");
    path.into()
}

/// Returns the release asset name of the macOS disk image.
fn dmg_name(release_name: &str, arch: &str) -> String {
    format!("{release_name}-darwin-{arch}.dmg")
}

const TAURI_CLI: &str = "wizard-ui/node_modules/@tauri-apps/cli/tauri.js";

fn updater_key(config: &Value, dev: bool) -> Result<&str> {
    if dev {
        return Ok(DEV_PUBLIC_KEY);
    }
    config["plugins"]["updater"]["pubkey"]
        .as_str()
        .context("tauri.conf.json updater pubkey must be a string")
}

fn build_config(dev_version: Option<&semver::Version>, platform: &str) -> String {
    // Linux packages get updater signatures after both native signatures are complete.
    let create_updater_artifacts = platform != "linux";
    match dev_version {
        Some(version) => json!({
            "version": version.to_string(),
            "bundle": { "createUpdaterArtifacts": create_updater_artifacts },
            "plugins": {
                "updater": {
                    "endpoints": [DEV_HUB_ENDPOINT, DEV_ENDPOINT],
                    "pubkey": DEV_PUBLIC_KEY,
                },
            },
        }),
        None => json!({
            "bundle": { "createUpdaterArtifacts": create_updater_artifacts },
        }),
    }
    .to_string()
}

fn remove_linux_signing_env(command: &mut Command) {
    command
        .env_remove("LINUX_SIGNING_PRIVATE_KEY")
        .env_remove("LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE")
        .env_remove("TAURI_SIGNING_RPM_KEY")
        .env_remove("TAURI_SIGNING_RPM_KEY_PASSPHRASE");
}

fn remove_updater_signing_env(command: &mut Command) {
    command
        .env_remove("TAURI_SIGNING_PRIVATE_KEY")
        .env_remove("TAURI_SIGNING_PRIVATE_KEY_PASSWORD")
        .env_remove("TAURI_SIGNING_PRIVATE_KEY_PATH")
        .env_remove("TAURI_PRIVATE_KEY")
        .env_remove("TAURI_PRIVATE_KEY_PASSWORD")
        .env_remove("TAURI_PRIVATE_KEY_PATH");
}

// Keep signing credentials out of the frontend hook and Rust build.
fn compile_app(paths: &Paths, target: &str, build_config: &str) -> Result<()> {
    let mut build_command = clean_build_command("node");
    build_command
        .arg(TAURI_CLI)
        .args(["build", "--target", target, "--no-bundle"])
        .args(["--config", build_config])
        .current_dir(&paths.wizard);
    remove_linux_signing_env(&mut build_command);
    remove_updater_signing_env(&mut build_command);
    apple::remove_env(&mut build_command);
    require_success(build_command.status()?, "tauri build")
}

/// Compiles the stable Windows application so that it can be Authenticode-signed
/// before `release-build --prebuilt` bundles it.
pub(crate) fn compile_windows(paths: &Paths, target: &str) -> Result<()> {
    compile_app(paths, target, &build_config(None, "windows"))?;
    let executable = paths
        .workspace
        .join("target")
        .join(target)
        .join("release")
        .join("wizard.exe");
    mark_nsis_bundle(&executable)
}

/// `tauri bundle` rewrites this marker inside the executable, which would invalidate
/// a signature made between compiling and bundling. Writing it here leaves the
/// bundler nothing to change; it then only warns that the marker is missing.
fn mark_nsis_bundle(executable: &Path) -> Result<()> {
    const UNKNOWN: &[u8] = b"__TAURI_BUNDLE_TYPE_VAR_UNK";
    const NSIS: &[u8] = b"__TAURI_BUNDLE_TYPE_VAR_NSS";
    let mut data =
        fs::read(executable).with_context(|| format!("failed to read {}", executable.display()))?;
    let offset = data
        .windows(UNKNOWN.len())
        .position(|window| window == UNKNOWN)
        .with_context(|| format!("no Tauri bundle type marker in {}", executable.display()))?;
    data[offset..offset + NSIS.len()].copy_from_slice(NSIS);
    fs::write(executable, data).with_context(|| format!("failed to write {}", executable.display()))
}

/// Builds and stages release assets using stable, predictable names.
///
/// With `notarize_dir`, signs macOS bundles with Developer ID, submits the disk image
/// for notarization without waiting, and stages the disk image and the submission ID
/// in that directory for [`notarize`]. `output` then holds only files that go to the
/// release as they are.
pub(crate) fn build(
    paths: &Paths,
    dev: bool,
    version: Option<&str>,
    target: &str,
    output: &Path,
    notarize_dir: Option<&Path>,
    prebuilt: bool,
) -> Result<()> {
    let (platform, arch) = target_names(target)?;

    // Validate this before the expensive build, but never pass it to the build process.
    drop(required_env("TAURI_SIGNING_PRIVATE_KEY")?);
    if platform == "linux" {
        drop(required_env("LINUX_SIGNING_PRIVATE_KEY")?);
        linux_fingerprint()?;
    }
    let apple_credentials = if let Some(notarize_dir) = notarize_dir {
        if platform != "darwin" {
            bail!("--notarize-dir is only supported for macOS targets");
        }
        let signing = apple::Signing::from_env()?;
        let notary = apple::Notary::from_env()?;
        fs::create_dir_all(notarize_dir)
            .with_context(|| format!("failed to create {}", notarize_dir.display()))?;
        Some((signing, notary, notarize_dir))
    } else {
        None
    };

    let version = release_version(dev, version)?;
    let config: Value = serde_json::from_slice(&fs::read(&paths.tauri_config)?)?;
    let product_name = config["productName"]
        .as_str()
        .context("tauri.conf.json productName must be a string")?;
    let updater_public_key = updater_key(&config, dev)?;

    let bundle_dir = paths
        .workspace
        .join("target")
        .join(target)
        .join("release")
        .join("bundle");
    remove_path(&bundle_dir)?;
    // Never delete a caller-supplied directory: it may hold unrelated files.
    if fs::read_dir(output).is_ok_and(|mut entries| entries.next().is_some()) {
        bail!("output directory {} must be empty", output.display());
    }

    // RELEASE_TARGETS: update when adding a release platform.
    let bundle_groups: &[&[&str]] = match platform {
        "darwin" => &[&["app", "dmg"]],
        "linux" => &[&["deb"], &["rpm"]],
        "windows" => &[&["nsis"]],
        _ => bail!("unsupported release target: {target}"),
    };
    let build_config = build_config(dev.then_some(&version), platform);
    if !prebuilt {
        compile_app(paths, target, &build_config)?;
    }

    for bundles in bundle_groups {
        let mut bundle_command = clean_build_command("node");
        bundle_command
            .arg(TAURI_CLI)
            .args(["bundle", "--target", target, "--bundles"])
            .args(*bundles)
            .args(["--config", &build_config])
            .current_dir(&paths.wizard);
        remove_linux_signing_env(&mut bundle_command);
        if platform == "linux" {
            remove_updater_signing_env(&mut bundle_command);
        }
        if bundles.contains(&"rpm") {
            let key = bundle_dir.join(LINUX_PUBLIC_KEY);
            linux_packages(paths, "export-key", &[&key])?;
            let mut rpm_config = json!({
                "bundle": { "linux": { "rpm": { "files": {
                    "/usr/share/coreinfra-wizard/keys/release.key": key
                } } } }
            });
            // RPM orders 0.dev.N before stable release 1; updater versions remain semver.
            if dev {
                let (version, release) = rpm_package_version(&version, "1");
                rpm_config["version"] = json!(version);
                rpm_config["bundle"]["linux"]["rpm"]["release"] = json!(release);
            }
            bundle_command.args(["--config", &rpm_config.to_string()]);
        }
        // Without --notarize-dir, the bundle keeps the ad-hoc signature from tauri.conf.json.
        apple::remove_env(&mut bundle_command);
        if let Some((signing, ..)) = &apple_credentials {
            signing.apply(&mut bundle_command);
        }
        if platform == "darwin" {
            // better looking .dmg
            bundle_command.env("TAURI_BUNDLER_DMG_IGNORE_CI", "true");
        }
        require_success(bundle_command.status()?, "tauri bundle")?;
    }

    if platform == "darwin" {
        verify_macos_app_signature(&bundle_dir.join("macos").join(format!("{product_name}.app")))?;
    }

    // RELEASE_TARGETS: update when adding a release platform.
    let updater_artifacts = match platform {
        "darwin" => vec![
            bundle_dir
                .join("macos")
                .join(format!("{product_name}.app.tar.gz")),
        ],
        "linux" => {
            // Tauri derives the package ID and local bundle filenames from the
            // Linux product name. Public download URLs use the shared brand.
            let linux: Value =
                serde_json::from_slice(&fs::read(paths.wizard.join("tauri.linux.conf.json"))?)?;
            let package = linux["productName"]
                .as_str()
                .context("tauri.linux.conf.json productName must be a string")?;
            let rpm_release = config["bundle"]["linux"]["rpm"]["release"]
                .as_str()
                .filter(|release| !release.is_empty())
                .unwrap_or("1");
            let deb = bundle_dir
                .join("deb")
                .join(format!("{package}_{version}_{arch}.deb"));
            let rpm = bundle_dir.join("rpm").join(rpm_package_name(
                package,
                &version,
                rpm_release,
                arch,
            )?);
            linux_packages(
                paths,
                "sign",
                &[&deb, &rpm, &bundle_dir.join(LINUX_PUBLIC_KEY)],
            )?;
            sign_updater_artifact(paths, &deb)?;
            sign_updater_artifact(paths, &rpm)?;
            vec![deb, rpm]
        }
        "windows" => vec![
            bundle_dir
                .join("nsis")
                .join(format!("{product_name}_{version}_{arch}-setup.exe")),
        ],
        _ => bail!("unsupported release target: {target}"),
    };
    for artifact in &updater_artifacts {
        verify_updater_signature(artifact, updater_public_key)?;
    }

    fs::create_dir_all(output).with_context(|| format!("failed to create {}", output.display()))?;
    let release_name = product_name.replace(' ', "-");
    let copy =
        |source, destination| move_artifact(&bundle_dir.join(source), &output.join(destination));

    // RELEASE_TARGETS: update when adding a release platform.
    match platform {
        "darwin" => {
            let dmg_source = bundle_dir
                .join("dmg")
                .join(format!("{product_name}_{version}_{arch}.dmg"));
            if let Some((_, notary, notarize_dir)) = &apple_credentials {
                // The draft release gets the disk image only after `release-notarize`
                // staples it. Notarizing the disk image also covers the app inside it and
                // in the updater archive.
                let dmg = notarize_dir.join(dmg_name(&release_name, arch));
                move_artifact(&dmg_source, &dmg)?;
                let id = notary.submit(&dmg)?;
                let submission = notary_submission_path(&dmg);
                fs::write(&submission, id)
                    .with_context(|| format!("failed to write {}", submission.display()))?;
            } else {
                move_artifact(&dmg_source, &output.join(dmg_name(&release_name, arch)))?;
            }
            copy(
                format!("macos/{product_name}.app.tar.gz"),
                format!("{release_name}-darwin-{arch}-update.app.tar.gz"),
            )?;
            copy(
                format!("macos/{product_name}.app.tar.gz.sig"),
                format!("{release_name}-darwin-{arch}-update.app.tar.gz.sig"),
            )
        }
        "linux" => {
            move_artifact(
                &bundle_dir.join(LINUX_PUBLIC_KEY),
                &output.join(LINUX_PUBLIC_KEY),
            )?;
            for package in &updater_artifacts {
                let format = package
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .context("Linux package has no file extension")?;
                let asset = output.join(format!("{release_name}-linux-{arch}.{format}"));
                move_artifact(package, &asset)?;
                move_artifact(&signature_path(package), &signature_path(&asset))?;
            }
            Ok(())
        }
        "windows" => {
            let installer = format!("{product_name}_{version}_{arch}-setup.exe");
            copy(
                format!("nsis/{installer}"),
                format!("{release_name}-windows-{arch}.exe"),
            )?;
            copy(
                format!("nsis/{installer}.sig"),
                format!("{release_name}-windows-{arch}.exe.sig"),
            )
        }
        _ => bail!("unsupported release target: {target}"),
    }
}

/// Waits for the notarizations that [`build`] submitted for `targets`. For each target,
/// staples the disk image from `notarize_dir`, verifies it together with the updater
/// archive in the draft release, and only then uploads it to the draft release. A target
/// that fails does not stop the others. Safe to repeat: the draft never holds an
/// unstapled disk image, and `notarize_dir` keeps the submitted ones.
pub(crate) fn notarize(
    paths: &Paths,
    repository: &str,
    release_id: u64,
    targets: &[String],
    notarize_dir: &Path,
) -> Result<()> {
    let config: Value = serde_json::from_slice(&fs::read(&paths.tauri_config)?)?;
    let product_name = config["productName"]
        .as_str()
        .context("tauri.conf.json productName must be a string")?;
    let release_name = product_name.replace(' ', "-");
    let notary = apple::Notary::from_env()?;
    // Apple has been processing every submission since its build, so waiting for one
    // target also gives the others time, and one deadline covers them all.
    let deadline = Instant::now() + apple::NOTARIZATION_WAIT;

    let notarize_target = |target: &str| -> Result<()> {
        let (platform, arch) = target_names(target)?;
        if platform != "darwin" {
            bail!("notarization is only supported for macOS targets");
        }
        let dmg = notarize_dir.join(dmg_name(&release_name, arch));
        if !dmg.is_file() {
            bail!("submitted disk image is missing: {}", dmg.display());
        }
        let submission = notary_submission_path(&dmg);
        let id = fs::read_to_string(&submission)
            .with_context(|| format!("failed to read {}", submission.display()))?;

        notary.wait(id.trim(), deadline)?;

        let release = gh_api_json(&format!("repos/{repository}/releases/{release_id}"))?;
        if release["draft"].as_bool() != Some(true) {
            bail!("release {release_id} must still be a draft");
        }
        let tag = release["tag_name"]
            .as_str()
            .context("GitHub release has no tag_name")?;
        let updater_name = format!("{release_name}-darwin-{arch}-update.app.tar.gz");
        let assets = release["assets"]
            .as_array()
            .context("GitHub release assets must be an array")?;
        let temporary = tempfile::tempdir().context("failed to create temporary directory")?;
        let updater = temporary.path().join(&updater_name);
        fs::write(
            &updater,
            release_asset_bytes(assets, repository, &updater_name)?,
        )
        .with_context(|| format!("failed to write {}", updater.display()))?;

        apple::staple(&dmg)?;
        notary.verify(&dmg, &updater, &format!("{product_name}.app"))?;
        gh_release_upload(repository, tag, &dmg)
    };

    notarize_each(targets, notarize_target)
}

/// Runs `notarize_target` for every target. A target that fails does not stop the others:
/// its error is printed when it happens, and the returned error repeats the errors of all
/// failed targets, one line per target.
fn notarize_each(
    targets: &[String],
    mut notarize_target: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut failures = Vec::new();
    for target in targets {
        println!("notarizing {target}");
        if let Err(error) = notarize_target(target) {
            let failure = format!("{target}: {error:#}");
            eprintln!("{failure}");
            failures.push(failure);
        }
    }
    if !failures.is_empty() {
        bail!("notarization failed:\n{}", failures.join("\n"));
    }
    Ok(())
}

fn verify_macos_app_signature(app: &Path) -> Result<()> {
    if !app.is_dir() {
        bail!(
            "expected macOS application was not generated: {}",
            app.display()
        );
    }

    let status = Command::new("codesign")
        .args(["--verify", "--deep", "--strict", "--verbose=4"])
        .arg(app)
        .status()
        .context("failed to run codesign")?;
    require_success(status, "codesign verification")
}

fn linux_packages(paths: &Paths, action: &str, files: &[&Path]) -> Result<()> {
    let mut command = Command::new("bash");
    command
        .arg(paths.wizard.join("linux/packages.sh"))
        .arg(action)
        .args(files)
        .env("LINUX_SIGNING_KEY_FINGERPRINT", linux_fingerprint()?)
        .env_remove("GH_TOKEN");
    remove_updater_signing_env(&mut command);
    if !matches!(action, "sign" | "export-key") {
        remove_linux_signing_env(&mut command);
    } else if action == "export-key" {
        command.env_remove("LINUX_SIGNING_PRIVATE_KEY_PASSPHRASE");
    }
    require_success(command.status()?, "Linux package signing and verification")
}

fn sign_updater_artifact(paths: &Paths, artifact: &Path) -> Result<()> {
    let mut command = Command::new("node");
    remove_linux_signing_env(&mut command);
    let status = command
        .current_dir(&paths.wizard)
        .arg(TAURI_CLI)
        .args(["signer", "sign"])
        .arg(artifact)
        .status()?;
    require_success(status, "tauri signer sign")
}

/// Authenticode signing changes the installers, so their updater signatures are
/// created afterwards.
pub(crate) fn sign_windows_updates(paths: &Paths, directory: &Path) -> Result<()> {
    let config: Value = serde_json::from_slice(&fs::read(&paths.tauri_config)?)?;
    let name = config["productName"]
        .as_str()
        .context("tauri.conf.json productName must be a string")?
        .replace(' ', "-");
    let public_key = updater_key(&config, false)?;
    let directory = directory.canonicalize()?;
    // RELEASE_TARGETS: update when adding a Windows release target.
    for arch in ["x64", "arm64"] {
        let installer = directory.join(format!("{name}-windows-{arch}.exe"));
        sign_updater_artifact(paths, &installer)?;
        verify_updater_signature(&installer, public_key)?;
    }
    Ok(())
}

fn verify_updater_signature(artifact: &Path, public_key: &str) -> Result<()> {
    if !artifact.is_file() {
        bail!(
            "expected updater artifact was not generated: {}",
            artifact.display()
        );
    }

    let signature_path = signature_path(artifact);
    let signature = fs::read_to_string(&signature_path)
        .with_context(|| format!("failed to read {}", signature_path.display()))?;
    verify_signature(artifact, public_key, &signature)
}

fn verify_signature(artifact: &Path, public_key: &str, signature: &str) -> Result<()> {
    let public_key = decode_minisign(public_key, "updater public key")?;
    let public_key = PublicKey::decode(&public_key).context("invalid updater public key")?;
    let signature = decode_minisign(signature, "updater signature")?;
    let signature = Signature::decode(&signature).context("invalid updater signature")?;
    let artifact_bytes =
        fs::read(artifact).with_context(|| format!("failed to read {}", artifact.display()))?;
    public_key
        .verify(&artifact_bytes, &signature, false)
        .with_context(|| {
            format!(
                "updater signature does not match the configured public key for {}",
                artifact.display()
            )
        })
}

fn signature_path(artifact: &Path) -> PathBuf {
    let mut path = artifact.as_os_str().to_os_string();
    path.push(".sig");
    path.into()
}

fn decode_minisign(value: &str, description: &str) -> Result<String> {
    let decoded = STANDARD
        .decode(value.trim())
        .with_context(|| format!("{description} is not valid base64"))?;
    String::from_utf8(decoded).with_context(|| format!("decoded {description} is not valid UTF-8"))
}

fn move_artifact(source: &Path, destination: &Path) -> Result<()> {
    if !source.is_file() {
        bail!(
            "expected release artifact was not generated: {}",
            source.display()
        );
    }
    fs::copy(source, destination).with_context(|| {
        format!(
            "failed to copy from {} to {}",
            source.display(),
            destination.display()
        )
    })?;
    println!("artifact: {}", destination.display());
    Ok(())
}

/// Generates `latest.json` from the complete set of assets in a GitHub draft release.
pub(crate) fn generate_latest_json(
    paths: &Paths,
    dev: bool,
    repository: &str,
    release_id: u64,
) -> Result<()> {
    if repository.split('/').count() != 2 {
        bail!("repository must use owner/name format");
    }

    let release = gh_api_json(&format!("repos/{repository}/releases/{release_id}"))?;
    let tag = release["tag_name"]
        .as_str()
        .context("GitHub release has no tag_name")?;
    let version = if dev {
        let value = tag
            .strip_prefix('v')
            .context("dev release tag must start with v")?;
        dev_tag::parse_version(value)?
    } else {
        stable_version()?
    };
    let expected_tag = format!("v{version}");
    if tag != expected_tag {
        bail!("release tag {tag} does not match application version; expected {expected_tag}");
    }

    if release["draft"].as_bool() != Some(true) {
        bail!("release {tag} must still be a draft");
    }
    if release["prerelease"].as_bool() != Some(dev) {
        bail!("release {tag} has an unexpected prerelease status");
    }
    let notes = release["body"].as_str().unwrap_or_default();
    let pub_date = release["created_at"]
        .as_str()
        .context("GitHub release has no created_at timestamp")?;
    let assets = release["assets"]
        .as_array()
        .context("GitHub release assets must be an array")?;
    let config: Value = serde_json::from_slice(&fs::read(&paths.tauri_config)?)?;
    let product_name = config["productName"]
        .as_str()
        .context("tauri.conf.json productName must be a string")?;
    let release_name = product_name.replace(' ', "-");
    // Check the actual draft assets before advertising updates, including on a
    // workflow re-run that reuses a draft from an earlier build.
    let temporary = tempfile::tempdir().context("failed to create temporary directory")?;
    let key = temporary.path().join(LINUX_PUBLIC_KEY);
    fs::write(
        &key,
        release_asset_bytes(assets, repository, LINUX_PUBLIC_KEY)?,
    )?;
    let updater_public_key = updater_key(&config, dev)?;
    let linux_update = |format: &str| -> Result<(PathBuf, Value)> {
        let name = format!("{release_name}-linux-amd64.{format}");
        let entry = updater_entry(assets, repository, tag, &format!("{name}.sig"))?;
        let package = temporary.path().join(&name);
        fs::write(&package, release_asset_bytes(assets, repository, &name)?)?;
        verify_signature(
            &package,
            updater_public_key,
            entry["signature"]
                .as_str()
                .context("missing updater signature")?,
        )?;
        Ok((package, entry))
    };
    let (deb, deb_entry) = linux_update("deb")?;
    let (rpm, rpm_entry) = linux_update("rpm")?;
    linux_packages(paths, "verify", &[&deb, &rpm, &key])?;

    // RELEASE_TARGETS: update when adding a release target.
    let platforms = json!({
        "darwin-aarch64": updater_entry(
            assets,
            repository,
            tag,
            &format!("{release_name}-darwin-aarch64-update.app.tar.gz.sig"),
        )?,
        "darwin-x86_64": updater_entry(
            assets,
            repository,
            tag,
            &format!("{release_name}-darwin-x64-update.app.tar.gz.sig"),
        )?,
        "linux-x86_64-deb": deb_entry,
        "linux-x86_64-rpm": rpm_entry,
        "windows-x86_64": updater_entry(
            assets,
            repository,
            tag,
            &format!("{release_name}-windows-x64.exe.sig"),
        )?,
        "windows-aarch64": updater_entry(
            assets,
            repository,
            tag,
            &format!("{release_name}-windows-arm64.exe.sig"),
        )?,
    });

    let latest = json!({
        "version": version.to_string(),
        "notes": notes,
        "pub_date": pub_date,
        "platforms": platforms,
    });
    let output = temporary.path().join("latest.json");
    fs::write(&output, serde_json::to_vec_pretty(&latest)?)
        .with_context(|| format!("failed to write {}", output.display()))?;
    gh_release_upload(repository, tag, &output)
}

fn release_asset_bytes(assets: &[Value], repository: &str, name: &str) -> Result<Vec<u8>> {
    let id = assets
        .iter()
        .find(|asset| asset["name"].as_str() == Some(name))
        .and_then(|asset| asset["id"].as_u64())
        .with_context(|| format!("release asset was not uploaded: {name}"))?;
    gh_api_bytes(&format!("repos/{repository}/releases/assets/{id}"))
}

fn updater_entry(
    assets: &[Value],
    repository: &str,
    tag: &str,
    signature_name: &str,
) -> Result<Value> {
    let updater_name = signature_name
        .strip_suffix(".sig")
        .context("updater signature filename must end in .sig")?;
    assets
        .iter()
        .find(|asset| asset["name"].as_str() == Some(updater_name))
        .with_context(|| format!("updater asset was not uploaded: {updater_name}"))?;
    let url = release_asset_url(repository, tag, updater_name);
    let signature = release_asset_bytes(assets, repository, signature_name)?;
    let signature = String::from_utf8(signature)
        .with_context(|| format!("signature asset {signature_name} is not UTF-8"))?;

    Ok(json!({
        "signature": signature.trim(),
        "url": url,
    }))
}

fn release_asset_url(repository: &str, tag: &str, asset_name: &str) -> String {
    format!("https://github.com/{repository}/releases/download/{tag}/{asset_name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpm_versions_keep_dev_releases_below_stable() {
        let dev = semver::Version::parse("1.1.1-dev.12").expect("valid dev version");
        assert_eq!(
            rpm_package_version(&dev, "1"),
            ("1.1.1".to_owned(), "0.dev.12".to_owned())
        );
        assert_eq!(
            rpm_package_name("coreinfra-wizard", &dev, "1", "amd64")
                .expect("valid RPM package name"),
            "coreinfra-wizard-1.1.1-0.dev.12.x86_64.rpm"
        );

        let stable = semver::Version::parse("1.1.1").expect("valid stable version");
        assert_eq!(
            rpm_package_name("coreinfra-wizard", &stable, "3", "arm64")
                .expect("valid RPM package name"),
            "coreinfra-wizard-1.1.1-3.aarch64.rpm"
        );
    }

    #[test]
    fn failed_target_does_not_stop_the_others() {
        let targets = ["first".to_owned(), "second".to_owned()];
        let mut handled = Vec::new();
        let error = notarize_each(&targets, |target| {
            handled.push(target.to_owned());
            if target == "first" {
                return Err(anyhow::anyhow!("cause").context("failure"));
            }
            Ok(())
        })
        .expect_err("the first target fails");
        assert_eq!(handled, targets);
        assert_eq!(
            error.to_string(),
            "notarization failed:\nfirst: failure: cause"
        );

        assert!(notarize_each(&targets, |_| Ok(())).is_ok());
    }
}
