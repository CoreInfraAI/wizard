//! Only compiled into the isolated native CI fixture, never into release builds.
//! It uses the real updater/installer/restart with a separate app identity and no proxy service.
use super::{ActivityGate, NativeBackend, UpdateState, restart_environment, start_backend};
use crate::revision_signal::RevisionSignal;
use alloc::sync::Arc;
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io::Write as _, path::Path};
use tauri::Manager as _;

fn report(path: &Path, event: &Value) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{event}")?;
    file.sync_all()?;
    Ok(())
}

pub fn run(context: tauri::Context<tauri::Wry>) -> Result<()> {
    ensure!(
        context.config().identifier == "ai.coreinfra.wizard.updater-fixture",
        "Fixture requires its isolated application identity"
    );
    let path = std::env::args_os()
        .skip_while(|arg| arg != "--updater-e2e-report")
        .nth(1)
        .map(std::path::PathBuf::from)
        .context("Missing fixture report path")?;
    wizard_core::hub::install_crypto_provider()?;
    let app = tauri::Builder::default()
        .manage(restart_environment())
        .manage(ActivityGate::default())
        .manage(Arc::new(RevisionSignal::new(UpdateState::Checking)))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            let version = app.package_info().version.to_string();
            report(&path, &json!({"event":"started", "version":version, "pid":std::process::id(), "executable":std::env::current_exe()?, "args":std::env::args().skip(1).collect::<Vec<_>>()}))?;
            let observe_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = observe_app.state::<Arc<RevisionSignal<UpdateState>>>();
                let mut revision = None;
                while let Ok(next) = state.wait(revision).await {
                    revision = Some(next.revision);
                    let done = matches!(next.state, UpdateState::UpToDate);
                    if let Err(error) = report(&path, &json!({"event":"state", "version":version, "state":next.state})) {
                        eprintln!("fixture report failed: {error:#}");
                        observe_app.exit(2);
                        return;
                    }
                    if done { observe_app.exit(0); return; }
                }
            });
            start_backend(NativeBackend { app: app.handle().clone(), isolated_fixture: true }, false)?;
            Ok(())
        })
        .build(context)?;
    app.run(|_, event| {
        if let tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
    Ok(())
}
