use anyhow::{Context as _, Result};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{NSProcessInfo, NSString};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub(super) mod tcc;

pub(crate) fn os_version() -> String {
    let version = NSProcessInfo::processInfo().operatingSystemVersion();

    format!(
        "{}.{}.{}",
        version.majorVersion, version.minorVersion, version.patchVersion,
    )
}

/// Checks all running instances by bundle identifier without launching or closing them.
pub(crate) fn app_is_running(bundle_id: &str) -> bool {
    autoreleasepool(|_| {
        let bundle_id = NSString::from_str(bundle_id);
        let applications =
            NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id);

        applications.count() != 0
    })
}

/// PID plus launch time distinguishes restarts, including PID reuse and Wizard restarts.
pub(crate) fn app_instances(bundle_id: &str) -> Result<Vec<String>> {
    autoreleasepool(|_| {
        let bundle_id = NSString::from_str(bundle_id);
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id)
            .iter()
            .map(|application| {
                let launched = application
                    .launchDate()
                    .context("Application launch time unavailable")?;
                Ok(format!(
                    "{}:{}",
                    application.processIdentifier(),
                    launched.timeIntervalSince1970().to_bits()
                ))
            })
            .collect()
    })
}

/// Bundle locations of the running instances.
pub(crate) fn running_app_paths(bundle_id: &str) -> Vec<PathBuf> {
    autoreleasepool(|_| {
        let bundle_id = NSString::from_str(bundle_id);
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id)
            .iter()
            .filter_map(|application| application.bundleURL()?.path())
            .map(|path| PathBuf::from(path.to_string()))
            .collect()
    })
}

/// Asks every running instance to quit, like Quit in its menu. An application can refuse or ask
/// the user first, so the request returns before it exits.
pub(crate) fn request_app_quit(bundle_id: &str) {
    autoreleasepool(|_| {
        let id = NSString::from_str(bundle_id);
        for application in NSRunningApplication::runningApplicationsWithBundleIdentifier(&id) {
            if !application.terminate() {
                log::warn!("quit request was not delivered to an instance of {bundle_id}");
            }
        }
    });
}

#[derive(Deserialize)]
pub(crate) struct AppInfo {
    #[serde(rename = "CFBundleIdentifier")]
    pub identifier: Option<String>,
    #[serde(rename = "CFBundleShortVersionString")]
    pub version: Option<String>,
}

/// Reads an app bundle's identifier and version without launching the application.
/// `plist` handles both XML and binary Info.plist files.
pub(crate) fn read_app_info(app: &Path) -> Result<AppInfo> {
    let path = app.join("Contents/Info.plist");
    log::debug!("reading application metadata: {}", path.display());
    let mut info: AppInfo =
        plist::from_file(&path).with_context(|| format!("failed to read {}", path.display()))?;
    info.version = info.version.filter(|version| !version.trim().is_empty());
    Ok(info)
}

/// Reads an app bundle's version without launching the application.
pub(crate) fn read_app_version(app: &Path) -> Result<Option<String>> {
    Ok(read_app_info(app)?.version)
}

/// Moves an item to the current user's Trash, like Finder, so that the user can restore it.
pub(crate) fn move_to_trash(path: &Path) -> Result<()> {
    use objc2_foundation::{NSFileManager, NSURL};

    let path = path.to_str().context("path is not valid UTF-8")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| anyhow::anyhow!("{}", error.localizedDescription()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_os_version_is_numeric() {
        let version = os_version();
        let parts: Vec<_> = version.split('.').collect();

        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| part.parse::<u64>().is_ok()));
        assert_ne!(parts[0], "0");
    }

    #[test]
    fn nonexistent_application_is_not_running() {
        let bundle_id = format!("ai.coreinfra.wizard.test.{}", uuid::Uuid::new_v4());

        assert!(!app_is_running(&bundle_id));
        assert!(
            app_instances(&bundle_id)
                .expect("application identities")
                .is_empty()
        );
    }
}
