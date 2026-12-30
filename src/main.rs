//! Adds Morse from a Morserino M32 Pocket to your microphone, as a virtual PipeWire microphone.
mod audio;
mod config;
mod keyboard;
mod keyer;
mod midi;
mod morse;
mod params;
mod serial;
mod synth;
mod ui;

use anyhow::Result;
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    thread,
};

const USAGE: &str = "\
Usage: m32-keyer [OPTION]

  (no option)      open the window
  --headless       run without a window, using the saved settings; keys lines typed on stdin
  --setup-m32      switch a connected M32 Pocket to USB MIDI keying, then exit
  -h, --help       show this help";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let headless = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => false,
        ["--headless"] => true,
        ["--setup-m32"] => return serial::switch_to_midi(),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };

    let config = config::Config::load();
    let params = Arc::new(params::Params::default());
    config.apply(&params);

    let (tx_a, rx_a) = rtrb::RingBuffer::new(synth::QUEUE);
    let (tx_b, rx_b) = rtrb::RingBuffer::new(synth::QUEUE);
    let voices = [synth::Voice::new(rx_a), synth::Voice::new(rx_b)];

    let (keys, key_rx) = mpsc::channel();
    thread::spawn({
        let params = params.clone();
        move || keyer::run(key_rx, vec![tx_a, tx_b], params)
    });

    let midi = Arc::new(AtomicBool::new(false));
    thread::spawn({
        let (keys, midi) = (keys.clone(), midi.clone());
        move || midi::run(keys, midi)
    });

    let status = Arc::new(Mutex::new(audio::Status::default()));
    let (audio, cmd_rx) = pipewire::channel::channel();
    let audio_thread = thread::spawn({
        let (params, status) = (params.clone(), status.clone());
        let (mic, monitor) = (config.mic_device.clone(), config.monitor);
        move || audio::run(cmd_rx, voices, params, status, mic, monitor)
    });

    if headless {
        eprintln!("Virtual microphone \"{}\" is running. Ctrl+C stops it.", audio::NODE_DESCRIPTION);
        for line in std::io::stdin().lines() {
            keys.send(keyer::Input::Text(line?))?;
        }
        // No stdin (for example under systemd): keep running for the M32.
        let _ = audio_thread.join();
        return Ok(());
    }

    let quit = audio.clone();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("m32-keyer")
            .with_inner_size([440.0, 800.0])
            .with_min_inner_size([420.0, 300.0]),
        ..Default::default()
    };
    let keyboard = keyboard::Keyboard::new(keys.clone());
    let app = ui::App { config, params, status, midi, keys, keyboard, audio, view: Default::default() };
    eframe::run_native("M32 Keyer", options, Box::new(|_| Ok(Box::new(app))))
        .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))?;
    let _ = quit.send(audio::Cmd::Quit);
    let _ = audio_thread.join();
    Ok(())
}
