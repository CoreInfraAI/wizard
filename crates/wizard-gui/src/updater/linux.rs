//! Install a Tauri-verified Linux package with a single system authorization prompt.
use anyhow::{Context as _, Result, bail, ensure};
use std::{io::Write as _, path::Path, process::Stdio};
use tempfile::NamedTempFile;
use tokio::process::Command;

pub(super) async fn install_deb(bytes: &[u8]) -> Result<bool> {
    ensure!(
        bytes.starts_with(b"!<arch>\ndebian-binary"),
        "Ожидался пакет DEB"
    );
    // Keep the file private until dpkg exits. Invoke Polkit directly so a
    // dismissal cannot fall through to another password dialog or sudo.
    let mut file = tempfile::Builder::new()
        .prefix("coreinfra-wizard-")
        .suffix(".deb")
        .tempfile_in("/tmp")?;
    file.write_all(bytes)?;
    authorize(
        Command::new("/usr/bin/pkexec")
            .args(["--disable-internal-agent", "/usr/bin/dpkg", "-i"])
            .arg(file.path())
            .stdin(Stdio::null()),
    )
    .await
}

pub(super) async fn install_rpm(bytes: &[u8]) -> Result<bool> {
    ensure!(
        bytes.starts_with(&[0xed, 0xab, 0xee, 0xdb]),
        "Ожидался пакет RPM"
    );
    ensure!(
        Path::new("/usr/share/coreinfra-wizard/keys/release.key").is_file(),
        "Не найден ключ обновлений Wizard. Переустановите RPM с официальной страницы релизов."
    );
    let mut file = NamedTempFile::with_suffix_in(".rpm", "/tmp")?;
    file.write_all(bytes)?;

    // Tauri has already checked its own signature. Reject an invalid native
    // signature before prompting, even on systems that default to digest checks.
    let verified = Command::new("/usr/bin/rpmkeys")
        .args([
            "--define",
            "_keyring fs",
            "--define",
            "_keyringpath /usr/share/coreinfra-wizard/keys",
            "--define",
            "_pkgverify_level all",
            "--checksig",
        ])
        .arg(file.path())
        .status()
        .await
        .context("Не удалось запустить rpmkeys")?;
    ensure!(
        verified.success(),
        "Не удалось проверить подпись RPM ключом Wizard"
    );

    // Pass the open file, never a user-controlled path. The helper requires
    // administrator authorization and checks the signature again as root.
    authorize(
        Command::new("/usr/bin/pkexec")
            .args([
                "--disable-internal-agent",
                "/usr/libexec/coreinfra-wizard-update",
            ])
            .stdin(file.reopen()?),
    )
    .await
}

/// Returns false when installation must wait for administrator authorization.
async fn authorize(command: &mut Command) -> Result<bool> {
    let status = command
        .status()
        .await
        .context("Не удалось запустить pkexec")?;
    installation_result(status)
}

fn installation_result(status: std::process::ExitStatus) -> Result<bool> {
    match status.code() {
        Some(0) => Ok(true),
        // pkexec distinguishes dismissal from denied or unavailable authorization.
        // Neither should open a new password prompt on the five-minute retry timer.
        Some(126) => Ok(false),
        Some(127) => {
            log::warn!(
                "pkexec could not obtain administrator authorization for the package update"
            );
            Ok(false)
        }
        _ => bail!("Ошибка установки пакета ({status})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::ExitStatusExt as _, process::ExitStatus};

    #[tokio::test]
    async fn rejects_other_formats_before_authorization() {
        assert!(install_deb(b"!<arch>\nother").await.is_err());
        assert!(install_deb(&[0xed, 0xab, 0xee, 0xdb]).await.is_err());
        assert!(install_rpm(b"!<arch>\ndebian-binary").await.is_err());
    }

    #[test]
    fn only_a_successful_transaction_requests_restart() {
        let result = |code| installation_result(ExitStatus::from_raw(code << 8));
        assert!(result(0).expect("success"));
        assert!(!result(126).expect("dismissed"));
        assert!(!result(127).expect("no authorization agent"));
        assert!(result(1).is_err());
        assert!(installation_result(ExitStatus::from_raw(9)).is_err());
    }
}
