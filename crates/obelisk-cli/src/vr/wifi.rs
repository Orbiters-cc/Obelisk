//! The way to the headset over Wi-Fi: `vrlink` of the runtime's package, the
//! one program of VR that a network reaches, and only while someone pairs a
//! headset or plays on it. It ends as its standard input closes, so with this
//! process however that ends. The streaming server stays on 127.0.0.1 and has
//! `vrlink` for its headset.
use super::{alone, not_installed, packs};
use crate::{
    events::{Event, PairState, Paired, Sink},
    failure::{CANCELLED, Failure, VR_FAILED, VR_NO_CONNECTION},
    places::Places,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::mpsc,
};

/// For trials: `loopback` keeps `vrlink` from the network, and macOS from
/// asking about it.
const TRIAL: &str = "OBELISK_VR_LINK";
/// How long a headset with a code is waited for.
const PATIENCE: Duration = Duration::from_secs(600);

/// What was agreed with each headset, its key among it: `vrlink` writes it,
/// for this user's eyes alone.
fn store(places: &Places) -> PathBuf {
    places.vr().join("wifi/paired")
}

/// The headsets a start over Wi-Fi may show a game on.
pub fn paired(places: &Places) -> Vec<Paired> {
    let known = fs::read_to_string(store(places)).unwrap_or_default();
    known
        .lines()
        .filter_map(|line| {
            let mut words = line.split('\t');
            Some(Paired { id: words.next()?.to_owned(), name: words.nth(2)?.to_owned() })
        })
        .collect()
}

/// Forgets the headset of this id, or all of them. It is let in no more, and
/// shows a code the next time.
pub fn forget(places: &Places, id: Option<&str>) -> Result<(), Failure> {
    let store = store(places);
    if !store.exists() {
        return Ok(());
    }
    let _alone = alone(places)?;
    let known = fs::read_to_string(&store)?;
    let kept: String = known.lines().filter(|line| id.is_some_and(|id| line.split('\t').next() != Some(id))).flat_map(|line| [line, "\n"]).collect();
    if kept.is_empty() {
        return Ok(fs::remove_file(store)?);
    }
    let next = store.with_extension("next");
    let _ = fs::remove_file(&next);
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&next)?.write_all(kept.as_bytes())?;
    Ok(fs::rename(next, store)?)
}

/// `vrlink` at work.
pub struct Link {
    process: Child,
    says: ChildStdin,
    lines: Option<Lines<BufReader<ChildStdout>>>,
}

/// What it tells.
#[derive(Debug, PartialEq, Eq)]
pub enum Told {
    Ready,
    Asked(String),
    WrongCode,
    Paired(String),
    /// macOS lets nothing through to the network, or asks about it just now.
    Denied,
    Failed(String),
}

fn told(line: &str) -> Option<Told> {
    let line = line.strip_prefix("LINK ")?;
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    Some(match word {
        "ready" => Told::Ready,
        "asked" => Told::Asked(rest.to_owned()),
        "wrong_code" => Told::WrongCode,
        "paired" => Told::Paired(rest.to_owned()),
        "denied" => Told::Denied,
        "failed" => Told::Failed(rest.to_owned()),
        _ => return None, // (who is connected is read in the server's own log)
    })
}

impl Link {
    fn start(places: &Places, what: &str) -> Result<Self, Failure> {
        let runtime = packs::offers().runtime.whole(places).map_err(super::changed)?;
        let store = store(places);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(store.parent().expect("a folder of VR"))?;
        let mut process = Command::new(runtime.join("bin/vrlink"))
            .arg(what)
            .arg(format!("store={}", store.display()))
            .args((std::env::var(TRIAL).as_deref() != Ok("loopback")).then_some("lan=1"))
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // Signals to who started it are not for it: it says goodbye to the headset first.
            .process_group(0)
            .spawn()?;
        let says = process.stdin.take().expect("piped");
        let lines = Some(BufReader::new(process.stdout.take().expect("piped")).lines());
        Ok(Self { process, says, lines })
    }

    /// The way of one session.
    pub fn serve(places: &Places) -> Result<Self, Failure> {
        Self::start(places, "serve")
    }

    /// What it tells next; `Failed` once it is gone, and then nothing.
    pub async fn next(&mut self) -> Told {
        while let Some(lines) = &mut self.lines {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if let Some(told) = told(&line) {
                        return told;
                    }
                }
                _ => {
                    self.lines = None;
                    return Told::Failed("it ended".into());
                }
            }
        }
        std::future::pending().await
    }

    pub async fn end(self) {
        let Self { mut process, says, .. } = self;
        drop(says);
        if tokio::time::timeout(Duration::from_millis(1000), process.wait()).await.is_err() {
            let _ = process.kill().await;
        }
    }
}

/// The six digits of a line, however they were spaced.
fn digits(line: &str) -> Option<String> {
    let code: String = line.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    (code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())).then_some(code)
}

/// `vr wifi pair`: until the headset is paired whose code comes on standard
/// input, a line each try.
pub async fn pair(places: &Places, out: &dyn Sink) -> Result<(), Failure> {
    if !places.vr().is_dir() {
        return Err(not_installed());
    }
    let _alone = alone(places)?;
    super::needed(places)?;
    let mut link = Link::start(places, "pair")?;
    let paired = tokio::time::timeout(PATIENCE, pairing(&mut link, out))
        .await
        .unwrap_or_else(|_| Err(Failure::new(VR_NO_CONNECTION, "No headset was paired within ten minutes.")));
    link.end().await;
    paired.map(|()| out.emit(Event::VrDone))
}

async fn pairing(link: &mut Link, out: &dyn Sink) -> Result<(), Failure> {
    let (send, mut typed) = mpsc::unbounded_channel();
    // A thread, not a task: a read of standard input cannot be given up.
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
    });
    let tell = |state, headset| out.emit(Event::VrWifi { state, headset });
    let (mut tried, mut more, mut held) = (false, true, false);
    loop {
        tokio::select! {
            told = link.next() => match told {
                Told::Ready => tell(PairState::Waiting, None),
                Told::Asked(headset) => tell(PairState::EnterCode, Some(headset)),
                Told::WrongCode => {
                    tried = false;
                    tell(PairState::WrongCode, None);
                }
                Told::Paired(headset) => {
                    tell(PairState::Paired, Some(headset));
                    return Ok(());
                }
                Told::Denied if !held => {
                    held = true;
                    tell(PairState::AllowNetwork, None);
                }
                Told::Denied => {}
                Told::Failed(why) => return Err(failed(&why)),
            },
            line = typed.recv(), if more => match line.as_deref().map(digits) {
                Some(Some(code)) => {
                    tried = true;
                    link.says.write_all(format!("code {code}\n").as_bytes()).await?;
                }
                Some(None) => tell(PairState::WrongCode, None),
                None => more = false,
            },
        }
        if !more && !tried {
            return Err(Failure::new(CANCELLED, "No other code came: nothing was paired."));
        }
    }
}

pub fn failed(why: &str) -> Failure {
    Failure::new(VR_FAILED, format!("The way over Wi-Fi is not there: {why}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_six_digits_however_it_is_spaced() {
        for line in ["123456", " 123 456 ", "123-456"] {
            assert_eq!(digits(line).as_deref(), Some("123456"), "{line}");
        }
        // What else is typed goes to nobody: a guess costs one of three.
        for line in ["", "12345", "1234567", "12345a", "code 123456"] {
            assert_eq!(digits(line), None, "{line}");
        }
    }
}
