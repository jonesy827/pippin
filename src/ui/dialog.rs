//! The connect dialog: a small egui window asking for host, user and
//! password when there is no terminal to prompt on. It runs on the same
//! winit event loop as the viewer, before (and between) sessions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::{Window, WindowId};

use super::Tagged;
use crate::mdns;

/// The window's width, in logical pixels; its height follows the contents.
const WIDTH: f32 = 400.0;
const MARGIN: f32 = 8.0;
/// Width of each text field; the host's search button comes after it.
const FIELD_WIDTH: f32 = 260.0;

/// What the dialog edits; also what it returns on Connect.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Fields {
    pub host: String,
    pub user: String,
    pub password: String,
    /// "Remember host and user".
    pub remember_target: bool,
    /// "Remember password"; ignored without a keyring.
    pub remember_password: bool,
    /// `remember_password` is the user's own choice. Until then it follows
    /// whether the keyring has a password for the host and user.
    pub password_choice_made: bool,
}

// By hand so the password never reaches a log line.
impl std::fmt::Debug for Fields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fields")
            .field("host", &self.host)
            .field("user", &self.user)
            .field("password", &if self.password.is_empty() { "" } else { "<redacted>" })
            .field("remember_target", &self.remember_target)
            .field("remember_password", &self.remember_password)
            .field("password_choice_made", &self.password_choice_made)
            .finish()
    }
}

impl Fields {
    /// What to do about the keyring password once connected: save it, forget
    /// it, or (`None`) leave it alone. Only a checkbox unticked by hand
    /// forgets; one that merely starts out that way may mean the keyring was
    /// locked when it was asked.
    pub fn password_choice(&self) -> Option<bool> {
        (self.remember_password || self.password_choice_made).then_some(self.remember_password)
    }

    /// Ready to connect; an empty password is fine when one is saved.
    fn complete(&self, saved: bool) -> bool {
        !self.host.trim().is_empty() && !self.user.trim().is_empty() && (saved || !self.password.is_empty())
    }
}

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    view_format: wgpu::TextureFormat,
    egui: egui_wgpu::Renderer,
    state: egui_winit::State,
}

struct Dialog {
    instance: wgpu::Instance,
    ctx: egui::Context,
    gpu: Option<Gpu>,
    form: Form,
    browser: Arc<mdns::Browser>,
    result: Option<Fields>,
    failure: Option<anyhow::Error>,
    repaint_at: Option<Instant>,
}

/// The dialog's contents, apart from the window they are drawn in.
struct Form {
    fields: Fields,
    error: Option<String>,
    focused: bool,
    /// Asks whether a password is saved for (host, user).
    has_saved: Box<dyn Fn(&str, &str) -> bool>,
    /// Answer for the host and user as of the last lookup. Refreshed when
    /// those fields lose focus, not per frame, since it's a D-Bus call.
    saved: bool,
    /// The host and user `saved` is about.
    looked_up: (String, String),
    /// Whether the keyring works; its checkbox is hidden without one.
    keyring: bool,
    /// The Macs found on the network so far.
    discovered: Box<dyn Fn() -> mdns::Found>,
    /// Height of the contents, as of the last layout.
    height: f32,
    /// Somewhere to click on the password checkbox.
    #[cfg(test)]
    password_box: egui::Pos2,
    /// The button listing Macs, and the Macs in its list when open.
    #[cfg(test)]
    mac_button: egui::Rect,
    /// The text fields, top to bottom, as of the last layout.
    #[cfg(test)]
    field_rects: Vec<egui::Rect>,
    #[cfg(test)]
    mac_items: Vec<egui::Pos2>,
}

impl Form {
    fn new(
        fields: Fields,
        error: Option<String>,
        keyring: bool,
        has_saved: impl Fn(&str, &str) -> bool + 'static,
        discovered: impl Fn() -> mdns::Found + 'static,
    ) -> Self {
        let mut form = Self {
            fields,
            error,
            focused: false,
            has_saved: Box::new(has_saved),
            saved: false,
            looked_up: Default::default(),
            keyring,
            discovered: Box::new(discovered),
            height: 0.0,
            #[cfg(test)]
            password_box: Default::default(),
            #[cfg(test)]
            mac_button: egui::Rect::NOTHING,
            #[cfg(test)]
            field_rects: Vec::new(),
            #[cfg(test)]
            mac_items: Vec::new(),
        };
        // Leaves the checkbox as given, so that it survives a failed attempt
        // even when the Mac rejected the saved password and it's gone.
        form.look_up();
        form
    }

    /// Asks the keyring if the host or user changed; returns whether it did.
    fn look_up(&mut self) -> bool {
        let (h, u) = (self.fields.host.trim(), self.fields.user.trim());
        if (h, u) == (&self.looked_up.0, &self.looked_up.1) {
            return false;
        }
        self.saved = !h.is_empty() && !u.is_empty() && (self.has_saved)(h, u);
        self.looked_up = (h.to_owned(), u.to_owned());
        true
    }

    /// Lays the form out without showing it, to size the window.
    fn measure(&mut self) -> f32 {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(WIDTH, 2000.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = egui::Context::default().run_ui(input, |ui| {
            self.ui(ui);
        });
        // Never drawn; egui objects to dropping these unnoticed.
        out.textures_delta.clear();
        self.focused = false;
        self.height.ceil()
    }

    /// Lays out the form; returns `Some(true)` on Connect, `Some(false)` on
    /// Cancel.
    fn ui(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        let mut action = None;
        let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        // While the list of Macs is open, Esc closes it and Enter picks a
        // Mac; neither closes the dialog.
        let list_open = egui::Popup::is_any_open(ui.ctx());
        let pick = enter && list_open;
        if pick {
            // egui would also click whatever has the focus, e.g. a checkbox.
            ui.input_mut(|i| {
                i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, .. }));
            });
        }
        let (enter, esc) = (enter && !list_open, esc && !list_open);
        let found = (self.discovered)();
        let mut picker = Picker { picked: None, button: egui::Rect::NOTHING, items: Vec::new() };
        #[cfg(test)]
        self.field_rects.clear();
        let frame = egui::Frame::central_panel(ui.style()).inner_margin(MARGIN);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui.add_space(4.0);
            ui.heading("Connect to a Mac");
            ui.add_space(8.0);
            let focus_first = !self.focused;
            let f = &mut self.fields;
            let mut focus = None;
            let mut target_changed = false;
            egui::Grid::new("fields").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                for (label, value, secret) in
                    [("Host", &mut f.host, false), ("User", &mut f.user, false), ("Password", &mut f.password, true)]
                {
                    ui.label(label);
                    let empty = value.is_empty();
                    // In the field, not on a line of its own that would come
                    // and go.
                    let hint = if secret && self.saved { "Saved in keyring" } else { "" };
                    let edit = egui::TextEdit::singleline(value).password(secret).hint_text(hint);
                    let r = if label == "Host" {
                        ui.horizontal(|ui| {
                            let r = ui.add(edit.desired_width(FIELD_WIDTH));
                            picker = mac_picker(ui, &found, enter, pick, r.rect.height());
                            r
                        })
                        .inner
                    } else {
                        ui.add(edit.desired_width(FIELD_WIDTH))
                    };
                    #[cfg(test)]
                    self.field_rects.push(r.rect);
                    // The password comes last and is the fallback, so there
                    // is always a focus, and Enter connects from it.
                    if focus.is_none() && (empty || secret) {
                        focus = Some(r.id);
                    }
                    target_changed |= !secret && r.lost_focus();
                    ui.end_row();
                }
            });
            if focus_first {
                if let Some(id) = focus {
                    ui.memory_mut(|m| m.request_focus(id));
                }
                self.focused = true;
            }
            #[cfg(test)]
            {
                self.mac_button = picker.button;
                self.mac_items = picker.items;
            }
            if let Some(host) = picker.picked {
                self.fields.host = host;
                target_changed = true;
                // On to the first empty field, or the password.
                self.focused = false;
                ui.ctx().request_repaint();
            }
            // A click on the checkbox can be what takes the focus off a
            // changed host or user; it's about the tick that was on screen.
            let shown = self.fields.remember_password;
            // Before the checkbox and Connect act on it. Enter may come while
            // a changed host or user still has the focus.
            if (target_changed || enter) && self.look_up() && !self.fields.password_choice_made {
                self.fields.remember_password = self.saved;
            }
            let f = &mut self.fields;
            ui.add_space(4.0);
            // Enter also clicks a focused checkbox, but here it means Connect
            // and must not change what gets remembered on the way.
            let toggled = |ui: &mut egui::Ui, mut on: bool, label| ui.checkbox(&mut on, label).clicked() && !enter;
            if toggled(ui, f.remember_target, "Remember host and user") {
                f.remember_target = !f.remember_target;
            }
            #[cfg(test)]
            {
                self.password_box = ui.cursor().left_top() + egui::vec2(8.0, 8.0);
            }
            if self.keyring && toggled(ui, f.remember_password, "Remember password (in the desktop keyring)") {
                f.remember_password = !shown;
                f.password_choice_made = true;
            }
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(8.0);
            let ready = f.complete(self.saved);
            if enter && !ready {
                // Enter took the focus off the field; go to what's missing.
                self.focused = false;
                ui.ctx().request_repaint();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if ui.add_enabled(ready, egui::Button::new("Connect")).clicked() || (enter && ready) {
                    action = Some(true);
                }
                if ui.button("Cancel").clicked() || esc {
                    action = Some(false);
                }
            });
            // The panel itself fills the window, so go by where the next
            // widget would be.
            self.height = ui.cursor().top() - ui.spacing().item_spacing.y + MARGIN;
        });
        action
    }
}

/// What [`mac_picker`] did this frame.
struct Picker {
    /// The host to connect to, once a Mac is picked.
    picked: Option<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    button: egui::Rect,
    #[cfg_attr(not(test), allow(dead_code))]
    items: Vec<egui::Pos2>,
}

/// A button that lists the Macs on the network, for filling in the host;
/// square, as tall as the field beside it. `pick` picks the focused Mac from
/// the open list.
fn mac_picker(ui: &mut egui::Ui, found: &mdns::Found, enter: bool, pick: bool, height: f32) -> Picker {
    let size = egui::Vec2::splat(height);
    let button = ui.add_sized(size, egui::Button::new("🔍")).on_hover_text("Find Macs on this network");
    let mut picker = Picker { picked: None, button: button.rect, items: Vec::new() };
    // Enter on the focused button means Connect, as on the checkboxes.
    egui::Popup::menu(&button)
        .open_memory((button.clicked() && !enter).then_some(egui::SetOpenCommand::Toggle))
        .align(egui::RectAlign::BOTTOM_END)
        .width(FIELD_WIDTH)
        .show(|ui| {
            ui.label(egui::RichText::new("Macs with Screen Sharing on").small().weak());
            let note = match (&found.error, found.macs.is_empty(), found.settled) {
                (Some(e), ..) => Some(e.as_str()),
                (None, true, false) => Some("Searching…"),
                (None, true, true) => Some("None found"),
                (None, false, _) => None,
            };
            if let Some(note) = note {
                ui.label(note);
            }
            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                let mut rows = Vec::new();
                for mac in &found.macs {
                    let address = egui::RichText::new(mac.address.to_string()).weak();
                    // By name, so the focus stays on a Mac as others come and go.
                    let id = egui::UiBuilder::new().id(egui::Id::new(("mac", &mac.name)));
                    let r = ui
                        .scope_builder(id, |ui| ui.add(egui::Button::new(&mac.name).right_text(address)))
                        .inner
                        .on_hover_text(&mac.host);
                    picker.items.push(r.rect.center());
                    if r.clicked() {
                        picker.picked = Some(mac.target());
                    }
                    if r.gained_focus() {
                        r.scroll_to_me(None);
                    }
                    rows.push(r);
                }
                if rows.is_empty() {
                    return;
                }
                // The focus belongs in the list while it's open, and shows
                // what Enter picks.
                let focused = rows.iter().position(|r| r.has_focus());
                let at = focused.unwrap_or(0);
                if pick {
                    picker.picked = Some(found.macs[at].target());
                    ui.close();
                    return;
                }
                // egui's own arrow keys would also go to widgets behind the
                // list.
                let arrows = egui::EventFilter { vertical_arrows: true, horizontal_arrows: true, ..Default::default() };
                ui.memory_mut(|m| m.set_focus_lock_filter(rows[at].id, arrows));
                let (up, down) = ui.input(|i| (i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
                let to = match focused {
                    None => 0,
                    Some(_) if up => at.saturating_sub(1),
                    Some(_) if down => (at + 1).min(rows.len() - 1),
                    Some(_) => at,
                };
                if focused != Some(to) {
                    rows[to].request_focus();
                    rows[to].scroll_to_me(None);
                    ui.ctx().request_repaint();
                }
            });
        });
    picker
}

impl Dialog {
    fn create(&mut self, el: &ActiveEventLoop) -> Result<Gpu> {
        let attrs = super::app_window_attributes()
            .with_title("Connect — pippin")
            .with_inner_size(LogicalSize::new(WIDTH, self.form.measure()))
            .with_resizable(false);
        let window = Arc::new(el.create_window(attrs).context("creating dialog window")?);
        // Redraws only when the Macs found change.
        let w = window.clone();
        self.browser.on_change(move || w.request_redraw());
        let size = window.inner_size();
        let surface = self.instance.create_surface(window.clone()).context("creating surface")?;
        let adapter = pollster::block_on(self.instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .context("no GPU adapter for the dialog")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pippin dialog"),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .context("creating GPU device")?;
        let caps = surface.get_capabilities(&adapter);
        // egui blends in gamma space and wants a non-sRGB target. GLES
        // surfaces (winit under Wayland/X11) only offer non-sRGB formats
        // and don't support SURFACE_VIEW_FORMATS, so prefer one directly.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                !f.is_srgb()
                    && matches!(f.remove_srgb_suffix(), wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)
            })
            .or_else(|| {
                caps.formats
                    .iter()
                    .copied()
                    .find(|f| matches!(f.remove_srgb_suffix(), wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            })
            .or_else(|| caps.formats.first().copied())
            .context("the dialog surface supports no formats")?;
        let view_format = format.remove_srgb_suffix();
        let surface_view_formats = if view_format != format
            && adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS)
        {
            vec![view_format]
        } else {
            vec![]
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: *caps.alpha_modes.first().context("the dialog surface supports no alpha modes")?,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: surface_view_formats,
        };
        surface.configure(&device, &config);
        let egui = egui_wgpu::Renderer::new(&device, view_format, Default::default());
        let state = egui_winit::State::new(
            self.ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        Ok(Gpu { window, surface, device, queue, config, view_format, egui, state })
    }

    fn redraw(&mut self, el: &ActiveEventLoop) {
        let Some(mut gpu) = self.gpu.take() else { return };
        let raw = gpu.state.take_egui_input(&gpu.window);
        let ctx = self.ctx.clone();
        let mut action = None;
        let mut out = ctx.run_ui(raw, |ui| action = action.or(self.form.ui(ui)));
        gpu.state.handle_platform_output(&gpu.window, out.platform_output);
        let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay);
        self.repaint_at = delay.filter(|d| *d < Duration::from_secs(3600)).map(|d| Instant::now() + d);
        let jobs = ctx.tessellate(out.shapes, out.pixels_per_point);
        for (id, deltas) in out.textures_delta.set.drain() {
            for delta in deltas {
                gpu.egui.update_texture(&gpu.device, &gpu.queue, id, &delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [gpu.config.width, gpu.config.height],
            pixels_per_point: out.pixels_per_point,
        };
        match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                let view = frame
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor { format: Some(gpu.view_format), ..Default::default() });
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                let extra = gpu.egui.update_buffers(&gpu.device, &gpu.queue, &mut enc, &jobs, &screen);
                {
                    let mut pass = enc
                        .begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("dialog"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view: &view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    // The central panel paints the whole window.
                                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                    store: wgpu::StoreOp::Store,
                                },
                            })],
                            ..Default::default()
                        })
                        .forget_lifetime();
                    gpu.egui.render(&mut pass, &jobs, &screen);
                }
                gpu.queue.submit(extra.into_iter().chain([enc.finish()]));
                gpu.window.pre_present_notify();
                gpu.queue.present(frame);
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                gpu.window.request_redraw();
            }
            _ => {}
        }
        for id in out.textures_delta.free.drain() {
            gpu.egui.free_texture(&id);
        }
        self.gpu = Some(gpu);
        match action {
            Some(true) => {
                self.result = Some(self.form.fields.clone());
                el.exit();
            }
            Some(false) => el.exit(),
            None => {}
        }
    }
}

impl ApplicationHandler<Tagged> for Dialog {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        match self.create(el) {
            Ok(g) => {
                g.window.request_redraw();
                self.gpu = Some(g);
            }
            Err(e) => {
                self.failure = Some(e);
                el.exit();
            }
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, _event: Tagged) {}

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(gpu) = &mut self.gpu else { return };
        let resp = gpu.state.on_window_event(&gpu.window, &event);
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                gpu.config.width = size.width;
                gpu.config.height = size.height;
                gpu.surface.configure(&gpu.device, &gpu.config);
                gpu.window.request_redraw();
            }
            WindowEvent::RedrawRequested => return self.redraw(el),
            _ => {}
        }
        if resp.repaint {
            gpu.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.repaint_at {
            Some(t) if Instant::now() >= t => {
                self.repaint_at = None;
                if let Some(g) = &self.gpu {
                    g.window.request_redraw();
                }
                el.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// Shows the dialog until Connect (returns the fields) or Cancel / close
/// (returns `None`). `error` is shown under the fields, e.g. after the host
/// rejected the previous attempt.
/// `has_saved` tells whether a password is stored for a host and user; an
/// empty password field may then be submitted. `keyring` false hides the
/// password checkbox.
pub fn run(
    el: &mut EventLoop<Tagged>,
    fields: Fields,
    error: Option<String>,
    keyring: bool,
    has_saved: impl Fn(&str, &str) -> bool + 'static,
) -> Result<Option<Fields>> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(
        el.owned_display_handle(),
    )));
    let browser = Arc::new(mdns::Browser::start());
    let found = {
        let browser = browser.clone();
        move || browser.found()
    };
    let mut app = Dialog {
        instance,
        ctx: egui::Context::default(),
        gpu: None,
        form: Form::new(fields, error, keyring, has_saved, found),
        browser,
        result: None,
        failure: None,
        repaint_at: None,
    };
    let ran = el.run_app_on_demand(&mut app);
    // Drops its hold on the window here, on this thread.
    app.browser.stop();
    ran?;
    if let Some(e) = app.failure {
        return Err(e);
    }
    Ok(app.result.map(|mut f| {
        f.host = f.host.trim().to_owned();
        f.user = f.user.trim().to_owned();
        f
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_password() {
        let f = Fields { host: "mac".into(), user: "alice".into(), password: "hunter2".into(), ..Default::default() };
        let s = format!("{f:?}");
        assert!(!s.contains("hunter2") && s.contains("alice"), "{s}");
    }

    const CTRL_A: egui::Modifiers = egui::Modifiers::COMMAND;

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// Runs a form without a window; the keyring has a password for
    /// alice@mac and counts how often it's asked.
    struct Run {
        form: Form,
        ctx: egui::Context,
        lookups: std::rc::Rc<std::cell::Cell<u32>>,
    }

    /// What the browser has found in these tests.
    fn found() -> mdns::Found {
        let mac = |name: &str, host: &str, ip: [u8; 4]| mdns::Mac {
            name: name.into(),
            host: host.into(),
            address: ip.into(),
        };
        mdns::Found {
            macs: vec![mac("Alice's Mac", "Alices-Mac.local", [10, 0, 0, 2]), mac("Studio", "", [10, 0, 0, 3])],
            settled: true,
            error: None,
        }
    }

    impl Run {
        fn new(fields: Fields, error: Option<&str>, keyring: bool) -> Self {
            let lookups = std::rc::Rc::<std::cell::Cell<u32>>::default();
            let count = lookups.clone();
            let has_saved = move |h: &str, u: &str| {
                count.set(count.get() + 1);
                keyring && (h, u) == ("mac", "alice")
            };
            let form = Form::new(fields, error.map(Into::into), keyring, has_saved, found);
            let mut run = Self { form, ctx: Default::default(), lookups };
            run.send(vec![]);
            run
        }

        /// A click, over three frames like a real one.
        fn click(&mut self, pos: egui::Pos2) -> Option<bool> {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.send(vec![egui::Event::PointerMoved(pos)]);
            self.send(vec![button(true)]);
            let action = self.send(vec![button(false)]);
            // The popup shows from the frame after the click.
            self.send(vec![]);
            action
        }

        fn list_open(&self) -> bool {
            egui::Popup::is_any_open(&self.ctx)
        }

        /// One frame with these events.
        fn send(&mut self, events: Vec<egui::Event>) -> Option<bool> {
            let mut action = None;
            let input = egui::RawInput { events, ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| action = action.or(self.form.ui(ui)));
            out.textures_delta.clear();
            action
        }

        fn press(&mut self, k: egui::Key) -> Option<bool> {
            self.send(vec![key(k, egui::Modifiers::NONE)])
        }

        /// Replaces the focused field's text.
        fn retype(&mut self, text: &str) {
            self.send(vec![key(egui::Key::A, CTRL_A), egui::Event::Text(text.into())]);
        }
    }

    fn fields(host: &str, user: &str, remember: bool) -> Fields {
        Fields {
            host: host.into(),
            user: user.into(),
            remember_target: remember,
            remember_password: remember,
            ..Default::default()
        }
    }

    #[test]
    fn enter_connects_when_everything_is_remembered() {
        let mut run = Run::new(fields("mac", "alice", true), None, true);
        for _ in 0..5 {
            assert_eq!(run.send(vec![]), None);
        }
        assert_eq!(run.press(egui::Key::Enter), Some(true));
        assert_eq!(run.form.fields, fields("mac", "alice", true));
        assert_eq!(run.lookups.get(), 1, "not per frame");
    }

    #[test]
    fn enter_on_a_checkbox_connects_without_toggling_it() {
        for tabs in [1, 2] {
            let mut run = Run::new(fields("mac", "alice", true), None, true);
            for _ in 0..tabs {
                run.press(egui::Key::Tab);
                run.send(vec![]);
            }
            assert_eq!(run.press(egui::Key::Enter), Some(true));
            assert_eq!(run.form.fields, fields("mac", "alice", true));
            // Space does toggle, so the focus was on a checkbox.
            run.press(egui::Key::Space);
            let f = &run.form.fields;
            assert_eq!((f.remember_target, f.remember_password), (tabs != 1, tabs != 2));
            assert_eq!(f.password_choice_made, tabs == 2);
        }
    }

    #[test]
    fn password_tick_follows_the_account_until_chosen() {
        for chosen in [false, true] {
            // No user, so it has the focus.
            let mut f = fields("mac", "", false);
            f.password = "pw".into();
            f.password_choice_made = chosen;
            let mut run = Run::new(f, None, true);
            run.retype("alice");
            assert!(!run.form.fields.remember_password, "not while typing");
            // Enter straight from the field: the tick must be right by then,
            // or connecting would forget a saved password.
            assert_eq!(run.press(egui::Key::Enter), Some(true));
            assert_eq!(run.form.fields.remember_password, !chosen);
            assert_eq!(run.form.fields.user, "alice");
        }
    }

    #[test]
    fn clicking_the_password_box_from_a_changed_field_does_what_it_shows() {
        let mut f = fields("mac", "", false);
        f.password = "pw".into();
        let mut run = Run::new(f, None, true);
        run.retype("alice");
        let pos = run.form.password_box;
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run.send(vec![egui::Event::PointerMoved(pos)]);
        run.send(vec![button(true)]);
        run.send(vec![button(false)]);
        // It was unticked on screen, so the click ticks it, although the
        // lookup it triggered would have done so too.
        assert_eq!(run.lookups.get(), 1);
        assert_eq!(run.form.fields.password_choice(), Some(true));
        assert!(run.form.fields.password_choice_made);
    }

    #[test]
    fn only_unticking_by_hand_forgets() {
        let mut f = fields("mac", "bob", false);
        assert_eq!(f.password_choice(), None);
        f.password_choice_made = true;
        assert_eq!(f.password_choice(), Some(false));
        assert_eq!(fields("mac", "alice", true).password_choice(), Some(true));
    }

    #[test]
    fn ticks_survive_a_retry() {
        // The keyring has nothing for bob (any more).
        let mut run = Run::new(fields("mac", "bob", true), Some("Wrong user name or password"), true);
        assert_eq!(run.press(egui::Key::Enter), None, "needs a password");
        run.send(vec![]); // moves the focus back there
        run.retype("pw");
        assert_eq!(run.press(egui::Key::Enter), Some(true));
        assert_eq!(run.form.fields, Fields { password: "pw".into(), ..fields("mac", "bob", true) });
    }

    #[test]
    fn picking_a_mac_fills_in_the_host() {
        let mut run = Run::new(fields("", "alice", false), None, true);
        assert!(run.form.mac_items.is_empty());
        run.click(run.form.mac_button.center());
        assert!(run.list_open());
        assert_eq!(run.form.mac_items.len(), 2, "the list shows the Macs");
        assert_eq!(run.click(run.form.mac_items[0]), None);
        assert!(!run.list_open());
        assert_eq!(run.form.fields.host, "Alices-Mac.local");
        // None before: there was no host to ask about.
        assert_eq!(run.lookups.get(), 1, "looked up the new host");
        // The focus moved on to the password.
        run.retype("pw");
        assert_eq!(run.form.fields.password, "pw");
        assert_eq!(run.press(egui::Key::Enter), Some(true));
    }

    #[test]
    fn a_mac_without_a_host_name_fills_in_its_address() {
        let mut run = Run::new(fields("", "alice", false), None, true);
        run.click(run.form.mac_button.center());
        run.click(run.form.mac_items[1]);
        assert_eq!(run.form.fields.host, "10.0.0.3");
    }

    #[test]
    fn keys_close_the_list_before_the_dialog() {
        let mut run = Run::new(fields("mac", "alice", true), None, true);
        run.click(run.form.mac_button.center());
        assert!(run.list_open());
        assert_eq!(run.press(egui::Key::Escape), None);
        assert!(!run.list_open());
        assert_eq!(run.form.fields.host, "mac");
        assert_eq!(run.press(egui::Key::Escape), Some(false));
    }

    #[test]
    fn enter_picks_from_the_list_and_closes_it() {
        // The focus starts on the password, then the two checkboxes.
        for tabs in 0..3 {
            for (downs, host) in [(0, "Alices-Mac.local"), (1, "10.0.0.3")] {
                let mut run = Run::new(fields("mac", "alice", true), None, true);
                for _ in 0..tabs {
                    run.press(egui::Key::Tab);
                    run.send(vec![]);
                }
                run.click(run.form.mac_button.center());
                run.send(vec![]);
                for _ in 0..downs {
                    run.press(egui::Key::ArrowDown);
                    run.send(vec![]);
                }
                assert_eq!(run.press(egui::Key::Enter), None, "doesn't connect from the list");
                run.send(vec![]);
                assert!(!run.list_open());
                let f = &run.form.fields;
                assert_eq!(f.host, host);
                assert!(f.remember_target, "not toggled");
                assert!(!f.password_choice_made, "not toggled");
            }
        }
    }

    #[test]
    fn enter_in_an_empty_list_changes_nothing() {
        // All the way round, so also from Cancel and the list's button.
        for tabs in 0..8 {
            let mut run = Run::new(fields("mac", "alice", true), None, true);
            run.form.discovered = Box::new(Default::default);
            for _ in 0..tabs {
                run.press(egui::Key::Tab);
                run.send(vec![]);
            }
            run.click(run.form.mac_button.center());
            assert_eq!(run.press(egui::Key::Enter), None);
            run.send(vec![]);
            assert!(run.list_open(), "still searching");
            assert_eq!(run.form.fields, fields("mac", "alice", true));
        }
    }

    #[test]
    fn the_focus_stays_on_a_mac_as_others_appear() {
        let mut run = Run::new(fields("", "alice", false), None, true);
        run.form.discovered = Box::new(|| mdns::Found { macs: found().macs.split_off(1), ..found() });
        run.click(run.form.mac_button.center());
        run.send(vec![]);
        run.form.discovered = Box::new(found);
        run.send(vec![]);
        run.press(egui::Key::Enter);
        assert_eq!(run.form.fields.host, "10.0.0.3");
    }

    #[test]
    fn enter_on_the_list_button_connects() {
        let mut run = Run::new(fields("mac", "alice", true), None, true);
        // Back from the password, past the user, to the button.
        for _ in 0..2 {
            run.send(vec![key(egui::Key::Tab, egui::Modifiers::SHIFT)]);
            run.send(vec![]);
        }
        assert_eq!(run.press(egui::Key::Enter), Some(true));
        assert!(!run.list_open());
        // Space opens it.
        run.press(egui::Key::Space);
        run.send(vec![]);
        assert!(run.list_open());
    }

    #[test]
    fn fields_line_up_and_fit_the_window() {
        for keyring in [false, true] {
            let run = Run::new(fields("mac", "alice", true), None, keyring);
            let [host, user, password] = run.form.field_rects[..] else { panic!("three fields") };
            for r in [user, password] {
                assert_eq!((r.left(), r.width()), (host.left(), host.width()));
            }
            let button = run.form.mac_button;
            assert!(button.left() > host.right(), "after the host field");
            assert_eq!((button.top(), button.bottom()), (host.top(), host.bottom()), "as tall as the field");
            assert!(button.right() <= WIDTH - MARGIN, "inside the window: {button:?}");
        }
    }

    #[test]
    fn height_fits_the_contents() {
        let height = |error, keyring| Run::new(fields("mac", "alice", true), error, keyring).form.measure();
        let plain = height(None, true);
        assert!(height(None, false) < plain);
        let short = height(Some("Wrong user name or password"), true);
        assert!(short > plain);
        assert!(height(Some(&"a long error that wraps ".repeat(8)), true) > short + 20.0);
    }
}
