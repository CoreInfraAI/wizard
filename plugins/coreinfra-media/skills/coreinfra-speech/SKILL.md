---
name: coreinfra-speech
description: List speech models, voices and prices, and turn text into an audio file through CoreInfra Wizard. Use for requests such as «озвучь этот текст», «какие есть голоса» or «сделай аудиоверсию».
---

Use the `coreinfra_media` MCP connector configured by CoreInfra Wizard. Wizard supplies the active generation key for the selected CoreInfra Hub; if the connector is unavailable, ask the user to open Wizard and check that `coreinfra-media` is enabled for this agent.

- Call `speech_models` to list current model IDs, formats, voice counts and prices in RUB per 1,000 characters. A catalog or price request only needs this read.
- Before calling `speech_create`, use the model the user explicitly chose for this request. If their choice is missing, ambiguous or unavailable, show suitable model IDs and their catalog prices, ask which to use, and wait for their answer. If only one model fits, ask whether to use it.
- Before synthesis, call `speech_models` with the exact `model` and choose `voice`, `response_format` and `speed` from its `supported_parameters`. With reference audio, leave out the parameters it excludes (see below). Prefer `mp3` when available. `pcm` is raw headerless audio.
- For a requested voiceover, call `speech_create` once with `model`, `input` (or `turns`: `[{"text","voice","instructions"?}]` when the model's `input_modalities` support multi-speaker dialogue) and the chosen options. Pass other upstream JSON, such as `instructions` or `provider`, as `fields`, or encode that object in `fields_json` if the client needs a fixed schema. Do not repeat named arguments inside it. Streaming is not available.
- Use reference audio only when the user asks for it and the chosen model's `input_modalities` in `speech_models` contain an `audio` entry with `supported_inputs.references`. Keep to the number of references it allows. If the model accepts no audio references, tell the user and send none. Pass a direct HTTP(S) URL in `fields.input_references`, for example `[{"type":"input_audio","input_audio":{"url":"https://example.com/sample.wav"}}]`. Each entry needs its `type`. For a local recording in **Downloads/CoreInfra Media**, call `file_upload` first and use the returned `url`. It works for one hour. Omit any parameter marked `"references":"excluded"` in `supported_parameters`. This can include `voice`. Hub forwards the full URL, including the query string, to the provider for download. Avoid repeating signed links in chat.
- The call is paid and not idempotent. If its outcome is uncertain, explain it to the user before attempting another paid request.
- Give the user the returned `path` in **Downloads/CoreInfra Media** on their computer, with its `content_type` and `size_bytes`. The location cannot be chosen.

[OpenRouter speech API](https://coreinfra.ru/docs/reference/openrouter/audio-speech)
