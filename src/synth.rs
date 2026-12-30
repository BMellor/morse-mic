//! Sidetone synthesis and mixing. Everything here runs on the realtime audio thread:
//! no allocation, locking or I/O.
use crate::params::Params;
use rtrb::Consumer;
use std::{
    collections::VecDeque,
    f32::consts::{PI, TAU},
    sync::atomic::Ordering::{Acquire, Relaxed},
    time::{Duration, Instant},
};

pub const RATE: u32 = 48_000;
/// Edge queue length; far more than can occur between two audio callbacks.
pub const QUEUE: usize = 1024;
/// Slack beyond one audio buffer, to absorb MIDI and scheduling jitter.
const MARGIN: f64 = 0.004;
/// How long the mic stays ducked after the last element.
const DUCK_HANG: f32 = 0.6;

pub const SHAPES: [&str; 3] = ["Linear", "Raised cosine", "Blackman"];

/// Map linear envelope position 0..1 to amplitude.
pub fn shape(kind: u32, x: f32) -> f32 {
    match kind {
        0 => x,
        1 => 0.5 - 0.5 * (PI * x).cos(),
        // Integral of a Blackman window: the softest edge, least key-click bandwidth.
        _ => (x - (0.5 / 0.42) * (TAU * x).sin() / TAU + (0.08 / 0.42) * (2.0 * TAU * x).sin() / (2.0 * TAU))
            .clamp(0.0, 1.0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub at: Instant,
    pub down: bool,
}

/// Turns timestamped key edges into a shaped tone.
///
/// Edges are played a constant delay after they happened, at their exact sample position, so
/// element lengths are preserved whatever the audio buffer size.
pub struct Voice {
    rx: Consumer<Edge>,
    pending: VecDeque<Edge>,
    epoch: Instant,
    /// Time (seconds since epoch) that the next output sample represents.
    clock: Option<f64>,
    phase: f32,
    env: f32,
    down: bool,
}

impl Voice {
    pub fn new(rx: Consumer<Edge>) -> Self {
        Self {
            rx,
            pending: VecDeque::with_capacity(QUEUE),
            epoch: Instant::now(),
            clock: None,
            phase: 0.0,
            env: 0.0,
            down: false,
        }
    }

    /// Fill `out` with the unit-amplitude tone. Returns whether any of it was audible.
    pub fn render(&mut self, out: &mut [f32], now: Instant, p: &Params) -> bool {
        // Read the final key state *before* draining: the keyer queues an edge first and then
        // updates this flag, so an empty queue below means the flag is current.
        let truth = p.key_down.load(Acquire);
        while self.pending.len() < QUEUE {
            match self.rx.pop() {
                Ok(e) => self.pending.push_back(e),
                Err(_) => break,
            }
        }
        if self.pending.is_empty() {
            // Recovers from edges lost while this stream was not running.
            self.down = truth;
        }

        let rate = RATE as f64;
        let len = out.len() as f64 / rate;
        let want = now.duration_since(self.epoch).as_secs_f64() - len - MARGIN;
        // Follow the audio clock, steering gently towards wall time so callback jitter does not
        // reach the keying. Jump only when far off (start, xrun, buffer size change).
        let start = match self.clock {
            Some(c) if (c - want).abs() < 0.010 => c + (want - c) * 0.02,
            _ => want,
        };
        self.clock = Some(start + len);

        let kind = p.edge_shape.load(Relaxed);
        let step = 1.0 / (p.edge_ms.get().max(0.5) * 0.001 * RATE as f32);
        let inc = p.pitch_hz.get() / RATE as f32;
        let h = p.harmonics.get();
        let norm = 1.0 / (1.0 + 0.75 * h);
        let epoch = self.epoch;
        let position =
            |e: &Edge| ((e.at.saturating_duration_since(epoch).as_secs_f64() - start) * rate).round() as i64;
        let mut next = self.pending.front().map_or(i64::MAX, position);
        let mut audible = false;
        for (i, s) in out.iter_mut().enumerate() {
            while next <= i as i64 {
                self.down = self.pending.pop_front().unwrap().down;
                next = self.pending.front().map_or(i64::MAX, position);
            }
            self.env = if self.down { (self.env + step).min(1.0) } else { (self.env - step).max(0.0) };
            if self.env == 0.0 {
                self.phase = 0.0;
                *s = 0.0;
                continue;
            }
            audible = true;
            let w = TAU * self.phase;
            let wave = (w.sin() + h * (0.5 * (2.0 * w).sin() + 0.25 * (3.0 * w).sin())) * norm;
            *s = wave * shape(kind, self.env);
            self.phase = (self.phase + inc).fract();
        }
        audible
    }
}

/// Transparent below 0.8, then bends smoothly so the sum never exceeds full scale.
pub fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.8 { x } else { x.signum() * (0.8 + 0.2 * ((a - 0.8) / 0.2).tanh()) }
}

/// Mixes the tone (already in `out`) with the microphone.
#[derive(Default)]
pub struct Mixer {
    tone: f32,
    mic: f32,
    hang: f32,
}

impl Mixer {
    pub fn mix(&mut self, out: &mut [f32], keyed: bool, p: &Params, mut mic: impl FnMut() -> f32) {
        let len = out.len() as f32 / RATE as f32;
        self.hang = if keyed { DUCK_HANG } else { (self.hang - len).max(0.0) };
        let tone_to = p.tone_gain.get();
        let mic_to = p.mic_gain.get() * if self.hang > 0.0 { p.duck_gain.get() } else { 1.0 };
        let mut peak = 0f32;
        for s in out {
            // ~5 ms glide, so moving a slider never clicks
            self.tone += (tone_to - self.tone) * 0.004;
            self.mic += (mic_to - self.mic) * 0.004;
            let x = soft_limit(*s * self.tone + mic() * self.mic);
            *s = if x.is_finite() { x } else { 0.0 };
            peak = peak.max(s.abs());
        }
        p.out_peak.raise(peak);
    }
}

/// Length of a dit (PARIS timing).
pub fn dit(wpm: f32) -> Duration {
    Duration::from_secs_f32(1.2 / wpm.clamp(1.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn render_dits(block: usize, jitter: bool) -> Vec<f32> {
        let p = Params::default();
        Config::default().apply(&p);
        let (mut tx, rx) = rtrb::RingBuffer::new(QUEUE);
        let mut v = Voice::new(rx);
        let t0 = v.epoch + Duration::from_millis(200);
        let dit = Duration::from_millis(60);
        let mut edges: Vec<Edge> =
            (0..20).map(|i| Edge { at: t0 + dit * i, down: i % 2 == 0 }).collect();
        let mut all = vec![];
        for b in 1..(RATE as usize * 2 / block) {
            let mut now = v.epoch + Duration::from_secs_f64((b * block) as f64 / RATE as f64);
            if jitter {
                now += Duration::from_micros((b as u64 * 7919) % 2000);
            }
            // Only edges that have already happened are visible to the callback.
            while edges.first().is_some_and(|e| e.at <= now) {
                let e = edges.remove(0);
                tx.push(e).unwrap();
                p.key_down.store(e.down, Relaxed);
            }
            let mut buf = vec![0.0; block];
            v.render(&mut buf, now, &p);
            all.extend(buf);
        }
        all
    }

    /// Lengths (ms) of runs where the tone's level is above/below half amplitude.
    fn runs(audio: &[f32]) -> Vec<f32> {
        let win = (RATE / 600) as usize; // one cycle
        let on: Vec<bool> = audio.windows(win).map(|w| w.iter().fold(0f32, |m, x| m.max(x.abs())) > 0.5).collect();
        let mut out = vec![];
        let mut n = 0;
        for w in on.windows(2) {
            n += 1;
            if w[0] != w[1] {
                out.push(n as f32 * 1000.0 / RATE as f32);
                n = 0;
            }
        }
        out
    }

    #[test]
    fn element_lengths_survive_any_buffer_size() {
        for block in [64, 256, 1024, 2048] {
            for jitter in [false, true] {
                let r = runs(&render_dits(block, jitter));
                assert_eq!(r.len(), 20, "block {block}: {r:?}");
                for d in &r[1..] {
                    // The one-cycle detector itself is good to about a cycle (1.7 ms).
                    assert!((d - 60.0).abs() < 2.5, "block {block} jitter {jitter}: {r:?}");
                }
            }
        }
    }

    #[test]
    fn shapes_are_monotonic_and_hit_both_ends() {
        for k in 0..SHAPES.len() as u32 {
            assert!(shape(k, 0.0).abs() < 1e-5 && (shape(k, 1.0) - 1.0).abs() < 1e-5);
            assert!((shape(k, 0.5) - 0.5).abs() < 1e-5);
            assert!((0..100).all(|i| shape(k, (i + 1) as f32 / 100.0) >= shape(k, i as f32 / 100.0) - 1e-6));
        }
    }

    #[test]
    fn lost_key_up_does_not_stick() {
        let p = Params::default();
        Config::default().apply(&p);
        let (mut tx, rx) = rtrb::RingBuffer::new(QUEUE);
        let mut v = Voice::new(rx);
        tx.push(Edge { at: v.epoch, down: true }).unwrap(); // the matching key-up never arrives
        let mut buf = [0.0; 1024];
        for i in 1..20 {
            v.render(&mut buf, v.epoch + Duration::from_millis(21 * i), &p);
        }
        assert!(buf.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn limiter_never_clips() {
        for i in -400..400 {
            assert!(soft_limit(i as f32 / 100.0).abs() <= 1.0);
        }
        assert_eq!(soft_limit(0.5), 0.5);
    }

    #[test]
    fn mute_and_duck_silence_the_mic_but_not_the_tone() {
        let p = Params::default();
        let mut c = Config { tone_db: 0.0, ..Default::default() };
        c.apply(&p);
        let mut m = Mixer::default();
        // A constant 0.1 "mic" with or without a constant 0.5 "tone".
        let mut level = |p: &Params, tone: f32, keyed: bool| {
            let mut buf = [tone; 48_000];
            m.mix(&mut buf, keyed, p, || 0.1);
            buf[47_999]
        };
        assert!((level(&p, 0.0, false) - 0.1).abs() < 1e-3);
        c.mic_mute = true;
        c.apply(&p);
        assert!(level(&p, 0.0, false).abs() < 1e-3);
        assert!((level(&p, 0.5, true) - 0.5).abs() < 1e-3);
        (c.mic_mute, c.duck) = (false, true);
        c.apply(&p);
        assert!((level(&p, 0.5, true) - 0.5).abs() < 1e-3);
        level(&p, 0.0, false); // outlasts the hang time
        assert!((level(&p, 0.0, false) - 0.1).abs() < 1e-3);
    }
}
