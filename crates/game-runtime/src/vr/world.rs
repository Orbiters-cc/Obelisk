//! Obelisk's own small VR world, started as any storefront's Windows game is:
//! laid in a folder as an installation of a DRM-free game, readied, handed to
//! a supervisor. It shows whether the headset, the cable and the engine work
//! before any account or real game takes part.
use crate::{
    Locations,
    gog::{Configuration, Gog},
    launch_settings,
    launch_shell::{self, NoCredential, SignIn},
    profile,
    runtimes::Runtimes,
    sessions::{BoxFuture, Failure, Sessions, Supervised, failed},
    supervisor, wine,
};
use obelisk_core::Platform;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Its folder's name, which its prefix is named after, and its title.
const NAME: &str = "Obelisk VR Test";
/// No storefront's: GOG's own have ten digits.
const PRODUCT: &str = "1";
const PROGRAM: &str = "vrgame.exe";

/// Where it is laid, among what VR keeps in the library.
fn install(locations: &Locations) -> PathBuf {
    locations.library.join("VR/world").join(NAME)
}

/// Lays the files of `source`, a flat folder, as an installation that shows
/// the world for `seconds`.
fn lay(install: &Path, source: &Path, seconds: u32) -> io::Result<()> {
    if install.exists() {
        fs::remove_dir_all(install)?;
    }
    fs::create_dir_all(install)?;
    for file in fs::read_dir(source)? {
        let file = file?;
        fs::copy(file.path(), install.join(file.file_name()))?;
    }
    let task = serde_json::json!({"playTasks": [{
        "type": "FileTask", "isPrimary": true, "path": PROGRAM,
        "arguments": format!("unity=1 overlay=1 seconds={seconds}"),
    }]});
    fs::write(install.join(format!("goggame-{PRODUCT}.info")), task.to_string())?;
    let receipt = serde_json::json!({
        "productId": PRODUCT, "userId": PRODUCT, "directory": install, "platform": "windows",
        "totalBytes": 0, "buildId": PRODUCT, "versionName": PRODUCT, "language": "en-US",
    });
    fs::write(install.join(obelisk_core::install::RECEIPT_FILE), receipt.to_string())
}

/// Nobody signs in for it.
struct Nobody;
impl SignIn<Gog> for Nobody {
    fn credential(&self) -> BoxFuture<'_, Result<(String, NoCredential), Failure>> {
        Box::pin(async { Ok((PRODUCT.to_owned(), NoCredential {})) })
    }
}

/// The Game sessions a start shows on, and the start itself, which has to be
/// awaited and is over when the world is.
pub type Launch = (Arc<Sessions<Gog>>, BoxFuture<'static, Result<(), Failure>>);

/// Readies the world of `source` for the headset of the session that
/// `launch_settings::ask_vr` named.
pub async fn launch(locations: &Locations, source: &Path, seconds: u32) -> Result<Launch, Failure> {
    let install = install(locations);
    lay(&install, source, seconds).map_err(failed)?;
    let (records, helper) = (locations.gog_sessions.clone(), locations.helper.clone());
    let recover = move || {
        Ok(supervisor::Client::<Gog>::recover(&records, &helper)
            .map_err(|error| error.to_string())?
            .map(|client| Arc::new(client) as Arc<dyn Supervised<Gog>>))
    };
    let sessions = Arc::new(Sessions::new(Box::new(recover), Runtimes::new(locations)));
    let mut state = sessions.state();
    while state.recovering {
        state = sessions.changed(state.revision).await;
    }
    let admission = sessions.admit(PRODUCT.to_owned(), PRODUCT.to_owned()).ok_or_else(|| failed(crate::gog::Error::Busy))?;
    let game = profile::Game::Gog { product_id: PRODUCT };
    let settings = launch_settings::of_the_vr_world(launch_settings::of(&locations.library, game, &install, None));
    let windows = wine::Installation::new(locations, game, &install, settings).map_err(failed)?;
    let locations = locations.clone();
    let playing = Box::pin(async move {
        let configuration = |prefix| Configuration {
            home: locations.home.clone(),
            install: install.clone(),
            session_directory: locations.gog_sessions.clone(),
            helper: locations.helper.clone(),
            product_id: PRODUCT.to_owned(),
            platform: Platform::Windows,
            title: NAME.to_owned(),
            prefix,
        };
        launch_shell::hand_off(admission, Some(windows), &locations, configuration, Nobody).await
    });
    Ok((sessions, playing))
}

/// Takes the world away, with its prefix.
pub(super) fn remove(locations: &Locations) -> io::Result<()> {
    let install = install(locations);
    if let Some(removed) = wine::remove(locations, &install) {
        removed.map_err(io::Error::other)?;
    }
    match fs::remove_dir_all(install.parent().unwrap_or(&install)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
