//! One session on the headset, from before the game starts to after it ended,
//! in a process of its own: `obelisk-cli vr serve`, which the command that
//! starts the game starts first. It owns all of it (`vrhost`, which runs the
//! streaming server on 127.0.0.1, the way through the cable or over Wi-Fi, the
//! app on the headset, the session's folder), follows the game's launcher and
//! not the command, and ends everything with the game, also when the command
//! is killed.
//!
//! It tells its events on its standard output, as the command passes them on.
//! The command says `started` on its standard input once the game has a
//! supervisor of its own, and `end` when no game is to be waited for; its end
//! counts as an `end` too, unless the game was started and only has to appear.
use super::{adb::Adb, adb::State, lock_file, packs, wifi::{self, Told}};
use crate::{
    arguments::{Link, Quality, Shown},
    events::{Event, Sink, VrState},
    failure::{Failure, VR_FAILED, VR_NO_CONNECTION},
    places::Places,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    signal::unix::{SignalKind, signal},
    sync::{mpsc, watch},
};

/// How a game is shown unless a trial says otherwise, beside its [`Picture`]:
/// 72 pictures a second, or every second one when the game does not keep up;
/// one frame ahead; 40 ms from a frame's start to its light.
const HOST: [&str; 7] = ["live=1", "sink=oxr", "metalfx=1", "divide=auto", "hz=72", "ahead=1", "photon=40"];

/// The size of an eye's picture as it is sent, the share of it a side that
/// the game draws (MetalFX makes the rest), and the most Mbit/s it gets.
struct Picture {
    eye: (u32, u32),
    size: f32,
    cable: u32,
    wifi: u32,
}

fn picture(quality: Quality) -> Picture {
    match quality {
        Quality::Smooth => Picture { eye: (1440, 1584), size: 0.7, cable: 120, wifi: 80 },
        Quality::Balanced => Picture { eye: (1632, 1792), size: 0.7, cable: 150, wifi: 100 },
        Quality::Sharp => Picture { eye: (1808, 1984), size: 0.85, cable: 180, wifi: 120 },
    }
}

/// The streaming server's settings; what is not said is its default. A cable
/// carries whatever it is given, and the server listens for it alone; Wi-Fi
/// carries less, and not always the same.
fn settings(shown: Shown) -> String {
    let Picture { eye: (width, height), cable, wifi, .. } = picture(shown.quality);
    let way = match shown.link {
        Link::Cable => format!("bitrate_mbps = {cable}\nabr_mode = \"off\"\ntransport = \"usb_adb\"\n"),
        // A picture's packets go out over 4 ms, a whole one's over 8: at once, a router drops the last of them.
        Link::Wifi => format!("bitrate_mbps = {wifi}\nabr_mode = \"bitrate\"\ntransport = \"wifi\"\nsend_pacing_ms = 4.0\nsend_pacing_keyframe_ms = 8.0\n"),
    };
    format!("[streaming]\nrender_device = \"custom\"\ncustom_render_width = {width}\ncustom_render_height = {height}\n{SETTINGS}{way}{LOGGING}")
}
/// For trials: more of `vrhost`'s arguments, over these.
const TRIAL: &str = "OBELISK_VR_HOST";
const SETTINGS: &str = "\
resolution_scale = 1.0
encoder_preset = \"speed\"
refresh_rate_hz = 72
wifi_peer_to_peer = false
";
const LOGGING: &str = "
[logging]
file_logging = true
";
const SERVER: &str = "Library/Application Support/OXRSys";
/// How long the app gets to connect by itself before its wearer is asked to
/// open it, how long they get, and how long a started game gets to appear
/// once the command that started it is gone.
const BY_ITSELF: Duration = Duration::from_secs(20);
const PATIENCE: Duration = Duration::from_secs(600);
const APPEARS: Duration = Duration::from_secs(90);
/// How often the picture's figures are told again, at most.
const FIGURES: Duration = Duration::from_secs(5);

/// What the session learns from its parts.
enum News {
    Host(String),
    HostGone,
    Command(String),
    CommandGone,
    /// The app connected, or went.
    Client(bool),
    /// The headset did not open the app by itself.
    Refused,
}

/// The session's process.
pub async fn serve(places: &Places, folder: &Path, shown: Shown, out: &dyn Sink) -> Result<(), Failure> {
    let mut ends = signal(SignalKind::terminate())?;
    let mut hangs = signal(SignalKind::hangup())?;
    let alone = lock_file(places, super::RUNNING)?;
    let changes = lock_file(places, super::CHANGING)?;
    if changes.try_lock_shared().is_err() || alone.try_lock().is_err() {
        return Err(super::busy());
    }
    let adb = match shown.link {
        Link::Cable => Some(Adb::open(places).await?.ok_or_else(super::not_installed)?),
        Link::Wifi => None,
    };
    let reach = adb.as_ref();
    let told = tokio::select! {
        told = session(places, folder, reach, shown, out) => told,
        _ = ends.recv() => { put_away(reach).await; Ok(()) }
        _ = hangs.recv() => { put_away(reach).await; Ok(()) }
    };
    // Whatever ended it: nothing of it stays.
    if let Some(adb) = adb {
        adb.close().await;
    }
    let _ = fs::remove_dir_all(folder);
    drop((alone, changes));
    out.emit(Event::Vr { state: VrState::Ended, fps: None, rate: None });
    told
}

/// Closes the app on the headset and takes back the way through the cable.
/// Who gave a start up waits for it, so not for long.
async fn put_away(adb: Option<&Adb>) {
    let Some(adb) = adb else { return };
    let _ = tokio::time::timeout(Duration::from_millis(1800), async {
        let headset = adb.headset_now().await;
        if headset.state == State::Ready {
            tokio::join!(adb.close_app(&headset.serial), adb.disconnect(&headset.serial));
        }
    })
    .await;
}

/// The headset is reached through `adb`, or over Wi-Fi without it.
async fn session(places: &Places, folder: &Path, adb: Option<&Adb>, shown: Shown, out: &dyn Sink) -> Result<(), Failure> {
    let tell = |state, figures: Option<(u32, u32)>| {
        let (fps, rate) = figures.unzip();
        out.emit(Event::Vr { state, fps, rate });
    };
    tell(VrState::Starting, None);
    let (send, mut news) = mpsc::unbounded_channel();
    let home = places.vr().join("home");
    let mut host = host(places, &home, folder, shown, &send)?;
    listen(&send);
    tokio::spawn(follow_server(home.join(SERVER).join("oxrsys-runtime.log"), send.clone()));
    // Looked at while the app is not there; adb's slowness holds up nothing else.
    let (wanted, wants) = watch::channel(true);
    let mut cable = adb.map(|adb| Box::pin(keep_cable(adb, wants, send)));
    let mut air = if adb.is_none() { Some(wifi::Link::serve(places)?) } else { None };
    // The wearer touches neither keyboard nor mouse: the Mac stays awake.
    let _awake = Command::new("/usr/bin/caffeinate").args(["-di", "-w", &std::process::id().to_string()]).kill_on_drop(true).spawn();

    let began = Instant::now();
    let (mut asked, mut held, mut ready, mut client, mut connected) = (false, false, false, false, false);
    let (mut started, mut left): (bool, Option<Instant>) = (false, None);
    let (mut figures, mut told_at) = ((0, 0), began);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let ended = loop {
        tokio::select! {
            news = news.recv() => match news {
                Some(News::Host(line)) if line == "HOST ready" => ready = true,
                Some(News::Host(line)) => {
                    if let Some(now) = figures_of(&line)
                        && now != figures
                    {
                        figures = now;
                        if connected && client && told_at.elapsed() >= FIGURES {
                            told_at = Instant::now();
                            tell(VrState::Connected, Some(figures));
                        }
                    }
                }
                Some(News::HostGone) | None => break Err(Failure::new(VR_FAILED, "The program that shows the game on the headset ended: its log is VR/home/vrhost.log in the library.")),
                Some(News::Client(now)) if now != client => {
                    client = now;
                    let _ = wanted.send(!client);
                    if connected {
                        tell(if client { VrState::Back } else { VrState::Lost }, None);
                        figures = (0, 0); // (told anew, the same as before or not)
                    }
                }
                Some(News::Client(_)) => {}
                Some(News::Refused) if !connected && !asked => {
                    asked = true;
                    tell(VrState::OpenTheApp, None);
                }
                Some(News::Refused) => {}
                Some(News::Command(line)) if line == "started" => started = true,
                Some(News::Command(line)) if line == "end" => break Ok(()),
                Some(News::Command(_)) => {}
                Some(News::CommandGone) if started => left = Some(Instant::now()),
                Some(News::CommandGone) => break Ok(()),
            },
            () = async { cable.as_mut().expect("there").await }, if cable.is_some() => {}
            told = async { air.as_mut().expect("there").next().await }, if air.is_some() => match told {
                // Nobody opens the app from here.
                Told::Ready => {
                    asked = true;
                    tell(VrState::OpenTheApp, None);
                }
                Told::Denied if !connected && !held => {
                    held = true;
                    tell(VrState::AllowNetwork, None);
                }
                Told::Failed(why) => break Err(wifi::failed(&why)),
                _ => {}
            },
            _ = tick.tick() => {
                match launcher(folder) {
                    Some(true) => left = None,
                    Some(false) => break Ok(()),
                    None if left.is_some_and(|left| left.elapsed() > APPEARS) => break Ok(()),
                    None => {}
                }
                if !connected && !asked && began.elapsed() > BY_ITSELF {
                    asked = true;
                    tell(VrState::OpenTheApp, None);
                }
                if !connected && began.elapsed() > PATIENCE {
                    break Err(Failure::new(VR_NO_CONNECTION, "The headset did not connect within ten minutes: nothing was started."));
                }
            }
        }
        if ready && client && !connected {
            connected = true;
            tell(VrState::Connected, None);
        }
    };
    drop(cable); // (what it still does with adb ends here)
    // The headset hears of the end first, while its way is there.
    if let Some(air) = air {
        air.end().await;
    }
    tokio::join!(end(&mut host), put_away(adb));
    ended
}

/// The way through the cable, for as long as it is `wanted`: put there when
/// the headset is, and again after it was gone, since it goes with the cable.
/// The app is opened with it, or brought back.
async fn keep_cable(adb: &Adb, mut wanted: watch::Receiver<bool>, send: mpsc::UnboundedSender<News>) {
    let mut there = false;
    loop {
        if wanted.wait_for(|wanted| *wanted).await.is_err() {
            return std::future::pending().await;
        }
        let headset = adb.headset().await;
        if headset.state != State::Ready {
            there = false;
        } else if !there && adb.connect(&headset.serial).await.is_ok() {
            there = true;
            if adb.open_app(&headset.serial).await.is_err() {
                let _ = send.send(News::Refused);
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Whether the game's launcher runs; none before it has joined the session.
fn launcher(folder: &Path) -> Option<bool> {
    let pid = fs::read_to_string(folder.join("launcher")).ok()?.trim().parse().ok().and_then(rustix::process::Pid::from_raw)?;
    let runs = !matches!(rustix::process::test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    // Its servers' folder goes with it: a pid that is another program's by now is not taken for it.
    Some(runs && folder.join("shared").exists())
}

fn figures_of(line: &str) -> Option<(u32, u32)> {
    let (fps, rate) = line.strip_prefix("HOST figures fps=")?.split_once(" rate=")?;
    Some((fps.trim().parse().ok()?, rate.trim().parse().ok()?))
}

/// Starts `vrhost`, which starts the streaming server in itself: with a home
/// of its own, so that nothing of it is read or registered elsewhere. It ends
/// by itself once this process is gone.
fn host(places: &Places, home: &Path, folder: &Path, shown: Shown, send: &mpsc::UnboundedSender<News>) -> Result<Child, Failure> {
    let runtime = packs::offers().runtime.whole(places).map_err(super::changed)?;
    let settings = home.join(SERVER);
    let _ = fs::remove_dir_all(home);
    fs::create_dir_all(&settings)?;
    fs::write(settings.join("oxrsys-runtime.toml"), self::settings(shown))?;
    let mut log = fs::File::create(home.join("vrhost.log"))?;
    let trial = std::env::var(TRIAL).unwrap_or_default();
    let Picture { eye, size, .. } = picture(shown.quality);
    let mut host = Command::new(runtime.join("bin/vrhost"))
        .args(HOST)
        .arg(format!("eye={}x{}", eye.0, eye.1))
        .arg(format!("size={size}"))
        .arg(format!("link={}", folder.join("vr-link").display()))
        .arg(format!("publish={}", folder.join("shared").display()))
        .arg(format!("out={}", home.display()))
        .args(trial.split_whitespace())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("CFFIXED_USER_HOME", home)
        .envs(std::env::var_os("TMPDIR").map(|folder| ("TMPDIR", folder)))
        .env("XR_RUNTIME_JSON", runtime.join("bin/oxrsys-runtime.json"))
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log.try_clone()?)
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(host.stdout.take().expect("piped")).lines();
    let send = send.clone();
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = writeln!(log, "{line}");
            let _ = send.send(News::Host(line));
        }
        let _ = send.send(News::HostGone);
    });
    Ok(host)
}

async fn end(host: &mut Child) {
    if let Some(pid) = host.id().and_then(|pid| rustix::process::Pid::from_raw(pid.cast_signed())) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    if tokio::time::timeout(Duration::from_millis(1200), host.wait()).await.is_err() {
        let _ = host.kill().await;
    }
}

/// Hears the command that started this process.
fn listen(send: &mpsc::UnboundedSender<News>) {
    let send = send.clone();
    // A thread, not a task: a read of standard input cannot be given up.
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let _ = send.send(News::Command(line));
        }
        let _ = send.send(News::CommandGone);
    });
}

/// Reads in the server's own log, which it writes out once a second, whether
/// the app is connected.
async fn follow_server(log: PathBuf, send: mpsc::UnboundedSender<News>) {
    let mut read = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        // (the server starts a new log when one is long)
        let text = match fs::read(&log) {
            Ok(text) if text.len() < read => { read = 0; text }
            Ok(text) => text,
            Err(_) => continue,
        };
        let whole = text.iter().rposition(|byte| *byte == b'\n').map_or(read, |end| end + 1).max(read);
        for line in String::from_utf8_lossy(&text[read..whole]).lines() {
            let now = match line {
                line if line.contains("OXRSys: Client connected") => true,
                line if line.contains("Client disconnected") => false,
                _ => continue,
            };
            if send.send(News::Client(now)).is_err() {
                return;
            }
        }
        read = whole;
    }
}

/// SIGTERM to the command that starts a game in VR. While it `hold`s
/// something that has to be put away, a headset that waits or a game that is
/// not there yet, it hears of it and gives the start up; otherwise the signal
/// ends it as it ends every program, and a game that runs goes on.
pub struct Stops {
    asked: watch::Receiver<bool>,
    holds: watch::Sender<bool>,
}

impl Stops {
    pub fn new() -> std::io::Result<Self> {
        let mut signals = signal(SignalKind::terminate())?;
        let (ask, asked) = watch::channel(false);
        let (holds, mut held) = watch::channel(false);
        tokio::spawn(async move {
            signals.recv().await;
            ask.send_replace(true);
            // (without a holder any more the command is about to end, and says why itself)
            if held.wait_for(|holds| !*holds).await.is_ok() {
                std::process::exit(128 + rustix::process::Signal::TERM.as_raw());
            }
        });
        Ok(Self { asked, holds })
    }

    pub fn hold(&self, holds: bool) {
        self.holds.send_replace(holds);
    }

    pub fn holds(&self) -> bool {
        *self.holds.borrow()
    }

    /// Returns once it was asked to give up.
    pub async fn asked(&mut self) {
        let _ = self.asked.wait_for(|asked| *asked).await;
    }
}

/// The session as the command that starts the game sees it.
pub struct Session {
    process: Child,
    says: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    folder: PathBuf,
    over: bool,
}

impl Session {
    /// Starts it and waits until the headset is connected, telling `out` what
    /// its wearer has to do. Whatever ends this process meanwhile ends it.
    pub async fn connect(places: &Places, shown: Shown, stops: &mut Stops, out: &dyn Sink) -> Result<Self, Failure> {
        // Short: a socket's path has 104 bytes.
        let folder = tempfile::Builder::new().prefix("obelisk-vr-").tempdir()?.keep();
        let mut process = Command::new(std::env::current_exe()?)
            .arg("--library")
            .arg(&places.library)
            .args(["vr", "serve"])
            .arg(&folder)
            .args(["--link", shown.link.word(), "--quality", shown.quality.word()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let says = process.stdin.take().expect("piped");
        let lines = BufReader::new(process.stdout.take().expect("piped")).lines();
        let mut session = Self { process, says, lines, folder, over: false };
        let failure = loop {
            let next = tokio::select! {
                next = session.next() => next,
                () = stops.asked() => {
                    session.end(out).await;
                    return Err(super::given_up());
                }
            };
            match next {
                Ok(Some(event)) => {
                    let connected = matches!(event, Event::Vr { state: VrState::Connected, .. });
                    out.emit(event);
                    if connected {
                        return Ok(session);
                    }
                }
                Ok(None) => break Failure::new(VR_FAILED, "The VR session ended before the headset was connected."),
                Err(failure) => break failure,
            }
        };
        let _ = fs::remove_dir_all(&session.folder);
        Err(failure)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The game has a supervisor, and comes whether this process lasts or not.
    pub async fn started(&mut self) {
        let _ = self.says.write_all(b"started\n").await;
    }

    /// What it tells next; none once it is over.
    pub async fn next(&mut self) -> Result<Option<Event>, Failure> {
        while !self.over {
            match self.lines.next_line().await {
                Ok(Some(line)) => {
                    if let Some(told) = heard(&line) {
                        return told.map(Some);
                    }
                }
                _ => {
                    self.over = true;
                    let _ = self.process.wait().await;
                }
            }
        }
        Ok(None)
    }

    /// Waits for what it tells next, and for ever once it is over: one of
    /// several things a command waits for.
    pub async fn told(&mut self) -> Result<Event, Failure> {
        match self.next().await {
            Ok(Some(event)) => Ok(event),
            Err(failure) => Err(failure),
            Ok(None) => std::future::pending().await,
        }
    }

    /// The same after a failure: whatever it still tells, then nothing.
    pub async fn told_no_more(&mut self) -> Event {
        match self.next().await {
            Ok(Some(event)) => event,
            _ => {
                self.over = true;
                std::future::pending().await
            }
        }
    }

    /// Ends it, and tells `out` what it still says.
    pub async fn end(mut self, out: &dyn Sink) {
        let _ = self.says.write_all(b"end\n").await;
        let rest = async {
            while let Ok(Some(event)) = self.next().await {
                out.emit(event);
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(20), rest).await;
    }
}

/// A line of the session's process: an event of VR, or why it could not be.
fn heard(line: &str) -> Option<Result<Event, Failure>> {
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    enum Line {
        Vr { state: VrState, fps: Option<u32>, rate: Option<u32> },
        Error { code: String, message: String },
    }
    Some(match serde_json::from_str(line).ok()? {
        Line::Vr { state, fps, rate } => Ok(Event::Vr { state, fps, rate }),
        Line::Error { code, message } => Err(Failure::new(super::code(&code), message)),
    })
}
