//! Run on the event loop so a click or focus change cannot race a nudge.

use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct KeepAwake {
    /// Use only a position already sent to this Mac. The local cursor can
    /// also be over the toolbar or left over from an earlier session.
    next: Option<(Instant, u16, u16)>,
}

impl KeepAwake {
    pub fn pointer(&mut self, now: Instant, buttons: u8, x: u16, y: u16) {
        self.next = (buttons == 0).then_some((now + IDLE, x, y));
    }

    pub fn key(&mut self, now: Instant) {
        if let Some((due, ..)) = &mut self.next {
            *due = now + IDLE;
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next.map(|(due, ..)| due)
    }

    pub fn tick(&mut self, now: Instant, focused: bool, held: bool) -> Option<[(u16, u16); 2]> {
        if !focused {
            self.next = None;
            return None;
        }
        let (due, x, y) = self.next?;
        if now < due {
            return None;
        }
        self.next = Some((now + IDLE, x, y));
        let adjacent = if x > 0 { x - 1 } else { 1 };
        (!held).then_some([(adjacent, y), (x, y)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connecting_and_refocusing_need_a_fresh_pointer() {
        let t = Instant::now();
        let mut k = KeepAwake::default();
        k.key(t);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(t + IDLE, true, false), None);
        k.pointer(t + IDLE, 0, 20, 30);
        assert_eq!(k.tick(t + 2 * IDLE, false, false), None);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(t + 3 * IDLE, true, false), None);
    }

    #[test]
    fn nudge_stays_on_the_canvas_and_returns_after_idle() {
        let t = Instant::now();
        let mut k = KeepAwake::default();
        k.pointer(t, 0, 100, 50);
        k.key(t + IDLE / 2);
        assert_eq!(k.tick(t + IDLE, true, false), None);
        let due = t + IDLE + IDLE / 2;
        assert_eq!(k.tick(due, true, false), Some([(99, 50), (100, 50)]));
        assert_eq!(k.deadline(), Some(due + IDLE));
        k.pointer(due, 0, 0, 50);
        assert_eq!(k.tick(due + IDLE, true, false), Some([(1, 50), (0, 50)]));
    }

    #[test]
    fn no_nudge_during_a_drag_or_held_key() {
        let t = Instant::now();
        let mut k = KeepAwake::default();
        k.pointer(t, 1, 4, 5);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(t + IDLE, true, false), None);
        k.pointer(t + IDLE, 0, 6, 7);
        assert_eq!(k.tick(t + 2 * IDLE, true, true), None);
        assert_eq!(k.tick(t + 3 * IDLE, true, false), Some([(5, 7), (6, 7)]));
    }
}
