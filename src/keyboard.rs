//! Arrow keys as a key while the window has focus: Left = dit, Up = dah, Down = straight.
use crate::keyer::Input;
use eframe::egui::{Event, Key, RawInput};
use std::{
    sync::{Arc, Mutex, mpsc::Sender},
    thread,
    time::{Duration, Instant},
};

const KEYS: [Key; 3] = [Key::ArrowLeft, Key::ArrowUp, Key::ArrowDown];
/// The window redraws ~30 times a second. If it stops (hidden, frozen) while a key is held, the
/// key-up could be missed, so let go after this long.
const STALL: Duration = Duration::from_millis(500);

struct State {
    held: [bool; KEYS.len()],
    last_frame: Instant,
    tx: Sender<Input>,
}

impl State {
    fn set(&mut self, i: usize, down: bool) {
        if self.held[i] == down {
            return; // auto-repeat, or a release we already did
        }
        self.held[i] = down;
        let at = Instant::now();
        let _ = self.tx.send(match i {
            2 => Input::Straight(down, at),
            _ => Input::Paddle { dah: i == 1, down, at },
        });
    }

    fn release_all(&mut self) {
        for i in 0..KEYS.len() {
            self.set(i, false);
        }
    }
}

pub struct Keyboard(Arc<Mutex<State>>);

impl Keyboard {
    pub fn new(tx: Sender<Input>) -> Self {
        let state = Arc::new(Mutex::new(State { held: Default::default(), last_frame: Instant::now(), tx }));
        let weak = Arc::downgrade(&state);
        thread::spawn(move || {
            while let Some(state) = weak.upgrade() {
                let mut s = state.lock().unwrap();
                if s.last_frame.elapsed() > STALL {
                    s.release_all();
                }
                drop(s);
                drop(state);
                thread::sleep(Duration::from_millis(100));
            }
        });
        Self(state)
    }

    /// Call with each frame's input before the widgets see it. Takes the keying keys out, so they
    /// do not also move sliders or press buttons. `typing`: a text field has the focus.
    pub fn frame(&self, raw: &mut RawInput, enabled: bool, typing: bool) {
        let mut s = self.0.lock().unwrap();
        s.last_frame = Instant::now();
        let active = enabled && !typing;
        raw.events.retain(|event| match event {
            Event::Key { key, pressed, modifiers, .. } => {
                let Some(i) = KEYS.iter().position(|k| k == key) else { return true };
                if !pressed {
                    s.set(i, false); // always honoured, whatever changed since the press
                } else if active && !(modifiers.ctrl || modifiers.alt || modifiers.command) {
                    s.set(i, true);
                }
                !active
            }
            Event::WindowFocused(false) => {
                s.release_all();
                true
            }
            _ => true,
        });
        if !active || !raw.focused {
            s.release_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Modifiers;
    use std::sync::mpsc::{Receiver, channel};

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn send(kb: &Keyboard, events: Vec<Event>, enabled: bool, typing: bool) -> usize {
        let mut raw = RawInput { events, ..Default::default() };
        kb.frame(&mut raw, enabled, typing);
        raw.events.len()
    }

    fn got(rx: &Receiver<Input>) -> String {
        rx.try_iter()
            .map(|i| match i {
                Input::Paddle { dah: false, down, .. } => if down { "L" } else { "l" },
                Input::Paddle { dah: true, down, .. } => if down { "U" } else { "u" },
                Input::Straight(down, _) => if down { "S" } else { "s" },
                _ => "?",
            })
            .collect()
    }

    #[test]
    fn maps_keys_and_ignores_auto_repeat() {
        let (tx, rx) = channel();
        let kb = Keyboard::new(tx);
        let (l, u, s) = (Key::ArrowLeft, Key::ArrowUp, Key::ArrowDown);
        let left = send(&kb, vec![key(l, true), key(u, true), key(l, true), key(l, false), key(u, false)], true, false);
        assert_eq!((got(&rx).as_str(), left), ("LUlu", 0));
        send(&kb, vec![key(s, true), key(s, true)], true, false);
        send(&kb, vec![key(s, false)], true, false);
        assert_eq!(got(&rx), "Ss");
        // Other keys pass through untouched.
        assert_eq!(send(&kb, vec![key(Key::ArrowRight, true)], true, false), 1);
        assert_eq!(got(&rx), "");
    }

    #[test]
    fn off_or_typing_leaves_the_keys_alone() {
        let (tx, rx) = channel();
        let kb = Keyboard::new(tx);
        for (enabled, typing) in [(false, false), (true, true)] {
            assert_eq!(send(&kb, vec![key(Key::ArrowDown, true), key(Key::ArrowDown, false)], enabled, typing), 2);
            assert_eq!(got(&rx), "");
        }
    }

    #[test]
    fn everything_that_can_lose_a_key_up_releases() {
        let (tx, rx) = channel();
        let kb = Keyboard::new(tx);
        let press = || vec![key(Key::ArrowLeft, true), key(Key::ArrowDown, true)];
        // focus lost
        send(&kb, press(), true, false);
        send(&kb, vec![Event::WindowFocused(false)], true, false);
        assert_eq!(got(&rx), "LSls");
        // pressed and focus lost within the same frame
        let mut events = press();
        events.push(Event::WindowFocused(false));
        send(&kb, events, true, false);
        assert_eq!(got(&rx), "LSls");
        // checkbox turned off, or a text field focused, while held
        for (enabled, typing) in [(false, false), (true, true)] {
            send(&kb, press(), true, false);
            send(&kb, vec![], enabled, typing);
            assert_eq!(got(&rx), "LSls");
        }
        // window stops updating
        send(&kb, press(), true, false);
        assert_eq!(got(&rx), "LS");
        thread::sleep(STALL + Duration::from_millis(250));
        assert_eq!(got(&rx), "ls");
    }
}
