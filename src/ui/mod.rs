//! The viewer window: renders the remote canvas, forwards input and keeps
//! the host's virtual display sized to the window.

mod capture;
mod controls;
pub mod dialog;
pub mod keymap;
mod reconnect;
mod render;
mod touchpad;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, Touch, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::{Fullscreen, CursorIcon, CustomCursor, Window, WindowAttributes, WindowId};

use crate::proto::messages::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SCROLL_DOWN, BTN_SCROLL_UP, DisplayRequest};
use crate::session::{Config, ConnectionStep, CursorShape, Event, EventSink, Session};
use capture::{Capture, Captured};
use reconnect::{OnEnd, Reconnector};
use render::Renderer;

/// Settle time before asking the host to follow a window resize; each
/// request restarts the host's encoder.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(500);
/// The host scrolls exactly one point per wheel click it receives (the
/// press/release pairs are its only scroll input), so scrolling is sent as
/// one click per point. A mouse-wheel notch becomes this many points.
const SCROLL_POINTS_PER_LINE: f64 = 32.0;
/// Clicks sent per input event at most; the rest carries over, so a hard
/// flick doesn't flood the control channel in one go.
const SCROLL_MAX_CLICKS_PER_EVENT: f64 = 200.0;

pub struct Options {
    pub title: String,
    /// The host as the user named it, for messages.
    pub host_name: String,
    /// Initial window size in logical pixels.
    pub size: (u32, u32),
    /// Backing scale to request; `None` follows the window's scale factor.
    pub scale: Option<f64>,
    pub auto_resize: bool,
    pub modifiers: keymap::ModifierMap,
    /// Clicking into the Mac captures input.
    pub capture_on_click: bool,
    /// Start a new session when an established one drops.
    pub reconnect: bool,
}

/// A session event tagged with the session it came from, so stragglers from
/// a replaced session are ignored.
pub struct Tagged {
    generation: u64,
    event: Event,
}

struct ProxySink {
    proxy: EventLoopProxy<Tagged>,
    generation: u64,
}

impl EventSink for ProxySink {
    fn emit(&self, event: Event) {
        let _ = self.proxy.send_event(Tagged { generation: self.generation, event });
    }
}

struct App {
    cfg: Config,
    opts: Options,
    proxy: EventLoopProxy<Tagged>,
    instance: wgpu::Instance,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    session: Option<Session>,
    /// Bumped for every session started.
    generation: u64,
    reconnector: Reconnector,
    /// When to start the next reconnect attempt.
    retry_due: Option<Instant>,
    /// Error that ended the session, reported after the window closes.
    error: Option<String>,

    /// The display the host was last asked for.
    last_request: Option<DisplayRequest>,
    /// A resize came in while connecting; send it once connected.
    resize_pending: bool,
    resize_due: Option<Instant>,

    cursor_pos: Option<PhysicalPosition<f64>>,
    /// The touchscreen moved the pointer last, so draw it ourselves: touch
    /// doesn't move the window system's cursor.
    touch_cursor: bool,
    /// A touchscreen has been used, so the toolbar offers its button.
    touch_seen: bool,
    touchpad: touchpad::Touchpad,
    buttons: u8,
    scroll_accum: f64,
    modifiers: ModifiersState,
    /// Keysym sent for each held physical key, so releases match presses
    /// even if modifiers changed in between.
    pressed: HashMap<KeyCode, u32>,
    cursors: HashMap<u32, CustomCursor>,
    remote_cursor: Option<CursorShape>,
    local_cursor: bool,
    status: String,
    progress: Option<ConnectionStep>,
    ui_due: Option<Instant>,
    capture: Capture,
}

impl App {
    fn toggle_fullscreen(&mut self) {
        self.release_all();
        if let Some(w) = &self.window {
            w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
            w.request_redraw();
        }
    }

    fn connected(&self) -> bool {
        self.status == "Connected"
    }

    /// Shows a message over the Mac's screen for a moment.
    fn toast(&mut self, msg: &str) {
        if let Some(r) = &mut self.renderer {
            r.controls.toast(msg);
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn toggle_capture(&mut self) {
        if !self.capture.active() {
            return self.start_capture();
        }
        if let Some(w) = &self.window {
            self.capture.released(w);
        }
        self.toast("Input released");
    }

    fn start_capture(&mut self) {
        // Without a Mac to send it to, capturing would only get in the way.
        if !self.connected() {
            return self.toast("Input can be captured once connected");
        }
        let Some(w) = &self.window else { return };
        let msg = match self.capture.start(w) {
            Some(Captured { keyboard: true, mouse: true }) => "Input captured. Press Ctrl+Alt+G to release.",
            Some(Captured { keyboard: true, .. }) => "Keyboard captured. Press Ctrl+Alt+G to release.",
            Some(_) if self.capture.pending() => "Waiting for your desktop's permission. Press Ctrl+Alt+G to cancel.",
            Some(_) => "Mouse captured; your desktop keeps its shortcuts. Press Ctrl+Alt+G to release.",
            None => "Your desktop doesn't allow capturing input",
        };
        self.toast(msg);
    }

    /// Gives input back without the user asking, e.g. when the session ends.
    fn end_capture(&mut self) {
        if let Some(w) = &self.window {
            self.capture.stop(w);
        }
    }

    fn sync_cursor(&mut self, el: &ActiveEventLoop) {
        let local = self.renderer.as_ref().is_some_and(|r| r.controls.local_pointer());
        if local == self.local_cursor {
            return;
        }
        self.local_cursor = local;
        if local {
            if let (Some(r), Some(w)) = (&mut self.renderer, &self.window) {
                r.controls.reset_cursor(w);
            }
        } else if let Some(c) = self.remote_cursor.clone() {
            self.set_cursor(el, c);
        } else if let Some(w) = &self.window {
            // No remote shape yet (still connecting): don't keep the
            // toolbar's grab hand over the Mac.
            w.set_cursor_visible(true);
            w.set_cursor(CursorIcon::Default);
        }
    }

    fn apply_controls(&mut self, actions: controls::Actions) {
        if actions.fullscreen {
            self.toggle_fullscreen();
        }
        if actions.capture {
            self.toggle_capture();
        }
        if actions.touch_mode {
            self.touchpad.direct = !self.touchpad.direct;
            if let Some(r) = &mut self.renderer {
                r.controls.toast(if self.touchpad.direct { "Touch: direct" } else { "Touch: trackpad" });
            }
        }
        if let Some(scale) = actions.render_scale {
            self.cfg.op.lock().render_scale = scale;
            self.send_resize();
        }
        if actions.restart {
            self.end_capture();
            self.release_all();
            if let Some(s) = self.session.take() {
                s.shutdown();
            }
            self.retry_due = None;
            self.cursors.clear();
            self.remote_cursor = None;
            self.scroll_accum = 0.0;
            self.status = "Connecting…".into();
            if let Some(w) = &self.window {
                w.set_title(&format!("{} — connecting…", self.opts.title));
                w.request_redraw();
            }
            if let Some(r) = &mut self.renderer {
                r.set_dimmed(true);
            }
            // Explicit restart works even with --no-reconnect, and a failed
            // restart is handled like a dropped session.
            self.reconnector.restarting();
            self.start_session();
        }
    }

    fn display_request(&self, size: PhysicalSize<u32>, scale_factor: f64) -> DisplayRequest {
        display_request(size, scale_factor, self.cfg.op.lock().render_scale, self.opts.scale)
    }

    fn send_resize(&mut self) {
        let (Some(w), Some(s)) = (&self.window, &self.session) else { return };
        let req = self.display_request(w.inner_size(), w.scale_factor());
        if self.last_request != Some(req) {
            if s.resize(req) {
                self.last_request = Some(req);
            } else {
                self.resize_pending = true;
            }
        }
    }

    /// Window position → canvas pixel, clamped to the canvas.
    fn canvas_point(&self, pos: PhysicalPosition<f64>) -> Option<(u16, u16)> {
        let r = self.renderer.as_ref()?;
        let vp = r.viewport()?;
        let (iw, ih) = r.image_size()?;
        let x = ((pos.x as f32 - vp.x) / vp.w * iw as f32).clamp(0.0, iw.saturating_sub(1) as f32);
        let y = ((pos.y as f32 - vp.y) / vp.h * ih as f32).clamp(0.0, ih.saturating_sub(1) as f32);
        Some((x as u16, y as u16))
    }

    fn send_pointer(&self, buttons: u8) {
        if let (Some(s), Some(pos)) = (&self.session, self.cursor_pos)
            && let Some((x, y)) = self.canvas_point(pos) {
                s.pointer(buttons, x, y);
            }
    }

    /// Scrolls by `points` (positive is up), carrying any fraction.
    fn scroll(&mut self, points: f64) {
        self.scroll_accum += points;
        let clicks = self.scroll_accum.trunc().clamp(-SCROLL_MAX_CLICKS_PER_EVENT, SCROLL_MAX_CLICKS_PER_EVENT);
        self.scroll_accum -= clicks;
        let bit = if clicks > 0.0 { BTN_SCROLL_UP } else { BTN_SCROLL_DOWN };
        for _ in 0..clicks.abs() as u32 {
            // Each press/release pair is one wheel click on the host.
            self.send_pointer(self.buttons | bit);
            self.send_pointer(self.buttons);
        }
    }

    /// A touchscreen event, used like a trackpad or a touchscreen (see `touchpad`).
    fn touch(&mut self, t: &Touch) {
        // Wait for the finger to lift, so the new button doesn't shift the
        // toolbar under it.
        if !self.touch_seen && matches!(t.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.touch_seen = true;
            if let Some(w) = &self.window { w.request_redraw(); }
        }
        if t.phase == TouchPhase::Started
            && let (Some(r), Some(w)) = (&self.renderer, &self.window)
            && r.controls.owns(w, t.location)
        {
            self.touchpad.ignore(t.id);
            return;
        }
        for a in self.touchpad.handle(t, Instant::now()) {
            self.touch_action(a);
        }
    }

    fn touch_action(&mut self, a: touchpad::Action) {
        use touchpad::{Action, Button};
        let Some(w) = self.window.clone() else { return };
        if !self.touch_cursor || self.cursor_pos.is_none() {
            let size = w.inner_size();
            self.cursor_pos = self.cursor_pos.or(Some(PhysicalPosition::new(size.width as f64 / 2.0, size.height as f64 / 2.0)));
            self.touch_cursor = true;
            w.request_redraw();
        }
        let click = |app: &mut Self, bit: u8| {
            app.send_pointer(app.buttons | bit);
            app.send_pointer(app.buttons);
        };
        match a {
            Action::Move(..) | Action::MoveTo(_) => {
                let size = w.inner_size();
                let p = match a {
                    Action::MoveTo(p) => p,
                    Action::Move(dx, dy) => {
                        let p = self.cursor_pos.unwrap_or_default();
                        PhysicalPosition::new(p.x + dx, p.y + dy)
                    }
                    _ => unreachable!(),
                };
                self.cursor_pos = Some(PhysicalPosition::new(
                    p.x.clamp(0.0, size.width.saturating_sub(1) as f64),
                    p.y.clamp(0.0, size.height.saturating_sub(1) as f64),
                ));
                self.send_pointer(self.buttons);
                w.request_redraw();
            }
            // Fingers moving down scroll up, like a trackpad's natural scrolling.
            Action::Scroll(dy) => self.scroll(dy / w.scale_factor()),
            Action::Click(Button::Left) => click(self, BTN_LEFT),
            Action::Click(Button::Right) => click(self, BTN_RIGHT),
            Action::DoubleClick => {
                click(self, BTN_LEFT);
                click(self, BTN_LEFT);
            }
            Action::Press => {
                self.buttons |= BTN_LEFT;
                self.send_pointer(self.buttons);
            }
            Action::Release => {
                self.buttons &= !BTN_LEFT;
                self.send_pointer(self.buttons);
            }
        }
    }

    fn key(&mut self, ev: &KeyEvent) {
        let Some(s) = &self.session else { return };
        let PhysicalKey::Code(code) = ev.physical_key else { return };
        let down = ev.state == ElementState::Pressed;
        if !down {
            if let Some(ks) = self.pressed.remove(&code)
                && !held(&self.pressed, ks) {
                    s.key(false, ks);
                }
            return;
        }
        let m = self.modifiers;
        let shortcut = m.control_key() || m.alt_key() || m.super_key();
        let logical = if shortcut { ev.key_without_modifiers() } else { ev.logical_key.clone() };
        let Some(ks) = keymap::keysym(ev.physical_key, &logical, &self.opts.modifiers) else {
            return;
        };
        if let Some(prev) = self.pressed.insert(code, ks)
            && prev != ks && !held(&self.pressed, prev) {
                s.key(false, prev);
            }
        s.key(true, ks);
    }

    /// Releases everything we hold on the host, e.g. when focus is lost
    /// mid-shortcut and the release would never arrive.
    fn release_all(&mut self) {
        if let Some(s) = &self.session {
            for (_, ks) in self.pressed.drain() {
                s.key(false, ks);
            }
        }
        if self.buttons != 0 {
            self.buttons = 0;
            self.send_pointer(0);
        }
    }

    fn set_cursor(&mut self, el: &ActiveEventLoop, c: CursorShape) {
        let Some(w) = &self.window else { return };
        if !c.fresh
            && let Some(cur) = self.cursors.get(&c.cache_id) {
                w.set_cursor_visible(true);
                w.set_cursor(cur.clone());
                return;
            }
        let Some(rgba) = c.rgba else {
            w.set_cursor_visible(true);
            w.set_cursor(CursorIcon::Default);
            return;
        };
        if c.width == 0 || c.height == 0 {
            w.set_cursor_visible(false);
            return;
        }
        w.set_cursor_visible(true);
        let hot = (c.hotspot.0.min(c.width - 1), c.hotspot.1.min(c.height - 1));
        match CustomCursor::from_rgba(rgba.to_vec(), c.width, c.height, hot.0, hot.1) {
            Ok(src) => {
                let cur = el.create_custom_cursor(src);
                if self.cursors.len() >= 64 {
                    self.cursors.clear();
                }
                self.cursors.insert(c.cache_id, cur.clone());
                w.set_cursor(cur);
            }
            Err(e) => tracing::debug!("cursor image rejected: {e}"),
        }
    }

    fn start_session(&mut self) {
        let Some(w) = &self.window else { return };
        let req = self.display_request(w.inner_size(), w.scale_factor());
        self.last_request = Some(req);
        self.resize_pending = false;
        // Process-wide, so events left queued by a previous viewer run on
        // the shared event loop can't match a new session.
        if self.generation != 0 {
            self.cfg.startup = crate::Startup::begin();
        }
        self.progress = Some(ConnectionStep::Connecting);
        w.request_redraw();
        self.generation = self.cfg.startup.generation;
        if let Some(r) = &mut self.renderer {
            r.begin_startup(self.cfg.startup);
        }
        let sink = ProxySink { proxy: self.proxy.clone(), generation: self.generation };
        let cfg = Config { resumed: self.reconnector.reconnecting(), ..self.cfg.clone() };
        self.session = Some(Session::start(cfg, req, Arc::new(sink)));
    }

    /// The session ended; either quit or schedule a fresh one.
    fn session_ended(&mut self, el: &ActiveEventLoop, reason: String, retryable: bool) {
        self.end_capture();
        let delay = match self.reconnector.ended(retryable) {
            OnEnd::Exit => return self.fail(el, reason),
            OnEnd::GiveUp => {
                let host = &self.opts.host_name;
                return self.fail(el, format!("Gave up reconnecting to {host} after 10 minutes without video ({reason})"));
            }
            OnEnd::Retry(d) => d,
        };
        self.progress = None;
        self.status = format!("Reconnecting: {reason}");
        tracing::warn!("{reason}; reconnecting in {} s", delay.as_secs());
        // Joins the old threads so their sockets and UDP ports are released
        // before the next session binds them.
        if let Some(s) = self.session.take() {
            s.shutdown();
        }
        self.retry_due = Some(Instant::now() + delay);
        // Input state belongs to the dead session; the host forgets held
        // keys and buttons with it.
        self.pressed.clear();
        self.buttons = 0;
        self.scroll_accum = 0.0;
        self.cursors.clear();
        self.remote_cursor = None;
        if let Some(w) = &self.window {
            w.set_cursor_visible(true);
            w.set_cursor(CursorIcon::Default);
            w.set_title(&format!("{} — reconnecting…", self.opts.title));
            w.request_redraw();
        }
        if let Some(r) = &mut self.renderer {
            r.set_dimmed(true);
        }
        self.sync_cursor(el);
    }

    fn fail(&mut self, el: &ActiveEventLoop, msg: String) {
        self.error = Some(msg);
        el.exit();
    }
}

/// The Mac's backing scale for a window: `--scale` if given, else 2× on any
/// HiDPI screen and 1× otherwise. macOS renders only at whole scales, so a
/// fractional screen (1.25, 1.5) gets 2× and the picture is scaled down to
/// fit, as macOS does for its own "looks like" resolutions. Where 2× would
/// pass the host's backing cap, 1× keeps the desktop's size and the picture
/// is scaled up instead.
fn backing_scale(size: PhysicalSize<u32>, scale_factor: f64, render_scale: f64, scale: Option<f64>) -> f64 {
    if let Some(s) = scale {
        return s;
    }
    if scale_factor <= 1.0 {
        return 1.0;
    }
    let (max_w, max_h) = DisplayRequest::MAX_BACKING;
    let at_2x = |v: u32| v as f64 * render_scale * 2.0 / scale_factor;
    if at_2x(size.width) <= max_w as f64 && at_2x(size.height) <= max_h as f64 { 2.0 } else { 1.0 }
}

/// The display to ask the Mac for so its desktop is as big, in points, as
/// the window is in the desktop's logical pixels: one point per logical
/// pixel, or per `--scale` window pixels when it's given.
fn display_request(size: PhysicalSize<u32>, scale_factor: f64, render_scale: f64, scale: Option<f64>) -> DisplayRequest {
    let backing = backing_scale(size, scale_factor, render_scale, scale);
    let logical = scale.unwrap_or(scale_factor.max(1.0));
    // `render_scale` asks for fewer backing pixels, and we scale up the
    // Mac's smaller picture. At 2× the Mac keeps its layout and renders at
    // 1×. macOS doesn't render below 1×, so at 1× it gets a smaller desktop
    // instead.
    let px = |v: u32| (v as f64 * render_scale * backing / logical).round() as u32;
    DisplayRequest::for_pixels(px(size.width), px(size.height), (backing * render_scale).max(1.0))
}

/// Another key still holds `keysym` down on the host: `--map` can give two
/// local keys the same one.
fn held(pressed: &HashMap<KeyCode, u32>, keysym: u32) -> bool {
    pressed.values().any(|ks| *ks == keysym)
}

/// Window attributes carrying the app id (Wayland) and WM_CLASS (X11), so
/// desktops match windows to `pippin.desktop`.
pub(crate) fn app_window_attributes() -> WindowAttributes {
    use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
    let attrs = Window::default_attributes();
    let attrs = WindowAttributesExtWayland::with_name(attrs, "pippin", "pippin");
    WindowAttributesExtX11::with_name(attrs, "pippin", "pippin")
}

impl ApplicationHandler<Tagged> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = app_window_attributes()
            .with_title(format!("{} — connecting…", self.opts.title))
            .with_inner_size(LogicalSize::new(self.opts.size.0, self.opts.size.1));
        let window = match el.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => return self.fail(el, format!("creating window: {e}")),
        };
        self.window = Some(window.clone());
        self.start_session();
        match Renderer::new(&self.instance, window) {
            Ok(mut r) => {
                self.cfg.startup.mark("renderer_ready");
                r.begin_startup(self.cfg.startup);
                self.renderer = Some(r);
            }
            Err(e) => self.fail(el, format!("{e:#}")),
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, Tagged { generation, event }: Tagged) {
        if generation != self.generation {
            return;
        }
        match event {
            Event::Progress(step) => {
                self.progress = Some(step);
                if let Some(w) = &self.window { w.request_redraw(); }
            }
            Event::Connected => {
                if self.progress.is_some() {
                    self.progress = Some(ConnectionStep::WaitingForVideo);
                }
                if let Some(w) = &self.window { w.request_redraw(); }
                if self.reconnector.reconnecting() {
                    tracing::info!("reconnected");
                }
                self.reconnector.connected();
                self.status = "Connected".into();
                if let Some(r) = &mut self.renderer {
                    r.set_dimmed(false);
                }
                if let Some(w) = &self.window {
                    w.set_title(&self.opts.title);
                }
                // The window may have been resized, or the resolution
                // changed, while connecting.
                if self.opts.auto_resize || std::mem::take(&mut self.resize_pending) {
                    self.send_resize();
                }
            }
            Event::Frame => {
                self.reconnector.video();
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Event::Canvas { width, height } => {
                tracing::info!("canvas {width}x{height}");
                // The host only sends the tiles that change, so without a
                // keyframe the others would stay black.
                if let (Some(r), Some(s)) = (&mut self.renderer, &self.session)
                    && r.set_canvas(width, height)
                {
                    s.request_keyframe();
                }
            }
            Event::Cursor(c) => {
                self.remote_cursor = Some(c.clone());
                if !self.local_cursor {
                    self.set_cursor(el, c);
                }
            },
            Event::Closed(reason) => {
                self.error = reason;
                el.exit();
            }
            Event::Lost(reason) => self.session_ended(el, reason, true),
            // A new render scale: same path as a resize (the host's layout
            // answer makes the session re-offer).
            Event::Reconfigure => self.send_resize(),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // Keep the position current even while the toolbar consumes movement,
        // so a click right after leaving it lands under the visible pointer.
        if let WindowEvent::CursorMoved { position, .. } = &event {
            self.cursor_pos = Some(*position);
            if self.touch_cursor {
                self.touch_cursor = false;
                if let Some(w) = &self.window { w.request_redraw(); }
            }
        }
        if let WindowEvent::KeyboardInput { event: ref key, is_synthetic: false, .. } = event
            && let PhysicalKey::Code(code) = key.physical_key
            && let Some(shortcut) = controls::shortcut(code, self.modifiers)
            && key.state == ElementState::Pressed
        {
            if !key.repeat {
                self.release_all();
                match shortcut {
                    controls::Shortcut::Fullscreen => self.toggle_fullscreen(),
                    controls::Shortcut::Capture => self.toggle_capture(),
                    controls::Shortcut::Toolbar => {
                        if let Some(r) = &mut self.renderer {
                            r.controls.visible = !r.controls.visible;
                        }
                    }
                }
                self.sync_cursor(el);
                if let Some(w) = &self.window { w.request_redraw(); }
            }
            return;
        }
        let consumed = match (&mut self.renderer, &self.window) {
            (Some(r), Some(w)) => r.controls.event(w, &event, self.buttons != 0),
            _ => false,
        };
        self.sync_cursor(el);
        if consumed {
            return;
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(size.width, size.height);
                }
                if self.opts.auto_resize && size.width > 0 && size.height > 0 {
                    self.resize_due = Some(Instant::now() + RESIZE_DEBOUNCE);
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if self.opts.auto_resize {
                    self.resize_due = Some(Instant::now() + RESIZE_DEBOUNCE);
                }
            }
            WindowEvent::RedrawRequested => {
                if let (Some(r), Some(s)) = (&mut self.renderer, &self.session) {
                    let started = Instant::now();
                    let frames = s.frames().take();
                    let n = frames.len();
                    for (tile, pic) in frames {
                        r.upload(tile, &pic);
                    }
                    if n > 0 {
                        tracing::trace!("uploaded {n} tiles in {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                let decoder = self.session.as_ref().map_or("", Session::decoder);
                let retina = self.window.as_ref().is_some_and(|w| {
                    backing_scale(w.inner_size(), w.scale_factor(), self.cfg.op.lock().render_scale, self.opts.scale) >= 2.0
                });
                let connected = self.connected();
                let captured = self.capture.captured();
                if let (Some(r), Some(w)) = (&mut self.renderer, &self.window) {
                    let view = controls::View {
                        status: &self.status,
                        connected,
                        progress: self.progress,
                        decoder: if decoder.is_empty() { "waiting for video" } else { decoder },
                        half: self.cfg.op.lock().render_scale < 1.0,
                        retina,
                        fullscreen: w.fullscreen().is_some(),
                        captured,
                        trackpad: self.touch_seen.then_some(!self.touchpad.direct),
                        touch_cursor: self.cursor_pos.filter(|_| self.touch_cursor).map(|p| (p.x as f32, p.y as f32)),
                    };
                    let actions = r.render(w, view);
                    if self.progress.is_some() && !r.waiting_for_desktop() {
                        self.progress = None;
                    }
                    self.apply_controls(actions);
                    self.sync_cursor(el);
                    self.ui_due = self.renderer.as_ref().and_then(|r| r.controls.repaint_at);
                }
            }
            WindowEvent::Focused(false) => {
                let Some(w) = &self.window else { return };
                let was_active = self.capture.active();
                self.capture.focus_lost(w);
                if was_active {
                    // The toolbar shows it.
                    w.request_redraw();
                }
                self.release_all();
            }
            WindowEvent::Focused(true) => {
                let Some(w) = &self.window else { return };
                if self.capture.focus_gained(w) {
                    self.toast("Input captured. Press Ctrl+Alt+G to release.");
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => self.key(&event),
            WindowEvent::CursorMoved { .. } => {
                self.send_pointer(self.buttons);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed && self.connected() && self.capture.wants_click() {
                    self.start_capture();
                }
                let bit = match button {
                    MouseButton::Left => BTN_LEFT,
                    MouseButton::Right => BTN_RIGHT,
                    MouseButton::Middle => BTN_MIDDLE,
                    _ => return,
                };
                match state {
                    ElementState::Pressed => self.buttons |= bit,
                    ElementState::Released => self.buttons &= !bit,
                }
                self.send_pointer(self.buttons);
            }
            WindowEvent::Touch(t) => self.touch(&t),
            WindowEvent::MouseWheel { delta, .. } => {
                let points = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64 * SCROLL_POINTS_PER_LINE,
                    // Physical pixels → logical points, so the remote
                    // content tracks the fingers 1:1.
                    MouseScrollDelta::PixelDelta(p) => {
                        p.y / self.window.as_ref().map_or(1.0, |w| w.scale_factor())
                    }
                };
                self.scroll(points);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Some(due) = self.retry_due
            && Instant::now() >= due {
                self.retry_due = None;
                tracing::info!("reconnecting");
                self.start_session();
            }
        if self.ui_due.is_some_and(|t| Instant::now() >= t) {
            self.ui_due = None;
            if let Some(w) = &self.window { w.request_redraw(); }
        }
        if let Some(a) = self.touchpad.tick(Instant::now()) {
            self.touch_action(a);
        }
        if self.resize_due.is_some_and(|t| Instant::now() >= t) {
            self.resize_due = None;
            self.send_resize();
        }
        let wake = [self.resize_due, self.retry_due, self.ui_due, self.touchpad.deadline()].into_iter().flatten().min();
        el.set_control_flow(match wake {
            Some(due) => ControlFlow::WaitUntil(due),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.end_capture();
        if let Some(s) = self.session.take() {
            s.shutdown();
        }
    }
}

/// The one event loop shared by the connect dialog and the viewer; winit
/// allows only one per process, so each runs on it in turn.
pub fn event_loop() -> Result<EventLoop<Tagged>> {
    Ok(EventLoop::<Tagged>::with_user_event().build()?)
}

/// Runs the viewer until the window closes or the session ends for good.
pub fn run(event_loop: &mut EventLoop<Tagged>, cfg: Config, opts: Options) -> Result<()> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(
        event_loop.owned_display_handle(),
    )));
    let reconnect = opts.reconnect;
    let capture = Capture::new(opts.capture_on_click);
    let mut app = App {
        cfg,
        opts,
        proxy: event_loop.create_proxy(),
        instance,
        window: None,
        renderer: None,
        session: None,
        generation: 0,
        reconnector: Reconnector::new(reconnect),
        retry_due: None,
        error: None,
        last_request: None,
        resize_pending: false,
        resize_due: None,
        cursor_pos: None,
        touch_cursor: false,
        touch_seen: false,
        touchpad: touchpad::Touchpad::default(),
        buttons: 0,
        scroll_accum: 0.0,
        modifiers: ModifiersState::empty(),
        pressed: HashMap::new(),
        cursors: HashMap::new(),
        remote_cursor: None,
        local_cursor: false,
        status: "Connecting…".into(),
        progress: None,
        ui_due: None,
        capture,
    };
    event_loop.run_app_on_demand(&mut app)?;
    if let Some(s) = app.session.take() {
        s.shutdown();
    }
    match app.error {
        Some(e) => anyhow::bail!(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_keysym_stays_down_until_its_last_key_is_released() {
        let mut pressed = HashMap::from([(KeyCode::SuperLeft, keymap::XK_SUPER_L), (KeyCode::AltLeft, keymap::XK_SUPER_L)]);
        pressed.remove(&KeyCode::AltLeft);
        assert!(held(&pressed, keymap::XK_SUPER_L));
        pressed.remove(&KeyCode::SuperLeft);
        assert!(!held(&pressed, keymap::XK_SUPER_L));
    }

    /// (points, backing pixels) asked for.
    fn ask(w: u32, h: u32, scale_factor: f64, render_scale: f64, scale: Option<f64>) -> ((u32, u32), (u32, u32)) {
        let r = display_request(PhysicalSize::new(w, h), scale_factor, render_scale, scale);
        ((r.width, r.height), r.backing())
    }

    #[test]
    fn whole_scales_map_one_point_to_one_logical_pixel() {
        assert_eq!(ask(1600, 900, 1.0, 1.0, None), ((1600, 900), (1600, 900)));
        assert_eq!(ask(3200, 1800, 2.0, 1.0, None), ((1600, 900), (3200, 1800)));
        // Half resolution: the same layout at 1× on a 2× screen, a smaller
        // desktop on a 1× one.
        assert_eq!(ask(3200, 1800, 2.0, 0.5, None), ((1600, 900), (1600, 900)));
        assert_eq!(ask(1600, 900, 1.0, 0.5, None), ((800, 450), (800, 450)));
    }

    #[test]
    fn fractional_scales_render_at_2x_and_keep_the_logical_size() {
        // 1600×900 logical at 125%: the Mac renders 3200×1800 for a
        // 2000×1125 window, scaled down to fit.
        assert_eq!(ask(2000, 1125, 1.25, 1.0, None), ((1600, 900), (3200, 1800)));
        assert_eq!(ask(2400, 1350, 1.5, 1.0, None), ((1600, 900), (3200, 1800)));
        // Half resolution renders at 1× and keeps the layout.
        assert_eq!(ask(2000, 1125, 1.25, 0.5, None), ((1600, 900), (1600, 900)));
    }

    #[test]
    fn past_the_backing_cap_fractional_scales_fall_back_to_1x() {
        // A full 4K screen at 125%: 2× would be 6144×3456.
        assert_eq!(ask(3840, 2160, 1.25, 1.0, None), ((3072, 1728), (3072, 1728)));
        // A full 1440p screen at 125%: 2× would be 4096×2304.
        assert_eq!(ask(2560, 1440, 1.25, 1.0, None), ((2048, 1152), (2048, 1152)));
        assert!(backing_scale(PhysicalSize::new(2400, 1350), 1.25, 1.0, None) == 2.0);
    }

    #[test]
    fn explicit_scale_is_kept() {
        assert_eq!(ask(2000, 1124, 1.25, 1.0, Some(1.0)), ((2000, 1124), (2000, 1124)));
        assert_eq!(ask(2000, 1124, 1.25, 1.0, Some(2.0)), ((1000, 562), (2000, 1124)));
    }
}
