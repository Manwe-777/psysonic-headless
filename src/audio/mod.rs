//! The audio engine: decoding, gapless output to a device, ReplayGain, the equalizer.

mod decode;
mod devices;
mod engine;
mod eq;
mod gain;

pub use decode::{Download, RangeFetcher, StreamSource, stream};
pub use devices::list_devices;
pub use engine::{Engine, EngineEvent, LoadedTrack};
pub use eq::{BANDS as EQ_BANDS, EqSettings, Equalizer};
pub use gain::replay_gain_factor;
