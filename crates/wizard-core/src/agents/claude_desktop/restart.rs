//! A durable receipt for automatic updates, scoped to the profile and old app instances.
use super::{AgentToken, Models, RoutingMode, applied_id, config_library, json, read_profile};
use crate::{
    agents::desktop_install,
    config_files::changes::{FileChange, FileSnapshot},
    prepared_plan::PreparedAgent,
};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
struct Receipt {
    profile_id: String,
    fingerprint: String,
    instances: Vec<String>,
}

fn path(dir: &Path) -> Result<PathBuf> {
    Ok(dir
        .parent()
        .context("Missing Claude Desktop configuration directory")?
        .with_file_name(wizard_settings::paths::IDENTIFIER)
        .join("claude-desktop-model-update.json"))
}

fn fingerprint(token: &AgentToken, profile: &FileSnapshot) -> Result<String> {
    // Neither the key nor credential-bearing profile contents are persisted in the receipt.
    let models = Models::from_value(&json::parse(profile)?["inferenceModels"]);
    Ok(crate::media::fingerprint(&serde_json::to_string(&(
        token, models,
    ))?))
}

fn read(snapshot: &FileSnapshot) -> Result<Vec<Receipt>> {
    snapshot.content().map_or_else(
        || Ok(Vec::new()),
        |content| {
            serde_json::from_str(content)
                .map_err(|_| anyhow::anyhow!("Invalid Claude Desktop update receipt"))
        },
    )
}

pub(super) fn prepare(
    dir: &Path,
    profile_id: &str,
    token: &AgentToken,
    profile: &FileChange,
    instances: Vec<String>,
) -> Result<FileChange> {
    let mut change = FileChange::read(path(dir)?)?;
    let previous = fingerprint(token, profile.before())?;
    let mut receipts = read(change.before())?;
    // Keep the receipt for the still-active configuration until its replacement succeeds.
    // At most the current and pending updates are retained, even across repeated failures.
    receipts.retain(|receipt| receipt.profile_id == profile_id && receipt.fingerprint == previous);
    receipts.push(Receipt {
        profile_id: profile_id.to_owned(),
        fingerprint: fingerprint(token, &profile.after)?,
        instances,
    });
    change.after = FileSnapshot::new(serde_json::to_string(&receipts)?, 0o600);
    Ok(change)
}

pub fn required() -> Result<bool> {
    let _guard = PreparedAgent::ClaudeDesktop.lock()?;
    required_at(&config_library()?, desktop_install::claude_instances)
}

pub(super) fn required_at(
    dir: &Path,
    instances: impl FnOnce() -> Result<Vec<String>>,
) -> Result<bool> {
    let snapshot = FileSnapshot::read(&path(dir)?)?;
    let receipts = read(&snapshot)?;
    if receipts.iter().all(|receipt| receipt.instances.is_empty()) {
        return Ok(false);
    }
    let meta = json::read(&dir.join("_meta.json"))?;
    let Some(id) = applied_id(&meta)? else {
        return Ok(false);
    };
    let (mode, token, _) = read_profile(dir)?;
    let Some(token) = token.filter(|_| mode == RoutingMode::Hub) else {
        return Ok(false);
    };
    let profile = FileSnapshot::read(&dir.join(format!("{id}.json")))?;
    let fingerprint = fingerprint(&token, &profile)?;
    let Some(receipt) = receipts
        .iter()
        .find(|receipt| receipt.profile_id == id && receipt.fingerprint == fingerprint)
    else {
        return Ok(false);
    };
    if receipt.instances.is_empty() {
        return Ok(false);
    }
    match instances() {
        Ok(current) => Ok(receipt.instances.iter().any(|old| current.contains(old))),
        Err(error) => {
            // Unavailable process information does not establish that the agent restarted.
            log::warn!("Claude Desktop restart check failed: {error:#}");
            Ok(true)
        }
    }
}
