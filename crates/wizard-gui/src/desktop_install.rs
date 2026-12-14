//! GUI ownership of desktop application installation and UI-independent daily checks.

use crate::{
    agents::AgentRevisionState,
    hub_tokens,
    revision_signal::{RevisionSignal, RevisionSnapshot},
    settings,
};
use alloc::{boxed::Box, sync::Arc};
use core::time::Duration;
use serde::Serialize;
use std::{
    sync::{Mutex, PoisonError},
    time::Instant,
};
use tauri::Manager as _;
use tokio::sync::oneshot;
use wizard_core::agents::{
    codex,
    desktop_install::{self as installer, DesktopApp, SavedDownload},
};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Check,
    Download,
    Install,
}

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum State {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        path: Option<String>,
        notes: Vec<String>,
        confirmation: Option<String>,
        saved: Option<SavedDownload>,
    },
    /// `total` is 0 until known.
    Downloading {
        received: u64,
        total: u64,
        /// The connection failed; the download continues after a delay.
        reconnecting: bool,
    },
    ReadyToInstall {
        version: String,
        path: Option<String>,
        notes: Vec<String>,
        confirmation: Option<String>,
    },
    Installing {
        /// The user agreed to close the running applications, which open again afterwards.
        close: bool,
    },
    Installed {
        version: String,
        notices: Vec<String>,
    },
    Unsupported {
        message: String,
    },
    Failed {
        operation: Operation,
        message: String,
        /// A retried installation still needs this confirmation.
        confirmation: Option<String>,
    },
}

enum Package {
    Available(Box<installer::Release>),
    Downloaded(Arc<installer::DownloadedRelease>),
}

const CHECK_INTERVAL: Duration = Duration::from_hours(24);
const FAILED_CHECK_INTERVAL: Duration = Duration::from_mins(5);

#[derive(Default)]
struct Session {
    package: Option<Package>,
    next_check: Option<Instant>,
}

pub(crate) struct InstallManager {
    desktop: DesktopApp,
    signal: RevisionSignal<State>,
    session: Arc<tokio::sync::Mutex<Session>>,
    /// Cancels the running transfer; the command then discards its archive.
    cancel: Mutex<Option<oneshot::Sender<()>>>,
    unsupported: bool,
}

impl InstallManager {
    fn new(desktop: DesktopApp) -> Self {
        let reason = desktop.unsupported_reason();
        Self {
            desktop,
            unsupported: reason.is_some(),
            signal: RevisionSignal::new(
                reason.map_or(State::Idle, |message| State::Unsupported { message }),
            ),
            session: Arc::new(tokio::sync::Mutex::new(Session::default())),
            cancel: Mutex::new(None),
        }
    }
}

/// One installer per application; operations of different applications run independently.
pub(crate) struct InstallManagers {
    claude: Arc<InstallManager>,
    chatgpt: Arc<InstallManager>,
}

impl Default for InstallManagers {
    fn default() -> Self {
        Self {
            claude: Arc::new(InstallManager::new(DesktopApp::Claude)),
            chatgpt: Arc::new(InstallManager::new(DesktopApp::ChatGpt)),
        }
    }
}

impl InstallManagers {
    fn get(&self, desktop: DesktopApp) -> &Arc<InstallManager> {
        match desktop {
            DesktopApp::Claude => &self.claude,
            DesktopApp::ChatGpt => &self.chatgpt,
        }
    }
}

/// UI state of an available release, possibly partly downloaded.
fn available_state(
    release: &installer::Release,
    notes: Vec<String>,
    saved: Option<SavedDownload>,
) -> State {
    State::Available {
        version: release.display_version.clone(),
        path: release.path(),
        notes,
        confirmation: release.confirmation(),
        saved,
    }
}

/// UI state of a downloaded release.
fn ready_state(release: &installer::Release, notes: Vec<String>) -> State {
    State::ReadyToInstall {
        version: release.display_version.clone(),
        path: release.path(),
        notes,
        confirmation: release.confirmation(),
    }
}

/// What earlier downloads saved toward `release`; downloads of other releases are deleted.
/// The cache only saves time, so its failures never fail an operation.
async fn saved_download(
    desktop: DesktopApp,
    release: Option<&installer::Release>,
) -> Option<SavedDownload> {
    let release = release.cloned();
    let saved = tauri::async_runtime::spawn_blocking(move || {
        installer::saved_download(desktop, release.as_ref())
    })
    .await;
    if let Ok(Ok(saved)) = saved {
        saved
    } else {
        log::warn!("{} saved download could not be read", desktop.product());
        None
    }
}

pub(crate) fn start_background_checks(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let settings = app.state::<RevisionSignal<wizard_settings::Settings>>();
        // The timer covers startup; signing in wakes checks independently of agent tokens.
        let mut revision = Some(settings.current().revision);
        // Only inspect the deadline here; network checks are limited by next_check.
        // This also retries a due check skipped while another operation held the lock.
        let mut timer = tokio::time::interval(Duration::from_mins(5));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                snapshot = settings.wait(revision) => {
                    let Ok(snapshot) = snapshot else { break };
                    revision = Some(snapshot.revision);
                }
            }
            if !settings::get_state(&app).is_ok_and(|settings| !settings.hub_session.is_empty()) {
                continue;
            }
            for desktop in DesktopApp::ALL {
                if start(
                    app.clone(),
                    desktop,
                    Operation::Check,
                    true,
                    InstallOptions::default(),
                )
                .is_err()
                {
                    log::warn!("{} background check could not start", desktop.product());
                }
            }
        }
    });
}

#[tauri::command]
pub(crate) async fn get_desktop_install_state(
    desktop: DesktopApp,
    last_revision: Option<u32>,
    managers: tauri::State<'_, InstallManagers>,
) -> Result<RevisionSnapshot<State>, String> {
    managers
        .get(desktop)
        .signal
        .wait(last_revision)
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub(crate) fn check_desktop_release(
    app: tauri::AppHandle,
    desktop: DesktopApp,
) -> Result<(), String> {
    start(
        app,
        desktop,
        Operation::Check,
        false,
        InstallOptions::default(),
    )
}

#[tauri::command]
pub(crate) fn download_desktop_release(
    app: tauri::AppHandle,
    desktop: DesktopApp,
) -> Result<(), String> {
    start(
        app,
        desktop,
        Operation::Download,
        false,
        InstallOptions::default(),
    )
}

/// Stops the transfer and discards its archive, including a completion racing the click.
#[tauri::command]
pub(crate) async fn cancel_desktop_download(
    desktop: DesktopApp,
    managers: tauri::State<'_, InstallManagers>,
) -> Result<(), String> {
    let manager = managers.get(desktop);
    if !matches!(
        manager.signal.current().state,
        State::Downloading { .. }
            | State::ReadyToInstall { .. }
            | State::Failed {
                operation: Operation::Download,
                ..
            }
    ) {
        return Err("Нет скачивания, которое можно отменить".into());
    }
    let cancel = manager
        .cancel
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(cancel) = cancel {
        cancel.send(()).ok();
    }
    // Wait for the transfer future and its open archive handle to be dropped (Windows too).
    let mut session = manager.session.lock().await;
    let release = match &session.package {
        Some(Package::Available(release)) => release.as_ref().clone(),
        Some(Package::Downloaded(download)) => download.release.clone(),
        None => return Ok(()),
    };
    let discarded =
        tauri::async_runtime::spawn_blocking(move || installer::discard_download(desktop))
            .await
            .map_err(|_| "Не удалось удалить скачанный архив".to_owned())
            .and_then(|result| result.map_err(|error| format!("{error:#}")));
    if let Err(message) = discarded {
        session.package = Some(Package::Available(Box::new(release)));
        manager.signal.notify(State::Failed {
            operation: Operation::Download,
            message: message.clone(),
            confirmation: None,
        });
        return Err(message);
    }
    let notes = release.notes();
    manager
        .signal
        .notify(available_state(&release, notes, None));
    session.package = Some(Package::Available(Box::new(release)));
    Ok(())
}

/// Products that installing the downloaded release would close because they run now. Empty
/// without a downloaded release or while another operation runs.
#[tauri::command]
pub(crate) async fn get_desktop_running_apps(
    desktop: DesktopApp,
    managers: tauri::State<'_, InstallManagers>,
) -> Result<Vec<String>, String> {
    let target = {
        let Ok(session) = managers.get(desktop).session.try_lock() else {
            return Ok(Vec::new());
        };
        match &session.package {
            Some(Package::Downloaded(download)) => download.release.target.clone(),
            _ => return Ok(Vec::new()),
        }
    };
    tauri::async_runtime::spawn_blocking(move || installer::running_apps(&target))
        .await
        .map(|products| products.into_iter().map(str::to_owned).collect())
        .map_err(|_| format!("Не удалось проверить, запущен ли {}", desktop.product()))
}

/// `confirmed` approves the change that the selected release asks to confirm. `close` approves
/// closing the applications that the user was told run now. Onboarding configures a first
/// installation before opening it; other callers retain immediate first launch.
#[tauri::command]
pub(crate) fn install_desktop_release(
    app: tauri::AppHandle,
    desktop: DesktopApp,
    confirmed: bool,
    close: bool,
    open_after_install: Option<bool>,
) -> Result<(), String> {
    start(
        app,
        desktop,
        Operation::Install,
        false,
        InstallOptions {
            confirmed,
            close,
            open_after_install: open_after_install.unwrap_or(true),
        },
    )
    .inspect_err(|message| {
        log::error!(
            "{} installation could not start: {message}",
            desktop.product()
        );
    })
}

#[derive(Clone, Copy, Default)]
struct InstallOptions {
    confirmed: bool,
    close: bool,
    open_after_install: bool,
}

fn start(
    app: tauri::AppHandle,
    desktop: DesktopApp,
    operation: Operation,
    automatic: bool,
    install: InstallOptions,
) -> Result<(), String> {
    let manager = Arc::clone(app.state::<InstallManagers>().get(desktop));
    if manager.unsupported {
        return if automatic {
            Ok(())
        } else {
            Err(desktop.unsupported_reason().unwrap_or_default())
        };
    }
    let name = desktop.name();
    // Claim the operation before spawning; the owned guard keeps the mutex alive.
    let mut session = match Arc::clone(&manager.session).try_lock_owned() {
        Ok(session) => session,
        Err(_) if automatic => return Ok(()),
        Err(_) => return Err(format!("Операция с {name} уже выполняется")),
    };
    if automatic
        && (!settings::get_state(&app).is_ok_and(|settings| !settings.hub_session.is_empty())
            || matches!(session.package, Some(Package::Downloaded(_)))
            || session.next_check.is_some_and(|next| Instant::now() < next))
    {
        return Ok(());
    }

    let mut cancel = None;
    match operation {
        Operation::Check => {
            // Checking again keeps a saved download only if the same release is found.
            session.package = None;
            session.next_check = Some(Instant::now() + CHECK_INTERVAL);
            manager.signal.notify(State::Checking);
        }
        Operation::Download => {
            if !matches!(session.package, Some(Package::Available(_))) {
                return Err("Сначала проверьте доступную версию".into());
            }
            let (sender, receiver) = oneshot::channel();
            *manager
                .cancel
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(sender);
            cancel = Some(receiver);
            manager.signal.notify(State::Downloading {
                received: 0,
                total: 0,
                reconnecting: false,
            });
        }
        Operation::Install => {
            if !matches!(session.package, Some(Package::Downloaded(_))) {
                return Err(format!("Сначала скачайте {name}"));
            }
            manager.signal.notify(State::Installing {
                close: install.close,
            });
        }
    }

    tauri::async_runtime::spawn(async move {
        let _activity = if matches!(operation, Operation::Install) {
            Some(crate::updater::activity(&app).await)
        } else {
            None
        };
        let result = run(&app, &manager, &mut session, operation, install, cancel).await;
        manager
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if matches!(operation, Operation::Install) {
            // A failed replacement may still have changed the installation.
            app.state::<RevisionSignal<AgentRevisionState>>()
                .notify(AgentRevisionState);
        }
        if let Err(message) = result {
            // A rejected archive needs another download; a failed automatic recheck has no
            // selected package and must retry the check, never the obsolete installation.
            let operation = match (operation, &session.package) {
                (Operation::Install, Some(Package::Available(_))) => Operation::Download,
                (Operation::Install, None) => Operation::Check,
                _ => operation,
            };
            if matches!(operation, Operation::Check) {
                // A startup network failure must not hide updates for the next day.
                // Keep a cooldown so rejected credentials cannot cause a retry loop.
                session.next_check = Some(Instant::now() + FAILED_CHECK_INTERVAL);
            }
            match operation {
                Operation::Install => {
                    log::error!("{} installation failed: {message}", desktop.product());
                }
                // Check/download errors can originate in authenticated requests.
                Operation::Check => log::warn!("{} release check failed", desktop.product()),
                Operation::Download => log::warn!("{} download failed", desktop.product()),
            }
            let confirmation = match &session.package {
                Some(Package::Downloaded(download)) if matches!(operation, Operation::Install) => {
                    download.release.confirmation()
                }
                _ => None,
            };
            manager.signal.notify(State::Failed {
                operation,
                message,
                confirmation,
            });
        }
    });
    Ok(())
}

/// What else installation affects, for the user to read before installing.
async fn release_notes(
    app: &tauri::AppHandle,
    release: &installer::Release,
) -> Result<Vec<String>, String> {
    let mut notes = release.notes();
    if release.target.app() == DesktopApp::ChatGpt && release.updates_installation() {
        let settings = settings::get_state(app).map_err(|error| format!("{error:#}"))?;
        let bundled =
            tauri::async_runtime::spawn_blocking(move || codex::uses_bundled_daemon(&settings))
                .await
                .map_err(|_| "Не удалось найти Codex CLI")?;
        if bundled.unwrap_or(false) {
            notes.push(
                "Если фоновая служба Codex запущена, Wizard перезапустит её после установки: она использует Codex из ChatGPT. Это может прервать текущую работу Codex."
                    .to_owned(),
            );
        }
    }
    Ok(notes)
}

/// Rebuilds the plan from the current installation, reusing a matching verified archive. The
/// caller publishes the result only if it will not immediately continue installing it.
async fn check_release(
    app: &tauri::AppHandle,
    desktop: DesktopApp,
    session: &mut Session,
) -> Result<State, String> {
    // A failed check must not leave the obsolete plan available for another install attempt.
    session.package = None;
    let name = desktop.name();
    let settings = settings::get_state(app).map_err(|error| format!("{error:#}"))?;
    let target = tauri::async_runtime::spawn_blocking(move || {
        let last_path = match desktop {
            DesktopApp::Claude => settings.last_paths.claude_desktop,
            DesktopApp::ChatGpt => settings.last_paths.codex_desktop,
        };
        installer::detect_target(desktop, last_path.as_deref())
    })
    .await
    .map_err(|_| format!("Не удалось проверить установленный {name}"))?
    .map_err(|error| format!("{error:#}"))?;

    // Checking and downloading belong to Wizard, never to an agent's API identity.
    let token = hub_tokens::proxy_token(app).await?.value;
    log::info!("Checking {} releases with Wizard token", desktop.product());
    let release = installer::check_release(&token, target)
        .await
        .map_err(|error| format!("{error:#}"))?;
    let Some(release) = release else {
        log::debug!("{} is up to date", desktop.product());
        saved_download(desktop, None).await;
        session.next_check = Some(Instant::now() + CHECK_INTERVAL);
        return Ok(State::UpToDate);
    };
    log::info!(
        "{} {} is available",
        desktop.product(),
        release.display_version
    );
    let notes = release_notes(app, &release).await?;
    let mut saved = saved_download(desktop, Some(&release)).await;
    if saved.is_some_and(|saved| saved.complete()) {
        // A completely saved archive only needs verification, without the network.
        if let Ok(download) = installer::download_release(release.clone(), &token, |_| {}).await {
            log::info!("{} saved archive is ready to install", desktop.product());
            session.package = Some(Package::Downloaded(Arc::new(download)));
            session.next_check = Some(Instant::now() + CHECK_INTERVAL);
            return Ok(ready_state(&release, notes));
        }
        log::warn!("{} saved archive could not be used", desktop.product());
        saved = saved_download(desktop, Some(&release)).await;
    }
    let state = available_state(&release, notes, saved);
    session.package = Some(Package::Available(Box::new(release)));
    session.next_check = Some(Instant::now() + CHECK_INTERVAL);
    Ok(state)
}

async fn run(
    app: &tauri::AppHandle,
    manager: &InstallManager,
    session: &mut Session,
    operation: Operation,
    install: InstallOptions,
    cancel: Option<oneshot::Receiver<()>>,
) -> Result<(), String> {
    let desktop = manager.desktop;
    let name = desktop.name();
    match operation {
        Operation::Check => {
            manager
                .signal
                .notify(check_release(app, desktop, session).await?);
        }
        Operation::Download => {
            let Some(Package::Available(selected)) = session.package.as_ref() else {
                return Err("Сначала проверьте доступную версию".into());
            };
            let release = selected.as_ref().clone();
            let download = async {
                let token = hub_tokens::proxy_token(app)
                    .await
                    .map_err(anyhow::Error::msg)?
                    .value;
                installer::download_release(release.clone(), &token, |progress| {
                    manager.signal.notify(State::Downloading {
                        received: progress.received,
                        total: progress.total,
                        reconnecting: progress.reconnecting,
                    });
                })
                .await
            };
            // Cancellation also interrupts token resolution and reconnect delays.
            let cancel = cancel.unwrap_or_else(|| oneshot::channel().1);
            let result = tokio::select! {
                biased;
                Ok(()) = cancel => None,
                result = download => Some(result),
            };
            let Some(result) = result else {
                log::info!("{} download cancelled", desktop.product());
                // The cancelling command owns cleanup and publishes the next state after
                // this future releases the session lock and the archive file handle.
                return Ok(());
            };
            let download = match result {
                Ok(download) => download,
                Err(error) => {
                    let mut message = format!("{error:#}");
                    if saved_download(desktop, Some(&release)).await.is_some() {
                        message.push_str(
                            ". Скачанная часть сохранена, и скачивание продолжится с того же места",
                        );
                    }
                    return Err(message);
                }
            };
            let state = ready_state(
                &download.release,
                release_notes(app, &download.release).await?,
            );

            session.package = Some(Package::Downloaded(Arc::new(download)));
            manager.signal.notify(state);
        }
        Operation::Install => {
            let mut retried = false;
            let (mut installed, version, target) = loop {
                let Some(Package::Downloaded(download)) = session.package.as_ref() else {
                    return Err(format!("Сначала скачайте {name}"));
                };
                // Retain the cached archive even if the blocking task fails or panics.
                let previous = Arc::clone(download);
                let download = Arc::clone(download);
                let result = tauri::async_runtime::spawn_blocking(move || {
                    installer::install_release(&download, install.confirmed, install.close)
                })
                .await
                .map_err(|error| {
                    let reason = match error {
                        tauri::Error::JoinError(error) if error.is_panic() => "panicked",
                        tauri::Error::JoinError(_) => "was cancelled",
                        _ => "failed",
                    };
                    // A panic payload is arbitrary data, not a safe diagnostic.
                    log::error!("{} installation worker {reason}", desktop.product());
                    format!("Не удалось выполнить установку {name}")
                })?;
                if result.as_ref().is_err_and(installer::target_changed) {
                    let state = check_release(app, desktop, session).await?;
                    // Keep the existing installing UI while recovering from an application
                    // updating itself. Never carry approval over to a different archive or plan.
                    if !retried
                        && let Some(Package::Downloaded(download)) = &session.package
                        && download.same_installation_plan(&previous)
                    {
                        retried = true;
                        continue;
                    }
                    // Already current, a new plan to review, or another change during retry.
                    // Even in the last case, the next click uses the freshly checked target.
                    manager.signal.notify(state);
                    return Ok(());
                }
                let installed = result.map_err(|error| {
                    if installer::archive_rejected(&error) {
                        // Installation deleted the archive: the release must be downloaded again.
                        session.package =
                            Some(Package::Available(Box::new(previous.release.clone())));
                    }
                    format!("{error:#}")
                })?;
                break (
                    installed,
                    previous.release.display_version.clone(),
                    previous.release.target.clone(),
                );
            };
            session.package = None;
            // Count the installation as the day's check, so its notices stay visible.
            session.next_check = Some(Instant::now() + CHECK_INTERVAL);

            if desktop == DesktopApp::ChatGpt {
                // A daemon started from the replaced bundle keeps running the old executable.
                // Report failures as notices: the installation itself has succeeded.
                let app = app.clone();
                let restarted = tauri::async_runtime::spawn_blocking(move || {
                    codex::restart_bundled_daemon(&settings::get_state(&app)?)
                })
                .await;
                match restarted {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        log::error!("Codex daemon restart after ChatGPT installation failed");
                        installed.notices.push(format!(
                            "Не удалось перезапустить фоновую службу Codex: {error:#}"
                        ));
                    }
                    Err(_) => {
                        log::error!("Codex daemon restart worker failed");
                        installed.notices.push(
                            "Не удалось перезапустить фоновую службу Codex; выполните `codex app-server daemon restart` в терминале".to_owned(),
                        );
                    }
                }
            }
            // After the daemon restart, which could otherwise restart a daemon that the new
            // application has just started.
            if install.open_after_install {
                let notice = tauri::async_runtime::spawn_blocking(move || {
                    installer::open_first_install(&target)
                })
                .await
                .unwrap_or_else(|_| {
                    log::error!("{} first launch worker failed", desktop.product());
                    Some(format!(
                        "Не удалось открыть {}. Откройте его вручную.",
                        desktop.product()
                    ))
                });
                installed.notices.extend(notice);
            }
            manager.signal.notify(State::Installed {
                version,
                notices: installed.notices,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc_test;
    use serde_json::json;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    #[test]
    fn ipc_install_snapshots_keep_each_desktops_progress_and_release_separate() {
        let managers = InstallManagers::default();
        managers
            .get(DesktopApp::Claude)
            .signal
            .notify(State::Downloading {
                received: 1024,
                total: 4096,
                reconnecting: true,
            });
        managers
            .get(DesktopApp::ChatGpt)
            .signal
            .notify(State::ReadyToInstall {
                version: "9.9.9".into(),
                path: None,
                notes: vec!["Сохраните текущую работу".into()],
                confirmation: Some("Подтвердить замену".into()),
            });
        let app = mock_builder()
            .manage(managers)
            .invoke_handler(tauri::generate_handler![get_desktop_install_state])
            .build(mock_context(noop_assets()))
            .expect("test app");
        let window = ipc_test::window(&app);
        assert_eq!(
            ipc_test::invoke(
                &window,
                "get_desktop_install_state",
                json!({ "desktop": "claude", "lastRevision": null })
            ),
            Ok(
                json!({ "revision": 1, "status": "downloading", "received": 1024, "total": 4096, "reconnecting": true })
            )
        );
        assert_eq!(
            ipc_test::invoke(
                &window,
                "get_desktop_install_state",
                json!({ "desktop": "chatgpt", "lastRevision": null })
            ),
            Ok(
                json!({ "revision": 1, "status": "ready_to_install", "version": "9.9.9", "path": null,
                "notes": ["Сохраните текущую работу"], "confirmation": "Подтвердить замену" })
            )
        );
        assert!(
            ipc_test::invoke(
                &window,
                "get_desktop_install_state",
                json!({ "desktop": "unknown" })
            )
            .is_err()
        );
    }

    #[test]
    fn ipc_cancellation_cannot_discard_an_installation_in_progress() {
        let managers = InstallManagers::default();
        managers
            .get(DesktopApp::Claude)
            .signal
            .notify(State::Installing { close: true });
        let app = mock_builder()
            .manage(managers)
            .invoke_handler(tauri::generate_handler![
                cancel_desktop_download,
                get_desktop_install_state
            ])
            .build(mock_context(noop_assets()))
            .expect("test app");
        let window = ipc_test::window(&app);
        assert_eq!(
            ipc_test::invoke(
                &window,
                "cancel_desktop_download",
                json!({ "desktop": "claude" })
            ),
            Err(json!("Нет скачивания, которое можно отменить"))
        );
        assert_eq!(
            ipc_test::invoke(
                &window,
                "get_desktop_install_state",
                json!({ "desktop": "claude", "lastRevision": null })
            ),
            Ok(json!({ "revision": 1, "status": "installing", "close": true }))
        );
    }
}
