use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, handshake::client::Request, Message},
    MaybeTlsStream, WebSocketStream,
};

use super::StreamingHandles;

/// ElevenLabs realtime STT WebSocket endpoint.
const ELEVENLABS_WS_URL: &str = "wss://api.elevenlabs.io/v1/speech-to-text/realtime";

/// Chunk size in bytes for sending PCM audio (3840 = 120ms at 16kHz mono s16le).
const CHUNK_SIZE: usize = 3840;

/// Timeout for reading messages from the WebSocket.
const WS_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Audio format query parameter: 16-bit PCM at 16kHz.
const AUDIO_FORMAT: &str = "pcm_16000";

fn build_request(
    api_key: &str,
    model: &str,
    options: Option<&serde_json::Value>,
) -> Result<Request> {
    let model = match model.trim() {
        "" | "scribe_v2" | "scribe_v1" => "scribe_v2_realtime",
        other => other,
    };
    let mut url = reqwest::Url::parse(ELEVENLABS_WS_URL)?;
    url.query_pairs_mut()
        .append_pair("model_id", model)
        .append_pair("audio_format", AUDIO_FORMAT)
        .append_pair("commit_strategy", "manual");
    if let Some(lang) = options
        .and_then(|o| o.get("language"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|lang| !lang.is_empty() && *lang != "auto")
    {
        url.query_pairs_mut().append_pair("language_code", lang);
    }
    let mut request = url.as_str().into_client_request()?;
    let mut key = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(api_key)
        .map_err(|_| anyhow::anyhow!("Invalid ElevenLabs API key for HTTP authorization"))?;
    key.set_sensitive(true);
    request.headers_mut().insert("xi-api-key", key);
    Ok(request)
}

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(
    api_key: &str,
    model: &str,
    options: Option<&serde_json::Value>,
) -> Result<Socket> {
    let request = build_request(api_key, model, options)?;
    tokio::time::timeout(WS_READ_TIMEOUT, async {
        let (mut socket, _) = connect_async(request).await?;
        while let Some(msg) = socket.next().await {
            match msg? {
                Message::Text(text) => {
                    let resp: serde_json::Value = serde_json::from_str(&text)?;
                    check_error(&resp)?;
                    match resp["message_type"].as_str() {
                        Some("session_started") => return Ok(socket),
                        Some("warning") => continue,
                        _ => anyhow::bail!("ElevenLabs RT: expected session_started"),
                    }
                }
                Message::Close(_) => break,
                _ => continue,
            }
        }
        anyhow::bail!("ElevenLabs RT: connection closed before session_started")
    })
    .await
    .map_err(|_| anyhow::anyhow!("ElevenLabs RT: timed out starting session"))?
}

/// Build an `input_audio_chunk` JSON message from raw PCM i16 LE bytes.
fn audio_chunk_message(pcm_bytes: &[u8], commit: bool) -> String {
    let b64 = BASE64.encode(pcm_bytes);
    serde_json::json!({
        "message_type": "input_audio_chunk",
        "audio_base_64": b64,
        "commit": commit,
    })
    .to_string()
}

/// Check a response message for errors. Returns `Err` if the message indicates
/// an error, `Ok(())` otherwise.
fn check_error(resp: &serde_json::Value) -> Result<()> {
    let msg_type = resp
        .get("message_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // ElevenLabs error message types all contain "error" or specific known types
    if msg_type.contains("error")
        || msg_type == "quota_exceeded"
        || msg_type == "rate_limited"
        || msg_type == "queue_overflow"
        || msg_type == "resource_exhausted"
        || msg_type == "session_time_limit_exceeded"
        || msg_type == "chunk_size_exceeded"
    {
        let err_msg = resp
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        return Err(anyhow::anyhow!(
            "ElevenLabs RT error ({}): {}",
            msg_type,
            err_msg
        ));
    }

    Ok(())
}

/// Test API key by opening a WebSocket connection and waiting for `session_started`.
pub async fn test_api_key(api_key: &str, model: &str) -> Result<()> {
    let mut socket = connect(api_key, model, None).await?;
    let _ = socket.close(None).await;
    Ok(())
}

// Commit before the provider's automatic segment limit. Keep one chunk back
// so the last commit always includes audio, even at a segment boundary.
const SEGMENT_BYTES: usize = 24 * 16000 * 2;

async fn send_audio(
    mut write: impl futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    mut frames: impl futures_util::Stream<Item = Vec<u8>> + Unpin,
    commits: mpsc::UnboundedSender<bool>,
) -> Result<()> {
    let mut pending = Vec::with_capacity(CHUNK_SIZE);
    let mut segment_bytes = 0;
    while let Some(frame) = frames.next().await {
        for chunk in frame.chunks(CHUNK_SIZE) {
            if !pending.is_empty() {
                segment_bytes += pending.len();
                let commit = segment_bytes >= SEGMENT_BYTES;
                write
                    .send(Message::text(audio_chunk_message(&pending, commit)))
                    .await?;
                if commit {
                    commits.send(false)?;
                    segment_bytes = 0;
                }
                pending.clear();
            }
            pending.extend_from_slice(chunk);
        }
    }
    anyhow::ensure!(!pending.is_empty(), "ElevenLabs RT: no audio");
    write
        .send(Message::text(audio_chunk_message(&pending, true)))
        .await?;
    commits.send(true)?;
    Ok(())
}

async fn read_transcript(
    mut read: impl futures_util::Stream<Item = tokio_tungstenite::tungstenite::Result<Message>> + Unpin,
    mut commits: mpsc::UnboundedReceiver<bool>,
    delta_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<String> {
    let mut transcript = String::new();
    loop {
        let msg = tokio::time::timeout(WS_READ_TIMEOUT, read.next())
            .await
            .map_err(|_| anyhow::anyhow!("ElevenLabs RT: transcription timed out"))?
            .ok_or_else(|| anyhow::anyhow!("ElevenLabs RT: missing final transcript"))??;
        let text = match msg {
            Message::Text(text) => text,
            Message::Close(_) => anyhow::bail!("ElevenLabs RT: closed before final transcript"),
            _ => continue,
        };
        let resp: serde_json::Value = serde_json::from_str(&text)?;
        check_error(&resp)?;
        let committed = match resp["message_type"].as_str() {
            Some("committed_transcript" | "committed_transcript_with_timestamps") => true,
            Some("partial_transcript") => false,
            _ => continue,
        };
        let text = resp["text"].as_str().unwrap_or_default().trim();
        let display = if transcript.is_empty() || text.is_empty() {
            format!("{transcript}{text}")
        } else {
            format!("{transcript} {text}")
        };
        if let Some(tx) = &delta_tx {
            let _ = tx.send(display.clone());
        }
        if committed {
            transcript = display;
            match commits.recv().await {
                Some(true) => return Ok(transcript),
                Some(false) => continue,
                None => anyhow::bail!("ElevenLabs RT: audio stopped before final commit"),
            }
        }
    }
}

/// Transcribe a complete WAV audio buffer via the realtime WebSocket.
/// Opens a connection, streams the audio, and collects the final transcript.
pub async fn transcribe(
    api_key: &str,
    model: &str,
    audio_wav: Vec<u8>,
    options: Option<&serde_json::Value>,
) -> Result<String> {
    let pcm = wav_to_pcm_i16le(&audio_wav)?;
    let (write, read) = connect(api_key, model, options).await?.split();
    let (tx, rx) = mpsc::unbounded_channel();
    let (_, text) = futures_util::try_join!(
        send_audio(write, futures_util::stream::iter([pcm]), tx),
        read_transcript(read, rx, None)
    )?;
    Ok(text)
}

/// Start a streaming WebSocket session. Returns handles for the sender and reader tasks.
/// The caller should drop `audio_rx` (by dropping the sender side) to signal end-of-audio,
/// then await the handles.
pub async fn start_streaming(
    api_key: &str,
    model: &str,
    mut audio_rx: tokio::sync::mpsc::Receiver<Vec<f32>>,
    options: Option<serde_json::Value>,
    delta_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> Result<StreamingHandles> {
    let (write, read) = connect(api_key, model, options.as_ref()).await?.split();
    let (tx, rx) = mpsc::unbounded_channel();
    let frames = futures_util::stream::poll_fn(move |cx| audio_rx.poll_recv(cx)).map(|frame| {
        frame
            .into_iter()
            .flat_map(|s| ((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes())
            .collect()
    });
    let sender_handle = tokio::spawn(send_audio(write, frames, tx));
    let reader_handle = tokio::spawn(read_transcript(read, rx, delta_tx));

    Ok(StreamingHandles {
        sender_handle,
        reader_handle,
    })
}

/// Convert WAV bytes to raw PCM i16 little-endian bytes.
/// Assumes the input is a standard WAV with a 44-byte header, 16kHz, mono, 16-bit.
/// If the input is too short or doesn't look like WAV, returns the raw bytes as-is
/// (the server may still handle it depending on the audio_format setting).
fn wav_to_pcm_i16le(wav: &[u8]) -> Result<Vec<u8>> {
    // Standard WAV header is 44 bytes; look for "RIFF" magic
    if wav.len() > 44 && &wav[0..4] == b"RIFF" {
        // Find the "data" sub-chunk
        let mut pos = 12; // skip RIFF header
        while pos + 8 < wav.len() {
            let chunk_id = &wav[pos..pos + 4];
            let chunk_size =
                u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]])
                    as usize;
            if chunk_id == b"data" {
                let data_start = pos + 8;
                let data_end = (data_start + chunk_size).min(wav.len());
                return Ok(wav[data_start..data_end].to_vec());
            }
            pos += 8 + chunk_size;
            // Align to even byte boundary
            if pos % 2 != 0 {
                pos += 1;
            }
        }
        // Fallback: skip the standard 44-byte header
        Ok(wav[44..].to_vec())
    } else {
        // Not WAV — assume raw PCM already
        Ok(wav.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[test]
    fn request_keeps_credentials_out_of_urls_and_logs() -> Result<()> {
        let opts = serde_json::json!({"language": "en&token=injected"});
        let request = build_request("private-key", "scribe_v2", Some(&opts))?;
        assert_eq!(request.headers()["xi-api-key"], "private-key");
        assert!(!format!("{request:?}").contains("private-key"));
        let query = request.uri().query().expect("query");
        assert!(query.contains("model_id=scribe_v2_realtime"));
        assert!(query.contains("language_code=en%26token%3Dinjected"));
        assert!(!query.contains("xi-api-key"));
        assert!(request.headers()["xi-api-key"].is_sensitive());
        assert_eq!(
            build_request("bad\nkey", "", None).unwrap_err().to_string(),
            "Invalid ElevenLabs API key for HTTP authorization"
        );
        Ok(())
    }

    #[test]
    fn explicit_model_and_automatic_language() -> Result<()> {
        let opts = serde_json::json!({"language": "auto"});
        let request = build_request("key", "custom", Some(&opts))?;
        let query = request.uri().query().expect("query");
        assert!(query.contains("model_id=custom"));
        assert!(!query.contains("language_code"));
        Ok(())
    }

    #[tokio::test]
    async fn multiple_segments_finish_without_server_disconnect() -> Result<()> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut messages = Vec::new();
        let sink = futures_util::sink::unfold(&mut messages, |messages, msg: Message| async move {
            messages.push(msg);
            Ok(messages)
        });
        let frames = stream::iter([vec![0; SEGMENT_BYTES], vec![1; CHUNK_SIZE]]);
        send_audio(Box::pin(sink), frames, tx).await?;
        let mut committed = Vec::new();
        for (index, msg) in messages.iter().enumerate() {
            let data: serde_json::Value = serde_json::from_str(msg.to_text()?)?;
            if data["commit"] == true {
                committed.push(index + 1);
            }
            assert!(!data["audio_base_64"].as_str().unwrap().is_empty());
        }
        let boundary = SEGMENT_BYTES / CHUNK_SIZE;
        assert_eq!(committed, [boundary, boundary + 1]);
        let events = stream::iter([
            Ok(Message::text(
                r#"{"message_type":"committed_transcript","text":"first"}"#,
            )),
            Ok(Message::text(
                r#"{"message_type":"partial_transcript","text":"sec"}"#,
            )),
            Ok(Message::text(
                r#"{"message_type":"committed_transcript","text":"second"}"#,
            )),
        ])
        .chain(stream::pending());
        let (preview, mut updates) = mpsc::unbounded_channel();
        let text = tokio::time::timeout(
            Duration::from_secs(1),
            read_transcript(events, rx, Some(preview)),
        )
        .await??;
        assert_eq!(text, "first second");
        assert_eq!(updates.try_recv()?, "first");
        assert_eq!(updates.try_recv()?, "first sec");
        assert_eq!(updates.try_recv()?, text);
        Ok(())
    }

    #[tokio::test]
    async fn premature_close_is_not_a_successful_transcript() {
        let (_tx, rx) = mpsc::unbounded_channel();
        let events = stream::iter([Ok(Message::Close(None))]);
        assert!(read_transcript(events, rx, None).await.is_err());
    }
}
