//! VR: a Windows game's picture on the headset at the USB cable, or on a
//! paired one in the same Wi-Fi. This program
//! owns all of it, for whoever runs it: the downloads, what goes into the
//! game's prefix, the cable, the app on the headset, and the session
//! (docs/CLI.md, "VR").
pub mod adb;
mod packs;
pub mod session;
mod wifi;
mod world;

use crate::{
    arguments::{Link, Shown, Vr},
    events::{Event, Sink, Throttle, VrPack, VrTools, VrWifi},
    failure::{
        CANCELLED, Failure, GAME_RUNNING, HEADSET_APP_MISSING, HEADSET_OFFLINE, NO_HEADSET, NOT_PAIRED, NO_SPACE, REFUSED_BY_HEADSET, SEVERAL_HEADSETS, UNAUTHORIZED,
        UNSUPPORTED_HEADSET, VR_BUSY, VR_FAILED, VR_NOT_INSTALLED, VR_NO_CONNECTION, VR_UNAVAILABLE, VR_UPDATE_NEEDED,
    },
    places::Places,
};
use adb::{Adb, Headset, State};
use game_runtime::{Locations, launch_settings, profile::Game, wine::Engine};
use session::{Session, Stops};
use std::{fs, path::{Path, PathBuf}, time::Instant};

/// Where Google says what its platform-tools may be used for.
const TERMS: &str = "https://developer.android.com/studio/terms";
/// Held by a session for as long as it lasts.
const RUNNING: &str = "running.lock";
/// Held alone while something is put into the library's VR or taken out, and
/// shared by a session.
const CHANGING: &str = "changing.lock";

impl Places {
    /// Everything of VR in the library, but for what a start puts into a
    /// game's prefix.
    pub fn vr(&self) -> PathBuf {
        self.library.join(packs::FOLDER)
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        let code = if error.kind() == std::io::ErrorKind::StorageFull { NO_SPACE } else { VR_FAILED };
        Self::new(code, format!("The files of VR cannot be read or written: {error}."))
    }
}

/// The library's places as the engine names them.
fn engine_locations(places: &Places) -> Locations {
    (&places.locations()).into()
}

/// A code the session's process told, as this one's own.
fn code(told: &str) -> &'static str {
    [VR_NOT_INSTALLED, VR_BUSY, VR_NO_CONNECTION, NOT_PAIRED].into_iter().find(|code| *code == told).unwrap_or(VR_FAILED)
}

fn not_installed() -> Failure {
    Failure::new(VR_NOT_INSTALLED, "What VR needs is not installed on this Mac: run vr install.")
}

fn changed(why: String) -> Failure {
    Failure::new(VR_NOT_INSTALLED, format!("What VR needs is not as it was installed ({why}): run vr install."))
}

fn lock_file(places: &Places, name: &str) -> std::io::Result<fs::File> {
    fs::create_dir_all(places.vr())?;
    fs::OpenOptions::new().create(true).truncate(false).write(true).open(places.vr().join(name))
}

fn busy() -> Failure {
    Failure::new(VR_BUSY, "A VR session runs, or VR is being installed or removed: try again after it.")
}

fn given_up() -> Failure {
    Failure::new(CANCELLED, "The start was given up: no game was started.")
}

/// Whether a session runs, without leaving a file for it.
fn running(places: &Places) -> bool {
    fs::File::open(places.vr().join(RUNNING)).is_ok_and(|lock| lock.try_lock_shared().is_err())
}

/// The library's VR for this command alone, and no session in it.
fn alone(places: &Places) -> Result<fs::File, Failure> {
    let lock = lock_file(places, CHANGING)?;
    if lock.try_lock().is_err() {
        not_worn(places)?;
        return Err(busy());
    }
    Ok(lock)
}

/// The commands of `vr`, but for `vr try`. `vr remove` is for a library whose
/// games do not run.
pub async fn run(command: Vr, places: &Places, out: &dyn Sink) -> Result<(), Failure> {
    match command {
        Vr::Status => status(places).await.map(|event| out.emit(event)),
        Vr::Install(link) => {
            places.open_library()?;
            let _alone = alone(places)?;
            packs::install(places, link, progress(out)).await?;
            out.emit(Event::VrDone);
            Ok(())
        }
        Vr::HeadsetInstall => {
            not_worn(places)?;
            let app = &packs::offers().app;
            // Before the download: nothing is fetched for a headset that is not there.
            let (adb, headset) = with_headset(places).await?;
            let done = async {
                let (_folder, apk) = {
                    let mut told = progress(out);
                    app.fetch(places, move |done| told(done, app.size))
                }.await?;
                adb.install(&headset, &apk).await.map_err(|said| refused(&said))
            }
            .await;
            adb.close().await;
            done.map(|()| out.emit(Event::VrDone))
        }
        Vr::HeadsetRemove => {
            not_worn(places)?;
            let (adb, headset) = with_headset(places).await?;
            let done = async {
                if adb.app(&headset).await.map_err(|said| refused(&said))?.installed {
                    adb.uninstall(&headset).await.map_err(|said| refused(&said))?;
                }
                Ok(())
            }
            .await;
            adb.close().await;
            done.map(|()| out.emit(Event::VrDone))
        }
        Vr::Remove => {
            if !places.vr().is_dir() {
                // (a library that never had it is left without a folder of it)
                game_runtime::vr::remove_from(&engine_locations(places))?;
                out.emit(Event::VrDone);
                return Ok(());
            }
            let _alone = alone(places)?;
            game_runtime::vr::remove_from(&engine_locations(places))?;
            if let Some(adb) = Adb::open(places).await.ok().flatten() {
                adb.close().await;
            }
            fs::remove_dir_all(places.vr())?;
            out.emit(Event::VrDone);
            Ok(())
        }
        Vr::Pair => wifi::pair(places, out).await,
        Vr::Forget(id) => {
            wifi::forget(places, id.as_deref())?;
            out.emit(Event::VrDone);
            Ok(())
        }
        Vr::Try { seconds, shown } => world::show(places, seconds, shown, out).await,
        Vr::Serve { folder, shown } => session::serve(places, &folder, shown, out).await,
    }
}

fn progress(out: &dyn Sink) -> impl FnMut(u64, u64) + '_ {
    let throttle = Throttle::default();
    move |done, total| {
        if throttle.passes("vr", Instant::now()) || done == total {
            out.emit(Event::VrProgress { phase: "vr", done, total });
        }
    }
}

/// `vr status`: quick, and with nothing left running or written.
async fn status(places: &Places) -> Result<Event, Failure> {
    let offers = packs::offers();
    let lacking = packs::lacking(places, Link::Cable);
    let lacks = |name: &str| lacking.iter().any(|offer| offer.name == name);
    let (runtime, openvr) = (&offers.runtime, &offers.openvr);
    let earlier = runtime.earlier(places).or_else(|| openvr.earlier(places));
    let installed = !lacks(&runtime.name) && !lacks(&openvr.name);
    let pack = VrPack {
        installed,
        version: if installed { Some(runtime.version.clone()) } else { runtime.earlier(places) },
        update: !installed && earlier.is_some(),
        bytes: match installed {
            true => runtime.taken(places) + openvr.taken(places),
            false => lacking.iter().filter(|offer| offer.name != offers.tools.name).map(|offer| offer.size).sum(),
        },
    };
    let (mut headset, mut app) = (Headset::none(), None);
    let adb = Adb::open(places).await?;
    let there = !lacks(&offers.tools.name);
    let tools = VrTools {
        installed: adb.is_some(),
        bytes: if there { offers.tools.taken(places) } else { offers.tools.size },
        terms: TERMS,
    };
    if let Some(adb) = adb {
        headset = adb.headset().await;
        if headset.state == State::Ready {
            headset.battery = adb.battery(&headset).await;
            app = adb.app(&headset).await.ok();
        }
        adb.close().await;
    }
    let wifi = VrWifi { paired: wifi::paired(places) };
    Ok(Event::VrStatus { pack, tools, headset, app, links: [Link::Cable, Link::Wifi], wifi, running: running(places) })
}

/// Why no game can be shown on what is at the cable.
fn unusable(headset: &Headset) -> Option<Failure> {
    let (code, why) = match headset.state {
        State::Ready => return None,
        State::None if headset.other_adb => (NO_HEADSET, "No headset is seen, and another program's adb runs on this Mac (Android Studio, SideQuest, or the like), which may hold it: end that program first."),
        State::None => (NO_HEADSET, "No headset is seen: is it on, is the cable one for data, and is developer mode on?"),
        State::Offline => (HEADSET_OFFLINE, "The headset is there but does not answer: unplug it, wait a moment, and plug it in again."),
        State::Unauthorized => (UNAUTHORIZED, "The headset has not allowed this Mac yet: put it on and answer its question about USB debugging."),
        State::Several => (SEVERAL_HEADSETS, "There is more than one headset at this Mac: unplug all but one."),
        State::Unsupported => (UNSUPPORTED_HEADSET, "What is at the cable is no headset the streaming app runs on."),
    };
    Some(Failure::new(code, why))
}

/// Refuses while a game is shown on the headset, whose app is not to change.
fn not_worn(places: &Places) -> Result<(), Failure> {
    match running(places) {
        true => Err(Failure::new(GAME_RUNNING, "A game is shown on the headset: quit it first.")),
        false => Ok(()),
    }
}

/// adb, and the one headset that lets this Mac in.
async fn with_headset(places: &Places) -> Result<(Adb, Headset), Failure> {
    let adb = Adb::open(places).await?.ok_or_else(not_installed)?;
    let headset = adb.headset().await;
    match unusable(&headset) {
        None => Ok((adb, headset)),
        Some(failure) => {
            adb.close().await;
            Err(failure)
        }
    }
}

/// What the headset said to an app.
fn refused(said: &str) -> Failure {
    let code = match said {
        said if said.contains("INSUFFICIENT_STORAGE") || said.contains("not enough space") => NO_SPACE,
        said if said.contains("device") && said.contains("not found") || said.contains("no devices") => NO_HEADSET,
        said if said.contains("unauthorized") => UNAUTHORIZED,
        said if said.contains("INSTALL_") || said.contains("DELETE_") || said.contains("Failure") => REFUSED_BY_HEADSET,
        _ => VR_FAILED,
    };
    let told = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("nothing");
    Failure::new(code, format!("The headset did not take it. It says: {told}"))
}

/// Looks whether a start in VR can be, before anything is started: what it
/// needs is there and whole, no other session runs, and the headset is there
/// with its app; over Wi-Fi, that one was paired: whether it is there shows
/// once the session asks.
pub async fn look(places: &Places, link: Link, stops: &mut Stops) -> Result<(), Failure> {
    stops.hold(true);
    let looked = tokio::select! {
        looked = ready(places, link) => looked,
        () = stops.asked() => {
            if let Ok(Some(adb)) = Adb::open(places).await {
                adb.close().await;
            }
            Err(given_up())
        }
    };
    if looked.is_ok() {
        stops.hold(false);
    }
    looked
}

/// Refuses when what was installed is not there as it was offered.
fn needed(places: &Places) -> Result<(), Failure> {
    let offers = packs::offers();
    for offer in [&offers.runtime, &offers.openvr] {
        if let Err(why) = offer.whole(places) {
            return Err(match offer.earlier(places) {
                Some(version) => Failure::new(VR_UPDATE_NEEDED, format!("What VR needs is there in another version ({version}) than this program uses: run vr install.")),
                None if offer.place(places).exists() => changed(why),
                None => not_installed(),
            });
        }
    }
    Ok(())
}

async fn ready(places: &Places, link: Link) -> Result<(), Failure> {
    needed(places)?;
    if running(places) {
        return Err(busy());
    }
    if link == Link::Wifi {
        return match wifi::paired(places).is_empty() {
            true => Err(Failure::new(NOT_PAIRED, "No headset is paired with this Mac: run vr wifi pair.")),
            false => Ok(()),
        };
    }
    let (adb, headset) = with_headset(places).await?;
    let app = adb.app(&headset).await;
    adb.close().await;
    match app {
        Ok(app) if app.installed => Ok(()),
        Ok(_) => Err(Failure::new(HEADSET_APP_MISSING, "The streaming app is not on the headset: run vr headset install.")),
        Err(said) => Err(refused(&said)),
    }
}

/// Refuses a game whose launch settings name an engine or a graphics backend
/// that shows nothing on a headset, or that a developer's own engine runs.
pub fn offered(library: &Path, game: Game<'_>, install: &Path) -> Result<(), Failure> {
    let settings = launch_settings::of(library, game, install, None).settings;
    if !launch_settings::offers_vr(&settings) {
        return Err(Failure::new(VR_UNAVAILABLE, "The game's launch settings name an engine or a graphics backend that shows nothing on a headset: VR needs the Linux engine with DXMT."));
    }
    if game_runtime::voile::is_development(&library.join(game_runtime::voile::ROOT), Engine::Linux) {
        return Err(Failure::new(VR_UNAVAILABLE, "A development runtime is in place, which may show nothing on a headset."));
    }
    Ok(())
}

/// Starts the session, waits for the headset, and has the one game this
/// process launches next shown there.
pub async fn begin(places: &Places, shown: Shown, stops: &mut Stops, out: &dyn Sink) -> Result<Session, Failure> {
    stops.hold(true);
    let offers = packs::offers();
    let (runtime, openvr) = (offers.runtime.place(places), offers.openvr.place(places));
    let session = Session::connect(places, shown, stops, out).await?;
    launch_settings::ask_vr(game_runtime::vr::Vr {
        session: session.folder().to_owned(),
        layer: openvr.join("bin/vrclient_x64.dll"),
        runtime: runtime.join("guest"),
    });
    Ok(session)
}
