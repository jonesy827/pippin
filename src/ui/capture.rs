//! Input capture: the desktop's own shortcuts go to the Mac, and the mouse
//! stays inside the window, until released.
//!
//! The mouse is confined through winit. winit has no equivalent for the
//! keyboard, so that talks to the display server over winit's connection: an
//! active keyboard grab on X11, and the keyboard-shortcuts-inhibit protocol
//! on Wayland, which the compositor may refuse.

use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::{CursorGrabMode, Window};

/// What is currently captured; desktops may allow only one of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Captured {
    pub keyboard: bool,
    pub mouse: bool,
}

pub(super) struct Capture {
    /// `--capture-on-click`.
    on_click: bool,
    /// A click may start capture. Cleared when the user releases it, so the
    /// next click doesn't take it straight back; set again once they have
    /// been to another window.
    armed: bool,
    active: bool,
    mouse: bool,
    /// The focus went away while the desktop hadn't answered the keyboard
    /// request, so probably to its own permission prompt.
    prompted: bool,
    x11: Option<x11::Grab>,
    /// Kept between captures: it owns a Wayland event queue.
    wayland: Option<wayland::Inhibitor>,
}

impl Capture {
    pub fn new(on_click: bool) -> Self {
        Self { on_click, armed: true, active: false, mouse: false, prompted: false, x11: None, wayland: None }
    }

    /// A click on the Mac should start capture.
    pub fn wants_click(&self) -> bool {
        self.on_click && self.armed && !self.active
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// What is captured, as far as the desktop has told us.
    pub fn captured(&mut self) -> Option<Captured> {
        if !self.active {
            return None;
        }
        let keyboard = self.x11.is_some() || self.wayland.as_mut().is_some_and(wayland::Inhibitor::active);
        Some(Captured { keyboard, mouse: self.mouse })
    }

    /// The desktop hasn't answered the keyboard request; it may be asking
    /// the user.
    pub fn pending(&mut self) -> bool {
        self.wayland.as_mut().is_some_and(|w| w.requested() && !w.active())
    }

    /// Captures what it can; `None` if the desktop allowed nothing.
    pub fn start(&mut self, window: &Window) -> Option<Captured> {
        self.mouse = match window.set_cursor_grab(CursorGrabMode::Confined) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("can't keep the mouse in the window: {e}");
                false
            }
        };
        self.grab_keyboard(window);
        self.active = true;
        let captured = self.captured()?;
        // A Wayland desktop may still be asking the user, so a request
        // counts as a start even before it is granted.
        let pending = self.pending();
        if !captured.keyboard && !pending {
            tracing::warn!("the desktop doesn't allow capturing its keyboard shortcuts");
        }
        if !captured.mouse && !captured.keyboard && !pending {
            self.stop(window);
            return None;
        }
        Some(captured)
    }

    pub fn stop(&mut self, window: &Window) {
        self.active = false;
        self.prompted = false;
        self.x11 = None;
        if let Some(w) = &mut self.wayland {
            w.release();
        }
        self.release_mouse(window);
    }

    fn release_mouse(&mut self, window: &Window) {
        if std::mem::take(&mut self.mouse)
            && let Err(e) = window.set_cursor_grab(CursorGrabMode::None)
        {
            tracing::warn!("releasing the mouse: {e}");
        }
    }

    /// The user let go on purpose.
    pub fn released(&mut self, window: &Window) {
        self.stop(window);
        self.armed = false;
    }

    /// The window reported losing focus.
    pub fn focus_lost(&mut self, window: &Window) {
        if self.active && !self.prompted && self.pending() {
            // Withdrawing the request would close the desktop's prompt.
            self.prompted = true;
            self.release_mouse(window);
            return;
        }
        self.stop(window);
        // A desktop shortcut on X11 also looks like a focus loss, but the
        // user hasn't left.
        let still_focused = x11_handles(window).is_some_and(|(d, w)| {
            // SAFETY: both belong to `window`, which is alive.
            unsafe { x11::focused(d, w) }
        });
        self.armed |= !still_focused;
    }

    /// The window has the focus again. If that follows a permission prompt,
    /// finishes starting capture and returns true, or gives up if the answer
    /// wasn't yes.
    pub fn focus_gained(&mut self, window: &Window) -> bool {
        if !std::mem::take(&mut self.prompted) {
            return false;
        }
        if let Some(w) = &mut self.wayland {
            w.sync();
        }
        if self.pending() {
            self.stop(window);
            self.armed = false;
            return false;
        }
        self.mouse = window.set_cursor_grab(CursorGrabMode::Confined).is_ok();
        true
    }

    fn grab_keyboard(&mut self, window: &Window) {
        let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else { return };
        match (display.as_raw(), handle.as_raw()) {
            (RawDisplayHandle::Xlib(_), _) => {
                // SAFETY: winit's connection and window outlive the grab: it
                // ends with the viewer, before the event loop.
                self.x11 = x11_handles(window).and_then(|(d, w)| unsafe { x11::Grab::new(d, w) });
            }
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                if self.wayland.is_none() {
                    // SAFETY: as above.
                    self.wayland = unsafe { wayland::Inhibitor::new(d.display.as_ptr().cast()) };
                }
                if let Some(i) = &mut self.wayland {
                    // SAFETY: the surface belongs to `window`, which is alive.
                    unsafe { i.request(w.surface.as_ptr().cast()) };
                }
            }
            _ => {}
        }
    }
}

fn x11_handles(window: &Window) -> Option<(*mut x11_dl::xlib::Display, x11_dl::xlib::Window)> {
    match (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw()) {
        (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => Some((d.display?.as_ptr().cast(), w.window)),
        _ => None,
    }
}

mod x11 {
    use x11_dl::xlib;

    /// An active keyboard grab, which beats other clients' shortcut grabs.
    /// Made on winit's own connection, since a grab sends every key to the
    /// connection that made it.
    pub struct Grab {
        xlib: xlib::Xlib,
        display: *mut xlib::Display,
    }

    impl Grab {
        /// # Safety
        /// `display` must be an open connection that outlives the grab.
        pub unsafe fn new(display: *mut xlib::Display, window: xlib::Window) -> Option<Self> {
            let xlib = xlib::Xlib::open().ok()?;
            let status = unsafe {
                (xlib.XGrabKeyboard)(
                    display,
                    window,
                    xlib::True,
                    xlib::GrabModeAsync,
                    xlib::GrabModeAsync,
                    xlib::CurrentTime,
                )
            };
            (status == xlib::GrabSuccess).then_some(Self { xlib, display })
        }
    }

    /// # Safety
    /// `display` must be an open connection.
    pub unsafe fn focused(display: *mut xlib::Display, window: xlib::Window) -> bool {
        let Ok(xlib) = xlib::Xlib::open() else { return false };
        let (mut focus, mut revert) = (0, 0);
        unsafe { (xlib.XGetInputFocus)(display, &mut focus, &mut revert) };
        focus == window
    }

    impl Drop for Grab {
        fn drop(&mut self) {
            unsafe {
                (self.xlib.XUngrabKeyboard)(self.display, xlib::CurrentTime);
                (self.xlib.XFlush)(self.display);
            }
        }
    }
}

mod wayland {
    use std::ffi::c_void;

    use wayland_backend::client::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
        zwp_keyboard_shortcuts_inhibitor_v1::{Event, ZwpKeyboardShortcutsInhibitorV1 as Request},
    };

    /// Asks the compositor to leave its shortcuts to us while we're focused.
    /// Shares winit's connection, with an event queue of its own.
    pub struct Inhibitor {
        conn: Connection,
        queue: EventQueue<State>,
        seat: WlSeat,
        manager: Manager,
        request: Option<Request>,
        state: State,
    }

    #[derive(Default)]
    struct State {
        active: bool,
    }

    impl Inhibitor {
        /// `None` if the compositor doesn't support it.
        ///
        /// # Safety
        /// `display` must be an open connection that outlives this.
        pub unsafe fn new(display: *mut c_void) -> Option<Self> {
            let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
            let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
            let qh = queue.handle();
            let manager = globals.bind(&qh, 1..=1, ()).ok()?;
            let seat = globals.bind(&qh, 1..=1, ()).ok()?;
            Some(Self { conn, queue, seat, manager, request: None, state: State::default() })
        }

        /// # Safety
        /// `surface` must be a live `wl_surface` on the same connection.
        pub unsafe fn request(&mut self, surface: *mut c_void) {
            // A second request for one surface is a protocol error.
            self.release();
            let Ok(id) = (unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }) else { return };
            let Ok(surface) = WlSurface::from_id(&self.conn, id) else { return };
            let qh = self.queue.handle();
            self.request = Some(self.manager.inhibit_shortcuts(&surface, &self.seat, &qh, ()));
            // Compositors that don't ask the user answer right away.
            self.sync();
        }

        /// Waits for the compositor's events so far.
        pub fn sync(&mut self) {
            let _ = self.queue.roundtrip(&mut self.state);
        }

        pub fn release(&mut self) {
            if let Some(r) = self.request.take() {
                r.destroy();
                let _ = self.conn.flush();
            }
            self.state.active = false;
        }

        pub fn requested(&self) -> bool {
            self.request.is_some()
        }

        /// The compositor has granted the request.
        pub fn active(&mut self) -> bool {
            let _ = self.queue.dispatch_pending(&mut self.state);
            self.state.active
        }
    }

    impl Drop for Inhibitor {
        fn drop(&mut self) {
            self.release();
            self.manager.destroy();
            let _ = self.conn.flush();
        }
    }

    impl Dispatch<Request, ()> for State {
        fn event(
            state: &mut Self,
            _: &Request,
            event: Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                Event::Active => state.active = true,
                Event::Inactive => state.active = false,
                _ => {}
            }
        }
    }

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: ignore Manager);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_capture_only_with_the_flag() {
        assert!(!Capture::new(false).wants_click());
        assert!(Capture::new(true).wants_click());
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{KeyCode, PhysicalKey};
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
    use winit::platform::x11::EventLoopBuilderExtX11;
    use winit::window::WindowId;

    /// Plays a window manager with a Super+V shortcut, and checks who gets
    /// the key and where the pointer can go. It types with xdotool, so it
    /// refuses to run unless told the display is a throwaway one:
    /// PIPPIN_TEST_ISOLATED=1 xvfb-run -a cargo test x11_capture -- --ignored
    #[test]
    #[ignore = "types into the X display; needs Xvfb, xdotool and PIPPIN_TEST_ISOLATED=1"]
    fn x11_capture_takes_shortcuts_and_pointer() {
        assert!(std::env::var_os("PIPPIN_TEST_ISOLATED").is_some(), "run under xvfb-run with PIPPIN_TEST_ISOLATED=1");
        assert!(
            // xvfb-run starts counting at 99.
            std::env::var("DISPLAY").is_ok_and(|d| d.strip_prefix(':').is_some_and(|n| n.parse().is_ok_and(|n: u32| n >= 99))),
            "this looks like a real desktop, not xvfb-run"
        );
        fn xdotool(args: &[&str]) -> String {
            let out = Command::new("xdotool").args(args).output().expect("xdotool is installed");
            assert!(out.status.success(), "xdotool {args:?}");
            String::from_utf8(out.stdout).unwrap()
        }

        #[derive(Default)]
        struct Seen {
            v: u32,
            unfocused: u32,
        }
        struct Test {
            window: Option<Window>,
            capture: Capture,
            step: u32,
            due: Instant,
            seen: Seen,
            other: x11_dl::xlib::Window,
            log: Arc<Mutex<Vec<(u32, u32, i32)>>>,
        }
        impl Test {
            fn pointer_x() -> i32 {
                let s = xdotool(&["getmouselocation", "--shell"]);
                s.lines().find_map(|l| l.strip_prefix("X=")).unwrap().parse().unwrap()
            }
        }
        impl ApplicationHandler for Test {
            fn resumed(&mut self, el: &ActiveEventLoop) {
                let attrs = Window::default_attributes().with_inner_size(winit::dpi::PhysicalSize::new(300, 200));
                self.window = Some(el.create_window(attrs).unwrap());
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
                match event {
                    WindowEvent::KeyboardInput { event, is_synthetic: false, .. }
                        if event.physical_key == PhysicalKey::Code(KeyCode::KeyV)
                            && event.state == ElementState::Pressed =>
                    {
                        self.seen.v += 1
                    }
                    WindowEvent::Focused(false) => {
                        self.seen.unfocused += 1;
                        self.capture.focus_lost(self.window.as_ref().unwrap());
                    }
                    _ => {}
                }
            }
            fn about_to_wait(&mut self, el: &ActiveEventLoop) {
                el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(20)));
                if Instant::now() < self.due {
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(400);
                let w = self.window.as_ref().unwrap();
                self.step += 1;
                match self.step {
                    1 => {
                        // No window manager here to do it.
                        let (_, id) = x11_handles(w).unwrap();
                        xdotool(&["windowfocus", &id.to_string()]);
                        xdotool(&["mousemove", "100", "100"]);
                    }
                    2 => self.seen = Seen::default(),
                    3 | 7 | 11 => {
                        xdotool(&["key", "super+v"]);
                        xdotool(&["mousemove", "100", "100"]);
                        xdotool(&["mousemove", "700", "100"]);
                    }
                    4 | 8 | 12 => {
                        self.log.lock().unwrap().push((self.seen.v, self.seen.unfocused, Self::pointer_x()));
                        self.seen = Seen::default();
                        xdotool(&["mousemove", "100", "100"]);
                    }
                    5 => {
                        assert_eq!(self.capture.start(w), Some(Captured { keyboard: true, mouse: true }));
                    }
                    9 => self.capture.released(w),
                    6 => {
                        assert!(self.capture.active(), "taking the grab shouldn't count as losing focus");
                    }
                    10 => assert!(!self.capture.wants_click(), "released by hand: the next click shouldn't capture"),
                    13 => {
                        assert!(!self.capture.wants_click(), "a desktop shortcut isn't leaving the window");
                        // Another window takes the focus.
                        Command::new("xdotool").args(["windowfocus", "--sync", &self.other.to_string()]).status().unwrap();
                    }
                    14 => {
                        assert!(self.capture.wants_click(), "after leaving the window, a click captures again");
                        el.exit();
                    }
                    _ => unreachable!(),
                }
            }
        }

        // The "window manager": Super+V grabbed on the root window.
        let xlib = x11_dl::xlib::Xlib::open().unwrap();
        let wm = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
        assert!(!wm.is_null());
        let other = unsafe {
            let key = (xlib.XKeysymToKeycode)(wm, x11_dl::keysym::XK_v as _);
            (xlib.XGrabKey)(
                wm,
                key as i32,
                x11_dl::xlib::AnyModifier,
                (xlib.XDefaultRootWindow)(wm),
                x11_dl::xlib::True,
                x11_dl::xlib::GrabModeAsync,
                x11_dl::xlib::GrabModeAsync,
            );
            let root = (xlib.XDefaultRootWindow)(wm);
            let other = (xlib.XCreateSimpleWindow)(wm, root, 400, 300, 50, 50, 0, 0, 0);
            (xlib.XMapWindow)(wm, other);
            (xlib.XSync)(wm, 0);
            other
        };

        let log = Arc::new(Mutex::new(Vec::new()));
        let mut events = EventLoop::builder().with_x11().with_any_thread(true).build().unwrap();
        let mut test = Test {
            window: None,
            capture: Capture::new(true),
            step: 0,
            due: Instant::now() + Duration::from_millis(500),
            seen: Seen::default(),
            other,
            log: log.clone(),
        };
        events.run_app_on_demand(&mut test).unwrap();
        let log = log.lock().unwrap().clone();
        eprintln!("(v presses, focus losses, pointer x) before, during, after: {log:?}");
        let [before, during, after] = log[..] else { panic!("{log:?}") };
        assert_eq!((before.0, before.2 >= 300), (0, true), "the window manager should get Super+V first");
        assert_eq!((during.0, during.1), (1, 0), "captured: Super+V should reach the window, without losing focus");
        assert!(during.2 < 300, "captured: the pointer should stay in the window");
        assert_eq!((after.0, after.2 >= 300), (0, true), "released: everything back to normal");
    }
}
