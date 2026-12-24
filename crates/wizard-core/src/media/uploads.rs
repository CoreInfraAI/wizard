//! Temporary files on `CoreInfra` Hub, for inputs that providers take only as links.
use super::{
    MAX_RESPONSE_BYTES, MISSING_KEY, MediaHub, MediaKey, REQUEST_CANCELLED, UNREACHABLE,
    hub_status, read_json_response, read_media_file,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use core::time::Duration;
use reqwest::Url;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const TMP_FILES: &str = "/v1/tmp-files";
/// The Hub's limit for one file.
pub(super) const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FileUpload {
    /// File in the media folder (Downloads/CoreInfra Media): absolute path or relative to that
    /// folder. Up to 50 MiB.
    path: String,
}

impl MediaHub {
    /// The returned `url` works only in requests to this Hub with a key of the same user.
    pub(super) async fn file_upload(
        &self,
        input: FileUpload,
        key: Option<&MediaKey>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Value> {
        let key = key.context(MISSING_KEY)?;
        let dir = self
            .output_dir()
            .context("Downloads directory unavailable")?
            .to_owned();
        let read = tokio::task::spawn_blocking(move || {
            read_media_file(
                &input.path,
                &dir,
                &std::fs::canonicalize(&dir),
                MAX_UPLOAD_BYTES,
                "Media file",
                "Media file is too large: at most 50 MiB",
                "the URL field of the media tool",
            )
        });
        // A system file permission prompt can outlast the MCP connection.
        let bytes = tokio::time::timeout(Duration::from_secs(60), read)
            .await
            .context("Reading the file timed out. Check Wizard’s access to Downloads.")?
            .context("File reading task failed")??;
        ensure!(!cancelled(), "{REQUEST_CANCELLED}");
        let response = self
            .client
            .post(self.origin.join(TMP_FILES)?)
            .bearer_auth(&key.token)
            .timeout(Duration::from_secs(150))
            .body(bytes)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    anyhow!("The file upload timed out")
                } else {
                    anyhow!("{UNREACHABLE}")
                }
            })?;
        if let Err(error) = hub_status(&response) {
            return Err(error.context(match response.status().as_u16() {
                400 => "Hub rejected the file. Check that the Hub balance is positive",
                404 | 405 => "This Hub does not accept file uploads yet. Pass a public HTTPS URL",
                413 => "The file is larger than Hub accepts",
                415 => "Hub accepts PNG, JPEG, GIF, WebP, AVIF, MP4, WebM, MP3, M4A, AAC, Ogg, WAV, FLAC and PDF files",
                429 => "The Hub storage for temporary files is full. Files expire in an hour",
                _ => "Could not upload the file",
            }));
        }
        let file = read_json_response(response, MAX_RESPONSE_BYTES).await?;
        let url = file["url"]
            .as_str()
            .filter(|url| {
                Url::parse(url).is_ok_and(|url| {
                    url.origin() == self.origin.origin() && url.path().starts_with(TMP_FILES)
                })
            })
            .context("Hub returned no usable file URL")?;
        Ok(json!({"url": url}))
    }
}
