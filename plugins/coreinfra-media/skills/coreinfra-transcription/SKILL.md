---
name: coreinfra-transcription
description: List transcription models and prices, and transcribe an audio file into text or subtitles through CoreInfra Wizard. Use for requests such as «расшифруй запись», «сделай субтитры» or «что сказано в этом аудио».
---

Use the `coreinfra_media` MCP connector configured by CoreInfra Wizard. Wizard supplies the active generation key for the selected CoreInfra Hub; if the connector is unavailable, ask the user to open Wizard and check that `coreinfra-media` is enabled for this agent.

- Call `transcription_models` to list current model IDs, prices in RUB per minute, and the media folder (`output_dir`, by default **Downloads/CoreInfra Media**). A catalog or price request only needs this read.
- Before calling `transcription_create`, use the model the user explicitly chose for this request. If their choice is missing, ambiguous or unavailable, show suitable model IDs and their catalog prices, ask which to use, and wait for their answer. If only one model fits, ask whether to use it.
- For remote audio, pass a direct HTTP(S) URL in `audio_url`. No `format` is required. Hub forwards the full URL, including the query string, to the provider for download. Avoid repeating signed links in chat. Remote audio has no Wizard size limit. The provider decides which sizes and lengths it accepts. A long recording may cost more than the amount Hub reserves when the request starts.
- For local audio, put the file in **Downloads/CoreInfra Media** and pass its absolute or relative path in `audio_path`. Wizard reads only that folder. Small recordings can also go inline as raw base64 in `audio_base64`. Specify the container in `format` (`wav`, `mp3`, `flac`, `m4a`, `ogg`, `webm` or `aac`) for inline audio or when the local filename lacks an extension. Keep local and inline audio under about 24 MiB. For a local file up to 50 MiB, call `file_upload` and pass the returned `url` in `audio_url`. It works for one hour.
- For a requested transcription, call `transcription_create` once with `model` and exactly one of `audio_url`, `audio_path` or `audio_base64` (plus `format` when needed). Add `language` and a `prompt` with names or terms when known. Pass other upstream JSON, such as `{"temperature":0}`, as `fields` or `fields_json`.
- The call is paid. If its outcome is uncertain, explain it to the user before attempting another paid request.
- The result is the Hub JSON with `text`, `usage.cost_rub` and (with `response_format: "verbose_json"`) timestamped segments when supported by the model. If the user asks for subtitles (`srt` or `vtt`), request `verbose_json` and format the returned timestamps yourself.

[OpenRouter transcription API](https://coreinfra.ru/docs/reference/openrouter/audio-transcriptions)
