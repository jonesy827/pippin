// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 pippin contributors.

//! Password resolution and storage in the desktop keyring (Secret Service).
//! Keyring trouble is only ever a warning; the prompt is always the fallback.

use std::io::BufRead;

use anyhow::{Context, Result, bail};

const SERVICE: &str = "pippin";

/// Where the password came from, which decides what happens after auth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `--password` or `PIPPIN_PASSWORD`.
    Explicit,
    Stdin,
    Keyring,
    Prompt,
    /// Typed into the connect dialog; its checkbox is the save decision.
    Dialog,
}

/// How to get the missing connection details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Host, user and password are all known.
    Direct,
    /// Ask for the password on the terminal.
    Terminal,
    /// Show the connect dialog.
    Dialog,
    /// Something is missing and there is no way to ask.
    Missing,
}

/// Picks how to proceed. The dialog is for launches without a terminal
/// (e.g. from a .desktop file) or when asked for with `--dialog`.
pub fn choose(force_dialog: bool, have_target: bool, have_password: bool, tty: bool) -> Mode {
    match () {
        _ if force_dialog => Mode::Dialog,
        _ if have_target && have_password => Mode::Direct,
        _ if !tty => Mode::Dialog,
        _ if have_target => Mode::Terminal,
        _ => Mode::Missing,
    }
}

/// A password store keyed by account, `user@host:port`.
pub trait Store: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, password: &str) -> Result<()>;
    /// Returns whether an entry existed.
    fn delete(&self, account: &str) -> Result<bool>;
}

/// The system keyring via the `keyring` crate.
pub struct Keyring;

impl Keyring {
    fn entry(account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, account).context("opening keyring entry")
    }
}

impl Store for Keyring {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match Self::entry(account)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e).context("reading keyring"),
        }
    }

    fn set(&self, account: &str, password: &str) -> Result<()> {
        Self::entry(account)?.set_password(password).context("writing keyring")
    }

    fn delete(&self, account: &str) -> Result<bool> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(e).context("deleting keyring entry"),
        }
    }
}

pub fn account(user: &str, host: &str, port: u16) -> String {
    format!("{user}@{host}:{port}")
}

/// Reads one line, dropping the trailing newline (and CR).
pub fn read_line(input: &mut dyn BufRead) -> Result<String> {
    let mut line = String::new();
    if input.read_line(&mut line).context("reading password from stdin")? == 0 {
        bail!("no password on stdin");
    }
    let trimmed = line.strip_suffix('\n').unwrap_or(&line);
    Ok(trimmed.strip_suffix('\r').unwrap_or(trimmed).to_owned())
}

/// Looks for a password without asking: explicit, then stdin, then keyring.
pub fn lookup(
    explicit: Option<String>,
    stdin: Option<&mut dyn BufRead>,
    store: &dyn Store,
    account: &str,
) -> Result<Option<(String, Source)>> {
    if let Some(p) = explicit {
        return Ok(Some((p, Source::Explicit)));
    }
    if let Some(input) = stdin {
        return Ok(Some((read_line(input)?, Source::Stdin)));
    }
    match store.get(account) {
        Ok(Some(p)) => return Ok(Some((p, Source::Keyring))),
        Ok(None) => {}
        Err(e) => tracing::warn!("keyring unavailable: {e:#}"),
    }
    Ok(None)
}

/// The password for a dialog submission: what was typed, or with the field
/// left empty, the stored one (`stored` is only asked then).
pub fn dialog_password(typed: String, stored: impl FnOnce() -> Option<String>) -> Option<(String, Source)> {
    if !typed.is_empty() {
        return Some((typed, Source::Dialog));
    }
    stored().map(|p| (p, Source::Keyring))
}

/// Picks the password: explicit, then stdin, then keyring, then the prompt.
#[cfg(test)]
pub fn resolve(
    explicit: Option<String>,
    stdin: Option<&mut dyn BufRead>,
    store: &dyn Store,
    account: &str,
    prompt: impl FnOnce() -> Result<String>,
) -> Result<(String, Source)> {
    match lookup(explicit, stdin, store, account)? {
        Some(found) => Ok(found),
        None => Ok((prompt()?, Source::Prompt)),
    }
}

/// Saving is opt-in: always with `save` (`--save-password`, or the dialog's
/// checkbox), otherwise only a terminal-prompted password the user agrees to
/// keep. A dialog password is never asked about on the terminal.
pub fn should_save(source: Source, save: bool, interactive: bool) -> bool {
    match source {
        Source::Keyring => false,
        _ if save => true,
        Source::Prompt => interactive,
        Source::Dialog => false,
        _ => false,
    }
}

/// Whether the keyring answers at all; without one there is no point
/// offering to save a password.
pub fn available(store: &dyn Store, account: &str) -> bool {
    match store.get(account) {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!("keyring unavailable, not offering to save: {e:#}");
            false
        }
    }
}

/// Asks on the terminal whether to keep the password; defaults to no.
pub fn confirm_save(input: &mut dyn BufRead) -> bool {
    eprint!("Save password to keyring? [y/N] ");
    let mut line = String::new();
    input.read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes" | "Yes")
}

/// Saves a working password if wanted, and drops a stored one the host
/// rejected so the next run prompts instead of failing again. `confirm` is
/// only asked when `save` wasn't given.
pub fn after_auth(
    store: &dyn Store,
    account: &str,
    password: &str,
    source: Source,
    ok: bool,
    save: bool,
    confirm: impl FnOnce() -> bool,
) {
    let result = match (ok, source) {
        (true, _) if should_save(source, save, true) && (save || confirm()) => {
            store.set(account, password).map(|()| {
                tracing::info!("saved password for {account} to keyring");
            })
        }
        (false, Source::Keyring) => store.delete(account).map(|_| {
            tracing::warn!("stored password for {account} was rejected; removed it from keyring");
        }),
        _ => Ok(()),
    };
    if let Err(e) = result {
        tracing::warn!("keyring unavailable: {e:#}");
    }
}

/// `after_auth` for the connect dialog, whose checkbox also forgets: ticked
/// saves, unticked drops whatever is stored for the account, and `None` leaves
/// it alone. A rejected password is dropped however it got there: it may have
/// been typed and saved earlier in this same session.
pub fn after_dialog_auth(
    store: &dyn Store,
    account: &str,
    password: &str,
    source: Source,
    ok: bool,
    remember: Option<bool>,
) {
    if !ok && source != Source::Keyring && !matches!(store.get(account), Ok(Some(p)) if p == password) {
        return;
    }
    if !ok {
        return after_auth(store, account, password, Source::Keyring, ok, false, || false);
    }
    if remember != Some(false) {
        return after_auth(store, account, password, source, ok, remember == Some(true), || false);
    }
    match store.delete(account) {
        Ok(true) => tracing::info!("removed password for {account} from keyring"),
        Ok(false) => {}
        Err(e) => tracing::warn!("keyring unavailable: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Mem {
        map: Mutex<HashMap<String, String>>,
        broken: bool,
    }

    impl Store for Mem {
        fn get(&self, a: &str) -> Result<Option<String>> {
            if self.broken {
                bail!("no dbus");
            }
            Ok(self.map.lock().get(a).cloned())
        }
        fn set(&self, a: &str, p: &str) -> Result<()> {
            if self.broken {
                bail!("no dbus");
            }
            self.map.lock().insert(a.into(), p.into());
            Ok(())
        }
        fn delete(&self, a: &str) -> Result<bool> {
            if self.broken {
                bail!("no dbus");
            }
            Ok(self.map.lock().remove(a).is_some())
        }
    }

    const ACC: &str = "alice@mac:5900";

    fn stored(p: &str) -> Mem {
        let m = Mem::default();
        m.set(ACC, p).unwrap();
        m
    }

    #[test]
    fn available_only_when_the_keyring_answers() {
        assert!(available(&Mem::default(), ACC));
        assert!(available(&stored("pw"), ACC));
        assert!(!available(&Mem { broken: true, ..Default::default() }, ACC));
    }

    fn no_prompt() -> Result<String> {
        panic!("prompted")
    }

    #[test]
    fn explicit_wins() {
        let m = stored("kr");
        let mut input: &[u8] = b"in\n";
        let r = resolve(Some("x".into()), Some(&mut input), &m, ACC, no_prompt).unwrap();
        assert_eq!(r, ("x".into(), Source::Explicit));
    }

    #[test]
    fn stdin_before_keyring() {
        let m = stored("kr");
        let mut input: &[u8] = b"p w\r\nnext\n";
        let r = resolve(None, Some(&mut input), &m, ACC, no_prompt).unwrap();
        assert_eq!(r, ("p w".into(), Source::Stdin));
    }

    #[test]
    fn stdin_without_newline_and_empty() {
        let mut input: &[u8] = b"pw";
        assert_eq!(read_line(&mut input).unwrap(), "pw");
        let mut input: &[u8] = b"";
        assert!(read_line(&mut input).is_err());
    }

    #[test]
    fn keyring_then_prompt() {
        let m = stored("kr");
        assert_eq!(resolve(None, None, &m, ACC, no_prompt).unwrap(), ("kr".into(), Source::Keyring));
        let m = Mem::default();
        let r = resolve(None, None, &m, ACC, || Ok("typed".into())).unwrap();
        assert_eq!(r, ("typed".into(), Source::Prompt));
    }

    #[test]
    fn broken_keyring_falls_back() {
        let m = Mem { broken: true, ..Default::default() };
        let r = resolve(None, None, &m, ACC, || Ok("typed".into())).unwrap();
        assert_eq!(r.1, Source::Prompt);
        after_auth(&m, ACC, "typed", Source::Prompt, true, true, no_confirm);
    }

    fn no_confirm() -> bool {
        panic!("asked to confirm")
    }

    #[test]
    fn save_is_opt_in() {
        let m = Mem::default();
        after_auth(&m, ACC, "bad", Source::Prompt, false, true, no_confirm);
        after_auth(&m, ACC, "env", Source::Explicit, true, false, no_confirm);
        after_auth(&m, ACC, "pipe", Source::Stdin, true, false, no_confirm);
        after_auth(&m, ACC, "declined", Source::Prompt, true, false, || false);
        assert!(m.get(ACC).unwrap().is_none());
        after_auth(&m, ACC, "typed", Source::Prompt, true, false, || true);
        assert_eq!(m.get(ACC).unwrap().as_deref(), Some("typed"));
        for (src, p) in [(Source::Stdin, "pipe"), (Source::Explicit, "env"), (Source::Prompt, "flag")] {
            after_auth(&m, ACC, p, src, true, true, no_confirm);
            assert_eq!(m.get(ACC).unwrap().as_deref(), Some(p));
        }
    }

    #[test]
    fn never_asks_for_keyring_or_non_tty() {
        assert!(!should_save(Source::Keyring, true, true));
        assert!(!should_save(Source::Prompt, false, false));
        assert!(should_save(Source::Prompt, false, true));
        assert!(!should_save(Source::Stdin, false, true));
    }

    #[test]
    fn confirm_defaults_to_no() {
        for (answer, want) in [(&b"\n"[..], false), (b"n\n", false), (b"", false), (b"y\n", true), (b"yes\n", true)] {
            let mut input = answer;
            assert_eq!(confirm_save(&mut input), want);
        }
    }

    #[test]
    fn when_to_show_the_dialog() {
        // (force, target, password, tty)
        assert_eq!(choose(true, true, true, true), Mode::Dialog);
        assert_eq!(choose(false, true, true, false), Mode::Direct, "keyring hit skips the dialog");
        assert_eq!(choose(false, true, false, false), Mode::Dialog);
        assert_eq!(choose(false, false, false, false), Mode::Dialog);
        assert_eq!(choose(false, true, false, true), Mode::Terminal);
        assert_eq!(choose(false, false, false, true), Mode::Missing);
    }

    #[test]
    fn lookup_does_not_prompt() {
        assert_eq!(lookup(None, None, &Mem::default(), ACC).unwrap(), None);
        assert_eq!(lookup(None, None, &stored("kr"), ACC).unwrap(), Some(("kr".into(), Source::Keyring)));
    }

    #[test]
    fn dialog_checkbox_decides_and_never_asks() {
        let m = Mem::default();
        assert!(!should_save(Source::Dialog, false, true));
        after_auth(&m, ACC, "unticked", Source::Dialog, true, false, no_confirm);
        after_auth(&m, ACC, "wrong", Source::Dialog, false, true, no_confirm);
        assert!(m.get(ACC).unwrap().is_none());
        after_auth(&m, ACC, "ticked", Source::Dialog, true, true, no_confirm);
        assert_eq!(m.get(ACC).unwrap().as_deref(), Some("ticked"));
    }

    #[test]
    fn dialog_saves_or_forgets_once_accepted() {
        let after = |m: &Mem, p: &str, src, ok, remember| {
            after_dialog_auth(m, ACC, p, src, ok, remember);
            m.get(ACC).unwrap()
        };
        let kept = Some("old".to_owned());
        // Rejected: nothing changes, whatever the checkbox says.
        for remember in [None, Some(false), Some(true)] {
            assert_eq!(after(&stored("old"), "new", Source::Dialog, false, remember), kept);
        }
        // Except that a stored password the Mac rejected is dropped.
        assert_eq!(after(&stored("old"), "old", Source::Keyring, false, Some(true)), None);
        // However it got there: typed, saved, and then changed on the Mac.
        assert_eq!(after(&stored("old"), "old", Source::Dialog, false, Some(true)), None);
        // Accepted and ticked: saved, or left alone if it came from there.
        assert_eq!(after(&stored("old"), "new", Source::Dialog, true, Some(true)), Some("new".into()));
        assert_eq!(after(&stored("old"), "old", Source::Keyring, true, Some(true)), kept);
        // Accepted and unticked: forgotten, typed or not, for this account only.
        for source in [Source::Dialog, Source::Keyring] {
            let m = stored("old");
            m.set("bob@mac:5900", "bobs").unwrap();
            assert_eq!(after(&m, "old", source, true, Some(false)), None);
            assert_eq!(m.get("bob@mac:5900").unwrap().as_deref(), Some("bobs"));
        }
        // No checkbox, no decision.
        assert_eq!(after(&stored("old"), "new", Source::Dialog, true, None), kept);
        // A keyring that went away is only a warning.
        let broken = Mem { broken: true, ..Default::default() };
        after_dialog_auth(&broken, ACC, "pw", Source::Dialog, true, Some(false));
    }

    #[test]
    fn empty_dialog_password_uses_keyring() {
        let none = || -> Option<String> { panic!("looked up") };
        assert_eq!(dialog_password("typed".into(), none), Some(("typed".into(), Source::Dialog)));
        assert_eq!(dialog_password(String::new(), || Some("kr".into())), Some(("kr".into(), Source::Keyring)));
        assert_eq!(dialog_password(String::new(), || None), None);
    }

    #[test]
    fn rejected_keyring_password_is_removed() {
        let m = stored("old");
        after_auth(&m, ACC, "old", Source::Keyring, true, true, no_confirm);
        assert!(m.get(ACC).unwrap().is_some());
        after_auth(&m, ACC, "old", Source::Keyring, false, true, no_confirm);
        assert!(m.get(ACC).unwrap().is_none());
    }
}
