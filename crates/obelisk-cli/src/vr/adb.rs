//! The headset at the end of the USB cable, through Google's `adb`. Its
//! server listens on 127.0.0.1 alone, at a port of this program's own, looks
//! at USB and not at the network, keeps its key in the library so that the
//! headset asks its wearer once, and is ended by the last of this library's
//! commands that uses it.
use super::packs;
use crate::{failure::Failure, places::Places};
use serde::Serialize;
use std::{
    fs::{self, File},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

/// Where this program's server listens; every other program's is at 5037.
const PORT: &str = "15037";
const USUAL_PORT: u16 = 5037;
/// For trials: another program in adb's place, used unchecked.
const PROGRAM: &str = "OBELISK_VR_ADB";
/// The ports the headset's app reaches through the cable, the same on both
/// sides: video, tracking, control and spatial data.
pub const PORTS: [u16; 4] = [9944, 9945, 9946, 9948];
const APP: &str = "net.demonixis.oxrsys.android";
const ACTIVITY: &str = "net.demonixis.oxrsys.android/com.oculus.NativeActivity";
const SOON: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    None,
    Unauthorized,
    Offline,
    Several,
    Ready,
    Unsupported,
}

/// What is at the cable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Headset {
    pub state: State,
    pub model: Option<String>,
    pub battery: Option<u32>,
    /// Another program's adb runs, which may hold the headset: then none is
    /// seen here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other_adb: bool,
    #[serde(skip)]
    pub serial: String,
}

impl Headset {
    pub fn none() -> Self {
        Self { state: State::None, model: None, battery: None, other_adb: false, serial: String::new() }
    }
}

/// The app on the headset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct App {
    pub installed: bool,
    pub version: Option<String>,
    /// It is the very build this program installs.
    pub known: bool,
}

pub struct Adb {
    program: PathBuf,
    home: PathBuf,
    /// Shared by every command that uses the server; whoever holds it alone
    /// may end it.
    lock: File,
}

impl Adb {
    /// adb, when it is installed: whole, or as a trial names it.
    pub async fn open(places: &Places) -> Result<Option<Self>, Failure> {
        let tools = &packs::offers().tools;
        let program = match std::env::var_os(PROGRAM).filter(|program| !program.is_empty()) {
            Some(program) => program.into(),
            None => match tools.whole(places) {
                Ok(folder) => folder.join("adb"),
                Err(_) => return Ok(None),
            },
        };
        let home = places.vr().join("adb");
        fs::create_dir_all(&home)?;
        let lock = super::lock_file(places, "adb.lock")?;
        let lock = tokio::task::spawn_blocking(move || lock.lock_shared().map(|()| lock)).await.map_err(std::io::Error::other)??;
        Ok(Some(Self { program, home, lock }))
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("TMPDIR", &self.home)
            .env("ANDROID_ADB_SERVER_PORT", PORT)
            .env("ADB_MDNS", "0")
            .env("ADB_EMU", "0")
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// What adb says, or what it says instead.
    async fn run(&self, arguments: &[&str], timeout: Duration) -> Result<String, String> {
        // The server outlives the command that starts it: it is started with
        // nothing of this process in its hands.
        let start = self.command(&["start-server"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        match tokio::time::timeout(SOON, start).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(Err(error)) => return Err(error.to_string()),
            _ => return Err("adb's server does not start".into()),
        }
        self.ask(arguments, timeout).await
    }

    /// The same of a server that runs.
    async fn ask(&self, arguments: &[&str], timeout: Duration) -> Result<String, String> {
        let output = tokio::time::timeout(timeout, self.command(arguments).output())
            .await
            .map_err(|_| format!("adb gave no answer within {} s", timeout.as_secs()))?
            .map_err(|error| error.to_string())?;
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8_lossy(&said).trim().to_owned();
        if output.status.success() { Ok(said) } else { Err(said) }
    }

    async fn shell(&self, serial: &str, line: &str, timeout: Duration) -> Result<String, String> {
        self.run(&["-s", serial, "shell", line], timeout).await
    }

    /// What is at the cable now. A headset that was only just seen is given a
    /// moment to say who it is.
    pub async fn headset(&self) -> Headset {
        let mut headset = Headset::none();
        for wait in [0, 300, 700] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            headset = self.headset_now().await;
            if !matches!(headset.state, State::None | State::Offline) {
                break;
            }
        }
        if headset.state == State::None {
            let usual = SocketAddr::from((Ipv4Addr::LOCALHOST, USUAL_PORT));
            headset.other_adb = TcpStream::connect_timeout(&usual, Duration::from_millis(200)).is_ok();
        }
        headset
    }

    /// The same without waiting for it.
    pub async fn headset_now(&self) -> Headset {
        self.run(&["devices", "-l"], SOON).await.map_or_else(|_| Headset::none(), |said| read(&said))
    }

    pub async fn battery(&self, headset: &Headset) -> Option<u32> {
        let said = self.shell(&headset.serial, "dumpsys battery", SOON).await.ok()?;
        said.lines().find_map(|line| line.trim().strip_prefix("level:")?.trim().parse().ok())
    }

    pub async fn app(&self, headset: &Headset) -> Result<App, String> {
        let none = App { installed: false, version: None, known: false };
        // (a package that is not there is told by the exit code too)
        let there = self.shell(&headset.serial, &format!("pm path {APP}; true"), SOON).await?;
        let Some(path) = there.lines().find_map(|line| line.trim().strip_prefix("package:")).filter(|path| !path.contains('\'')) else {
            return Ok(none);
        };
        let digest = self.shell(&headset.serial, &format!("sha256sum '{path}'"), Duration::from_secs(30)).await.unwrap_or_default();
        let told = self.shell(&headset.serial, &format!("dumpsys package {APP}"), SOON).await.unwrap_or_default();
        Ok(App {
            installed: true,
            version: told.lines().find_map(|line| Some(line.trim().strip_prefix("versionName=")?.to_owned())),
            known: digest.split_whitespace().next() == Some(&packs::offers().app.sha256),
        })
    }

    pub async fn install(&self, headset: &Headset, apk: &Path) -> Result<(), String> {
        let apk = apk.to_string_lossy();
        let said = self.run(&["-s", &headset.serial, "install", "-r", &apk], Duration::from_secs(300)).await?;
        if said.contains("Failure") { Err(said) } else { Ok(()) }
    }

    pub async fn uninstall(&self, headset: &Headset) -> Result<(), String> {
        let said = self.run(&["-s", &headset.serial, "uninstall", APP], Duration::from_secs(60)).await?;
        if said.contains("Failure") { Err(said) } else { Ok(()) }
    }

    /// Leads the headset's own ports through the cable to this Mac's.
    pub async fn connect(&self, serial: &str) -> Result<(), String> {
        for port in PORTS {
            let port = format!("tcp:{port}");
            self.run(&["-s", serial, "reverse", &port, &port], SOON).await?;
        }
        Ok(())
    }

    pub async fn disconnect(&self, serial: &str) {
        // (all there are: the server that made them is this library's own)
        let _ = self.ask(&["-s", serial, "reverse", "--remove-all"], SOON).await;
    }

    /// Opens the app, or brings it back to its wearer.
    pub async fn open_app(&self, serial: &str) -> Result<(), String> {
        let said = self.shell(serial, &format!("am start -n {ACTIVITY}"), SOON).await?;
        if said.contains("Error") { Err(said) } else { Ok(()) }
    }

    pub async fn close_app(&self, serial: &str) {
        let _ = self.ask(&["-s", serial, "shell", &format!("am force-stop {APP}")], SOON).await;
    }

    /// Ends the server, unless another command of this library uses it.
    pub async fn close(self) {
        if self.lock.unlock().is_ok() && self.lock.try_lock().is_ok() {
            let end = self.command(&["kill-server"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = tokio::time::timeout(SOON, end).await;
        }
    }
}

/// Which of the devices adb lists is the headset: the one Quest that lets
/// this Mac in, whatever else is plugged in; without one, what keeps it out.
fn read(said: &str) -> Headset {
    let mut found = Vec::new();
    for line in said.lines().skip_while(|line| !line.starts_with("List of devices")).skip(1) {
        let mut words = line.split_whitespace();
        let (Some(serial), Some(state)) = (words.next(), words.next()) else { continue };
        // Over the network, or a phone that is not there.
        if serial.contains(':') || serial.starts_with("emulator-") {
            continue;
        }
        let model = words.find_map(|word| word.strip_prefix("model:")).map(|model| model.replace('_', " "));
        found.push((serial, state, model));
    }
    let headset = |state, one: Option<&(&str, &str, Option<String>)>| Headset {
        state,
        model: one.and_then(|(_, _, model)| model.clone()),
        serial: one.map(|(serial, ..)| (*serial).to_owned()).unwrap_or_default(),
        ..Headset::none()
    };
    let quests: Vec<_> = found.iter().filter(|(_, state, model)| *state == "device" && model.as_deref().is_some_and(|model| model.starts_with("Quest"))).collect();
    match quests[..] {
        // The first Quest gets no updates since 2024, and the app does not run there.
        [one] if one.2.as_deref() == Some("Quest") => return headset(State::Unsupported, Some(one)),
        [one] => return headset(State::Ready, Some(one)),
        [_, ..] => return headset(State::Several, None),
        [] => {}
    }
    if let Some(one) = found.iter().find(|(_, state, _)| matches!(*state, "unauthorized" | "authorizing")) {
        return headset(State::Unauthorized, Some(one));
    }
    match found.iter().find(|(_, state, _)| *state != "device") {
        Some(one) => headset(State::Offline, Some(one)),
        None => found.first().map_or_else(Headset::none, |one| headset(State::Unsupported, Some(one))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_quest_that_lets_this_mac_in_is_the_headset_whatever_else_is_plugged_in() {
        let pro = "230YC5XXXXXXXX         device usb:1-1 product:seacliff model:Quest_Pro device:seacliff transport_id:3";
        let phone = "R58M device usb:1-2 product:p model:SM_G991B device:o1s transport_id:4";
        let shy = "2G0YXXXX unauthorized usb:1-3 transport_id:5";
        let network = "192.168.1.9:5555 device product:eureka model:Quest_3 device:eureka transport_id:6";
        for (devices, state, serial) in [
            (vec![], State::None, ""),
            (vec![pro], State::Ready, "230YC5XXXXXXXX"),
            (vec![phone, shy, network, pro], State::Ready, "230YC5XXXXXXXX"),
            (vec![network], State::None, ""),
            (vec![phone, shy], State::Unauthorized, "2G0YXXXX"),
            (vec![phone], State::Unsupported, "R58M"),
            (vec!["2G0Y offline usb:1-3 transport_id:5"], State::Offline, "2G0Y"),
            (vec![pro, "2G0Y device usb:1-3 model:Quest_2 transport_id:5"], State::Several, ""),
            (vec!["1PAS device usb:1-3 model:Quest transport_id:5"], State::Unsupported, "1PAS"),
        ] {
            let said = format!("* daemon started successfully\nList of devices attached\n{}\n\n", devices.join("\n"));
            let headset = read(&said);
            assert_eq!((headset.state, headset.serial.as_str()), (state, serial), "{said}");
        }
        assert_eq!(read(&format!("List of devices attached\n{pro}")).model.as_deref(), Some("Quest Pro"));
    }
}
