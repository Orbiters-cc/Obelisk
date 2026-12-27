//! `obelisk-cli`: Obelisk's engine without its window. Another program runs
//! it to sign in to Steam, install a Windows game, start it, learn when it
//! runs and when it ended, and stop it. Each command tells what happens as
//! JSON Lines on standard output; docs/CLI.md is the contract.
//!
//! It calls the same Rust the app's Swift calls, `obelisk-bridge`, in the
//! same order, and keeps a library, a Steam session and a cache of its own.
mod arguments;
mod credentials;
mod engine;
mod events;
mod failure;
mod follow;
mod places;
mod steam;
mod vr;

use arguments::Command;
use credentials::{CredentialStore, Keychain};
use events::{Event, Sink, Stdout};
use failure::{Failure, INTERNAL, SETTINGS_FAILED};
use places::Places;
use std::path::Path;

/// This program's version, which its releases are tagged with.
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    game_runtime::voile::require_engine_patch();
    let out = Stdout;
    let status = match run(&out) {
        Ok(()) => 0,
        Err(failure) => {
            out.emit(Event::from(&failure));
            failure.status()
        }
    };
    // The engine's own threads follow Game sessions for as long as they
    // last: the command is done, and the supervisor owns the game.
    std::process::exit(status);
}

fn run(out: &dyn Sink) -> Result<(), Failure> {
    let invocation = arguments::parse(std::env::args().skip(1))?;
    match invocation.command {
        Command::Help => {
            eprint!("{}", arguments::HELP);
            return Ok(());
        }
        Command::Version => {
            out.emit(Event::Version { version: VERSION });
            return Ok(());
        }
        _ => {}
    }
    let places = Places::of_process(invocation.library, invocation.helpers)?;
    // Nobody is there to answer a Keychain question: a session this program
    // may not read fails its command instead of waiting for one.
    let _quiet = security_framework::os::macos::keychain::SecKeychain::disable_user_interaction();
    let store = Keychain::of(&places.library);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Failure::new(INTERNAL, format!("No runtime could start: {error}.")))?;
    let done = runtime.block_on(dispatch(invocation.command, &places, &store, out));
    // What still works on a thread of its own for a start that was given up
    // is not waited for.
    runtime.shutdown_background();
    done
}

async fn dispatch(
    command: Command,
    places: &Places,
    store: &dyn CredentialStore,
    out: &dyn Sink,
) -> Result<(), Failure> {
    let steam = steam::Steam { places, store, out };
    match command {
        Command::Help | Command::Version => Ok(()),
        Command::Status => {
            out.emit(status(places, store));
            Ok(())
        }
        Command::Login(login) => steam.login(login).await,
        Command::Logout => steam.logout().await,
        Command::Installed => steam.installed(),
        Command::Install { app_id, language } => steam.install(app_id, language).await,
        Command::Play { app_id, steam_id, arguments, render_percent, saved_arguments, host, vr } => {
            steam.play(app_id, steam_id, arguments, render_percent, saved_arguments, host, vr).await
        }
        Command::Vr(command) => {
            if command == arguments::Vr::Remove {
                steam.idle().await?;
            }
            vr::run(command, places, out).await
        }
        Command::Running => steam.running().await,
        Command::Quit {
            app_id,
            force,
            wait,
            session,
        } => steam.quit(app_id, force, wait, session).await,
        Command::EngineRepair => engine::repair(Path::new(&places.locations().voile), places, None, out).await,
        Command::Prereleases(take) => prereleases(places, take).map(|event| out.emit(event)),
    }
}

/// `status`: what is in place, read without reaching Steam or changing
/// anything.
fn status(places: &Places, store: &dyn CredentialStore) -> Event {
    let (account, keychain) = match store.load() {
        Ok(saved) => (saved.map(|saved| saved.account()), "ok"),
        Err(_) => (None, "unavailable"),
    };
    let locations = places.locations();
    let root = Path::new(&locations.voile);
    let inspection = game_runtime::voile::inspect(root);
    Event::Status {
        version: VERSION,
        library: places.library.to_string_lossy().into_owned(),
        account,
        keychain,
        voile: events::Voile {
            prereleases: game_runtime::voile::takes_prereleases(root),
            keyboard_layout: inspection.keyboard.map(game_runtime::voile::engine_patch::Keyboard::name),
            engine_files: inspection.files.map(engine::files),
            installed: inspection.installed,
            repair_pending: inspection.repair_pending,
            supported: &game_runtime::voile::release().version,
            available_but_unsupported: game_runtime::voile::available_but_unsupported(root),
        },
        helpers: places.helpers(),
        play_options: arguments::play_options(inspection.host_features),
        play_options_after_repair: inspection.repair_pending.then_some(arguments::PLAY_OPTIONS),
    }
}

/// `settings prereleases`: whether Windows games run in Voile's
/// pre-releases too, as the app's beta releases setting chooses.
fn prereleases(places: &Places, take: bool) -> Result<Event, Failure> {
    places.open_library()?;
    let locations = places.locations();
    let voile = locations.voile.clone();
    if !obelisk_bridge::take_voile_prereleases(locations, take) {
        return Err(Failure::new(
            SETTINGS_FAILED,
            format!("The choice could not be kept in {voile}."),
        ));
    }
    Ok(Event::Settings {
        prereleases: game_runtime::voile::takes_prereleases(Path::new(&voile)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use credentials::{Memory, gordon};

    fn places(root: &Path) -> Places {
        Places {
            library: root.join("library"),
            helpers: root.join("SteamNative"),
            home: root.to_owned(),
        }
    }

    #[test]
    fn status_tells_the_account_without_its_session_and_what_is_in_place() {
        let root = tempfile::tempdir().unwrap();
        let places = places(root.path());
        let line = status(&places, &Memory::holding(gordon())).line();
        let told: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(told["event"], "status");
        assert_eq!(told["version"], VERSION);
        assert_eq!(told["account"]["steam_id"], "76561197960265729");
        assert_eq!(told["account"]["account_name"], "gordon");
        assert_eq!(told["keychain"], "ok");
        assert_eq!(told["voile"]["installed"], serde_json::Value::Null);
        assert_eq!(told["voile"]["prereleases"], false);
        assert_eq!(told["voile"]["keyboard_layout"], serde_json::Value::Null);
        assert_eq!(told["helpers"]["found"], false);
        let options = ["--steam-id", "--render-percent", "--no-saved-arguments"];
        assert_eq!(told["play_options"], serde_json::json!(options));
        assert_eq!(arguments::play_options(true), arguments::PLAY_OPTIONS);
        assert!(!line.contains("secret-refresh-token"));
        assert!(
            !places.library.exists(),
            "status makes nothing, not even the library"
        );

        let signed_out = status(&places, &Memory::default()).line();
        let told: serde_json::Value = serde_json::from_str(&signed_out).unwrap();
        assert_eq!(told["account"], serde_json::Value::Null);
    }

    #[test]
    fn status_separates_current_options_from_the_repaired_release() {
        let directory = tempfile::tempdir().unwrap();
        let places = places(directory.path());
        let root = places.library.join("Voile");
        let newer = root.join("v26.3.0-28.beta2");
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(newer.join("runtime.json"), r#"{"version":"v26.3.0-28.beta2"}"#).unwrap();
        let read = || serde_json::from_str::<serde_json::Value>(&status(&places, &Memory::default()).line()).unwrap();
        let before = read();
        assert_eq!(before["voile"]["repair_pending"], true);
        assert_eq!(before["play_options"], serde_json::json!(arguments::play_options(false)));
        assert_eq!(before["play_options_after_repair"], serde_json::json!(arguments::PLAY_OPTIONS));
        for name in ["engine/fexdarwin-run", "wine/bin/wine"] {
            let file = root.join("current/linux").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "dev").unwrap();
        }
        let developer = read();
        assert_eq!(developer["voile"]["repair_pending"], false);
        assert!(developer["play_options_after_repair"].is_null());
        assert_eq!(developer["play_options"], before["play_options"]);
    }

    #[test]
    fn status_tells_a_keychain_that_did_not_answer_apart_from_no_account() {
        let root = tempfile::tempdir().unwrap();
        let store = Memory::holding(gordon());
        store
            .broken
            .store(true, std::sync::atomic::Ordering::Release);
        let Event::Status {
            account, keychain, ..
        } = status(&places(root.path()), &store)
        else {
            panic!("status tells a status event");
        };
        assert_eq!(account, None);
        assert_eq!(keychain, "unavailable");
    }

    #[test]
    fn taking_prereleases_is_kept_in_the_library_and_shows_in_the_status() {
        let root = tempfile::tempdir().unwrap();
        let places = places(root.path());
        assert_eq!(
            prereleases(&places, true).unwrap(),
            Event::Settings { prereleases: true }
        );
        assert!(places.library.join("Voile/prereleases").is_file());
        let Event::Status { voile, .. } = status(&places, &Memory::default()) else {
            panic!("status tells a status event");
        };
        assert!(voile.prereleases);
        assert_eq!(
            prereleases(&places, false).unwrap(),
            Event::Settings { prereleases: false }
        );
        assert!(!places.library.join("Voile/prereleases").exists());
    }
}
