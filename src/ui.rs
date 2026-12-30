use crate::{
    audio::{Cmd, NODE_DESCRIPTION, Status},
    config::Config,
    keyboard::Keyboard,
    keyer::Input,
    params::Params,
    serial,
    synth::{SHAPES, shape},
};
use eframe::egui::{self, Color32, RichText, Sense, Slider, Stroke, vec2};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

const GREEN: Color32 = Color32::from_rgb(60, 170, 90);
const AMBER: Color32 = Color32::from_rgb(205, 135, 30);
const RED: Color32 = Color32::from_rgb(215, 70, 60);

pub struct App {
    pub config: Config,
    pub params: Arc<Params>,
    pub status: Arc<Mutex<Status>>,
    pub midi: Arc<AtomicBool>,
    pub keys: mpsc::Sender<Input>,
    pub keyboard: Keyboard,
    pub audio: pipewire::channel::Sender<Cmd>,
    pub view: View,
}

#[derive(Default)]
pub struct View {
    text: String,
    test_key: bool,
    mic_level: f32,
    out_level: f32,
    unsaved_since: Option<Instant>,
    serial_seen: bool,
    serial_checked: Option<Instant>,
    setup: Option<mpsc::Receiver<Result<(), String>>>,
    setup_error: Option<String>,
}

impl App {
    fn status_line(ui: &mut egui::Ui, color: Color32, text: &str) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, color);
            ui.label(text);
        });
    }

    fn m32_section(&mut self, ui: &mut egui::Ui) {
        let v = &mut self.view;
        if v.serial_checked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            v.serial_checked = Some(Instant::now());
            v.serial_seen = serial::find_port().is_some();
        }
        if let Some(rx) = &v.setup
            && let Ok(result) = rx.try_recv()
        {
            v.setup = None;
            v.setup_error = result.err();
        }
        if self.midi.load(Relaxed) {
            v.setup_error = None;
            Self::status_line(ui, GREEN, "M32 connected (MIDI keying)");
        } else if v.setup.is_some() {
            Self::status_line(ui, AMBER, "Setting up the M32…");
        } else if v.serial_seen {
            Self::status_line(ui, AMBER, "M32 found, but it is not sending its keying yet");
            let tip = "Sets USB Keying to MIDI Keyer on the M32 and starts its CW Keyer";
            if ui.button("Set up M32 for keying").on_hover_text(tip).clicked() {
                let (tx, rx) = mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(serial::switch_to_midi().map_err(|e| format!("{e:#}")));
                    ctx.request_repaint();
                });
                v.setup = Some(rx);
                v.setup_error = None;
            }
        } else {
            Self::status_line(ui, RED, "M32 not found. Connect it over USB and switch it on");
        }
        if let Some(e) = &v.setup_error {
            ui.colored_label(RED, e);
        }
    }

    fn mic_section(&mut self, ui: &mut egui::Ui, status: &Status) {
        let c = &mut self.config;
        let label = |name: &str| {
            status.mics.iter().find(|m| m.0 == name).map_or(format!("{name} (not connected)"), |m| m.1.clone())
        };
        ui.horizontal(|ui| {
            ui.label("Device");
            let before = c.mic_device.clone();
            let shown = c.mic_device.as_deref().map_or("System default".into(), label);
            egui::ComboBox::from_id_salt("mic").selected_text(shown).width(290.0).truncate().show_ui(ui, |ui| {
                ui.selectable_value(&mut c.mic_device, None, "System default");
                for (name, desc) in &status.mics {
                    ui.selectable_value(&mut c.mic_device, Some(name.clone()), desc);
                }
            });
            if c.mic_device != before {
                let _ = self.audio.send(Cmd::Mic(c.mic_device.clone()));
            }
        });
        ui.add(Slider::new(&mut c.mic_db, -30.0..=20.0).suffix(" dB").fixed_decimals(0).text("Volume"));
        ui.checkbox(&mut c.duck, "Mute mic while keying")
            .on_hover_text("Keeps paddle clicks and the M32's own speaker out of the call");
    }

    fn tone_section(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.config;
        ui.add(Slider::new(&mut c.tone_db, -60.0..=0.0).suffix(" dB").fixed_decimals(0).text("Volume"));
        ui.add(Slider::new(&mut c.pitch_hz, 300.0..=1200.0).suffix(" Hz").step_by(10.0).text("Pitch"));
        ui.add(Slider::new(&mut c.edge_ms, 1.0..=20.0).suffix(" ms").fixed_decimals(1).text("Rise / fall"))
            .on_hover_text("Longer is softer. Very short edges click");
        ui.add(Slider::new(&mut c.harmonics, 0.0..=1.0).fixed_decimals(2).text("Harmonics"))
            .on_hover_text("0 is a pure sine; more sounds reedier and carries better on small speakers");
        ui.horizontal(|ui| {
            for (i, name) in SHAPES.iter().enumerate() {
                ui.radio_value(&mut c.edge_shape, i as u32, *name);
            }
        });
        // Outline of one dit at the current speed.
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
        let dit = 1200.0 / c.char_wpm;
        let span = dit * 1.6;
        let points = (0..=200)
            .map(|i| {
                let x = i as f32 / 200.0;
                let t = x * span - dit * 0.2;
                let up = (t / c.edge_ms).clamp(0.0, (dit / c.edge_ms).min(1.0));
                let env = if t > dit { (up - (t - dit) / c.edge_ms).max(0.0) } else { up };
                egui::pos2(
                    rect.left() + x * rect.width(),
                    rect.bottom() - 5.0 - shape(c.edge_shape, env) * (rect.height() - 10.0),
                )
            })
            .collect();
        p.add(egui::Shape::line(points, Stroke::new(1.5, GREEN)));
    }

    fn sending_section(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.config;
        ui.label(RichText::new("With MIDI Keyer, the M32 sets its own speed. These apply to typed text, keyboard paddles and MIDI Paddles.").small());
        ui.add(Slider::new(&mut c.char_wpm, 5.0..=50.0).suffix(" WPM").fixed_decimals(0).text("Speed"));
        ui.horizontal(|ui| {
            ui.checkbox(&mut c.farnsworth, "Farnsworth");
            ui.add_enabled(c.farnsworth, Slider::new(&mut c.text_wpm, 3.0..=50.0).suffix(" WPM").fixed_decimals(0))
                .on_hover_text("Overall speed: letters keep the speed above, with wider gaps");
        });
        ui.horizontal(|ui| {
            ui.label("Paddles");
            ui.radio_value(&mut c.mode_b, false, "Iambic A");
            ui.radio_value(&mut c.mode_b, true, "Iambic B");
            ui.checkbox(&mut c.swap_paddles, "Swap");
        });
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.view.text).hint_text("Text to send, <AR> for prosigns").desired_width(235.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Send").clicked() || enter) && !self.view.text.trim().is_empty() {
                let _ = self.keys.send(Input::Text(std::mem::take(&mut self.view.text)));
                edit.request_focus();
            }
            if ui.button("Stop").clicked() {
                let _ = self.keys.send(Input::Release);
            }
        });
        ui.checkbox(&mut c.keyboard, "Key with the arrow keys:  ← dit   ↑ dah   ↓ straight key")
            .on_hover_text("Works while this window has focus and you are not typing in a text box");
        if c.keyboard && !c.monitor {
            ui.label(RichText::new("Turn on \"Hear the tone here too\" to hear yourself.").small());
        }
        let held = ui.button("Hold to key").is_pointer_button_down_on();
        if held != self.view.test_key {
            self.view.test_key = held;
            let _ = self.keys.send(Input::Straight(held, Instant::now()));
        }
    }
}

fn meter(ui: &mut egui::Ui, name: &str, level: &mut f32, peak: f32) {
    *level = peak.max(*level * 0.85);
    let db = 20.0 * level.max(1e-6).log10();
    let color = if db > -1.0 { RED } else { GREEN };
    ui.horizontal(|ui| {
        ui.add_sized([45.0, 14.0], egui::Label::new(name));
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
        ui.painter().rect_filled(r, 3.0, ui.visuals().extreme_bg_color);
        let w = r.width() * ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        ui.painter().rect_filled(egui::Rect::from_min_size(r.min, vec2(w, r.height())), 3.0, color);
    });
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.keyboard.frame(raw, self.config.keyboard, ctx.text_edit_focused());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        let status = self.status.lock().unwrap().clone();
        let before = self.config.clone();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.spacing_mut().slider_width = 220.0;
                self.m32_section(ui);
                match &status.error {
                    Some(e) => Self::status_line(ui, RED, e),
                    None if status.in_use => {
                        Self::status_line(ui, GREEN, &format!("\"{NODE_DESCRIPTION}\" is in use by an app"))
                    }
                    None => Self::status_line(ui, AMBER, &format!("Choose \"{NODE_DESCRIPTION}\" as the microphone in Zoom")),
                }
                let keyed = self.params.key_down.load(Relaxed);
                Self::status_line(ui, if keyed { GREEN } else { Color32::GRAY }, if keyed { "Key down" } else { "Key up" });
                if status.error.is_none() && !status.mic_live {
                    Self::status_line(ui, AMBER, "No microphone available. Morse still works without one");
                }
                let muted = self.config.mic_mute;
                let text = if muted { "Mic muted. Morse still goes through" } else { "Mute mic (Morse still goes through)" };
                let mut button = egui::Button::new(text);
                if muted {
                    button = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(RED);
                }
                if ui.add_sized([ui.available_width(), 28.0], button).clicked() {
                    self.config.mic_mute = !muted;
                }
                let (mic, out) = (self.params.mic_peak.take(), self.params.out_peak.take());
                meter(ui, "Mic", &mut self.view.mic_level, mic);
                meter(ui, "Output", &mut self.view.out_level, out);

                ui.separator();
                ui.heading("Morse tone");
                self.tone_section(ui);

                ui.separator();
                ui.heading("Microphone");
                self.mic_section(ui, &status);

                ui.separator();
                ui.heading("Local sidetone");
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.config.monitor, "Hear the tone here too").changed() {
                        let _ = self.audio.send(Cmd::Monitor(self.config.monitor));
                    }
                });
                ui.add_enabled(
                    self.config.monitor,
                    Slider::new(&mut self.config.monitor_db, -60.0..=0.0).suffix(" dB").fixed_decimals(0).text("Volume"),
                );

                ui.separator();
                ui.heading("Computer keying");
                self.sending_section(ui);
            });
        });

        if self.config != before {
            self.config.apply(&self.params);
            self.view.unsaved_since = Some(Instant::now());
        }
        if self.view.unsaved_since.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
            self.view.unsaved_since = None;
            self.save_config();
        }
    }

    fn on_exit(&mut self) {
        if self.view.unsaved_since.is_some() {
            self.save_config();
        }
    }
}

impl App {
    fn save_config(&self) {
        if let Err(e) = self.config.save() {
            eprintln!("could not save settings: {e:#}");
        }
    }
}
