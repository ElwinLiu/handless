# Build Instructions

This guide covers how to set up the development environment and build Handless from source.

## Prerequisites

- [Rust](https://rustup.rs/) (latest stable)
- [Bun](https://bun.sh/) package manager
- [Node.js](https://nodejs.org/) 22 LTS or newer for Playwright. On Apple Silicon, use the arm64 build.
- [Tauri Prerequisites](https://tauri.app/start/prerequisites/)
- Xcode Command Line Tools: `xcode-select --install`

## Setup Instructions

### 1. Clone the Repository

```bash
git clone git@github.com:ElwinLiu/handless.git
cd handless
```

### 2. Install Dependencies

```bash
bun install --frozen-lockfile
```

### 3. Start Dev Server

```bash
bun run tauri dev
```

## Speech providers

Choose a provider in Settings. Batch transcription processes a finished recording. Realtime transcription streams audio while you speak. The table describes the adapters in this checkout as of December 2026. Provider access, quotas and accuracy require separate live checks.

| Provider                                                                                                               | Batch                         | Realtime                               | Compatibility notes                                                                                                                                                                           |
| ---------------------------------------------------------------------------------------------------------------------- | ----------------------------- | -------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [OpenAI](https://developers.openai.com/api/docs/guides/speech-to-text/)                                                | `gpt-transcribe`              | `gpt-realtime-whisper`                 | Handless commits the audio when recording stops. [Server VAD](https://developers.openai.com/api/docs/guides/realtime-vad) is disabled for the streaming transcription models that require it. |
| [AssemblyAI](https://www.assemblyai.com/docs/streaming/api-spec/streaming-websocket)                                   | `assemblyai-stt-3-7`          | `assemblyai-stt-3-7-realtime`          | The WebSocket uses an Authorization header. The [file API](https://www.assemblyai.com/docs/pre-recorded-audio/api-reference/transcripts/submit) accepts a list of speech models.              |
| [Cartesia](https://docs.cartesia.ai/api-reference/stt/transcribe)                                                      | `ink-whisper`                 | —                                      | Select the recording language for non-English speech.                                                                                                                                         |
| [Deepgram](https://developers.deepgram.com/changelog/2026/3/31)                                                        | `nova-3`                      | `nova-3`                               | Simplified and traditional Mandarin use separate language hints.                                                                                                                              |
| [Doubao](https://docs.volcengine.com/docs/doubao-voice/bidirectional-streaming-automatic-speech-recognition-websocket) | WebSocket replay              | `bigmodel`                             | Use the app key, access token and resource ID from the same subscription.                                                                                                                     |
| [ElevenLabs](https://elevenlabs.io/docs/api-reference/speech-to-text/v-1-speech-to-text-realtime)                      | `scribe_v2`                   | `scribe_v2_realtime`                   | Realtime uses manual commits and the xi-api-key header.                                                                                                                                       |
| [Groq](https://console.groq.com/docs/speech-to-text)                                                                   | `whisper-large-v3-turbo`      | —                                      | Uses the OpenAI-compatible file endpoint.                                                                                                                                                     |
| [Mistral](https://docs.mistral.ai/studio/audio/migrate-from-voxtral-2)                                                 | `voxtral-mini-transcribe-3-0` | `voxtral-mini-transcribe-realtime-3-0` | [Realtime settings](https://docs.mistral.ai/studio/audio/speech-to-text/transcribe-in-realtime) must arrive before the first audio chunk.                                                     |
| [Soniox](https://docs.soniox.com/stt/models)                                                                           | `stt-async-v6`                | `stt-rt-v6`                            | Handless maps saved v4 and v5 identifiers to the corresponding v6 model.                                                                                                                      |
| [Fireworks](https://docs.fireworks.ai/updates/changelog#audio-inference-and-image-generation-deprecation)              | Legacy                        | Legacy                                 | Fireworks deprecated audio inference on June 10, 2026. Choose another service for new setups.                                                                                                 |

## Text cleanup

Handless sends chat requests to OpenAI-compatible endpoints. Model support for strict JSON Schema varies, so check the model as well as the endpoint.

- [OpenAI](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create), [OpenRouter](https://openrouter.ai/docs/api/api-reference/chat/send-chat-completion-request), [Gemini](https://ai.google.dev/gemini-api/docs/openai) and [Cerebras](https://inference-docs.cerebras.ai/) use structured output by default.
- [Anthropic](https://platform.claude.com/docs/en/cli-sdks-libraries/libraries/openai-sdk), [Groq](https://console.groq.com/docs/openai) and [Z.AI](https://docs.z.ai/api-reference/llm/chat-completion) use plain text. Anthropic model discovery uses its native API.
- The custom endpoint defaults to [Ollama](https://docs.ollama.com/api/openai-compatibility) at `http://localhost:11434/v1`. Only enter a URL you trust with transcripts and credentials.
- [Apple Intelligence](https://developer.apple.com/documentation/foundationmodels/systemlanguagemodel) uses the on-device model on supported Apple Silicon Macs. Availability depends on system settings and the downloaded model.

## Offline checks

Run these from the repository root after installing dependencies. The final command compiles the cloud suite without running paid requests.

```bash
bun run build
bun run lint
bun run check:translations
bun run format:check
cd src-tauri
cargo test --locked
cargo clippy --locked --all-targets
cargo test --locked --features cloud-stt-tests --test cloud_stt --no-run
```

When changing a provider, keep the settings defaults, provider registry and integration fixtures in sync. Exercise both new and previously saved model IDs. Live tests use keys from the root `.env` file and upload test audio. A skipped test gives no evidence about provider availability.
