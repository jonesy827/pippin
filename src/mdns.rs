// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 pippin contributors.

//! Fallback for `.local` names when the system resolver can't do mDNS.
//!
//! Most desktops resolve `.local` through glibc's nss-mdns, which talks to
//! Avahi over `/run/avahi-daemon/socket`. A Flatpak sandbox has neither the
//! module nor the socket, so `my-mac.local` fails there. Avahi answers the
//! same question over the system D-Bus, which the sandbox can reach.

use std::net::Ipv4Addr;

use anyhow::{Context, Result};

/// `AVAHI_IF_UNSPEC`: any network interface.
const IF_UNSPEC: i32 = -1;
/// `AVAHI_PROTO_INET`: IPv4, both for the query and the wanted address.
const PROTO_INET: i32 = 0;

/// Whether `host` is a multicast DNS name, such as `my-mac.local`.
pub fn is_local_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let n = host.len();
    n > ".local".len() && host.get(n - ".local".len()..).is_some_and(|s| s.eq_ignore_ascii_case(".local"))
}

/// Resolves `host` to an IPv4 address through Avahi's D-Bus API.
pub fn resolve_ipv4(host: &str) -> Result<Ipv4Addr> {
    let bus = zbus::blocking::Connection::system().context("connecting to the system bus")?;
    let reply = bus
        .call_method(
            Some("org.freedesktop.Avahi"),
            "/",
            Some("org.freedesktop.Avahi.Server"),
            "ResolveHostName",
            &(IF_UNSPEC, PROTO_INET, host, PROTO_INET, 0u32),
        )
        .context("asking Avahi")?;
    let (_interface, _protocol, _name, _aprotocol, address, _flags): (i32, i32, String, i32, String, u32) =
        reply.body().deserialize().context("reading Avahi's answer")?;
    address.parse().with_context(|| format!("Avahi answered {address:?}"))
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

    /// Needs Avahi and a `.local` host on the network, named in
    /// PIPPIN_TEST_MDNS_HOST.
    #[test]
    #[ignore]
    fn resolves_through_avahi() {
        let host = std::env::var("PIPPIN_TEST_MDNS_HOST").expect("PIPPIN_TEST_MDNS_HOST is set");
        let ip = resolve_ipv4(&host).unwrap();
        println!("{host} -> {ip}");
    }
}
