use crate::revision_signal::{RevisionSignal, RevisionSnapshot};
use alloc::sync::Arc;
use anyhow::{Context as _, Result, anyhow};
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use serde::Serialize;
use std::time::Instant;
use tauri::Manager as _;
use tauri::http::{HeaderValue, header::COOKIE};
#[cfg(target_os = "linux")]
use tauri::utils::config::BundleType;
use tauri_plugin_updater::{Update, UpdaterExt as _};
use wizard_core::hub::{HUB_ORIGIN, Url};

const UPDATE_CHECK_INTERVAL: Duration = Duration::from_hours(1);
const UPDATE_RETRY_INTERVAL: Duration = Duration::from_mins(5);
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const UPDATE_DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(2);

#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum UpdateState {
    Checking,
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    Deferred {
        version: String,
    },
    UpToDate,
    Failed {
        message: String,
        version: Option<String>,
    },
}

mod automatic;
#[cfg(feature = "updater-e2e")]
pub(crate) mod fixture;
#[cfg(target_os = "linux")]
mod linux;

#[derive(Default)]
pub(crate) struct ActivityGate(Arc<tokio::sync::RwLock<()>>);

/// Keep a file/configuration transaction alive until the automatic restart can proceed.
pub(crate) async fn activity(app: &tauri::AppHandle) -> tokio::sync::OwnedRwLockReadGuard<()> {
    Arc::clone(&app.state::<ActivityGate>().0)
        .read_owned()
        .await
}

struct DownloadedUpdate {
    update: Update,
    bytes: Vec<u8>,
}

struct InstalledUpdate {
    _activity: tokio::sync::OwnedRwLockWriteGuard<()>,
    proxy: Option<wizard_proxy_daemon::UpdateGuard>,
}

pub(crate) fn restart_environment() -> tauri::Env {
    let mut environment = tauri::Env::default();
    environment.args_os.retain(|arg| arg != "--minimized");
    environment
}

struct NativeBackend {
    app: tauri::AppHandle,
    #[cfg(feature = "updater-e2e")]
    isolated_fixture: bool,
}

impl NativeBackend {
    fn new(app: tauri::AppHandle) -> Self {
        Self {
            app,
            #[cfg(feature = "updater-e2e")]
            isolated_fixture: false,
        }
    }
}

impl automatic::Backend for NativeBackend {
    type Candidate = Update;
    type Download = DownloadedUpdate;
    type Installed = InstalledUpdate;

    async fn check(&self) -> Result<Option<Update>> {
        find_update(&self.app).await
    }
    fn version(candidate: &Update) -> String {
        candidate.version.clone()
    }
    async fn download(
        &self,
        candidate: Update,
        state: &RevisionSignal<UpdateState>,
    ) -> Result<DownloadedUpdate> {
        download_update(candidate, state).await
    }
    async fn install(&self, download: DownloadedUpdate) -> Result<Option<InstalledUpdate>> {
        let activity = Arc::clone(&self.app.state::<ActivityGate>().0)
            .write_owned()
            .await;
        let manage_proxy = true;
        #[cfg(feature = "updater-e2e")]
        let manage_proxy = manage_proxy && !self.isolated_fixture;
        #[cfg(target_os = "linux")]
        if let Some(bundle @ (BundleType::Deb | BundleType::Rpm)) =
            tauri::utils::platform::bundle_type()
        {
            let proxy = if manage_proxy {
                Some(wizard_proxy_daemon::guard_package_update().await)
            } else {
                None
            };
            let installed = if bundle == BundleType::Deb {
                linux::install_deb(&download.bytes).await?
            } else {
                linux::install_rpm(&download.bytes).await?
            };
            if !installed {
                return Ok(None);
            }
            return Ok(Some(InstalledUpdate {
                _activity: activity,
                proxy,
            }));
        }
        install_downloaded_update(download, activity, manage_proxy)
            .await
            .map(Some)
    }
    fn restart(&self, _installed: InstalledUpdate) -> Result<()> {
        // Both lifecycle guards remain held until exit, including on Windows where
        // the native installer exits the old process and relaunches the new one.
        log::info!("application update installed; restarting");
        self.app.restart();
    }
}

/// The updater's configured endpoints, tried in order. Hub's endpoint also receives the session
/// and Wizard's usage parameters; the others are fallbacks that receive neither.
struct UpdateSources {
    endpoints: Vec<Endpoint>,
    started_at: Instant,
    /// Kept until Hub answers a check, so a failed first check reports it again.
    first_run: AtomicBool,
}

struct Endpoint {
    url: Url,
    hub: bool,
}

impl UpdateSources {
    fn from_config(app: &tauri::AppHandle, first_run: bool) -> Result<Self> {
        let config = app
            .config()
            .plugins
            .0
            .get("updater")
            .cloned()
            .context("updater is not configured")?;
        let config: tauri_plugin_updater::Config =
            serde_json::from_value(config).context("invalid updater configuration")?;
        let hub_origin = Url::parse(HUB_ORIGIN)?.origin();
        let endpoints = config
            .endpoints
            .into_iter()
            .map(|url| Endpoint {
                hub: url.origin() == hub_origin,
                url,
            })
            .collect();
        Ok(Self {
            endpoints,
            started_at: Instant::now(),
            first_run: AtomicBool::new(first_run),
        })
    }
}

pub(crate) fn start(app: tauri::AppHandle, first_run: bool) -> Result<()> {
    start_backend(NativeBackend::new(app), first_run)
}

fn start_backend(backend: NativeBackend, first_run: bool) -> Result<()> {
    let sources = UpdateSources::from_config(&backend.app, first_run)?;
    let disabled = sources.endpoints.is_empty();
    backend.app.manage(sources);
    backend.app.manage(automatic::Coordinator::default());
    if disabled {
        log::info!("application updates disabled: no endpoints configured");
        backend
            .app
            .state::<Arc<RevisionSignal<UpdateState>>>()
            .notify(UpdateState::UpToDate);
        return Ok(());
    }
    tauri::async_runtime::spawn(async move {
        loop {
            run_cycle(&backend, automatic::Trigger::Timer).await;
            let failed = matches!(
                backend
                    .app
                    .state::<Arc<RevisionSignal<UpdateState>>>()
                    .current()
                    .state,
                UpdateState::Failed { .. }
            );
            let interval = if failed {
                UPDATE_RETRY_INTERVAL
            } else {
                UPDATE_CHECK_INTERVAL
            };
            #[cfg(feature = "updater-e2e")]
            let interval = if backend.isolated_fixture {
                Duration::from_millis(250)
            } else {
                interval
            };
            tokio::time::sleep(interval).await;
        }
    });
    Ok(())
}

async fn run_cycle(backend: &NativeBackend, trigger: automatic::Trigger) {
    let state = backend.app.state::<Arc<RevisionSignal<UpdateState>>>();
    backend
        .app
        .state::<automatic::Coordinator>()
        .run(backend, &state, trigger)
        .await;
}

#[tauri::command]
pub(crate) async fn get_update_state(
    last_revision: Option<u32>,
    state: tauri::State<'_, Arc<RevisionSignal<UpdateState>>>,
) -> Result<RevisionSnapshot<UpdateState>, String> {
    state
        .wait(last_revision)
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub(crate) fn retry_update_check(app: tauri::AppHandle) {
    if !matches!(
        app.state::<Arc<RevisionSignal<UpdateState>>>()
            .current()
            .state,
        UpdateState::Failed { .. } | UpdateState::Deferred { .. }
    ) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        run_cycle(&NativeBackend::new(app), automatic::Trigger::Retry).await;
    });
}

async fn download_update(
    mut update: Update,
    state: &RevisionSignal<UpdateState>,
) -> Result<DownloadedUpdate> {
    update.timeout = Some(UPDATE_DOWNLOAD_TIMEOUT);
    log::info!("downloading application update {}", update.version);
    let mut received = 0;
    let bytes = update
        .download(
            |chunk, total| {
                received += chunk as u64;
                state.notify(UpdateState::Downloading {
                    version: update.version.clone(),
                    received,
                    total,
                });
            },
            || {},
        )
        .await
        .context("Не удалось скачать и проверить обновление")?;
    Ok(DownloadedUpdate { update, bytes })
}

async fn install_downloaded_update(
    download: DownloadedUpdate,
    activity: tokio::sync::OwnedRwLockWriteGuard<()>,
    manage_proxy: bool,
) -> Result<InstalledUpdate> {
    let DownloadedUpdate { update, bytes } = download;
    // The isolated native CI fixture has no proxy service. Production always manages it.
    let proxy = if manage_proxy {
        Some(
            wizard_proxy_daemon::prepare_update()
                .await
                .context("Не удалось подготовить прокси к обновлению; установка отменена")?,
        )
    } else {
        None
    };
    let installed = InstalledUpdate {
        _activity: activity,
        proxy,
    };
    let (installed, installation) = tauri::async_runtime::spawn_blocking(move || {
        let installation =
            std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| update.install(bytes)))
                .map_err(|_| anyhow!("Задача установки обновления завершилась с panic"))
                .and_then(|result| result.context("Не удалось установить обновление"));
        (installed, installation)
    })
    .await
    .context("Не удалось выполнить задачу установки обновления")?;
    if let Err(error) = installation {
        if let Some(proxy) = installed.proxy
            && let Err(recovery) = proxy.restore_after_failure().await
        {
            return Err(error.context(format!(
                "Также не удалось восстановить сервис прокси: {recovery}"
            )));
        }
        return Err(error);
    }
    Ok(installed)
}

async fn find_update(app: &tauri::AppHandle) -> Result<Option<Update>> {
    let sources = app.state::<UpdateSources>();
    // An empty endpoint list explicitly disables updates for local test bundles.
    if sources.endpoints.is_empty() {
        return Ok(None);
    }
    let mut last_error = None;
    for endpoint in &sources.endpoints {
        let result = if endpoint.hub {
            check_via_hub(app, &sources, endpoint.url.clone()).await
        } else {
            check(app, endpoint.url.clone(), None).await
        };
        match result {
            Ok(update) => return Ok(update),
            Err(error) => {
                log::warn!(
                    "update check via {} failed: {error:#}",
                    endpoint.url.host_str().unwrap_or_default()
                );
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("no update endpoints configured")))
        .context("Не удалось проверить обновления")
}

async fn check_via_hub(
    app: &tauri::AppHandle,
    sources: &UpdateSources,
    endpoint: Url,
) -> Result<Option<Update>> {
    let settings = crate::settings::get_state(app)?;
    let endpoint = with_usage(
        endpoint,
        &settings.install_id,
        sources.started_at.elapsed(),
        sources.first_run.load(Ordering::Relaxed),
    );
    let mut update = check(app, endpoint, session_cookie(&settings.hub_session)?).await?;
    sources.first_run.store(false, Ordering::Relaxed);
    if let Some(update) = &mut update {
        // The bundle downloads from GitHub; the session is only for Hub.
        update.headers.remove(COOKIE);
    }
    Ok(update)
}

fn with_usage(mut endpoint: Url, install_id: &str, uptime: Duration, first_run: bool) -> Url {
    {
        let mut query = endpoint.query_pairs_mut();
        query
            .append_pair("install_id", install_id)
            .append_pair("uptime", &uptime.as_secs().to_string());
        if first_run {
            query.append_pair("first_run", "1");
        }
    }
    endpoint
}

fn session_cookie(session: &str) -> Result<Option<HeaderValue>> {
    if session.is_empty() {
        return Ok(None);
    }
    let mut cookie = HeaderValue::from_str(&format!("session={session}"))
        .map_err(|_| anyhow!("Hub session is not a valid cookie value"))?;
    cookie.set_sensitive(true);
    Ok(Some(cookie))
}

async fn check(
    app: &tauri::AppHandle,
    endpoint: Url,
    session: Option<HeaderValue>,
) -> Result<Option<Update>> {
    let mut builder = app
        .updater_builder()
        // Client-level, so it also covers proxy CONNECT and the download.
        .configure_client(|client| client.user_agent(wizard_proxy::user_agent()))
        .timeout(UPDATE_CHECK_TIMEOUT)
        .endpoints(vec![endpoint])
        .context("Не удалось подготовить проверку обновлений")?;
    if let Some(session) = session {
        builder = builder
            .header(COOKIE, session)
            .context("Не удалось подготовить проверку обновлений")?;
    }
    let updater = builder
        .build()
        .context("Не удалось подготовить проверку обновлений")?;
    Ok(updater.check().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc_test;
    use serde_json::json;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    #[tokio::test]
    async fn installation_waits_for_active_work_and_blocks_new_work_until_restart() {
        let gate = ActivityGate::default();
        let activity = Arc::clone(&gate.0).read_owned().await;
        let installation = Arc::clone(&gate.0).write_owned();
        tokio::pin!(installation);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut installation)
                .await
                .is_err()
        );
        // A queued installation must also prevent new work from overtaking it.
        assert!(gate.0.try_read().is_err());
        drop(activity);
        let installed = tokio::time::timeout(Duration::from_secs(1), installation)
            .await
            .expect("installation can proceed");
        assert!(gate.0.try_read().is_err());
        drop(installed);
        assert!(gate.0.try_read().is_ok());
    }

    #[test]
    fn ipc_observation_waits_for_an_automatic_installation() {
        let signal = Arc::new(RevisionSignal::new(UpdateState::Checking));
        let app = mock_builder()
            .manage(Arc::clone(&signal))
            .invoke_handler(tauri::generate_handler![get_update_state])
            .build(mock_context(noop_assets()))
            .expect("test app");
        let window = ipc_test::window(&app);
        let next = Arc::clone(&signal);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            next.notify(UpdateState::Installing {
                version: "9.9.9".into(),
            });
        });
        assert_eq!(
            ipc_test::invoke(&window, "get_update_state", json!({"lastRevision":0})),
            Ok(json!({"revision":1,"status":"installing","version":"9.9.9"}))
        );
    }

    #[test]
    fn hub_endpoint_keeps_channel_and_adds_usage() {
        let endpoint = Url::parse("https://hub.coreinfra.ai/hub/api/wizard/release?channel=dev")
            .expect("valid endpoint");
        let url = with_usage(
            endpoint.clone(),
            "abcdefgh27",
            Duration::from_secs(90),
            true,
        );
        assert_eq!(
            url.as_str(),
            "https://hub.coreinfra.ai/hub/api/wizard/release?channel=dev&install_id=abcdefgh27&uptime=90&first_run=1"
        );
        let url = with_usage(endpoint, "abcdefgh27", Duration::from_millis(999), false);
        assert_eq!(
            url.query(),
            Some("channel=dev&install_id=abcdefgh27&uptime=0")
        );
    }
}
