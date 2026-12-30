//! PipeWire side: a virtual microphone fed by the real one plus the tone, and an optional
//! tone-only stream to the headphones.
use crate::{
    params::Params,
    synth::{Mixer, RATE, Voice},
};
use anyhow::Result;
use pipewire as pw;
use pw::{
    core::CoreRc,
    properties::{PropertiesBox, properties},
    spa::{self, pod::Pod, utils::Direction},
    stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState},
};
use rtrb::{Consumer, Producer};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const NODE_NAME: &str = "m32-keyer-mic";
pub const NODE_DESCRIPTION: &str = "M32 Keyer Mic";
/// Requested buffer size (~5 ms). PipeWire uses the smallest request among connected apps.
const LATENCY: &str = "256/48000";
const MIC_RING: usize = 16_384;

pub enum Cmd {
    /// PipeWire node name, or None for the system default.
    Mic(Option<String>),
    Monitor(bool),
    Quit,
}

#[derive(Default, Clone)]
pub struct Status {
    /// None while running normally.
    pub error: Option<String>,
    /// An app is connected to the virtual microphone.
    pub in_use: bool,
    pub mic_live: bool,
    /// (node name, description)
    pub mics: Vec<(String, String)>,
}

// The mutexes below are only ever contended while streams are being rebuilt; the realtime
// callbacks use try_lock and output silence in that case.
struct Shared {
    params: Arc<Params>,
    status: Arc<Mutex<Status>>,
    mic_tx: Mutex<Producer<f32>>,
    mic_rx: Mutex<Consumer<f32>>,
    main: Mutex<(Voice, Mixer)>,
    monitor: Mutex<Voice>,
}

/// Which PipeWire links come from our virtual microphone.
#[derive(Default)]
struct Usage {
    sources: HashSet<u32>,
    /// link id -> id of the node it takes audio from
    links: HashMap<u32, u32>,
}

impl Usage {
    fn remove(&mut self, id: u32) {
        self.sources.remove(&id);
        self.links.remove(&id);
    }

    fn in_use(&self) -> bool {
        self.links.values().any(|node| self.sources.contains(node))
    }
}

type Listener = StreamListener<()>;

/// A connected stream; dropping it disconnects. (Listener must go first.)
struct Connected {
    _listener: Listener,
    _stream: StreamRc,
}

pub fn run(
    cmds: pw::channel::Receiver<Cmd>,
    voices: [Voice; 2],
    params: Arc<Params>,
    status: Arc<Mutex<Status>>,
    mut mic: Option<String>,
    mut monitor: bool,
) {
    pw::init();
    let [main, mon] = voices;
    let (mic_tx, mic_rx) = rtrb::RingBuffer::new(MIC_RING);
    let shared = Arc::new(Shared {
        params,
        status: status.clone(),
        mic_tx: Mutex::new(mic_tx),
        mic_rx: Mutex::new(mic_rx),
        main: Mutex::new((main, Mixer::default())),
        monitor: Mutex::new(mon),
    });
    let mut cmds = Some(cmds);
    loop {
        let result = session(&mut cmds, &shared, &mut mic, &mut monitor);
        let error = match result {
            Ok(true) => return,
            Ok(false) => "PipeWire connection lost".to_string(),
            Err(e) => format!("PipeWire: {e}"),
        };
        *status.lock().unwrap() = Status { error: Some(error), ..Default::default() };
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// One connection to PipeWire. Ok(true) means quit was requested.
fn session(
    cmds: &mut Option<pw::channel::Receiver<Cmd>>,
    shared: &Arc<Shared>,
    mic: &mut Option<String>,
    monitor: &mut bool,
) -> Result<bool> {
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    let quit = Rc::new(RefCell::new(false));
    let _core_listener = core
        .add_listener_local()
        .error({
            let mainloop = mainloop.clone();
            move |id, _seq, res, message| {
                eprintln!("PipeWire error on object {id}: {message} ({res})");
                if id == 0 {
                    mainloop.quit();
                }
            }
        })
        .register();

    let registry = core.get_registry_rc()?;
    let mics: Rc<RefCell<BTreeMap<u32, (String, String)>>> = Default::default();
    let publish = {
        let (mics, status) = (mics.clone(), shared.status.clone());
        move || status.lock().unwrap().mics = mics.borrow().values().cloned().collect()
    };
    // The virtual mic is in use when something is linked to it. Its stream state can't tell: the
    // whole node group runs whenever the real mic or the sidetone does.
    let usage = Rc::new(RefCell::new(Usage::default()));
    let publish_usage = {
        let status = shared.status.clone();
        move |usage: &Usage| status.lock().unwrap().in_use = usage.in_use()
    };
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (mics, publish) = (mics.clone(), publish.clone());
            let (usage, publish_usage) = (usage.clone(), publish_usage.clone());
            move |g| {
                let Some(props) = g.props else { return };
                if g.type_ == pw::types::ObjectType::Link {
                    if let Some(node) = props.get("link.output.node").and_then(|id| id.parse().ok()) {
                        usage.borrow_mut().links.insert(g.id, node);
                        publish_usage(&usage.borrow());
                    }
                    return;
                }
                if g.type_ == pw::types::ObjectType::Node && props.get("node.name") == Some(NODE_NAME) {
                    usage.borrow_mut().sources.insert(g.id);
                    publish_usage(&usage.borrow());
                }
                let class = props.get("media.class").unwrap_or("");
                let name = props.get("node.name").unwrap_or("");
                if !(class.starts_with("Audio/Source") || class == "Audio/Duplex") || name == NODE_NAME {
                    return;
                }
                let label = props.get("node.description").unwrap_or(name);
                mics.borrow_mut().insert(g.id, (name.to_string(), label.to_string()));
                publish();
            }
        })
        .global_remove(move |id| {
            usage.borrow_mut().remove(id);
            publish_usage(&usage.borrow());
            if mics.borrow_mut().remove(&id).is_some() {
                publish();
            }
        })
        .register();

    shared.status.lock().unwrap().error = None;
    let _source = source_stream(&core, shared)?;
    let mic_stream = RefCell::new(Some(mic_stream(&core, shared, mic.as_deref())?));
    let mon_stream = RefCell::new(if *monitor { Some(monitor_stream(&core, shared)?) } else { None });

    let want = Rc::new(RefCell::new((mic.clone(), *monitor)));
    let rebuild_error: Rc<RefCell<Option<anyhow::Error>>> = Default::default();
    let attached = cmds.take().expect("command channel in use").attach(mainloop.loop_(), {
        let (core, shared, mainloop) = (core.clone(), shared.clone(), mainloop.clone());
        let (quit, want, rebuild_error) = (quit.clone(), want.clone(), rebuild_error.clone());
        move |cmd| {
            let result = match cmd {
                Cmd::Mic(target) => {
                    mic_stream.replace(None);
                    let r = self::mic_stream(&core, &shared, target.as_deref());
                    want.borrow_mut().0 = target;
                    r.map(|s| drop(mic_stream.replace(Some(s))))
                }
                Cmd::Monitor(on) => {
                    want.borrow_mut().1 = on;
                    mon_stream.replace(None);
                    if on {
                        monitor_stream(&core, &shared).map(|s| drop(mon_stream.replace(Some(s))))
                    } else {
                        Ok(())
                    }
                }
                Cmd::Quit => {
                    *quit.borrow_mut() = true;
                    mainloop.quit();
                    Ok(())
                }
            };
            if let Err(e) = result {
                *rebuild_error.borrow_mut() = Some(e);
                mainloop.quit();
            }
        }
    });

    mainloop.run();

    *cmds = Some(attached.deattach());
    (*mic, *monitor) = want.borrow().clone();
    if let Some(e) = rebuild_error.borrow_mut().take() {
        return Err(e);
    }
    Ok(*quit.borrow())
}

fn base_props() -> PropertiesBox {
    properties! {
        "media.type" => "Audio",
        "node.latency" => LATENCY,
        // One group: all our streams run in the same cycle of the same clock.
        "node.group" => "m32-keyer",
        // Stops the session manager from ever linking our mic input to our own virtual mic,
        // even when that is the system default.
        "node.link-group" => "m32-keyer",
        // Without a device, wait for one to appear instead of failing.
        "node.linger" => "true",
    }
}

fn connect(
    core: &CoreRc,
    name: &str,
    props: PropertiesBox,
    dir: Direction,
    on_state: impl Fn(bool) + 'static,
    mut process: impl FnMut(&Stream) + 'static,
) -> Result<Connected> {
    let stream = StreamRc::new(core.clone(), name, props)?;
    let label = name.to_string();
    let listener = stream
        .add_local_listener::<()>()
        .state_changed(move |_, _, _, new| {
            if let StreamState::Error(e) = &new {
                eprintln!("{label}: {e}");
            }
            on_state(new == StreamState::Streaming);
        })
        .process(move |s, _| process(s))
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let pod = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )?
    .0
    .into_inner();
    stream.connect(
        dir,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut [Pod::from_bytes(&pod).expect("valid format pod")],
    )?;
    Ok(Connected { _listener: listener, _stream: stream })
}

fn as_f32(bytes: &mut [u8]) -> &mut [f32] {
    // SAFETY: every bit pattern is a valid f32; align_to_mut handles alignment (PipeWire's
    // buffers are always at least 16-byte aligned, so the prefix is empty).
    unsafe { bytes.align_to_mut::<f32>().1 }
}

/// Dequeue an output buffer and fill it.
fn playback(s: &Stream, fill: impl FnOnce(&mut [f32])) {
    let Some(mut buffer) = s.dequeue_buffer() else { return };
    let requested = buffer.requested() as usize;
    let Some(data) = buffer.datas_mut().first_mut() else { return };
    let mut frames = 0;
    if let Some(bytes) = data.data() {
        let out = as_f32(bytes);
        frames = if requested == 0 { out.len() } else { requested.min(out.len()) };
        out[..frames].fill(0.0);
        fill(&mut out[..frames]);
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = 4;
    *chunk.size_mut() = (frames * 4) as u32;
}

fn source_stream(core: &CoreRc, shared: &Arc<Shared>) -> Result<Connected> {
    let mut props = base_props();
    props.insert("media.class", "Audio/Source");
    props.insert("node.name", NODE_NAME);
    props.insert("node.description", NODE_DESCRIPTION);
    props.insert("node.virtual", "true");
    let sh = shared.clone();
    connect(
        core,
        NODE_NAME,
        props,
        Direction::Output,
        |_| {},
        move |s| {
            playback(s, |out| {
                let (Ok(mut main), Ok(mut mic)) = (sh.main.try_lock(), sh.mic_rx.try_lock()) else { return };
                let (voice, mixer) = &mut *main;
                let n = out.len();
                let keyed = voice.render(out, Instant::now(), &sh.params);

                // Keep about one buffer of mic audio in hand; drop any backlog so that the
                // voice never drifts behind.
                let have = mic.slots();
                if have > 3 * n {
                    for _ in 0..have - 2 * n {
                        let _ = mic.pop();
                    }
                }
                // Too little (starting up, or no mic): silence beats a chopped-up buffer.
                let ready = have >= n;
                mixer.mix(out, keyed, &sh.params, || if ready { mic.pop().unwrap_or(0.0) } else { 0.0 });
            })
        },
    )
}

fn mic_stream(core: &CoreRc, shared: &Arc<Shared>, target: Option<&str>) -> Result<Connected> {
    let mut props = base_props();
    props.insert("media.category", "Capture");
    props.insert("media.role", "Communication");
    props.insert("node.name", "m32-keyer-input");
    props.insert("node.description", "M32 Keyer (microphone input)");
    if let Some(t) = target {
        props.insert("target.object", t);
    }
    let status = shared.status.clone();
    let sh = shared.clone();
    connect(
        core,
        "m32-keyer-input",
        props,
        Direction::Input,
        move |on| status.lock().unwrap().mic_live = on,
        move |s| {
            let Some(mut buffer) = s.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
            let Some(bytes) = data.data() else { return };
            let Some(bytes) = bytes.get_mut(offset..offset + size) else { return };
            let Ok(mut tx) = sh.mic_tx.try_lock() else { return };
            let mut peak = 0f32;
            for &x in as_f32(bytes).iter() {
                peak = peak.max(x.abs());
                let _ = tx.push(x); // full only while nobody is listening
            }
            sh.params.mic_peak.raise(peak);
        },
    )
}

fn monitor_stream(core: &CoreRc, shared: &Arc<Shared>) -> Result<Connected> {
    let mut props = base_props();
    props.insert("media.category", "Playback");
    props.insert("media.role", "Communication");
    props.insert("node.name", "m32-keyer-sidetone");
    props.insert("node.description", "M32 Keyer (sidetone)");
    let sh = shared.clone();
    connect(
        core,
        "m32-keyer-sidetone",
        props,
        Direction::Output,
        |_| {},
        move |s| {
            playback(s, |out| {
                let Ok(mut voice) = sh.monitor.try_lock() else { return };
                voice.render(out, Instant::now(), &sh.params);
                let g = sh.params.monitor_gain.get();
                out.iter_mut().for_each(|x| *x *= g);
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_use_only_while_linked_from_the_virtual_mic() {
        let mut u = Usage::default();
        u.links.insert(10, 2); // some other node, such as our own sidetone
        u.sources.insert(1);
        assert!(!u.in_use());
        u.links.insert(11, 1);
        u.links.insert(12, 1);
        assert!(u.in_use());
        u.remove(11);
        assert!(u.in_use());
        u.remove(12);
        assert!(!u.in_use());
    }
}
