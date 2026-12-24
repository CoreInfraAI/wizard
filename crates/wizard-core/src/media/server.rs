use super::{
    Create, GetResult, MediaHub, MediaKey,
    audio::{SpeechCreate, SpeechModels, TranscriptionCreate},
    images::ImageCreate,
    uploads::FileUpload,
};
use alloc::sync::Arc;
use anyhow::{Context as _, Result, bail, ensure};
use core::{convert::Infallible, future::Future, net::SocketAddr};
use http_body_util::{BodyExt as _, Empty, combinators::BoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::AUTHORIZATION,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::common::schema_for_type,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};

struct Tools {
    hub: MediaHub,
    key: Option<Arc<MediaKey>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

impl Tools {
    async fn call(
        &self,
        name: &str,
        args: Value,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Value> {
        match name {
            "video_models" => {
                serde_json::from_value::<NoArgs>(args)?;
                let models = self.hub.models().await?.into_values().collect::<Vec<_>>();
                Ok(json!({"models": models, "output_dir": self.hub.output_dir()}))
            }
            "video_create" => {
                let input: Create =
                    serde_json::from_value(args).context("Invalid video_create arguments")?;
                self.hub.create(input, self.key.as_deref(), cancelled).await
            }
            "video_result" => {
                let input: GetResult =
                    serde_json::from_value(args).context("Invalid video_result arguments")?;
                self.hub.result(input, self.key.as_deref()).await
            }
            "speech_models" => {
                let input: SpeechModels =
                    serde_json::from_value(args).context("Invalid speech_models arguments")?;
                self.hub.speech_models(input).await
            }
            "speech_create" => {
                let input: SpeechCreate =
                    serde_json::from_value(args).context("Invalid speech_create arguments")?;
                self.hub
                    .speech_create(input, self.key.as_deref(), cancelled)
                    .await
            }
            "transcription_models" => {
                serde_json::from_value::<NoArgs>(args)?;
                self.hub.transcription_models().await
            }
            "transcription_create" => {
                let input: TranscriptionCreate = serde_json::from_value(args)
                    .context("Invalid transcription_create arguments")?;
                self.hub
                    .transcription_create(input, self.key.as_deref(), cancelled)
                    .await
            }
            "image_models" => {
                serde_json::from_value::<NoArgs>(args)?;
                self.hub.image_models().await
            }
            "image_create" => {
                let input: ImageCreate =
                    serde_json::from_value(args).context("Invalid image_create arguments")?;
                self.hub
                    .image_create(input, self.key.as_deref(), cancelled)
                    .await
            }
            "file_upload" => {
                let input: FileUpload =
                    serde_json::from_value(args).context("Invalid file_upload arguments")?;
                self.hub
                    .file_upload(input, self.key.as_deref(), cancelled)
                    .await
            }
            _ => bail!("Unknown media tool"),
        }
    }
}

pub(super) fn server_info() -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
        Implementation::new("CoreInfra Wizard Media", env!("CARGO_PKG_VERSION")),
    )
}

fn paid_tool<T: JsonSchema + 'static>(name: &'static str, description: &str) -> Tool {
    let description = format!(
        "{description} Call this tool only with a model the user explicitly chose for this request. \
         If their choice is missing, ambiguous or unavailable, show suitable catalog options and \
         prices, ask which model to use, and wait for their answer."
    );
    Tool::new(name, description, schema_for_type::<T>())
        .with_annotations(ToolAnnotations::new().read_only(false).idempotent(false))
}

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        server_info()
    }

    fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        core::future::ready(Ok(ListToolsResult::with_all_items(vec![
            Tool::new("video_models", "List Hub video models, providers, prices in RUB per second, and the media folder. Check video_reference for accepted video inputs. Both https_only and https_or_mp4 accept video_job and public HTTPS video_url. Only https_or_mp4 accepts a local video_path. For https_only, pass a local MP4 through file_upload. For unknown models verify support first.", schema_for_type::<NoArgs>())
                .with_annotations(ToolAnnotations::new().read_only(true)),
            paid_tool::<Create>("video_create", "Submit one paid video generation. Keep the returned job for video_result. Check video_reference in video_models first. For silent OpenRouter videos set fields.generate_audio to false. For a generated video, pass its original job as video_job, even across models. For Seedance, Wan and Hailuo 3 use video_job or video_url (public HTTPS or from file_upload) and omit fields.task. Seedance requires at least 407696 input pixels per frame. For Seedance 2.5 edits, use a 4–30 second source, describe the edit in the prompt, set fields.duration to -1 and omit fields.aspect_ratio and fields.size. Only Gemini Omni accepts video_path (MP4) and needs fields.duration for edits. Use image_path or image_url for a first frame. Supply only one input. Local files must be in Downloads/CoreInfra Media, up to 24 MiB. For a local file in a URL field, call file_upload first. If this client has a built-in video tool, use it for ordinary requests and call video_create only when the user asks for CoreInfra/Hub or a Hub model, or explicitly agrees to spend Hub balance after that tool fails or refuses. Never retry an uncertain submission automatically."),
            Tool::new("video_result", "Poll a job with its original connection. A completed download returns an MP4 path in Downloads/CoreInfra Media. When has_reference_link is true, reuse this output by passing the job to video_create as video_job and the same index as video_index. Wizard rechecks a missing link once for an unexpired download. The link is temporary. Wizard checks access when you submit.", schema_for_type::<GetResult>()),
            Tool::new("speech_models", "List Hub text-to-speech models with formats and RUB per 1000 characters. Pass model to get its voices and parameters.", schema_for_type::<SpeechModels>())
                .with_annotations(ToolAnnotations::new().read_only(true)),
            paid_tool::<SpeechCreate>("speech_create", "Synthesize speech once (paid). Saves the audio to the user's Downloads/CoreInfra Media folder and returns its absolute path. Only when the user asks for reference audio and speech_models with model lists audio references in input_modalities, pass fields {\"input_references\":[{\"type\":\"input_audio\",\"input_audio\":{\"url\":\"https://example.com/sample.wav\"}}]}. Omit any parameter marked references \"excluded\" in supported_parameters. This can include voice. If this client has a built-in speech tool, use it for ordinary requests and call speech_create only when the user asks for CoreInfra/Hub or a Hub model, or explicitly agrees to spend Hub balance after that tool fails or refuses. Model IDs, voices and formats come from speech_models. Never retry an uncertain request automatically."),
            Tool::new("transcription_models", "List Hub speech-to-text models with RUB per minute of audio, and the folder where audio files can be read.", schema_for_type::<NoArgs>())
                .with_annotations(ToolAnnotations::new().read_only(true)),
            paid_tool::<TranscriptionCreate>("transcription_create", "Transcribe audio once (paid) and return the transcript. Use audio_path in Downloads/CoreInfra Media, audio_url for an HTTP(S) URL the provider can fetch, or inline audio_base64. If this client has a built-in transcription tool, use it for ordinary requests and call transcription_create only when the user asks for CoreInfra/Hub or a Hub model, or explicitly agrees to spend Hub balance after that tool fails or refuses. Model IDs come from transcription_models. Never retry an uncertain request automatically."),
            Tool::new("image_models", "List Hub image model IDs and price ranges in RUB per image, and the folder where images are read and saved.", schema_for_type::<NoArgs>())
                .with_annotations(ToolAnnotations::new().read_only(true)),
            paid_tool::<ImageCreate>("image_create", "Generate or edit images once (paid per image). Saves each image to the user's Downloads/CoreInfra Media folder and returns its absolute path. Use reference_paths for files in that folder and references for HTTP(S) URLs or inline data URIs. If this client has a built-in image tool, use it for ordinary requests and call image_create only when the user asks for CoreInfra/Hub or a Hub model, or explicitly agrees to spend Hub balance after that tool fails or refuses. Model IDs come from image_models. Never retry an uncertain request automatically."),
            Tool::new("file_upload", "Upload one local image, video, audio or PDF file (up to 50 MiB) from Downloads/CoreInfra Media to the user's Hub, free. Returns a url that works for one hour in any field of these tools that takes a link, such as video_url, image_url, audio_url, references, fields.frame_images or fields.input_references. The url opens only for models called through this Hub. Prefer the local path arguments where a tool has them.", schema_for_type::<FileUpload>())
                .with_annotations(ToolAnnotations::new().read_only(false).destructive(false)),
        ])))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // rmcp keeps running a handler after a cancellation or disconnect, so a paid request
        // that already started still saves its result. Not started yet, it stops.
        let ct = context.ct;
        let cancelled = move || ct.is_cancelled();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let response = match self.call(&request.name, args, &cancelled).await {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
        };
        Ok(response.into())
    }
}

fn empty(status: StatusCode) -> Response<BoxBody<Bytes, Infallible>> {
    let mut response = Response::new(Empty::<Bytes>::new().boxed());
    *response.status_mut() = status;
    response
}

type Routes = Arc<Vec<(String, StreamableHttpService<Tools, NeverSessionManager>)>>;

async fn handle(
    mut request: Request<Incoming>,
    routes: Routes,
) -> Result<Response<BoxBody<Bytes, Infallible>>, Infallible> {
    if request.uri().path() != "/mcp" || request.uri().query().is_some() {
        return Ok(empty(StatusCode::NOT_FOUND));
    }
    let bearer = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token);
    let Some((_, service)) = routes
        .iter()
        .find(|(grant, _)| Some(grant.as_str()) == bearer)
    else {
        let mut response = empty(StatusCode::UNAUTHORIZED);
        response.headers_mut().insert(
            hyper::header::WWW_AUTHENTICATE,
            hyper::header::HeaderValue::from_static("Bearer"),
        );
        return Ok(response);
    };
    request.headers_mut().remove(AUTHORIZATION);
    Ok(service.handle(request).await)
}

#[must_use]
pub fn new_bearer() -> String {
    format!("wizard-media-{}", uuid::Uuid::new_v4())
}

/// Publish the new listener's grant before accepting requests.
pub async fn start(
    listener: TcpListener,
    hub: MediaHub,
    key: Option<MediaKey>,
    register: impl FnOnce(&str) -> Result<()> + Send + 'static,
) -> Result<JoinHandle<()>> {
    let addr = listener.local_addr()?;
    ensure!(addr.ip().is_loopback(), "Media MCP must bind to loopback");
    let bearer = tokio::task::spawn_blocking(move || {
        let bearer = new_bearer();
        register(&bearer)?;
        anyhow::Ok(bearer)
    })
    .await
    .context("Media installation task failed")??;
    Ok(tokio::spawn(serve(
        listener,
        addr,
        hub,
        vec![(bearer, key)],
    )))
}

pub async fn serve(
    listener: TcpListener,
    addr: SocketAddr,
    hub: MediaHub,
    grants: Vec<(String, Option<MediaKey>)>,
) {
    let mut routes = Vec::new();
    for (grant, key) in grants {
        let key = key.map(Arc::new);
        let hub = hub.clone();
        let config = StreamableHttpServerConfig::default()
            .with_allowed_hosts([addr.to_string()])
            .enforce_origin_validation()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_max_request_body_bytes(super::MAX_REQUEST_BYTES);
        let service = StreamableHttpService::new(
            move || {
                Ok(Tools {
                    hub: hub.clone(),
                    key: key.clone(),
                })
            },
            Arc::new(NeverSessionManager::default()),
            config,
        );
        routes.push((grant, service));
    }
    let routes = Arc::new(routes);
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept() => {
                let (socket, _) = match result {
                    Ok(connection) => connection,
                    Err(error) => {
                        log::warn!("media listener accept failed: {error}");
                        tokio::time::sleep(core::time::Duration::from_millis(500)).await;
                        continue;
                    }
                };
                let routes = Arc::clone(&routes);
                clients.spawn(async move {
                    let handler = service_fn(move |req| handle(req, Arc::clone(&routes)));
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(socket), handler).await;
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
}
