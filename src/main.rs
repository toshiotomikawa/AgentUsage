#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
#[cfg(windows)]
mod autostart;
mod cache;
mod chrome;
mod config;
mod demo;
mod fit;
mod hidden;
mod i18n;
mod icons;
mod model;
mod poller;
mod prefs;
mod providers;
mod share;
mod streamer;
mod theme;
#[cfg(windows)]
mod tray;
mod ui;
mod update;
mod usagelog;

use chrono::Utc;
use eframe::egui::{self, Rect, pos2};
use prefs::{Prefs, ThemeMode};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Args {
    demo: bool,
    /// With `--demo`: the latest read of two accounts failed.
    failed: bool,
    theme: Option<ThemeMode>,
    lang: Option<i18n::Lang>,
    screenshot: Option<PathBuf>,
    size: [f32; 2],
    /// Started at sign-in: stay hidden in the tray until opened.
    tray: bool,
}

fn parse_args() -> Args {
    let mut args = Args {
        demo: false,
        failed: false,
        theme: None,
        lang: None,
        screenshot: None,
        size: [1180.0, 780.0],
        tray: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--demo" => args.demo = true,
            "--failed" => args.failed = true,
            #[cfg(windows)]
            autostart::TRAY_ARG => args.tray = true,
            "--light" => args.theme = Some(ThemeMode::Light),
            "--dark" => args.theme = Some(ThemeMode::Dark),
            "--en" => args.lang = Some(i18n::Lang::En),
            "--pt" => args.lang = Some(i18n::Lang::Pt),
            "--screenshot" => args.screenshot = it.next().map(PathBuf::from),
            "--size" => {
                if let Some((w, h)) = it.next().as_deref().and_then(|s| s.split_once('x'))
                    && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
                {
                    args.size = [w, h];
                }
            }
            _ => {}
        }
    }
    args
}

enum Data {
    Demo(Vec<model::Account>),
    Live(poller::Poller),
}

struct App {
    data: Data,
    dash: ui::Dashboard,
    icons: icons::Icons,
    prefs: Prefs,
    screenshot: Option<PathBuf>,
    shot_taken: Arc<Mutex<bool>>,
    demo_since: f64,
    first_frame: Option<f64>,
    updates: update::Checker,
    /// Streamer mode's numbering of the accounts, kept while the app runs.
    streamer: streamer::Streamer,
    /// The tray menu; None without a tray icon.
    #[cfg(windows)]
    tray: Option<tray::TrayMenu>,
    /// Whether Windows starts the app at sign-in; None where the menu has no such switch.
    autostart: Option<bool>,
    /// The window was hidden in the tray or minimised since the last frame drawn.
    #[cfg(windows)]
    was_hidden: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, args: Args) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let cfg = config::Config::load();
        let refresh_every = cfg.refresh_secs.max(15);
        let data = if args.demo {
            Data::Demo(if args.failed {
                demo::failed()
            } else {
                demo::accounts()
            })
        } else {
            let port = cfg.share_port;
            let poller = poller::Poller::start(
                move || providers::discover(&cfg),
                Duration::from_secs(refresh_every),
                cc.egui_ctx.clone(),
            );
            share::start(port, poller.shared.clone());
            Data::Live(poller)
        };
        let mut prefs = Prefs::load();
        if let Some(t) = args.theme {
            prefs.theme = t;
        }
        if let Some(l) = args.lang {
            prefs.lang = l;
        }
        // Screenshots show every card, whatever this machine hides.
        if args.screenshot.is_some() {
            prefs.hidden.clear();
            prefs.shown.clear();
            prefs.log_usage = false;
            prefs.refresh_mins = None;
        }
        #[cfg(windows)]
        let tray = if args.screenshot.is_none() {
            tray::install(cc, prefs.lang)
        } else {
            None
        };
        #[cfg(windows)]
        let shooting = args.screenshot.is_some();
        #[cfg(windows)]
        if args.tray && tray.is_some() {
            tray::start_hidden();
        }
        let updates = update::Checker::new();
        if !args.demo {
            let ctx = cc.egui_ctx.clone();
            updates.watch(move || ctx.request_repaint());
        }
        Self {
            data,
            dash: ui::Dashboard::new(),
            icons: icons::Icons::load(&cc.egui_ctx),
            prefs,
            screenshot: args.screenshot,
            shot_taken: Arc::new(Mutex::new(false)),
            demo_since: 0.0,
            first_frame: None,
            updates,
            streamer: streamer::Streamer::default(),
            #[cfg(windows)]
            autostart: Some(!shooting && autostart::enabled()),
            #[cfg(windows)]
            was_hidden: false,
            #[cfg(not(windows))]
            autostart: None,
            #[cfg(windows)]
            tray,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dark = match self.prefs.theme {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => {
                ctx.system_theme().unwrap_or(egui::Theme::Light) == egui::Theme::Dark
            }
        };
        let pal = if dark {
            theme::Palette::dark()
        } else {
            theme::Palette::light()
        };
        ctx.set_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });

        // Closing hides the window in the tray; the tray menu ends the app.
        #[cfg(windows)]
        if self.tray.is_some() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            tray::hide();
        }
        // The new exe is in place: start it and leave, even while hidden in the tray. It opens
        // the way this window is now (shown, or in the tray), whatever this run started with.
        #[cfg(windows)]
        let (drop, add): (&[&str], &[&str]) = if tray::is_visible() {
            (&[autostart::TRAY_ARG], &[])
        } else {
            (&[autostart::TRAY_ARG], &[autostart::TRAY_ARG])
        };
        #[cfg(not(windows))]
        let (drop, add): (&[&str], &[&str]) = (&[], &[]);
        if self.updates.state() == update::State::Ready && self.updates.relaunch(drop, add) {
            #[cfg(windows)]
            tray::quit();
            #[cfg(not(windows))]
            std::process::exit(0);
        }
        // Skip layout, painting and 1 s countdown timers while hidden in the tray or minimized;
        // `tray::show` requests a repaint as soon as the window comes back.
        #[cfg(windows)]
        if self.screenshot.is_none() && !tray::is_visible() {
            self.was_hidden = true;
            return;
        }
        // Task Manager or another copy of the app can change the setting while this one waits in
        // the tray, so it is read again when the window comes back.
        #[cfg(windows)]
        if std::mem::take(&mut self.was_hidden) && self.autostart.is_some() {
            self.autostart = Some(autostart::enabled());
        }

        let key_refresh = ctx.input(|i| {
            i.key_pressed(egui::Key::F5) || (i.modifiers.command && i.key_pressed(egui::Key::R))
        });
        let now = Utc::now();
        let time = ctx.input(|i| i.time);

        let full = ui.max_rect();
        theme::paint_background(ui.painter(), full, &pal);
        let (bar, buttons_right) =
            chrome::title_bar(ui, &pal, &mut self.icons, self.prefs.lang, full);
        let body = Rect::from_min_max(pos2(full.left(), bar.bottom()), full.max);
        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));

        let (mut accounts, busy) = match &self.data {
            Data::Demo(a) => (a.clone(), time - self.demo_since < 0.9),
            Data::Live(p) => {
                let s = p.shared.lock().unwrap();
                (s.accounts.clone(), s.in_flight > 0)
            }
        };
        // Everything below draws these: in streamer mode, with no account named.
        self.streamer
            .mask(&mut accounts, self.prefs.streamer, self.prefs.lang);
        let f = ui::Frame {
            accounts: &accounts,
            busy,
            now,
            lang: self.prefs.lang,
            theme: self.prefs.theme,
            update: self.updates.state(),
            prefs: &self.prefs,
            autostart: self.autostart,
        };
        let act = self.dash.title_buttons(ui, &pal, &f, bar, buttons_right);
        self.dash.show(&mut body_ui, &pal, f);
        chrome::frame_edges(ui, &pal, full);
        if act.check_update {
            let c = ctx.clone();
            self.updates.check(move |_| c.request_repaint());
        }
        if act.install_update {
            let (c, page) = (ctx.clone(), ctx.clone());
            self.updates.install(
                move |url| page.open_url(egui::OpenUrl::new_tab(url)),
                move |_| c.request_repaint(),
            );
        }

        if act.refresh || key_refresh {
            if key_refresh {
                self.dash.note_refresh(time);
            }
            match &self.data {
                Data::Demo(_) => self.demo_since = time,
                Data::Live(p) => p.refresh(),
            }
        }
        #[cfg(windows)]
        if act.toggle_autostart
            && let Some(on) = self.autostart
            && autostart::set(!on)
        {
            self.autostart = Some(autostart::enabled());
            ctx.request_repaint();
        }
        if act.cycle_refresh {
            self.prefs.cycle_refresh();
            self.prefs.save();
            ctx.request_repaint();
        }
        // The pass that saw the click is not shown: the next one draws in the new mode.
        if act.toggle_streamer {
            self.prefs.streamer = !self.prefs.streamer;
            self.prefs.save();
            ctx.request_discard("streamer mode");
        }
        if act.toggle_log {
            self.prefs.log_usage = !self.prefs.log_usage;
            self.prefs.save();
            ctx.request_repaint();
        }
        if let Some(key) = &act.toggle_card {
            self.prefs.toggle_card(key);
            self.prefs.save();
            ctx.request_repaint();
        }
        if let Some((account, card)) = &act.toggle_inactive {
            self.prefs.toggle_inactive(account, card);
            self.prefs.save();
            ctx.request_repaint();
        }
        if act.cycle_theme || act.toggle_lang {
            if act.cycle_theme {
                self.prefs.theme = self.prefs.theme.next();
            }
            if act.toggle_lang {
                self.prefs.lang = self.prefs.lang.toggled();
                #[cfg(windows)]
                if let Some(t) = &self.tray {
                    t.relabel(self.prefs.lang);
                }
            }
            self.prefs.save();
            ctx.request_repaint();
        }

        if let Some(path) = self.screenshot.clone()
            && time - *self.first_frame.get_or_insert(time) > 3.2
            && !*self.shot_taken.lock().unwrap()
        {
            *self.shot_taken.lock().unwrap() = true;
            let c2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.size;
                let mut buf = Vec::with_capacity(w * h * 4);
                for px in &img.pixels {
                    buf.extend_from_slice(&px.to_srgba_unmultiplied());
                }
                if let Some(rgba) = image::RgbaImage::from_raw(w as u32, h as u32, buf) {
                    let _ = rgba.save(&path);
                }
                c2.send_viewport_cmd(egui::ViewportCommand::Close);
            });
        }
        if self.screenshot.is_some() {
            ctx.request_repaint();
        }
    }
}

/// A point well inside the first monitor that is not the main one (right of it, else left of it),
/// or `None` with a single monitor.
#[cfg(windows)]
fn second_monitor_origin() -> Option<[f32; 2]> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    // SAFETY: plain queries with no pointers.
    let (primary_w, left, top, width) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
        )
    };
    second_origin(primary_w, left, top, width)
}

#[cfg(not(windows))]
fn second_monitor_origin() -> Option<[f32; 2]> {
    None
}

/// The main monitor starts at x 0; the virtual screen spans `left` to `left + width`. Anything
/// past the main monitor's right edge, or left of 0, is another monitor.
#[cfg(any(windows, test))]
fn second_origin(primary_w: i32, left: i32, top: i32, width: i32) -> Option<[f32; 2]> {
    const INSET: i32 = 200;
    let x = if left + width > primary_w {
        primary_w + INSET
    } else if left < 0 {
        left + INSET
    } else {
        return None;
    };
    Some([x as f32, (top + 100) as f32])
}

fn window_icon() -> egui::IconData {
    let img = image::load_from_memory(icons::APP_ICON)
        .map(|i| i.resize(128, 128, image::imageops::FilterType::Lanczos3))
        .map(|i| i.to_rgba8());
    match img {
        Ok(rgba) => egui::IconData {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        },
        Err(_) => egui::IconData::default(),
    }
}

/// `--background`: no window, only the poller and the phone snapshot. A few MB instead of a
/// GPU-backed window, meant for starting with Windows.
fn run_background() {
    let cfg = config::Config::load();
    if cfg.share_port == 0 {
        return;
    }
    let (port, every) = (cfg.share_port, cfg.refresh_secs.max(15));
    let poller = poller::Poller::start(
        move || providers::discover(&cfg),
        Duration::from_secs(every),
        egui::Context::default(),
    );
    share::start(port, poller.shared.clone());
    loop {
        std::thread::park();
    }
}

fn main() -> eframe::Result {
    // agy updates itself from a detached background process. Started by our quota check, that
    // updater dies with our job object mid-download, and its `agy.exe --version` probe opens a
    // visible console window. The user's own agy sessions still keep agy up to date.
    // The value must be `true`: agy ignores `1`.
    // SAFETY: set before any other thread exists.
    unsafe { std::env::set_var("AGY_CLI_DISABLE_AUTO_UPDATE", "true") };
    if std::env::args().any(|a| a == "--background") {
        run_background();
        return Ok(());
    }
    let mut args = parse_args();
    // Screenshots end up in docs and chats: they always use the fictional accounts.
    if args.screenshot.is_some() {
        args.demo = true;
    }
    // Opening the app again (e.g. from its shortcut) brings the open window forward; a start at
    // sign-in leaves it where it is.
    // After an update the old window is still closing, so this run must not hand over to it.
    let updated = std::env::args().any(|a| a == update::UPDATED_ARG);
    #[cfg(windows)]
    if args.screenshot.is_none() && !updated && tray::focus_running(args.tray) {
        return Ok(());
    }
    update::clean_up();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(chrome::WINDOW_TITLE)
        .with_app_id("agent-usage")
        .with_inner_size(args.size)
        .with_min_inner_size([400.0, 460.0])
        .with_decorations(false)
        // A start at sign-in waits in the tray (see `tray::start_hidden`).
        .with_visible(!args.tray)
        .with_icon(window_icon());
    // eframe shows the window whatever the viewport says, so a screenshot run (a test, not
    // something to look at) opens it without taking focus, on a monitor that is not the main
    // one when there is one: it never lands in front of the user's work.
    if args.screenshot.is_some() {
        viewport = viewport.with_active(false);
        if let Some(at) = second_monitor_origin() {
            viewport = viewport.with_position(at);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "AgentUsage",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc, args)))),
    )
}

#[cfg(test)]
mod tests {
    use super::second_origin;

    #[test]
    fn a_screenshot_goes_to_a_monitor_that_is_not_the_main_one() {
        // A second monitor to the right of a 1920 wide main one.
        assert_eq!(second_origin(1920, 0, 0, 3840), Some([2120.0, 100.0]));
        // One to the left of the main monitor: the virtual screen starts at a negative x.
        assert_eq!(second_origin(2560, -1920, 0, 4480), Some([-1720.0, 100.0]));
        // One monitor: nowhere else to go, the window opens where it opens.
        assert_eq!(second_origin(1920, 0, 0, 1920), None);
    }
}
