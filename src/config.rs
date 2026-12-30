//! User settings, stored in ~/.config/m32-keyer/config.toml.
use crate::params::Params;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::atomic::Ordering::Relaxed};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub tone_db: f32,
    pub pitch_hz: f32,
    pub edge_ms: f32,
    /// Index into `synth::SHAPES`.
    pub edge_shape: u32,
    pub harmonics: f32,
    pub mic_db: f32,
    pub mic_mute: bool,
    pub duck: bool,
    /// PipeWire node name; None follows the system default.
    pub mic_device: Option<String>,
    pub monitor: bool,
    pub monitor_db: f32,
    pub char_wpm: f32,
    pub farnsworth: bool,
    pub text_wpm: f32,
    pub mode_b: bool,
    pub swap_paddles: bool,
    /// Arrow keys act as paddles and straight key.
    pub keyboard: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tone_db: -15.0,
            pitch_hz: 600.0,
            edge_ms: 6.0,
            edge_shape: 1,
            harmonics: 0.0,
            mic_db: 0.0,
            mic_mute: false,
            duck: false,
            mic_device: None,
            monitor: false,
            monitor_db: -20.0,
            char_wpm: 20.0,
            farnsworth: false,
            text_wpm: 10.0,
            mode_b: true,
            swap_paddles: false,
            keyboard: false,
        }
    }
}

fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}

impl Config {
    fn path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::home_dir().map(|h| h.join(".config")))?;
        Some(base.join("m32-keyer/config.toml"))
    }

    pub fn load() -> Self {
        let Some(text) = Self::path().and_then(|p| fs::read_to_string(p).ok()) else {
            return Self::default();
        };
        let mut c: Self = toml::from_str(&text).unwrap_or_else(|e| {
            eprintln!("ignoring invalid config file: {e}");
            Self::default()
        });
        c.sanitize();
        c
    }

    /// Hand-edited files must not be able to produce NaNs, zero rates or huge gains.
    fn sanitize(&mut self) {
        let d = Self::default();
        let fix = |v: &mut f32, lo: f32, hi: f32, default: f32| {
            *v = if v.is_finite() { v.clamp(lo, hi) } else { default };
        };
        fix(&mut self.tone_db, -60.0, 0.0, d.tone_db);
        fix(&mut self.pitch_hz, 300.0, 1200.0, d.pitch_hz);
        fix(&mut self.edge_ms, 1.0, 20.0, d.edge_ms);
        fix(&mut self.harmonics, 0.0, 1.0, d.harmonics);
        fix(&mut self.mic_db, -30.0, 20.0, d.mic_db);
        fix(&mut self.monitor_db, -60.0, 0.0, d.monitor_db);
        fix(&mut self.char_wpm, 5.0, 50.0, d.char_wpm);
        fix(&mut self.text_wpm, 3.0, 50.0, d.text_wpm);
        self.edge_shape = self.edge_shape.min(crate::synth::SHAPES.len() as u32 - 1);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, toml::to_string_pretty(self)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn apply(&self, p: &Params) {
        p.tone_gain.set(db(self.tone_db));
        p.mic_gain.set(if self.mic_mute { 0.0 } else { db(self.mic_db) });
        p.monitor_gain.set(db(self.monitor_db));
        p.duck_gain.set(if self.duck { 0.0 } else { 1.0 });
        p.pitch_hz.set(self.pitch_hz);
        p.edge_ms.set(self.edge_ms);
        p.edge_shape.store(self.edge_shape, Relaxed);
        p.harmonics.set(self.harmonics);
        p.char_wpm.set(self.char_wpm);
        p.text_wpm.set(if self.farnsworth { self.text_wpm.min(self.char_wpm) } else { self.char_wpm });
        p.mode_b.store(self.mode_b, Relaxed);
        p.swap_paddles.store(self.swap_paddles, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_sanitize() {
        let c = Config { mic_device: Some("alsa_input.x".into()), ..Default::default() };
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert!(back == c);
        let mut bad: Config = toml::from_str("tone_db = 90.0\nchar_wpm = nan\nedge_shape = 99").unwrap();
        bad.sanitize();
        assert_eq!((bad.tone_db, bad.char_wpm), (0.0, 20.0));
        assert!((bad.edge_shape as usize) < crate::synth::SHAPES.len());
    }
}
