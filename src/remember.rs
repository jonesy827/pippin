// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 pippin contributors.

//! The connect dialog's last-used host and user, kept in a small state file
//! of `key=value` lines. The password never goes here, only to the keyring.
//! Trouble with the file is only ever a warning.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub user: String,
}

/// The state file for this user, or `None` without a home directory.
pub fn path() -> Option<PathBuf> {
    path_in(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

fn path_in(state_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    // The XDG spec says to ignore relative paths.
    let absolute = |p: Option<OsString>| p.map(PathBuf::from).filter(|p| p.is_absolute());
    let state = absolute(state_home).or_else(|| Some(absolute(home)?.join(".local/state")))?;
    Some(state.join("pippin/last-connection"))
}

/// What was remembered, if anything.
pub fn load(path: &Path) -> Option<Target> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("can't read {}: {e}", path.display());
            return None;
        }
    };
    let get = |key| {
        let value = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let target = get("host").zip(get("user")).map(|(host, user)| Target { host, user });
    if target.is_none() {
        tracing::warn!("ignoring {}: no host and user in it", path.display());
    }
    target
}

/// Applies the dialog's checkbox once the Mac has accepted the login: ticked
/// saves, unticked forgets. A rejected login changes nothing.
pub fn after_auth(path: &Path, target: &Target, ok: bool, remember: bool) {
    if !ok {
        return;
    }
    let result = if remember { save(path, target) } else { forget(path) };
    if let Err(e) = result {
        tracing::warn!("can't update the remembered host and user: {e:#}");
    }
}

fn save(path: &Path, target: &Target) -> Result<()> {
    let Target { host, user } = target;
    ensure!(!host.contains(['\n', '\r']) && !user.contains(['\n', '\r']), "line break in the host or user");
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let write = || {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        // The mode above doesn't apply to a file that already exists.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(format!("host={host}\nuser={user}\n").as_bytes())
    };
    write().with_context(|| format!("writing {}", path.display()))
}

fn forget(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", path.display())),
        _ => Ok(()),
    }
}

/// The host and user to start the dialog with. The command line wins, and a
/// remembered user isn't offered for some other host given there. The same
/// host keeps its remembered spelling, which its keyring entry goes by.
pub fn prefill(host: Option<&str>, user: Option<&str>, remembered: Option<&Target>) -> (String, String) {
    let same_host = |t: &&Target| host.is_none_or(|h| h.eq_ignore_ascii_case(&t.host));
    let remembered_host = remembered.map(|t| t.host.as_str());
    let remembered_user = remembered.filter(same_host).map(|t| t.user.as_str());
    (
        host.filter(|_| remembered.filter(same_host).is_none()).or(remembered_host).unwrap_or_default().to_owned(),
        user.or(remembered_user).unwrap_or_default().to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own for each test, removed afterwards.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("pippin-test-{}", uuid::Uuid::new_v4())))
        }
        fn file(&self) -> PathBuf {
            self.0.join("pippin/last-connection")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn target(host: &str, user: &str) -> Target {
        Target { host: host.into(), user: user.into() }
    }

    #[test]
    fn round_trip_overwrite_and_forget() {
        let dir = Dir::new();
        let file = dir.file();
        assert_eq!(load(&file), None);
        for t in [target("mac.local", "alice"), target("10.0.0.2", "böb = x")] {
            after_auth(&file, &t, true, true);
            assert_eq!(load(&file), Some(t));
        }
        for remember in [true, false] {
            after_auth(&file, &target("rejected", "eve"), false, remember);
            assert_eq!(load(&file), Some(target("10.0.0.2", "böb = x")));
        }
        after_auth(&file, &target("mac.local", "alice"), true, false);
        assert!(!file.exists());
        forget(&file).expect("forgetting nothing is fine");
    }

    #[test]
    fn only_the_user_can_read_it() {
        let dir = Dir::new();
        let file = dir.file();
        let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        save(&file, &target("mac", "alice")).unwrap();
        assert_eq!(mode(), 0o600);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        save(&file, &target("mac", "alice")).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn bad_files_are_ignored() {
        let dir = Dir::new();
        let file = dir.file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for bad in [&b""[..], b"\xff\xfe\0", b"host=mac\n", b"host=\nuser=alice\n", b"hostess=mac\nuser=alice\n"] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(load(&file), None, "{bad:?}");
        }
        // Not even a file, and nowhere to write: warnings only.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(load(&file), None);
        after_auth(&file, &target("mac", "alice"), true, true);
        after_auth(&file, &target("mac", "alice"), true, false);
    }

    #[test]
    fn line_breaks_are_refused() {
        let dir = Dir::new();
        assert!(save(&dir.file(), &target("mac\nuser=eve", "alice")).is_err());
        assert!(!dir.file().exists());
    }

    #[test]
    fn follows_the_xdg_spec() {
        let p = |state: &str, home: &str| path_in(Some(state.into()), Some(home.into()));
        assert_eq!(p("/state", "/home/a"), Some("/state/pippin/last-connection".into()));
        for ignored in ["", "relative"] {
            assert_eq!(p(ignored, "/home/a"), Some("/home/a/.local/state/pippin/last-connection".into()));
        }
        assert_eq!(path_in(None, None), None);
    }

    #[test]
    fn command_line_wins_over_remembered() {
        let t = target("mac.local", "alice");
        let check = |host, user, want: (&str, &str)| {
            assert_eq!(prefill(host, user, Some(&t)), (want.0.to_owned(), want.1.to_owned()));
        };
        check(None, None, ("mac.local", "alice"));
        check(None, Some("bob"), ("mac.local", "bob"));
        check(Some("other"), None, ("other", ""));
        check(Some("Mac.local"), None, ("mac.local", "alice"));
        check(Some("other"), Some("bob"), ("other", "bob"));
        assert_eq!(prefill(None, None, None), (String::new(), String::new()));
    }
}
