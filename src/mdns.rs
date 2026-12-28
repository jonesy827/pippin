// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 pippin contributors.

//! Multicast DNS through Avahi's D-Bus API: finding Macs for the connect
//! dialog, and a fallback for `.local` names when the system resolver can't
//! do mDNS.
//!
//! Most desktops resolve `.local` through glibc's nss-mdns, which talks to
//! Avahi over `/run/avahi-daemon/socket`. A Flatpak sandbox has neither the
//! module nor the socket, so `my-mac.local` fails there. Avahi answers the
//! same question over the system D-Bus, which the sandbox can reach.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use parking_lot::Mutex;

/// `AVAHI_IF_UNSPEC`: any network interface.
const IF_UNSPEC: i32 = -1;
/// `AVAHI_PROTO_INET`: IPv4, both for the query and the wanted address.
const PROTO_INET: i32 = 0;
/// `AVAHI_LOOKUP_RESULT_LOCAL`: published by this machine.
const RESULT_LOCAL: u32 = 8;
/// How long to wait for an answer over D-Bus, which has no limit of its own.
/// Avahi gives up on a lookup after 5 seconds, so only a hung one takes longer.
const ANSWER_TIME: Duration = Duration::from_secs(6);

/// Runs `f`, or fails once `limit` has passed.
async fn within<T, E: Into<anyhow::Error>>(limit: Duration, f: impl Future<Output = Result<T, E>>) -> Result<T> {
    match select(std::pin::pin!(f), async_io::Timer::after(limit)).await {
        Either::Left((r, _)) => r.map_err(Into::into),
        Either::Right(_) => bail!("no answer within {limit:?}"),
    }
}

/// Whether `host` is a multicast DNS name, such as `my-mac.local`.
pub fn is_local_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let n = host.len();
    n > ".local".len() && host.get(n - ".local".len()..).is_some_and(|s| s.eq_ignore_ascii_case(".local"))
}

/// Resolves `host` to an IPv4 address through Avahi's D-Bus API.
pub fn resolve_ipv4(host: &str) -> Result<Ipv4Addr> {
    let ask = async {
        let bus = zbus::Connection::system().await.context("connecting to the system bus")?;
        bus.call_method(
            Some("org.freedesktop.Avahi"),
            "/",
            Some("org.freedesktop.Avahi.Server"),
            "ResolveHostName",
            &(IF_UNSPEC, PROTO_INET, host, PROTO_INET, 0u32),
        )
        .await
        .context("asking Avahi")
    };
    let reply = async_io::block_on(within(ANSWER_TIME, ask))?;
    let (_interface, _protocol, _name, _aprotocol, address, _flags): (i32, i32, String, i32, String, u32) =
        reply.body().deserialize().context("reading Avahi's answer")?;
    address.parse().with_context(|| format!("Avahi answered {address:?}"))
}

/// The service a Mac's Screen Sharing advertises.
const SCREEN_SHARING: &str = "_rfb._tcp";
/// How often the browser checks whether it should stop.
const POLL: Duration = Duration::from_millis(250);
/// When to stop saying "searching" if Avahi never says it's done.
const SEARCH_TIME: Duration = Duration::from_secs(3);

/// A Mac offering Screen Sharing on the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mac {
    /// The computer's name, e.g. "Alice's MacBook Pro".
    pub name: String,
    /// Its host name, e.g. `Alices-MacBook-Pro.local`.
    pub host: String,
    pub address: Ipv4Addr,
}

impl Mac {
    /// What to connect to: the host name, which survives a new address.
    pub fn target(&self) -> String {
        if self.host.is_empty() { self.address.to_string() } else { self.host.clone() }
    }
}

/// What a [`Browser`] has found so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// By name, one entry per Mac.
    pub macs: Vec<Mac>,
    /// The first answers are in; later ones arrive as Macs come and go.
    pub settled: bool,
    /// Why browsing isn't possible, e.g. without Avahi.
    pub error: Option<String>,
}

/// Looks for Macs with Screen Sharing on, in the background, until stopped.
pub struct Browser {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    found: Mutex<Found>,
    stop: AtomicBool,
    /// Called after `found` changes; cleared on stop.
    on_change: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut Found)) {
        {
            let mut found = self.found.lock();
            let before = found.clone();
            f(&mut found);
            if *found == before {
                return;
            }
        }
        // Held while calling, so stop() can't return during a call.
        if let Some(on_change) = &*self.on_change.lock() {
            on_change();
        }
    }
}

impl Browser {
    pub fn start() -> Self {
        let shared = Arc::<Shared>::default();
        let s = shared.clone();
        let spawned = std::thread::Builder::new().name("mdns-browse".into()).spawn(move || {
            if let Err(e) = async_io::block_on(browse(&s)) {
                tracing::debug!("browsing for Macs: {e:#}");
                // The outermost context says it for people; the rest is detail.
                s.update(|f| {
                    f.error = Some(e.to_string());
                    f.settled = true;
                });
            }
        });
        if let Err(e) = spawned {
            *shared.found.lock() = Found { error: Some(e.to_string()), settled: true, ..Default::default() };
        }
        Self { shared }
    }

    pub fn found(&self) -> Found {
        self.shared.found.lock().clone()
    }

    /// Calls `f` from the browsing thread whenever something changes.
    pub fn on_change(&self, f: impl Fn() + Send + 'static) {
        *self.shared.on_change.lock() = Some(Box::new(f));
    }

    /// Stops browsing. Once this returns, the change callback isn't called
    /// again, and has been dropped.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.on_change.lock().take();
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn browse(s: &Shared) -> Result<()> {
    const AVAHI: &str = "org.freedesktop.Avahi";
    let bus = within(ANSWER_TIME, zbus::Connection::system()).await.context("No system bus")?;
    // Listen before the browser exists: it may signal before its path is
    // known here. Those signals wait in the stream.
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(AVAHI)?
        .interface("org.freedesktop.Avahi.ServiceBrowser")?
        .build();
    let mut signals = within(ANSWER_TIME, zbus::MessageStream::for_match_rule(rule, &bus, None)).await?;
    let args = (IF_UNSPEC, PROTO_INET, SCREEN_SHARING, "", 0u32);
    let call = bus.call_method(Some(AVAHI), "/", Some("org.freedesktop.Avahi.Server"), "ServiceBrowserNew", &args);
    let reply = within(ANSWER_TIME, call).await.context("Avahi isn't available")?;
    let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
    // Each Mac once per network interface it's seen on.
    let mut seen = BTreeMap::<(i32, String), Mac>::new();
    let give_up = Instant::now() + SEARCH_TIME;
    // Avahi drops the browser when this connection closes.
    while !s.stop.load(Ordering::Relaxed) {
        let msg = match select(signals.next(), async_io::Timer::after(POLL)).await {
            Either::Left((Some(msg), _)) => msg?,
            Either::Left((None, _)) => bail!("The system bus closed"),
            Either::Right(_) => {
                if Instant::now() >= give_up {
                    s.update(|f| f.settled = true);
                }
                continue;
            }
        };
        let header = msg.header();
        if header.path().is_none_or(|p| p.as_str() != path.as_str()) {
            continue;
        }
        let item = || -> Result<(i32, String, String, String, u32)> {
            let (interface, _protocol, name, kind, domain, flags): (i32, i32, String, String, String, u32) =
                msg.body().deserialize()?;
            Ok((interface, name, kind, domain, flags))
        };
        match header.member().map(|m| m.as_str()) {
            // This machine's own VNC server, say, is no Mac to connect to.
            Some("ItemNew") if item()?.4 & RESULT_LOCAL != 0 => continue,
            Some("ItemNew") => {
                let (interface, name, kind, domain, _) = item()?;
                match resolve(&bus, interface, &name, &kind, &domain).await {
                    Ok(mac) => {
                        seen.insert((interface, name), mac);
                    }
                    // E.g. gone again already; it may come back.
                    Err(e) => tracing::debug!("resolving {name:?}: {e:#}"),
                }
            }
            Some("ItemRemove") => {
                let (interface, name, ..) = item()?;
                seen.remove(&(interface, name));
            }
            Some("AllForNow") => s.update(|f| f.settled = true),
            Some("Failure") => {
                let (error,): (String,) = msg.body().deserialize()?;
                bail!("Avahi failed: {error}");
            }
            _ => continue,
        }
        let mut macs: Vec<Mac> = seen.values().cloned().collect();
        macs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.name.cmp(&b.name)));
        macs.dedup_by(|a, b| a.name == b.name);
        s.update(|f| f.macs = macs);
    }
    Ok(())
}

async fn resolve(bus: &zbus::Connection, interface: i32, name: &str, kind: &str, domain: &str) -> Result<Mac> {
    let args = (interface, PROTO_INET, name, kind, domain, PROTO_INET, 0u32);
    let call = bus.call_method(
        Some("org.freedesktop.Avahi"),
        "/",
        Some("org.freedesktop.Avahi.Server"),
        "ResolveService",
        &args,
    );
    let reply = within(ANSWER_TIME, call).await?;
    #[allow(clippy::type_complexity)]
    let (_, _, name, _, _, host, _, address, _port, _txt, _flags): (
        i32,
        i32,
        String,
        String,
        String,
        String,
        i32,
        String,
        u16,
        Vec<Vec<u8>>,
        u32,
    ) = reply.body().deserialize()?;
    let address = address.parse().with_context(|| format!("Avahi answered {address:?}"))?;
    Ok(Mac { name, host: host.trim_end_matches('.').to_owned(), address })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_local_names() {
        for name in ["my-mac.local", "My-Mac.LOCAL", "my-mac.local.", "a.b.local"] {
            assert!(is_local_name(name), "{name}");
        }
        for name in ["local", ".local", "local.", "my-mac.localdomain", "my-mac.example.com", "10.0.0.2", "mac"] {
            assert!(!is_local_name(name), "{name}");
        }
    }

    #[test]
    fn waiting_for_an_answer_ends() {
        let limit = Duration::from_millis(20);
        let never = std::future::pending::<Result<()>>();
        let e = async_io::block_on(within(limit, never)).unwrap_err();
        assert_eq!(e.to_string(), "no answer within 20ms");
        let answer = async { anyhow::Ok(1) };
        assert_eq!(async_io::block_on(within(limit, answer)).unwrap(), 1);
    }

    /// Needs Avahi and a `.local` host on the network, named in
    /// PIPPIN_TEST_MDNS_HOST.
    #[test]
    #[ignore]
    fn resolves_through_avahi() {
        let host = std::env::var("PIPPIN_TEST_MDNS_HOST").expect("PIPPIN_TEST_MDNS_HOST is set");
        let ip = resolve_ipv4(&host).unwrap();
        println!("{host} -> {ip}");
    }

    /// Needs Avahi. Lists the Macs it finds on the network; services this
    /// machine publishes are left out.
    #[test]
    #[ignore]
    fn browses_for_macs() {
        let browser = Browser::start();
        let (tx, rx) = std::sync::mpsc::channel();
        browser.on_change(move || {
            let _ = tx.send(());
        });
        let deadline = Instant::now() + SEARCH_TIME + Duration::from_secs(1);
        while !browser.found().settled {
            let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            assert!(Instant::now() < deadline, "never settled");
        }
        let found = browser.found();
        assert_eq!(found.error, None);
        for mac in &found.macs {
            println!("{} -> {} ({})", mac.name, mac.host, mac.address);
        }
    }
}
