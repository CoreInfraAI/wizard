use super::*;
use crate::config_files::toml;
use alloc::sync::Arc;
use core::convert::Infallible;
use http_body_util::{BodyExt as _, Full};
use hyper::{
    Request, Response as HttpResponse,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use reqwest::StatusCode;
use std::sync::{Mutex, Once};
use tokio::{net::TcpListener, task::JoinHandle};

const OR_MODEL: &str = "example/cinema";
const GEMINI: &str = "google/gemini-omni-1.2-flash";
const SEEDANCE: &str = "bytedance/seedance-2.5";
const WAN: &str = "alibaba/wan-3.0-prime";
const GROK: &str = "x-ai/grok-imagine-video-1.5-lite";
const SOURCE_URL: &str = "https://storage.example/first.mp4?sig=private";
const OTHER_OUTPUT: &str = "https://storage.example/second.mp4?sig=a%2Bb";
const FAL_MODEL: &str = "example/flux/image-to-video";
/// A fal-backed model as Hub lists it: the `OpenRouter` route first, then its fal endpoints.
const ROUTED_MODEL: &str = "example/flux-max";
const KEY: &str = "fixture-upstream-secret";
const LOCAL: &str = "fixture-local-grant";
const MP4: &[u8] = include_bytes!("../../tests/fixtures/blue.mp4");
const TTS_MODEL: &str = "example/voice";
/// Takes one reference audio clip, which excludes `voice`.
const CLONE_MODEL: &str = "example/clone";
const STT_MODEL: &str = "example/scribe";
const SIGNED_URL: &str = "https://CDN.example:443/media/a%2Fb?sig=ab%2Bc+d&id=1&id=2";
const MP3: &[u8] = b"ID3\x04fixture-mp3";
const IMAGE_MODEL: &str = "example/paint";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture-png";
const JPEG: &[u8] = b"\xff\xd8\xff\xe0fixture-jpeg";
const WEBP: &[u8] = b"RIFF\x00\x00\x00\x00WEBPfixture-webp";
const GIF: &[u8] = b"GIF89afixture-gif";
/// With a declaration, comment, doctype and whitespace before the root.
const SVG: &[u8] = br#"<?xml version="1.0"?>
<!--Fixture--> <!DOCTYPE svg> <svg xmlns="http://www.w3.org/2000/svg"/>"#;
const PAGE: &[u8] =
    br#"<!DOCTYPE html><html><body><svg xmlns="http://www.w3.org/2000/svg"/></body></html>"#;

fn key(token: &str) -> MediaKey {
    MediaKey {
        token: token.into(),
    }
}

struct Seen {
    method: String,
    path: String,
    auth: Option<String>,
    body: Value,
}

struct Fixture {
    hub: MediaHub,
    dir: tempfile::TempDir,
    requests: Arc<Mutex<Vec<Seen>>>,
    fake_hub: JoinHandle<()>,
}

struct RunningServer {
    url: String,
    bearer: String,
    task: JoinHandle<()>,
}

fn catalog() -> Value {
    json!({"providers":{"test":{"models":{
        OR_MODEL:{"category":"videos","display_name":"Cinema","video_reference":"future_format","endpoints":[OPENROUTER],"prices":{"video_seconds":2_500_000},"lowest_prices":{"video_seconds":1_000_000}},
        GEMINI:{"category":"videos","endpoints":[OPENROUTER],"video_reference":"https_or_mp4"},
        SEEDANCE:{"category":"videos","endpoints":[OPENROUTER],"video_reference":"https_only"},
        WAN:{"category":"videos","endpoints":[OPENROUTER]},
        GROK:{"category":"videos","endpoints":[OPENROUTER]},
        FAL_MODEL:{"category":"videos","endpoints":[FAL],"video_reference":"https_only","prices":{"video_seconds":12_000_000}},
        ROUTED_MODEL:{"category":"videos","endpoints":[OPENROUTER,"/fal/api/example/flux-max/text-to-video","/fal/api/example/flux-max/image-to-video"],"video_reference":"unsupported","prices":{"video_seconds":12_000_000}},
        "ignored":{"category":"text","endpoints":["/text"],"prices":{}},
        TTS_MODEL:{"category":"speech","display_name":"Voice","endpoints":[audio::SPEECH],"prices":{"input_characters":5000},"lowest_prices":{"input_characters":2500}},
        STT_MODEL:{"category":"speech_recognition","display_name":"Scribe","endpoints":[audio::TRANSCRIPTIONS],"prices":{"audio_seconds":10_000}},
        "other/tts":{"category":"speech","endpoints":["/openai/api/v1/audio/speech"],"prices":{"input_characters":1}},
        IMAGE_MODEL:{"category":"images","display_name":"Paint","endpoints":[images::IMAGES],"prices":{"images":2_000_000},"lowest_prices":{"images":500_000}},
        "example/gpt-image":{"category":"images","display_name":"GPT Image","endpoints":["/openai/api/v1/images/generations"],"prices":{"images":9_000_000}}
    }}}})
}

fn speech_model(id: &str) -> Value {
    let parameters = json!({
        "response_format":{"type":"enum","values":["mp3","pcm"]},
        "speed":{"type":"range","min":0.5,"max":2},
        "voice":{"type":"enum","values":["alice","bob","carol"]}
    });
    if id == CLONE_MODEL {
        return json!({"id":id,
            "input_modalities":[{"type":"text"},
                {"type":"audio","supported_inputs":{"references":{"type":"integer","min":1,"max":1}}}],
            "output_modalities":[{"type":"speech","supported_parameters":{
                "voice":{"type":"enum","values":["alice"],"references":"excluded"}}}]});
    }
    json!({"id":id,"name":"Example: Voice","description":"Fixture speech model",
        "input_modalities":[{"type":"text","turns":"optional"}],
        "output_modalities":[{"type":"speech","supported_parameters":parameters}],
        "endpoints":[{"provider_slug":"coreinfra","output_modalities":[{"type":"speech","supported_parameters":parameters}]}]})
}

/// Audio responses of the fake Hub, selected by the request.
fn audio_answer(path: &str, body: &Value) -> Option<(&'static str, Vec<u8>)> {
    if path == audio::SPEECH {
        return Some(match body["input"].as_str() {
            Some("html") => ("text/html; charset=utf-8", b"<html>error</html>".to_vec()),
            Some("json") => ("application/json", br#"{"error":"fixture"}"#.to_vec()),
            Some("octet") => ("application/octet-stream", MP3.to_vec()),
            Some("empty") => ("audio/mpeg", Vec::new()),
            _ if body["response_format"] == "pcm" => ("audio/pcm;rate=24000", vec![0, 1, 2, 3]),
            _ => ("audio/mpeg", MP3.to_vec()),
        });
    }
    if path == audio::TRANSCRIPTIONS {
        let payload = if body["response_format"] == "verbose_json" {
            json!({
                "text": "привет",
                "segments": [{"start": 0.0, "end": 1.0, "text": "привет"}],
                "usage": {"cost_rub": 0.25, "seconds": 3}
            })
        } else {
            json!({"text":"привет","usage":{"cost_rub":0.25,"seconds":3}})
        };
        return Some(("application/json", payload.to_string().into_bytes()));
    }
    None
}

/// Image answers of the fake Hub, selected by the prompt. The Hub declares JPEG for every image.
fn image_answer(body: &Value) -> (u16, &'static str, Vec<u8>) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let image = |bytes: &[u8]| json!({"b64_json":STANDARD.encode(bytes),"media_type":"image/jpeg"});
    let data = match body["prompt"].as_str() {
        Some("reject") => {
            let error = json!({"error":KEY}).to_string().into_bytes();
            return (422, "application/json", error);
        }
        Some("server") => return (502, "application/json", Vec::new()),
        Some("html") => return (200, "text/html; charset=utf-8", PAGE.to_vec()),
        Some("svg") => vec![image(SVG)],
        Some("page") => vec![image(PAGE)],
        Some("empty") => Vec::new(),
        Some("garbage") => vec![image(PNG), json!({"b64_json":"not base64!"})],
        _ => (0..body["n"].as_u64().unwrap_or(1))
            .map(|_| image(PNG))
            .collect(),
    };
    let answer = json!({"created":1,"data":data,"usage":{"cost_rub":4.5}});
    (200, "application/json", answer.to_string().into_bytes())
}

impl Fixture {
    async fn new() -> Result<Self> {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let _ = crate::hub::install_crypto_provider();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let dir = tempfile::tempdir()?;
        let mut hub = MediaHub::new()?;
        hub.origin = Url::parse(&origin)?;
        hub.openrouter_media = vec![hub.origin.join("/api/v1/videos/media/")?];
        hub.output_dir = Some(dir.path().join("downloads"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&requests);
        let fake_hub = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let requests = Arc::clone(&observed);
                let origin = origin.clone();
                tokio::spawn(async move {
                    let handle = service_fn(move |req: Request<Incoming>| {
                        let requests = Arc::clone(&requests);
                        let origin = origin.clone();
                        async move {
                            let (head, body) = req.into_parts();
                            let path = head.uri.to_string();
                            let auth = head
                                .headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            let bytes = body.collect().await.expect("body").to_bytes();
                            let body =
                                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
                            let mut requests = requests.lock().expect("requests");
                            let polls = requests.iter().filter(|r: &&Seen| r.path == path).count();
                            requests.push(Seen {
                                method: head.method.to_string(),
                                path: path.clone(),
                                auth: auth.clone(),
                                body: body.clone(),
                            });
                            let mut code = 200;
                            let mut redirect = false;
                            let authorized = matches!(
                                auth.as_deref(),
                                Some("Bearer fixture-upstream-secret" | "Bearer fixture-claude")
                            );
                            if authorized
                                && head.method == "POST"
                                && let Some((mime, bytes)) = audio_answer(&path, &body)
                            {
                                return Ok(HttpResponse::builder()
                                    .header("content-type", mime)
                                    .body(Full::new(Bytes::from(bytes)))
                                    .expect("audio response"));
                            }
                            if authorized && head.method == "POST" && path == uploads::TMP_FILES {
                                // A file holding a status code gets that answer.
                                let code = core::str::from_utf8(&bytes)
                                    .ok()
                                    .and_then(|text| text.parse::<u16>().ok())
                                    .unwrap_or(201);
                                let origin = if bytes.ends_with(b"foreign") {
                                    "https://untrusted.invalid"
                                } else {
                                    &origin
                                };
                                let answer = json!({"id":"file-1","object":"tmp_file",
                                    "url":format!("{origin}{}/file-1", uploads::TMP_FILES),
                                    "bytes":bytes.len()});
                                return Ok(HttpResponse::builder()
                                    .status(code)
                                    .body(Full::new(Bytes::from(answer.to_string())))
                                    .expect("upload response"));
                            }
                            if authorized && head.method == "POST" && path == images::IMAGES {
                                let (code, mime, bytes) = image_answer(&body);
                                return Ok(HttpResponse::builder()
                                    .status(code)
                                    .header("content-type", mime)
                                    .body(Full::new(Bytes::from(bytes)))
                                    .expect("image response"));
                            }
                            if let Some(token) = path.strip_prefix("/api/v1/videos/media/") {
                                assert!(auth.is_none());
                                let link = match token {
                                    "first" => SOURCE_URL,
                                    "second" => OTHER_OUTPUT,
                                    "invalid" => "http://example.com/clip?sig=secret",
                                    "no-location" => {
                                        return Ok(HttpResponse::builder()
                                            .status(302)
                                            .body(Full::new(Bytes::new()))
                                            .expect("missing location"));
                                    }
                                    _ => {
                                        return Ok(HttpResponse::builder()
                                            .status(403)
                                            .body(Full::new(Bytes::new()))
                                            .expect("blocked"));
                                    }
                                };
                                return Ok(HttpResponse::builder()
                                    .status(302)
                                    .header("location", link)
                                    .body(Full::new(Bytes::new()))
                                    .expect("redirect"));
                            }
                            let media =
                                |token: &str| format!("{origin}/api/v1/videos/media/{token}");
                            let answer = if path == "/hub/api/prices" && auth.is_none() {
                                catalog()
                            } else if path == format!("{}/models", audio::SPEECH) && auth.is_none()
                            {
                                json!({"data":[speech_model(TTS_MODEL), speech_model("example/unpriced")]})
                            } else if let Some(id) = [TTS_MODEL, CLONE_MODEL]
                                .into_iter()
                                .find(|id| path == format!("{}/models/{id}", audio::SPEECH))
                                && auth.is_none()
                            {
                                speech_model(id)
                            } else if authorized && path.ends_with("/unavailable/content?index=0") {
                                code = 503;
                                json!({"error":KEY})
                            } else if authorized && path.ends_with("/content?index=0") {
                                let width = if path.contains("/small/") { 848 } else { 854 };
                                return Ok(HttpResponse::new(Full::new(Bytes::from(mp4_header(
                                    width, 480,
                                )))));
                            } else if path.ends_with("/content?t=fixture") && auth.is_none()
                                || path.ends_with("/content?index=1")
                                    && auth.as_deref() == Some("Bearer fixture-upstream-secret")
                            {
                                return Ok::<_, Infallible>(HttpResponse::new(Full::new(
                                    Bytes::from_static(MP4),
                                )));
                            } else if !matches!(
                                auth.as_deref(),
                                Some("Bearer fixture-upstream-secret" | "Bearer fixture-claude")
                            ) {
                                code = 401;
                                json!({})
                            } else if path == OPENROUTER && head.method == "POST" {
                                match body["prompt"].as_str() {
                                    Some("redirect") => {
                                        code = 307;
                                        redirect = true;
                                        json!({})
                                    }
                                    Some("reject") => {
                                        code = 422;
                                        json!({"error":KEY})
                                    }
                                    Some("invalid edit") => {
                                        code = 400;
                                        json!({"error":{"param":"input_references[0].video_url.url",
                                            "message":format!("Invalid duration for video_url {SIGNED_URL}. Bearer {KEY} data:video/mp4;base64,AAAA"),
                                            "metadata":{"raw":KEY}}})
                                    }
                                    _ => json!({"id":"job-1","status":"pending"}),
                                }
                            } else if path == "/fal/api/example/flux/image-to-video"
                                && head.method == "POST"
                            {
                                json!({"request_id":"f-1","status":"IN_QUEUE","status_url":"https://untrusted.invalid/status"})
                            } else if path == format!("{OPENROUTER}/job-1") {
                                json!({"id":"job-1","status":if polls==0 {"in_progress"} else {"completed"},"usage":{"cost_rub":6.5},"urls":[media("first"),media("second")],"expires_at":4_102_444_800_i64})
                            } else if path == format!("{OPENROUTER}/expired") {
                                json!({"id":"expired","status":"completed","urls":[media("first")],"expires_at":1})
                            } else if path == format!("{OPENROUTER}/small") {
                                json!({"id":"small","status":"completed","urls":[media("first")]})
                            } else if let Some(
                                id @ ("intermittent" | "refresh-failed" | "refresh-foreign"
                                | "expired-unsigned"),
                            ) = path.strip_prefix(&format!("{OPENROUTER}/"))
                            {
                                if id == "expired-unsigned" || polls.is_multiple_of(2) {
                                    let expiry = if id == "expired-unsigned" {
                                        1
                                    } else {
                                        4_102_444_800_i64
                                    };
                                    json!({"id":id,"status":"completed","unsigned_urls":[SIGNED_URL],"expires_at":expiry,"usage":{"cost_rub":6.5}})
                                } else if id == "refresh-failed" {
                                    code = 503;
                                    json!({"error":KEY})
                                } else {
                                    let refreshed =
                                        if id == "refresh-foreign" { "other" } else { id };
                                    json!({"id":refreshed,"status":"completed","urls":[media("first")],"expires_at":4_102_444_800_i64})
                                }
                            } else if path == format!("{OPENROUTER}/unsigned") {
                                json!({"id":"unsigned","status":"completed","unsigned_urls":[SIGNED_URL]})
                            } else if path == format!("{OPENROUTER}/denied") {
                                json!({"id":"denied","status":"completed","urls":[media("denied")]})
                            } else if path == format!("{OPENROUTER}/bad-redirect") {
                                json!({"id":"bad-redirect","status":"completed","urls":[media("invalid")]})
                            } else if path == format!("{OPENROUTER}/no-location") {
                                json!({"id":"no-location","status":"completed","urls":[media("no-location")]})
                            } else if path == format!("{OPENROUTER}/unavailable") {
                                json!({"id":"unavailable","status":"completed","urls":[media("first")]})
                            } else if path == format!("{OPENROUTER}/missing-id") {
                                json!({"status":"completed","urls":[media("first")]})
                            } else if path == format!("{OPENROUTER}/wrong-id") {
                                json!({"id":"other","status":"completed","urls":[media("first")]})
                            } else if path == format!("{OPENROUTER}/mixed-case") {
                                json!({"id":"mixed-case","status":"Completed","urls":[media("first")]})
                            } else if path == format!("{OPENROUTER}/foreign") {
                                json!({"id":"foreign","status":"completed","urls":[SIGNED_URL]})
                            } else if path == format!("{OPENROUTER}/edit-settings") {
                                json!({"id":"edit-settings","status":"failed","error":format!("Seedance identified your task as video editing based on your prompt. {KEY} {SIGNED_URL} private prompt")})
                            } else if path == format!("{OPENROUTER}/blocked") {
                                json!({"id":"blocked","status":"failed","error":format!("content_blocked: Video generation with uploaded video or audio is unavailable in your region. {KEY} {SIGNED_URL}")})
                            } else if path.ends_with("/f-1/status")
                                || path.ends_with("/bad-link/status")
                            {
                                json!({"status":"COMPLETED"})
                            } else if path.ends_with("/f-1") {
                                json!({"video":{"url":format!("{origin}{path}/content?t=fixture")}})
                            } else if path.ends_with("/bad-link") {
                                json!({"video":{"url":"https://untrusted.invalid/content?t=fixture"}})
                            } else if path.ends_with("/failed") {
                                json!({"status":"failed"})
                            } else {
                                code = 404;
                                json!({})
                            };
                            let mut response = HttpResponse::builder()
                                .status(code)
                                .header("content-type", "application/json");
                            if redirect {
                                response =
                                    response.header("location", format!("{origin}/forbidden"));
                            }
                            Ok(response
                                .body(Full::new(Bytes::from(answer.to_string())))
                                .expect("response"))
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), handle)
                        .await;
                });
            }
        });
        Ok(Self {
            hub,
            dir,
            requests,
            fake_hub,
        })
    }

    async fn start(&self, key: Option<MediaKey>) -> Result<RunningServer> {
        let path = self.dir.path().join("profile/config.toml");
        let config = path.clone();
        let local = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/mcp", local.local_addr()?);
        let task = server::start(local, self.hub.clone(), key, move |bearer| {
            install::sync_at(&config, None, Some(bearer))
        })
        .await?;
        let doc = toml::read(&path)?;
        let bearer = toml::get_string(
            &doc,
            &[
                "mcp_servers",
                "coreinfra_media",
                "http_headers",
                "Authorization",
            ],
        )
        .and_then(|header| header.strip_prefix("Bearer "))
        .context("Installed MCP authorization")?
        .to_owned();
        Ok(RunningServer { url, bearer, task })
    }

    fn request(&self, url: &str, method: &str, params: &Value) -> RequestBuilder {
        self.hub
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .body(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())
    }

    async fn call(&self, server: &RunningServer, tool: &str, args: Value) -> Result<Value> {
        let response = self
            .request(
                &server.url,
                "tools/call",
                &json!({"name":tool,"arguments":args}),
            )
            .bearer_auth(&server.bearer)
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::OK,
            "MCP returned {}",
            response.status()
        );
        ensure!(
            !response.headers().contains_key("mcp-session-id"),
            "Unexpected MCP session"
        );
        let data: Value = serde_json::from_slice(&response.bytes().await?)?;
        ensure!(!data.to_string().contains(KEY), "Leaked Hub credential");
        ensure!(data.get("error").is_none(), "MCP error: {data}");
        Ok(data["result"].clone())
    }

    async fn rejection(&self, server: &RunningServer, tool: &str, args: Value) -> Result<String> {
        let response = self.call(server, tool, args.clone()).await?;
        assert_eq!(response["isError"], true, "{tool}: {args}");
        assert!(!response.to_string().contains("sig="), "{tool}: {args}");
        let message = response["content"][0]["text"]
            .as_str()
            .context("missing error message")?;
        Ok(message.to_owned())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.fake_hub.abort();
    }
}

#[tokio::test]
async fn caller_bearer_selects_paid_key_on_shared_endpoint() -> Result<()> {
    let f = Fixture::new().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let mut server = RunningServer {
        url: format!("http://{addr}/mcp"),
        bearer: "local-codex".into(),
        task: tokio::spawn(server::serve(
            listener,
            addr,
            f.hub.clone(),
            vec![
                ("local-codex".into(), Some(key(KEY))),
                ("local-claude".into(), Some(key("fixture-claude"))),
            ],
        )),
    };
    let args = json!({"model":OR_MODEL,"prompt":"river"});
    let first =
        f.call(&server, "video_create", args.clone()).await?["structuredContent"]["job"].clone();
    server.bearer = "local-claude".into();
    let second = f.call(&server, "video_create", args).await?["structuredContent"]["job"].clone();
    assert_eq!(first["key_id"], fingerprint(KEY));
    assert_eq!(second["key_id"], fingerprint("fixture-claude"));
    let denied = f
        .call(&server, "video_result", json!({"job":first}))
        .await?;
    assert_eq!(denied["isError"], true);
    let requests = f.requests.lock().expect("requests");
    let auth: Vec<_> = requests
        .iter()
        .filter(|r| r.path == OPENROUTER)
        .map(|r| r.auth.as_deref())
        .collect();
    assert_eq!(
        auth,
        [
            Some("Bearer fixture-upstream-secret"),
            Some("Bearer fixture-claude")
        ]
    );
    assert!(!requests.iter().any(|r| r.path.ends_with("/job-1")));
    server.task.abort();
    Ok(())
}

#[tokio::test]
async fn both_providers_fields_and_resume_across_restart() -> Result<()> {
    let fixture = Fixture::new().await?;
    let first = fixture.start(Some(key(KEY))).await?;
    let catalog = fixture.call(&first, "video_models", json!({})).await?;
    let models = catalog["structuredContent"]["models"]
        .as_array()
        .context("models")?;
    assert_eq!(models.len(), 7);
    let routed = models.iter().find(|m| m["id"] == ROUTED_MODEL);
    assert_eq!(routed.context("routed")?["provider"], "openrouter");
    let model = models
        .iter()
        .find(|m| m["id"] == OR_MODEL)
        .context("model")?;
    assert_eq!(model["min_rub_per_second"], 1.0);
    assert_eq!(model["max_rub_per_second"], 2.5);
    let fields = json!({"duration":5,"generate_audio":false,"seed":0,"nested":[null,{"a":[1,2.25]}],
        "provider":{"options":{"example":{"guidance_scale":4.5}}},"frame_images":[{"image_url":{"url":"data:image/png;base64,AAAA"},"frame_type":"first_frame","type":"image_url"}]});
    let first_job = fixture
        .call(
            &first,
            "video_create",
            json!({"model":OR_MODEL,"prompt":"river","fields":fields}),
        )
        .await?["structuredContent"]["job"]
        .clone();
    let fal_fields = json!({"image_url":"data:image/png;base64,AAAA","extra":{"a":null},"seed":0,"generate_audio":false});
    let fal_job = fixture
        .call(
            &first,
            "video_create",
            json!({"model":FAL_MODEL,"prompt":"waves","fields_json":fal_fields.to_string()}),
        )
        .await?["structuredContent"]["job"]
        .clone();
    assert_eq!(first_job["id"], "job-1");
    assert_eq!(fal_job["id"], "f-1");
    let pending = fixture
        .call(&first, "video_result", json!({"job":first_job}))
        .await?;
    assert_eq!(pending["structuredContent"]["status"], "in_progress");
    first.task.abort();
    let _ = first.task.await;
    let second = fixture.start(Some(key(KEY))).await?;
    assert_ne!(first.bearer, second.bearer);
    assert_eq!(
        fixture
            .request(&second.url, "tools/list", &json!({}))
            .bearer_auth(&first.bearer)
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let completed = fixture
        .call(&second, "video_result", json!({"job":first_job,"index":1}))
        .await?["structuredContent"]
        .clone();
    assert_eq!(completed["cost_rub"], 6.5);
    let path = Path::new(completed["path"].as_str().context("OpenRouter file")?);
    assert!(path.starts_with(fixture.dir.path()));
    assert_eq!(std::fs::read(path)?, MP4);
    let fal = fixture
        .call(&second, "video_result", json!({"job":fal_job}))
        .await?["structuredContent"]
        .clone();
    assert_eq!(
        std::fs::read(fal["path"].as_str().context("fal file")?)?,
        MP4
    );
    let link = fixture
        .call(
            &second,
            "video_result",
            json!({"job":fal_job,"download":false}),
        )
        .await?;
    assert!(
        link["structuredContent"]["url"]
            .as_str()
            .context("signed URL")?
            .ends_with("/content?t=fixture")
    );
    let records = fixture.requests.lock().expect("requests");
    let submitted: Vec<_> = records.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(submitted.len(), 2);
    let mut expected = fields;
    expected["model"] = json!(OR_MODEL);
    expected["prompt"] = json!("river");
    assert_eq!(submitted[0].body, expected);
    let mut expected = fal_fields;
    expected["prompt"] = json!("waves");
    assert_eq!(submitted[1].body, expected);
    assert!(
        submitted
            .iter()
            .all(|r| r.auth.as_deref() == Some("Bearer fixture-upstream-secret"))
    );
    Ok(())
}

#[tokio::test]
async fn validates_before_billing_and_confines_credentials() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let unauthorized = fixture.hub.client.post(&server.url).send().await?;
    assert_eq!(unauthorized.status(), 401);
    for (header, value) in [
        ("Origin", "https://elsewhere.example"),
        ("Host", "hub.coreinfra.ai"),
    ] {
        assert!(
            fixture
                .request(&server.url, "tools/list", &json!({}))
                .bearer_auth(&server.bearer)
                .header(header, value)
                .send()
                .await?
                .status()
                .is_client_error()
        );
    }
    assert!(fixture.requests.lock().expect("requests").is_empty());
    for extra in [
        json!({"fields":{"prompt":"changed"}}),
        json!({"fields":{"model":"other"}}),
        json!({"fields_json":"[]"}),
        json!({"fields":{},"fields_json":"{}"}),
        json!({"fields_json":"{"}),
        json!({"url":"https://elsewhere.example"}),
    ] {
        let mut args = json!({"model":OR_MODEL,"prompt":"river"});
        args.as_object_mut()
            .expect("args")
            .extend(extra.as_object().expect("extra").clone());
        assert_eq!(
            fixture.call(&server, "video_create", args).await?["isError"],
            true
        );
    }
    assert!(
        !fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .any(|r| r.method == "POST")
    );
    for prompt in ["redirect", "reject"] {
        assert_eq!(
            fixture
                .call(
                    &server,
                    "video_create",
                    json!({"model":OR_MODEL,"prompt":prompt})
                )
                .await?["isError"],
            true
        );
    }
    let mut job = json!({"id":"f-1","provider":"fal","model":FAL_MODEL,"key_id":fingerprint(KEY)});
    for (k, v) in [
        ("key_id", "different"),
        ("model", "../hub/account"),
        ("id", "../admins"),
    ] {
        let mut invalid = job.clone();
        invalid[k] = json!(v);
        assert_eq!(
            fixture
                .call(&server, "video_result", json!({"job":invalid}))
                .await?["isError"],
            true
        );
    }
    job["id"] = json!("bad-link");
    assert_eq!(
        fixture
            .call(&server, "video_result", json!({"job":job}))
            .await?["isError"],
        true
    );
    let records = fixture.requests.lock().expect("requests");
    assert_eq!(records.iter().filter(|r| r.method == "POST").count(), 2);
    assert!(
        !records
            .iter()
            .any(|r| r.path.contains("forbidden") || r.path.contains("admins"))
    );
    Ok(())
}

#[test]
fn claude_headers_rotate_with_the_listener_and_are_revoked_on_disable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let headers = temp.path().join("wizard/video-mcp-headers.json");
    let sync = |next| install::sync_headers(&headers, next);
    for grant in ["first-test-grant", "second-test-grant"] {
        sync(Some(grant))?;
        let published: Value = serde_json::from_slice(&std::fs::read(&headers)?)?;
        assert_eq!(
            published,
            json!({"Authorization": format!("Bearer {grant}")})
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&headers)?.permissions().mode() & 0o777,
                0o600
            );
        }
    }
    sync(None)?;
    assert!(!headers.exists());
    Ok(())
}

#[test]
fn install_upgrade_disable_and_collisions() -> Result<()> {
    use std::fs;
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let skill = dir.path().join("skills/coreinfra-video");
    let source = skill.join("SKILL.md");
    let original = concat!(
        "# keep this\n[shell_environment_policy.filters]\n",
        "coreinfra_api_key = 'exclude'\n\n",
        "[mcp_servers.other]\nurl = 'https://elsewhere.example'\n",
    );
    fs::write(&config, original)?;
    install::sync_at(&config, None, Some(LOCAL))?;
    let initial = fs::read_to_string(&config)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&config)?.permissions().mode() & 0o077, 0);
    }
    assert!(initial.starts_with(original));
    assert!(!initial.contains("COREINFRA_API_KEY") && !initial.contains(KEY));
    let bundled = fs::read_to_string(&source)?;
    fs::write(skill.join("my-notes"), "custom")?;
    install::sync_at(&config, Some(LOCAL), Some(LOCAL))?;
    assert_eq!(fs::read_to_string(&config)?, initial);
    let manifest = skill.join(".wizard-managed.json");
    let mut hashes: Value = serde_json::from_str(&fs::read_to_string(&manifest)?)?;
    fs::write(&source, "old bundled file")?;
    hashes["SKILL.md"] = json!(fingerprint("old bundled file"));
    fs::write(manifest, hashes.to_string())?;
    install::sync_at(&config, Some(LOCAL), Some(LOCAL))?;
    assert_eq!(fs::read_to_string(&source)?, bundled);
    fs::write(&source, "user changes")?;
    assert!(install::sync_at(&config, Some(LOCAL), Some(LOCAL)).is_err());
    install::sync_at(&config, Some(LOCAL), None)?;
    assert_eq!(fs::read_to_string(&source)?, "user changes");
    assert!(skill.join("my-notes").exists());
    assert_eq!(fs::read_to_string(&config)?, original);
    let other_dir = tempfile::tempdir()?;
    let config = other_dir.path().join("config.toml");
    let foreign = "[mcp_servers.coreinfra_media]\nurl='https://other.example'\n";
    fs::write(&config, foreign)?;
    assert!(install::sync_at(&config, None, Some(LOCAL)).is_err());
    assert_eq!(fs::read_to_string(config)?, foreign);
    assert!(!other_dir.path().join("skills").exists());
    let fresh = tempfile::tempdir()?;
    let config = fresh.path().join("config.toml");
    install::sync_at(&config, None, Some(LOCAL))?;
    assert!(!fs::read_to_string(&config)?.contains("shell_environment_policy"));
    fs::write(
        fresh
            .path()
            .join("skills/coreinfra-video/.wizard-managed.json"),
        "invalid",
    )?;
    assert!(install::sync_at(&config, Some(LOCAL), None).is_err());
    assert!(!fs::read_to_string(config)?.contains(LOCAL));
    Ok(())
}

#[tokio::test]
async fn rotated_connection_and_interrupted_download_fail_closed() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key("replacement-key"))).await?;
    let original = json!({"id":"f-1","provider":"fal","model":FAL_MODEL,"key_id":fingerprint(KEY)});
    let response = fixture
        .call(&server, "video_result", json!({"job":original}))
        .await?;
    assert_eq!(response["isError"], true);
    assert!(fixture.requests.lock().expect("requests").is_empty());

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let broken = tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let (mut stream, _) = listener.accept().await?;
        let mut buf = [0u8; 1024];
        let count = stream.read(&mut buf).await?;
        assert!(count > 0);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 1000\r\n\r\npartial").await?;
        stream.shutdown().await
    });
    let response = fixture
        .hub
        .client
        .get(format!("http://{addr}/content"))
        .send()
        .await?;
    let dir = fixture.dir.path().join("truncated-download");
    assert!(save_video(&dir, response).await.is_err());
    broken.await??;
    assert_eq!(std::fs::read_dir(dir)?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn installation_and_catalog_work_without_hub_credentials() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(None).await?;
    assert!(
        fixture
            .dir
            .path()
            .join("profile/skills/coreinfra-video/SKILL.md")
            .is_file()
    );
    let catalog = fixture.call(&server, "video_models", json!({})).await?;
    assert_eq!(
        catalog["structuredContent"]["models"]
            .as_array()
            .context("models")?
            .len(),
        7
    );
    let missing = fixture
        .call(
            &server,
            "video_create",
            json!({"model":"unknown","prompt":"river"}),
        )
        .await?;
    assert_eq!(missing["isError"], true);
    // The image catalog is free as well; image_create needs the key.
    let images = fixture.call(&server, "image_models", json!({})).await?;
    assert_eq!(images["structuredContent"]["models"][0]["id"], IMAGE_MODEL);
    let generation = fixture
        .call(
            &server,
            "image_create",
            json!({"model":IMAGE_MODEL,"prompt":"river"}),
        )
        .await?;
    assert_eq!(generation["isError"], true);
    let generation = fixture
        .call(
            &server,
            "video_create",
            json!({"model":OR_MODEL,"prompt":"river"}),
        )
        .await?;
    assert_eq!(generation["isError"], true);
    assert!(
        fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .all(|r| r.method == "GET" && r.auth.is_none())
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires WIZARD_VIDEO_TEST_CODEX, Python and access to the public Hub catalog"]
async fn codex_skill_lists_public_media_models() -> Result<()> {
    let _ = crate::hub::install_crypto_provider();
    let dir = tempfile::tempdir()?;
    let profile = dir.path().join("codex");
    let config = profile.join("config.toml");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let server = server::start(listener, MediaHub::new()?, None, move |bearer| {
        install::sync_at(&config, None, Some(bearer))?;
        // Verify the production registration, then point this isolated profile at its own listener.
        let mut doc = toml::read(&config)?;
        let key = ["mcp_servers", "coreinfra_media", "url"];
        ensure!(
            toml::get_string(&doc, &key) == Some(URL),
            "Wrong installed media endpoint"
        );
        toml::set_value(&mut doc, &key, url)?;
        std::fs::write(config, doc.to_string())?;
        Ok(())
    })
    .await?;
    let python = std::env::var_os("WIZARD_VIDEO_TEST_PYTHON")
        .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media_catalog_e2e.py");
    let mut client = tokio::process::Command::new(python)
        .args(["-E", "-B"])
        .arg(script)
        .arg(&profile)
        .current_dir(dir.path())
        .kill_on_drop(true)
        .spawn()?;
    let status = tokio::time::timeout(Duration::from_secs(120), client.wait()).await??;
    server.abort();
    let _ = server.await;
    ensure!(
        status.success(),
        "Codex skill/catalog E2E failed ({status})"
    );
    Ok(())
}

#[tokio::test]
async fn failed_registration_releases_the_listener_and_preserves_a_foreign_server() -> Result<()> {
    let fixture = Fixture::new().await?;
    let config = fixture.dir.path().join("config.toml");
    let foreign = "[mcp_servers.coreinfra_media]\nurl = 'https://other.example'\n";
    std::fs::write(&config, foreign)?;
    let register_path = config.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let result = server::start(
        listener,
        fixture.hub.clone(),
        Some(key(KEY)),
        move |bearer| install::sync_at(&register_path, None, Some(bearer)),
    )
    .await;
    assert!(result.is_err());
    let _new_listener = TcpListener::bind(addr).await?;
    assert_eq!(std::fs::read_to_string(config)?, foreign);
    assert!(!fixture.dir.path().join("skills").exists());
    Ok(())
}

#[tokio::test]
#[ignore = "requires WIZARD_VIDEO_TEST_PYTHON with mcp and WIZARD_VIDEO_TEST_CODEX pointing to a Codex app-server binary"]
async fn native_and_python_clients() -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    let fixture = Fixture::new().await?;
    let profile = fixture.dir.path().join("profile");
    let path = profile.join("config.toml");
    std::fs::create_dir(&profile)?;
    let dotenv = "COREINFRA_API_KEY=unrelated-codex-fixture-key\n";
    std::fs::write(profile.join(".env"), dotenv)?;
    std::fs::write(
        &path,
        "[shell_environment_policy]\nexclude = ['WIZARD_VIDEO_TEST_FILTER', 'COREINFRA_API_KEY']\n",
    )?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media_clients.py");
    let mut clients = tokio::process::Command::new(std::env::var("WIZARD_VIDEO_TEST_PYTHON")?)
        .arg(script)
        .arg(&profile)
        .current_dir(fixture.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = BufReader::new(clients.stdout.take().context("client output")?).lines();
    let ready = tokio::time::timeout(Duration::from_secs(60), output.next_line()).await??;
    ensure!(
        ready.as_deref() == Some("codex-ready"),
        "Codex did not start"
    );

    // Install while Codex is running. Only the test listener's port is ephemeral.
    let server = fixture.start(Some(key(KEY))).await?;
    let config = std::fs::read_to_string(&path)?;
    assert!(config.contains(URL) && !config.contains(KEY));
    std::fs::write(&path, config.replace(URL, &server.url))?;
    clients
        .stdin
        .take()
        .context("client input")?
        .write_all(b"installed\n")
        .await?;
    let status = tokio::time::timeout(Duration::from_secs(90), clients.wait()).await??;
    ensure!(status.success(), "external client test failed");
    assert_eq!(std::fs::read_to_string(profile.join(".env"))?, dotenv);
    let requests = fixture.requests.lock().expect("requests");
    let video_bodies: Vec<_> = requests
        .iter()
        .filter(|r| {
            r.method == "POST"
                && r.path != audio::SPEECH
                && r.path != audio::TRANSCRIPTIONS
                && r.path != images::IMAGES
        })
        .map(|r| &r.body)
        .collect();
    assert_eq!(video_bodies.len(), 2);
    assert_eq!(
        video_bodies[0],
        &json!({"model":OR_MODEL,"prompt":"native client",
            "input_references":[{"type":"video_url","video_url":{"url":"https://example.com/clip.mp4?sig=ab%2Bc"}}],
            "provider":{"options":{"test":{"seed":0,"flag":false,"values":[null,2.75]}}}})
    );
    assert_eq!(
        video_bodies[1],
        &json!({"prompt":"python client","image_url":"data:image/png;base64,AAAA","extra":[false,null,3]})
    );
    assert!(requests.iter().any(|r| r.method == "POST"
        && r.path == audio::SPEECH
        && r.body["input"] == "python speech"));
    assert!(requests.iter().any(|r| r.method == "POST"
        && r.path == audio::TRANSCRIPTIONS
        && r.body == json!({"model":STT_MODEL,"input_audio":{"url":"https://example.com/audio?sig=ab%2Bc"}})));
    assert!(requests.iter().any(|r| r.method == "POST"
        && r.path == images::IMAGES
        && r.body["prompt"] == "python image"));
    Ok(())
}

#[tokio::test]
#[ignore = "contacts the public read-only CoreInfra Hub price catalog"]
async fn public_media_catalog() -> Result<()> {
    let _ = crate::hub::install_crypto_provider();
    let models = MediaHub::new()?.models().await?;
    ensure!(!models.is_empty(), "Hub returned no video models");
    let fal = models
        .values()
        .filter(|m| m.provider == Provider::Fal)
        .count();
    println!(
        "Live public catalog: {} OpenRouter and {fal} fal video models",
        models.len() - fal
    );
    let hub = MediaHub::new()?;
    let speech = hub
        .speech_models(serde_json::from_value(json!({}))?)
        .await?;
    let speech = speech["models"].as_array().context("speech models")?;
    ensure!(!speech.is_empty(), "Hub returned no speech models");
    let first = speech[0]["id"].as_str().context("speech model ID")?;
    let detail = hub
        .speech_models(serde_json::from_value(json!({"model":first}))?)
        .await?;
    ensure!(
        detail["model"]["id"] == first,
        "Speech detail ID did not match {first}"
    );
    let params = detail["model"]["supported_parameters"]
        .as_object()
        .context("Hub returned no speech parameters")?;
    ensure!(
        !params.is_empty(),
        "Hub returned empty speech parameters for {first}"
    );
    let transcription = hub.transcription_models().await?;
    let transcription = transcription["models"]
        .as_array()
        .context("transcription models")?;
    ensure!(
        !transcription.is_empty(),
        "Hub returned no transcription models"
    );
    println!(
        "Live public catalog: {} speech and {} transcription models",
        speech.len(),
        transcription.len()
    );
    let images = hub.image_models().await?;
    let images = images["models"].as_array().context("image models")?;
    ensure!(!images.is_empty(), "Hub returned no image models");
    println!("Live public catalog: {} image models", images.len());
    Ok(())
}

fn extension(saved: &Value) -> Option<&str> {
    Path::new(saved["path"].as_str()?).extension()?.to_str()
}

fn posts(fixture: &Fixture, path: &str) -> Vec<Value> {
    fixture
        .requests
        .lock()
        .expect("requests")
        .iter()
        .filter(|r| r.method == "POST" && r.path == path)
        .map(|r| r.body.clone())
        .collect()
}

/// Every entry of a directory with the content of its files. Links are listed, not followed.
fn folder_content(directory: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in std::fs::read_dir(directory).expect("media folder") {
        let entry = entry.expect("directory entry");
        let content = entry
            .file_type()
            .expect("file type")
            .is_file()
            .then(|| std::fs::read(entry.path()).expect("file content"));
        entries.insert(entry.file_name().to_string_lossy().into_owned(), content);
    }
    entries
}

/// Whether `directory` holds a temporary file that never got its final name.
fn has_part(directory: &Path) -> bool {
    folder_content(directory).keys().any(|name| {
        Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("part"))
    })
}

#[test]
fn downloads_share_one_media_directory() -> Result<()> {
    let _ = crate::hub::install_crypto_provider();
    let hub = MediaHub::new()?;
    let dir = hub.output_dir.context("Downloads directory")?;
    assert!(dir.ends_with("CoreInfra Media"));
    Ok(())
}

#[tokio::test]
async fn speech_catalog_joins_prices_and_details_validate_the_model() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(None).await?;
    let tools = fixture
        .request(&server.url, "tools/list", &json!({}))
        .bearer_auth(&server.bearer)
        .send()
        .await?;
    let tools: Value = serde_json::from_slice(&tools.bytes().await?)?;
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .context("tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "video_models",
            "video_create",
            "video_result",
            "speech_models",
            "speech_create",
            "transcription_models",
            "transcription_create",
            "image_models",
            "image_create",
            "file_upload"
        ]
    );
    let tools = tools["result"]["tools"].as_array().context("tools")?;
    for field in [
        "image_path",
        "image_url",
        "video_path",
        "video_url",
        "video_job",
        "video_index",
    ] {
        assert!(tools[1]["inputSchema"]["properties"][field].is_object());
    }
    assert!(tools[6]["inputSchema"]["properties"]["audio_url"].is_object());
    // The speech tool alone shows a complete, tagged reference entry.
    assert_eq!(tools[4]["name"], "speech_create");
    for text in [
        &tools[4]["description"],
        &tools[4]["inputSchema"]["properties"]["fields"]["description"],
    ] {
        let text = text.as_str().context("text")?;
        assert!(
            text.contains(r#"{"type":"input_audio","input_audio":{"url":"https://"#),
            "{text}"
        );
    }
    // Both image tools carry their annotations.
    assert_eq!(tools[7]["annotations"]["readOnlyHint"], true);
    assert_eq!(tools[8]["annotations"]["readOnlyHint"], false);
    assert_eq!(tools[8]["annotations"]["idempotentHint"], false);
    // The schema of `image_create` says that `n` is from 1 to 4, as the tool does.
    let n = &tools[8]["inputSchema"]["properties"]["n"];
    assert_eq!(n["minimum"], 1);
    assert_eq!(n["maximum"], 4);

    let list =
        fixture.call(&server, "speech_models", json!({})).await?["structuredContent"].clone();
    assert_eq!(
        list["models"][0],
        json!({"id":TTS_MODEL,"name":"Example: Voice","response_formats":["mp3","pcm"],
            "voice_count":3,"speed":{"min":0.5,"max":2},"parameters":["response_format","speed","voice"],
            "min_rub_per_1k_characters":2.5,"max_rub_per_1k_characters":5.0})
    );
    assert_eq!(list["models"][1]["id"], "example/unpriced");
    assert!(list["models"][1]["max_rub_per_1k_characters"].is_null());
    // The compact list leaves voice names to the per-model detail.
    assert!(!list.to_string().contains("alice"));

    let detail = fixture
        .call(&server, "speech_models", json!({"model":TTS_MODEL}))
        .await?["structuredContent"]["model"]
        .clone();
    assert_eq!(detail["id"], TTS_MODEL);
    assert_eq!(detail["description"], "Fixture speech model");
    assert_eq!(
        detail["input_modalities"],
        json!([{"type":"text","turns":"optional"}])
    );
    assert_eq!(
        detail["supported_parameters"]["voice"]["values"],
        json!(["alice", "bob", "carol"])
    );
    assert_eq!(detail["max_rub_per_1k_characters"], 5.0);
    // The detail shows that a model takes reference audio and that this excludes `voice`.
    let clone = fixture
        .call(&server, "speech_models", json!({"model":CLONE_MODEL}))
        .await?["structuredContent"]["model"]
        .clone();
    assert_eq!(
        clone["input_modalities"][1]["supported_inputs"]["references"]["max"],
        1
    );
    assert_eq!(
        clone["supported_parameters"]["voice"]["references"],
        "excluded"
    );

    let before = fixture.requests.lock().expect("requests").len();
    for model in [
        "../hub",
        "example",
        "example/voice/extra",
        "example/..",
        "/voice",
        "a b/c",
    ] {
        let invalid = fixture
            .call(&server, "speech_models", json!({"model":model}))
            .await?;
        assert_eq!(invalid["isError"], true, "{model}");
    }
    assert_eq!(fixture.requests.lock().expect("requests").len(), before);
    Ok(())
}

#[tokio::test]
async fn speech_is_saved_without_overwriting_and_never_streams() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    let references = json!([{"type":"input_audio","input_audio":{"url":SIGNED_URL}}]);
    let args = json!({"model":TTS_MODEL,"input":"Привет","voice":"alice","speed":1.25,
        "fields":{"instructions":"calm","provider":{"options":{"coreinfra":{"seed":0}}},"input_references":references}});
    let first =
        fixture.call(&server, "speech_create", args.clone()).await?["structuredContent"].clone();
    let second = fixture.call(&server, "speech_create", args).await?["structuredContent"].clone();
    for saved in [&first, &second] {
        let path = Path::new(saved["path"].as_str().context("speech path")?);
        assert!(path.starts_with(&downloads));
        let name = path.file_name().and_then(|n| n.to_str()).context("name")?;
        assert!(
            name.starts_with("speech-") && extension(saved) == Some("mp3"),
            "{name}"
        );
        assert_eq!(std::fs::read(path)?, MP3);
        assert_eq!(saved["content_type"], "audio/mpeg");
        assert_eq!(saved["size_bytes"], MP3.len());
    }
    assert_ne!(first["path"], second["path"]);
    let pcm = fixture
        .call(
            &server,
            "speech_create",
            json!({"model":TTS_MODEL,"input":"raw","response_format":"pcm"}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(extension(&pcm), Some("pcm"));
    assert_eq!(pcm["content_type"], "audio/pcm");
    let octet = fixture
        .call(
            &server,
            "speech_create",
            json!({"model":TTS_MODEL,"input":"octet","response_format":"mp3"}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(extension(&octet), Some("mp3"));
    // Unknown caller format names never become file extensions on binary responses.
    let unknown_ext = fixture
        .call(
            &server,
            "speech_create",
            json!({"model":TTS_MODEL,"input":"octet","response_format":"exe"}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(extension(&unknown_ext), Some("bin"));
    // A tagged reference URL without a voice, for a model whose references exclude `voice`.
    let cloned = fixture
        .call(
            &server,
            "speech_create",
            json!({"model":CLONE_MODEL,"input":"Привет","fields":{"input_references":references}}),
        )
        .await?;
    assert_eq!(extension(&cloned["structuredContent"]), Some("mp3"));
    assert!(!cloned.to_string().contains("sig="));
    assert!(
        posts(&fixture, audio::SPEECH)
            .contains(&json!({"model":CLONE_MODEL,"input":"Привет","input_references":references}))
    );
    // Multi-speaker turns serialize into the upstream `input` array.
    let dialogue = fixture
        .call(
            &server,
            "speech_create",
            json!({"model":TTS_MODEL,"turns":[
                {"text":"Привет","voice":"alice","instructions":"warm"},
                {"text":"Пока","voice":"bob"}
            ]}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(extension(&dialogue), Some("mp3"));
    let bodies = posts(&fixture, audio::SPEECH);
    assert_eq!(
        bodies[0],
        json!({"instructions":"calm","provider":{"options":{"coreinfra":{"seed":0}}},"input_references":references,
            "model":TTS_MODEL,"input":"Привет","voice":"alice","speed":1.25})
    );
    assert_eq!(
        bodies.last(),
        Some(&json!({"model":TTS_MODEL,"input":[
            {"text":"Привет","voice":"alice","instructions":"warm"},
            {"text":"Пока","voice":"bob"}
        ]}))
    );
    assert!(
        fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .filter(|r| r.path == audio::SPEECH)
            .all(|r| r.auth.as_deref() == Some("Bearer fixture-upstream-secret"))
    );

    let submitted = bodies.len();
    for invalid in [
        json!({"model":TTS_MODEL,"input":"x","fields":{"stream":true}}),
        json!({"model":TTS_MODEL,"input":"x","fields_json":"{\"stream_format\":\"sse\"}"}),
        json!({"model":TTS_MODEL,"input":"x","fields":{"voice":"bob"}}),
        json!({"model":TTS_MODEL,"input":"x","fields":{"model":"other/model"}}),
        json!({"model":TTS_MODEL,"input":"x","fields":{},"fields_json":"{}"}),
        json!({"model":TTS_MODEL,"input":"  "}),
        json!({"model":TTS_MODEL}),
        json!({"model":TTS_MODEL,"input":"x","turns":[{"text":"y","voice":"alice"}]}),
        json!({"model":TTS_MODEL,"turns":[]}),
        json!({"model":TTS_MODEL,"turns":[{"text":" ","voice":"alice"}]}),
        json!({"model":"../hub","input":"x"}),
        json!({"model":TTS_MODEL,"input":"x","response_format":"../mp3"}),
        json!({"model":TTS_MODEL,"input":"x","speed":-1}),
        json!({"model":TTS_MODEL,"input":"x","path":"/tmp/out.mp3"}),
    ] {
        let response = fixture
            .call(&server, "speech_create", invalid.clone())
            .await?;
        assert_eq!(response["isError"], true, "{invalid}");
    }
    assert_eq!(posts(&fixture, audio::SPEECH).len(), submitted);

    let files = std::fs::read_dir(&downloads)?.count();
    for input in ["html", "json", "empty"] {
        let response = fixture
            .call(
                &server,
                "speech_create",
                json!({"model":TTS_MODEL,"input":input}),
            )
            .await?;
        assert_eq!(response["isError"], true, "{input}");
    }
    // Rejected responses leave neither audio nor partial files behind.
    assert_eq!(std::fs::read_dir(&downloads)?.count(), files);

    let unkeyed = fixture.start(None).await?;
    let missing = fixture
        .call(
            &unkeyed,
            "speech_create",
            json!({"model":TTS_MODEL,"input":"x"}),
        )
        .await?;
    assert_eq!(missing["isError"], true);
    assert_eq!(posts(&fixture, audio::SPEECH).len(), submitted + 3);
    Ok(())
}

#[tokio::test]
async fn transcription_sends_inline_audio_and_returns_json() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let models = fixture
        .call(&server, "transcription_models", json!({}))
        .await?["structuredContent"]["models"]
        .clone();
    assert_eq!(
        models,
        json!([{"id":STT_MODEL,"name":"Scribe","min_rub_per_minute":0.6,"max_rub_per_minute":0.6}])
    );

    let audio = STANDARD.encode(b"RIFF fixture wav");
    let result = fixture
        .call(
            &server,
            "transcription_create",
            json!({"model":STT_MODEL,"audio_base64":audio,"format":"WAV","language":"ru",
                "prompt":"CoreInfra","fields_json":"{\"temperature\":0}"}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(result["text"], "привет");
    assert_eq!(result["usage"], json!({"cost_rub":0.25,"seconds":3}));
    assert_eq!(result["cost_rub"], 0.25);
    let verbose = fixture
        .call(
            &server,
            "transcription_create",
            json!({"model":STT_MODEL,"audio_base64":format!("data:audio/mpeg;base64,{audio}"),
                "format":"mp3","response_format":"verbose_json",
                "fields":{"provider":{"only":["coreinfra"]}}}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(verbose["text"], "привет");
    assert_eq!(
        verbose["segments"],
        json!([{"start":0.0,"end":1.0,"text":"привет"}])
    );

    let bodies = posts(&fixture, audio::TRANSCRIPTIONS);
    assert_eq!(
        bodies[0],
        json!({"temperature":0,"model":STT_MODEL,"input_audio":{"data":audio,"format":"wav"},
            "language":"ru","prompt":"CoreInfra"})
    );
    assert_eq!(
        bodies[1]["input_audio"],
        json!({"data":audio,"format":"mp3"})
    );
    assert_eq!(bodies[1]["provider"], json!({"only":["coreinfra"]}));

    // Audio files inside the media folder can be transcribed directly via audio_path.
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    std::fs::write(downloads.join("clip.m4a"), b"RIFF fixture wav")?;
    let outside = fixture.dir.path().join("outside.wav");
    std::fs::write(&outside, b"RIFF fixture wav")?;
    let from_path = fixture
        .call(
            &server,
            "transcription_create",
            json!({"model":STT_MODEL,"audio_path":"clip.m4a"}),
        )
        .await?["structuredContent"]
        .clone();
    assert_eq!(from_path["text"], "привет");
    assert_eq!(
        posts(&fixture, audio::TRANSCRIPTIONS)[2]["input_audio"],
        json!({"data":audio,"format":"m4a"})
    );

    for invalid in [
        json!({"model":STT_MODEL,"audio_base64":"not base64!","format":"wav"}),
        json!({"model":STT_MODEL,"audio_base64":"","format":"wav"}),
        json!({"model":STT_MODEL,"audio_base64":audio}),
        json!({"model":STT_MODEL,"audio_base64":audio,"audio_path":"clip.m4a","format":"wav"}),
        json!({"model":STT_MODEL,"audio_path":outside}),
        json!({"model":STT_MODEL,"audio_path":"../outside.wav"}),
        json!({"model":STT_MODEL,"audio_path":"missing.wav"}),
        json!({"model":STT_MODEL,"audio_base64":audio,"format":"../wav"}),
        json!({"model":STT_MODEL,"audio_base64":audio,"format":"wav","fields":{"input_audio":{}}}),
        json!({"model":STT_MODEL,"audio_base64":audio,"format":"wav","fields":{"audio_path":"clip.m4a"}}),
        json!({"model":STT_MODEL,"audio_base64":audio,"format":"wav","fields":{"stream":true}}),
        json!({"model":STT_MODEL,"audio_base64":audio,"format":"wav","fields_json":"[]"}),
        json!({"model":STT_MODEL,"path":"/etc/passwd","format":"wav"}),
        json!({"model":"whisper","audio_base64":audio,"format":"wav"}),
    ] {
        let response = fixture
            .call(&server, "transcription_create", invalid.clone())
            .await?;
        assert_eq!(response["isError"], true, "{invalid}");
    }
    assert_eq!(posts(&fixture, audio::TRANSCRIPTIONS).len(), 3);
    Ok(())
}

#[tokio::test]
async fn transcription_forwards_audio_url_without_a_media_directory() -> Result<()> {
    let mut fixture = Fixture::new().await?;
    fixture.hub.output_dir = None;
    let server = fixture.start(Some(key(KEY))).await?;
    let result = fixture
        .call(
            &server,
            "transcription_create",
            json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"language":"ru",
                "fields_json":r#"{"temperature":0}"#}),
        )
        .await?;
    assert_eq!(result["structuredContent"]["text"], "привет");
    assert!(!result.to_string().contains("sig="));
    let formatted = fixture
        .call(
            &server,
            "transcription_create",
            json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"format":"WAV"}),
        )
        .await?;
    assert_eq!(formatted["structuredContent"]["text"], "привет");
    for invalid in [
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"audio_path":"clip.m4a"}),
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"audio_base64":"AAAA","format":"wav"}),
        json!({"model":STT_MODEL,"audio_url":"file:///tmp/clip.wav?sig=secret"}),
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"format":"../wav"}),
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"fields":{"input_audio":{}}}),
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"fields":{"audio_url":SIGNED_URL}}),
        json!({"model":STT_MODEL,"audio_url":SIGNED_URL,"fields":{"format":"wav"}}),
    ] {
        fixture
            .rejection(&server, "transcription_create", invalid)
            .await?;
    }
    assert_eq!(
        posts(&fixture, audio::TRANSCRIPTIONS),
        [
            json!({"model":STT_MODEL,"input_audio":{"url":SIGNED_URL},"language":"ru","temperature":0}),
            json!({"model":STT_MODEL,"input_audio":{"url":SIGNED_URL,"format":"wav"}}),
        ]
    );
    Ok(())
}

#[test]
fn media_urls_require_an_absolute_http_url_and_do_not_echo_secrets() -> Result<()> {
    for url in [SIGNED_URL, "HTTP://example.com:8080/a%20b"] {
        assert_eq!(media_url(url.into(), "video_url")?, url);
    }
    for url in [
        "",
        "clip.mp4",
        "//example.com/clip.mp4",
        "https:example.com",
        "https:///clip.mp4",
        "https://example.com/a b",
        "https://example.com/\nclip.mp4",
        "https://example.com:99999/",
        "https://user:secret@example.com/",
        "file:///tmp/video.mp4",
        "data:video/mp4;base64,AAAA",
    ] {
        let error = media_url(url.into(), "video_url").expect_err("invalid URL");
        assert!(error.to_string().contains("video_url"));
        assert!(!error.to_string().contains("secret"));
    }
    Ok(())
}

#[tokio::test]
async fn openrouter_video_rejects_audio_before_billing() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let url = format!("{}{}/file-1", crate::hub::HUB_ORIGIN, uploads::TMP_FILES);
    for args in [
        json!({"model":WAN,"video_url":url,"fields":{"duration":5,"audio":false}}),
        json!({"model":ROUTED_MODEL,"fields_json":r#"{"audio":true}"#}),
        json!({"model":OR_MODEL,"fields":{"audio":false,"generate_audio":true}}),
    ] {
        let message = fixture.rejection(&server, "video_create", args).await?;
        assert!(
            message.contains("fields.audio") && message.contains("fields.generate_audio"),
            "{message}"
        );
    }
    assert!(posts(&fixture, OPENROUTER).is_empty());

    fixture
        .call(
            &server,
            "video_create",
            json!({"model":WAN,"video_url":url,"fields":{"duration":5,"generate_audio":false}}),
        )
        .await?;
    assert_eq!(
        posts(&fixture, OPENROUTER),
        [json!({"model":WAN,"duration":5,"generate_audio":false,
            "input_references":[{"type":"video_url","video_url":{"url":url}}]})]
    );
    fixture
        .call(
            &server,
            "video_create",
            json!({"model":FAL_MODEL,"fields":{"audio":false}}),
        )
        .await?;
    assert_eq!(
        posts(&fixture, &format!("{FAL}/{FAL_MODEL}")),
        [json!({"audio":false})]
    );
    Ok(())
}

#[tokio::test]
async fn video_create_forwards_urls_to_both_providers_without_fetching_them() -> Result<()> {
    let mut fixture = Fixture::new().await?;
    fixture.hub.output_dir = None;
    let server = fixture.start(Some(key(KEY))).await?;
    let media_host = Fixture::new().await?;
    let frame = format!("{}frame?sig=secret", media_host.hub.origin);
    // Both frames of a fal-backed model on the OpenRouter route.
    let two_frames = json!([
        {"type":"image_url","image_url":{"url":frame},"frame_type":"first_frame"},
        {"type":"image_url","image_url":{"url":SIGNED_URL},"frame_type":"last_frame"}]);
    for (args, id) in [
        (
            json!({"model":OR_MODEL,"video_url":SIGNED_URL,"fields_json":r#"{"task":"edit","duration":5}"#}),
            "job-1",
        ),
        (json!({"model":OR_MODEL,"image_url":frame}), "job-1"),
        (
            json!({"model":FAL_MODEL,"image_url":frame,"fields":{"end_image_url":SIGNED_URL}}),
            "f-1",
        ),
        (
            json!({"model":ROUTED_MODEL,"prompt":"morph","fields":{"frame_images":two_frames}}),
            "job-1",
        ),
        (
            json!({"model":ROUTED_MODEL,"prompt":"morph",
                "fields_json":json!({"frame_images":two_frames}).to_string()}),
            "job-1",
        ),
        (
            json!({"model":ROUTED_MODEL,"prompt":"animate","image_url":frame}),
            "job-1",
        ),
    ] {
        let result = fixture.call(&server, "video_create", args).await?;
        assert_eq!(result["structuredContent"]["job"]["id"], id);
        assert!(!result.to_string().contains("sig="));
    }
    assert_eq!(
        posts(&fixture, OPENROUTER),
        [
            json!({"model":OR_MODEL,"task":"edit","duration":5,
                "input_references":[{"type":"video_url","video_url":{"url":SIGNED_URL}}]}),
            json!({"model":OR_MODEL,
                "frame_images":[{"type":"image_url","image_url":{"url":frame},"frame_type":"first_frame"}]}),
            json!({"model":ROUTED_MODEL,"prompt":"morph","frame_images":two_frames}),
            json!({"model":ROUTED_MODEL,"prompt":"morph","frame_images":two_frames}),
            json!({"model":ROUTED_MODEL,"prompt":"animate",
                "frame_images":[{"type":"image_url","image_url":{"url":frame},"frame_type":"first_frame"}]}),
        ]
    );
    assert_eq!(
        posts(&fixture, &format!("{FAL}/{FAL_MODEL}")),
        [json!({"image_url":frame,"end_image_url":SIGNED_URL})]
    );
    assert!(media_host.requests.lock().expect("requests").is_empty());
    Ok(())
}

pub(super) fn mp4_header(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = MP4.to_vec();
    let stsd = bytes
        .windows(4)
        .position(|v| v == b"stsd")
        .expect("MP4 sample description");
    bytes[stsd + 44..stsd + 46].copy_from_slice(&width.to_be_bytes());
    bytes[stsd + 46..stsd + 48].copy_from_slice(&height.to_be_bytes());
    bytes
}

#[tokio::test]
async fn seedance_rejects_small_grok_output_before_resolving_or_submitting() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job = json!({"provider":"openrouter","model":GROK,"id":"small","key_id":fingerprint(KEY)});
    let error = fixture
        .rejection(
            &server,
            "video_create",
            json!({
                "model":SEEDANCE, "video_job":job, "fields":{"duration":4}
            }),
        )
        .await?;
    assert!(
        error.contains("848×480")
            && error.contains("407696")
            && error.contains("No job was submitted."),
        "{error}"
    );
    let requests = fixture.requests.lock().expect("requests");
    assert!(
        requests
            .iter()
            .all(|r| r.method == "GET" && !r.path.contains("/videos/media/"))
    );
    Ok(())
}

#[tokio::test]
async fn video_job_reuses_the_selected_signed_output_privately_across_models() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let created = fixture
        .call(
            &server,
            "video_create",
            json!({"model":GROK,"prompt":"dance"}),
        )
        .await?;
    let job = &created["structuredContent"]["job"];
    let pending = fixture
        .rejection(
            &server,
            "video_create",
            json!({"model":SEEDANCE,"video_job":job}),
        )
        .await?;
    assert!(pending.contains("completed"));
    let finished = fixture
        .call(&server, "video_result", json!({"job":job,"download":false}))
        .await?;
    assert_eq!(finished["structuredContent"]["has_reference_link"], true);
    assert!(!finished.to_string().contains("/videos/media/"));

    for (model, index, duration) in [(SEEDANCE, None, -1), (WAN, Some(1), 4)] {
        let response = fixture
            .call(
                &server,
                "video_create",
                json!({
                    "model":model, "prompt":"restyle", "video_job":job, "video_index":index,
                    "fields":{"duration":duration}
                }),
            )
            .await?;
        assert_eq!(response["structuredContent"]["job"]["model"], model);
        assert!(!response.to_string().contains("/videos/media/"));
        assert!(!response.to_string().contains("sig="));
    }
    let submitted = posts(&fixture, OPENROUTER);
    assert_eq!(submitted.len(), 3);
    for (request, (model, url, duration)) in submitted[1..]
        .iter()
        .zip([(SEEDANCE, SOURCE_URL, -1), (WAN, OTHER_OUTPUT, 4)])
    {
        assert_eq!(
            request,
            &json!({"model":model,"prompt":"restyle","duration":duration,
            "input_references":[{"type":"video_url","video_url":{"url":url}}]})
        );
    }
    assert!(!fixture.hub.output_dir().context("output_dir")?.exists());
    Ok(())
}

#[tokio::test]
async fn missing_signed_link_rechecks_status_once_without_repeating_a_submission() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job =
        json!({"provider":"openrouter","model":GROK,"id":"intermittent","key_id":fingerprint(KEY)});
    let result = fixture
        .call(&server, "video_result", json!({"job":job,"download":false}))
        .await?;
    assert_eq!(result["structuredContent"]["has_reference_link"], true);
    assert_eq!(result["structuredContent"]["cost_rub"], 6.5);
    assert!(!result.to_string().contains("/videos/media/"));
    fixture
        .call(
            &server,
            "video_create",
            json!({"model":WAN,"prompt":"restyle","video_job":job}),
        )
        .await?;
    let submitted = posts(&fixture, OPENROUTER);
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0]["input_references"][0]["video_url"]["url"],
        SOURCE_URL
    );
    let requests = fixture.requests.lock().expect("requests");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.ends_with("/intermittent"))
            .count(),
        4
    );
    Ok(())
}

#[tokio::test]
async fn failed_link_refresh_preserves_the_download_and_rejects_reuse() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    for (id, count) in [
        ("refresh-failed", 4),
        ("refresh-foreign", 4),
        ("expired-unsigned", 2),
    ] {
        let job = json!({"provider":"openrouter","model":GROK,"id":id,"key_id":fingerprint(KEY)});
        let result = fixture
            .call(&server, "video_result", json!({"job":job}))
            .await?;
        let status = &result["structuredContent"];
        assert_eq!(status["status"], "completed");
        assert_eq!(status["cost_rub"], 6.5);
        assert!(status["path"].is_string());
        assert_eq!(status["has_reference_link"], false);
        let message = fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":WAN,"video_job":job}),
            )
            .await?;
        assert!(message.contains("No job was submitted."), "{message}");
        let requests = fixture.requests.lock().expect("requests");
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.path == format!("{OPENROUTER}/{id}"))
                .count(),
            count,
            "{id}"
        );
        assert!(requests.iter().all(|r| !r.path.contains("/videos/media/")));
    }
    assert!(posts(&fixture, OPENROUTER).is_empty());
    Ok(())
}

#[tokio::test]
async fn video_result_and_reuse_agree_on_completion_and_job_identity() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    for (id, usable) in [
        ("missing-id", false),
        ("wrong-id", false),
        ("mixed-case", true),
    ] {
        let job = json!({"provider":"openrouter","model":GROK,"id":id,"key_id":fingerprint(KEY)});
        let result = fixture
            .call(&server, "video_result", json!({"job":job,"download":false}))
            .await?;
        assert_eq!(
            result["structuredContent"]["has_reference_link"], usable,
            "{id}"
        );
        let args = json!({"model":WAN,"prompt":"restyle","video_job":job});
        if usable {
            let result = fixture.call(&server, "video_create", args).await?;
            assert_eq!(result["structuredContent"]["job"]["model"], WAN);
        } else {
            let message = fixture.rejection(&server, "video_create", args).await?;
            assert!(message.contains("job ID"), "{message}");
            assert!(posts(&fixture, OPENROUTER).is_empty());
        }
    }
    assert_eq!(posts(&fixture, OPENROUTER).len(), 1);
    Ok(())
}

#[tokio::test]
async fn video_job_probe_failures_are_distinct_from_submission_failures() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    for (id, detail) in [
        ("bad-redirect", "OpenRouter"),
        ("no-location", "OpenRouter"),
        ("unavailable", "503"),
        ("denied", "403"),
        ("missing-job", "404"),
    ] {
        let job = json!({"provider":"openrouter","model":GROK,"id":id,"key_id":fingerprint(KEY)});
        let message = fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":SEEDANCE,"video_job":job}),
            )
            .await?;
        assert!(
            message.contains("No job was submitted.")
                && message.contains("video_job")
                && message.contains(detail),
            "{id}: {message}"
        );
        assert!(!message.contains("video_url must") && !message.contains("/videos/media/"));
    }
    assert!(posts(&fixture, OPENROUTER).is_empty());
    Ok(())
}

#[tokio::test]
async fn named_input_conflicts_precede_model_checks_and_video_job_lookups() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job = json!({"provider":"openrouter","model":GROK,"id":"job-1","key_id":fingerprint(KEY)});
    for args in [
        json!({"model":SEEDANCE,"video_job":job,"image_path":"frame.png"}),
        json!({"model":SEEDANCE,"video_job":job,"video_path":"clip.mp4"}),
        json!({"model":SEEDANCE,"video_job":job,"video_url":SIGNED_URL}),
        json!({"model":GEMINI,"video_path":"clip.mp4","image_path":"frame.png"}),
        json!({"model":OR_MODEL,"video_path":"clip.mp4","video_url":SIGNED_URL}),
        json!({"model":OR_MODEL,"image_path":"frame.png","image_url":SIGNED_URL}),
        json!({"model":OR_MODEL,"video_url":SIGNED_URL,"image_url":SIGNED_URL}),
        json!({"model":OR_MODEL,"video_url":SIGNED_URL,"image_path":"frame.png"}),
        json!({"model":OR_MODEL,"video_path":"clip.mp4","image_url":SIGNED_URL}),
        json!({"model":SEEDANCE,"video_job":job,"image_url":SIGNED_URL}),
    ] {
        let error = fixture.rejection(&server, "video_create", args).await?;
        assert!(error.contains("Use at most one of"), "{error}");
    }
    assert!(
        fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .all(|request| request.path == "/hub/api/prices")
    );
    Ok(())
}

#[tokio::test]
async fn video_references_reject_unusable_sources_before_submission() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job = json!({"provider":"openrouter","model":GROK,"id":"job-1","key_id":fingerprint(KEY)});
    let catalog = fixture.call(&server, "video_models", json!({})).await?;
    let models = catalog["structuredContent"]["models"]
        .as_array()
        .context("models")?;
    for (id, support) in [
        (SEEDANCE, "https_only"),
        (WAN, "https_only"),
        (GEMINI, "https_or_mp4"),
        (GROK, "unsupported"),
        (FAL_MODEL, "unsupported"),
        (ROUTED_MODEL, "unsupported"),
        (OR_MODEL, "unknown"),
    ] {
        assert_eq!(
            models.iter().find(|m| m["id"] == id).context("model")?["video_reference"],
            support
        );
    }
    for model in [SEEDANCE, WAN] {
        let message = fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":model,"video_path":"clip.mp4"}),
            )
            .await?;
        assert!(message.contains("video_job") && message.contains("file_upload"));
    }
    for args in [
        json!({"model":SEEDANCE,"video_url":"http://example.com/clip.mp4?sig=secret"}),
        json!({"model":GEMINI,"video_url":SIGNED_URL}),
        json!({"model":GROK,"video_job":job}),
        json!({"model":ROUTED_MODEL,"video_url":SIGNED_URL}),
        json!({"model":FAL_MODEL,"video_job":job}),
        json!({"model":WAN,"video_job":job,"fields":{"task":"edit"}}),
        json!({"model":SEEDANCE,"video_job":job,"fields":{"frame_images":[]}}),
        json!({"model":SEEDANCE,"video_job":job,"fields":{"previous_job_id":"a"}}),
        json!({"model":SEEDANCE,"video_job":job,"fields":{"input_references":[]}}),
        json!({"model":SEEDANCE,"video_index":1,"prompt":"restyle"}),
        json!({"model":SEEDANCE,"fields":{"video_job":job}}),
    ] {
        fixture.rejection(&server, "video_create", args).await?;
    }
    for (field, value) in [
        ("key_id", "other"),
        ("provider", "fal"),
        ("id", "../untrusted"),
    ] {
        let mut bad = job.clone();
        bad[field] = json!(value);
        fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":SEEDANCE,"video_job":bad}),
            )
            .await?;
    }
    assert!(
        fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .all(|request| request.path == "/hub/api/prices")
    );
    for id in ["expired", "unsigned", "blocked", "foreign"] {
        let mut bad = job.clone();
        bad["id"] = json!(id);
        fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":SEEDANCE,"video_job":bad}),
            )
            .await?;
    }
    fixture
        .call(&server, "video_result", json!({"job":job,"download":false}))
        .await?;
    fixture
        .rejection(
            &server,
            "video_create",
            json!({"model":SEEDANCE,"video_job":job,"video_index":2}),
        )
        .await?;
    assert!(posts(&fixture, OPENROUTER).is_empty());
    Ok(())
}

#[tokio::test]
async fn video_provider_fields_follow_the_same_reference_rules() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let refs =
        |url: &str| json!({"input_references":[{"type":"video_url","video_url":{"url":url}}]});
    let inline = refs(&format!("data:video/mp4;base64,{}", STANDARD.encode(MP4)));
    let remote = refs(SIGNED_URL);
    for args in [
        json!({"model":SEEDANCE,"fields":inline}),
        json!({"model":WAN,"fields_json":inline.to_string()}),
        json!({"model":GROK,"fields":remote}),
        json!({"model":GEMINI,"fields":remote}),
        json!({"model":SEEDANCE,"fields":refs("http://example.com/a.mp4?sig=secret")}),
        json!({"model":SEEDANCE,"image_url":SIGNED_URL,"fields":remote}),
        json!({"model":SEEDANCE,"fields":{"input_references":[{"type":"video_url","video_url":SIGNED_URL}]}}),
        json!({"model":SEEDANCE,"fields":{"input_references":[{"video_url":{"url":SIGNED_URL}}]}}),
        json!({"model":SEEDANCE,"fields":{"input_references":[{"type":"image_url","video_url":{"url":SIGNED_URL}}]}}),
    ] {
        fixture.rejection(&server, "video_create", args).await?;
    }
    for url in [
        "https://localhost./private?sig=secret",
        "https://127.1/a.mp4",
        "https://10.1.2.3/a.mp4",
        "https://[::1]/a.mp4",
        "https://[::ffff:192.168.1.1]/a.mp4",
    ] {
        fixture
            .rejection(
                &server,
                "video_create",
                json!({"model":SEEDANCE,"video_url":url}),
            )
            .await?;
    }
    assert!(posts(&fixture, OPENROUTER).is_empty());
    let mut edit = inline;
    edit["duration"] = json!(6);
    for (model, fields) in [(SEEDANCE, remote), (GEMINI, edit)] {
        fixture
            .call(
                &server,
                "video_create",
                json!({"model":model,"fields_json":fields.to_string()}),
            )
            .await?;
        let mut expected = fields;
        expected["model"] = json!(model);
        assert_eq!(posts(&fixture, OPENROUTER).last(), Some(&expected));
    }
    Ok(())
}

#[tokio::test]
async fn seedance_edit_options_are_explained_without_revealing_the_source() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job = json!({"provider":"openrouter","model":SEEDANCE,"id":"edit-settings","key_id":fingerprint(KEY)});
    let rejected = fixture
        .rejection(
            &server,
            "video_create",
            json!({"model":SEEDANCE,"video_url":SIGNED_URL,"fields":{"task":"edit"}}),
        )
        .await?;
    let result = fixture
        .call(&server, "video_result", json!({"job":job}))
        .await?;
    let failed = result["structuredContent"]["error"]
        .as_str()
        .context("missing edit advice")?;
    for message in [rejected.as_str(), failed] {
        assert!(
            message.contains("fields.duration") && message.contains("-1"),
            "{message}"
        );
        assert!(
            message.contains("fields.aspect_ratio") && message.contains("fields.task"),
            "{message}"
        );
    }
    assert!(!result.to_string().contains("sig="));
    assert!(!result.to_string().contains("private prompt"));
    assert!(posts(&fixture, OPENROUTER).is_empty());
    Ok(())
}

#[tokio::test]
async fn failed_video_explains_region_without_echoing_provider_text() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let job =
        json!({"provider":"openrouter","model":GEMINI,"id":"blocked","key_id":fingerprint(KEY)});
    let result = fixture
        .call(&server, "video_result", json!({"job":job}))
        .await?;
    assert_eq!(result["structuredContent"]["status"], "failed");
    assert!(
        result["structuredContent"]["error"]
            .as_str()
            .context("error")?
            .contains("region")
    );
    assert!(!result.to_string().contains("sig="));
    Ok(())
}

#[tokio::test]
async fn video_create_inlines_local_mp4_and_preserves_edit_fields() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    let path = downloads.join("clip.mp4");
    std::fs::write(&path, MP4)?;
    // An Apple M4V lists an audio brand among its compatible brands and is still a video.
    let m4v = b"\0\0\0\x20ftypM4V \0\0\0\0M4V M4A mp42isom";
    std::fs::write(downloads.join("apple.m4v"), m4v)?;
    for args in [
        json!({"model":GEMINI,"prompt":"restyle","video_path":"clip.mp4",
            "fields_json":r#"{"task":"edit","duration":5}"#}),
        json!({"model":GEMINI,"video_path":path,"fields":{"duration":6}}),
        json!({"model":GEMINI,"video_path":"apple.m4v","fields":{"task":"generate"}}),
    ] {
        let result = fixture.call(&server, "video_create", args).await?;
        assert_eq!(result["structuredContent"]["job"]["id"], "job-1");
        assert!(!result.to_string().contains("base64"));
    }
    let refs = |bytes: &[u8]| {
        let url = format!("data:video/mp4;base64,{}", STANDARD.encode(bytes));
        json!([{"type":"video_url","video_url":{"url":url}}])
    };
    assert_eq!(
        posts(&fixture, OPENROUTER),
        [
            json!({"model":GEMINI,"prompt":"restyle","task":"edit","duration":5,"input_references":refs(MP4)}),
            json!({"model":GEMINI,"duration":6,"input_references":refs(MP4)}),
            json!({"model":GEMINI,"task":"generate","input_references":refs(m4v)}),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn file_upload_returns_a_link_usable_in_other_tools() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    std::fs::write(downloads.join("last.png"), PNG)?;
    let result = fixture
        .call(&server, "file_upload", json!({"path":"last.png"}))
        .await?;
    let link = fixture.hub.origin.join("/v1/tmp-files/file-1")?;
    assert_eq!(result["structuredContent"], json!({"url":link.as_str()}));
    fixture
        .call(
            &server,
            "image_create",
            json!({"model":IMAGE_MODEL,"prompt":"x","references":[link.as_str()]}),
        )
        .await?;
    assert_eq!(
        posts(&fixture, images::IMAGES)[0]["input_references"][0]["image_url"]["url"],
        link.as_str()
    );
    // The production form of the link is a public HTTPS URL for video_url.
    assert!(
        references::check_video_url(&format!(
            "{}{}/file-1",
            crate::hub::HUB_ORIGIN,
            uploads::TMP_FILES
        ))
        .is_ok()
    );

    std::fs::write(fixture.dir.path().join("outside.png"), PNG)?;
    std::fs::File::create(downloads.join("large.bin"))?
        .set_len(uploads::MAX_UPLOAD_BYTES as u64 + 1)?;
    for path in ["../outside.png", "missing.png", "large.bin", SIGNED_URL] {
        fixture
            .rejection(&server, "file_upload", json!({"path":path}))
            .await?;
    }
    let cancelled = fixture
        .hub
        .file_upload(
            serde_json::from_value(json!({"path":"last.png"}))?,
            Some(&key(KEY)),
            &|| true,
        )
        .await
        .expect_err("cancelled");
    assert_eq!(cancelled.to_string(), REQUEST_CANCELLED);
    assert_eq!(posts(&fixture, uploads::TMP_FILES).len(), 1);
    for (content, expected) in [
        ("400", "balance"),
        ("405", "does not accept file uploads yet"),
        ("413", "larger"),
        ("415", "Hub accepts"),
        ("429", "full"),
        ("500", "HTTP 500"),
        ("foreign", "no usable file URL"),
    ] {
        std::fs::write(downloads.join("answer"), content)?;
        let message = fixture
            .rejection(&server, "file_upload", json!({"path":"answer"}))
            .await?;
        assert!(message.contains(expected), "{content}: {message}");
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_local_video_preparation_never_submits_a_job() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let args = json!({"model":GEMINI,"video_path":"clip.mp4","fields":{"duration":5}});
    let message = fixture
        .rejection(&server, "video_create", args.clone())
        .await?;
    assert!(
        message.contains("No job was submitted") && message.contains("not found"),
        "{message}"
    );
    let downloads = fixture.hub.output_dir().context("output_dir")?;
    std::fs::create_dir_all(downloads)?;
    std::fs::write(downloads.join("clip.mp4"), MP4)?;
    let error = fixture
        .hub
        .create(serde_json::from_value(args)?, Some(&key(KEY)), &|| true)
        .await
        .expect_err("cancelled");
    assert_eq!(error.to_string(), REQUEST_CANCELLED);
    assert!(posts(&fixture, OPENROUTER).is_empty());
    Ok(())
}

#[tokio::test]
async fn video_create_rejects_invalid_files_and_conflicts_before_billing() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    let outside = fixture.dir.path().join("outside.mp4");
    std::fs::write(&outside, MP4)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, downloads.join("link.mp4"))?;
    std::fs::write(downloads.join("clip.mp4"), MP4)?;
    std::fs::write(downloads.join("frame.png"), PNG)?;
    std::fs::write(downloads.join("fake.mp4"), PNG)?;
    std::fs::write(downloads.join("short.mp4"), &MP4[..12])?;
    std::fs::write(
        downloads.join("audio.mp4"),
        b"\0\0\0\x14ftypM4A \0\0\0\0isom",
    )?;
    let mut large = std::fs::File::create(downloads.join("large.mp4"))?;
    std::io::Write::write_all(&mut large, MP4)?;
    large.set_len(MAX_INPUT_BYTES as u64 + 1)?;
    drop(large);

    for args in [
        json!({"model":GEMINI,"video_path":outside,"fields":{"duration":5}}),
        json!({"model":GEMINI,"video_path":"../outside.mp4","fields":{"duration":5}}),
        #[cfg(unix)]
        json!({"model":GEMINI,"video_path":"link.mp4","fields":{"duration":5}}),
        json!({"model":GEMINI,"video_path":"fake.mp4","fields":{"duration":5}}),
        json!({"model":GEMINI,"video_path":"short.mp4","fields":{"duration":5}}),
        json!({"model":GEMINI,"video_path":"audio.mp4","fields":{"duration":5}}),
        json!({"model":GEMINI,"video_path":"large.mp4","fields":{"duration":5}}),
        json!({"model":OR_MODEL,"video_path":"clip.mp4","fields":{"input_references":[]}}),
        json!({"model":OR_MODEL,"fields_json":r#"{"video_path":"clip.mp4"}"#}),
        json!({"model":FAL_MODEL,"video_path":"clip.mp4"}),
        json!({"model":FAL_MODEL,"video_url":SIGNED_URL}),
        json!({"model":OR_MODEL,"video_url":SIGNED_URL,"fields":{"input_references":[]}}),
        json!({"model":OR_MODEL,"fields":{"video_url":SIGNED_URL}}),
        json!({"model":OR_MODEL,"fields":{"image_url":SIGNED_URL}}),
        json!({"model":OR_MODEL,"image_url":SIGNED_URL,"fields":{"frame_images":[]}}),
        json!({"model":FAL_MODEL,"image_url":SIGNED_URL,"fields":{"image_url":SIGNED_URL}}),
        json!({"model":OR_MODEL,"video_url":"file:///tmp/clip.mp4?sig=secret"}),
        json!({"model":OR_MODEL,"image_url":"https://?sig=secret"}),
    ] {
        fixture.rejection(&server, "video_create", args).await?;
    }
    // Hub drops fal's last frame on the OpenRouter route and bills the job without it.
    let end = json!({"end_image_url":SIGNED_URL});
    for model in [OR_MODEL, ROUTED_MODEL] {
        for args in [
            json!({"model":model,"prompt":"morph","image_url":SIGNED_URL,"fields":end}),
            json!({"model":model,"prompt":"morph","image_path":"frame.png","fields":end}),
            json!({"model":model,"prompt":"morph","image_url":SIGNED_URL,"fields_json":end.to_string()}),
            json!({"model":model,"prompt":"morph","video_url":SIGNED_URL,"fields":end}),
            json!({"model":model,"prompt":"morph","fields":end}),
            json!({"model":model,"fields_json":end.to_string()}),
            json!({"model":model,"prompt":"morph","fields":{"end_image_url":SIGNED_URL,"frame_images":[]}}),
        ] {
            let message = fixture.rejection(&server, "video_create", args).await?;
            assert!(
                message.contains("fields.frame_images") && message.contains("last_frame"),
                "{message}"
            );
        }
    }
    assert!(
        fixture
            .requests
            .lock()
            .expect("requests")
            .iter()
            .all(|r| r.method != "POST")
    );
    Ok(())
}

#[tokio::test]
async fn local_path_arguments_refuse_links_and_keep_drive_paths() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    let inputs = |path: &str| {
        [
            (
                "video_create",
                json!({"model":OR_MODEL,"image_path":path}),
                "image_url",
            ),
            (
                "video_create",
                json!({"model":FAL_MODEL,"image_path":path}),
                "image_url",
            ),
            (
                "video_create",
                json!({"model":GEMINI,"video_path":path,"fields":{"duration":5}}),
                "video_url",
            ),
            (
                "transcription_create",
                json!({"model":STT_MODEL,"audio_path":path}),
                "audio_url",
            ),
            (
                "transcription_create",
                json!({"model":STT_MODEL,"audio_path":path,"format":"mp3"}),
                "audio_url",
            ),
            (
                "image_create",
                json!({"model":IMAGE_MODEL,"prompt":"x","reference_paths":[path]}),
                "references",
            ),
        ]
    };

    let nested = format!("sub/{SIGNED_URL}");
    for link in [SIGNED_URL, "s3://bucket/a.mp3?sig=secret", nested.as_str()] {
        for (tool, args, url_argument) in inputs(link) {
            let message = fixture.rejection(&server, tool, args).await?;
            assert!(
                message.ends_with(&format!("Pass a remote link in {url_argument}")),
                "{tool}: {message}"
            );
        }
    }

    // A foreign drive is a path, but it stays outside the media folder.
    for (tool, args, _) in inputs("Q://elsewhere/clip.mp4") {
        let message = fixture.rejection(&server, tool, args).await?;
        assert!(
            message.contains("not found") || message.contains("must be inside"),
            "{tool}: {message}"
        );
    }

    // `C://...` is a Windows drive path with a doubled separator, not a link.
    for path in ["C://Users/me/clip.mp4", "c://clip.mp4", "C:clip.mp4"] {
        assert!(local_path(path, "Video reference", "video_url").is_ok());
    }
    for link in ["C://x/https://example.com/a?sig=secret", "ab://x", "://x"] {
        assert!(local_path(link, "Video reference", "video_url").is_err());
    }
    // A drive path inside the media folder is read.
    #[cfg(windows)]
    let inside = {
        std::fs::write(downloads.join("clip.mp4"), MP4)?;
        let path = downloads.join("clip.mp4");
        path.to_str().context("path")?.replacen(r":\", "://", 1)
    };
    #[cfg(not(windows))]
    let inside = {
        std::fs::create_dir(downloads.join("C:"))?;
        std::fs::write(downloads.join("C:/clip.mp4"), MP4)?;
        "C://clip.mp4".to_owned()
    };
    assert!(inside.contains("://"), "{inside}");
    let result = fixture
        .call(
            &server,
            "video_create",
            json!({"model":GEMINI,"video_path":inside,"fields":{"duration":5}}),
        )
        .await?;
    assert_eq!(result["structuredContent"]["job"]["id"], "job-1");
    assert_eq!(posts(&fixture, OPENROUTER).len(), 1);
    let requests = fixture.requests.lock().expect("requests");
    assert_eq!(requests.iter().filter(|r| r.method == "POST").count(), 1);
    drop(requests);
    Ok(())
}

#[tokio::test]
async fn video_rejections_report_only_known_fields_without_retrying() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let result = fixture
        .call(
            &server,
            "video_create",
            json!({"model":OR_MODEL,"prompt":"invalid edit","video_url":SIGNED_URL}),
        )
        .await?;
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["content"][0]["text"],
        "CoreInfra Hub rejected the video request (error mentions input_references, video_url, duration): CoreInfra Hub returned HTTP 400"
    );
    assert_eq!(posts(&fixture, OPENROUTER).len(), 1);

    let fields = |body: Value| video_error_fields(body.to_string().as_bytes());
    // Ordinary English words are reported only from `error.param`.
    for message in [
        "Request body size exceeds the limit",
        "This model does not support video input",
        "Unknown task in prompt",
    ] {
        assert_eq!(fields(json!({"error":{"message":message}})), None);
        assert_eq!(fields(json!({"error":message})), None);
        assert_eq!(fields(json!({"error":{"metadata":{"raw":message}}})), None);
    }
    assert_eq!(
        fields(json!({"error":{"param":"size","message":"bad model"}})).as_deref(),
        Some("size")
    );
    // Other shapes of the error are scanned as free text.
    assert_eq!(
        fields(json!({"error":"invalid duration"})).as_deref(),
        Some("duration")
    );
    assert_eq!(
        fields(json!({"error":{"metadata":{"raw":"unsupported video_url"}}})).as_deref(),
        Some("video_url")
    );
    assert_eq!(fields(json!({"error":KEY})), None);
    Ok(())
}

#[tokio::test]
async fn video_create_reads_first_frame_image_from_media_folder() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads)?;
    std::fs::write(downloads.join("frame.png"), PNG)?;
    std::fs::write(downloads.join("bad.png"), b"not an image")?;
    let outside = fixture.dir.path().join("outside.png");
    std::fs::write(&outside, PNG)?;

    let or_job = fixture
        .call(
            &server,
            "video_create",
            json!({"model":OR_MODEL,"prompt":"animate","image_path":"frame.png"}),
        )
        .await?["structuredContent"]["job"]
        .clone();
    assert_eq!(or_job["id"], "job-1");
    let fal_job = fixture
        .call(
            &server,
            "video_create",
            json!({"model":FAL_MODEL,"prompt":"animate","image_path":downloads.join("frame.png")}),
        )
        .await?["structuredContent"]["job"]
        .clone();
    assert_eq!(fal_job["id"], "f-1");

    let expected_url = format!("data:image/png;base64,{}", STANDARD.encode(PNG));
    assert_eq!(
        posts(&fixture, OPENROUTER)[0]["frame_images"],
        json!([{"type":"image_url","image_url":{"url":expected_url},"frame_type":"first_frame"}])
    );
    assert_eq!(
        posts(&fixture, &format!("{FAL}/{}", fal_model(FAL_MODEL)?))[0]["image_url"],
        expected_url
    );

    for invalid in [
        json!({"model":OR_MODEL,"prompt":"x","image_path":outside}),
        json!({"model":OR_MODEL,"prompt":"x","image_path":"../outside.png"}),
        json!({"model":OR_MODEL,"prompt":"x","image_path":"bad.png"}),
        json!({"model":OR_MODEL,"prompt":"x","image_path":"frame.png","fields":{"frame_images":[]}}),
        json!({"model":FAL_MODEL,"prompt":"x","image_path":"frame.png","fields":{"image_url":"data:image/png;base64,AAAA"}}),
    ] {
        let response = fixture
            .call(&server, "video_create", invalid.clone())
            .await?;
        assert_eq!(response["isError"], true, "{invalid}");
    }
    assert_eq!(posts(&fixture, OPENROUTER).len(), 1);
    assert_eq!(
        posts(&fixture, &format!("{FAL}/{}", fal_model(FAL_MODEL)?)).len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn image_models_lists_only_the_images_endpoint_and_needs_no_key() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let list = fixture.call(&server, "image_models", json!({})).await?["structuredContent"].clone();
    // `example/gpt-image` is served on the OpenAI-style endpoint only and stays invisible.
    assert_eq!(
        list,
        json!({"models":[{"id":IMAGE_MODEL,"name":"Paint","min_rub_per_image":0.5,"max_rub_per_image":2.0}],
            "output_dir":fixture.dir.path().join("downloads")})
    );
    // A free read: one catalog request without a key. The folder is named, not created.
    let requests = fixture.requests.lock().expect("requests");
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path == "/hub/api/prices" && requests[0].auth.is_none());
    assert!(!fixture.dir.path().join("downloads").exists());
    Ok(())
}

#[tokio::test]
async fn images_are_saved_with_their_own_type_and_take_folder_references() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    async fn create(fixture: &Fixture, server: &RunningServer, args: Value) -> Result<Value> {
        Ok(fixture.call(server, "image_create", args).await?["structuredContent"].clone())
    }
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");

    // A text-only request creates the media folder. The type comes from the bytes, not from the
    // JPEG that the Hub declares.
    let result = create(
        &fixture,
        &server,
        json!({"model":IMAGE_MODEL,"prompt":"cat","n":2,"fields":{"aspect_ratio":"16:9"}}),
    )
    .await?;
    assert_eq!(result["usage"], json!({"cost_rub":4.5}));
    let saved = result["images"].as_array().context("images")?;
    assert_eq!(saved.len(), 2);
    assert_ne!(saved[0]["path"], saved[1]["path"]);
    for image in saved {
        let path = Path::new(image["path"].as_str().context("image path")?);
        assert!(path.starts_with(&downloads), "{}", path.display());
        assert_eq!(extension(image), Some("png"));
        assert_eq!(std::fs::read(path)?, PNG);
        assert_eq!(image["content_type"], "image/png");
        assert_eq!(image["size_bytes"], PNG.len());
    }

    // References keep their order: a returned absolute path, a relative path and a path in a
    // subfolder, then inline pictures and a signed URL in the order supplied.
    std::fs::create_dir(downloads.join("sub"))?;
    std::fs::write(downloads.join("two.jpg"), JPEG)?;
    std::fs::write(downloads.join("sub/three.webp"), WEBP)?;
    let gif = STANDARD.encode(GIF);
    let (head, tail) = gif.split_at(gif.len() / 2);
    create(
        &fixture,
        &server,
        json!({"model":IMAGE_MODEL,"prompt":"edit","fields_json":"{\"quality\":\"high\"}",
        "reference_paths":[saved[0]["path"],"two.jpg","sub/three.webp"],
        "references":[
            format!("data:image/png;base64,{}", STANDARD.encode(JPEG)),
            SIGNED_URL,
            format!("data:image/gif;base64,{head}\n{tail}")
        ]}),
    )
    .await?;
    let url = |mime: &str, bytes: &[u8]| json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{}", STANDARD.encode(bytes))}});
    assert_eq!(
        posts(&fixture, images::IMAGES),
        vec![
            json!({"aspect_ratio":"16:9","model":IMAGE_MODEL,"prompt":"cat","n":2}),
            json!({"quality":"high","model":IMAGE_MODEL,"prompt":"edit","input_references":[
                url("image/png", PNG),
                url("image/jpeg", JPEG),
                url("image/webp", WEBP),
                url("image/jpeg", JPEG),
                {"type":"image_url","image_url":{"url":SIGNED_URL}},
                url("image/gif", GIF)
            ]}),
        ]
    );

    // SVG is recognized by its root element and keeps its extension.
    let result = create(
        &fixture,
        &server,
        json!({"model":IMAGE_MODEL,"prompt":"svg"}),
    )
    .await?;
    let image = &result["images"][0];
    assert_eq!(extension(image), Some("svg"));
    assert_eq!(image["content_type"], "image/svg+xml");
    assert_eq!(
        std::fs::read(image["path"].as_str().context("SVG path")?)?,
        SVG
    );
    assert!(!has_part(&downloads));
    Ok(())
}

#[tokio::test]
async fn image_refusals_reach_neither_the_images_endpoint_nor_the_media_folder() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    let outside = fixture.dir.path().join("outside.png");
    std::fs::write(&outside, PNG)?;
    std::fs::create_dir_all(downloads.join("sub"))?;
    std::fs::write(downloads.join("vector.svg"), SVG)?;
    std::fs::write(downloads.join("notes.png"), "not an image")?;
    // Thirteen MiB: twice is above the reference budget.
    let mut big = PNG.to_vec();
    big.resize(13 * 1024 * 1024, 0);
    std::fs::write(downloads.join("big.png"), &big)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, downloads.join("link.png"))?;
    let before = folder_content(&downloads);

    let inside = "Reference images must be inside";
    let not_image = "Reference image must be a PNG, JPEG, WebP or GIF file";
    let not_uri = "Inline reference image must be a data:image/...;base64 URI";
    let in_fields = "Pass reference pictures in reference_paths or references, not in fields";
    // A nested wrapper would reach the Hub as an unknown field: a paid request at the defaults.
    let nested = "Put model options directly in fields or fields_json";
    let svg_uri = format!("data:image/svg+xml;base64,{}", STANDARD.encode(SVG));
    let mut refused = vec![
        (json!({"reference_paths":[outside]}), inside),
        (json!({"reference_paths":["../outside.png"]}), inside),
        (
            json!({"reference_paths":["missing.png"]}),
            "Reference image not found",
        ),
        (json!({"reference_paths":["sub"]}), "regular file"),
        (json!({"reference_paths":["vector.svg"]}), not_image),
        (json!({"reference_paths":["notes.png"]}), not_image),
        (
            json!({"reference_paths":["big.png","big.png"]}),
            "Reference images are too large",
        ),
        (
            json!({"references":["data:image/png;base64,not base64!"]}),
            not_uri,
        ),
        (json!({"references":["file:///elsewhere/a.png"]}), "HTTP"),
        // Every kind of bad entry in a mixed list is named by the same zero-based address.
        (
            json!({"references":[SIGNED_URL,"file:///elsewhere/a.png"]}),
            "references[1] must be an HTTP(S) URL",
        ),
        (
            json!({"references":[SIGNED_URL,"data:image/png;base64,not base64!"]}),
            "data:image/...;base64 URI: references[1]",
        ),
        (
            json!({"references":[SIGNED_URL,svg_uri]}),
            "PNG, JPEG, WebP or GIF file: references[1]",
        ),
        (
            json!({"references":["data:text/plain;base64,AAAA"]}),
            not_uri,
        ),
        (json!({"n":0}), "n must be from 1 to 4"),
        (json!({"n":5}), "n must be from 1 to 4"),
        (json!({"prompt":"  "}), "Provide the image description"),
        (json!({"model":"example/unknown"}), "Unknown image model"),
        (json!({"model":"example/gpt-image"}), "Unknown image model"),
        (
            json!({"fields":{"n":2}}),
            "Put n in the named tool argument",
        ),
        (
            json!({"fields_json":"{\"input_references\":[]}"}),
            in_fields,
        ),
        (json!({"fields":{"reference_paths":["sub"]}}), in_fields),
        (json!({"fields":{"fields":{"quality":"high"}}}), nested),
        (json!({"fields_json":"{\"fields_json\":\"{}\"}"}), nested),
        (json!({"fields":{"stream":true}}), "stream is not supported"),
        (
            json!({"fields":{"response_format":"url"}}),
            "response_format is not supported",
        ),
    ];
    #[cfg(unix)]
    refused.push((json!({"reference_paths":["link.png"]}), inside));
    // Refused before any file system access: another drive, a share and a drive-relative path.
    #[cfg(windows)]
    refused.extend(
        [
            r"Z:\elsewhere\ref.png",
            r"\\server\share\ref.png",
            "C:ref.png",
        ]
        .map(|path| (json!({"reference_paths":[path]}), inside)),
    );
    for (extra, expected) in &refused {
        let mut args = json!({"model":IMAGE_MODEL,"prompt":"x"});
        let object = args.as_object_mut().context("args")?;
        object.extend(extra.as_object().context("extra")?.clone());
        let response = fixture.call(&server, "image_create", args).await?;
        assert_eq!(response["isError"], true, "{extra}");
        let message = response["content"][0]["text"].as_str().unwrap_or_default();
        assert!(message.contains(expected), "{extra}: {message}");
    }
    let unkeyed = fixture.start(None).await?;
    let response = fixture
        .call(
            &unkeyed,
            "image_create",
            json!({"model":IMAGE_MODEL,"prompt":"x"}),
        )
        .await?;
    assert_eq!(response["content"][0]["text"], MISSING_KEY);

    // Nothing was billed, the references are as they were, and the folder holds nothing new.
    assert!(posts(&fixture, images::IMAGES).is_empty());
    assert_eq!(folder_content(&downloads), before);
    assert_eq!(std::fs::read(&outside)?, PNG);
    Ok(())
}

#[tokio::test]
async fn image_failures_after_the_post_say_what_was_saved() -> Result<()> {
    let fixture = Fixture::new().await?;
    let server = fixture.start(Some(key(KEY))).await?;
    let downloads = fixture.dir.path().join("downloads");
    std::fs::create_dir(&downloads)?;
    let uncertain =
        "Image generation failed. If the outcome is uncertain, do not submit again automatically: ";
    let billed = "The request may have been billed. Do not submit again automatically";
    for (prompt, expected, saved) in [
        (
            "reject",
            &["CoreInfra Hub rejected the image request: CoreInfra Hub returned HTTP 422"][..],
            0,
        ),
        (
            "server",
            &[uncertain, "CoreInfra Hub returned HTTP 502"][..],
            0,
        ),
        (
            "html",
            &[
                "No image was saved (Invalid JSON from CoreInfra Hub)",
                billed,
            ][..],
            0,
        ),
        (
            "empty",
            &[
                "No image was saved (CoreInfra Hub returned no images)",
                billed,
            ][..],
            0,
        ),
        (
            "page",
            &[
                "No image was saved (image 1: is not a PNG, JPEG, GIF, WebP or SVG file)",
                billed,
            ][..],
            0,
        ),
        (
            "garbage",
            &["Only ", " saved (image 2: does not decode)", billed][..],
            1,
        ),
    ] {
        let before = folder_content(&downloads);
        let response = fixture
            .call(
                &server,
                "image_create",
                json!({"model":IMAGE_MODEL,"prompt":prompt}),
            )
            .await?;
        assert_eq!(response["isError"], true, "{prompt}");
        let message = response["content"][0]["text"].as_str().context("text")?;
        for part in expected {
            assert!(message.contains(part), "{prompt}: {message}");
        }
        // Every image saved before the failure stays, and the error names it.
        let created: Vec<_> = folder_content(&downloads)
            .into_keys()
            .filter(|name| !before.contains_key(name))
            .collect();
        assert_eq!(created.len(), saved, "{prompt}");
        for name in created {
            let path = downloads.join(name).display().to_string();
            assert!(message.contains(&path), "{prompt}: {message}");
        }
    }
    // Exactly one POST for each case, and no temporary file is left behind.
    assert_eq!(posts(&fixture, images::IMAGES).len(), 6);
    assert!(!has_part(&downloads));
    Ok(())
}

#[tokio::test]
async fn image_cancelled_before_the_post_is_not_billed() -> Result<()> {
    let fixture = Fixture::new().await?;
    let input = serde_json::from_value(json!({"model":IMAGE_MODEL,"prompt":"cat"}))?;
    let error = fixture
        .hub
        .image_create(input, Some(&key(KEY)), &|| true)
        .await
        .expect_err("cancelled");
    assert_eq!(error.to_string(), REQUEST_CANCELLED);
    assert!(posts(&fixture, images::IMAGES).is_empty());
    Ok(())
}

/// A Hub that took the POST and closed the connection before answering may still bill it.
#[tokio::test]
async fn image_lost_connection_after_post_does_not_claim_hub_was_unreachable() -> Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _ = crate::hub::install_crypto_provider();
    let dir = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut hub = MediaHub::new()?;
    hub.origin = Url::parse(&format!("http://{}", listener.local_addr()?))?;
    hub.output_dir = Some(dir.path().to_owned());
    let server = tokio::spawn(async move {
        let mut buf = [0_u8; 4096];
        let (mut socket, _) = listener.accept().await?;
        let _ = socket.read(&mut buf).await?;
        let body = catalog().to_string();
        let len = body.len();
        let reply =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}");
        socket.write_all(reply.as_bytes()).await?;
        drop(socket);
        // The POST: the connection closes before any response header.
        let (mut socket, _) = listener.accept().await?;
        let _ = socket.read(&mut buf).await?;
        anyhow::Ok(())
    });
    let input = serde_json::from_value(json!({"model":IMAGE_MODEL,"prompt":"drop"}))?;
    let error = hub
        .image_create(input, Some(&key(KEY)), &|| false)
        .await
        .expect_err("connection lost");
    let message = format!("{error:#}");
    assert!(message.contains(LOST_RESPONSE), "{message}");
    assert!(!message.contains(UNREACHABLE), "{message}");
    tokio::time::timeout(Duration::from_secs(5), server).await???;
    Ok(())
}

#[test]
fn codex_upgrade_from_1_0_10_preserves_restrictions_and_foreign_servers() -> Result<()> {
    use std::fs;
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let bearer = format!("wizard-video-{}", uuid::Uuid::new_v4());
    let legacy = format!(
        "model = 'gpt'\n\n[mcp_servers.coreinfra_video]\nurl = '{URL}'\nenabled = false\ndisabled_tools = ['video_create']\ntool_timeout_sec = 600\n\n[mcp_servers.coreinfra_video.http_headers]\nAuthorization = 'Bearer {bearer}'\n"
    );
    fs::write(&config, &legacy)?;
    let video = dir.path().join("skills/coreinfra-video");
    fs::create_dir_all(&video)?;
    fs::write(video.join("SKILL.md"), "1.0.10 skill")?;
    fs::write(
        video.join(".wizard-managed.json"),
        json!({"SKILL.md": fingerprint("1.0.10 skill")}).to_string(),
    )?;
    assert!(install::needs_apply_at(&config, Some(&bearer)));
    install::sync_at(&config, Some(&bearer), Some(&bearer))?;
    assert!(!install::needs_apply_at(&config, Some(&bearer)));
    let doc = toml::read(&config)?;
    assert!(doc["mcp_servers"].get("coreinfra_video").is_none());
    assert_eq!(
        toml::get_string(&doc, &["mcp_servers", "coreinfra_media", "url"]),
        Some(URL)
    );
    assert_eq!(
        doc["mcp_servers"]["coreinfra_media"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        doc["mcp_servers"]["coreinfra_media"]["disabled_tools"]
            .as_array()
            .and_then(|a| a.get(0))
            .and_then(toml_edit::Value::as_str),
        Some("video_create")
    );
    assert_eq!(
        doc["mcp_servers"]["coreinfra_media"]["tool_timeout_sec"].as_integer(),
        Some(600)
    );
    assert_eq!(
        toml::get_string(
            &doc,
            &[
                "mcp_servers",
                "coreinfra_media",
                "http_headers",
                "Authorization"
            ]
        ),
        Some(format!("Bearer {bearer}").as_str())
    );
    for skill in [
        "coreinfra-video",
        "coreinfra-speech",
        "coreinfra-transcription",
        "coreinfra-image",
    ] {
        let root = dir.path().join("skills").join(skill);
        let text = fs::read_to_string(root.join("SKILL.md"))?;
        assert!(text.contains("coreinfra_media"), "{skill}");
        assert!(root.join("agents/openai.yaml").is_file());
        assert!(root.join(".wizard-managed.json").is_file());
    }
    install::sync_at(&config, Some(&bearer), None)?;
    assert_eq!(fs::read_to_string(&config)?, "model = 'gpt'\n");
    assert!(!dir.path().join("skills/coreinfra-speech/SKILL.md").exists());

    // Disabling with a foreign coreinfra_media still cleans up an owned 1.0.10 entry.
    let mixed = format!(
        "[mcp_servers.coreinfra_media]\nurl = 'https://other.example/mcp'\n\n[mcp_servers.coreinfra_video]\nurl = '{URL}'\n\n[mcp_servers.coreinfra_video.http_headers]\nAuthorization = 'Bearer {bearer}'\n"
    );
    fs::write(&config, &mixed)?;
    assert!(install::sync_at(&config, Some(&bearer), Some(&bearer)).is_err());
    install::sync_at(&config, Some(&bearer), None)?;
    let doc = toml::read(&config)?;
    assert!(doc["mcp_servers"].get("coreinfra_video").is_none());
    assert_eq!(
        toml::get_string(&doc, &["mcp_servers", "coreinfra_media", "url"]),
        Some("https://other.example/mcp")
    );

    // A server under the old name that Wizard did not register is never removed.
    let foreign = format!(
        "[mcp_servers.coreinfra_video]\nurl = 'https://other.example/mcp'\n\n[mcp_servers.coreinfra_video.http_headers]\nAuthorization = 'Bearer {bearer}'\n"
    );
    fs::write(&config, &foreign)?;
    install::sync_at(&config, None, Some(LOCAL))?;
    install::sync_at(&config, Some(LOCAL), None)?;
    assert_eq!(fs::read_to_string(&config)?, foreign);
    Ok(())
}
