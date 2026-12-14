//! Apply Hub model metadata in the background without closing the agent.

use crate::{agents::AgentRevisionState, revision_signal::RevisionSignal};
use core::time::Duration;
use tauri::Manager as _;
use wizard_core::agents::claude_desktop::{self, ModelCatalog};

async fn synchronize(app: &tauri::AppHandle) -> anyhow::Result<bool> {
    let Some(catalog) = ModelCatalog::fetch_current().await? else {
        return Ok(false);
    };
    let activity = crate::updater::activity(app).await;
    tauri::async_runtime::spawn_blocking(move || {
        let _activity = activity;
        catalog.apply_current()
    })
    .await?
}

pub(crate) fn start_background_checks(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let agents = app.state::<RevisionSignal<AgentRevisionState>>();
        let mut revision = Some(agents.current().revision);
        let mut restart_required = None;
        let mut catalog_timer = tokio::time::interval(Duration::from_mins(5));
        let mut status_timer = tokio::time::interval(Duration::from_secs(2));
        catalog_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        status_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let sync = tokio::select! {
                _ = catalog_timer.tick() => true,
                _ = status_timer.tick() => false,
                snapshot = agents.wait(revision) => {
                    let Ok(snapshot) = snapshot else { break };
                    revision = Some(snapshot.revision);
                    true
                }
            };
            let checked_revision = agents.current().revision;
            let mut changed = false;
            if sync {
                match synchronize(&app).await {
                    Ok(applied) => changed = applied,
                    Err(error) => {
                        log::warn!("Claude Desktop automatic model update failed: {error:#}");
                    }
                }
            }
            match tauri::async_runtime::spawn_blocking(claude_desktop::restart_required).await {
                Ok(Ok(next)) => {
                    changed |= restart_required != Some(next);
                    restart_required = Some(next);
                }
                result => log::warn!("Claude Desktop restart status unavailable: {result:?}"),
            }
            if changed
                && let Some(published) = agents.update(|_| Some(AgentRevisionState))
                && published.revision == checked_revision.wrapping_add(1)
            {
                // Consume our own notification, but retain concurrent profile changes.
                revision = Some(published.revision);
            }
        }
    });
}
