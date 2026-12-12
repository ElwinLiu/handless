use std::{
    io::Error,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, Sample, SizedSample,
};

use crate::audio_toolkit::{
    audio::{AudioVisualiser, FrameResampler},
    constants,
    vad::{self, VadFrame},
    VoiceActivityDetector,
};

enum Cmd {
    Start(Option<tokio::sync::mpsc::Sender<Vec<f32>>>),
    Stop(mpsc::Sender<Vec<f32>>),
    Shutdown,
}

pub struct AudioRecorder {
    device: Option<Device>,
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    level_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
}

impl AudioRecorder {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(AudioRecorder {
            device: None,
            cmd_tx: None,
            worker_handle: None,
            vad: None,
            level_cb: None,
        })
    }

    pub fn with_vad(mut self, vad: Box<dyn VoiceActivityDetector>) -> Self {
        self.vad = Some(Arc::new(Mutex::new(vad)));
        self
    }

    pub fn with_level_callback<F>(mut self, cb: F) -> Self
    where
        F: Fn(Vec<f32>) + Send + Sync + 'static,
    {
        self.level_cb = Some(Arc::new(cb));
        self
    }

    pub fn open(&mut self, device: Option<Device>) -> Result<(), Box<dyn std::error::Error>> {
        if self.worker_handle.is_some() {
            return Ok(()); // already open
        }

        let (sample_tx, sample_rx) = mpsc::channel::<Vec<f32>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();

        let host = crate::audio_toolkit::get_cpal_host();
        let device = match device {
            Some(dev) => dev,
            None => host
                .default_input_device()
                .ok_or_else(|| Error::new(std::io::ErrorKind::NotFound, "No input device found"))?,
        };

        let thread_device = device.clone();
        let vad = self.vad.clone();
        // Move the optional level callback into the worker thread
        let level_cb = self.level_cb.clone();

        // A spawned thread doesn't guarantee that Core Audio opened the device.
        // Publish the command channel only after the worker confirms playback.
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || match Self::open_stream(&thread_device, sample_tx) {
                Ok((_stream, sample_rate)) => {
                    if ready_tx.send(Ok(())).is_ok() {
                        run_consumer(sample_rate, vad, sample_rx, cmd_rx, level_cb);
                    }
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error.to_string()));
                }
            })?;
        ready_rx
            .recv_timeout(Duration::from_secs(10))?
            .map_err(Error::other)?;

        self.device = Some(device);
        self.cmd_tx = Some(cmd_tx);
        self.worker_handle = Some(worker);

        Ok(())
    }

    fn open_stream(
        device: &Device,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<(cpal::Stream, u32), Box<dyn std::error::Error>> {
        let config = Self::get_preferred_config(device)?;
        let channels = usize::from(config.channels());
        let sample_rate = config.sample_rate().0;
        if channels == 0 || sample_rate == 0 {
            return Err(Error::other("Invalid microphone configuration").into());
        }
        log::info!("Using device {:?}: {:?}", device.name(), config);
        let stream = match config.sample_format() {
            cpal::SampleFormat::U8 => Self::build_stream::<u8>(device, &config, tx, channels),
            cpal::SampleFormat::I8 => Self::build_stream::<i8>(device, &config, tx, channels),
            cpal::SampleFormat::I16 => Self::build_stream::<i16>(device, &config, tx, channels),
            cpal::SampleFormat::I32 => Self::build_stream::<i32>(device, &config, tx, channels),
            cpal::SampleFormat::F32 => Self::build_stream::<f32>(device, &config, tx, channels),
            other => {
                return Err(
                    Error::other(format!("Unsupported microphone format: {other:?}")).into(),
                )
            }
        }?;
        stream.play()?;
        Ok((stream, sample_rate))
    }

    fn send(&self, command: Cmd) -> Result<(), Box<dyn std::error::Error>> {
        self.cmd_tx
            .as_ref()
            .ok_or_else(|| Error::other("Microphone is not open"))?
            .send(command)?;
        Ok(())
    }

    pub fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.send(Cmd::Start(None))
    }

    pub fn start_with_stream_tap(
        &self,
        tap_tx: tokio::sync::mpsc::Sender<Vec<f32>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.send(Cmd::Start(Some(tap_tx)))
    }

    pub fn stop(&self) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
        let (resp_tx, resp_rx) = mpsc::channel();
        self.send(Cmd::Stop(resp_tx))?;
        Ok(resp_rx.recv_timeout(Duration::from_secs(10))?)
    }

    pub fn close(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        self.device = None;
        Ok(())
    }

    fn build_stream<T>(
        device: &cpal::Device,
        config: &cpal::SupportedStreamConfig,
        sample_tx: mpsc::Sender<Vec<f32>>,
        channels: usize,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: Sample + SizedSample + Send + 'static,
        f32: cpal::FromSample<T>,
    {
        let mut output_buffer = Vec::new();

        let stream_cb = move |data: &[T], _: &cpal::InputCallbackInfo| {
            output_buffer.clear();

            if channels == 1 {
                // Direct conversion without intermediate Vec
                output_buffer.extend(data.iter().map(|&sample| sample.to_sample::<f32>()));
            } else {
                // Convert to mono directly
                let frame_count = data.len() / channels;
                output_buffer.reserve(frame_count);

                for frame in data.chunks_exact(channels) {
                    let mono_sample = frame
                        .iter()
                        .map(|&sample| sample.to_sample::<f32>())
                        .sum::<f32>()
                        / channels as f32;
                    output_buffer.push(mono_sample);
                }
            }

            if sample_tx.send(output_buffer.clone()).is_err() {
                log::error!("Failed to send samples");
            }
        };

        device.build_input_stream(
            &config.clone().into(),
            stream_cb,
            |err| log::error!("Stream error: {}", err),
            None,
        )
    }

    fn get_preferred_config(
        device: &cpal::Device,
    ) -> Result<cpal::SupportedStreamConfig, Box<dyn std::error::Error>> {
        let supported_configs = device.supported_input_configs()?;
        let mut best_config: Option<cpal::SupportedStreamConfigRange> = None;

        // Try to find a config that supports 16kHz, prioritizing better formats
        for config_range in supported_configs {
            if config_range.min_sample_rate().0 <= constants::WHISPER_SAMPLE_RATE
                && config_range.max_sample_rate().0 >= constants::WHISPER_SAMPLE_RATE
            {
                match best_config {
                    None => best_config = Some(config_range),
                    Some(ref current) => {
                        // Prioritize F32 > I16 > I32 > others
                        let score = |fmt: cpal::SampleFormat| match fmt {
                            cpal::SampleFormat::F32 => 4,
                            cpal::SampleFormat::I16 => 3,
                            cpal::SampleFormat::I32 => 2,
                            _ => 1,
                        };

                        if score(config_range.sample_format()) > score(current.sample_format()) {
                            best_config = Some(config_range);
                        }
                    }
                }
            }
        }

        if let Some(config) = best_config {
            return Ok(config.with_sample_rate(cpal::SampleRate(constants::WHISPER_SAMPLE_RATE)));
        }

        // If no config supports 16kHz, fall back to default
        Ok(device.default_input_config()?)
    }
}

fn run_consumer(
    in_sample_rate: u32,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    sample_rx: mpsc::Receiver<Vec<f32>>,
    cmd_rx: mpsc::Receiver<Cmd>,
    level_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
) {
    let mut frame_resampler = FrameResampler::new(
        in_sample_rate as usize,
        constants::WHISPER_SAMPLE_RATE as usize,
        Duration::from_millis(30),
    );

    let mut processed_samples = Vec::<f32>::new();
    let mut recording = false;
    let mut stream_tap: Option<tokio::sync::mpsc::Sender<Vec<f32>>> = None;

    // ---------- spectrum visualisation setup ---------------------------- //
    const BUCKETS: usize = 16;
    const WINDOW_SIZE: usize = 512;
    let mut visualizer = AudioVisualiser::new(
        in_sample_rate,
        WINDOW_SIZE,
        BUCKETS,
        400.0,  // vocal_min_hz
        4000.0, // vocal_max_hz
    );

    fn handle_frame(
        samples: &[f32],
        recording: bool,
        vad: &Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
        out_buf: &mut Vec<f32>,
        stream_tap: &Option<tokio::sync::mpsc::Sender<Vec<f32>>>,
    ) {
        if !recording {
            return;
        }

        if let Some(vad_arc) = vad {
            let mut det = vad_arc.lock().unwrap();
            match det.push_frame(samples).unwrap_or(VadFrame::Speech(samples)) {
                VadFrame::Speech(buf) => {
                    out_buf.extend_from_slice(buf);
                    if let Some(tap) = stream_tap {
                        let _ = tap.try_send(buf.to_vec());
                    }
                }
                VadFrame::Noise => {}
            }
        } else {
            out_buf.extend_from_slice(samples);
            if let Some(tap) = stream_tap {
                let _ = tap.try_send(samples.to_vec());
            }
        }
    }

    loop {
        // A disconnected or muted device may stop producing callbacks entirely.
        // Keep servicing Stop and Shutdown even when there are no new samples.
        match sample_rx.recv_timeout(Duration::from_millis(30)) {
            Ok(raw) => {
                // ---------- spectrum processing ---------------------------------- //
                if let Some(buckets) = visualizer.feed(&raw) {
                    if let Some(cb) = &level_cb {
                        cb(buckets);
                    }
                }

                // ---------- existing pipeline ------------------------------------ //
                frame_resampler.push(&raw, &mut |frame: &[f32]| {
                    handle_frame(frame, recording, &vad, &mut processed_samples, &stream_tap)
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // non-blocking check for a command
        loop {
            let cmd = match cmd_rx.try_recv() {
                Ok(cmd) => cmd,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            };
            match cmd {
                Cmd::Start(tap_tx) => {
                    processed_samples.clear();
                    stream_tap = tap_tx;
                    recording = true;
                    visualizer.reset();
                    if let Some(v) = &vad {
                        v.lock().unwrap().reset();
                    }
                }
                Cmd::Stop(reply_tx) => {
                    recording = false;

                    // Drain any audio chunks that were captured but not yet consumed
                    while let Ok(remaining) = sample_rx.try_recv() {
                        frame_resampler.push(&remaining, &mut |frame: &[f32]| {
                            handle_frame(frame, true, &vad, &mut processed_samples, &stream_tap)
                        });
                    }

                    frame_resampler.finish(&mut |frame: &[f32]| {
                        handle_frame(frame, true, &vad, &mut processed_samples, &stream_tap)
                    });

                    // Drop the stream tap so the receiver side knows audio is done
                    stream_tap = None;

                    let _ = reply_tx.send(std::mem::take(&mut processed_samples));
                }
                Cmd::Shutdown => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_recorder_rejects_commands() -> Result<(), Box<dyn std::error::Error>> {
        let recorder = AudioRecorder::new()?;
        assert!(recorder.start().is_err());
        assert!(recorder
            .start_with_stream_tap(tokio::sync::mpsc::channel(1).0)
            .is_err());
        assert!(recorder.stop().is_err());
        Ok(())
    }

    #[test]
    fn silent_device_still_processes_stop_and_shutdown() -> Result<(), Box<dyn std::error::Error>> {
        let (samples, rx) = mpsc::channel();
        let (cmd, commands) = mpsc::channel();
        let (reply, result) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            run_consumer(16000, None, rx, commands, None);
            let _ = done.send(());
        });
        cmd.send(Cmd::Start(None))?;
        cmd.send(Cmd::Stop(reply))?;
        assert!(result.recv_timeout(Duration::from_secs(2))?.is_empty());
        cmd.send(Cmd::Shutdown)?;
        finished.recv_timeout(Duration::from_secs(2))?;
        drop(samples);
        worker.join().expect("consumer exits normally");
        Ok(())
    }
}
