//! The session worker: one thread that owns the brain process and the
//! session with it. The window thread sends it [`Request`]s and it answers
//! with [`Update`]s. Everything here is OS-neutral; the OS parts come in
//! through [`Platform`] and are faked in tests.
//!
//! A session opens with the first request and closes when the user stops
//! it, changes a setting, or leaves it idle: nothing is captured between
//! requests.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use vachakos_client_core::backend::Backends;
use vachakos_client_core::privacy::{CaptureScope, TargetBinding, private_display};
use vachakos_client_core::protocol::{BrainEvent, Mode};
use vachakos_client_core::session::{Client, ClientConfig, ConfirmHandler, UserMonitor};
use vachakos_client_core::transport::Transport;

use crate::brain::{self, Brain, Launch};

/// From the window thread to the worker.
#[derive(Debug)]
pub enum Request {
    /// A typed request.
    Ask(String),
    /// The talk shortcut went down.
    TalkStart,
    /// Microphone audio while it is held: PCM16, 24 kHz, mono.
    Audio(Vec<u8>),
    /// The talk shortcut was released.
    TalkEnd,
    /// Stop everything (the tray's Stop; the same as Esc twice).
    Stop,
    /// Settings changed: use this plan from the next request on.
    Apply(Box<Plan>),
    Quit,
}

/// From the worker to the window thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// The short state shown in the tray tooltip and the companion.
    Status(String),
    /// The agent's reply.
    Say(String),
    /// Where the agent is about to act (global pixels) and the command verb.
    Point { x: f64, y: f64, verb: String },
    /// Something the user must read: an error or a plain note.
    Notice(String),
    /// True while a session is open (the screen is being shared).
    Sharing(bool),
}

pub mod status {
    pub const READY: &str = "Ready";
    pub const STARTING: &str = "Starting";
    /// The talk shortcut is held. (The brain's own "Listening" label means idle.)
    pub const LISTENING: &str = "Listening to you";
    pub const THINKING: &str = "Thinking";
    pub const STOPPED: &str = "Stopped";
}

/// How to start the brain when the app owns it.
#[derive(Debug, Clone, PartialEq)]
pub struct BrainStart {
    pub launch: Launch,
    pub env: BTreeMap<String, String>,
    pub log: PathBuf,
    pub fingerprint: u64,
}

/// Everything a session needs, worked out from the settings by the window thread.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub brain_url: String,
    pub mode: Mode,
    pub private: Option<String>,
    pub drive_consent: bool,
    /// How to start the brain when none answers at `brain_url`; the error
    /// is why the app cannot start one (shown when none answers).
    pub brain: Result<BrainStart, String>,
}

/// The OS backends of one session.
pub struct Parts {
    pub backends: Backends,
    /// The bound app instance in Private mode.
    pub target: Option<TargetBinding>,
    pub monitor: UserMonitor,
}

/// The OS seams of the worker.
pub trait Platform {
    type Transport: Transport;
    fn parts(&mut self, private: Option<&str>, mode: Mode) -> Result<Parts, String>;
    fn connect(&mut self, url: &str) -> Result<Self::Transport, String>;
    /// Asks the user about one confirmation; false on any doubt.
    fn confirm(&mut self) -> ConfirmHandler;
    fn client_name(&self) -> &'static str;
}

/// A session with nothing to do closes after this long, and sharing ends.
pub const IDLE_CLOSE: Duration = Duration::from_secs(20);
const FRAME_EVERY: Duration = Duration::from_secs(1);
const BRAIN_START_WAIT: Duration = Duration::from_secs(40);

enum End {
    /// Back to waiting for the next request.
    Idle,
    Quit,
}

pub struct Worker<P: Platform> {
    platform: P,
    rx: Receiver<Request>,
    emit: Rc<dyn Fn(Update)>,
    plan: Plan,
    brain: Option<Brain>,
    pub idle_close: Duration,
    /// The dry-run hint was shown once already.
    hinted: bool,
}

/// Shown once after the first dry run, so "nothing happened" has a reason.
pub const DRY_RUN_HINT: &str = "That was a dry run: nothing was clicked. To let VachakOS act, pick a real model \
     in Settings, then choose Mode > Drive from this icon's menu.";

impl<P: Platform> Worker<P> {
    pub fn new(platform: P, rx: Receiver<Request>, emit: Rc<dyn Fn(Update)>, plan: Plan) -> Self {
        Worker {
            platform,
            rx,
            emit,
            plan,
            brain: None,
            idle_close: IDLE_CLOSE,
            hinted: false,
        }
    }

    /// Serve requests until `Quit` or the window thread goes away.
    pub fn run(&mut self) {
        (self.emit)(Update::Status(status::READY.into()));
        self.warm();
        while let Ok(request) = self.rx.recv() {
            match request {
                Request::Quit => break,
                Request::Apply(plan) => {
                    self.apply(*plan);
                    self.warm();
                }
                Request::Ask(_) | Request::TalkStart => {
                    (self.emit)(Update::Status(status::STARTING.into()));
                    let end = self.session(request);
                    (self.emit)(Update::Sharing(false));
                    match end {
                        Ok(End::Idle) => (self.emit)(Update::Status(status::READY.into())),
                        Ok(End::Quit) => break,
                        Err(e) => {
                            (self.emit)(Update::Notice(e));
                            (self.emit)(Update::Status(status::READY.into()));
                        }
                    }
                }
                // Nothing is running: nothing to stop, no session for the audio.
                Request::Stop | Request::Audio(_) | Request::TalkEnd => {}
            }
        }
        self.brain = None; // closes the brain's stdin: it exits with the app
    }

    /// Start the brain ahead of the first request, so the user never waits
    /// for it. Quiet: a brain that cannot start is explained when asked.
    fn warm(&mut self) {
        if self.plan.brain.is_ok() {
            let _ = self.ensure_brain();
        }
    }

    fn apply(&mut self, plan: Plan) {
        let keep = match (&self.brain, &plan.brain) {
            (Some(running), Ok(wanted)) => running.fingerprint == wanted.fingerprint,
            (None, _) => true,
            (Some(_), Err(_)) => false,
        };
        if !keep {
            self.brain = None; // restarted with the new model and keys on the next request
        }
        self.plan = plan;
    }

    /// Make sure a brain answers at the plan's address: ours if it runs, one
    /// someone else started if it is already there, else start ours.
    fn ensure_brain(&mut self) -> Result<(), String> {
        let addr: SocketAddr = brain::local_endpoint(&self.plan.brain_url)?;
        if let Some(b) = self.brain.as_mut() {
            if b.running() {
                return Ok(());
            }
            let (log, bundled) = (b.log.clone(), b.bundled);
            self.brain = None;
            (self.emit)(Update::Notice(brain::explain(
                &brain::tail(&log, 4000),
                addr.port(),
                bundled,
                &log,
            )));
        }
        if brain::listening(addr) {
            return Ok(()); // a brain started outside the app: it uses its own keys
        }
        let start = match self.plan.brain.clone() {
            Ok(start) => start,
            Err(why) => return Err(format!("No brain is running at {}. {why}", self.plan.brain_url)),
        };
        let b = Brain::start(
            &start.launch,
            &start.env,
            &start.log,
            addr,
            start.fingerprint,
            BRAIN_START_WAIT,
        )?;
        self.brain = Some(b);
        Ok(())
    }

    fn session(&mut self, first: Request) -> Result<End, String> {
        self.ensure_brain()?;
        let plan = self.plan.clone();
        let parts = self.platform.parts(plan.private.as_deref(), plan.mode)?;
        let mut cfg = ClientConfig::new(self.platform.client_name());
        cfg.mode = plan.mode;
        cfg.drive_consent = plan.drive_consent;
        if let Some(name) = &plan.private {
            let target = parts.target.ok_or_else(|| format!("{name} is not running"))?;
            let display = match parts.backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(target, displays, &parts.backends.capture.windows())
                    .ok_or_else(|| format!("{name} has no visible window"))?,
            };
            cfg.scope = CaptureScope::Private {
                display,
                binding: target,
                name: name.clone(),
            };
        }
        let transport = self.platform.connect(&plan.brain_url)?;
        let mut c = Client::new(cfg, transport, parts.backends);
        c.set_user_monitor(parts.monitor);
        c.set_confirm_handler(self.platform.confirm());
        let emit = self.emit.clone();
        c.set_command_observer(Box::new(move |line, point| {
            if let Some((x, y)) = point {
                let verb = line.split_whitespace().next().unwrap_or("act").to_string();
                emit(Update::Point { x, y, verb });
            }
        }));
        c.start(Duration::from_secs(5))?;
        (self.emit)(Update::Sharing(true));

        let mut pending = Some(first);
        let mut talking = false;
        let mut active = false;
        let mut last_frame: Option<Instant> = None;
        let mut idle_since = Instant::now();
        loop {
            // Requests first: the user moves before the brain does.
            loop {
                let request = match pending.take() {
                    Some(r) => r,
                    None => match self.rx.try_recv() {
                        Ok(r) => r,
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(End::Quit),
                    },
                };
                match request {
                    Request::Ask(text) => {
                        c.capture_once()?;
                        last_frame = Some(Instant::now());
                        c.send_text(&text)?;
                        active = true;
                        (self.emit)(Update::Status(status::THINKING.into()));
                    }
                    Request::TalkStart => {
                        c.capture_once()?;
                        last_frame = Some(Instant::now());
                        talking = true;
                        (self.emit)(Update::Status(status::LISTENING.into()));
                    }
                    Request::Audio(pcm) => {
                        if talking {
                            c.send_audio(&pcm)?;
                        }
                    }
                    Request::TalkEnd => {
                        if talking {
                            talking = false;
                            c.end_audio()?;
                            active = true;
                            (self.emit)(Update::Status(status::THINKING.into()));
                        }
                    }
                    Request::Stop => {
                        c.stop_all()?;
                        break; // say "Stopped" before anything queued behind it
                    }
                    Request::Apply(plan) => {
                        // The open session keeps the mode it was created
                        // with; close it so the next request gets the new one.
                        let _ = c.stop_all();
                        drop(c);
                        self.apply(*plan);
                        return Ok(End::Idle);
                    }
                    Request::Quit => {
                        let _ = c.stop_all();
                        return Ok(End::Quit);
                    }
                }
            }

            c.poll_user()?;
            let event = if c.stopped() {
                None
            } else {
                c.pump(Duration::from_millis(if talking { 15 } else { 40 }))?
            };
            for text in std::mem::take(&mut c.said) {
                (self.emit)(Update::Say(text));
            }
            for label in std::mem::take(&mut c.labels) {
                (self.emit)(Update::Status(label));
            }
            c.results.clear();
            c.log.clear();
            if c.stopped() {
                (self.emit)(Update::Status(status::STOPPED.into()));
                return Ok(End::Idle);
            }
            match event {
                Some(BrainEvent::TaskUpdated(t)) if matches!(t.state.as_str(), "done" | "stopped") => {
                    active = false;
                    idle_since = Instant::now();
                    if plan.mode == Mode::DryRun && t.state == "done" && !self.hinted {
                        self.hinted = true;
                        (self.emit)(Update::Notice(DRY_RUN_HINT.into()));
                    }
                }
                Some(BrainEvent::Error(e)) => (self.emit)(Update::Notice(e.message)),
                _ => {}
            }

            if active || talking {
                idle_since = Instant::now();
                if last_frame.is_none_or(|t| t.elapsed() >= FRAME_EVERY) {
                    c.capture_once()?;
                    last_frame = Some(Instant::now());
                }
            } else if idle_since.elapsed() >= self.idle_close {
                return Ok(End::Idle); // stop sharing when there is nothing to do
            } else {
                // Idle with an open session: do not spin on a quiet socket.
                match self.rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(r) => pending = Some(r),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Ok(End::Quit),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::mpsc::{Sender, channel};

    use serde_json::{Value, json};
    use vachakos_client_core::fakes;
    use vachakos_client_core::media::{self, MediaKind};
    use vachakos_client_core::protocol::{encode, ev};
    use vachakos_client_core::runner::FAKE_TARGET;
    use vachakos_client_core::transport::{Incoming, MemTransport, mem_pair};

    use super::*;

    /// Fake OS, in-memory socket. The brain end of each connection goes to `brains`.
    struct FakePlatform {
        brains: Sender<MemTransport>,
        confirmations: Rc<RefCell<Vec<String>>>,
        approve: bool,
    }

    impl Platform for FakePlatform {
        type Transport = MemTransport;
        fn parts(&mut self, private: Option<&str>, _: Mode) -> Result<Parts, String> {
            let target = private.map(|_| FAKE_TARGET);
            Ok(Parts {
                backends: fakes::backends(target).0,
                target,
                monitor: Box::new(Vec::new),
            })
        }
        fn connect(&mut self, _: &str) -> Result<MemTransport, String> {
            let (client, brain) = mem_pair();
            self.brains.send(brain).map_err(|_| "no brain".to_string())?;
            Ok(client)
        }
        fn confirm(&mut self) -> ConfirmHandler {
            let (seen, approve) = (self.confirmations.clone(), self.approve);
            Box::new(move |r| {
                seen.borrow_mut().push(r.summary.clone());
                approve
            })
        }
        fn client_name(&self) -> &'static str {
            "vachakos-windows/test"
        }
    }

    fn plan(mode: Mode, private: Option<&str>) -> Plan {
        Plan {
            // Something must listen there for `ensure_brain`; the test binds it.
            brain_url: String::new(),
            mode,
            private: private.map(str::to_string),
            drive_consent: false,
            brain: Err("Not installed.".into()),
        }
    }

    /// Reads client messages until `kind` arrives; returns its data.
    fn expect(brain: &mut MemTransport, kind: &str) -> Value {
        for _ in 0..200 {
            match brain.recv(Duration::from_secs(5)).unwrap() {
                Some(Incoming::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == kind {
                        return v["data"].clone();
                    }
                }
                Some(Incoming::Binary(_)) => {}
                other => panic!("waiting for {kind}: {other:?}"),
            }
        }
        panic!("no {kind}");
    }

    struct Run {
        updates: Vec<Update>,
        confirmations: Vec<String>,
    }

    /// Runs a worker on this thread against `script`, the brain's side.
    /// The script returns its end of the connection, kept open until the
    /// worker is done (a brain that hangs up is an error of its own).
    fn run(
        mode: Mode,
        private: Option<&str>,
        approve: bool,
        script: impl FnOnce(Sender<Request>, Receiver<MemTransport>) -> MemTransport + Send + 'static,
    ) -> Run {
        // `ensure_brain` only checks that something listens on loopback.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut p = plan(mode, private);
        p.brain_url = format!("ws://127.0.0.1:{}/v1/session", listener.local_addr().unwrap().port());
        let (tx, rx) = channel();
        let (brains_tx, brains_rx) = channel();
        let updates = Rc::new(RefCell::new(Vec::new()));
        let confirmations = Rc::new(RefCell::new(Vec::new()));
        let brain = std::thread::spawn(move || script(tx, brains_rx));
        let sink = updates.clone();
        let mut w = Worker::new(
            FakePlatform {
                brains: brains_tx,
                confirmations: confirmations.clone(),
                approve,
            },
            rx,
            Rc::new(move |u| sink.borrow_mut().push(u)),
            p,
        );
        w.run();
        drop(brain.join().unwrap());
        drop(listener);
        Run {
            updates: updates.take(),
            confirmations: confirmations.take(),
        }
    }

    fn created(brain: &mut MemTransport) -> Value {
        let create = expect(brain, ev::SESSION_CREATE);
        brain
            .send_text(encode(
                ev::SESSION_CREATED,
                Some("s_1"),
                0.0,
                1,
                &json!({"session": "s_1", "brain": "test"}),
            ))
            .unwrap();
        create
    }

    fn send(brain: &mut MemTransport, id: u64, kind: &str, data: Value) {
        brain.send_text(encode(kind, Some("s_1"), 1.0, id, &data)).unwrap();
    }

    #[test]
    fn a_typed_request_shares_a_frame_gets_the_reply_and_shows_where_it_would_act() {
        let r = run(Mode::DryRun, None, false, |tx, brains| {
            tx.send(Request::Ask("open the file menu".into())).unwrap();
            let mut brain = brains.recv().unwrap();
            let create = created(&mut brain);
            assert_eq!(create["platform"], "windows");
            assert_eq!(create["mode"], "dry-run");
            let meta = expect(&mut brain, ev::FRAME_META);
            let text = expect(&mut brain, ev::INPUT_TEXT_APPEND);
            assert_eq!(text["text"], "open the file menu");
            let cmds = json!({"cmds": [{"cmd_id": "c1", "line": "click 10 10", "frame_seq": meta["seq"]}]});
            send(&mut brain, 2, ev::COMMANDS, cmds);
            let results = expect(&mut brain, ev::COMMAND_RESULTS);
            assert_eq!(
                results["results"][0]["observed"]["via"], "dry-run",
                "nothing is posted in a dry run"
            );
            send(&mut brain, 3, ev::SAY, json!({"text": "Done."}));
            send(
                &mut brain,
                4,
                ev::TASK_UPDATED,
                json!({"task_id": 1, "state": "done", "title": "t"}),
            );
            // Quit only once the reply was shown.
            std::thread::sleep(Duration::from_millis(300));
            tx.send(Request::Quit).unwrap();
            brain
        });
        assert!(r.updates.contains(&Update::Sharing(true)));
        assert!(r.updates.contains(&Update::Say("Done.".into())));
        assert!(
            r.updates
                .iter()
                .any(|u| matches!(u, Update::Point { verb, .. } if verb == "click")),
            "{:?}",
            r.updates
        );
        assert_eq!(r.updates.last(), Some(&Update::Sharing(false)));
    }

    #[test]
    fn push_to_talk_streams_audio_then_ends_it() {
        let r = run(Mode::DryRun, None, false, |tx, brains| {
            tx.send(Request::TalkStart).unwrap();
            tx.send(Request::Audio(vec![1, 2, 3, 4])).unwrap();
            tx.send(Request::Audio(vec![5, 6])).unwrap();
            tx.send(Request::TalkEnd).unwrap();
            let mut brain = brains.recv().unwrap();
            created(&mut brain);
            let mut audio = Vec::new();
            loop {
                match brain.recv(Duration::from_secs(5)).unwrap().unwrap() {
                    Incoming::Binary(b) => {
                        let (kind, _, _, payload) = media::decode(&b).unwrap();
                        if kind == MediaKind::AudioIn {
                            audio.extend_from_slice(payload);
                        }
                    }
                    Incoming::Text(t) if t.contains(ev::INPUT_AUDIO_END) => break,
                    _ => {}
                }
            }
            assert_eq!(audio, [1, 2, 3, 4, 5, 6]);
            tx.send(Request::Quit).unwrap();
            brain
        });
        let states: Vec<&str> = r
            .updates
            .iter()
            .filter_map(|u| match u {
                Update::Status(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(states, ["Ready", "Starting", "Listening to you", "Thinking"]);
    }

    #[test]
    fn the_user_answers_confirmations_and_stop_ends_the_session() {
        for approve in [true, false] {
            let r = run(Mode::Background, Some("Fixture"), approve, move |tx, brains| {
                tx.send(Request::Ask("send it".into())).unwrap();
                let mut brain = brains.recv().unwrap();
                let create = created(&mut brain);
                assert_eq!(create["target_app"], "Fixture");
                expect(&mut brain, ev::INPUT_TEXT_APPEND);
                let ask = json!({"confirm_id": "k1", "summary": "Send the email?", "countdown_s": 10.0});
                send(&mut brain, 2, ev::CONFIRM_REQUEST, ask);
                let reply = expect(&mut brain, ev::CONFIRM_REPLY);
                assert_eq!(reply["approved"], approve);
                tx.send(Request::Stop).unwrap();
                let nack = expect(&mut brain, ev::INPUT_NACK);
                assert_eq!(nack["scope"], "escape", "the tray's Stop is Esc twice");
                tx.send(Request::Quit).unwrap();
                brain
            });
            assert_eq!(r.confirmations, ["Send the email?"]);
            assert!(r.updates.contains(&Update::Status(status::STOPPED.into())));
        }
    }

    #[test]
    fn a_missing_app_and_a_missing_brain_are_said_in_plain_words() {
        // Private mode with an app the platform cannot find.
        struct NoApp(FakePlatform);
        impl Platform for NoApp {
            type Transport = MemTransport;
            fn parts(&mut self, _: Option<&str>, m: Mode) -> Result<Parts, String> {
                self.0.parts(None, m)
            }
            fn connect(&mut self, u: &str) -> Result<MemTransport, String> {
                self.0.connect(u)
            }
            fn confirm(&mut self) -> ConfirmHandler {
                self.0.confirm()
            }
            fn client_name(&self) -> &'static str {
                self.0.client_name()
            }
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let check = |p: Plan, wanted: &str| {
            let (tx, rx) = channel();
            let (brains, _keep) = channel();
            let updates = Rc::new(RefCell::new(Vec::new()));
            let sink = updates.clone();
            let fake = FakePlatform {
                brains,
                confirmations: Rc::default(),
                approve: false,
            };
            let mut w = Worker::new(NoApp(fake), rx, Rc::new(move |u| sink.borrow_mut().push(u)), p);
            tx.send(Request::Ask("hi".into())).unwrap();
            tx.send(Request::Quit).unwrap();
            w.run();
            let said = format!("{:?}", updates.borrow());
            assert!(said.contains(wanted), "{said}");
        };
        let mut p = plan(Mode::Background, Some("ghost"));
        p.brain_url = format!("ws://127.0.0.1:{port}/v1/session");
        check(p, "ghost is not running");
        drop(listener);
        let mut p = plan(Mode::DryRun, None);
        p.brain_url = format!("ws://127.0.0.1:{port}/v1/session");
        check(p, "No brain is running");
    }

    #[test]
    fn an_idle_session_closes_and_sharing_ends() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut p = plan(Mode::DryRun, None);
        p.brain_url = format!("ws://127.0.0.1:{}/v1/session", listener.local_addr().unwrap().port());
        let (tx, rx) = channel();
        let (brains_tx, brains_rx) = channel();
        let updates = Rc::new(RefCell::new(Vec::new()));
        let sink = updates.clone();
        let fake = FakePlatform {
            brains: brains_tx,
            confirmations: Rc::default(),
            approve: false,
        };
        let mut w = Worker::new(fake, rx, Rc::new(move |u| sink.borrow_mut().push(u)), p);
        w.idle_close = Duration::from_millis(60);
        let brain = std::thread::spawn(move || {
            tx.send(Request::Ask("hi".into())).unwrap();
            let mut brain = brains_rx.recv().unwrap();
            created(&mut brain);
            expect(&mut brain, ev::INPUT_TEXT_APPEND);
            send(
                &mut brain,
                2,
                ev::TASK_UPDATED,
                json!({"task_id": 1, "state": "done", "title": "t"}),
            );
            // The client hangs up by itself once idle.
            loop {
                match brain.recv(Duration::from_secs(5)).unwrap() {
                    Some(Incoming::Closed) => break,
                    Some(_) => {}
                    None => panic!("the idle session stayed open"),
                }
            }
            tx.send(Request::Quit).unwrap();
        });
        w.run();
        brain.join().unwrap();
        let u = updates.borrow();
        assert_eq!(
            &u[u.len() - 2..],
            [Update::Sharing(false), Update::Status("Ready".into())]
        );
    }

    /// The whole path with the real Python brain and the Demo model: the app
    /// starts the brain itself, asks an instant command, sees the task end,
    /// and the brain exits with the worker. Runs when VACHAKOS_PYTHON points
    /// at a Python with the brain installed (`make test-clients` sets it).
    #[test]
    fn the_app_starts_the_real_brain_and_runs_a_request() {
        use vachakos_client_core::transport::WsTransport;

        let Ok(python) = std::env::var("VACHAKOS_PYTHON") else {
            eprintln!("skipped: set VACHAKOS_PYTHON to a Python with the brain installed");
            return;
        };
        struct RealBrain;
        impl Platform for RealBrain {
            type Transport = WsTransport;
            fn parts(&mut self, _: Option<&str>, _: Mode) -> Result<Parts, String> {
                Ok(Parts {
                    backends: fakes::backends(None).0,
                    target: None,
                    monitor: Box::new(Vec::new),
                })
            }
            fn connect(&mut self, url: &str) -> Result<WsTransport, String> {
                WsTransport::connect(url, Duration::from_secs(5))
            }
            fn confirm(&mut self) -> ConfirmHandler {
                Box::new(|_| false)
            }
            fn client_name(&self) -> &'static str {
                "vachakos-windows/test"
            }
        }
        // A free port, released just before the brain binds it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = std::env::temp_dir().join(format!("vachakos-app-e2e-{}", std::process::id()));
        let launch = brain::launch(&dir, Some(&python), "127.0.0.1", port, "fake:demo", &[], |_| false).unwrap();
        let mut env = brain::child_env(&BTreeMap::new());
        env.insert(
            "VACHAKOS_DATA_DIR".into(),
            dir.join("data").to_string_lossy().into_owned(),
        );
        for key in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "OPENROUTER_API_KEY",
        ] {
            env.insert(key.into(), String::new());
        }
        let plan = Plan {
            brain_url: format!("ws://127.0.0.1:{port}/v1/session"),
            mode: Mode::DryRun,
            private: None,
            drive_consent: false,
            brain: Ok(BrainStart {
                launch,
                env,
                log: dir.join("brain.log"),
                fingerprint: 1,
            }),
        };
        let (tx, rx) = channel();
        let (seen_tx, seen_rx) = channel::<Update>();
        let updates = Rc::new(RefCell::new(Vec::new()));
        let sink = updates.clone();
        let emit = Rc::new(move |u: Update| {
            let _ = seen_tx.send(u.clone());
            sink.borrow_mut().push(u);
        });
        let mut w = Worker::new(RealBrain, rx, emit, plan);
        w.idle_close = Duration::from_millis(300);
        tx.send(Request::Ask("zoom in".into())).unwrap();
        let driver = std::thread::spawn(move || {
            // Quit once the session has closed by itself after the task.
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                match seen_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(Update::Sharing(false)) | Err(RecvTimeoutError::Disconnected) => break,
                    _ => {}
                }
            }
            let _ = tx.send(Request::Quit);
        });
        w.run();
        driver.join().unwrap();
        let log = brain::tail(&dir.join("brain.log"), 4000);
        let u = updates.borrow();
        assert!(u.contains(&Update::Sharing(true)), "{u:?}\n{log}");
        assert!(
            !u.iter().any(|x| matches!(x, Update::Notice(n) if n != DRY_RUN_HINT)),
            "no error on the way: {u:?}\n{log}"
        );
        assert!(
            u.contains(&Update::Notice(DRY_RUN_HINT.into())),
            "a dry run says that nothing was clicked: {u:?}"
        );
        assert!(log.contains("brain listening"), "{log}");
        // The brain exits with the worker: nothing listens there any more.
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        assert!(!brain::listening(addr), "the brain outlived the app");
        let _ = std::fs::remove_dir_all(dir);
    }
}
