//! Settings and meters shared lock-free between the UI, keyer and audio threads.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Relaxed)
    }
    /// Raise to `v` if larger (peak hold).
    pub fn raise(&self, v: f32) {
        // Non-negative floats order the same way as their bit patterns.
        self.0.fetch_max(v.max(0.0).to_bits(), Relaxed);
    }
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Relaxed))
    }
}

#[derive(Default)]
pub struct Params {
    // Linear gains
    pub tone_gain: AtomicF32,
    pub mic_gain: AtomicF32,
    pub monitor_gain: AtomicF32,
    /// Mic gain while keying (1.0 = no ducking).
    pub duck_gain: AtomicF32,
    // Tone shaping
    pub pitch_hz: AtomicF32,
    pub edge_ms: AtomicF32,
    pub edge_shape: AtomicU32,
    pub harmonics: AtomicF32,
    // Keyer (paddle and text input only)
    pub char_wpm: AtomicF32,
    pub text_wpm: AtomicF32,
    pub mode_b: AtomicBool,
    pub swap_paddles: AtomicBool,
    // Written by the engine
    pub key_down: AtomicBool,
    pub mic_peak: AtomicF32,
    pub out_peak: AtomicF32,
}
