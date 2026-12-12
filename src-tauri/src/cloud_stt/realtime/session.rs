use anyhow::Result;
use log::debug;
use tokio::task::JoinHandle;

/// Handles returned by provider `start_streaming` functions.
pub struct StreamingHandles {
    pub sender_handle: JoinHandle<Result<()>>,
    pub reader_handle: JoinHandle<Result<String>>,
}

/// Configuration for starting a realtime streaming session.
pub struct SessionConfig {
    pub provider_id: String,
    pub api_key: String,
    pub model: String,
    pub options: Option<serde_json::Value>,
    /// Optional channel for streaming transcription deltas to the UI.
    pub delta_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
}

/// An active streaming transcription session.
/// The sender task reads audio from the channel and writes to WS.
/// The reader task reads from WS and accumulates the transcript.
pub struct RealtimeStreamingSession {
    sender_handle: JoinHandle<Result<()>>,
    reader_handle: JoinHandle<Result<String>>,
}

impl RealtimeStreamingSession {
    /// Start a streaming session using the provided audio receiver.
    /// The caller creates the `mpsc::channel` and passes the receiver here;
    /// the sender side is given to the recorder's stream tap.
    pub async fn start(
        config: SessionConfig,
        audio_rx: tokio::sync::mpsc::Receiver<Vec<f32>>,
    ) -> Result<Self> {
        macro_rules! start_provider {
            ($module:ident) => {
                super::$module::start_streaming(
                    &config.api_key,
                    &config.model,
                    audio_rx,
                    config.options,
                    config.delta_tx,
                )
                .await?
            };
        }

        let handles = match config.provider_id.as_str() {
            "assemblyai" => start_provider!(assemblyai),
            "deepgram" => start_provider!(deepgram),
            "doubao" => start_provider!(doubao),
            "elevenlabs" => start_provider!(elevenlabs),
            "fireworks" => start_provider!(fireworks),
            "mistral" => start_provider!(mistral),
            "openai_stt" => start_provider!(openai),
            "soniox" => start_provider!(soniox),
            _ => {
                return Err(anyhow::anyhow!(
                    "Unknown provider for realtime streaming: {}",
                    config.provider_id
                ))
            }
        };

        debug!(
            "Realtime streaming session started for provider '{}'",
            config.provider_id
        );

        Ok(Self {
            sender_handle: handles.sender_handle,
            reader_handle: handles.reader_handle,
        })
    }

    /// Finish the streaming session. The audio sender (recorder's stream tap)
    /// should already be dropped so the sender task knows audio is done.
    /// Waits for the final transcript.
    pub async fn finish(mut self) -> Result<String> {
        // A partial transcript is unsafe to paste if the upload failed.
        (&mut self.sender_handle).await??;
        (&mut self.reader_handle).await?
    }
}

impl Drop for RealtimeStreamingSession {
    fn drop(&mut self) {
        // Dropping a Tokio handle alone detaches the task. Cancel both halves
        // so a cancelled recording cannot keep sending audio or preview text.
        self.sender_handle.abort();
        self.reader_handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_upload_does_not_return_partial_text() {
        let session = RealtimeStreamingSession {
            sender_handle: tokio::spawn(async { anyhow::bail!("upload interrupted") }),
            reader_handle: tokio::spawn(async { Ok("partial".into()) }),
        };
        assert!(session.finish().await.is_err());
    }

    #[tokio::test]
    async fn cancellation_stops_both_tasks() {
        let session = RealtimeStreamingSession {
            sender_handle: tokio::spawn(std::future::pending()),
            reader_handle: tokio::spawn(std::future::pending()),
        };
        let sender = session.sender_handle.abort_handle();
        let reader = session.reader_handle.abort_handle();
        drop(session);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !sender.is_finished() || !reader.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled tasks terminate");
    }
}
