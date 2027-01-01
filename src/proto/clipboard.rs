//! Apple's rich pasteboard extension.
//!
//! * 0x15 AutoPasteboard (mode 1) subscribes to change notifications, which
//!   arrive as 0x14 MiscStatus with cmd 2.
//! * 0x0b requests the host pasteboard; the host answers with 0x1f.
//! * 0x1f carries a zlib (sync-flush) archive of pasteboard items. It is used
//!   in both directions; inbound it may span several records, and only the
//!   first record carries the 16-byte header.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::wire::{Cursor, be32};

const HEADER_LEN: usize = 16;
const UTF8_TEXT: &str = "public.utf8-plain-text";
const PNG: &str = "public.png";
const TIFF: &str = "public.tiff";
/// Bound both the compressed payload and the inflated archive on receive.
const MAX_RECEIVE: usize = 64 << 20;

pub fn enable_auto_pasteboard() -> Vec<u8> {
    vec![0x15, 0, 0, 1, 0, 0, 0, 0]
}

pub fn request_pasteboard() -> Vec<u8> {
    vec![0x0b, 0, 0, 0, 0, 0, 0, 0]
}

/// Builds an outbound 0x1f carrying `text` as `public.utf8-plain-text`.
pub fn send_text(text: &str) -> Vec<u8> {
    send_items(&[(UTF8_TEXT, text.as_bytes())])
}

/// Builds an outbound 0x1f carrying a PNG image as `public.png`.
pub fn send_png(png: &[u8]) -> Vec<u8> {
    send_items(&[(PNG, png)])
}

fn send_items(items: &[(&str, &[u8])]) -> Vec<u8> {
    let size: usize = items.iter().map(|(u, d)| u.len() + d.len() + 16).sum();
    let mut inner = Vec::with_capacity(size + 4);
    inner.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for (uti, data) in items {
        inner.extend_from_slice(&(uti.len() as u32).to_be_bytes());
        inner.extend_from_slice(uti.as_bytes());
        inner.extend_from_slice(&0u32.to_be_bytes()); // reserved
        inner.extend_from_slice(&0u32.to_be_bytes()); // alias count
        inner.extend_from_slice(&(data.len() as u32).to_be_bytes());
        inner.extend_from_slice(data);
    }

    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(&inner).expect("in-memory zlib");
    z.flush().expect("in-memory zlib"); // sync flush, like the host
    let compressed = z.get_ref().clone();

    let mut msg = Vec::with_capacity(HEADER_LEN + compressed.len());
    msg.extend_from_slice(&[0x1f, 0, 0, 0, 0, 0, 0, 0]);
    msg.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    msg.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    msg.extend_from_slice(&compressed);
    msg
}

/// Stitches multi-record 0x1f messages back together.
///
/// Continuations have no type tag. Even when discarding a pasteboard we must
/// consume its declared payload before dispatch can look for another message.
#[derive(Default)]
pub struct Reassembler {
    buf: Vec<u8>,
    /// Payload bytes still to consume. An empty buffer with bytes remaining
    /// means we are skipping, without allocating space for the payload.
    remaining: usize,
}

impl Reassembler {
    pub fn in_progress(&self) -> bool {
        self.remaining != 0 || !self.buf.is_empty()
    }

    /// Feed one record body, including any part of the header it carries.
    pub fn feed(&mut self, mut msg: &[u8]) -> Option<Vec<u8>> {
        if self.remaining == 0 {
            if self.buf.is_empty() && msg.first() != Some(&0x1f) {
                return None;
            }
            let n = msg.len().min(HEADER_LEN - self.buf.len());
            self.buf.extend_from_slice(&msg[..n]);
            if self.buf.len() < HEADER_LEN {
                return None;
            }
            msg = &msg[n..];
            self.remaining = be32(&self.buf, 12) as usize;
            if self.remaining > MAX_RECEIVE || be32(&self.buf, 8) as usize > MAX_RECEIVE {
                tracing::warn!("skipping oversized pasteboard (limit {MAX_RECEIVE} bytes)");
                self.buf.clear();
            }
        }
        let n = msg.len().min(self.remaining);
        self.remaining -= n;
        if self.buf.is_empty() {
            return None;
        }
        self.buf.extend_from_slice(&msg[..n]);
        (self.remaining == 0).then(|| std::mem::take(&mut self.buf))
    }
}

struct Item {
    uti: String,
    data: Vec<u8>,
}

fn parse_items(raw: &[u8]) -> Option<Vec<Item>> {
    let mut c = Cursor::new(raw);
    if c.remaining() < 4 {
        return Some(Vec::new());
    }
    let count = c.u32()?;
    let mut items = Vec::new();
    for _ in 0..count {
        let n = c.u32()? as usize;
        let uti = String::from_utf8_lossy(c.take(n)?).into_owned();
        c.u32()?; // reserved
        let aliases = c.u32()?;
        for _ in 0..aliases {
            let n = c.u32()? as usize;
            c.skip(n)?;
            let n = c.u32()? as usize;
            c.skip(n)?;
        }
        let n = c.u32()? as usize;
        let data = c.take(n)?.to_vec();
        items.push(Item { uti, data });
    }
    Some(items)
}

fn decode_utf16(data: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = data
        .as_chunks::<2>().0.iter()
        .map(|b| if big_endian { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) })
        .collect();
    String::from_utf16_lossy(&units)
}

/// The most useful flavor of a host pasteboard.
#[derive(Debug, PartialEq)]
pub enum Content {
    Text(String),
    /// Encoded image bytes, still in the host's format.
    Image { tiff: bool, data: Vec<u8> },
}

/// Decodes a complete 0x1f message. Text wins over images, since rich text
/// copies often carry a rendered picture alongside.
pub fn content_from_message(full: &[u8]) -> Option<Content> {
    if full.len() < HEADER_LEN {
        return None;
    }
    let compressed = &full[HEADER_LEN..];
    let mut raw = Vec::new();
    // A sync-flushed stream has no end marker; read until input runs out and
    // keep whatever inflated cleanly.
    let mut dec = flate2::read::ZlibDecoder::new(compressed).take(MAX_RECEIVE as u64 + 1);
    if dec.read_to_end(&mut raw).is_err() && raw.is_empty() {
        tracing::warn!("clipboard inflate failed");
        return None;
    }
    if raw.len() > MAX_RECEIVE {
        tracing::warn!("inflated pasteboard exceeds {MAX_RECEIVE} bytes");
        return None;
    }
    let mut items = parse_items(&raw)?;
    if let Some(text) = text_from_items(&items) {
        return Some(Content::Text(text));
    }
    for (uti, tiff) in [(PNG, false), (TIFF, true)] {
        if let Some(i) = items.iter().position(|i| i.uti == uti) {
            return Some(Content::Image { tiff, data: items.swap_remove(i).data });
        }
    }
    tracing::debug!("pasteboard has no text or image flavor");
    None
}

/// Decodes a complete 0x1f message and returns its best text flavor.
#[cfg(test)]
pub fn text_from_message(full: &[u8]) -> Option<String> {
    match content_from_message(full)? {
        Content::Text(t) => Some(t),
        Content::Image { .. } => None,
    }
}

fn text_from_items(items: &[Item]) -> Option<String> {
    if let Some(it) = items.iter().find(|i| i.uti == UTF8_TEXT) {
        return Some(String::from_utf8_lossy(&it.data).into_owned());
    }
    if let Some(it) = items.iter().find(|i| i.uti.starts_with("public.") && i.uti.contains("text")) {
        if it.uti.contains("utf16") {
            return Some(decode_utf16(&it.data, it.uti.contains("external")));
        }
        return Some(String::from_utf8_lossy(&it.data).into_owned());
    }
    if let Some(it) = items.iter().find(|i| i.uti == "com.apple.traditional-mac-plain-text") {
        return Some(it.data.iter().map(|&b| b as char).collect());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_reassembler() {
        let text = "héllo, wörld\n".repeat(400);
        let msg = send_text(&text);
        let mut r = Reassembler::default();
        let mut out = None;
        for chunk in msg.chunks(700) {
            assert!(out.is_none());
            out = r.feed(chunk);
        }
        let full = out.expect("complete");
        assert!(!r.in_progress());
        assert_eq!(text_from_message(&full).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn png_round_trip() {
        let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
        let got = content_from_message(&send_png(&png));
        assert_eq!(got, Some(Content::Image { tiff: false, data: png }));
    }

    #[test]
    fn text_beats_image() {
        let msg = send_items(&[(TIFF, b"II*\0"), (UTF8_TEXT, b"hi")]);
        assert_eq!(content_from_message(&msg), Some(Content::Text("hi".into())));
        let msg = send_items(&[(TIFF, b"II*\0"), ("com.example.other", b"x")]);
        assert_eq!(content_from_message(&msg), Some(Content::Image { tiff: true, data: b"II*\0".to_vec() }));
    }

    #[test]
    fn empty_pasteboard() {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.flush().unwrap();
        let mut msg = vec![0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        msg.extend_from_slice(&(z.get_ref().len() as u32).to_be_bytes());
        msg.extend_from_slice(z.get_ref());
        assert_eq!(text_from_message(&msg), None);
    }

    #[test]
    fn oversized_pasteboard_is_drained_without_buffering() {
        let mut msg = vec![0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        msg.extend_from_slice(&u32::MAX.to_be_bytes());
        msg.extend_from_slice(&[0u8; 8]);
        let mut r = Reassembler::default();
        assert!(r.feed(&msg).is_none());
        assert!(r.in_progress());
        assert!(r.buf.is_empty());
        // Even a continuation that looks like a complete paste isn't a new message.
        assert!(r.feed(&send_text("still payload")).is_none());
        assert!(r.in_progress());
        assert!(r.buf.is_empty());
    }

    #[test]
    fn discarding_ends_at_the_declared_length() {
        let mut msg = send_text("too large to inflate");
        msg[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut r = Reassembler::default();
        assert!(r.feed(&msg[..HEADER_LEN + 2]).is_none());
        assert!(r.buf.is_empty());
        assert!(r.feed(&msg[HEADER_LEN + 2..msg.len() - 1]).is_none());
        assert!(r.in_progress());
        assert!(r.feed(&msg[msg.len() - 1..]).is_none());
        assert!(!r.in_progress());
        let next = send_text("next");
        assert_eq!(r.feed(&next), Some(next));
    }

    #[test]
    fn a_short_first_record_keeps_its_continuations() {
        let msg = send_text("across a header boundary");
        for split in 1..msg.len() {
            let mut r = Reassembler::default();
            assert!(r.feed(&msg[..split]).is_none());
            assert!(r.in_progress());
            assert_eq!(r.feed(&msg[split..]).as_deref(), Some(msg.as_slice()));
            assert!(!r.in_progress());
        }
    }

    /// The client sends a large pasteboard by splitting it into records of at
    /// most `MAX_MESSAGE`. The split must be exactly the shape this client
    /// reassembles, because that is the shape the host has to accept too.
    #[test]
    fn split_at_record_limit_reassembles() {
        // Incompressible on purpose: the point is a pasteboard whose *encoded*
        // size needs several records, not one that zlib squeezes into one.
        use rand::{RngCore, SeedableRng};
        let mut png = vec![0; 200_000];
        rand::rngs::StdRng::seed_from_u64(42).fill_bytes(&mut png);
        let msg = send_png(&png);
        assert!(msg.len() > crate::proto::record::MAX_MESSAGE, "must need several records");
        let mut r = Reassembler::default();
        let mut out = None;
        let mut n = 0;
        for chunk in msg.chunks(crate::proto::record::MAX_MESSAGE) {
            n += 1;
            assert!(out.is_none(), "completed before the last record");
            out = r.feed(chunk);
        }
        assert!(n >= 2);
        let full = out.expect("complete after the last record");
        assert_eq!(content_from_message(&full), Some(Content::Image { tiff: false, data: png }));
    }

    #[test]
    fn unsupported_flavors_are_ignored() {
        let other = ("com.example.other", b"opaque".as_slice());
        assert_eq!(content_from_message(&send_items(&[other])), None);
        let msg = send_items(&[other, (PNG, b"\x89PNG")]);
        assert_eq!(content_from_message(&msg), Some(Content::Image { tiff: false, data: b"\x89PNG".to_vec() }));
    }
}
