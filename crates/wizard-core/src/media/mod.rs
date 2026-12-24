//! Stateless media tools. Video job references are carried by the caller and contain no
//! credential. Outputs are saved to Wizard's own media folder, and the only files Wizard reads
//! for a caller are media inputs inside that folder.
mod audio;
pub mod background;
mod images;
pub mod install;
pub mod keys;
mod references;
pub mod server;
pub mod stdio;
mod uploads;

use alloc::collections::BTreeMap;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use core::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use references::VideoReference;
use reqwest::{Client, RequestBuilder, Response, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::io::AsyncWriteExt as _;

pub const ADDRESS: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 33789);
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
/// Decoded input bytes in one request. 24 MiB become 32 MiB of base64, Wizard's request cap.
const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const URL: &str = "http://127.0.0.1:33789/mcp";
const OPENROUTER: &str = "/openrouter/api/v1/videos";
const FAL: &str = "/fal/api";
const OUTPUT_DIR: &str = "CoreInfra Media";
/// Responses read into memory: catalogs, job states and transcripts.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[must_use]
pub fn fingerprint(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Provider {
    OpenRouter,
    Fal,
}

#[derive(Serialize)]
struct Model {
    id: String,
    provider: Provider,
    name: Option<String>,
    video_reference: VideoReference,
    min_rub_per_second: Option<f64>,
    max_rub_per_second: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    model: String,
    /// Video description, when the selected model requires one.
    prompt: Option<String>,
    /// First-frame image in the media folder (Downloads/CoreInfra Media): absolute path or
    /// relative to that folder. PNG, JPEG, WebP or GIF.
    image_path: Option<String>,
    /// URL of a first-frame image the provider can fetch. Supply only one first frame or video.
    image_url: Option<String>,
    /// Local MP4 (up to 24 MiB) for Gemini Omni only. Use an absolute path inside
    /// Downloads/CoreInfra Media or a path relative to it. For generated clips prefer `video_job`.
    video_path: Option<String>,
    /// Public HTTPS video URL the provider can fetch, or a url from `file_upload`.
    /// Omit `fields.input_references`.
    video_url: Option<String>,
    /// Reuse a completed `OpenRouter` video. Copy the original `job` from `video_result`,
    /// even if the new model differs. Wizard passes its temporary link privately.
    video_job: Option<Job>,
    /// Output of `video_job` to use, counting from zero. Defaults to the first output.
    video_index: Option<u32>,
    /// Extra top-level fields of the provider's JSON body, including model-specific edit options.
    fields: Option<Map<String, Value>>,
    /// Alternative for clients that require fixed object schemas. A JSON object string.
    fields_json: Option<String>,
}

enum VideoInput {
    FirstFrame(VideoSource),
    Reference(VideoSource),
}

enum VideoSource {
    Path(String),
    Url(String),
}

impl Create {
    async fn prepare(
        self,
        hub: &MediaHub,
        model: &Model,
        key: &MediaKey,
    ) -> Result<(Option<VideoInput>, Map<String, Value>)> {
        // fal also accepts image_url directly in its request body.
        let mut body = extra_fields(
            self.fields,
            self.fields_json,
            &[
                "model",
                "prompt",
                "image_path",
                "video_path",
                "video_url",
                "video_job",
                "video_index",
            ],
        )?;
        if model.provider == Provider::OpenRouter {
            ensure!(
                !body.contains_key("audio"),
                "No job was submitted. OpenRouter video does not support fields.audio. Use fields.generate_audio with a boolean value."
            );
            ensure!(
                !body.contains_key("image_url"),
                "Use the image_url argument or fields.frame_images for OpenRouter"
            );
            // Hub would drop this fal field and bill a job without the last frame.
            ensure!(
                !body.contains_key("end_image_url"),
                "fields.end_image_url is a fal field, and video_models lists this model with the openrouter provider. Pass both frames in fields.frame_images, one with frame_type first_frame and one with last_frame, and omit image_path and image_url"
            );
        }
        ensure!(
            self.video_index.is_none() || self.video_job.is_some(),
            "video_index requires video_job"
        );
        let check_reference = || {
            ensure!(
                !body.contains_key("input_references"),
                "Use only one of video_path, video_url, video_job or fields.input_references"
            );
            model.check_reference_options(&body)
        };
        let input = match (
            self.image_path,
            self.image_url,
            self.video_path,
            self.video_url,
            self.video_job,
        ) {
            (Some(path), None, None, None, None) => {
                Some(VideoInput::FirstFrame(VideoSource::Path(path)))
            }
            (None, Some(url), None, None, None) => {
                Some(VideoInput::FirstFrame(VideoSource::Url(url)))
            }
            (None, None, Some(path), None, None) => {
                check_reference()?;
                model.video_reference.check_local()?;
                Some(VideoInput::Reference(VideoSource::Path(path)))
            }
            (None, None, None, Some(url), None) => {
                check_reference()?;
                references::check_video_url(&url)?;
                Some(VideoInput::Reference(VideoSource::Url(url)))
            }
            (None, None, None, None, Some(job)) => {
                check_reference()?;
                let url = hub
                    .reference_url(&job, self.video_index.unwrap_or_default(), key, &model.id)
                    .await
                    .context("No job was submitted. Could not prepare video_job")?;
                Some(VideoInput::Reference(VideoSource::Url(url)))
            }
            (None, None, None, None, None) => None,
            _ => bail!(
                "Use at most one of image_path, image_url, video_path, video_url or video_job"
            ),
        };
        if !matches!(input, Some(VideoInput::Reference(_))) {
            model.check_reference_fields(&body, input.is_some())?;
        }
        ensure!(
            self.prompt.as_ref().is_some_and(|p| !p.trim().is_empty())
                || input.is_some()
                || !body.is_empty(),
            "Provide a prompt or model-specific inputs"
        );
        if let Some(prompt) = self.prompt {
            body.insert("prompt".into(), prompt.into());
        }
        if model.provider == Provider::OpenRouter {
            body.insert("model".into(), self.model.into());
        }
        Ok((input, body))
    }
}

impl VideoInput {
    fn attach(
        self,
        provider: Provider,
        dir: Option<&Path>,
        body: &mut Map<String, Value>,
    ) -> Result<()> {
        let read = |path: &str, label: &str, url_argument: &str| {
            let dir = dir.context("Downloads directory unavailable")?;
            read_media_file(
                path,
                dir,
                &std::fs::canonicalize(dir),
                MAX_INPUT_BYTES,
                label,
                &format!(
                    "{label} is too large: at most 24 MiB. Pass it to file_upload and use the returned url in {url_argument}"
                ),
                url_argument,
            )
        };
        match self {
            Self::FirstFrame(source) => {
                let field = match provider {
                    Provider::Fal => "image_url",
                    Provider::OpenRouter => "frame_images",
                };
                ensure!(
                    !body.contains_key(field),
                    "Use only one of image_path, image_url or fields.{field}"
                );
                let url = match source {
                    VideoSource::Url(url) => media_url(url, "image_url")?,
                    VideoSource::Path(path) => {
                        images::data_url(&read(&path, "Video frame image", "image_url")?)
                            .with_context(|| format!("{}: {path}", images::NOT_AN_IMAGE))?
                    }
                };
                let value = match provider {
                    Provider::Fal => url.into(),
                    Provider::OpenRouter => {
                        let mut frame = media_reference("image_url", url);
                        frame["frame_type"] = "first_frame".into();
                        Value::Array(vec![frame])
                    }
                };
                body.insert(field.into(), value);
            }
            Self::Reference(source) => {
                let url = match source {
                    VideoSource::Url(url) => url,
                    VideoSource::Path(path) => {
                        let bytes = read(&path, "Video reference", "video_url")?;
                        ensure!(
                            is_mp4(&bytes),
                            "Video reference must be an MP4 file: {path}"
                        );
                        let mut url = String::from("data:video/mp4;base64,");
                        STANDARD.encode_string(bytes, &mut url);
                        url
                    }
                };
                let reference = media_reference("video_url", url);
                body.insert("input_references".into(), Value::Array(vec![reference]));
            }
        }
        Ok(())
    }
}

/// Move the URL into the `OpenRouter` reference without copying large data URIs.
fn media_reference(kind: &str, url: String) -> Value {
    let mut reference = json!({"type": kind});
    reference[kind]["url"] = url.into();
    reference
}

/// Signed URLs can depend on the exact spelling, so return the original string.
fn media_url(value: String, field: &str) -> Result<String> {
    parse_media_url(&value, field)?;
    Ok(value)
}

fn parse_media_url(value: &str, field: &str) -> Result<Url> {
    let url = Url::parse(value).ok().filter(|url| {
        value.split_once("://").is_some_and(|(scheme, rest)| {
            (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                && !rest.starts_with('/')
                && !rest.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\')
        }) && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    });
    url.with_context(|| format!("{field} must be an HTTP(S) URL without a username or password"))
}

/// Check the MP4 file type box, including compatible brands. Other formats such as
/// AVIF and M4A also start with an `ftyp` box; they are told apart by the major brand only,
/// because real videos (Apple M4V) list audio brands as compatible.
fn is_mp4(bytes: &[u8]) -> bool {
    let Some((size, rest)) = bytes.split_first_chunk::<4>() else {
        return false;
    };
    let size = u32::from_be_bytes(*size) as usize;
    if !rest.starts_with(b"ftyp") || size < 16 || size > bytes.len() {
        return false;
    }
    // Major brand, four bytes of minor version, then compatible brands.
    let ([major, _, compatible @ ..], []) = bytes[8..size].as_chunks::<4>() else {
        return false;
    };
    !matches!(major, b"avif" | b"avis" | b"M4A " | b"M4B ")
        && core::iter::once(major).chain(compatible).any(|brand| {
            matches!(
                brand,
                b"isom"
                    | [b'i', b's', b'o', b'2'..=b'9']
                    | b"mp41"
                    | b"mp42"
                    | b"avc1"
                    | b"M4V "
                    | b"dash"
            )
        })
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Job {
    provider: Provider,
    model: String,
    id: String,
    pub key_id: String,
}

const MISSING_KEY: &str = "В активной конфигурации агента нет ключа CoreInfra. Проверьте настройки подключения агента в Wizard";

/// Merge `fields` or `fields_json` into a body after rejecting keys owned by named arguments
/// or nested wrapper fields.
fn extra_fields(
    fields: Option<Map<String, Value>>,
    fields_json: Option<String>,
    named: &[&str],
) -> Result<Map<String, Value>> {
    let body = match (fields, fields_json) {
        (Some(_), Some(_)) => bail!("Use either fields or fields_json"),
        (Some(fields), None) => fields,
        (None, Some(text)) => serde_json::from_str(&text)
            .map_err(|_| anyhow!("fields_json must encode a JSON object"))?,
        (None, None) => Map::new(),
    };
    if let Some(key) = named.iter().find(|key| body.contains_key(**key)) {
        bail!("Put {key} in the named tool argument, not in fields");
    }
    ensure!(
        !body.contains_key("fields") && !body.contains_key("fields_json"),
        "Put model options directly in fields or fields_json, not in a nested fields or fields_json"
    );
    Ok(body)
}

/// Cached for one agent. Never serialized or logged.
pub struct MediaKey {
    pub token: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetResult {
    /// Copy the entire job object returned by `video_create`.
    job: Job,
    /// Save a completed MP4 to the user's Downloads folder. Defaults to true.
    download: Option<bool>,
    /// Zero-based `OpenRouter` output index. fal has one output.
    #[serde(default)]
    index: u32,
}

#[derive(Deserialize)]
struct PriceEntry {
    category: String,
    endpoints: Vec<String>,
    display_name: Option<String>,
    video_reference: Option<VideoReference>,
    #[serde(default)]
    prices: BTreeMap<String, Value>,
    #[serde(default)]
    lowest_prices: BTreeMap<String, Value>,
}

impl PriceEntry {
    /// Lowest and highest public rate for `unit`, scaled from Hub's RUB per million units.
    fn range(&self, unit: &str, scale: f64) -> (Option<f64>, Option<f64>) {
        let rate = |prices: &BTreeMap<String, Value>| {
            prices.get(unit).and_then(Value::as_f64).map(|p| p * scale)
        };
        let max = rate(&self.prices);
        (rate(&self.lowest_prices).or(max), max)
    }
}

#[derive(Clone)]
pub struct MediaHub {
    client: Client,
    origin: Url,
    openrouter_media: Vec<Url>,
    output_dir: Option<PathBuf>,
}

impl MediaHub {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .user_agent(wizard_proxy::user_agent())
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(180))
                .build()
                .map_err(|_| anyhow!("Could not initialize the media HTTP client"))?,
            origin: Url::parse(crate::hub::HUB_ORIGIN)?,
            openrouter_media: vec![
                Url::parse("https://openrouter.ai/api/v1/videos/media/")?,
                Url::parse("https://eu.openrouter.ai/api/v1/videos/media/")?,
                Url::parse("https://us.openrouter.ai/api/v1/videos/media/")?,
            ],
            output_dir: dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|dir| dir.join("Downloads")))
                .map(|dir| dir.join(OUTPUT_DIR)),
        })
    }

    /// The media folder when known, absolute and UTF-8, so that `json!` cannot panic on it.
    fn output_dir(&self) -> Option<&Path> {
        self.output_dir
            .as_deref()
            .filter(|directory| directory.is_absolute() && directory.to_str().is_some())
    }

    /// Public Hub price entries accepted by `accept`.
    async fn prices(
        &self,
        accept: impl Fn(&PriceEntry) -> bool,
    ) -> Result<Vec<(String, PriceEntry)>> {
        #[derive(Deserialize)]
        struct Prices {
            providers: BTreeMap<String, Group>,
        }
        #[derive(Deserialize)]
        struct Group {
            models: BTreeMap<String, PriceEntry>,
        }
        let value = read_json(self.client.get(self.origin.join("/hub/api/prices")?)).await?;
        let prices: Prices = serde_json::from_value(value).context("Invalid Hub price catalog")?;
        Ok(prices
            .providers
            .into_values()
            .flat_map(|group| group.models)
            .filter(|(_, entry)| accept(entry))
            .collect())
    }

    async fn models(&self) -> Result<BTreeMap<String, Model>> {
        let mut models = BTreeMap::new();
        for (id, entry) in self.prices(|entry| entry.category == "videos").await? {
            let Some(provider) = entry.endpoints.iter().find_map(|path| match path.as_str() {
                OPENROUTER => Some(Provider::OpenRouter),
                FAL => Some(Provider::Fal),
                _ => None,
            }) else {
                continue;
            };
            let (min, max) = entry.range("video_seconds", 1.0 / 1_000_000.0);
            models.insert(
                id.clone(),
                Model {
                    video_reference: match provider {
                        Provider::Fal => VideoReference::Unsupported,
                        Provider::OpenRouter => entry
                            .video_reference
                            .unwrap_or_else(|| VideoReference::legacy(&id)),
                    },
                    id,
                    provider,
                    name: entry.display_name,
                    min_rub_per_second: min,
                    max_rub_per_second: max,
                },
            );
        }
        Ok(models)
    }

    async fn create(
        &self,
        input: Create,
        key: Option<&MediaKey>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Value> {
        let model = self
            .models()
            .await
            .context("No job was submitted. Could not load the video catalog")?
            .remove(&input.model)
            .context("Unknown video model. Call video_models for current IDs")?;
        let key = key.context(MISSING_KEY)?;
        let (input, mut body) = input.prepare(self, &model, key).await?;
        let url = match model.provider {
            Provider::OpenRouter => self.origin.join(OPENROUTER)?,
            Provider::Fal => self
                .origin
                .join(&format!("{FAL}/{}", fal_model(&model.id)?))?,
        };
        // Provider fields can carry large inline data even without a named attachment.
        let dir = self.output_dir().map(Path::to_owned);
        let provider = model.provider;
        let prepare = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            if let Some(input) = input {
                input.attach(provider, dir.as_deref(), &mut body)?;
            }
            Ok(serde_json::to_vec(&body)?)
        });
        // A system file permission prompt can outlast the MCP connection. Only this
        // caller can submit a job, even if the blocking read finishes after the timeout.
        let payload = tokio::time::timeout(Duration::from_secs(60), prepare)
            .await
            .context("No job was submitted. Video preparation timed out. For local files, check Wizard’s access to Downloads.")?
            .context("No job was submitted. Video request task failed")?
            .context("No job was submitted. Could not prepare the video request")?;
        ensure!(!cancelled(), "{REQUEST_CANCELLED}");
        let req = self
            .client
            .post(url)
            .bearer_auth(&key.token)
            .header("content-type", "application/json")
            .body(payload);
        let uncertain = "Video submission failed. If the outcome is uncertain, do not submit again automatically";
        let response =
            send_paid(req, "CoreInfra Hub rejected the video request", uncertain).await?;
        let response = read_json_response(response, MAX_RESPONSE_BYTES)
            .await
            .context(uncertain)?;
        let id_field = if model.provider == Provider::Fal {
            "request_id"
        } else {
            "id"
        };
        let id = response[id_field].as_str().filter(|id| safe_segment(id))
            .context("Hub accepted the submission but returned no usable job ID; do not submit again automatically")?;
        let job = Job {
            provider: model.provider,
            model: model.id,
            id: id.to_owned(),
            key_id: fingerprint(&key.token),
        };
        Ok(video_status(&job, &response))
    }

    async fn poll(&self, job: &Job, index: u32, key: &MediaKey) -> Result<(String, Value)> {
        ensure!(safe_segment(&job.id), "Invalid job ID");
        let path = match job.provider {
            Provider::OpenRouter => format!("{OPENROUTER}/{}", job.id),
            Provider::Fal => {
                ensure!(index == 0, "fal has only output index 0");
                let model = fal_model(&job.model)?;
                let (owner, rest) = model.split_once('/').context("Invalid fal model")?;
                let app = rest.split('/').next().context("Invalid fal model")?;
                format!("{FAL}/{owner}/{app}/requests/{}", job.id)
            }
        };
        ensure!(
            job.key_id == fingerprint(&key.token),
            "This video job requires its original Hub and API key"
        );
        let status_url = if job.provider == Provider::Fal {
            self.origin.join(&format!("{path}/status"))?
        } else {
            self.origin.join(&path)?
        };
        let status = read_json(self.client.get(status_url).bearer_auth(&key.token)).await?;
        Ok((path, status))
    }

    fn openrouter_content(&self, path: &str, index: u32, key: &MediaKey) -> Result<RequestBuilder> {
        let url = self.origin.join(&format!("{path}/content?index={index}"))?;
        Ok(self.client.get(url).bearer_auth(&key.token))
    }

    async fn result(&self, input: GetResult, key: Option<&MediaKey>) -> Result<Value> {
        let job = &input.job;
        let key = key.context(MISSING_KEY)?;
        let (path, status) = self.poll(job, input.index, key).await?;
        let state = status["status"]
            .as_str()
            .context("Hub response missing job status")?;
        let mut result = video_status(job, &status);
        if let Some(cost) = status.pointer("/usage/cost_rub").and_then(Value::as_number) {
            result["cost_rub"] = json!(cost);
        }
        if !state.eq_ignore_ascii_case("completed") {
            return Ok(result);
        }
        if job.provider == Provider::OpenRouter {
            result["has_reference_link"] = self
                .reference_link(job, &status, input.index, key)
                .await
                .is_ok()
                .into();
        }

        let download = input.download.unwrap_or(true);
        let token = key.token.as_str();
        let request = match job.provider {
            Provider::OpenRouter => {
                if !download {
                    return Ok(result);
                }
                self.openrouter_content(&path, input.index, key)?
            }
            Provider::Fal => {
                let url = self.origin.join(&path)?;
                let completed = read_json(self.client.get(url).bearer_auth(token)).await?;
                let signed = completed
                    .pointer("/video/url")
                    .and_then(Value::as_str)
                    .context("Hub response missing video URL")?;
                let content = Url::parse(signed).context("Invalid video URL")?;
                ensure!(
                    content.origin() == self.origin.origin()
                        && content.path() == format!("{path}/content")
                        && content.username().is_empty()
                        && content.password().is_none()
                        && content.fragment().is_none()
                        && content
                            .query_pairs()
                            .any(|(name, value)| name == "t" && !value.is_empty()),
                    "Invalid Hub video download URL"
                );
                if !download {
                    result["url"] = json!(content.as_str());
                    return Ok(result);
                }
                self.client.get(content)
            }
        };
        let directory = self
            .output_dir()
            .context("Downloads directory unavailable")?;
        let response = send(request).await?;
        result["path"] = json!(save_video(directory, response).await?);
        Ok(result)
    }
}

fn video_status(job: &Job, response: &Value) -> Value {
    let state = response["status"].as_str().unwrap_or("pending");
    let mut result = json!({"job":job, "status":state});
    if state.eq_ignore_ascii_case("failed") {
        result["error"] = references::failure_reason(&response["error"]).into();
    }
    result
}

fn safe_segment(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 256
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

fn fal_model(model: &str) -> Result<&str> {
    ensure!(
        model.contains('/') && model.split('/').all(safe_segment),
        "Invalid fal video model"
    );
    Ok(model)
}

const REQUEST_CANCELLED: &str = "Media request was cancelled before submission";
const UNREACHABLE: &str = "Could not reach CoreInfra Hub";
const HUB_TOO_SLOW: &str =
    "CoreInfra Hub did not answer in time. The request may still be processed and billed";
const LOST_RESPONSE: &str = "Connection to CoreInfra Hub was lost before a response arrived. The request may still be processed and billed";

async fn send(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await.map_err(|_| anyhow!("{UNREACHABLE}"))?;
    hub_status(&response)?;
    Ok(response)
}

/// Sends a paid request, separating 4xx client rejections from timeouts and server/transport errors
/// whose billing outcome is uncertain.
async fn send_paid(request: RequestBuilder, rejected: &str, uncertain: &str) -> Result<Response> {
    let response = request.send().await.map_err(|error| {
        // Only a connect failure guarantees the request never reached the Hub.
        let cause = if error.is_connect() {
            UNREACHABLE
        } else if error.is_timeout() {
            HUB_TOO_SLOW
        } else {
            LOST_RESPONSE
        };
        anyhow::Error::msg(cause).context(uncertain.to_owned())
    })?;
    if let Err(error) = hub_status(&response) {
        if !response.status().is_client_error() {
            return Err(error.context(uncertain.to_owned()));
        }
        if response.url().path() == OPENROUTER
            && matches!(response.status().as_u16(), 400 | 422)
            // The body is only a hint: do not let a stalled one delay a known rejection.
            && let Ok(Ok(bytes)) = tokio::time::timeout(
                Duration::from_secs(5),
                read_body(response, 16 * 1024, "error"),
            )
            .await
            && let Some(fields) = video_error_fields(&bytes)
        {
            return Err(error.context(format!("{rejected} (error mentions {fields})")));
        }
        return Err(error.context(rejected.to_owned()));
    }
    Ok(response)
}

/// Only report known parameter names. Even a JSON error message can echo credentials,
/// prompts or inline media, so never return text from the response.
fn video_error_fields(bytes: &[u8]) -> Option<String> {
    const FIELDS: &[&str] = &[
        "input_references",
        "video_url",
        "frame_images",
        "image_url",
        "previous_job_id",
        "task",
        "duration",
        "aspect_ratio",
        "resolution",
        "size",
        "generate_audio",
        "seed",
        "prompt",
        "model",
    ];
    // Ordinary English words: reported only when the error names them as its parameter.
    const WORDS: &[&str] = &["task", "size", "prompt", "model"];
    let body: Value = serde_json::from_slice(bytes).ok()?;
    let error = &body["error"];
    let mut fields = Vec::new();
    for (text, free) in [
        (&error["param"], false),
        (error, true),
        (&error["message"], true),
        (&error["metadata"]["raw"], true),
    ] {
        let Some(text) = text.as_str() else { continue };
        for word in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if let Some(&field) = FIELDS.iter().find(|field| field.eq_ignore_ascii_case(word))
                && !(free && WORDS.contains(&field))
                && !fields.contains(&field)
            {
                fields.push(field);
            }
        }
    }
    (!fields.is_empty()).then(|| fields.join(", "))
}

/// The error of a non-success answer. Never reads the body.
fn hub_status(response: &Response) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    if let Some(seconds) = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
    {
        bail!(
            "CoreInfra Hub returned HTTP {} (Retry-After: {seconds}s)",
            status.as_u16()
        );
    }
    bail!("CoreInfra Hub returned HTTP {}", status.as_u16())
}

async fn read_body(mut response: Response, limit: usize, what: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Incomplete Hub {what} response"))?
    {
        ensure!(
            bytes.len() + chunk.len() <= limit,
            "Hub {what} response is too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_json(request: RequestBuilder) -> Result<Value> {
    read_json_limit(request, MAX_RESPONSE_BYTES).await
}

async fn read_json_limit(request: RequestBuilder, limit: usize) -> Result<Value> {
    read_json_response(send(request).await?, limit).await
}

async fn read_json_response(response: Response, limit: usize) -> Result<Value> {
    let bytes = read_body(response, limit, "JSON").await?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid JSON from CoreInfra Hub"))
}

/// The lowercase MIME type without parameters.
fn content_type(response: &Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .map(|mime| {
            mime.to_str()
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
}

async fn save_video(dir: &Path, response: Response) -> Result<PathBuf> {
    if let Some(mime) = content_type(&response) {
        ensure!(
            ["video/mp4", "application/mp4", "application/octet-stream"].contains(&mime.as_str()),
            "Hub returned a non-MP4 response"
        );
    }
    Ok(save_download(dir, response, "video-", "mp4").await?.0)
}

/// Read one regular file inside `directory` (the user's media folder), up to `limit` bytes.
/// Checks path components before touching disk so foreign roots, drives, shares and `..` never
/// trigger filesystem access.
fn read_media_file(
    item: &str,
    directory: &Path,
    canonical_dir: &std::io::Result<PathBuf>,
    limit: usize,
    label: &str,
    too_large: &str,
    url_argument: &str,
) -> Result<Vec<u8>> {
    use std::io::Read as _;

    local_path(item, label, url_argument)?;
    let inside = || anyhow!("{label}s must be inside {}: {item}", directory.display());
    let path = Path::new(item);
    let relative = [Ok(directory), canonical_dir.as_deref()]
        .into_iter()
        .find_map(|prefix| path.strip_prefix(prefix.ok()?).ok())
        .unwrap_or(path);
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
        "{}",
        inside()
    );
    let folder = canonical_dir
        .as_deref()
        .map_err(|error| unreadable_media(error, item, label))?;
    let resolved = std::fs::canonicalize(folder.join(relative))
        .map_err(|error| unreadable_media(&error, item, label))?;
    ensure!(resolved.starts_with(folder), "{}", inside());
    // Opening a FIFO would wait for a writer without end.
    ensure!(resolved.is_file(), "{label} must be a regular file: {item}");
    let mut bytes = Vec::new();
    std::fs::File::open(&resolved)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| unreadable_media(&error, item, label))?;
    ensure!(bytes.len() <= limit, "{too_large}");
    Ok(bytes)
}

/// Refuse a link passed as a local path. Path errors include the filename, and a misplaced
/// URL may contain a signature. `C://Users/...` is a Windows drive path, not a URL.
fn local_path(item: &str, label: &str, url_argument: &str) -> Result<()> {
    let rest = match item.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &item[2..],
        _ => item,
    };
    ensure!(
        !rest.contains("://"),
        "{label} requires a local path. Pass a remote link in {url_argument}"
    );
    Ok(())
}

fn unreadable_media(error: &std::io::Error, item: &str, label: &str) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        anyhow!("{label} not found: {item}")
    } else {
        anyhow!("Wizard cannot read {item}: check that Wizard may access your Downloads folder")
    }
}

/// Stream a download into `dir` under a fresh random name. Never overwrites a file.
async fn save_download(
    dir: &Path,
    mut response: Response,
    prefix: &str,
    extension: &str,
) -> Result<(PathBuf, u64)> {
    tokio::fs::create_dir_all(dir).await?;
    let file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".part")
        .tempfile_in(dir)?;
    let (file, path) = file.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut size = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Incomplete download from CoreInfra Hub"))?
    {
        size += chunk.len() as u64;
        file.write_all(&chunk).await?;
    }
    ensure!(size > 0, "Empty file from CoreInfra Hub");
    file.flush().await?;
    drop(file);
    let output = path.with_extension(extension);
    path.persist_noclobber(&output)?;
    Ok((output, size))
}

#[cfg(test)]
mod tests;
