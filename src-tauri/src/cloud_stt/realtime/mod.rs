mod assemblyai;
mod deepgram;
mod doubao;
mod elevenlabs;
mod fireworks;
mod mistral;
mod openai;
mod session;
mod soniox;

pub use session::{RealtimeStreamingSession, SessionConfig, StreamingHandles};

pub async fn test_api_key(
    provider_id: &str,
    api_key: &str,
    model: &str,
    options: Option<&serde_json::Value>,
) -> anyhow::Result<()> {
    match provider_id {
        "assemblyai" => assemblyai::test_api_key(api_key, model).await,
        "deepgram" => deepgram::test_api_key(api_key, model).await,
        "doubao" => doubao::test_api_key(api_key, model, options).await,
        "elevenlabs" => elevenlabs::test_api_key(api_key, model).await,
        "fireworks" => fireworks::test_api_key(api_key, model).await,
        "mistral" => mistral::test_api_key(api_key, model).await,
        "openai_stt" => openai::test_api_key(api_key, model).await,
        "soniox" => soniox::test_api_key(api_key, model).await,
        _ => Err(anyhow::anyhow!(
            "Unknown cloud STT provider for realtime: {}",
            provider_id
        )),
    }
}

pub async fn transcribe(
    provider_id: &str,
    api_key: &str,
    model: &str,
    audio_wav: Vec<u8>,
    options: Option<&serde_json::Value>,
) -> anyhow::Result<String> {
    match provider_id {
        "assemblyai" => assemblyai::transcribe(api_key, model, audio_wav, options).await,
        "deepgram" => deepgram::transcribe(api_key, model, audio_wav, options).await,
        "doubao" => doubao::transcribe(api_key, model, audio_wav, options).await,
        "elevenlabs" => elevenlabs::transcribe(api_key, model, audio_wav, options).await,
        "fireworks" => fireworks::transcribe(api_key, model, audio_wav, options).await,
        "mistral" => mistral::transcribe(api_key, model, audio_wav, options).await,
        "openai_stt" => openai::transcribe(api_key, model, audio_wav, options).await,
        "soniox" => soniox::transcribe(api_key, model, audio_wav, options).await,
        _ => Err(anyhow::anyhow!(
            "Unknown cloud STT provider for realtime: {}",
            provider_id
        )),
    }
}

/// Handless records mono PCM16 at 16 kHz. Raw websocket audio must exclude
/// the WAV header, metadata and any padding following the data chunk.
fn pcm16(audio: &[u8]) -> anyhow::Result<&[u8]> {
    if !audio.starts_with(b"RIFF") {
        anyhow::ensure!(audio.len().is_multiple_of(2), "Incomplete PCM16 sample");
        return Ok(audio);
    }
    let reader = hound::WavReader::new(audio)?;
    let spec = reader.spec();
    anyhow::ensure!(
        spec.channels == 1
            && spec.bits_per_sample == 16
            && spec.sample_rate == 16000
            && spec.sample_format == hound::SampleFormat::Int,
        "Expected mono PCM16 WAV at 16 kHz"
    );
    let len = reader.len() as usize * 2;
    reader
        .into_inner()
        .get(..len)
        .ok_or_else(|| anyhow::anyhow!("Truncated WAV data"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_audio_excludes_container_and_metadata() -> anyhow::Result<()> {
        let mut wav = crate::audio_toolkit::audio::encode_wav_bytes(&[0.0, 1.0])?;
        let samples = [0, 0, 255, 127];
        assert_eq!(pcm16(&samples)?, samples);
        assert_eq!(pcm16(&wav)?, samples);
        wav.extend_from_slice(b"JUNK\x04\0\0\0data");
        let len = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&len.to_le_bytes());
        assert_eq!(pcm16(&wav)?, samples);
        Ok(())
    }

    #[test]
    fn invalid_audio_is_rejected() -> anyhow::Result<()> {
        let mut wav = crate::audio_toolkit::audio::encode_wav_bytes(&[0.0, 1.0])?;
        assert!(pcm16(&wav[..wav.len() - 1]).is_err());
        wav[24..28].copy_from_slice(&8000u32.to_le_bytes());
        assert!(pcm16(&wav).is_err());
        assert!(pcm16(&[1]).is_err());
        Ok(())
    }
}
