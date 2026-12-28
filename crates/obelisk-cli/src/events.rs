//! What a command tells the program that runs it: JSON Lines on standard
//! output, one object per line, each with its `event`. Nothing else is ever
//! written there. docs/CLI.md lists every event and its fields.
use crate::failure::{EngineFiles, Failure};
use crate::{arguments::Link, vr::adb::{App, Headset}};
use serde::Serialize;
use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Every event's name. A test checks docs/CLI.md describes each.
#[cfg(test)]
pub const NAMES: &[&str] = &[
    "version",
    "status",
    "challenge",
    "guard",
    "signed_in",
    "signed_out",
    "installation",
    "done",
    "preparing",
    "progress",
    "voile_update",
    "cloud_pending",
    "installed",
    "host_features",
    "starting",
    "running",
    "exited",
    "session",
    "quit_requested",
    "engine_repairing",
    "engine_repaired",
    "settings",
    "vr_status",
    "vr",
    "vr_wifi",
    "error",
];

/// A Steam account, without its session. The Steam ID is text: it does not
/// fit the numbers every JSON reader keeps exactly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Account {
    pub steam_id: String,
    pub account_name: String,
}

/// Where the Steam helpers stand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Helpers {
    pub directory: String,
    /// Every helper a launch needs is there.
    pub found: bool,
    pub missing: Vec<String>,
    /// The Intel helper app that tells whether Rosetta is installed.
    pub rosetta_helper: bool,
}

/// The Voile runtime Windows games run in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Voile {
    pub installed: Option<String>,
    pub supported: &'static str,
    pub available_but_unsupported: Vec<String>,
    pub repair_pending: bool,
    pub prereleases: bool,
    /// Which keyboard the games of the Linux engine get: `mac`, `pending`
    /// or `us`. None without a Linux engine.
    pub keyboard_layout: Option<&'static str>,
    /// Each engine file of this build, by its path in the Linux engine, and
    /// what is there now: `voile`, `ours` or `other`. None without a Linux
    /// engine.
    pub engine_files: Option<Vec<EngineFile>>,
}

/// One engine file of this build in the Linux engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EngineFile {
    pub path: String,
    pub state: &'static str,
}

/// One way Steam offers to confirm a sign-in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GuardMethod {
    pub kind: &'static str,
    pub message: String,
}

/// What VR needs on this Mac, as one thing: Obelisk's VR runtime and the
/// OpenVR layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VrPack {
    pub installed: bool,
    pub version: Option<String>,
    /// Another version is there than this program uses: `vr install` replaces it.
    pub update: bool,
    /// Before it is there, what `vr install` downloads for it; then, what it
    /// takes on the disk.
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VrTools {
    pub installed: bool,
    pub bytes: u64,
    /// Where Google says what they may be used for.
    pub terms: &'static str,
}

/// The headsets that were paired, for a start over Wi-Fi.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VrWifi {
    pub paired: Vec<Paired>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Paired {
    /// What `vr wifi forget` takes.
    pub id: String,
    pub name: String,
}

/// Where a pairing stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairState {
    /// No headset with a code was heard yet.
    Waiting,
    /// macOS holds the local network back: its question waits for an answer.
    AllowNetwork,
    /// A headset shows a code, which standard input takes.
    EnterCode,
    /// It was another code: the next line is taken.
    WrongCode,
    Paired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VrState {
    Starting,
    OpenTheApp,
    /// macOS holds the local network back: its question waits for an answer.
    AllowNetwork,
    Connected,
    Lost,
    Back,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Version {
        version: &'static str,
    },
    Status {
        version: &'static str,
        library: String,
        account: Option<Account>,
        /// `ok`, or `unavailable` when the Keychain could not be read.
        keychain: &'static str,
        voile: Voile,
        helpers: Helpers,
        /// The options `steam play` takes, as they are written.
        play_options: &'static [&'static str],
        play_options_after_repair: Option<&'static [&'static str]>,
    },
    Challenge {
        qr_url: String,
    },
    Guard {
        /// The confirmation the sign-in waits for.
        kind: &'static str,
        /// A code is read from standard input for it.
        needs_code: bool,
        methods: Vec<GuardMethod>,
    },
    SignedIn {
        steam_id: String,
        account_name: String,
    },
    SignedOut {
        /// An account was signed in.
        was_signed_in: bool,
    },
    Installation {
        app_id: u32,
        name: String,
        directory: String,
        platform: &'static str,
        bytes: u64,
        needs_verification: bool,
    },
    Done {
        count: usize,
    },
    Preparing {
        app_id: u32,
    },
    Progress {
        app_id: u32,
        phase: &'static str,
        bytes_done: Option<u64>,
        bytes_total: Option<u64>,
        fraction: Option<f64>,
    },
    VoileUpdate {
        app_id: u32,
        version: String,
        required: bool,
        /// Always `update`: the launch takes the release.
        answer: &'static str,
    },
    CloudPending {
        app_id: u32,
        /// `conflict` or `failed`.
        kind: &'static str,
    },
    Installed {
        app_id: u32,
        name: String,
        directory: String,
        platform: &'static str,
        bytes: u64,
        voile: Option<String>,
    },
    /// What a launch that asked the engine's host programs for anything is
    /// given: only where its engine and its graphics have it.
    HostFeatures {
        app_id: u32,
        free_pointer: bool,
        shared_textures: bool,
    },
    Starting {
        app_id: u32,
        /// The Game session this very launch was admitted as, before its game
        /// runs: the one `steam quit --session` names.
        session_id: Option<String>,
    },
    Running {
        app_id: u32,
        pid: Option<u32>,
        /// The Game session that holds the game.
        session_id: Option<String>,
    },
    Exited {
        app_id: u32,
        /// The Game session that held the game.
        session_id: Option<String>,
        /// How many frames the game presented, as its session counted them.
        frames: Option<u64>,
        exit_code: Option<i32>,
        exit_signal: Option<i32>,
        seconds: Option<u64>,
        /// The game was asked to end through Obelisk.
        ended_by_request: bool,
    },
    Session {
        app_id: u32,
        steam_id: String,
        session_id: String,
        phase: &'static str,
        pid: Option<u32>,
        reconnecting: bool,
    },
    QuitRequested {
        app_id: u32,
        forced: bool,
    },
    EngineRepairing {
        from: Option<String>,
        to: &'static str,
        bytes_done: u64,
        bytes_total: u64,
        fraction: Option<f64>,
    },
    EngineRepaired {
        /// The Voile release laid again.
        voile: Option<String>,
        keyboard_layout: &'static str,
        engine_files: Vec<EngineFile>,
    },
    Settings {
        prereleases: bool,
    },
    VrStatus {
        pack: VrPack,
        tools: VrTools,
        headset: Headset,
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<App>,
        /// The ways to the headset this program knows.
        links: [Link; 2],
        wifi: VrWifi,
        /// A VR session runs in this library.
        running: bool,
    },
    /// Where a VR session stands, during `steam play --vr`.
    Vr {
        state: VrState,
        /// The pictures the game draws and the headset shows, a second.
        #[serde(skip_serializing_if = "Option::is_none")]
        fps: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rate: Option<u32>,
    },
    /// Where `vr wifi pair` stands.
    VrWifi {
        state: PairState,
        /// How the headset names itself.
        #[serde(skip_serializing_if = "Option::is_none")]
        headset: Option<String>,
    },
    /// The progress of `vr install` and `vr headset install`, which are no
    /// game's.
    #[serde(rename = "progress")]
    VrProgress {
        phase: &'static str,
        done: u64,
        total: u64,
    },
    /// The end of a command that did all it was asked.
    #[serde(rename = "done")]
    VrDone,
    Error {
        code: &'static str,
        message: String,
        key: Option<String>,
        /// Only when a game cannot start on the engine's files.
        #[serde(skip_serializing_if = "Option::is_none")]
        engine: Option<EngineFiles>,
    },
}

impl From<&Failure> for Event {
    fn from(failure: &Failure) -> Self {
        Self::Error {
            code: failure.code,
            message: failure.message.clone(),
            key: failure.key.clone(),
            engine: failure.engine.clone(),
        }
    }
}

impl Event {
    /// The event as its line, without the line's end.
    pub fn line(&self) -> String {
        serde_json::to_string(self).expect("an event is plain data")
    }
}

/// Where a command's events go.
pub trait Sink: Send + Sync {
    fn emit(&self, event: Event);
}

/// Standard output, one event per line, each written whole and at once. A
/// reader that went away loses the events and stops nothing: the game a
/// command started still runs.
pub struct Stdout;

impl Sink for Stdout {
    fn emit(&self, event: Event) {
        let mut output = std::io::stdout().lock();
        let _ = writeln!(output, "{}", event.line());
        let _ = output.flush();
    }
}

/// The events a test's command told, in order.
#[cfg(test)]
#[derive(Default)]
pub struct Told(pub Mutex<Vec<Event>>);

#[cfg(test)]
impl Sink for Told {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}

#[cfg(test)]
impl Told {
    pub fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().clone()
    }
}

/// How often a phase tells its progress.
pub const PACE: Duration = Duration::from_millis(250);

/// Lets a phase's progress through a few times per second: its first, then
/// one every `PACE`. Another phase starts at once.
#[derive(Default)]
pub struct Throttle {
    last: Mutex<Option<(&'static str, Instant)>>,
}

impl Throttle {
    /// Whether progress of `phase` is told at `now`.
    pub fn passes(&self, phase: &'static str, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap();
        let due = match *last {
            Some((told, at)) => told != phase || now.saturating_duration_since(at) >= PACE,
            None => true,
        };
        if due {
            *last = Some((phase, now));
        }
        due
    }
}

/// The share done of `total`, when there is one.
pub fn fraction(done: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (done as f64 / total as f64).min(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure;

    #[test]
    fn an_event_is_one_json_object_on_one_line_named_by_its_event() {
        let line = Event::Running {
            app_id: 438100,
            pid: Some(4242),
            session_id: Some("f2931045-90d3-4302-a8a9-94021747c54f".into()),
        }
        .line();
        assert_eq!(
            line,
            r#"{"event":"running","app_id":438100,"pid":4242,"session_id":"f2931045-90d3-4302-a8a9-94021747c54f"}"#
        );
        assert!(!line.contains('\n'));
        let progress = Event::Progress {
            app_id: 438100,
            phase: "voile",
            bytes_done: None,
            bytes_total: None,
            fraction: Some(0.5),
        };
        assert_eq!(
            progress.line(),
            r#"{"event":"progress","app_id":438100,"phase":"voile","bytes_done":null,"bytes_total":null,"fraction":0.5}"#
        );
    }

    #[test]
    fn a_steam_id_crosses_as_text_and_a_name_with_a_line_break_stays_on_its_line() {
        let line = Event::SignedIn {
            steam_id: 76_561_197_960_265_729_u64.to_string(),
            account_name: "two\nlines".into(),
        }
        .line();
        assert_eq!(
            line,
            r#"{"event":"signed_in","steam_id":"76561197960265729","account_name":"two\nlines"}"#
        );
    }

    #[test]
    fn a_failure_is_an_error_event_with_its_code_message_and_reason() {
        let failure = Failure::engine(failure::LAUNCH_FAILED, "backend.steam.runtime.startFailed");
        assert_eq!(
            Event::from(&failure).line(),
            r#"{"event":"error","code":"launch_failed","message":"the launch failed: backend.steam.runtime.startFailed","key":"backend.steam.runtime.startFailed"}"#
        );
        let plain = Failure::new(failure::NOT_SIGNED_IN, "No Steam account is signed in.");
        assert_eq!(
            Event::from(&plain).line(),
            r#"{"event":"error","code":"not_signed_in","message":"No Steam account is signed in.","key":null}"#
        );
    }

    #[test]
    fn a_refusal_over_the_engine_s_files_carries_them() {
        let reason = r#"{"key":"backend.runtime.engineFiles","args":["why","repair","engine/wsd"]}"#;
        let failure = Failure::engine(failure::LAUNCH_FAILED, reason);
        let told: serde_json::Value = serde_json::from_str(&Event::from(&failure).line()).unwrap();
        assert_eq!(told["code"], "engine_files");
        assert_eq!(
            told["engine"],
            serde_json::json!({"paths": ["engine/wsd"], "reason": "why", "action": "repair"})
        );
    }

    #[test]
    fn progress_passes_a_few_times_per_second_and_at_once_for_another_phase() {
        let throttle = Throttle::default();
        let start = Instant::now();
        assert!(throttle.passes("downloading", start));
        assert!(!throttle.passes("downloading", start + Duration::from_millis(100)));
        assert!(!throttle.passes("downloading", start + Duration::from_millis(249)));
        assert!(throttle.passes("downloading", start + Duration::from_millis(250)));
        assert!(throttle.passes("verifying", start + Duration::from_millis(260)));
        assert!(!throttle.passes("verifying", start + Duration::from_millis(300)));
    }

    #[test]
    fn a_fraction_needs_a_total_and_never_passes_the_whole() {
        assert_eq!(fraction(1, 0), None);
        assert_eq!(fraction(1, 4), Some(0.25));
        assert_eq!(fraction(9, 4), Some(1.0));
    }

    #[test]
    fn every_event_is_named_once_and_described_in_the_manual() {
        let manual = include_str!("../../../docs/CLI.md");
        for (index, name) in NAMES.iter().enumerate() {
            assert!(!NAMES[..index].contains(name), "{name} is listed twice");
            assert!(
                manual.contains(&format!("### `{name}`")),
                "docs/CLI.md does not describe the event {name}"
            );
        }
        // Every variant is one of the names.
        let sample = [
            Event::Version { version: "0" }.line(),
            Event::Done { count: 0 }.line(),
            Event::Preparing { app_id: 1 }.line(),
            Event::HostFeatures { app_id: 1, free_pointer: true, shared_textures: false }.line(),
            Event::Starting { app_id: 1, session_id: None }.line(),
            Event::Settings { prereleases: true }.line(),
            Event::EngineRepairing {
                from: None,
                to: "v1",
                bytes_done: 1,
                bytes_total: 2,
                fraction: Some(0.5),
            }
            .line(),
            Event::EngineRepaired {
                voile: None,
                keyboard_layout: "mac",
                engine_files: Vec::new(),
            }
            .line(),
            Event::SignedOut {
                was_signed_in: false,
            }
            .line(),
            Event::QuitRequested {
                app_id: 1,
                forced: false,
            }
            .line(),
            Event::CloudPending {
                app_id: 1,
                kind: "conflict",
            }
            .line(),
            Event::Vr { state: VrState::OpenTheApp, fps: None, rate: None }.line(),
            Event::VrWifi { state: PairState::EnterCode, headset: Some("Quest".into()) }.line(),
            Event::VrDone.line(),
            Event::VrProgress { phase: "vr", done: 1, total: 2 }.line(),
        ];
        for line in sample {
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            let name = value["event"].as_str().unwrap();
            assert!(NAMES.contains(&name), "{name}");
        }
    }
}
