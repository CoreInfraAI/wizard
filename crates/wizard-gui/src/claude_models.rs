//! Background model checks do not delay local agent discovery or change profiles.

use crate::{agents::AgentRevisionState, revision_signal::RevisionSignal};
use core::time::Duration;
use tauri::Manager as _;
use wizard_core::agents::claude_desktop::ModelCatalog;

pub(crate) type CatalogState = RevisionSignal<Option<ModelCatalog>>;

pub(crate) fn start_background_checks(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let catalog = app.state::<CatalogState>();
        let agents = app.state::<RevisionSignal<AgentRevisionState>>();
        let mut revision = Some(agents.current().revision);
        let mut timer = tokio::time::interval(Duration::from_mins(5));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {},
                snapshot = agents.wait(revision) => {
                    let Ok(snapshot) = snapshot else { break };
                    revision = Some(snapshot.revision);
                }
            }
            let checked_revision = agents.current().revision;
            match ModelCatalog::fetch_current().await {
                Ok(next) => {
                    if catalog
                        .update(|current| (current != &next).then_some(next))
                        .is_some()
                        && let Some(published) = agents.update(|_| Some(AgentRevisionState))
                        && published.revision == checked_revision.wrapping_add(1)
                    {
                        // Consume our own notification, but retain concurrent profile changes.
                        revision = Some(published.revision);
                    }
                }
                Err(error) => log::warn!("Claude Desktop model check failed: {error:#}"),
            }
        }
    });
}
