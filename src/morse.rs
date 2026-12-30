//! Morse table and the iambic keyer state machine (no threads or audio in here).
use std::time::{Duration, Instant};

pub fn code(c: char) -> Option<&'static str> {
    Some(match c.to_ascii_uppercase() {
        'A' => ".-", 'B' => "-...", 'C' => "-.-.", 'D' => "-..", 'E' => ".", 'F' => "..-.",
        'G' => "--.", 'H' => "....", 'I' => "..", 'J' => ".---", 'K' => "-.-", 'L' => ".-..",
        'M' => "--", 'N' => "-.", 'O' => "---", 'P' => ".--.", 'Q' => "--.-", 'R' => ".-.",
        'S' => "...", 'T' => "-", 'U' => "..-", 'V' => "...-", 'W' => ".--", 'X' => "-..-",
        'Y' => "-.--", 'Z' => "--..",
        '0' => "-----", '1' => ".----", '2' => "..---", '3' => "...--", '4' => "....-",
        '5' => ".....", '6' => "-....", '7' => "--...", '8' => "---..", '9' => "----.",
        '.' => ".-.-.-", ',' => "--..--", '?' => "..--..", '/' => "-..-.", '=' => "-...-",
        '+' => ".-.-.", '-' => "-....-", ':' => "---...", '\'' => ".----.", '"' => ".-..-.",
        '(' => "-.--.", ')' => "-.--.-", '@' => ".--.-.", '!' => "-.-.--", ';' => "-.-.-.",
        _ => return None,
    })
}

/// Key text as (down, duration) steps. `<AR>` style groups are run together as prosigns.
/// `text_wpm` below `char_wpm` stretches only the gaps (Farnsworth, ARRL timing).
pub fn encode(text: &str, char_wpm: f32, text_wpm: f32) -> Vec<(bool, Duration)> {
    let unit = 1.2 / char_wpm;
    // 50 units per PARIS: 31 inside characters, 19 in the gaps.
    let gap = if text_wpm < char_wpm { (60.0 / text_wpm - 31.0 * unit) / 19.0 } else { unit };
    let secs = Duration::from_secs_f32;
    let mut out: Vec<(bool, Duration)> = vec![];
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.last_mut().unwrap().1 = secs(7.0 * gap);
        }
        let mut prosign = false;
        for c in word.chars() {
            match c {
                '<' => prosign = true,
                '>' => {
                    if prosign && let Some(l) = out.last_mut() {
                        l.1 = secs(3.0 * gap);
                    }
                    prosign = false;
                }
                _ => {
                    let Some(code) = code(c) else { continue };
                    for e in code.chars() {
                        out.push((true, secs(if e == '-' { 3.0 * unit } else { unit })));
                        out.push((false, secs(unit)));
                    }
                    if !prosign {
                        out.last_mut().unwrap().1 = secs(3.0 * gap);
                    }
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Idle,
    Element { end: Instant },
    Space { end: Instant },
}

/// Iambic keyer. Index 0 is dit, 1 is dah.
pub struct Iambic {
    pub unit: Duration,
    pub mode_b: bool,
    held: [bool; 2],
    memory: [bool; 2],
    state: State,
    last: usize,
}

impl Iambic {
    pub fn new() -> Self {
        Self {
            unit: Duration::from_millis(60),
            mode_b: true,
            held: [false; 2],
            memory: [false; 2],
            state: State::Idle,
            last: 0,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Idle => None,
            State::Element { end } | State::Space { end } => Some(end),
        }
    }

    /// Paddle change at `t`. Returns a key edge if an element starts.
    pub fn paddle(&mut self, dah: bool, down: bool, t: Instant) -> Option<(Instant, bool)> {
        let i = dah as usize;
        if down && !self.held[i] {
            self.memory[i] = true;
        }
        self.held[i] = down;
        (down && self.state == State::Idle).then(|| self.start(i, t))
    }

    fn start(&mut self, i: usize, t: Instant) -> (Instant, bool) {
        self.memory[i] = false;
        self.last = i;
        // Mode B: a squeeze still held as an element starts earns one more opposite element.
        if self.mode_b && self.held[1 - i] {
            self.memory[1 - i] = true;
        }
        self.state = State::Element { end: t + self.unit * if i == 1 { 3 } else { 1 } };
        (t, true)
    }

    /// Call at (or after) `deadline`. Edges carry the ideal time, not the wake-up time.
    pub fn advance(&mut self) -> Option<(Instant, bool)> {
        match self.state {
            State::Idle => None,
            State::Element { end } => {
                self.state = State::Space { end: end + self.unit };
                Some((end, false))
            }
            State::Space { end } => {
                let next = [1 - self.last, self.last].into_iter().find(|&i| self.memory[i] || self.held[i]);
                if next.is_none() {
                    self.state = State::Idle;
                }
                next.map(|i| self.start(i, end))
            }
        }
    }

    pub fn reset(&mut self) {
        (self.held, self.memory, self.state) = ([false; 2], [false; 2], State::Idle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run paddle events (ms, dah, down) through the keyer, returning the sent elements.
    fn run(mode_b: bool, events: &[(u64, bool, bool)]) -> String {
        let t0 = Instant::now();
        let mut k = Iambic::new();
        k.mode_b = mode_b;
        let mut edges = vec![];
        for &(ms, dah, down) in events {
            let t = t0 + Duration::from_millis(ms);
            while k.deadline().is_some_and(|d| d <= t) {
                edges.extend(k.advance());
            }
            edges.extend(k.paddle(dah, down, t));
        }
        for _ in 0..50 {
            edges.extend(k.advance());
        }
        assert!(k.deadline().is_none());
        edges.chunks(2).map(|e| if (e[1].0 - e[0].0).as_millis() == 60 { '.' } else { '-' }).collect()
    }

    #[test]
    fn iambic() {
        assert_eq!(run(true, &[(0, false, true), (10, false, false)]), ".");
        assert_eq!(run(true, &[(0, true, true), (10, true, false)]), "-");
        // held dit repeats: 60 on + 60 off each
        assert_eq!(run(true, &[(0, false, true), (290, false, false)]), "...");
        // squeeze dah first, released during the dit: A stops, B adds a dah
        let squeeze = [(0, true, true), (20, false, true), (270, true, false), (270, false, false)];
        assert_eq!(run(false, &squeeze), "-.");
        assert_eq!(run(true, &squeeze), "-.-");
        // dit memory: tapped during a dah
        assert_eq!(run(false, &[(0, true, true), (50, false, true), (70, false, false), (90, true, false)]), "-.");
    }

    #[test]
    fn paris_timing() {
        let total = |c, t| encode("PARIS PARIS", c, t).iter().map(|s| s.1.as_secs_f32()).sum::<f32>();
        // two PARIS, minus the final word gap being only a character gap
        assert!((total(20.0, 20.0) - (6.0 - 4.0 * 0.06)).abs() < 1e-3);
        let gap = (6.0 - 31.0 * 0.06) / 19.0;
        assert!((total(20.0, 10.0) - (12.0 - 4.0 * gap)).abs() < 1e-3);
    }

    #[test]
    fn prosign_runs_together() {
        let ar = encode("<AR>", 20.0, 20.0);
        assert_eq!(ar.len(), 10);
        assert!(ar[..9].iter().filter(|s| !s.0).all(|s| (s.1.as_secs_f32() - 0.06).abs() < 1e-4));
        assert!(encode("~ <>", 20.0, 20.0).is_empty());
    }
}
