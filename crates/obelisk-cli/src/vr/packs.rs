//! What VR needs besides this program, each a download of its own that only
//! `vr install` fetches: Obelisk's VR runtime, the OpenVR layer (GPL-3.0),
//! Google's platform-tools; and the app the headset gets. What each must be,
//! to the byte, is built into this program (`vr/offers.json`), so nothing a
//! server says is taken on trust.
use crate::{arguments::Link, failure::{DAMAGED_DOWNLOAD, Failure, NETWORK}, places::Places};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::Duration,
};

/// Everything of VR in a library.
pub const FOLDER: &str = "VR";
/// For trials: an address that every download is fetched from instead, by its
/// file name. What it gives is checked all the same.
const SOURCE: &str = "OBELISK_VR_SOURCE";
/// Google's team, which signs `adb`.
const GOOGLE: &str = r#"anchor apple generic and certificate leaf[subject.OU] = "EQHXZ8M8AV""#;
const ADB: &str = "adb";

#[derive(Debug, Deserialize)]
pub struct Offers {
    pub runtime: Offer,
    pub openvr: Offer,
    pub tools: Offer,
    /// The headset's app: an apk, which is never unpacked.
    pub app: Offer,
}

#[derive(Debug, Deserialize)]
pub struct Offer {
    /// The folder it is kept in, among those of VR.
    pub name: String,
    pub version: String,
    pub address: String,
    pub size: u64,
    pub sha256: String,
    /// The digest of the `manifest.json` it holds, which names its files.
    #[serde(default)]
    manifest: Option<String>,
    /// Its files, for one that holds no manifest.
    #[serde(default)]
    files: BTreeMap<String, File>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct File {
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Manifest {
    files: BTreeMap<String, File>,
}

pub fn offers() -> &'static Offers {
    static OFFERS: LazyLock<Offers> =
        LazyLock::new(|| serde_json::from_str(include_str!("../../vr/offers.json")).expect("the offers are built in"));
    &OFFERS
}

impl Offers {
    /// What `vr install` puts on this Mac: the tools only reach through the cable.
    fn packs(&self, link: Link) -> Vec<&Offer> {
        match link {
            Link::Cable => vec![&self.runtime, &self.openvr, &self.tools],
            Link::Wifi => vec![&self.runtime, &self.openvr],
        }
    }
}

fn damaged(what: impl Into<String>) -> Failure {
    Failure::new(DAMAGED_DOWNLOAD, what)
}

impl Offer {
    fn all(&self, places: &Places) -> PathBuf {
        places.vr().join(&self.name)
    }

    /// Where this version lies once installed.
    pub fn place(&self, places: &Places) -> PathBuf {
        self.all(places).join(&self.version)
    }

    /// Another version of it is there.
    pub fn earlier(&self, places: &Places) -> Option<String> {
        versions(&self.all(places)).find(|version| *version != self.version)
    }

    /// The files it is made of, as what lies in `folder` says, whose own word
    /// for it is checked.
    fn listed(&self, folder: &Path) -> Result<BTreeMap<String, File>, String> {
        let Some(expected) = &self.manifest else {
            return Ok(self.files.clone());
        };
        let bytes = fs::read(folder.join("manifest.json")).map_err(|error| format!("manifest.json: {error}"))?;
        if format!("{:x}", Sha256::digest(&bytes)) != *expected {
            return Err("manifest.json is another than was offered".into());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let own = File { size: bytes.len() as u64, sha256: expected.clone() };
        Ok(manifest.files.into_iter().chain([("manifest.json".to_owned(), own)]).collect())
    }

    /// What it takes on the disk, once it is whole.
    pub fn taken(&self, places: &Places) -> u64 {
        self.listed(&self.place(places)).map_or(0, |files| files.values().map(|file| file.size).sum())
    }

    /// Whether `folder` holds exactly the files that were offered, exactly as
    /// they were made.
    fn check(&self, folder: &Path) -> Result<(), String> {
        let files = self.listed(folder)?;
        let mut there = Vec::new();
        everything(folder, folder, &mut there).map_err(|error| error.to_string())?;
        if let Some(other) = there.iter().find(|name| !files.contains_key(*name)) {
            return Err(format!("{other} does not belong there"));
        }
        for (name, file) in &files {
            let path = folder.join(name);
            let whole = there.contains(name) && path.symlink_metadata().is_ok_and(|there| there.is_file());
            if !whole || game_runtime::sha(&path).ok().as_ref() != Some(&file.sha256) {
                return Err(format!("{name} is missing or has changed"));
            }
        }
        Ok(())
    }

    /// `place`, once what lies there is known to be what was offered: asked
    /// before each start and by `vr status` (its files are few and small).
    pub fn whole(&self, places: &Places) -> Result<PathBuf, String> {
        let folder = self.place(places);
        self.check(&folder).map(|()| folder).map_err(|why| format!("{} {}: {why}", self.name, self.version))
    }

    /// Downloads it into `folder`, telling how much has come.
    async fn download(&self, folder: &Path, mut told: impl FnMut(u64)) -> Result<PathBuf, Failure> {
        let name = self.address.rsplit('/').next().unwrap_or_default();
        let source = std::env::var(SOURCE).ok().filter(|source| !source.is_empty());
        let address = source.as_ref().map_or_else(|| self.address.clone(), |source| format!("{}/{name}", source.trim_end_matches('/')));
        let lost = |error: reqwest::Error| Failure::new(NETWORK, format!("{} could not be downloaded: {}", self.name, error.without_url()));
        let client = reqwest::Client::builder()
            .https_only(source.is_none())
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(lost)?;
        let mut response = client.get(address).send().await.and_then(reqwest::Response::error_for_status).map_err(lost)?;
        let path = folder.join(name);
        let mut file = fs::File::create(&path)?;
        let (mut digest, mut size) = (Sha256::new(), 0);
        while let Some(bytes) = response.chunk().await.map_err(lost)? {
            size += bytes.len() as u64;
            if size > self.size {
                break;
            }
            digest.update(&bytes);
            file.write_all(&bytes)?;
            told(size);
        }
        if size != self.size || format!("{:x}", digest.finalize()) != self.sha256 {
            return Err(damaged(format!("What was downloaded for {} is not what was expected: nothing of it is used.", self.name)));
        }
        Ok(path)
    }

    /// Lays what the checked `archive` holds in `folder`.
    fn unpack(&self, archive: &Path, folder: &Path) -> std::io::Result<bool> {
        fs::create_dir_all(folder)?;
        let quiet = |command: &mut Command| {
            command.env_clear().env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|status| status.success())
        };
        if self.manifest.is_none() {
            // Only the files that are named: without its folder.
            return quiet(Command::new("/usr/bin/unzip").arg("-qqj").arg(archive).args(self.files.keys().map(|name| format!("*/{name}"))).arg("-d").arg(folder));
        }
        let tar = archive.with_extension("");
        let mut from = ruzstd::decoding::StreamingDecoder::new(std::io::BufReader::new(fs::File::open(archive)?)).map_err(std::io::Error::other)?;
        std::io::copy(&mut from.by_ref(), &mut fs::File::create(&tar)?)?;
        quiet(Command::new("/usr/bin/tar").args(["-x", "--strip-components", "1", "-f"]).arg(tar).arg("-C").arg(folder))
    }

    /// Downloads it, checks it, and puts it in its place whole; the versions
    /// before it go. A stop on the way leaves only what the next one clears.
    async fn install(&self, places: &Places, told: impl FnMut(u64)) -> Result<(), Failure> {
        let unfinished = tempfile::Builder::new().prefix(UNFINISHED).tempdir_in(places.vr())?;
        let archive = self.download(unfinished.path(), told).await?;
        let folder = unfinished.path().join("whole");
        let damaged = |why: String| damaged(format!("What was downloaded for {} cannot be used: {why}.", self.name));
        if !self.unpack(&archive, &folder)? {
            return Err(damaged("it does not unpack".into()));
        }
        self.check(&folder).map_err(damaged)?;
        if self.files.contains_key(ADB) && !signed_by_google(&folder.join(ADB)) {
            return Err(damaged("adb is not signed by Google".into()));
        }
        fs::create_dir_all(self.all(places))?;
        let place = self.place(places);
        if place.exists() {
            fs::remove_dir_all(&place)?;
        }
        fs::rename(&folder, &place)?;
        for version in versions(&self.all(places)).filter(|version| *version != self.version) {
            fs::remove_dir_all(self.all(places).join(version))?;
        }
        Ok(())
    }

    /// Fetches the headset's app into a folder of its own, gone with what is
    /// returned.
    pub async fn fetch(&self, places: &Places, told: impl FnMut(u64)) -> Result<(tempfile::TempDir, PathBuf), Failure> {
        let folder = tempfile::Builder::new().prefix(UNFINISHED).tempdir_in(places.vr())?;
        let path = self.download(folder.path(), told).await?;
        Ok((folder, path))
    }
}

/// What a download or an unpacking under way starts with.
const UNFINISHED: &str = ".new-";

/// What `vr install` would download now: what is not there, or not whole.
pub fn lacking(places: &Places, link: Link) -> Vec<&'static Offer> {
    offers().packs(link).into_iter().filter(|offer| offer.whole(places).is_err()).collect()
}

/// Installs what lacks, or has changed, telling the bytes that have come of
/// all. The caller holds the library's VR alone.
pub async fn install(places: &Places, link: Link, mut told: impl FnMut(u64, u64)) -> Result<(), Failure> {
    for entry in fs::read_dir(places.vr())?.flatten() {
        if entry.file_name().to_string_lossy().starts_with(UNFINISHED) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let lacking = lacking(places, link);
    let total = lacking.iter().map(|offer| offer.size).sum();
    let mut before = 0;
    told(0, total);
    for offer in lacking {
        offer.install(places, |done| told(before + done, total)).await?;
        before += offer.size;
        told(before, total);
    }
    Ok(())
}

fn versions(folder: &Path) -> impl Iterator<Item = String> + use<> {
    fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| entry.file_name().into_string().ok()).filter(|name| !name.starts_with('.'))
}

/// Every file and link under `folder`, by its path in `root`.
fn everything(root: &Path, folder: &Path, found: &mut Vec<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            everything(root, &entry.path(), found)?;
        } else {
            found.push(entry.path().strip_prefix(root).unwrap_or(&entry.path()).to_string_lossy().into_owned());
        }
    }
    Ok(())
}

fn signed_by_google(program: &Path) -> bool {
    Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(format!("-R={GOOGLE}"))
        .arg(program)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
