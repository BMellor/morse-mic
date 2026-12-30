# Morse-Mic

Puts Morse from a Morserino M32 Pocket into a Zoom call (or any other app) together with your
microphone. It creates a virtual PipeWire microphone, **M32 Keyer Mic**, that carries both.

## Build and run (Fedora)

```
sudo dnf install gcc clang pipewire-devel alsa-lib-devel
cargo build --release
./target/release/m32-keyer
```

## Set up the M32 Pocket (firmware 10.0 or newer)

Connect it over USB, switch it on, and click **Set up M32 for keying**. This sets the M32's
*USB Keying* preference to *MIDI Keyer* and starts its CW Keyer. You can also do that on the
device. Next time, just start CW Keyer on the M32.

The M32 then sends each key-down and key-up as it happens, so the call hears your own rhythm and
the M32 sets the speed. While CW Keyer runs this way the M32 has no serial port. A long press on
its encoder returns to the menu and brings the port back.

## Set up Zoom

1. Start M32 Keyer first, then choose **M32 Keyer Mic** as the microphone.
2. In the audio settings, turn on **Original sound for musicians**, and enable it in the meeting.
   Zoom's noise suppression otherwise treats a steady tone as noise and removes it.
3. Turn off automatic microphone volume adjustment.

Use headphones, or turn on **Mute mic while keying**, so the M32's own speaker is not picked up as
a second, delayed tone.

## Controls

- **Mute mic**: silences only the real microphone; Morse still goes through.
- **Rise / fall** and its shape: how softly each element starts and ends. Short edges click.
- **Hear the tone here too**: local sidetone. Leave it off if you listen to the M32 itself.
- **Speed, Farnsworth, iambic mode**: only for typed text, keyboard paddles, and the M32's *MIDI
  Paddles* option, where this program forms the elements.
- **Key with the arrow keys**: Left is dit, Up is dah, Down is a straight key. Works
  while the window has focus and no text box is active; losing focus releases the key. Turn on
  the local sidetone to hear yourself.

Settings are saved in `~/.config/m32-keyer/config.toml`. `m32-keyer --headless` runs without a
window and `m32-keyer --setup-m32` does the M32 setup from a terminal.

## How it works

`midi.rs` timestamps note events from the ALSA sequencer, `keyer.rs` turns them (or paddles, or
text) into key edges, and `synth.rs` plays every edge at its exact sample position a constant
few milliseconds later, so audio buffer size does not affect element lengths. `audio.rs` mixes
the result with the microphone. Run the tests with `cargo test`.
