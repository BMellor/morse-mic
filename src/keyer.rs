//! Keying thread: merges straight key, paddles and typed text into timestamped key edges.
use crate::{
    morse::{Iambic, encode},
    params::Params,
    synth::{Edge, dit},
};
use rtrb::Producer;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::Ordering::{Relaxed, Release},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

pub enum Input {
    Straight(bool, Instant),
    Paddle { dah: bool, down: bool, at: Instant },
    Text(String),
    /// Stop text and let go of everything (also sent when the M32 is unplugged).
    Release,
}

struct Output {
    params: Arc<Params>,
    queues: Vec<Producer<Edge>>,
    /// Straight, iambic, text.
    sources: [bool; 3],
    down: bool,
}

impl Output {
    fn set(&mut self, source: usize, down: bool, at: Instant) {
        self.sources[source] = down;
        let any = self.sources.contains(&true);
        if any == self.down {
            return;
        }
        self.down = any;
        for q in &mut self.queues {
            // Full only if that stream is not running; Voice then resyncs from key_down.
            let _ = q.push(Edge { at, down: any });
        }
        self.params.key_down.store(any, Release);
    }
}

pub fn run(rx: Receiver<Input>, queues: Vec<Producer<Edge>>, params: Arc<Params>) {
    let mut out = Output { params: params.clone(), queues, sources: [false; 3], down: false };
    let mut iambic = Iambic::new();
    let mut text: VecDeque<(bool, Duration)> = VecDeque::new();
    let mut text_at: Option<Instant> = None;

    loop {
        iambic.unit = dit(params.char_wpm.get());
        iambic.mode_b = params.mode_b.load(Relaxed);

        let deadline = [iambic.deadline(), text_at].into_iter().flatten().min();
        let msg = match deadline {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Input::Straight(down, at)) => {
                if down {
                    stop_text(&mut text, &mut text_at, &mut out, at);
                }
                out.set(0, down, at);
            }
            Ok(Input::Paddle { dah, down, at }) => {
                if down {
                    stop_text(&mut text, &mut text_at, &mut out, at);
                }
                let dah = dah ^ params.swap_paddles.load(Relaxed);
                if let Some((t, d)) = iambic.paddle(dah, down, at) {
                    out.set(1, d, t);
                }
            }
            Ok(Input::Text(s)) => {
                text.extend(encode(&s, params.char_wpm.get(), params.text_wpm.get()));
                if text_at.is_none() && !text.is_empty() {
                    text_at = Some(Instant::now());
                }
            }
            Ok(Input::Release) => {
                let now = Instant::now();
                stop_text(&mut text, &mut text_at, &mut out, now);
                iambic.reset();
                out.set(0, false, now);
                out.set(1, false, now);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        let now = Instant::now();
        while iambic.deadline().is_some_and(|d| d <= now) {
            if let Some((t, d)) = iambic.advance() {
                out.set(1, d, t);
            }
        }
        while let Some(t) = text_at.filter(|t| *t <= now) {
            match text.pop_front() {
                Some((down, len)) => {
                    out.set(2, down, t);
                    text_at = Some(t + len);
                }
                None => text_at = None,
            }
        }
    }
}

fn stop_text(q: &mut VecDeque<(bool, Duration)>, at: &mut Option<Instant>, out: &mut Output, now: Instant) {
    q.clear();
    *at = None;
    out.set(2, false, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn paddle_interrupts_text_and_release_lets_go() {
        let p = Arc::new(Params::default());
        crate::config::Config { char_wpm: 40.0, ..Default::default() }.apply(&p);
        let (q, mut edges) = rtrb::RingBuffer::new(1024);
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn({
            let p = p.clone();
            move || run(rx, vec![q], p)
        });
        tx.send(Input::Text("00000".into())).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(p.key_down.load(Relaxed));
        tx.send(Input::Straight(true, Instant::now())).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(p.key_down.load(Relaxed));
        tx.send(Input::Release).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!p.key_down.load(Relaxed));
        drop(tx);
        h.join().unwrap();
        let mut last = false;
        while let Ok(e) = edges.pop() {
            assert_ne!(e.down, last, "edges must alternate");
            last = e.down;
        }
        assert!(!last);
    }
}
