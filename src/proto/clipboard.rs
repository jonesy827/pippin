//! Apple's rich pasteboard extension.
//!
//! * 0x15 AutoPasteboard (mode 1) subscribes to change notifications, which
//!   arrive as 0x14 MiscStatus with cmd 2.
//! * 0x0b requests the host pasteboard; the host answers with 0x1f.
//! * 0x1f carries a zlib (sync-flush) archive of pasteboard items. It is used
//!   in both directions; inbound it may span several records, and only the
//!   first record carries the 16-byte header.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::wire::{Cursor, be32};

const HEADER_LEN: usize = 16;
const UTF8_TEXT: &str = "public.utf8-plain-text";
const PNG: &str = "public.png";
const TIFF: &str = "public.tiff";
/// A copied file. Only ever points at a path on the host: this protocol has no
/// way to move the bytes, so the best the client can do is say so.
const FILE_URL: &str = "public.file-url";
/// Refuse to inflate pasteboards beyond this size.
const MAX_INFLATED: u64 = 64 << 20;
/// Refuse to buffer more compressed pasteboard than this. The length field is
/// a u32, so without a cap a broken host could make us allocate gigabytes.
pub const MAX_PASTEBOARD: usize = 64 << 20;
/// A partially received pasteboard older than this is abandoned: a single lost
/// record would otherwise wedge the control channel forever.
const REASSEMBLY_TIMEOUT: Duration = Duration::from_secs(5);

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
/// A pasteboard is one logical message split across as many records as its
/// compressed size needs; only the first record carries the 16-byte header.
/// Both directions use the same shape, which is what lets the client send a
/// large pasteboard by splitting it the same way (see `Control::send_chunked`).
#[derive(Default)]
pub struct Reassembler {
    buf: Vec<u8>,
    expected: usize,
    started: Option<Instant>,
}

impl Reassembler {
    pub fn in_progress(&self) -> bool {
        !self.buf.is_empty()
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.expected = 0;
        self.started = None;
    }

    /// Feeds one record body. Returns the complete message once all of its
    /// compressed payload has arrived.
    pub fn feed(&mut self, msg: &[u8]) -> Option<Vec<u8>> {
        if self.in_progress() && self.started.is_some_and(|t| t.elapsed() > REASSEMBLY_TIMEOUT) {
            // Its remaining records never arrived (one may have been dropped
            // for a bad MAC). Holding on would make dispatch treat every later
            // control message as a continuation and stall the picture.
            tracing::warn!(
                "abandoning incomplete pasteboard after {} of {} bytes",
                self.buf.len(),
                self.expected
            );
            self.reset();
        }
        if self.buf.is_empty() {
            if msg.len() < HEADER_LEN || msg[0] != 0x1f {
                return None;
            }
            let compressed = be32(msg, 12) as usize;
            if compressed > MAX_PASTEBOARD {
                tracing::warn!("pasteboard too large ({compressed} compressed bytes, limit {MAX_PASTEBOARD}); dropped");
                return None;
            }
            self.expected = HEADER_LEN + compressed;
            self.started = Some(Instant::now());
        }
        self.buf.extend_from_slice(msg);
        if self.buf.len() >= self.expected {
            let mut full = std::mem::take(&mut self.buf);
            full.truncate(self.expected);
            self.reset();
            return Some(full);
        }
        None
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
    /// The host copied a file: its URL, which names a path on the host.
    /// There is no channel to move the bytes, so this is reported, not synced.
    File(String),
}

/// Decodes a complete 0x1f message. Text wins over images, since rich text
/// copies often carry a rendered picture alongside; both win over a file URL,
/// because a usable flavor beats an unusable path.
pub fn content_from_message(full: &[u8]) -> Option<Content> {
    if full.len() < HEADER_LEN {
        return None;
    }
    let compressed = &full[HEADER_LEN..];
    let mut raw = Vec::new();
    // A sync-flushed stream has no end marker; read until input runs out and
    // keep whatever inflated cleanly.
    let mut dec = flate2::read::ZlibDecoder::new(compressed).take(MAX_INFLATED);
    if let Err(e) = dec.read_to_end(&mut raw)
        && raw.is_empty() {
            tracing::warn!("clipboard inflate failed: {e}");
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
    if let Some(i) = items.iter().find(|i| i.uti == FILE_URL) {
        return Some(Content::File(String::from_utf8_lossy(&i.data).into_owned()));
    }
    tracing::debug!(
        utis = ?items.iter().map(|i| i.uti.as_str()).collect::<Vec<_>>(),
        "pasteboard has no text or image flavor"
    );
    None
}

/// Decodes a complete 0x1f message and returns its best text flavor.
#[cfg(test)]
pub fn text_from_message(full: &[u8]) -> Option<String> {
    match content_from_message(full)? {
        Content::Text(t) => Some(t),
        Content::Image { .. } | Content::File(_) => None,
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
    fn oversized_pasteboard_header_is_rejected() {
        let mut msg = vec![0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        msg.extend_from_slice(&u32::MAX.to_be_bytes());
        msg.extend_from_slice(&[0u8; 8]);
        let mut r = Reassembler::default();
        assert!(r.feed(&msg).is_none());
        // Nothing is buffered, so the next message is parsed normally.
        assert!(!r.in_progress());
        assert_eq!(r.expected, 0);
    }

    #[test]
    fn stalled_pasteboard_is_abandoned() {
        // Poorly compressible on purpose, so the message spans many records.
        let mut x: u32 = 0x1234_5678;
        let text: String = (0..4000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                char::from(b'!' + (x >> 24) as u8 % 90)
            })
            .collect();
        let msg = send_text(&text);
        assert!(msg.len() > 1400, "message must span several records");
        let mut r = Reassembler::default();
        assert!(r.feed(&msg[..700]).is_none());
        assert!(r.in_progress());
        // The rest of its records were lost; time passes.
        r.started = Some(Instant::now() - REASSEMBLY_TIMEOUT - Duration::from_secs(1));
        assert!(r.feed(&[0x00, 0, 0, 0]).is_none());
        assert!(!r.in_progress(), "stalled pasteboard must not swallow control messages");
        // A later, complete pasteboard still gets through.
        let full = r.feed(&msg).expect("complete");
        assert_eq!(text_from_message(&full).as_deref(), Some(text.as_str()));
    }

    /// The client sends a large pasteboard by splitting it into records of at
    /// most `MAX_MESSAGE`. The split must be exactly the shape this client
    /// reassembles, because that is the shape the host has to accept too.
    #[test]
    fn split_at_record_limit_reassembles() {
        // Incompressible on purpose: the point is a pasteboard whose *encoded*
        // size needs several records, not one that zlib squeezes into one.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let png: Vec<u8> = (0..200_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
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
    fn file_url_is_reported_not_synced() {
        let url = "file:///Users/example/Desktop/report.pdf";
        let msg = send_items(&[(FILE_URL, url.as_bytes())]);
        assert_eq!(content_from_message(&msg), Some(Content::File(url.into())));
        // An image flavor still wins, because it can actually be shown.
        let msg = send_items(&[(FILE_URL, url.as_bytes()), (PNG, b"\x89PNG")]);
        assert_eq!(content_from_message(&msg), Some(Content::Image { tiff: false, data: b"\x89PNG".to_vec() }));
    }
}
