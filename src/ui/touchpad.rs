//! Touchscreen as a trackpad. The window's cursor stays where it is and
//! finger movement nudges it, like a laptop trackpad:
//!
//! * one finger moves the pointer;
//! * a tap clicks, a second tap soon after double-clicks;
//! * tap, then touch again and move: drag with the button held;
//! * a two-finger tap right-clicks, a two-finger swipe scrolls.
//!
//! With `direct` set it acts like a touchscreen instead: the pointer jumps to
//! the finger, a tap clicks there at once, and touching then moving drags.
//! Two fingers still right-click and scroll.
//!
//! This only turns touches into [`Action`]s; the app applies them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use winit::dpi::PhysicalPosition;
use winit::event::{Touch, TouchPhase};

/// Longest touch that still counts as a tap.
const TAP_MAX: Duration = Duration::from_millis(250);
/// Farthest a tap may wander, in physical pixels.
const TAP_SLOP: f64 = 24.0;
/// How long a tap waits for a second touch before it clicks.
const DOUBLE_TAP: Duration = Duration::from_millis(250);
/// Pointer pixels per finger pixel.
const GAIN: f64 = 1.6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Button {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Action {
    /// Move the pointer by this many physical pixels.
    Move(f64, f64),
    /// Put the pointer at this window position.
    MoveTo(PhysicalPosition<f64>),
    /// Scroll by physical pixels; positive when the fingers move down.
    Scroll(f64),
    Click(Button),
    DoubleClick,
    /// Hold the left button for a drag.
    Press,
    Release,
}

#[derive(Default)]
pub(super) struct Touchpad {
    /// Touchscreen mode: the pointer follows the finger.
    pub direct: bool,
    fingers: HashMap<u64, PhysicalPosition<f64>>,
    /// Touches that started on the toolbar; they belong to it.
    ignored: HashSet<u64>,
    started: Option<Instant>,
    max_fingers: usize,
    travel: f64,
    /// This gesture began while a tap was waiting to click.
    after_tap: bool,
    dragging: bool,
    /// A single tap clicks at this time unless a second touch comes first.
    pending_click: Option<Instant>,
}

impl Touchpad {
    /// Leaves this touch to the toolbar.
    pub fn ignore(&mut self, id: u64) {
        self.ignored.insert(id);
    }

    /// When [`Touchpad::tick`] next has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending_click
    }

    /// A tap that waited long enough without a second touch.
    pub fn tick(&mut self, now: Instant) -> Option<Action> {
        let due = self.pending_click?;
        (now >= due).then(|| {
            self.pending_click = None;
            Action::Click(Button::Left)
        })
    }

    pub fn handle(&mut self, t: &Touch, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if self.ignored.contains(&t.id) {
            if matches!(t.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                self.ignored.remove(&t.id);
            }
            return out;
        }
        match t.phase {
            TouchPhase::Started => {
                if self.fingers.is_empty() {
                    self.started = Some(now);
                    self.max_fingers = 0;
                    self.travel = 0.0;
                    self.dragging = false;
                    self.after_tap = self.pending_click.take().is_some();
                    if self.direct {
                        out.push(Action::MoveTo(t.location));
                    }
                }
                self.fingers.insert(t.id, t.location);
                self.max_fingers = self.max_fingers.max(self.fingers.len());
                // A second finger rules out a double tap or drag, so the
                // waiting tap clicks now, ahead of any scrolling.
                if self.fingers.len() == 2 && !self.dragging && std::mem::take(&mut self.after_tap) {
                    out.push(Action::Click(Button::Left));
                }
            }
            TouchPhase::Moved => {
                let Some(prev) = self.fingers.insert(t.id, t.location) else { return out };
                let (dx, dy) = (t.location.x - prev.x, t.location.y - prev.y);
                self.travel += dx.hypot(dy);
                match self.fingers.len() {
                    // Hold still until it can't be a tap, then press where it began.
                    1 if self.max_fingers == 1 && self.direct => {
                        if !self.dragging && self.travel > TAP_SLOP {
                            self.dragging = true;
                            out.push(Action::Press);
                        }
                        if self.dragging {
                            out.push(Action::MoveTo(t.location));
                        }
                    }
                    1 if self.max_fingers == 1 => {
                        // After a tap, hold still until the press, so the drag
                        // grabs what the tap pointed at.
                        if self.after_tap && !self.dragging {
                            if self.travel <= TAP_SLOP {
                                return out;
                            }
                            self.dragging = true;
                            out.push(Action::Press);
                        }
                        out.push(Action::Move(dx * GAIN, dy * GAIN));
                    }
                    // Each finger reports its own movement; average them.
                    2 if !self.dragging => out.push(Action::Scroll(dy / 2.0)),
                    _ => {}
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.fingers.remove(&t.id).is_none() || !self.fingers.is_empty() {
                    return out;
                }
                let tap = t.phase == TouchPhase::Ended
                    && self.travel < TAP_SLOP
                    && self.started.is_some_and(|s| now.duration_since(s) <= TAP_MAX);
                if self.dragging {
                    out.push(Action::Release);
                } else if self.max_fingers >= 2 {
                    if tap {
                        out.push(Action::Click(Button::Right));
                    }
                } else if self.direct {
                    // The Mac pairs quick clicks into a double click itself.
                    if tap {
                        out.push(Action::Click(Button::Left));
                    }
                } else if tap && self.after_tap {
                    out.push(Action::DoubleClick);
                } else if tap {
                    self.pending_click = Some(now + DOUBLE_TAP);
                } else if self.after_tap {
                    // The second touch was held too long to be a tap: the first still clicks.
                    out.push(Action::Click(Button::Left));
                }
                self.dragging = false;
                self.after_tap = false;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::{DeviceId, Force};

    fn touch(id: u64, phase: TouchPhase, x: f64, y: f64) -> Touch {
        Touch { device_id: DeviceId::dummy(), phase, location: PhysicalPosition::new(x, y), force: None::<Force>, id }
    }

    #[test]
    fn tap_clicks_after_double_tap_window() {
        let mut tp = Touchpad::default();
        let t0 = Instant::now();
        assert!(tp.handle(&touch(1, TouchPhase::Started, 10.0, 10.0), t0).is_empty());
        assert!(tp.handle(&touch(1, TouchPhase::Ended, 10.0, 10.0), t0).is_empty());
        assert_eq!(tp.tick(t0), None);
        assert_eq!(tp.tick(t0 + DOUBLE_TAP), Some(Action::Click(Button::Left)));
    }

    #[test]
    fn tap_then_drag_holds_button() {
        let mut tp = Touchpad::default();
        let t0 = Instant::now();
        tp.handle(&touch(1, TouchPhase::Started, 0.0, 0.0), t0);
        tp.handle(&touch(1, TouchPhase::Ended, 0.0, 0.0), t0);
        tp.handle(&touch(2, TouchPhase::Started, 0.0, 0.0), t0);
        let a = tp.handle(&touch(2, TouchPhase::Moved, 50.0, 0.0), t0);
        assert_eq!(a[0], Action::Press);
        assert_eq!(tp.handle(&touch(2, TouchPhase::Ended, 50.0, 0.0), t0), vec![Action::Release]);
        assert_eq!(tp.deadline(), None);
    }

    #[test]
    fn tap_then_drag_holds_still_until_the_press() {
        let mut tp = Touchpad::default();
        let t0 = Instant::now();
        tp.handle(&touch(1, TouchPhase::Started, 0.0, 0.0), t0);
        tp.handle(&touch(1, TouchPhase::Ended, 0.0, 0.0), t0);
        tp.handle(&touch(2, TouchPhase::Started, 0.0, 0.0), t0);
        assert!(tp.handle(&touch(2, TouchPhase::Moved, 10.0, 0.0), t0).is_empty());
        assert!(tp.handle(&touch(2, TouchPhase::Moved, 20.0, 0.0), t0).is_empty());
        assert_eq!(
            tp.handle(&touch(2, TouchPhase::Moved, 30.0, 0.0), t0),
            vec![Action::Press, Action::Move(10.0 * GAIN, 0.0)]
        );
    }

    #[test]
    fn tap_clicks_before_a_two_finger_scroll() {
        let mut tp = Touchpad::default();
        let t0 = Instant::now();
        tp.handle(&touch(1, TouchPhase::Started, 0.0, 0.0), t0);
        tp.handle(&touch(1, TouchPhase::Ended, 0.0, 0.0), t0);
        assert!(tp.handle(&touch(2, TouchPhase::Started, 0.0, 0.0), t0).is_empty());
        assert_eq!(tp.handle(&touch(3, TouchPhase::Started, 40.0, 0.0), t0), vec![Action::Click(Button::Left)]);
        assert_eq!(tp.handle(&touch(2, TouchPhase::Moved, 0.0, 30.0), t0), vec![Action::Scroll(15.0)]);
        assert!(tp.handle(&touch(2, TouchPhase::Ended, 0.0, 30.0), t0).is_empty());
        assert!(tp.handle(&touch(3, TouchPhase::Ended, 40.0, 0.0), t0).is_empty());
        assert_eq!(tp.deadline(), None);
    }

    #[test]
    fn two_finger_tap_right_clicks_and_swipe_scrolls() {
        let mut tp = Touchpad::default();
        let t0 = Instant::now();
        tp.handle(&touch(1, TouchPhase::Started, 0.0, 0.0), t0);
        tp.handle(&touch(2, TouchPhase::Started, 40.0, 0.0), t0);
        tp.handle(&touch(1, TouchPhase::Ended, 0.0, 0.0), t0);
        assert_eq!(tp.handle(&touch(2, TouchPhase::Ended, 40.0, 0.0), t0), vec![Action::Click(Button::Right)]);

        tp.handle(&touch(1, TouchPhase::Started, 0.0, 0.0), t0);
        tp.handle(&touch(2, TouchPhase::Started, 40.0, 0.0), t0);
        assert_eq!(tp.handle(&touch(1, TouchPhase::Moved, 0.0, 30.0), t0), vec![Action::Scroll(15.0)]);
    }

    #[test]
    fn direct_mode_clicks_and_drags_under_the_finger() {
        let mut tp = Touchpad { direct: true, ..Default::default() };
        let t0 = Instant::now();
        let at = |x, y| Action::MoveTo(PhysicalPosition::new(x, y));
        assert_eq!(tp.handle(&touch(1, TouchPhase::Started, 100.0, 50.0), t0), vec![at(100.0, 50.0)]);
        assert!(tp.handle(&touch(1, TouchPhase::Moved, 105.0, 50.0), t0).is_empty());
        assert_eq!(tp.handle(&touch(1, TouchPhase::Ended, 105.0, 50.0), t0), vec![Action::Click(Button::Left)]);
        assert_eq!(tp.deadline(), None);

        tp.handle(&touch(2, TouchPhase::Started, 0.0, 0.0), t0);
        assert_eq!(tp.handle(&touch(2, TouchPhase::Moved, 40.0, 0.0), t0), vec![Action::Press, at(40.0, 0.0)]);
        assert_eq!(tp.handle(&touch(2, TouchPhase::Ended, 40.0, 0.0), t0), vec![Action::Release]);
    }
}
