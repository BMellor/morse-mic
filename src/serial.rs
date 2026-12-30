//! One-shot setup over the M32 serial protocol: select "USB Keying = MIDI Keyer" and start the
//! CW Keyer. The M32 then drops its serial port and comes back as a USB MIDI device.
use anyhow::{Context, Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{Mode, OFlags, open},
    io::{Errno, read, write},
    termios::{ControlModes, OptionalActions, tcgetattr, tcsetattr},
};
use std::{
    os::fd::OwnedFd,
    path::PathBuf,
    time::{Duration, Instant},
};

/// The Pocket's serial port. The id is shared by other ESP32-S3 boards, so `switch_to_midi`
/// checks what is really there before changing anything.
pub fn find_port() -> Option<PathBuf> {
    std::fs::read_dir("/dev/serial/by-id")
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains("Espressif_USB_JTAG_serial_debug_unit"))
        .map(|e| e.path())
}

struct Port(OwnedFd);

impl Port {
    fn open(path: &PathBuf) -> Result<Self> {
        let fd = open(path, OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK, Mode::empty())
            .with_context(|| format!("opening {}", path.display()))?;
        let mut t = tcgetattr(&fd)?;
        t.make_raw();
        // Do not drop DTR/RTS on close: those lines can reset an ESP32.
        t.control_modes.remove(ControlModes::HUPCL);
        t.control_modes.insert(ControlModes::CLOCAL | ControlModes::CREAD);
        tcsetattr(&fd, OptionalActions::Now, &t)?;
        Ok(Self(fd))
    }

    fn send(&self, cmd: &str) -> Result<()> {
        let line = format!("{cmd}\n");
        ensure!(write(&self.0, line.as_bytes())? == line.len(), "serial port is not accepting data");
        Ok(())
    }

    /// Collect output until `want` shows up. Errors on time-out or a protocol error.
    fn expect(&self, want: &str, timeout: Duration) -> Result<String> {
        let end = Instant::now() + timeout;
        let mut text = String::new();
        let mut buf = [0u8; 1024];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "the M32 did not answer (is it switched on?)");
            let mut fds = [PollFd::new(&self.0, PollFlags::IN)];
            poll(&mut fds, Some(&Timespec::try_from(left)?))?;
            match read(&self.0, &mut buf) {
                Ok(0) => bail!("the serial port closed"),
                Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
                Err(Errno::AGAIN | Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            // Replies are single JSON objects; wait until the braces balance.
            let depth = text.matches('{').count() as i32 - text.matches('}').count() as i32;
            if depth == 0 && text.contains(want) {
                return Ok(text);
            }
            if depth == 0 && text.contains("\"error\"") {
                bail!("the M32 refused: {}", text.trim());
            }
        }
    }

    fn ask(&self, cmd: &str, want: &str) -> Result<String> {
        self.send(cmd)?;
        self.expect(want, Duration::from_secs(2)).with_context(|| format!("\"{cmd}\""))
    }
}

pub fn switch_to_midi() -> Result<()> {
    let path = find_port().context("no M32 serial port found")?;
    let port = Port::open(&path)?;
    let hello = port.ask("PUT device/protocol/on", "\"device\"")?;
    ensure!(hello.contains("M32 Pocket"), "the device on {} is not an M32 Pocket", path.display());
    let usb = port.ask("GET config/USB Keying", "\"config\"").context("USB Keying needs M32 firmware 10.0 or newer")?;
    ensure!(usb.contains("\"MIDI Keyer\""), "this firmware has no MIDI Keyer option; version 10.0 or newer is needed");

    // Go to the main menu first: changing the option inside CW Keyer drops the port at once.
    port.send("PUT menu/stop")?;
    let end = Instant::now() + Duration::from_secs(5);
    while !port.ask("GET menu", "\"active\"")?.contains("\"active\":false") {
        ensure!(Instant::now() < end, "could not return the M32 to its main menu");
        std::thread::sleep(Duration::from_millis(200));
    }
    port.send("PUT config/USB Keying/3")?;
    let set = port.ask("GET config/USB Keying", "\"mapped values\"")?;
    ensure!(set.contains("\"value\":3"), "the M32 did not accept the setting: {}", set.trim());
    // 1 = CW Keyer. The port disappears while this runs, so no reply is expected.
    port.send("PUT menu/start/1")?;
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}
