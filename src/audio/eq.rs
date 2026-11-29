//! The 10-band equalizer, Psysonic's: peaking filters at fixed bands with a pre-gain, applied to
//! every track. Off until switched on from the hub; while off, samples pass through untouched.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use biquad::{Biquad, Coefficients, DirectForm2Transposed, ToHertz, Type as FilterType};
use rodio::Source;

pub const BANDS: usize = 10;
const BANDS_HZ: [f32; BANDS] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
const Q: f32 = 1.41;
/// The settings are looked at again every this many samples.
const CHECK_INTERVAL: usize = 1024;
pub const GAIN_LIMIT: f32 = 12.0;
pub const PRE_GAIN_MIN: f32 = -30.0;
pub const PRE_GAIN_MAX: f32 = 6.0;

/// What the equalizer is set to.
#[derive(Debug, Clone, PartialEq)]
pub struct EqSettings {
    pub enabled: bool,
    /// dB before the bands.
    pub pre_gain: f32,
    /// dB per band.
    pub gains: [f32; BANDS],
    /// The preset these values came from, if any.
    pub preset: Option<String>,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            pre_gain: 0.0,
            gains: [0.0; BANDS],
            preset: Some("Flat".into()),
        }
    }
}

impl EqSettings {
    /// The same settings within the allowed ranges (a value that is not a number counts as 0 dB).
    pub fn clamped(mut self) -> Self {
        let clamp = |v: f32, lo: f32, hi: f32| if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
        self.pre_gain = clamp(self.pre_gain, PRE_GAIN_MIN, PRE_GAIN_MAX);
        for g in &mut self.gains {
            *g = clamp(*g, -GAIN_LIMIT, GAIN_LIMIT);
        }
        self.preset = self
            .preset
            .map(|p| p.trim().chars().take(40).collect::<String>())
            .filter(|p| !p.is_empty());
        self
    }
}

#[derive(Debug, Default)]
struct Shared {
    enabled: AtomicBool,
    pre_gain: AtomicU32,
    gains: [AtomicU32; BANDS],
    preset: Mutex<Option<String>>,
}

/// The equalizer's settings, shared by the hub client (which changes them) and every playing track
/// (which picks a change up within a few milliseconds).
#[derive(Debug, Clone)]
pub struct Equalizer(Arc<Shared>);

impl Default for Equalizer {
    fn default() -> Self {
        let eq = Self(Arc::default());
        eq.set(&EqSettings::default());
        eq
    }
}

impl Equalizer {
    pub fn settings(&self) -> EqSettings {
        let s = &self.0;
        EqSettings {
            enabled: s.enabled.load(Ordering::Relaxed),
            pre_gain: f32::from_bits(s.pre_gain.load(Ordering::Relaxed)),
            gains: std::array::from_fn(|i| f32::from_bits(s.gains[i].load(Ordering::Relaxed))),
            preset: s.preset.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }

    /// Changes the settings (clamped to the allowed ranges).
    pub fn set(&self, settings: &EqSettings) {
        let settings = settings.clone().clamped();
        let s = &self.0;
        for (atomic, gain) in s.gains.iter().zip(settings.gains) {
            atomic.store(gain.to_bits(), Ordering::Relaxed);
        }
        s.pre_gain.store(settings.pre_gain.to_bits(), Ordering::Relaxed);
        s.enabled.store(settings.enabled, Ordering::Relaxed);
        *s.preset.lock().unwrap_or_else(|e| e.into_inner()) = settings.preset;
    }

    /// A track played through the equalizer.
    pub(crate) fn apply<S: Source<Item = f32>>(&self, inner: S) -> EqSource<S> {
        EqSource::new(inner, self.0.clone())
    }
}

fn coefficients(sample_rate: u32, band: usize, gain_db: f32) -> Option<Coefficients<f32>> {
    let freq = BANDS_HZ[band].clamp(20.0, (sample_rate as f32 / 2.0) - 100.0);
    Coefficients::<f32>::from_params(FilterType::PeakingEQ(gain_db), (sample_rate as f32).hz(), freq.hz(), Q).ok()
}

pub(crate) struct EqSource<S: Source<Item = f32>> {
    inner: S,
    channels: rodio::ChannelCount,
    shared: Arc<Shared>,
    filters: [[DirectForm2Transposed<f32>; 2]; BANDS],
    current_gains: [f32; BANDS],
    pre_gain_factor: f32,
    enabled: bool,
    sample_counter: usize,
    channel_idx: usize,
}

impl<S: Source<Item = f32>> EqSource<S> {
    fn new(inner: S, shared: Arc<Shared>) -> Self {
        let sample_rate = inner.sample_rate().get();
        let channels = inner.channels();
        let flat = coefficients(sample_rate, 0, 0.0)
            .or_else(|| coefficients(48_000, 5, 0.0))
            .expect("a flat filter always has coefficients");
        let filters = std::array::from_fn(|band| {
            let c = coefficients(sample_rate, band, 0.0).unwrap_or(flat);
            std::array::from_fn(|_| DirectForm2Transposed::<f32>::new(c))
        });
        let mut source = Self {
            inner,
            channels,
            shared,
            filters,
            current_gains: [0.0; BANDS],
            pre_gain_factor: 1.0,
            enabled: false,
            sample_counter: 0,
            channel_idx: 0,
        };
        source.refresh();
        source
    }

    /// Picks up changed settings: new coefficients for bands whose gain moved.
    fn refresh(&mut self) {
        let sample_rate = self.inner.sample_rate().get();
        for band in 0..BANDS {
            let gain_db = f32::from_bits(self.shared.gains[band].load(Ordering::Relaxed));
            if (gain_db - self.current_gains[band]).abs() > 0.01
                && let Some(c) = coefficients(sample_rate, band, gain_db)
            {
                self.current_gains[band] = gain_db;
                for filter in &mut self.filters[band] {
                    filter.update_coefficients(c);
                }
            }
        }
        let pre_gain_db = f32::from_bits(self.shared.pre_gain.load(Ordering::Relaxed));
        self.pre_gain_factor = 10_f32.powf(pre_gain_db / 20.0);
        self.enabled = self.shared.enabled.load(Ordering::Relaxed);
    }
}

impl<S: Source<Item = f32>> Iterator for EqSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        if self.sample_counter.is_multiple_of(CHECK_INTERVAL) {
            self.refresh();
        }
        self.sample_counter = self.sample_counter.wrapping_add(1);

        let ch = self.channel_idx.min(1);
        self.channel_idx = (self.channel_idx + 1) % self.channels.get() as usize;
        if !self.enabled {
            return Some(sample);
        }
        let mut s = sample * self.pre_gain_factor;
        for filters in &mut self.filters {
            s = filters[ch].run(s);
        }
        Some(s.clamp(-1.0, 1.0))
    }
}

impl<S: Source<Item = f32>> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        // Fresh filter state, so nothing from before the seek rings on after it.
        let sample_rate = self.inner.sample_rate().get();
        for band in 0..BANDS {
            let gain_db = f32::from_bits(self.shared.gains[band].load(Ordering::Relaxed));
            if let Some(c) = coefficients(sample_rate, band, gain_db) {
                self.current_gains[band] = gain_db;
                self.filters[band] = std::array::from_fn(|_| DirectForm2Transposed::<f32>::new(c));
            }
        }
        self.channel_idx = 0;
        self.sample_counter = 0;
        self.inner.try_seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZero;

    use rodio::buffer::SamplesBuffer;

    use super::*;

    /// A 1 kHz sine, stereo, at 48 kHz.
    fn sine(seconds: f32) -> SamplesBuffer {
        let rate = 48_000;
        let samples: Vec<f32> = (0..(rate as f32 * seconds) as usize)
            .flat_map(|n| {
                let v = 0.25 * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / rate as f32).sin();
                [v, v]
            })
            .collect();
        SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(rate).unwrap(), samples)
    }

    /// The loudest sample of the second half (after the filters settled).
    fn peak(samples: Vec<f32>) -> f32 {
        samples[samples.len() / 2..].iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    fn settings(enabled: bool, pre_gain: f32, gain_1k: f32) -> EqSettings {
        let mut gains = [0.0; BANDS];
        gains[5] = gain_1k;
        EqSettings {
            enabled,
            pre_gain,
            gains,
            preset: None,
        }
    }

    #[test]
    fn switched_off_it_leaves_every_sample_as_it_was() {
        let eq = Equalizer::default();
        eq.set(&settings(false, -10.0, 12.0));
        let out: Vec<f32> = eq.apply(sine(0.1)).collect();
        let original: Vec<f32> = sine(0.1).collect();
        assert_eq!(out, original);
    }

    #[test]
    fn boosting_a_band_makes_that_frequency_louder() {
        let eq = Equalizer::default();
        eq.set(&settings(true, 0.0, 6.0));
        let gain = peak(eq.apply(sine(0.5)).collect()) / 0.25;
        assert!((gain - 2.0).abs() < 0.1, "+6 dB is about twice as loud, got {gain}");
    }

    #[test]
    fn pre_gain_lowers_everything() {
        let eq = Equalizer::default();
        eq.set(&settings(true, -6.0, 0.0));
        let gain = peak(eq.apply(sine(0.5)).collect()) / 0.25;
        assert!((gain - 0.5).abs() < 0.03, "-6 dB is about half as loud, got {gain}");
    }

    #[test]
    fn a_change_reaches_a_track_that_is_already_playing() {
        let eq = Equalizer::default();
        let mut source = eq.apply(sine(1.0));
        let before: Vec<f32> = source.by_ref().take(48_000).collect();
        eq.set(&settings(true, -6.0, 0.0));
        let after: Vec<f32> = source.collect();
        assert!(peak(before) > 0.24);
        assert!(peak(after) < 0.13);
    }

    #[test]
    fn settings_out_of_range_are_clamped() {
        let eq = Equalizer::default();
        let mut wild = settings(true, 40.0, 99.0);
        wild.gains[0] = f32::NAN;
        wild.preset = Some("   ".into());
        eq.set(&wild);
        let s = eq.settings();
        assert_eq!(s.pre_gain, PRE_GAIN_MAX);
        assert_eq!(s.gains[5], GAIN_LIMIT);
        assert_eq!(s.gains[0], 0.0);
        assert_eq!(s.preset, None);
    }

    #[test]
    fn it_starts_off_and_flat() {
        let s = Equalizer::default().settings();
        assert!(!s.enabled);
        assert_eq!(s.gains, [0.0; BANDS]);
        assert_eq!(s.preset.as_deref(), Some("Flat"));
    }
}
