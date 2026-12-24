// SPDX-License-Identifier: GPL-2.0-or-later
use gdk_pixbuf::Pixbuf;
use gio::prelude::*;
use gtk::{gdk, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Rect = (i32, i32, i32, i32);
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";
const SHELL: &str = "org.gnome.Shell";
const EXTENSION: &str = "org.directscreenshot.Overview";
const EXTENSION_PATH: &str = "/org/directscreenshot/Overview";
const FILTER: &str = "org.gnome.shell.extensions.colorblind-filters-advanced";
const MEDIA: &str = "org.gnome.settings-daemon.plugins.media-keys";
const CUSTOM: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const GUI_CANCELLED: i32 = 2;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Area,
    Screen,
    Window,
}

impl Mode {
    fn flag(self) -> &'static str {
        match self {
            Self::Area => "--area",
            Self::Screen => "--screen",
            Self::Window => "--window",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    save_dir: PathBuf,
    save_enabled: bool,
    clipboard_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            save_dir: glib::home_dir().join("Pictures/Screenshots"),
            save_enabled: true,
            clipboard_enabled: true,
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        glib::user_config_dir().join("direct-screenshot/settings.json")
    }

    fn load() -> Self {
        fs::read(Self::path())
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<()> {
        let path = Self::path();
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(temp.as_file_mut(), self)?;
        temp.persist(path)?;
        Ok(())
    }
}

fn checked(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if !status.success() {
        return Err(format!("{command:?} exited with {status}").into());
    }
    Ok(())
}

fn portal_capture(bus: &gio::DBusConnection, destination: &Path) -> Result<()> {
    let token = format!(
        "direct_screenshot_{}",
        glib::uuid_string_random().replace('-', "")
    );
    let sender = bus.unique_name().ok_or("Missing session bus name")?;
    let request = format!(
        "{PORTAL_PATH}/request/{}/{token}",
        sender.trim_start_matches(':').replace('.', "_")
    );
    let event_loop = glib::MainLoop::new(None, false);
    let response = Rc::new(RefCell::new(None));
    let response_signal = response.clone();
    let response_loop = event_loop.clone();
    let subscription = bus.signal_subscribe(
        Some(PORTAL),
        Some("org.freedesktop.portal.Request"),
        Some("Response"),
        Some(&request),
        None,
        gio::DBusSignalFlags::NO_MATCH_RULE,
        move |_, _, _, _, _, value| {
            *response_signal.borrow_mut() = value.get::<(u32, HashMap<String, glib::Variant>)>();
            response_loop.quit();
        },
    );
    let options = HashMap::from([
        ("handle_token", token.to_variant()),
        ("interactive", false.to_variant()),
    ]);
    let call = bus.call_sync(
        Some(PORTAL),
        PORTAL_PATH,
        SCREENSHOT,
        "Screenshot",
        Some(&("", options).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    );
    if call.is_ok() && response.borrow().is_none() {
        let timed_out = Rc::new(Cell::new(false));
        let timeout_flag = timed_out.clone();
        let timeout_loop = event_loop.clone();
        let timeout = glib::timeout_add_local_once(Duration::from_secs(5), move || {
            timeout_flag.set(true);
            timeout_loop.quit();
        });
        event_loop.run();
        if !timed_out.get() {
            timeout.remove();
        }
    }
    bus.signal_unsubscribe(subscription);
    call?;
    let (code, values) = response.take().ok_or("Screenshot portal timed out")?;
    if code != 0 {
        return Err(format!("Screenshot portal returned {code}").into());
    }
    let uri = values
        .get("uri")
        .and_then(|v| v.get::<String>())
        .ok_or("Missing screenshot URI")?;
    let path = gio::File::for_uri(&uri)
        .path()
        .ok_or("Screenshot URI is not a local file")?;
    if fs::rename(&path, destination).is_err() {
        fs::copy(&path, destination)?;
        fs::remove_file(path)?;
    }
    Ok(())
}

fn portal_bus() -> Option<gio::DBusConnection> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    bus.call_sync(
        Some(PORTAL),
        PORTAL_PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(SCREENSHOT, "version").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
    )
    .ok()?;
    Some(bus)
}

fn call_extension(
    bus: &gio::DBusConnection,
    interface: &str,
    method: &str,
    parameters: Option<&glib::Variant>,
    timeout_ms: i32,
) -> std::result::Result<glib::Variant, glib::Error> {
    bus.call_sync(
        Some(SHELL),
        EXTENSION_PATH,
        interface,
        method,
        parameters,
        None,
        gio::DBusCallFlags::NONE,
        timeout_ms,
        gio::Cancellable::NONE,
    )
}

fn capture_overview(clipboard: bool, save: bool) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let parameters = (clipboard, save).to_variant();
    call_extension(&bus, EXTENSION, "StartIfOverview", Some(&parameters), 1000)
        .ok()
        .and_then(|value| value.get::<(bool,)>())
        .is_some_and(|(started,)| started)
}

/// Session bus, if the running Shell extension can capture directly.
fn shell_bus() -> Option<gio::DBusConnection> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let introspectable = "org.freedesktop.DBus.Introspectable";
    let (xml,) = call_extension(&bus, introspectable, "Introspect", None, 1000)
        .ok()?
        .get::<(String,)>()?;
    gio::DBusNodeInfo::for_xml(&xml)
        .ok()?
        .lookup_interface(EXTENSION)?
        .lookup_method("CaptureSelection")?;
    Some(bus)
}

/// Capture the screen, or only `area` in Shell coordinates.
fn shell_capture(bus: &gio::DBusConnection, destination: &Path, area: Option<Rect>) -> Result<()> {
    let destination = destination.to_str().ok_or("Invalid screenshot path")?;
    let (method, parameters) = match area {
        Some((x, y, w, h)) => ("CaptureArea", (destination, x, y, w, h).to_variant()),
        None => ("Capture", (destination,).to_variant()),
    };
    call_extension(bus, EXTENSION, method, Some(&parameters), 10000)?;
    Ok(())
}

/// Let the user select an area on any monitor. Returns false when cancelled.
fn shell_capture_selection(bus: &gio::DBusConnection, destination: &Path) -> Result<bool> {
    let destination = destination.to_str().ok_or("Invalid screenshot path")?;
    let parameters = (destination,).to_variant();
    // i32::MAX disables the D-Bus timeout: the user decides how long this takes.
    let reply = call_extension(
        bus,
        EXTENSION,
        "CaptureSelection",
        Some(&parameters),
        i32::MAX,
    )?;
    let (captured,) = reply.get::<(bool,)>().ok_or("Invalid Shell response")?;
    Ok(captured)
}

fn focused_window() -> Result<Rect> {
    let output = Command::new("timeout")
        .args(["3", "computer-use-linux", "windows"])
        .output()?;
    if !output.status.success() {
        return Err("Could not query the focused window".into());
    }
    let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let windows = data["windows"].as_array().ok_or("Missing window list")?;
    let window = windows
        .iter()
        .find(|w| w["focused"] == true)
        .ok_or("No focused window")?;
    let bounds = &window["bounds"];
    let value = |key| -> Result<i32> {
        Ok(i32::try_from(
            bounds[key].as_i64().ok_or("Missing window bounds")?,
        )?)
    };
    let rect = (value("x")?, value("y")?, value("width")?, value("height")?);
    if rect.2 <= 0 || rect.3 <= 0 {
        return Err("Invalid window size".into());
    }
    Ok(rect)
}

struct ColorFilter {
    settings: gio::Settings,
    restore: bool,
    _lock: fs::File,
}

impl ColorFilter {
    fn pause() -> Result<Option<Self>> {
        let dir = glib::user_data_dir()
            .join("gnome-shell/extensions/colorblind-filters-advanced@amyp.codeberg.org/schemas");
        let default = gio::SettingsSchemaSource::default();
        let source = if dir.join("gschemas.compiled").is_file() {
            Some(gio::SettingsSchemaSource::from_directory(
                dir,
                default.as_ref(),
                false,
            )?)
        } else {
            default
        };
        let Some(schema) = source.and_then(|s| s.lookup(FILTER, true)) else {
            return Ok(None);
        };
        let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(glib::user_runtime_dir().join("direct-screenshot-color-filter.lock"))?;
        lock.lock()?;
        let restore = settings.boolean("filter-active");
        if restore {
            settings.set_boolean("filter-active", false)?;
            gio::Settings::sync();
            std::thread::sleep(Duration::from_millis(60));
        }
        Ok(Some(Self {
            settings,
            restore,
            _lock: lock,
        }))
    }
}

impl Drop for ColorFilter {
    fn drop(&mut self) {
        if self.restore {
            if let Err(error) = self.settings.set_boolean("filter-active", true) {
                eprintln!("Unable to restore the color filter: {error}");
            }
            gio::Settings::sync();
        }
    }
}

fn crop(path: &Path, destination: &Path, rect: Rect, reference: Option<Rect>) -> Result<()> {
    let image = Pixbuf::from_file(path)?;
    let (mut x, mut y, mut w, mut h) = rect;
    if let Some((left, top, width, height)) = reference {
        let sx = f64::from(image.width()) / f64::from(width);
        let sy = f64::from(image.height()) / f64::from(height);
        x = (f64::from(x - left) * sx).round() as i32;
        y = (f64::from(y - top) * sy).round() as i32;
        w = (f64::from(w) * sx).round() as i32;
        h = (f64::from(h) * sy).round() as i32;
    }
    let right = x.saturating_add(w).clamp(0, image.width());
    let bottom = y.saturating_add(h).clamp(0, image.height());
    x = x.max(0);
    y = y.max(0);
    if right <= x || bottom <= y {
        return Err("Capture rectangle falls outside the screenshot".into());
    }
    image
        .new_subpixbuf(x, y, right - x, bottom - y)
        .savev(destination, "png", &[])?;
    Ok(())
}

fn desktop_bounds(display: &gdk::Display) -> Option<Rect> {
    let mut monitors = (0..display.n_monitors()).filter_map(|index| display.monitor(index));
    let first = monitors.next()?.geometry();
    let (mut left, mut top) = (first.x(), first.y());
    let (mut right, mut bottom) = (left + first.width(), top + first.height());
    for monitor in monitors {
        let g = monitor.geometry();
        left = left.min(g.x());
        top = top.min(g.y());
        right = right.max(g.x() + g.width());
        bottom = bottom.max(g.y() + g.height());
    }
    Some((left, top, right - left, bottom - top))
}

fn select_area() -> Result<Option<(Rect, Rect)>> {
    let x11 = std::env::var_os("DISPLAY").is_some();
    if x11 {
        gdk::set_allowed_backends("x11");
    }
    gtk::init()?;
    let display = gdk::Display::default().ok_or("No graphical display")?;
    let pointer = display
        .default_seat()
        .and_then(|s| s.pointer())
        .ok_or("No pointer device")?;
    let (_, x, y) = pointer.position();
    let monitor = display
        .monitor_at_point(x, y)
        .ok_or("No monitor under pointer")?;
    let geometry = monitor.geometry();
    let desktop = desktop_bounds(&display).ok_or("No monitor geometry")?;
    let window = gtk::Window::new(if x11 {
        gtk::WindowType::Popup
    } else {
        gtk::WindowType::Toplevel
    });
    window.set_decorated(false);
    window.set_accept_focus(!x11);
    window.set_keep_above(true);
    window.set_app_paintable(true);
    let css = gtk::CssProvider::new();
    css.load_from_data(b"window { background-color: transparent; background-image: none; }")?;
    window
        .style_context()
        .add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let screen = gtk::prelude::GtkWindowExt::screen(&window).ok_or("No screen")?;
    if let Some(visual) = screen.rgba_visual() {
        window.set_visual(Some(&visual));
    }
    window.set_default_size(geometry.width(), geometry.height());
    window.move_(geometry.x(), geometry.y());
    if !x11 {
        window.fullscreen();
    }

    let area = gtk::DrawingArea::new();
    area.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::POINTER_MOTION_MASK,
    );
    window.add(&area);
    let start = Rc::new(Cell::new(None::<(f64, f64)>));
    let end = Rc::new(Cell::new((0.0, 0.0)));
    let selection = Rc::new(Cell::new(None));
    let event_loop = glib::MainLoop::new(None, false);
    let draw_start = start.clone();
    let draw_end = end.clone();
    area.connect_draw(move |widget, context| {
        context.set_operator(gtk::cairo::Operator::Source);
        context.set_source_rgba(0.0, 0.0, 0.0, 0.30);
        context.rectangle(
            0.0,
            0.0,
            f64::from(widget.allocated_width()),
            f64::from(widget.allocated_height()),
        );
        let _ = context.fill();
        if let Some((x, y)) = draw_start.get() {
            let (ex, ey) = draw_end.get();
            context.rectangle(x.min(ex), y.min(ey), (ex - x).abs(), (ey - y).abs());
            context.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            let _ = context.fill_preserve();
            context.set_source_rgba(0.25, 0.65, 1.0, 0.95);
            context.set_line_width(2.0);
            let _ = context.stroke();
        }
        glib::Propagation::Proceed
    });
    let press_start = start.clone();
    let press_end = end.clone();
    let press_loop = event_loop.clone();
    area.connect_button_press_event(move |widget, event| {
        match event.button() {
            1 => {
                press_start.set(Some(event.position()));
                press_end.set(event.position());
                widget.queue_draw();
            }
            3 => press_loop.quit(),
            _ => {}
        }
        glib::Propagation::Stop
    });
    area.connect_motion_notify_event(move |widget, event| {
        if event.state().contains(gdk::ModifierType::BUTTON1_MASK) {
            end.set(event.position());
            widget.queue_draw();
        }
        glib::Propagation::Stop
    });
    let release_selection = selection.clone();
    let release_loop = event_loop.clone();
    area.connect_button_release_event(move |_, event| {
        if let (1, Some((x, y))) = (event.button(), start.get()) {
            let (ex, ey) = event.position();
            let w = (ex - x).abs().round() as i32;
            let h = (ey - y).abs().round() as i32;
            if w > 2 && h > 2 {
                release_selection.set(Some((
                    geometry.x() + x.min(ex).round() as i32,
                    geometry.y() + y.min(ey).round() as i32,
                    w,
                    h,
                )));
            }
            release_loop.quit();
        }
        glib::Propagation::Stop
    });
    let key_loop = event_loop.clone();
    window.connect_key_press_event(move |_, event| {
        if event.keyval() == gdk::keys::constants::Escape {
            key_loop.quit();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    let close_loop = event_loop.clone();
    window.connect_delete_event(move |_, _| {
        close_loop.quit();
        glib::Propagation::Stop
    });
    window.show_all();
    let mut keyboard_grab = None;
    if let Some(surface) = window.window() {
        let cursor = gdk::Cursor::from_name(&display, "crosshair");
        surface.set_cursor(cursor.as_ref());
        if x11 {
            keyboard_grab = display.default_seat().filter(|seat| {
                seat.grab(
                    &surface,
                    gdk::SeatCapabilities::KEYBOARD,
                    false,
                    None,
                    None,
                    None,
                ) == gdk::GrabStatus::Success
            });
        }
    }
    event_loop.run();
    if let Some(seat) = keyboard_grab {
        seat.ungrab();
    }
    window.hide();
    display.sync();
    if selection.get().is_some() {
        std::thread::sleep(Duration::from_millis(60));
    }
    Ok(selection.take().map(|rect| (rect, desktop)))
}

fn copy_image(path: &Path) -> Result<()> {
    let local_bin = glib::home_dir().join(".local/bin/copy2bmp");
    let bin = if local_bin.exists() {
        local_bin
    } else {
        PathBuf::from("copy2bmp")
    };
    let mut child = Command::new(&bin)
        .stdin(fs::File::open(path)?)
        .stdout(Stdio::null())
        // An inherited pipe would keep our caller waiting for EOF until the
        // clipboard owner exits.
        .stderr(Stdio::null())
        .spawn()?;
    // copy2bmp remains alive while it owns the X11 selection. Catch early
    // startup errors without waiting for the clipboard owner to exit.
    let deadline = Instant::now() + Duration::from_millis(150);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Err(
                format!("{} exited before clipboard setup: {status}", bin.display()).into(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn capture_lock(path: &Path) -> Result<Option<fs::File>> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn capture(mode: Mode, clipboard: bool, save_folder: bool, file: Option<PathBuf>) -> Result<bool> {
    let Some(_lock) =
        capture_lock(&glib::user_runtime_dir().join("direct-screenshot-capture.lock"))?
    else {
        return Ok(false);
    };
    let dir = tempfile::tempdir()?;
    let raw = dir.path().join("screen.png");
    let cropped = dir.path().join("crop.png");
    let shell = shell_bus();
    let portal = if shell.is_none() { portal_bus() } else { None };
    let mut area = None;
    if shell.is_some() || portal.is_some() {
        match mode {
            // The Shell shows its own selection on all monitors.
            Mode::Area if shell.is_some() => {}
            Mode::Area => match select_area()? {
                Some((rect, reference)) => area = Some((rect, Some(reference))),
                None => return Ok(false),
            },
            Mode::Window => area = focused_window().ok().map(|rect| (rect, None)),
            Mode::Screen => {}
        }
    }

    // Without window bounds, only gnome-screenshot can find the window itself.
    let direct = mode != Mode::Window || area.is_some();
    let mut image = &raw;
    if let Some(bus) = shell.filter(|_| direct) {
        // The Shell pauses the color filter and encodes only the wanted area.
        if mode == Mode::Area {
            if !shell_capture_selection(&bus, &raw)? {
                return Ok(false);
            }
        } else {
            shell_capture(&bus, &raw, area.map(|(rect, _)| rect))?;
        }
    } else {
        let _filter = ColorFilter::pause()?;
        if let Some(bus) = portal.filter(|_| direct) {
            portal_capture(&bus, &raw)?;
            if let Some((rect, reference)) = area {
                crop(&raw, &cropped, rect, reference)?;
                image = &cropped;
            }
        } else {
            let mut command = Command::new("gnome-screenshot");
            match mode {
                Mode::Area => {
                    command.arg("-a");
                }
                Mode::Window => {
                    command.arg("-w");
                }
                Mode::Screen => {}
            }
            checked(command.arg("-f").arg(&raw))?;
        }
    }
    save_capture(image, clipboard, save_folder, file)?;
    Ok(true)
}

fn save_capture(
    image: &Path,
    clipboard: bool,
    save_folder: bool,
    file: Option<PathBuf>,
) -> Result<()> {
    let mut destination = file;
    if destination.is_none() && save_folder {
        let folder = Settings::load().save_dir;
        fs::create_dir_all(&folder)?;
        let stamp = glib::DateTime::now_local()?.format("%Y%m%d_%H%M%S")?;
        destination = Some(folder.join(format!("screenshot_{stamp}.png")));
    }
    if let Some(destination) = destination {
        fs::copy(image, destination)?;
    }
    if clipboard {
        copy_image(image)?;
    }
    Ok(())
}

const SHORTCUTS: [(&str, &str, &str); 4] = [
    ("Print", "print", "show-screenshot-ui"),
    ("<Ctrl>Print", "ctrlprint", "screenshot"),
    ("<Shift>Print", "shiftprint", "screenshot-area"),
    ("<Alt>Print", "altprint", "screenshot-window"),
];

fn shortcut_path(index: usize) -> String {
    format!(
        "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/direct-paste-{}/",
        SHORTCUTS[index].1
    )
}

fn schema(id: &str) -> Option<gio::SettingsSchema> {
    gio::SettingsSchemaSource::default()?.lookup(id, true)
}

fn read_shortcut(command: &str) -> (u32, u32) {
    let Ok(words) = glib::shell_parse_argv(command) else {
        return (0, 0);
    };
    let mut mode = 1;
    let mut action = 0;
    for word in words.iter().skip(1).filter_map(|arg| arg.to_str()) {
        match word {
            "-s" | "--screen" => mode = 2,
            "-w" | "--window" => mode = 3,
            "--no-save" => action = 1,
            "--no-clipboard" => action = 2,
            _ => {}
        }
    }
    (mode, action)
}

fn shortcut_mappings(backend: Option<&gio::SettingsBackend>) -> [(u32, u32); 4] {
    let mut mappings = [(0, 0); 4];
    let (Some(media), Some(custom)) = (schema(MEDIA), schema(CUSTOM)) else {
        return mappings;
    };
    let media = gio::Settings::new_full(&media, backend, None);
    for path in media.strv("custom-keybindings") {
        let settings = gio::Settings::new_full(&custom, backend, Some(&path));
        let command = settings.string("command");
        if command.contains("direct-screenshot") {
            let binding = settings.string("binding");
            if let Some(index) = SHORTCUTS.iter().position(|(key, _, _)| *key == binding) {
                mappings[index] = read_shortcut(&command);
            }
        }
    }
    mappings
}

fn apply_shortcuts(
    choices: &[(u32, u32)],
    executable: &Path,
    backend: Option<&gio::SettingsBackend>,
) -> Result<()> {
    let media = schema(MEDIA).ok_or("GNOME media key schema is missing")?;
    let custom = schema(CUSTOM).ok_or("GNOME custom key schema is missing")?;
    let shell = schema("org.gnome.shell.keybindings");
    let media = gio::Settings::new_full(&media, backend, None);
    let mut paths: Vec<_> = media
        .strv("custom-keybindings")
        .iter()
        .map(ToString::to_string)
        .collect();
    for (index, &(mode, action)) in choices.iter().enumerate() {
        let (binding, _, builtin) = SHORTCUTS[index];
        let path = shortcut_path(index);
        let shell_settings = shell
            .as_ref()
            .filter(|schema| schema.has_key(builtin))
            .map(|schema| gio::Settings::new_full(schema, backend, None));
        if mode == 0 {
            if paths.contains(&path) {
                paths.retain(|item| item != &path);
                if let Some(settings) = shell_settings {
                    settings.reset(builtin);
                }
            }
            continue;
        }
        let settings = gio::Settings::new_full(&custom, backend, Some(&path));
        let mut command = format!(
            "{} {}",
            glib::shell_quote(executable).to_string_lossy(),
            [Mode::Area, Mode::Screen, Mode::Window][(mode - 1) as usize].flag()
        );
        command.push_str(["", " --no-save", " --no-clipboard"][action as usize]);
        settings.delay();
        settings.set_string("name", &format!("Direct Screenshot ({binding})"))?;
        settings.set_string("command", &command)?;
        settings.set_string("binding", binding)?;
        settings.apply();
        if let Some(settings) = shell_settings {
            settings.set_strv(builtin, Vec::<String>::new())?;
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    media.set_strv("custom-keybindings", paths)?;
    gio::Settings::sync();
    Ok(())
}

fn ko(en: &'static str, korean: &'static str) -> &'static str {
    if std::env::var("LANG").is_ok_and(|lang| lang.starts_with("ko")) {
        korean
    } else {
        en
    }
}

fn dialog(
    parent: &gtk::Window,
    text: &str,
    kind: gtk::MessageType,
    buttons: gtk::ButtonsType,
) -> gtk::ResponseType {
    let dialog =
        gtk::MessageDialog::new(Some(parent), gtk::DialogFlags::MODAL, kind, buttons, text);
    let response = dialog.run();
    dialog.close();
    response
}

fn gui() -> Result<()> {
    gtk::init()?;
    let executable = std::env::current_exe()?;
    let settings = Settings::load();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    let title = ko("Screenshot Utility", "스크린샷 도구");
    window.set_title(title);
    window.set_default_size(560, 320);
    window.set_border_width(18);
    window.set_position(gtk::WindowPosition::Center);
    if let Ok(icon) = Pixbuf::from_read(io::Cursor::new(include_bytes!("../screenshot.png"))) {
        window.set_icon(Some(&icon));
    }
    window.connect_delete_event(|_, _| {
        gtk::main_quit();
        glib::Propagation::Proceed
    });

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    window.add(&content);
    let capture_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.add(&capture_row);
    let copy = gtk::CheckButton::with_label(ko("Copy to Clipboard", "클립보드에 복사"));
    copy.set_active(settings.clipboard_enabled);
    let save = gtk::CheckButton::with_label(ko("Save to Folder", "폴더에 저장"));
    save.set_active(settings.save_enabled);
    let folder = gtk::FileChooserButton::new(
        ko("Select Folder", "폴더 선택"),
        gtk::FileChooserAction::SelectFolder,
    );
    folder.set_current_folder(&settings.save_dir);
    let saved_dir = settings.save_dir;
    let save_current = {
        let copy = copy.clone();
        let save = save.clone();
        let folder = folder.clone();
        move || {
            Settings {
                save_dir: folder.filename().unwrap_or_else(|| saved_dir.clone()),
                save_enabled: save.is_active(),
                clipboard_enabled: copy.is_active(),
            }
            .save()
        }
    };
    let save_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    save_row.add(&copy);
    save_row.add(&save);
    save_row.pack_start(&folder, true, true, 0);
    content.add(&save_row);
    let capture_in_progress = Rc::new(Cell::new(false));
    for (mode, label) in [
        (Mode::Area, ko("Select Area", "영역 지정 캡처")),
        (Mode::Screen, ko("Entire Screen", "전체 화면 캡처")),
        (Mode::Window, ko("Active Window", "활성 창 캡처")),
    ] {
        let button = gtk::Button::with_label(label);
        capture_row.pack_start(&button, true, true, 0);
        let executable = executable.clone();
        let parent = window.clone();
        let save = save.clone();
        let copy = copy.clone();
        let save_current = save_current.clone();
        let capture_in_progress = capture_in_progress.clone();
        let capture_row = capture_row.clone();
        button.connect_clicked(move |_| {
            if capture_in_progress.replace(true) {
                return;
            }
            capture_row.set_sensitive(false);
            if let Err(error) = save_current() {
                capture_in_progress.set(false);
                capture_row.set_sensitive(true);
                dialog(
                    &parent,
                    &error.to_string(),
                    gtk::MessageType::Error,
                    gtk::ButtonsType::Close,
                );
                return;
            }
            let mut child = Command::new(&executable);
            child.args([mode.flag(), "--gui-child"]);
            if !save.is_active() {
                child.arg("--no-save");
            }
            if !copy.is_active() {
                child.arg("--no-clipboard");
            }
            parent.hide();
            let parent = parent.clone();
            let capture_in_progress = capture_in_progress.clone();
            let capture_row = capture_row.clone();
            glib::timeout_add_local_once(Duration::from_millis(120), move || {
                match child.output() {
                    Ok(output) if output.status.success() => gtk::main_quit(),
                    Ok(output) if output.status.code() == Some(GUI_CANCELLED) => {
                        capture_in_progress.set(false);
                        capture_row.set_sensitive(true);
                        parent.show();
                    }
                    result => {
                        let error = match result {
                            Ok(output) => {
                                String::from_utf8_lossy(&output.stderr).trim().to_string()
                            }
                            Err(error) => error.to_string(),
                        };
                        capture_in_progress.set(false);
                        capture_row.set_sensitive(true);
                        parent.show();
                        dialog(
                            &parent,
                            &error,
                            gtk::MessageType::Error,
                            gtk::ButtonsType::Close,
                        );
                    }
                }
            });
        });
    }

    let frame = gtk::Frame::new(Some(ko("Keyboard Shortcuts", "단축키 설정")));
    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(12)
        .margin(12)
        .build();
    frame.add(&grid);
    content.add(&frame);
    let mut choices = Vec::new();
    for (index, (binding, _, _)) in SHORTCUTS.iter().enumerate() {
        let mode = gtk::ComboBoxText::new();
        for text in [
            ko("GNOME Default", "GNOME 기본 설정"),
            ko("Select Area", "영역 지정"),
            ko("Entire Screen", "전체 화면"),
            ko("Active Window", "활성 창"),
        ] {
            mode.append_text(text);
        }
        let action = gtk::ComboBoxText::new();
        for text in [
            ko("Copy and Save", "복사 및 저장"),
            ko("Copy Only", "복사만"),
            ko("Save Only", "저장만"),
        ] {
            action.append_text(text);
        }
        let label = gtk::Label::new(Some(binding.replace('<', "").replace('>', "+").as_str()));
        label.set_xalign(0.0);
        grid.attach(&label, 0, index as i32, 1, 1);
        grid.attach(&mode, 1, index as i32, 1, 1);
        grid.attach(&action, 2, index as i32, 1, 1);
        choices.push((mode, action));
    }
    for ((mode, action), (selected_mode, selected_action)) in
        choices.iter().zip(shortcut_mappings(None))
    {
        mode.set_active(Some(selected_mode));
        action.set_active(Some(selected_action));
        action.set_sensitive(selected_mode != 0);
        let action = action.clone();
        mode.connect_changed(move |mode| action.set_sensitive(mode.active() != Some(0)));
    }
    let apply = gtk::Button::with_label(ko("Apply Shortcuts", "단축키 설정 적용"));
    grid.attach(&apply, 1, 4, 2, 1);
    let parent = window.clone();
    apply.connect_clicked(move |_| {
        if dialog(
            &parent,
            ko(
                "Apply these shortcut settings?",
                "단축키 설정을 적용하시겠습니까?",
            ),
            gtk::MessageType::Question,
            gtk::ButtonsType::YesNo,
        ) == gtk::ResponseType::Yes
        {
            let mappings: Vec<_> = choices
                .iter()
                .map(|(mode, action)| (mode.active().unwrap_or(0), action.active().unwrap_or(0)))
                .collect();
            if let Err(error) = apply_shortcuts(&mappings, &executable, None) {
                dialog(
                    &parent,
                    &error.to_string(),
                    gtk::MessageType::Error,
                    gtk::ButtonsType::Close,
                );
            }
        }
    });
    window.show_all();
    gtk::main();
    Ok(())
}

fn install_launcher() -> Result<()> {
    let executable = std::env::current_exe()?;
    let user_data = glib::user_data_dir();
    let icons = user_data.join("icons");
    let applications = user_data.join("applications");
    fs::create_dir_all(&icons)?;
    fs::create_dir_all(&applications)?;
    let icon = icons.join("direct-screenshot.png");
    fs::write(&icon, include_bytes!("../screenshot.png"))?;
    let quoted_exec = executable
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    fs::write(applications.join("direct-screenshot.desktop"), format!(
        "[Desktop Entry]\nName=Screenshot Utility\nName[ko]=스크린샷 도구\nExec=\"{quoted_exec}\"\nIcon={}\nTerminal=false\nType=Application\nCategories=Utility;\n",
        icon.display()
    ))?;
    Ok(())
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (mut area, mut screen, mut window, mut gui_requested) = (false, false, false, false);
    let (mut clipboard, mut save) = (true, true);
    let mut gui_child = false;
    let mut file = None;
    let mut overview_capture = None;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("-h" | "--help") => {
                println!("Usage: direct-screenshot [-i] [-a|-w|-s] [--no-clipboard] [--no-save] [-f PATH]\n  -i, --interactive  Open settings\n  -a, --area         Select an area\n  -w, --window       Capture the active window\n  -s, --screen       Capture the entire screen\n  -f, --file PATH    Save to PATH\n  --no-clipboard     Skip clipboard\n  --no-save          Skip automatic file saving\n  --install-launcher Register in the applications menu");
                return Ok(());
            }
            Some("-i" | "--interactive") => gui_requested = true,
            Some("-a" | "--area") => area = true,
            Some("-w" | "--window") => window = true,
            Some("-s" | "--screen") => screen = true,
            Some("--no-clipboard") => clipboard = false,
            Some("--no-save") => save = false,
            Some("--gui-child") => gui_child = true,
            Some("--overview-capture") => {
                overview_capture =
                    Some(PathBuf::from(args.next().ok_or("Missing screenshot path")?));
            }
            Some("-f" | "--file") => {
                file = Some(PathBuf::from(args.next().ok_or("Missing file path")?))
            }
            Some("--install-launcher") => return install_launcher(),
            Some(value) if value.starts_with("--file=") => file = Some(PathBuf::from(&value[7..])),
            _ => return Err(format!("Unknown argument: {}", argument.to_string_lossy()).into()),
        }
    }
    if let Some(path) = overview_capture {
        let Some(_lock) =
            capture_lock(&glib::user_runtime_dir().join("direct-screenshot-capture.lock"))?
        else {
            return Ok(());
        };
        save_capture(&path, clipboard, save, None)
    } else if gui_requested || !(area || screen || window) {
        gui()
    } else {
        let mode = if window {
            Mode::Window
        } else if screen {
            Mode::Screen
        } else {
            Mode::Area
        };
        if mode == Mode::Area && file.is_none() && !gui_child && capture_overview(clipboard, save) {
            return Ok(());
        }
        if !capture(mode, clipboard, save, file)? && gui_child {
            std::process::exit(GUI_CANCELLED);
        }
        Ok(())
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("direct-screenshot: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_lock_prevents_overlapping_captures() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("capture.lock");
        let first = capture_lock(&path)?.unwrap();
        assert!(capture_lock(&path)?.is_none());
        drop(first);
        assert!(capture_lock(&path)?.is_some());
        Ok(())
    }

    #[test]
    fn crop_scales_screen_coordinates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("crop.png");
        let source = Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 200, 100)
            .ok_or("Unable to create test image")?;
        let input = dir.path().join("source.png");
        source.savev(&input, "png", &[])?;
        crop(&input, &output, (10, 5, 30, 20), Some((0, 0, 100, 50)))?;
        let result = Pixbuf::from_file(output)?;
        assert_eq!((result.width(), result.height()), (60, 40));
        Ok(())
    }

    #[test]
    fn shortcut_settings_round_trip() -> Result<()> {
        let backend = gio::memory_settings_backend_new();
        let backend = Some(&backend);
        let media = gio::Settings::new_full(&schema(MEDIA).unwrap(), backend, None);
        let unrelated =
            "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/unrelated/";
        media.set_strv("custom-keybindings", [unrelated])?;
        let executable = Path::new("/tmp/path with spaces/direct-screenshot");
        let choices = [(1, 0), (2, 1), (3, 2), (0, 0)];
        apply_shortcuts(&choices, executable, backend)?;
        assert_eq!(shortcut_mappings(backend), choices);
        let settings =
            gio::Settings::new_full(&schema(CUSTOM).unwrap(), backend, Some(&shortcut_path(2)));
        assert_eq!(
            glib::shell_parse_argv(settings.string("command"))?,
            [
                executable.as_os_str(),
                "--window".as_ref(),
                "--no-clipboard".as_ref()
            ]
        );
        apply_shortcuts(&[(0, 0); 4], executable, backend)?;
        assert_eq!(media.strv("custom-keybindings").as_slice(), [unrelated]);
        Ok(())
    }
}
