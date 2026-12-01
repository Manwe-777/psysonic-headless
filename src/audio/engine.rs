use std::num::NonZero;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rodio::cpal::StreamError;
use rodio::source::EmptyCallback;
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use symphonia::core::io::MediaSource;

use super::decode::{Decoder, StreamSource};
use super::devices::find_device;
use super::eq::Equalizer;

/// What the engine tells the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineEvent {
    /// The track appended with this token played to its end.
    Ended { token: u64 },
    /// The output with this id stopped working (the sound server restarted, the device went away):
    /// drop it with [`Engine::discard_failed`] and play on through a new one.
    OutputFailed { output: u64 },
}

/// A decoded track, ready to play. Decoding happens before the engine is locked.
pub struct LoadedTrack {
    pub token: u64,
    pub sample_rate: u32,
    /// Where in the track it starts playing.
    pub start: Duration,
    gain: f32,
    source: Decoder,
}

impl LoadedTrack {
    /// Opens a stream that may still be downloading, positioned at `start`: it blocks until the
    /// format is known and the audio at `start` has arrived, so nothing plays from elsewhere first.
    /// `hint` is the container's file extension, if known.
    pub fn decode(token: u64, media: StreamSource, hint: Option<&str>, gain: f32, start: Duration) -> Result<Self> {
        let random_access = media.random_access();
        Self::open(token, Box::new(media), random_access, hint, gain, start)
    }

    /// Opens a cached file, positioned at `start`.
    pub fn decode_file(
        token: u64,
        file: std::fs::File,
        hint: Option<&str>,
        gain: f32,
        start: Duration,
    ) -> Result<Self> {
        Self::open(token, Box::new(file), true, hint, gain, start)
    }

    fn open(
        token: u64,
        media: Box<dyn MediaSource>,
        random_access: bool,
        hint: Option<&str>,
        gain: f32,
        start: Duration,
    ) -> Result<Self> {
        let mut source =
            Decoder::open(media, hint, random_access).map_err(|e| anyhow!("could not decode the track: {e}"))?;
        let start = if start.is_zero() {
            start
        } else {
            match source.try_seek(start) {
                Ok(()) => start,
                Err(e) => {
                    warn!("could not start at {start:?}, starting from the beginning: {e}");
                    Duration::ZERO
                }
            }
        };
        Ok(Self {
            token,
            sample_rate: source.sample_rate().get(),
            start,
            gain,
            source,
        })
    }
}

struct Output {
    id: u64,
    _sink: MixerDeviceSink,
    player: Player,
    sample_rate: u32,
    /// Where the playing track started (in nanoseconds): the player counts from there.
    offset: Arc<AtomicU64>,
}

struct Inner {
    output: Option<Output>,
    /// How many outputs were opened: the next one's id.
    opened: u64,
    volume: f32,
}

/// Plays decoded tracks back to back on one output device. Tracks queued with [`Engine::append`]
/// follow the current one without a gap; the device is reopened when a track's sample rate differs
/// from the open one, so it plays at its own rate (no resampling) when the device supports it.
pub struct Engine {
    device: Option<String>,
    events: UnboundedSender<EngineEvent>,
    eq: Equalizer,
    inner: Mutex<Inner>,
}

impl Engine {
    pub fn new(device: Option<String>, volume: f32, eq: Equalizer, events: UnboundedSender<EngineEvent>) -> Self {
        Self {
            device,
            events,
            eq,
            inner: Mutex::new(Inner {
                output: None,
                opened: 0,
                volume,
            }),
        }
    }

    fn open(&self, id: u64, sample_rate: u32, volume: f32) -> Result<Output> {
        let device = match &self.device {
            Some(name) => find_device(name)?,
            None => {
                use rodio::cpal::traits::HostTrait;
                rodio::cpal::default_host()
                    .default_output_device()
                    .ok_or_else(|| anyhow!("no output device"))?
            }
        };
        let rate = NonZero::new(sample_rate).ok_or_else(|| anyhow!("a track without a sample rate"))?;
        let on_error = self.error_callback(id);
        let mut sink = match DeviceSinkBuilder::from_device(device.clone())?
            .with_sample_rate(rate)
            .with_error_callback(on_error.clone())
            .open_stream()
        {
            Ok(sink) => sink,
            Err(e) => {
                // The device can't run at this rate: play at its own rate, resampled.
                warn!("the output device does not take {sample_rate} Hz ({e}); resampling");
                DeviceSinkBuilder::from_device(device)?
                    .with_error_callback(on_error)
                    .open_sink_or_fallback()
                    .context("could not open the output device")?
            }
        };
        sink.log_on_drop(false);
        let opened = sink.config().sample_rate().get();
        info!(rate = opened, "output open");
        let player = Player::connect_new(sink.mixer());
        player.set_volume(volume);
        // Keyed by the rate it was opened for, even after a fallback: later tracks at that rate reuse it.
        Ok(Output {
            id,
            _sink: sink,
            player,
            sample_rate,
            offset: Arc::new(AtomicU64::new(0)),
        })
    }

    /// What the audio thread calls on a stream error. A broken ALSA stream reports the same error on
    /// every poll, thousands of times a second, until it is closed: report it once and leave the
    /// rest to the player. Underruns are not failures: the stream recovers from them by itself.
    fn error_callback(&self, id: u64) -> impl FnMut(StreamError) + Clone + Send + 'static {
        let events = self.events.clone();
        let failed = Arc::new(AtomicBool::new(false));
        move |err| {
            if matches!(err, StreamError::BufferUnderrun) || failed.swap(true, Ordering::Relaxed) {
                return;
            }
            warn!("the audio output failed: {err}");
            let _ = events.send(EngineEvent::OutputFailed { output: id });
        }
    }

    /// Closes the output with this id, if it is still the open one, and returns where its track was
    /// and whether it was paused, to play on from there through a new output.
    pub fn discard_failed(&self, output: u64) -> Option<(Duration, bool)> {
        let mut inner = self.inner.lock().unwrap();
        let o = inner.output.take_if(|o| o.id == output)?;
        let position = o.player.get_pos() + Duration::from_nanos(o.offset.load(Ordering::Relaxed));
        Some((position, o.player.is_paused()))
    }

    /// The open output's id and the position in its track, while something should be playing
    /// (not paused, not run dry): if the position stops moving, the output stalled.
    pub fn progress(&self) -> Option<(u64, Duration)> {
        let inner = self.inner.lock().unwrap();
        let o = inner.output.as_ref()?;
        if o.player.is_paused() || o.player.empty() {
            return None;
        }
        Some((
            o.id,
            o.player.get_pos() + Duration::from_nanos(o.offset.load(Ordering::Relaxed)),
        ))
    }

    fn push(&self, output: &Output, track: LoadedTrack) {
        let token = track.token;
        output.player.append(self.eq.apply(track.source.amplify(track.gain)));
        let events = self.events.clone();
        let offset = output.offset.clone();
        output.player.append(EmptyCallback::new(Box::new(move || {
            offset.store(0, Ordering::Relaxed); // a track that follows starts at its beginning
            let _ = events.send(EngineEvent::Ended { token });
        })));
    }

    /// Stops whatever plays and plays this track now.
    pub fn play_now(&self, track: LoadedTrack) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let reuse = inner
            .output
            .as_ref()
            .is_some_and(|o| o.sample_rate == track.sample_rate);
        if reuse {
            inner.output.as_ref().unwrap().player.clear();
        } else {
            inner.output = None; // close the old device before opening it at the new rate
            inner.opened += 1;
            inner.output = Some(self.open(inner.opened, track.sample_rate, inner.volume)?);
        }
        let output = inner.output.as_ref().unwrap();
        output.offset.store(track.start.as_nanos() as u64, Ordering::Relaxed);
        self.push(output, track);
        output.player.play();
        Ok(())
    }

    /// Queues a track right after the current one, for a gapless change. Returns the track back when
    /// it can't follow seamlessly (nothing plays, or another sample rate): play it with `play_now`
    /// once the current track ends.
    pub fn append(&self, track: LoadedTrack) -> Option<LoadedTrack> {
        let inner = self.inner.lock().unwrap();
        match inner.output.as_ref() {
            Some(output) if output.sample_rate == track.sample_rate && !output.player.empty() => {
                self.push(output, track);
                None
            }
            _ => Some(track),
        }
    }

    /// Drops everything queued and playing.
    pub fn stop(&self) {
        if let Some(output) = self.inner.lock().unwrap().output.as_ref() {
            output.player.clear();
        }
    }

    pub fn pause(&self) {
        if let Some(output) = self.inner.lock().unwrap().output.as_ref() {
            output.player.pause();
        }
    }

    pub fn resume(&self) {
        if let Some(output) = self.inner.lock().unwrap().output.as_ref() {
            output.player.play();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .output
            .as_ref()
            .is_none_or(|o| o.player.is_paused())
    }

    /// Seeks within the current track.
    pub fn seek(&self, position: Duration) -> Result<()> {
        if let Some(output) = self.inner.lock().unwrap().output.as_ref() {
            output
                .player
                .try_seek(position)
                .map_err(|e| anyhow!("could not seek: {e}"))?;
            output.offset.store(0, Ordering::Relaxed); // the player counts from the seek target
        }
        Ok(())
    }

    /// The position in the current track.
    pub fn position(&self) -> Duration {
        self.inner
            .lock()
            .unwrap()
            .output
            .as_ref()
            .map(|o| o.player.get_pos() + Duration::from_nanos(o.offset.load(Ordering::Relaxed)))
            .unwrap_or_default()
    }

    /// Volume from 0.0 to 1.0.
    pub fn set_volume(&self, volume: f32) {
        let mut inner = self.inner.lock().unwrap();
        inner.volume = volume.clamp(0.0, 1.0);
        if let Some(output) = inner.output.as_ref() {
            output.player.set_volume(inner.volume);
        }
    }

    pub fn volume(&self) -> f32 {
        self.inner.lock().unwrap().volume
    }
}
