//! Listens for the M32's USB MIDI keying through the ALSA sequencer (which, unlike the raw
//! device, can be shared with PipeWire's own MIDI bridge). Handles plugging and unplugging.
use crate::keyer::Input;
use alsa::{
    Direction,
    seq::{Addr, ClientIter, EvNote, EventType, PortCap, PortIter, PortSubscribe, PortType, Seq},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

const CLIENT_MATCH: &str = "morserino";

// MorseUsbIO.cpp in the Morserino firmware: notes 0 and 30 follow the finished keying
// ("MIDI Keyer", or a straight key); 20 and 21 are the raw paddles ("MIDI Paddles").
const NOTE_KEY: [u8; 2] = [0, 30];
const NOTE_DIT: u8 = 20;
const NOTE_DAH: u8 = 21;

/// Runs forever, retrying if the sequencer is unavailable.
pub fn run(tx: Sender<Input>, connected: Arc<AtomicBool>) {
    loop {
        if let Err(e) = listen(&tx, &connected) {
            eprintln!("MIDI: {e}");
        }
        connected.store(false, Relaxed);
        if tx.send(Input::Release).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn subscribe(seq: &Seq, from: Addr, port: i32) -> alsa::Result<()> {
    let sub = PortSubscribe::empty()?;
    sub.set_sender(from);
    sub.set_dest(Addr { client: seq.client_id()?, port });
    seq.subscribe_port(&sub)
}

fn find(seq: &Seq) -> Option<Addr> {
    ClientIter::new(seq)
        .filter(|c| c.get_name().is_ok_and(|n| n.to_lowercase().contains(CLIENT_MATCH)))
        .flat_map(|c| PortIter::new(seq, c.get_client()))
        .find(|p| p.get_capability().contains(PortCap::READ | PortCap::SUBS_READ))
        .map(|p| p.addr())
}

fn listen(tx: &Sender<Input>, connected: &AtomicBool) -> anyhow::Result<()> {
    let seq = Seq::open(None, Some(Direction::Capture), false)?;
    seq.set_client_name(c"m32-keyer")?;
    let port = seq.create_simple_port(
        c"input",
        PortCap::WRITE | PortCap::SUBS_WRITE,
        PortType::MIDI_GENERIC | PortType::APPLICATION,
    )?;
    subscribe(&seq, Addr::system_announce(), port)?;

    let mut device: Option<Addr> = None;
    let mut keys = [false; NOTE_KEY.len()];
    let mut input = seq.input();
    let mut rescan = true;
    loop {
        if rescan && device.is_none() {
            device = find(&seq).filter(|a| subscribe(&seq, *a, port).is_ok());
            connected.store(device.is_some(), Relaxed);
        }
        rescan = false;

        let ev = match input.event_input() {
            Ok(ev) => ev,
            // Input overrun: a key-up may be gone, so let go of everything and carry on.
            Err(e) if e.errno() == 28 /* ENOSPC */ => {
                keys = Default::default();
                tx.send(Input::Release)?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let at = Instant::now();
        match ev.get_type() {
            // udev may grant access only a moment after the port is announced; PortChange follows.
            EventType::PortStart | EventType::PortChange => rescan = true,
            EventType::PortExit | EventType::ClientExit => {
                let gone = ev.get_data::<Addr>();
                if device.is_some_and(|d| gone.is_some_and(|g| g.client == d.client)) {
                    device = None;
                    keys = Default::default();
                    connected.store(false, Relaxed);
                    tx.send(Input::Release)?;
                    rescan = true;
                }
            }
            t @ (EventType::Noteon | EventType::Noteoff) => {
                let Some(n) = ev.get_data::<EvNote>() else { continue };
                if n.channel != 0 {
                    continue;
                }
                let down = t == EventType::Noteon && n.velocity > 0;
                if let Some(i) = NOTE_KEY.iter().position(|k| *k == n.note) {
                    // MIDI Keyer sends both notes for every element; treat them as one key.
                    let before = keys.contains(&true);
                    keys[i] = down;
                    let after = keys.contains(&true);
                    if before != after {
                        tx.send(Input::Straight(after, at))?;
                    }
                } else if n.note == NOTE_DIT || n.note == NOTE_DAH {
                    tx.send(Input::Paddle { dah: n.note == NOTE_DAH, down, at })?;
                }
            }
            _ => {}
        }
    }
}
