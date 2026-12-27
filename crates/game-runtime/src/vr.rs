//! What a VR start puts into the Linux engine's prefix of a game, and how it
//! goes away again. A Windows game asks Valve's `openvr_api.dll` for a
//! headset, which asks a `vrclient_x64.dll`: here OpenComposite's (GPL-3.0, a
//! file of its own that nothing of Obelisk links), which speaks OpenXR with
//! Obelisk's runtime `obelisk_vr.dll`, which reaches `vrhost` on the Mac's
//! side through the session's link file. Nothing of the game is changed, and
//! the prefix of a flat start holds none of it.
//!
//! All of it lies in one folder of the prefix, `C:\obelisk\openvr`, but for
//! one registry value (the OpenXR loader's active runtime) and the log that
//! OpenComposite writes in the user's folder. Its `installed.json`, written
//! before anything else is touched, keeps what was there before.
pub mod world;

use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// What a launch in VR needs besides its game: chosen by the program that
/// launches it, for that launch alone, and handed over whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vr {
    /// The session's private folder: `vr-link` lies in it when the launcher
    /// starts; the launcher puts `shared`, a link to the render server's
    /// textures, and its own pid, `launcher`, beside it.
    pub session: PathBuf,
    /// OpenComposite's `vrclient_x64.dll`.
    pub layer: PathBuf,
    /// The folder of `obelisk_vr.dll` and `obelisk_vr.json`.
    pub runtime: PathBuf,
}

/// Where the route lies in a prefix, and as a Windows program sees it.
const FOLDER: &str = "drive_c/obelisk/openvr";
const WINDOWS: &str = r"C:\obelisk\openvr";
/// What was there before, and what is ours.
const NOTE: &str = "installed.json";
/// The OpenXR loader's key in Wine's `system.reg`, and its value.
const KEY: &str = r"Software\\Khronos\\OpenXR\\1";
const VALUE: &str = "ActiveRuntime";
const RUNTIME: [&str; 2] = ["obelisk_vr.dll", "obelisk_vr.json"];
/// How `WINEDLLOVERRIDES` keeps Wine from a `vrclient_x64` of its own, which
/// leads to a Linux SteamVR.
pub(crate) const OVERRIDE: &str = "vrclient_x64=n";

/// What tells `openvr_api.dll` where the layer is: it reads these itself.
pub(crate) fn environment() -> [(&'static str, String); 3] {
    [
        ("VR_OVERRIDE", WINDOWS.to_owned()),
        ("VR_CONFIG_PATH", format!(r"{WINDOWS}\config")),
        ("VR_LOG_PATH", format!(r"{WINDOWS}\logs")),
    ]
}

/// What `installed.json` keeps.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Before {
    /// The registry value as `system.reg` wrote it.
    runtime: Option<String>,
    /// Its key was there, with or without the value.
    section: bool,
    /// The folders of the prefix that were not there, from its root.
    made: Vec<PathBuf>,
}

/// Whether the route is in `prefix`, whole or begun.
pub fn installed(prefix: &Path) -> bool {
    prefix.join(FOLDER).join(NOTE).is_file()
}

/// Every prefix of the Linux engine in `prefixes` that holds the route.
pub fn prefixes(prefixes: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(prefixes)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("prefix"))
        .filter(|prefix| installed(prefix))
        .collect();
    found.sort();
    found
}

/// Takes the route out of every prefix in `prefixes`, and the test world with
/// its own. No game of theirs runs.
pub fn remove_from(locations: &crate::Locations) -> io::Result<()> {
    for prefix in prefixes(&locations.wine_prefixes) {
        remove(&prefix)?;
    }
    world::remove(locations)
}

/// Puts the route into `prefix`, which nothing runs in; one that is there
/// goes first, so that what is kept is always what was there before any.
pub(crate) fn install(prefix: &Path, vr: &Vr) -> io::Result<()> {
    remove(prefix)?;
    let root = prefix.join(FOLDER);
    let registry = prefix.join("system.reg");
    let text = fs::read(&registry)?;
    let mut new = vec![Path::new(FOLDER).parent().expect("a folder of a folder").to_owned()];
    for user in fs::read_dir(prefix.join("drive_c/users"))?.flatten() {
        if user.file_type()?.is_dir() && user.file_name() != "Public" {
            new.push(Path::new("drive_c/users").join(user.file_name()).join("AppData/Local/OpenComposite"));
        }
    }
    new.sort();
    let section = section(&text, KEY);
    let before = Before {
        runtime: section.clone().and_then(|at| value(&text[at], VALUE)),
        section: section.is_some(),
        made: new.into_iter().filter(|folder| !prefix.join(folder).exists()).collect(),
    };
    for folder in ["bin", "config", "logs", "runtime"] {
        fs::create_dir_all(root.join(folder))?;
    }
    // Before anything outside the folder is touched: a stop halfway can be undone.
    obelisk_core::write_atomic(&root.join(NOTE), &serde_json::to_vec_pretty(&before)?)?;
    fs::copy(&vr.layer, root.join("bin/vrclient_x64.dll"))?;
    for file in RUNTIME {
        fs::copy(vr.runtime.join(file), root.join("runtime").join(file))?;
    }
    let runtime = format!(r"{WINDOWS}\runtime\obelisk_vr.json").replace('\\', r"\\");
    obelisk_core::write_atomic(&registry, &put(&text, KEY, VALUE, Some(&format!("\"{runtime}\"")), true))
}

/// Takes the route out of `prefix`, which nothing runs in. Returns whether
/// there was one.
pub fn remove(prefix: &Path) -> io::Result<bool> {
    let root = prefix.join(FOLDER);
    let before: Before = match fs::read(root.join(NOTE)) {
        Ok(note) => serde_json::from_slice(&note)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let registry = prefix.join("system.reg");
    let text = fs::read(&registry)?;
    let restored = put(&text, KEY, VALUE, before.runtime.as_deref(), before.section);
    if restored != text {
        obelisk_core::write_atomic(&registry, &restored)?;
    }
    for made in &before.made {
        if made.ends_with("OpenComposite") && prefix.join(made).is_dir() {
            fs::remove_dir_all(prefix.join(made))?;
        }
    }
    // The note goes last: what fails above is tried again.
    for entry in fs::read_dir(&root)?.flatten() {
        if entry.file_name() != NOTE {
            match entry.file_type()?.is_dir() {
                true => fs::remove_dir_all(entry.path())?,
                false => fs::remove_file(entry.path())?,
            }
        }
    }
    fs::remove_dir_all(&root)?;
    // Empty now, unless somebody else put something there.
    for made in &before.made {
        let _ = fs::remove_dir(prefix.join(made));
    }
    Ok(true)
}

/// The lines of `text`, each with its end, and where it starts.
fn lines(text: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut at = 0;
    text.split_inclusive(|byte| *byte == b'\n').map(move |line| {
        let start = at;
        at += line.len();
        (start, line)
    })
}

/// Where the section `key` lies in a registry file of Wine's, the blank lines
/// that end it included.
fn section(text: &[u8], key: &str) -> Option<std::ops::Range<usize>> {
    let title = format!("[{key}]").to_ascii_lowercase();
    let mut from = None;
    for (at, line) in lines(text).filter(|(_, line)| line.starts_with(b"[")) {
        match from {
            Some(from) => return Some(from..at),
            None if line.to_ascii_lowercase().starts_with(title.as_bytes()) => from = Some(at),
            None => {}
        }
    }
    from.map(|from| from..text.len())
}

/// Where the line of the value `name` lies in a section's `body`.
fn line_of(body: &[u8], name: &str) -> Option<std::ops::Range<usize>> {
    let start = format!("\"{name}\"=").to_ascii_lowercase();
    lines(body)
        .find(|(_, line)| line.to_ascii_lowercase().starts_with(start.as_bytes()))
        .map(|(at, line)| at..at + line.len())
}

/// The value `name` of a section's `body`, as the file writes it.
fn value(body: &[u8], name: &str) -> Option<String> {
    let line = &body[line_of(body, name)?];
    let written = &line[name.len() + 3..];
    Some(String::from_utf8_lossy(written).trim_end().to_owned())
}

/// `text` with the value `name` of the section `key` as `written`; without
/// it, and without the section too when it is not to `keep`, for none.
fn put(text: &[u8], key: &str, name: &str, written: Option<&str>, keep: bool) -> Vec<u8> {
    let line = written.map(|written| format!("\"{name}\"={written}\n")).unwrap_or_default();
    let trimmed = |text: &[u8]| text.trim_ascii_end().len();
    let Some(at) = section(text, key) else {
        if written.is_none() {
            return text.to_vec();
        }
        let mut whole = text[..trimmed(text)].to_vec();
        whole.extend_from_slice(format!("\n\n[{key}] 1\n{line}").as_bytes());
        return whole;
    };
    let (before, body, after) = (&text[..at.start], &text[at.clone()], &text[at.end..]);
    if written.is_none() && !keep {
        // The last section of the file went with the blank line before it.
        return match after.is_empty() {
            true => [&before[..trimmed(before)], b"\n"].concat(),
            false => [before, after].concat(),
        };
    }
    let body = match line_of(body, name) {
        Some(old) => [&body[..old.start], line.as_bytes(), &body[old.end..]].concat(),
        None => {
            // Before the blank lines that end the section.
            let end = trimmed(body);
            [&body[..end], b"\n", line.as_bytes(), body[end..].strip_prefix(b"\n").unwrap_or_default()].concat()
        }
    };
    [before, &body, after].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "WINE REGISTRY Version 2\n;; All keys relative to \\\\Machine\n\n#arch=win64\n\n[Software\\\\Classes] 17\n@=\"caf\u{e9}\"\n\n[Software\\\\Wow6432Node] 17\n#time=1d\n\"A\"=dword:00000001\n";

    fn prefix(registry: &[u8]) -> (tempfile::TempDir, Vr) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("a-linux/prefix");
        fs::create_dir_all(root.join("drive_c/users/user/AppData/Local")).unwrap();
        fs::create_dir_all(root.join("drive_c/users/Public")).unwrap();
        fs::write(root.join("system.reg"), registry).unwrap();
        for file in ["vrclient_x64.dll", "obelisk_vr.dll", "obelisk_vr.json"] {
            fs::write(folder.path().join(file), file).unwrap();
        }
        let vr = Vr {
            session: "/nowhere".into(),
            layer: folder.path().join("vrclient_x64.dll"),
            runtime: folder.path().to_owned(),
        };
        (folder, vr)
    }

    fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut folders = vec![root.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path.clone());
                    found.push((path, Vec::new()));
                } else {
                    found.push((path.clone(), fs::read(path).unwrap()));
                }
            }
        }
        found.sort();
        found
    }

    /// A registry with no such key, with the key alone, with another runtime
    /// in it, at the file's end and in its middle, and with bytes that are no
    /// UTF-8: each prefix is as it was, to the byte, after two VR starts.
    #[test]
    fn the_route_goes_and_leaves_the_prefix_to_the_byte_as_it_was() {
        let other = "\n[Software\\\\Khronos\\\\OpenXR\\\\1] 5\n#time=2\n\"Other\"=\"x\"\n";
        let theirs = format!("{other}\"ActiveRuntime\"=\"C:\\\\\\\\theirs.json\"\n");
        let after = "\n[Software\\\\Zed] 5\n\"B\"=\"y\"\n";
        let mut cases: Vec<Vec<u8>> = [String::new(), other.into(), theirs.clone(), format!("{other}{after}"), format!("{theirs}{after}")]
            .iter()
            .map(|more| format!("{REGISTRY}{more}").into_bytes())
            .collect();
        cases.push([REGISTRY.as_bytes(), b"\"L\"=\"\xe9\xff\"\n"].concat());
        for registry in cases {
            let (folder, vr) = prefix(&registry);
            let root = folder.path().join("a-linux/prefix");
            let before = tree(&root);
            assert!(!installed(&root) && prefixes(folder.path()).is_empty());
            install(&root, &vr).unwrap();
            install(&root, &vr).unwrap();
            assert_eq!(prefixes(folder.path()), std::slice::from_ref(&root));
            let text = fs::read(root.join("system.reg")).unwrap();
            let at = section(&text, KEY).unwrap();
            assert_eq!(value(&text[at], VALUE).as_deref(), Some(r#""C:\\obelisk\\openvr\\runtime\\obelisk_vr.json""#));
            // What OpenComposite writes while the game runs.
            fs::create_dir_all(root.join("drive_c/users/user/AppData/Local/OpenComposite/logs")).unwrap();
            assert!(remove(&root).unwrap());
            assert!(tree(&root) == before, "{}", String::from_utf8_lossy(&registry));
            assert!(!remove(&root).unwrap());
        }
    }
}
