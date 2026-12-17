//! Verify updates with the installed RPM's key, without changing system trust.
use anyhow::{Context as _, Result, bail, ensure};
use std::{io::Write as _, path::Path};
use tempfile::NamedTempFile;
use tokio::process::Command;

/// Returns false when installation must wait for administrator authorization.
pub(super) async fn install(bytes: &[u8]) -> Result<bool> {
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
    let status = Command::new("/usr/bin/pkexec")
        .args([
            "--disable-internal-agent",
            "/usr/libexec/coreinfra-wizard-update",
        ])
        .stdin(file.reopen()?)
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
            log::warn!("pkexec could not obtain administrator authorization for the RPM update");
            Ok(false)
        }
        _ => bail!("Ошибка установки RPM ({status})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::ExitStatusExt as _, process::ExitStatus};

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
