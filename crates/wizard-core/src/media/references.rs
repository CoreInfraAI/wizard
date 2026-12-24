//! Video inputs accepted by the `OpenRouter` video API.

use super::{Job, MediaHub, MediaKey, Model, Provider, parse_media_url, send};
use anyhow::{Context as _, Result, ensure};
use core::{net::IpAddr, time::Duration};
use reqwest::{StatusCode, Url, header::LOCATION};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VideoReference {
    Unsupported,
    HttpsOnly,
    HttpsOrMp4,
    #[serde(other)]
    Unknown,
}

const GEMINI_OMNI: &[&str] = &[
    "google/gemini-omni-1.2-flash",
    "google/gemini-omni-1.1-flash",
];
const SEEDANCE_25: &str = "bytedance/seedance-2.5";
const SEEDANCE_EDIT: &str = "Seedance 2.5 infers editing from the prompt. For edits, use a 4–30 second reference, set fields.duration to -1 and omit fields.aspect_ratio, fields.size and fields.task.";
const NO_EDIT_OR_EXTEND_TASK: &[&str] = &[
    "bytedance/seedance-2.0",
    SEEDANCE_25,
    "alibaba/wan-3.0",
    "alibaba/wan-3.0-prime",
    "minimax/hailuo-3",
];

impl VideoReference {
    // Older Hub catalogs predate video_reference.
    pub(super) fn legacy(id: &str) -> Self {
        match id {
            id if GEMINI_OMNI.contains(&id) => Self::HttpsOrMp4,
            id if NO_EDIT_OR_EXTEND_TASK.contains(&id) => Self::HttpsOnly,
            "black-forest-labs/flux-3-max"
            | "google/veo-3.1"
            | "runway/gen-4.5"
            | "x-ai/grok-imagine-video-1.5"
            | "x-ai/grok-imagine-video-1.5-lite"
            | "minimax/hailuo-3-max" => Self::Unsupported,
            _ => Self::Unknown,
        }
    }

    pub(super) fn check_local(self) -> Result<()> {
        ensure!(
            self == Self::HttpsOrMp4,
            "This model needs a public HTTPS video reference. For a generated clip, pass the original job as video_job. For a local MP4, call file_upload and pass the returned url as video_url. Otherwise supply a public HTTPS video_url."
        );
        Ok(())
    }
}

impl Model {
    pub(super) fn check_reference_fields(
        &self,
        body: &Map<String, Value>,
        first_frame: bool,
    ) -> Result<()> {
        let Some(references) = body.get("input_references").and_then(Value::as_array) else {
            return Ok(());
        };
        for reference in references {
            if reference["type"] != "video_url" && reference.get("video_url").is_none() {
                continue;
            }
            ensure!(
                reference["type"] == "video_url",
                "Set fields.input_references[].type to video_url for a video reference"
            );
            ensure!(!first_frame, "Use only one first frame or video reference");
            self.check_reference_options(body)?;
            let url = reference["video_url"]["url"]
                .as_str()
                .context("Expected fields.input_references[].video_url.url")?;
            if url.starts_with("data:video/") {
                self.video_reference.check_local()?;
            } else {
                check_video_url(url)?;
            }
        }
        Ok(())
    }

    pub(super) fn check_reference_options(&self, body: &Map<String, Value>) -> Result<()> {
        ensure!(
            self.provider == Provider::OpenRouter
                && self.video_reference != VideoReference::Unsupported,
            "This model does not accept a video reference. Check video_reference in video_models."
        );
        ensure!(
            !body.contains_key("frame_images") && !body.contains_key("previous_job_id"),
            "Do not combine a video reference with fields.frame_images or fields.previous_job_id"
        );
        let task = body.get("task").and_then(Value::as_str);
        ensure!(
            self.id != SEEDANCE_25 || task != Some("edit"),
            "No job was submitted. {SEEDANCE_EDIT}"
        );
        ensure!(
            !NO_EDIT_OR_EXTEND_TASK.contains(&self.id.as_str())
                || !matches!(task, Some("edit" | "extend")),
            "This model takes a video as guidance for generation. Omit fields.task for reference-guided generation. It does not support task edit or extend."
        );
        ensure!(
            !GEMINI_OMNI.contains(&self.id.as_str())
                || task == Some("generate")
                || body
                    .get("duration")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 0),
            "Gemini Omni requires fields.duration in seconds to edit or extend a video. Use fields.task = generate for reference-guided generation."
        );
        Ok(())
    }
}

pub(super) fn check_video_url(value: &str) -> Result<()> {
    let url = parse_media_url(value, "video_url")?;
    let host = url.host_str().unwrap_or_default();
    let host = host.strip_suffix('.').unwrap_or(host);
    let private = match host
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .map(|ip| ip.to_canonical())
    {
        Ok(IpAddr::V4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || matches!(ip.octets(), [0, ..] | [100, 64..=127, ..])
                || ip.is_multicast()
                || ip.is_broadcast()
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
        }
        Err(_) => {
            !host.contains('.')
                || host.split('.').any(str::is_empty)
                || matches!(host.rsplit('.').next(), Some("localhost" | "local"))
        }
    };
    ensure!(
        url.scheme() == "https" && !private,
        "video_url must be a public HTTPS URL the provider can fetch"
    );
    Ok(())
}

impl MediaHub {
    pub(super) async fn reference_url(
        &self,
        job: &Job,
        index: u32,
        key: &MediaKey,
        target_model: &str,
    ) -> Result<String> {
        ensure!(
            job.provider == Provider::OpenRouter,
            "video_job must be an OpenRouter job"
        );
        let (path, status) = self.poll(job, index, key).await?;
        let link = self.reference_link(job, &status, index, key).await?;
        if matches!(target_model, "bytedance/seedance-2.0" | SEEDANCE_25) {
            let request = self.openrouter_content(&path, index, key)?;
            check_seedance_input(request, target_model).await?;
        }
        // OpenRouter's media link redirects to short-lived storage. Some providers need
        // the direct URL. The signed link works without the Hub key.
        let response = self
            .client
            .get(link)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Could not reach the OpenRouter video link"))?;
        ensure!(
            response.status() == StatusCode::FOUND,
            "OpenRouter could not provide a direct video link (HTTP {}). Check access to OpenRouter or pass a public HTTPS video_url.",
            response.status().as_u16()
        );
        let target = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .context("OpenRouter returned no direct video link")?;
        check_video_url(target)
            .map_err(|_| anyhow::anyhow!("OpenRouter returned an invalid video redirect"))?;
        Ok(target.to_owned())
    }

    pub(super) async fn reference_link(
        &self,
        job: &Job,
        status: &Value,
        index: u32,
        key: &MediaKey,
    ) -> Result<Url> {
        // OpenRouter sometimes omits signed URLs on a poll of an unexpired, downloadable job.
        if status["urls"][index as usize].is_null()
            && status["unsigned_urls"][index as usize].is_string()
            && status["expires_at"].is_i64()
        {
            check_reference_job(&job.id, status)?;
            let (_, refreshed) =
                tokio::time::timeout(Duration::from_secs(5), self.poll(job, index, key))
                    .await
                    .context("Timed out checking the temporary video link")??;
            return self.signed_url(&job.id, &refreshed, index);
        }
        self.signed_url(&job.id, status, index)
    }

    fn signed_url(&self, job_id: &str, status: &Value, index: u32) -> Result<Url> {
        const UNAVAILABLE: &str = "No usable temporary link for this video output. Check video_index or pass a public HTTPS video_url.";
        check_reference_job(job_id, status)?;
        let url = status["urls"][index as usize]
            .as_str()
            .context(UNAVAILABLE)?;
        let parsed = Url::parse(url).ok().context(UNAVAILABLE)?;
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none()
                && self.openrouter_media.iter().any(|base| {
                    parsed.origin() == base.origin()
                        && parsed
                            .path()
                            .strip_prefix(base.path())
                            .is_some_and(|token| !token.is_empty() && !token.contains('/'))
                }),
            "{UNAVAILABLE}"
        );
        Ok(parsed)
    }
}

fn check_reference_job(job_id: &str, status: &Value) -> Result<()> {
    ensure!(
        status["id"] == job_id,
        "The Hub response has a missing or mismatched video job ID"
    );
    ensure!(
        status["status"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("completed")),
        "video_job must be completed. Check its status with video_result."
    );
    if let Some(expiry) = status.get("expires_at").filter(|v| !v.is_null()) {
        ensure!(
            expiry
                .as_i64()
                .is_some_and(|end| end > chrono::Utc::now().timestamp()),
            "The video_job link expired. Pass a public HTTPS video_url."
        );
    }
    Ok(())
}

// Read only the metadata prefix from the authenticated Hub download. A caller-supplied
// video_url is never fetched by Wizard.
async fn check_seedance_input(request: reqwest::RequestBuilder, model: &str) -> Result<()> {
    const LIMIT: usize = 256 * 1024;
    let mut response = send(request.timeout(Duration::from_secs(15))).await?;
    let mut prefix = Vec::new();
    while prefix.len() < LIMIT {
        let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("Incomplete Hub video header"))?
        else {
            break;
        };
        prefix.extend_from_slice(&chunk[..chunk.len().min(LIMIT - prefix.len())]);
    }
    if let Some((width, height)) = mp4_dimensions(&prefix) {
        check_seedance_dimensions(model, width, height)?;
    }
    Ok(())
}

// https://docs.byteplus.com/en/docs/modelark/create-video-generation-task-api
fn check_seedance_dimensions(model: &str, width: u32, height: u32) -> Result<()> {
    let max = if model == SEEDANCE_25 {
        8_847_360
    } else {
        8_295_044
    };
    let pixels = u64::from(width) * u64::from(height);
    ensure!(
        (407_696..=max).contains(&pixels),
        "The reference is {width}×{height} ({pixels} pixels). Seedance requires 407696 to {max} pixels per frame. Use a resized clip at a public HTTPS video_url."
    );
    ensure!(
        (300..=6000).contains(&width)
            && (300..=6000).contains(&height)
            && width * 2 <= height * 5
            && height * 2 <= width * 5,
        "The reference is {width}×{height}. Seedance requires each side to be 300 to 6000 pixels and the aspect ratio to be between 0.4 and 2.5."
    );
    Ok(())
}

// Fast-start MP4 files store the coded frame size in the video sample entry.
// Leave incomplete headers and unknown codecs to the provider.
fn mp4_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let (_, moov) = boxes(bytes).find(|(kind, _)| *kind == b"moov")?;
    boxes(moov)
        .filter(|(kind, _)| *kind == b"trak")
        .find_map(|(_, mut data)| {
            for name in [b"mdia", b"minf", b"stbl", b"stsd"] {
                data = boxes(data).find(|(kind, _)| *kind == name)?.1;
            }
            let (codec, sample) = boxes(data.get(8..)?).next()?;
            if !matches!(codec, b"avc1" | b"avc3" | b"hvc1" | b"hev1") {
                return None;
            }
            let [w1, w2, h1, h2] = *sample.get(24..)?.first_chunk::<4>()?;
            let width = u16::from_be_bytes([w1, w2]);
            let height = u16::from_be_bytes([h1, h2]);
            (width != 0 && height != 0).then_some((width.into(), height.into()))
        })
}

fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    core::iter::from_fn(move || {
        let (size, rest) = bytes.split_first_chunk::<4>()?;
        let (kind, rest) = rest.split_first_chunk::<4>()?;
        let length = (u32::from_be_bytes(*size) as usize).checked_sub(8)?;
        let (data, tail) = rest.split_at_checked(length)?;
        bytes = tail;
        Some((kind, data))
    })
}

// Provider text can contain signed links, prompts or inline media.
pub(super) fn failure_reason(error: &Value) -> &'static str {
    match error.as_str() {
        Some(message)
            if message.contains(
                "Video generation with uploaded video or audio is unavailable in your region",
            ) =>
        {
            "The provider does not allow video or audio inputs in this region. Choose another model that accepts video references."
        }
        Some(message) if message.contains("Seedance identified your task as video editing") => {
            SEEDANCE_EDIT
        }
        Some(message) if message.starts_with("content_blocked:") => {
            "The provider blocked this request."
        }
        _ => "Video generation failed. No safe details are available.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_links_are_scoped_to_openrouter_video_hosts_and_paths() -> Result<()> {
        let _ = crate::hub::install_crypto_provider();
        let hub = MediaHub::new()?;
        let parse = |link: &str| {
            let status = serde_json::json!({"id":"source","status":"completed","urls":[link]});
            hub.signed_url("source", &status, 0)
        };
        for host in ["openrouter.ai", "eu.openrouter.ai", "us.openrouter.ai"] {
            let link = format!("https://{host}/api/v1/videos/media/token?sig=a%2Bb");
            assert_eq!(parse(&link)?.as_str(), link);
        }
        for link in [
            "https://eu.openrouter.ai.example.org/api/v1/videos/media/token",
            "https://unlisted.openrouter.ai/api/v1/videos/media/token",
            "https://us.openrouter.ai:8443/api/v1/videos/media/token",
            "http://openrouter.ai/api/v1/videos/media/token",
            "https://user@openrouter.ai/api/v1/videos/media/token",
            "https://eu.openrouter.ai/api/v1/videos/id/content",
            "https://us.openrouter.ai/api/v1/videos/media/token/extra",
        ] {
            assert!(parse(link).is_err());
        }
        Ok(())
    }

    #[test]
    fn public_video_urls_exclude_local_and_shared_networks() {
        for host in [
            ".",
            "intranet",
            "office.",
            "example..org",
            "0.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "[::ffff:100.64.0.1]",
        ] {
            assert!(
                check_video_url(&format!("https://{host}/video.mp4")).is_err(),
                "{host}"
            );
        }
        for host in [
            "cdn.example.",
            "100.63.255.255",
            "100.128.0.1",
            "[2606:4700:4700::1111]",
        ] {
            assert!(
                check_video_url(&format!("https://{host}/video.mp4")).is_ok(),
                "{host}"
            );
        }
    }

    #[test]
    fn zero_sample_dimensions_are_inconclusive() {
        for (width, height) in [(0, 0), (0, 480), (854, 0)] {
            let header = crate::media::tests::mp4_header(width, height);
            assert_eq!(mp4_dimensions(&header), None);
        }
    }

    #[test]
    fn seedance_pixel_limits_depend_on_the_model_version() {
        let current = "bytedance/seedance-2.5";
        assert!(check_seedance_dimensions(current, 848, 480).is_err());
        assert!(check_seedance_dimensions(current, 614, 664).is_ok());
        assert!(check_seedance_dimensions(current, 854, 480).is_ok());
        assert!(check_seedance_dimensions(current, 4096, 2160).is_ok());
        assert!(check_seedance_dimensions("bytedance/seedance-2.0", 4096, 2160).is_err());
        assert!(check_seedance_dimensions(current, 2000, 480).is_err());
    }

    #[test]
    fn partial_mp4_headers_do_not_produce_spurious_dimensions() {
        let mp4 = include_bytes!("../../tests/fixtures/blue.mp4");
        assert_eq!(mp4_dimensions(mp4), Some((16, 16)));
        for end in 0..mp4.len() {
            assert!(matches!(mp4_dimensions(&mp4[..end]), None | Some((16, 16))));
        }
        assert_eq!(mp4_dimensions(b"\0\0\0\x01moov"), None);
    }
}
