//! The dashboard: one card per account, one row per quota window. Everything is painted by hand
//! so spacing, motion and color stay exact.

use crate::anim::{Tweens, ease_in_out, ease_out_cubic};
use crate::fit::{Fit, Shift};
use crate::i18n::Lang;
use crate::icons;
use crate::model::{Account, Provider, Reading, Status, Window};
use crate::prefs::{Prefs, ThemeMode};
use crate::theme::{Palette, SEMIBOLD};
use crate::update::State as UpdateState;
use chrono::{DateTime, Local, Utc};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response, Sense,
    Shape, Stroke, StrokeKind, Ui, Vec2, epaint::PathStroke, pos2, vec2,
};
use std::collections::HashMap;
use std::f32::consts::TAU;

pub struct Frame<'a> {
    pub accounts: &'a [Account],
    pub busy: bool,
    pub now: DateTime<Utc>,
    pub lang: Lang,
    pub theme: ThemeMode,
    pub update: UpdateState,
    /// The user's choices, for the cards to hide or show.
    pub prefs: &'a Prefs,
    /// Whether Windows starts the app at sign-in; None hides the switch.
    pub autostart: Option<bool>,
}

/// What the user asked for this frame.
#[derive(Default)]
pub struct Actions {
    pub refresh: bool,
    pub cycle_theme: bool,
    pub toggle_lang: bool,
    pub check_update: bool,
    pub install_update: bool,
    /// Show or hide this card.
    pub toggle_card: Option<String>,
    /// Show or hide an account that has no subscription: (account key, card key).
    pub toggle_inactive: Option<(String, String)>,
    /// Turn starting with Windows on or off.
    pub toggle_autostart: bool,
    /// Turn the local usage log on or off.
    pub toggle_log: bool,
    /// Move to the next refresh interval.
    pub cycle_refresh: bool,
    /// Turn streamer mode on or off.
    pub toggle_streamer: bool,
}

pub struct Dashboard {
    tweens: Tweens,
    start: Option<f64>,
    /// Refresh icon angle; it turns only after the user asks for a refresh.
    spin: f32,
    /// Start of the refresh icon's current turn.
    spin_from: Option<f64>,
    /// When the last asked-for refresh finished (the check mark shows for a moment).
    done_at: Option<f64>,
    menu_open: bool,
    /// When the menu last opened or closed, for its fade.
    menu_at: f64,
    /// Whether the menu's provider switches are unfolded; folded again each time it opens.
    providers_open: bool,
    settings_open: bool,
    /// When Settings last opened or closed, for its fade.
    settings_at: f64,
    /// When each visible card first showed up (cards shown later fade in on their own).
    born: HashMap<String, f64>,
    /// Last frame's cards and where they were drawn, to fade out a card that goes away.
    last: HashMap<String, (Account, Rect, bool)>,
    /// Cards fading out: the card, its last place, whether its account showed, when it left.
    leaving: Vec<(Account, Rect, bool, f64)>,
    /// Where the refresh and menu buttons end: the grid's top-right corner, from last frame.
    buttons_at: Option<Pos2>,
    /// Whether the cards kept above were drawn in streamer mode.
    streamer: bool,
}

/// Layout metrics, scaled by density so everything fits without scrolling.
#[derive(Clone, Copy)]
struct Metrics {
    pad: f32,
    head: f32,
    row: f32,
    group: f32,
    gap: f32,
}

impl Metrics {
    fn at(k: f32) -> Self {
        Self {
            pad: 24.0 * k.max(0.8),
            head: CIRCLE,
            row: 50.0 * k,
            group: 26.0 * k,
            gap: 16.0 * k.max(0.75),
        }
    }
}

const BAR_H: f32 = 6.0;
/// Densest layout: rows stay readable (label line plus bar) down to this scale.
const MIN_K: f32 = 0.6;
/// Every circle (title bar buttons, provider icon discs, status rings) is this wide.
const CIRCLE: f32 = 28.0;
const BTN_R: f32 = CIRCLE / 2.0;
/// The "update available" dot on the menu button: its radius, and how far right and up of the
/// center it sits (on the button's edge, at 45 degrees).
const DOT_R: f32 = 3.0;
const DOT_AT: f32 = BTN_R * std::f32::consts::FRAC_1_SQRT_2;
/// Space between the refresh and menu buttons and the cards below them.
const BTN_GAP: f32 = 12.0;
/// Concentric status rings: stroke width and radii (outer hours, middle week, inner month).
/// The outer edge of the outer ring is exactly `CIRCLE` wide.
const RING_W: f32 = 2.0;
const RING_R: [f32; 3] = [
    BTN_R - RING_W / 2.0,
    BTN_R - RING_W / 2.0 - 4.5,
    BTN_R - RING_W / 2.0 - 9.0,
];
/// Card corner radius, and the space between a card's header and its rows (times `gap`).
const CARD_R: u8 = 10;
const BODY_GAP: f32 = 1.0;
/// Narrowest card that still reads well, used before falling back to scrolling.
const MIN_CARD_W: f32 = 220.0;
/// One eased turn of the refresh icon, and how long the check mark stays after it.
const TURN: f64 = 0.6;
const DONE: f64 = 1.1;
const MENU_FADE: f64 = 0.18;
const SETTINGS_FADE: f64 = 0.2;
/// Half the width of Settings' close mark.
const CLOSE_R: f32 = 3.5;
/// How long the provider switches take to unfold.
const UNFOLD: f32 = 0.2;
/// A menu or Settings row.
const ITEM_H: f32 = 34.0;
/// The window's resize edges, which Settings leaves free.
const EDGE: f32 = 5.0;
/// How long a card that goes away takes to fade out.
const LEAVE: f64 = 0.22;

impl Dashboard {
    pub fn new() -> Self {
        Self {
            tweens: Tweens::default(),
            start: None,
            spin: 0.0,
            spin_from: None,
            done_at: None,
            menu_open: false,
            menu_at: f64::NEG_INFINITY,
            providers_open: false,
            settings_open: false,
            settings_at: f64::NEG_INFINITY,
            born: HashMap::new(),
            last: HashMap::new(),
            leaving: Vec::new(),
            buttons_at: None,
            streamer: false,
        }
    }

    /// The user asked for a refresh (button or keyboard): one eased turn, more while busy.
    pub fn note_refresh(&mut self, now: f64) {
        if self.spin_from.is_none() {
            self.spin_from = Some(now);
        }
        self.done_at = None;
    }

    fn advance_spin(&mut self, now: f64, busy: bool) {
        let Some(mut t0) = self.spin_from else { return };
        if now - t0 >= TURN {
            if busy {
                // Still working: start another turn.
                t0 += TURN * ((now - t0) / TURN).floor();
                self.spin_from = Some(t0);
            } else {
                self.spin_from = None;
                self.spin = 0.0;
                self.done_at = Some(now);
                return;
            }
        }
        self.spin = TAU * ease_in_out(((now - t0) / TURN) as f32);
    }

    fn animating(&self, now: f64) -> bool {
        self.spin_from.is_some()
            || self.done_at.is_some_and(|t| now - t < DONE)
            || now - self.menu_at < MENU_FADE
            || now - self.settings_at < SETTINGS_FADE
    }

    /// Refresh and menu buttons in the title bar, ending at `right` (left of the window
    /// buttons), the menu itself and Settings.
    pub fn title_buttons(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        f: &Frame<'_>,
        bar: Rect,
        right: f32,
    ) -> Actions {
        let mut act = Actions::default();
        let now = ui.input(|i| i.time);
        let lang = f.lang;
        let p = ui.painter().clone();
        // The buttons sit just above the cards' top-right corner, not in the title bar.
        let menu_c = match self.buttons_at {
            Some(at) => pos2(at.x - BTN_R, at.y - BTN_GAP - BTN_R),
            None => pos2(right - 10.0 - BTN_R, bar.center().y),
        };
        let refresh_c = menu_c - vec2(CIRCLE + 8.0, 0.0);

        // Refresh: one eased turn, then a brief check mark once the data is in.
        let (resp, hover) = self.round_button(ui, &p, pal, refresh_c, "refresh", false);
        if resp.clicked() {
            self.note_refresh(now);
            act.refresh = true;
        }
        self.advance_spin(now, f.busy);
        let glyph = lerp_color(pal.muted, pal.text, hover);
        let since_done = self.done_at.map(|t| (now - t) as f32);
        let check = since_done.map_or(0.0, |d| {
            ease_out_cubic(d / 0.15) * (1.0 - ease_in_out((d - 0.8) / 0.3))
        });
        if check < 1.0 {
            refresh_icon(&p, refresh_c, self.spin, glyph.gamma_multiply(1.0 - check));
        }
        if let Some(d) = since_done
            && check > 0.0
        {
            check_icon(
                &p,
                refresh_c,
                ease_out_cubic(d / 0.25),
                pal.ok.gamma_multiply(check),
            );
        }
        resp.on_hover_text(lang.t("Recarregar \u{b7} F5", "Reload \u{b7} F5"));

        // Menu button.
        let (resp, hover) = self.round_button(ui, &p, pal, menu_c, "menu", self.menu_open);
        let glyph = lerp_color(pal.muted, pal.text, hover);
        for dy in [-4.0, 0.0, 4.0] {
            p.line_segment(
                [menu_c + vec2(-5.5, dy), menu_c + vec2(5.5, dy)],
                Stroke::new(1.5, glyph),
            );
        }
        let menu_clicked = resp.clicked();
        let mut label = lang.t("Menu", "Menu");
        if f.update.available() {
            p.circle_filled(menu_c + vec2(DOT_AT, -DOT_AT), DOT_R, pal.ok);
            label = lang.t(
                "Menu \u{b7} atualiza\u{e7}\u{e3}o dispon\u{ed}vel",
                "Menu \u{b7} update available",
            );
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        resp.on_hover_text(label);
        if menu_clicked {
            self.menu_open = !self.menu_open;
            self.menu_at = now;
            if self.menu_open {
                // Folded at once, so the menu never reopens mid-fold.
                self.providers_open = false;
                ui.ctx()
                    .animate_bool_with_time(ui.scope_id().with("providers-open"), false, 0.0);
            }
        }

        // The menu, right-aligned under its button: Providers, Settings, then the icon buttons.
        const MENU_W: f32 = 250.0;
        const MENU_PAD: f32 = 6.0;
        const DIVIDER_H: f32 = 12.0;
        const ICONS_H: f32 = 40.0;
        let cards = switches(f.accounts, f.prefs, f.now);
        let unfolded = ease_in_out(ui.ctx().animate_bool_with_time(
            ui.scope_id().with("providers-open"),
            self.providers_open,
            UNFOLD,
        ));
        let list_h = unfolded * ITEM_H * cards.len() as f32;
        let providers_h = if cards.is_empty() {
            0.0
        } else {
            ITEM_H + list_h
        };
        let menu_rect = Rect::from_min_size(
            pos2(menu_c.x + BTN_R - MENU_W, menu_c.y + BTN_R + 6.0),
            vec2(
                MENU_W,
                providers_h + ITEM_H + DIVIDER_H + ICONS_H + MENU_PAD * 2.0,
            ),
        );
        let fade = ((now - self.menu_at) / MENU_FADE).min(1.0) as f32;
        let shown = if self.menu_open {
            ease_out_cubic(fade)
        } else {
            1.0 - ease_out_cubic(fade)
        };
        if shown > 0.0 {
            let area = egui::Area::new(ui.scope_id().with("menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(menu_rect.min)
                .interactable(self.menu_open)
                .show(ui.ctx(), |ui| {
                    let rect = menu_rect.translate(vec2(0.0, (1.0 - shown) * -4.0));
                    let _ = ui.allocate_exact_size(menu_rect.size(), Sense::hover());
                    let p = ui.painter().clone();
                    surface(&p, pal, rect, shown);
                    let row = |y: f32| {
                        Rect::from_min_size(
                            pos2(rect.left() + MENU_PAD, y),
                            vec2(MENU_W - MENU_PAD * 2.0, ITEM_H),
                        )
                    };
                    let mut y = rect.top() + MENU_PAD;
                    let mut toggled: Option<Switch> = None;
                    if !cards.is_empty() {
                        let r = row(y);
                        let name = lang.t("PROVEDORES", "PROVIDERS");
                        let (resp, ic, ink) = menu_row(ui, &p, pal, "providers", r, name, shown);
                        providers_icon(&p, ic, ink);
                        chevron(&p, pos2(r.right() - 22.0, r.center().y), unfolded, ink);
                        if resp.clicked() {
                            self.providers_open = !self.providers_open;
                            ui.ctx().request_repaint();
                        }
                        y += ITEM_H;
                    }
                    // Provider switches: each card can be hidden and shown again.
                    if list_h > 0.0 {
                        let clip = ui.clip_rect();
                        let list = Rect::from_min_size(pos2(rect.left(), y), vec2(MENU_W, list_h));
                        ui.set_clip_rect(clip.intersect(list));
                        let p = ui.painter().clone();
                        for (i, card) in cards.iter().enumerate() {
                            let key = &card.key;
                            let r = row(y + i as f32 * ITEM_H);
                            if !r.intersects(list) {
                                break;
                            }
                            let resp = ui.interact(
                                r.intersect(list),
                                ui.scope_id().with(("card-sw", key)),
                                Sense::click(),
                            );
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::CheckBox,
                                    true,
                                    card.on,
                                    &card.title,
                                )
                            });
                            let h = ui.ctx().animate_bool_with_time(
                                ui.scope_id().with(("card-sw-h", key)),
                                resp.hovered(),
                                0.15,
                            );
                            let on = ui.ctx().animate_bool_with_time(
                                ui.scope_id().with(("card-sw-on", key)),
                                card.on,
                                0.2,
                            );
                            if h > 0.0 {
                                p.rect_filled(
                                    r,
                                    CornerRadius::same(7),
                                    pal.track.gamma_multiply(h * shown),
                                );
                            }
                            let ink = lerp_color(pal.faint, pal.text, 0.35 + 0.45 * on + 0.2 * h)
                                .gamma_multiply(shown);
                            let ic = pos2(r.left() + 18.0, r.center().y);
                            icons::paint_provider(
                                ui,
                                card.provider,
                                Rect::from_center_size(ic, vec2(14.0, 14.0)),
                                ink,
                                shown,
                            );
                            // A long account name stops short of the switch.
                            let room =
                                Rect::from_x_y_ranges(r.left()..=r.right() - 42.0, r.y_range());
                            p.with_clip_rect(room.intersect(list)).text(
                                pos2(r.left() + 40.0, r.center().y + 0.5),
                                Align2::LEFT_CENTER,
                                &card.title,
                                FontId::proportional(12.5),
                                ink,
                            );
                            switch(&p, pal, pos2(r.right() - 22.0, r.center().y), on, shown);
                            if resp.clicked() {
                                toggled = Some(card.clone());
                            }
                        }
                        ui.set_clip_rect(clip);
                        y += list_h;
                    }

                    let name = lang.t("CONFIGURA\u{c7}\u{d5}ES", "SETTINGS");
                    let (resp, ic, ink) = menu_row(ui, &p, pal, "settings", row(y), name, shown);
                    settings_icon(&p, ic, ink, pal.card);
                    if resp.clicked() {
                        // Gone at once rather than fading: Settings can switch streamer mode
                        // before a fade would end, and the list above names the accounts.
                        self.menu_open = false;
                        self.menu_at = f64::NEG_INFINITY;
                        self.settings_open = true;
                        self.settings_at = now;
                        ui.ctx().request_repaint();
                    }
                    y += ITEM_H;

                    p.line_segment(
                        [
                            pos2(rect.left() + MENU_PAD + 4.0, y + DIVIDER_H / 2.0),
                            pos2(rect.right() - MENU_PAD - 4.0, y + DIVIDER_H / 2.0),
                        ],
                        Stroke::new(1.0, pal.border.gamma_multiply(shown)),
                    );
                    y += DIVIDER_H;
                    self.icon_buttons(
                        ui,
                        pal,
                        f,
                        pos2(rect.center().x, y + ICONS_H / 2.0),
                        shown,
                        &mut act,
                    );
                    toggled
                });
            match area.inner {
                Some(Switch {
                    key,
                    card: Some(card),
                    ..
                }) => act.toggle_inactive = Some((key, card)),
                other => act.toggle_card = other.map(|s| s.key),
            }
        }
        // Close on Escape or a click anywhere else.
        if self.menu_open && !menu_clicked {
            let outside = ui.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer
                        .press_origin()
                        .is_some_and(|o| !menu_rect.contains(o) && !resp_rect(menu_c).contains(o))
            });
            if outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.close_menu(now);
            }
        }
        self.settings(ui, pal, f, bar, &mut act);
        if self.animating(now) {
            ui.ctx().request_repaint();
        }
        act
    }

    fn close_menu(&mut self, now: f64) {
        if self.menu_open {
            self.menu_open = false;
            self.menu_at = now;
        }
    }

    /// The menu's bottom row, centred on `mid`: GitHub, Theme and Update.
    fn icon_buttons(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        f: &Frame<'_>,
        mid: Pos2,
        shown: f32,
        act: &mut Actions,
    ) {
        let now = ui.input(|i| i.time);
        let lang = f.lang;
        let mut p = ui.painter().clone();
        p.multiply_opacity(shown);
        let tips = [
            "GitHub".to_string(),
            theme_tip(f.theme, lang),
            update_tip(&f.update, lang),
        ];
        for (i, tip) in tips.into_iter().enumerate() {
            let c = mid + vec2((i as f32 - 1.0) * (CIRCLE + BTN_GAP), 0.0);
            let (resp, hover) =
                self.round_button(ui, &p, pal, c, ["github", "theme", "update"][i], false);
            let ink = lerp_color(pal.muted, pal.text, 0.55 + 0.45 * hover);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &tip));
            let clicked = resp.clicked();
            resp.on_hover_text(&tip);
            match i {
                0 => {
                    icons::paint_github(
                        ui,
                        Rect::from_center_size(c, vec2(15.0, 15.0)),
                        ink.gamma_multiply(shown),
                    );
                    if clicked {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(icons::REPO_URL));
                        self.close_menu(now);
                    }
                }
                1 => {
                    theme_icon(&p, c, f.theme, ink);
                    act.cycle_theme |= clicked;
                }
                _ => {
                    update_mark(&p, pal, c, &f.update, ink);
                    if clicked && update_click(&f.update, act) {
                        self.close_menu(now);
                    }
                }
            }
        }
    }

    /// Settings, a card centred over the dimmed window: GitHub, Language, Refresh interval,
    /// Start with Windows, Streamer mode, Theme, Update, Usage log, with a bare close mark beside
    /// the first.
    fn settings(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        f: &Frame<'_>,
        bar: Rect,
        act: &mut Actions,
    ) {
        const W: f32 = 300.0;
        // Around the rows: with a row's own room above and below its capitals, 24px shows.
        const PAD: f32 = 12.0;
        let now = ui.input(|i| i.time);
        let lang = f.lang;
        let fade = ((now - self.settings_at) / SETTINGS_FADE).min(1.0) as f32;
        let shown = if self.settings_open {
            ease_out_cubic(fade)
        } else {
            1.0 - ease_out_cubic(fade)
        };
        if shown <= 0.0 {
            return;
        }
        let items: Vec<Item> = [Item::GitHub, Item::Lang, Item::Refresh]
            .into_iter()
            .chain(f.autostart.map(|_| Item::Startup))
            .chain([Item::Streamer, Item::Theme, Item::Update, Item::Log])
            .collect();
        let full = ui.max_rect();
        let size = vec2(
            W.min(full.width() - 48.0),
            ITEM_H * items.len() as f32 + PAD * 2.0,
        );
        let card = Rect::from_center_size(full.center(), size);
        // The title bar and the resize edges keep working around Settings.
        let body = Rect::from_min_max(pos2(full.left(), bar.bottom()), full.max);
        let blocked = Rect::from_min_max(
            pos2(body.left() + EDGE, body.top()),
            body.max - Vec2::splat(EDGE),
        );
        let mut close = false;
        egui::Area::new(ui.scope_id().with("settings"))
            .order(egui::Order::Foreground)
            .fixed_pos(blocked.min)
            .interactable(self.settings_open)
            .show(ui.ctx(), |ui| {
                let (_, back) = ui.allocate_exact_size(blocked.size(), Sense::click());
                let p = ui.painter().clone();
                let dim = if pal.dark { 140.0 } else { 60.0 };
                p.rect_filled(
                    body,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha((dim * shown) as u8),
                );
                let rect = card.translate(vec2(0.0, (1.0 - shown) * 12.0));
                surface(&p, pal, rect, shown);
                close |= back.clicked()
                    && back
                        .interact_pointer_pos()
                        .is_some_and(|at| !rect.contains(at));

                let mut faded = p.clone();
                faded.multiply_opacity(shown);
                // Level with the first row, its right end 24px in, like the switches.
                let c = pos2(
                    rect.right() - 24.0 - CLOSE_R,
                    rect.top() + PAD + ITEM_H / 2.0,
                );
                let x = ui.interact(resp_rect(c), ui.scope_id().with("close"), Sense::click());
                let hover = ui.ctx().animate_bool_with_time(
                    ui.scope_id().with("close-h"),
                    x.hovered(),
                    0.15,
                );
                let ink = lerp_color(pal.muted, pal.text, hover).gamma_multiply(shown);
                close_icon(&p, c, ink);

                for (i, &item) in items.iter().enumerate() {
                    let mut r = Rect::from_min_size(
                        pos2(rect.left() + PAD, rect.top() + PAD + i as f32 * ITEM_H),
                        vec2(rect.width() - PAD * 2.0, ITEM_H),
                    );
                    // The first row stops short of the close mark.
                    if i == 0 {
                        r.max.x = c.x - BTN_R;
                    }
                    let (id, name, on) = match item {
                        Item::GitHub => ("github", "GITHUB", None),
                        Item::Lang => ("lang", lang.t("IDIOMA", "LANGUAGE"), None),
                        Item::Refresh => (
                            "refresh",
                            lang.t("INTERVALO DE ATUALIZA\u{c7}\u{c3}O", "REFRESH INTERVAL"),
                            None,
                        ),
                        Item::Startup => (
                            "autostart",
                            lang.t("INICIAR COM O WINDOWS", "START WITH WINDOWS"),
                            f.autostart,
                        ),
                        Item::Streamer => (
                            "streamer",
                            lang.t("MODO STREAMER", "STREAMER MODE"),
                            Some(f.prefs.streamer),
                        ),
                        Item::Theme => ("theme", lang.t("TEMA", "THEME"), None),
                        Item::Update => ("update", lang.t("ATUALIZAR", "UPDATE"), None),
                        Item::Log => (
                            "log",
                            lang.t("REGISTRO DE USO", "USAGE LOG"),
                            Some(f.prefs.log_usage),
                        ),
                    };
                    let (resp, ic, ink) = menu_row(ui, &p, pal, id, r, name, shown);
                    // What the menu's icon buttons say in their tooltips.
                    let tip = match item {
                        Item::Theme => Some(theme_tip(f.theme, lang)),
                        Item::Update => Some(update_tip(&f.update, lang)),
                        _ => None,
                    };
                    if let Some(tip) = &tip {
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, tip)
                        });
                    }
                    match item {
                        Item::GitHub => icons::paint_github(
                            ui,
                            Rect::from_center_size(ic, vec2(15.0, 15.0)),
                            ink,
                        ),
                        Item::Theme => theme_icon(&p, ic, f.theme, ink),
                        Item::Update => update_mark(&faded, pal, ic, &f.update, ink),
                        Item::Lang => {
                            p.text(
                                ic + vec2(0.0, 0.5),
                                Align2::CENTER_CENTER,
                                lang.code(),
                                FontId::new(10.5, FontFamily::Name(SEMIBOLD.into())),
                                ink,
                            );
                        }
                        Item::Refresh => {
                            clock_icon(&p, ic, ink);
                            let value = refresh_value(f.prefs.refresh_mins);
                            resp.widget_info(|| {
                                let said = format!("{name} \u{b7} {value}");
                                egui::WidgetInfo::labeled(egui::Role::Button, true, said)
                            });
                            p.text(
                                pos2(r.right() - 12.0, r.center().y + 0.5),
                                Align2::RIGHT_CENTER,
                                value,
                                FontId::proportional(11.5),
                                pal.muted.gamma_multiply(shown),
                            );
                        }
                        Item::Startup => power_icon(&p, ic, ink),
                        Item::Streamer => streamer_icon(&p, ic, ink),
                        Item::Log => log_icon(&p, ic, ink),
                    }
                    if let Some(on) = on {
                        resp.widget_info(|| {
                            egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, name)
                        });
                        let on = ui.ctx().animate_bool_with_time(
                            ui.scope_id().with((id, "on")),
                            on,
                            0.2,
                        );
                        switch(&p, pal, pos2(r.right() - 25.0, r.center().y), on, shown);
                    }
                    if resp.clicked() {
                        match item {
                            Item::GitHub => {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(icons::REPO_URL));
                                close = true;
                            }
                            Item::Lang => act.toggle_lang = true,
                            Item::Refresh => act.cycle_refresh = true,
                            Item::Startup => act.toggle_autostart = true,
                            Item::Streamer => act.toggle_streamer = true,
                            Item::Theme => act.cycle_theme = true,
                            Item::Update => close |= update_click(&f.update, act),
                            Item::Log => act.toggle_log = true,
                        }
                    }
                    if let Some(tip) = tip {
                        resp.on_hover_text(tip);
                    }
                }
                let name = lang.t("Fechar", "Close");
                x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                close |= x.clicked();
                x.on_hover_text(name);
            });
        if self.settings_open && (close || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
            self.settings_open = false;
            self.settings_at = now;
            ui.ctx().request_repaint();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, pal: &Palette, f: Frame<'_>) {
        let now = ui.input(|i| i.time);
        let start = *self.start.get_or_insert(now);
        let since = (now - start) as f32;
        self.tweens.active = false;

        // Cards kept from before streamer mode changed would fade out under their old names.
        if self.streamer != f.prefs.streamer {
            self.streamer = f.prefs.streamer;
            self.last.clear();
            self.leaving.clear();
        }
        let full = ui.max_rect();
        let showing = crate::model::visible(f.accounts, &f.prefs.shown);
        let merged = crate::model::merge_claude(&showing, f.now);
        let mut cards: Vec<&Account> = merged
            .iter()
            .filter(|a| !f.prefs.hidden.contains(&a.key))
            .collect();
        cards.sort_by(|a, b| {
            a.title()
                .to_lowercase()
                .cmp(&b.title().to_lowercase())
                .then(a.account.cmp(&b.account))
                .then(a.key.cmp(&b.key))
        });
        // Everything must fit without scrolling: when even the densest layout does not, scale
        // the whole window down (largest zoom that fits, never above the system's).
        let zoom = ui.ctx().zoom_factor();
        let want = (0..=10)
            .map(|i| 1.0 - i as f32 * 0.05)
            .find(|&z| {
                let r = Rect::from_min_size(full.min, full.size() * zoom / z);
                let g = Grid::plan(&cards, r, f.now);
                g.total_h <= g.avail_h
            })
            .unwrap_or(0.5);
        if (want - zoom).abs() > 0.01 {
            ui.ctx().set_zoom_factor(want);
            ui.ctx().request_repaint();
        }
        let Grid {
            outer,
            content_w,
            left,
            grid_top,
            cols,
            m,
            rows,
            total_h,
            avail_h,
        } = Grid::plan(&cards, full, f.now);
        // The cards sit halfway between the top of the window and its middle (the button row
        // above them always fits).
        let offset = (((avail_h - total_h) / 2.0 - BTN_GAP - CIRCLE) / 2.0).max(0.0);
        let at = pos2(
            self.tweens
                .get("btn:x", left + content_w, left + content_w, now, 0.3, 0.0),
            self.tweens
                .get("btn:y", grid_top + offset, grid_top + offset, now, 0.3, 0.0),
        );
        if self.buttons_at != Some(at) {
            self.buttons_at = Some(at);
            ui.ctx().request_repaint();
        }

        // ---------- grid ----------
        let mut per_provider: HashMap<_, usize> = HashMap::new();
        for a in &cards {
            *per_provider.entry(a.provider).or_default() += 1;
        }
        let card_w = (content_w - m.gap * (cols - 1) as f32) / cols as f32;

        let grid_rect = Rect::from_min_max(pos2(full.left(), grid_top), full.max);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(grid_rect));
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                let (area, _) = ui.allocate_exact_size(
                    vec2(full.width(), offset + total_h + outer * 0.6),
                    Sense::hover(),
                );
                // Cards that went away (hidden, or no longer available) fade out where they were.
                let gone: Vec<String> = self
                    .last
                    .keys()
                    .filter(|k| !cards.iter().any(|a| &a.key == *k))
                    .cloned()
                    .collect();
                for k in gone {
                    if let Some((acc, rect, show)) = self.last.remove(&k) {
                        self.leaving.push((acc, rect, show, now));
                    }
                    self.born.remove(&k);
                }
                self.leaving.retain(|l| now - l.3 < LEAVE);
                for (acc, rect, show, at) in std::mem::take(&mut self.leaving) {
                    let fade = 1.0 - ease_out_cubic(((now - at) / LEAVE) as f32);
                    self.tweens.active = true;
                    self.card(ui, pal, &f, &acc, rect, &m, 0, fade, now, show);
                    self.leaving.push((acc, rect, show, at));
                }

                let mut idx = 0;
                for (r, &(y, h)) in rows.iter().enumerate() {
                    let row_cards = &cards[r * cols..((r + 1) * cols).min(cards.len())];
                    // An incomplete last row stays aligned to the left, on the same columns.
                    for (c, acc) in row_cards.iter().enumerate() {
                        let target = Rect::from_min_size(
                            pos2(left + c as f32 * (card_w + m.gap), area.top() + offset + y),
                            vec2(card_w, h),
                        );
                        // Cards glide to a new place when others are hidden or shown.
                        let mut glide = |what: &str, v: f32| {
                            self.tweens
                                .get(&format!("{what}:{}", acc.key), v, v, now, 0.3, 0.0)
                        };
                        let rect = Rect::from_min_size(
                            pos2(glide("x", target.left()), glide("y", target.top())),
                            vec2(glide("w", target.width()), glide("h", target.height())),
                        );
                        let born = *self.born.entry(acc.key.clone()).or_insert(now);
                        let appear = if born - start < 0.1 {
                            // First frames: the cards come in one after another.
                            ease_out_cubic((since - idx as f32 * 0.03) / 0.25)
                        } else {
                            ease_out_cubic(((now - born) / 0.25) as f32)
                        };
                        let show_account =
                            per_provider.get(&acc.provider).copied().unwrap_or(0) > 1;
                        self.card(ui, pal, &f, acc, rect, &m, idx, appear, now, show_account);
                        self.last
                            .insert(acc.key.clone(), ((*acc).clone(), target, show_account));
                        idx += 1;
                    }
                }
                if cards.is_empty() && !f.accounts.is_empty() {
                    ui.painter().text(
                        full.center(),
                        Align2::CENTER_CENTER,
                        f.lang.t(
                            "Todos os cartões estão ocultos. Mostre-os pelo menu.",
                            "Every card is hidden. Show them from the menu.",
                        ),
                        FontId::proportional(13.0),
                        pal.faint,
                    );
                }
            });

        if self.tweens.active || self.animating(now) {
            ui.ctx().request_repaint();
        } else {
            // Countdowns tick once a second.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(1000));
        }
    }

    /// A round title bar button; returns its response and hover amount.
    fn round_button(
        &mut self,
        ui: &Ui,
        p: &Painter,
        pal: &Palette,
        c: Pos2,
        id: &str,
        active: bool,
    ) -> (Response, f32) {
        let resp = ui.interact(
            resp_rect(c),
            ui.scope_id().with(("btn", id)),
            Sense::click(),
        );
        let hover = ui.ctx().animate_bool_with_time(
            ui.scope_id().with(("btn-h", id)),
            resp.hovered() || active,
            0.15,
        );
        let press = if resp.is_pointer_button_down_on() {
            0.6
        } else {
            0.0
        };
        p.circle_filled(c, BTN_R, lerp_color(pal.card, pal.card_hover, hover));
        p.circle_stroke(
            c,
            BTN_R - 0.5,
            Stroke::new(
                1.0,
                lerp_color(pal.border, pal.border_hover, (hover + press).min(1.0)),
            ),
        );
        (resp, hover)
    }

    #[allow(clippy::too_many_arguments)]
    fn card(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        f: &Frame<'_>,
        acc: &Account,
        rect: Rect,
        m: &Metrics,
        idx: usize,
        appear: f32,
        now: f64,
        show_account: bool,
    ) {
        let lang = f.lang;
        if appear < 1.0 {
            self.tweens.active = true;
        }
        if appear <= 0.0 {
            return;
        }
        let rect = rect.translate(vec2(0.0, (1.0 - appear) * 14.0));
        let resp = ui.interact(rect, ui.scope_id().with(("card", &acc.key)), Sense::hover());
        let hover = ui.ctx().animate_bool_with_time(
            ui.scope_id().with(("card-h", &acc.key)),
            resp.hovered(),
            0.18,
        );
        let unavailable = matches!(acc.reading, Reading::Unavailable(_));
        let a = appear * if unavailable { 0.72 } else { 1.0 };
        let p = ui.painter_at(rect.expand(8.0));

        // Soft shadow on hover.
        if hover > 0.0 && !pal.dark {
            p.rect_filled(
                rect.translate(vec2(0.0, 2.0)).expand(1.0),
                CornerRadius::same(CARD_R + 1),
                Color32::from_black_alpha((10.0 * hover * a) as u8),
            );
        }
        p.rect_filled(
            rect,
            CornerRadius::same(CARD_R),
            lerp_color(pal.card, pal.card_hover, hover).gamma_multiply(appear),
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(CARD_R),
            Stroke::new(
                1.0,
                lerp_color(pal.border, pal.border_hover, hover).gamma_multiply(appear),
            ),
            StrokeKind::Inside,
        );

        // Header: icon on a disc, title, optional account, status rings. The disc and the
        // rings are the same size as the title bar buttons.
        let inner = rect.shrink(m.pad);
        let hy = inner.top() + m.head / 2.0;
        let disc = pos2(inner.left() + BTN_R, hy);
        p.circle_filled(disc, BTN_R, pal.track.gamma_multiply(a));
        icons::paint_provider(
            ui,
            acc.provider,
            Rect::from_center_size(disc, Vec2::splat(15.0)),
            pal.text,
            if unavailable { a * 0.5 } else { a },
        );
        let title_font = FontId::new(15.5, FontFamily::Name(SEMIBOLD.into()));
        let title = p.layout_no_wrap(
            acc.title().to_string(),
            title_font,
            pal.text.gamma_multiply(a),
        );
        let title_w = title.size().x;
        p.galley(
            pos2(inner.left() + CIRCLE + 10.0, hy - title.size().y / 2.0),
            title,
            pal.text,
        );
        if show_account && let Some(name) = &acc.account {
            p.text(
                pos2(inner.left() + CIRCLE + 10.0 + title_w + 7.0, hy + 0.5),
                Align2::LEFT_CENTER,
                format!("·  {name}"),
                FontId::proportional(13.0),
                pal.muted.gamma_multiply(a),
            );
        }

        let body_top = inner.top() + m.head + m.gap * BODY_GAP;
        match &acc.reading {
            Reading::Loading => {
                // Shimmering placeholders.
                let phase = ((now as f32 * 1.4) % 1.0).fract();
                self.tweens.active = true;
                for i in 0..2 {
                    let y = body_top + i as f32 * m.row;
                    let line = Rect::from_min_size(
                        pos2(inner.left(), y + 2.0),
                        vec2(inner.width() * 0.3, 10.0),
                    );
                    p.rect_filled(line, 5.0, pal.track.gamma_multiply(a));
                    let bar = Rect::from_min_size(
                        pos2(inner.left(), y + 24.0),
                        vec2(inner.width(), BAR_H),
                    );
                    p.rect_filled(bar, 3.0, pal.track.gamma_multiply(a));
                    let sx = bar.left() + bar.width() * (phase * 1.4 - 0.2);
                    let glow = Rect::from_min_max(
                        pos2(sx, bar.top()),
                        pos2(sx + bar.width() * 0.2, bar.bottom()),
                    )
                    .intersect(bar);
                    if glow.width() > 0.0 {
                        p.rect_filled(glow, 3.0, pal.faint.gamma_multiply(0.35 * a));
                    }
                }
            }
            Reading::Unavailable(reason) => {
                p.text(
                    pos2(inner.left(), body_top + 4.0),
                    Align2::LEFT_TOP,
                    lang.t("Sem dados", "No data"),
                    FontId::proportional(14.0),
                    pal.muted.gamma_multiply(a),
                );
                p.text(
                    pos2(inner.left(), body_top + 24.0),
                    Align2::LEFT_TOP,
                    capitalize(&lang.data(reason)),
                    FontId::proportional(12.5),
                    pal.faint.gamma_multiply(appear),
                );
            }
            Reading::Ok(groups) => {
                // Concentric rings, outer to inner: hours, week, month (the windows of the most
                // urgent group, Account::ring_group). Same place and size on every card; a ring shows only if it applies.
                let rc = pos2(inner.right() - BTN_R, hy);
                let mut tip = Vec::new();
                for (i, w) in acc.by_period(f.now).into_iter().enumerate() {
                    let Some(w) = w else { continue };
                    let st = w.status(f.now);
                    let v = self.tweens.get(
                        &format!("ring:{}:{i}", acc.key),
                        w.remaining,
                        0.0,
                        now,
                        0.3,
                        0.05 + idx as f32 * 0.03 + i as f32 * 0.04,
                    );
                    let track = if st == Status::Empty {
                        lerp_color(pal.track, pal.empty, 0.45)
                    } else {
                        pal.track
                    };
                    p.circle_stroke(rc, RING_R[i], Stroke::new(RING_W, track.gamma_multiply(a)));
                    arc(
                        &p,
                        rc,
                        RING_R[i],
                        v,
                        Stroke::new(RING_W, pal.status(st).gamma_multiply(a)),
                    );
                    tip.push(format!("{} · {}%", lang.data(&w.label), pct(w.remaining)));
                }
                if !tip.is_empty() {
                    let ring_rect = Rect::from_center_size(rc, Vec2::splat(CIRCLE + 4.0));
                    ui.interact(
                        ring_rect,
                        ui.scope_id().with(("ring", &acc.key)),
                        Sense::hover(),
                    )
                    .on_hover_text(tip.join(
                        "
",
                    ));
                }
                let mut y = body_top;
                // Numbers that are not fresh: how old they are, and why on hover.
                if let Some(note) = &acc.note {
                    p.text(
                        pos2(inner.left(), y),
                        Align2::LEFT_TOP,
                        capitalize(&lang.data(note)),
                        FontId::proportional(12.5),
                        pal.status(Status::Warning).gamma_multiply(a),
                    );
                    let line =
                        Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), NOTE_H));
                    let hit = ui.interact(
                        line,
                        ui.scope_id().with(("failed", &acc.key)),
                        Sense::hover(),
                    );
                    if let Some(reason) = &acc.error {
                        hit.on_hover_text(capitalize(&lang.data(reason)));
                    }
                    y += NOTE_H;
                }
                let many = groups.len() > 1;
                let mut row_i = 0;
                for (gi, g) in groups.iter().enumerate() {
                    if many {
                        p.text(
                            pos2(inner.left(), y + m.group * 0.45),
                            Align2::LEFT_CENTER,
                            g.name.to_uppercase(),
                            FontId::new(11.0, FontFamily::Name(SEMIBOLD.into())),
                            pal.muted.gamma_multiply(a * 0.75),
                        );
                        y += m.group;
                    }
                    if let Some(note) = &g.note {
                        let line =
                            Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), NOTE_H));
                        if let Some(tip) = &g.tip {
                            ui.interact(
                                line,
                                ui.scope_id().with(("note", &acc.key, gi)),
                                Sense::hover(),
                            )
                            .on_hover_text(capitalize(&lang.data(tip)));
                        }
                        p.text(
                            pos2(inner.left(), y),
                            Align2::LEFT_TOP,
                            capitalize(&lang.data(note)),
                            FontId::proportional(12.5),
                            // Above numbers it is a warning about them; alone, a plain reason.
                            if g.windows.is_empty() {
                                pal.faint
                            } else {
                                pal.status(Status::Warning)
                            }
                            .gamma_multiply(a),
                        );
                        y += NOTE_H;
                    }
                    for (wi, w) in g.windows.iter().enumerate() {
                        let row =
                            Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), m.row));
                        let delay = 0.05 + idx as f32 * 0.03 + row_i as f32 * 0.02;
                        let ctx = RowCtx {
                            pal,
                            lang,
                            now_utc: f.now,
                            now,
                            painter: &p,
                            alpha: a,
                            delay,
                        };
                        self.row(ui, &ctx, &format!("bar:{}:{gi}:{wi}", acc.key), w, row);
                        y += m.row;
                        row_i += 1;
                        if let Some(fit) = &w.fit {
                            let id = format!("fit:{}:{gi}:{wi}", acc.key);
                            fit_lines(ui, &ctx, &id, fit, w.resets_at, row);
                            y += lines_under(w, f.now) as f32 * FIT_H;
                        }
                    }
                }
            }
        }
    }

    fn row(&mut self, ui: &mut Ui, c: &RowCtx<'_>, id: &str, w: &Window, row: Rect) {
        let (pal, p, a, lang) = (c.pal, c.painter, c.alpha, c.lang);
        let st = w.status(c.now_utc);
        let color = pal.status(st);
        let v = self.tweens.get(id, w.remaining, 0.0, c.now, 0.3, c.delay);
        let resp = ui.interact(row, ui.scope_id().with(id), Sense::hover());
        let hover =
            ui.ctx()
                .animate_bool_with_time(ui.scope_id().with((id, "h")), resp.hovered(), 0.15);
        let label = lang.data(&w.label);
        // An untouched window has no running timer: no countdown, no pace marker.
        let idle = w.idle(c.now_utc);

        let line_y = row.top() + 9.0;
        p.text(
            pos2(row.left(), line_y),
            Align2::LEFT_CENTER,
            &label,
            FontId::proportional(13.0),
            lerp_color(pal.muted, pal.text, hover * 0.6).gamma_multiply(a),
        );
        // Switched off by the vendor: the reason where the bar would be, and no level to show.
        if w.off {
            p.text(
                pos2(row.left(), row.top() + 22.0 + BAR_H / 2.0),
                Align2::LEFT_CENTER,
                lang.data(crate::model::OFF_NOTE),
                FontId::proportional(12.0),
                pal.muted.gamma_multiply(a * 0.8),
            );
            return;
        }
        // Right side: countdown (muted), then the percentage.
        // A window reset since the last reading has no level yet: a dash for the percentage, a
        // muted word in the countdown's place and a ghost bar, never a green 100%.
        let awaiting = w.awaiting;
        let pct_g = p.layout_no_wrap(
            if awaiting {
                "—".to_string()
            } else {
                format!("{}%", pct(v))
            },
            FontId::new(13.5, FontFamily::Name(SEMIBOLD.into())),
            if awaiting { pal.muted } else { pal.text }.gamma_multiply(a),
        );
        let pct_w = pct_g.size().x;
        p.galley(
            pos2(row.right() - pct_w, line_y - pct_g.size().y / 2.0),
            pct_g,
            pal.text,
        );
        if awaiting {
            p.text(
                pos2(row.right() - pct_w - 10.0, line_y + 0.5),
                Align2::RIGHT_CENTER,
                lang.t("aguardando leitura", "awaiting reading"),
                FontId::proportional(12.0),
                pal.muted.gamma_multiply(a * 0.8),
            );
        }
        if let Some(at) = w.resets_at.filter(|_| !idle) {
            let left = (at - c.now_utc).num_seconds();
            p.text(
                pos2(row.right() - pct_w - 10.0, line_y + 0.5),
                Align2::RIGHT_CENTER,
                countdown(left, lang),
                FontId::proportional(12.0),
                pal.muted.gamma_multiply(a * 0.8),
            );
        }

        // Bar.
        let bar = Rect::from_min_size(pos2(row.left(), row.top() + 22.0), vec2(row.width(), BAR_H));
        let track = if st == Status::Empty {
            lerp_color(pal.track, pal.empty, 0.3)
        } else {
            pal.track
        };
        p.rect_filled(bar, 3.0, track.gamma_multiply(a));
        if awaiting {
            p.rect_filled(bar, 3.0, pal.muted.gamma_multiply(a * 0.35));
        } else if v > 0.0005 {
            let fill = Rect::from_min_size(bar.min, vec2((bar.width() * v).max(BAR_H), BAR_H));
            p.rect_filled(fill, 3.0, color.gamma_multiply(a));
        }
        // Pace marker: where the fill would be at an even pace.
        if let Some(t) = w.time_left_fraction(c.now_utc).filter(|_| !idle) {
            // Drawn straight from the clock: it moves too slowly to need a tween, and a tween
            // restarted every second would keep the window repainting.
            let tv = t;
            let appear = ease_in_out(
                ((c.now as f32) - (self.start.unwrap_or(0.0) as f32) - c.delay - 0.2) / 0.2,
            );
            if appear < 1.0 {
                self.tweens.active = true;
            }
            let x = bar.left() + bar.width() * tv;
            let tick = Rect::from_center_size(pos2(x, bar.center().y), vec2(12.0, 20.0));
            let tick_resp = ui.interact(tick, ui.scope_id().with((id, "pace")), Sense::hover());
            let tick_h = ui.ctx().animate_bool_with_time(
                ui.scope_id().with((id, "pace-h")),
                tick_resp.hovered(),
                0.15,
            );
            let h = 6.0 + 2.0 * hover.max(tick_h);
            p.line_segment(
                [pos2(x, bar.center().y - h), pos2(x, bar.center().y + h)],
                Stroke::new(
                    1.6 + 0.6 * tick_h,
                    pal.pace.gamma_multiply((0.55 + 0.35 * tick_h) * a * appear),
                ),
            );
            tick_resp.on_hover_ui(|ui| {
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, color);
                    ui.label(status_name(st, lang));
                });
            });
        }

        if !idle && (w.resets_at.is_some() || pace_text(w, c.now_utc, lang).is_some()) {
            resp.on_hover_ui(|ui| {
                if let Some(at) = w.resets_at {
                    ui.label(format!(
                        "{} {}",
                        lang.t("Renova", "Resets"),
                        local_when(at, lang)
                    ));
                }
                if let Some(line) = pace_text(w, c.now_utc, lang) {
                    ui.label(egui::RichText::new(line).weak());
                }
            });
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    GitHub,
    Lang,
    Refresh,
    Startup,
    Streamer,
    Theme,
    Update,
    Log,
}

/// The surface of the menu and of Settings: shadow, fill and hairline.
fn surface(p: &Painter, pal: &Palette, rect: Rect, shown: f32) {
    let shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(((if pal.dark { 90.0 } else { 26.0 }) * shown) as u8),
    };
    p.add(shadow.as_shape(rect, CornerRadius::same(CARD_R)));
    p.rect_filled(
        rect,
        CornerRadius::same(CARD_R),
        pal.card.gamma_multiply(shown),
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(CARD_R),
        Stroke::new(1.0, pal.border.gamma_multiply(shown)),
        StrokeKind::Inside,
    );
}

/// A menu or Settings row: its click, hover fill and name. Returns the response, where the
/// row's icon goes and its ink.
fn menu_row(
    ui: &Ui,
    p: &Painter,
    pal: &Palette,
    id: &str,
    r: Rect,
    name: &str,
    shown: f32,
) -> (Response, Pos2, Color32) {
    let resp = ui.interact(r, ui.scope_id().with(("row", id)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let h =
        ui.ctx()
            .animate_bool_with_time(ui.scope_id().with(("row-h", id)), resp.hovered(), 0.15);
    if h > 0.0 {
        p.rect_filled(
            r,
            CornerRadius::same(7),
            pal.track.gamma_multiply(h * shown),
        );
    }
    let ink = lerp_color(pal.muted, pal.text, 0.55 + 0.45 * h).gamma_multiply(shown);
    p.text(
        pos2(r.left() + 40.0, r.center().y + 0.5),
        Align2::LEFT_CENTER,
        name,
        FontId::new(12.0, FontFamily::Name(SEMIBOLD.into())),
        ink,
    );
    (resp, pos2(r.left() + 18.0, r.center().y), ink)
}

/// The refresh interval as Settings shows it.
fn refresh_value(mins: Option<u32>) -> String {
    mins.map_or_else(|| "AUTO".to_string(), |m| format!("{m} MIN"))
}

/// The Theme button's tooltip: what it is and the mode in use.
fn theme_tip(mode: ThemeMode, lang: Lang) -> String {
    format!("{} \u{b7} {}", lang.t("Tema", "Theme"), mode.name(lang))
}

/// The Update icon as the last check left it, in the menu and in Settings.
fn update_mark(p: &Painter, pal: &Palette, c: Pos2, state: &UpdateState, ink: Color32) {
    match state {
        UpdateState::Checking | UpdateState::Installing | UpdateState::Ready => {
            update_icon(p, c, pal.faint);
        }
        UpdateState::UpToDate => check_icon(p, c, 1.0, pal.ok),
        UpdateState::Failed => update_icon(p, c, pal.warn),
        UpdateState::Available(..) => {
            update_icon(p, c, ink);
            p.circle_filled(c + vec2(DOT_AT, -DOT_AT), DOT_R, pal.ok);
        }
        UpdateState::Idle => update_icon(p, c, ink),
    }
}

/// A click on Update: install what waits, or check again. True when it leaves for the release
/// page (there is no installable exe), so whatever was clicked can close.
fn update_click(state: &UpdateState, act: &mut Actions) -> bool {
    match state {
        UpdateState::Available(_, _, asset) => {
            act.install_update = true;
            return asset.is_none();
        }
        UpdateState::Installing | UpdateState::Ready => {}
        _ => act.check_update = true,
    }
    false
}

/// The Update button's tooltip: what it is and how the last check went.
fn update_tip(state: &UpdateState, lang: Lang) -> String {
    let name = lang.t("Atualizar", "Update");
    let note = match state {
        UpdateState::Idle => return name.to_string(),
        UpdateState::Checking | UpdateState::Installing | UpdateState::Ready => {
            "\u{2026}".to_string()
        }
        UpdateState::UpToDate => lang.t("em dia", "up to date").to_string(),
        UpdateState::Available(v, ..) => format!("v{v}"),
        UpdateState::Failed => lang.t("sem conex\u{e3}o", "offline").to_string(),
    };
    format!("{name} \u{b7} {note}")
}

fn resp_rect(c: Pos2) -> Rect {
    Rect::from_center_size(c, Vec2::splat(CIRCLE))
}

struct RowCtx<'a> {
    pal: &'a Palette,
    lang: Lang,
    now_utc: DateTime<Utc>,
    now: f64,
    painter: &'a Painter,
    alpha: f32,
    delay: f32,
}

/// Row-major grid: every card in a row shares the row's height.
/// Returns (y, height) per row and the total height.
/// Where everything goes for a window area: the densest layout that fits, or the smallest.
struct Grid {
    outer: f32,
    content_w: f32,
    left: f32,
    grid_top: f32,
    avail_h: f32,
    cols: usize,
    m: Metrics,
    rows: Vec<(f32, f32)>,
    total_h: f32,
}

impl Grid {
    fn plan(cards: &[&Account], full: Rect, now: DateTime<Utc>) -> Grid {
        let outer = (full.width() * 0.045).clamp(16.0, 56.0);
        let content_w = (full.width() - outer * 2.0).min(1280.0);
        let left = full.center().x - content_w / 2.0;
        // The same margin above and below the grid.
        let compact = full.height() < 640.0;
        let margin = outer * if compact { 0.35 } else { 0.6 };
        // Room for the refresh and menu buttons above the cards.
        let grid_top = full.top() + margin + BTN_GAP + CIRCLE;
        let avail_h = full.bottom() - grid_top - margin;

        let max_cols = if content_w >= 980.0 {
            3
        } else if content_w >= 620.0 {
            2
        } else {
            1
        };
        // Pick the largest density that fits; when even the smallest does not, add a column
        // (as long as cards stay readable).
        let fit = |cols: usize| {
            let mut k = 1.0;
            loop {
                let m = Metrics::at(k);
                let (rows, total_h) = grid_rows(cards, cols, &m, now);
                if total_h <= avail_h || k <= MIN_K {
                    return (cols, m, rows, total_h);
                }
                k -= 0.05;
            }
        };
        let n = cards.len().max(1);
        let mut best = fit(max_cols.min(n));
        let mut cols = best.0;
        while best.3 > avail_h && cols < 3.min(n) {
            cols += 1;
            let gap = Metrics::at(MIN_K).gap;
            if (content_w - gap * (cols - 1) as f32) / (cols as f32) < MIN_CARD_W {
                break;
            }
            let next = fit(cols);
            if next.3 < best.3 {
                best = next;
            }
        }
        let (cols, m, rows, total_h) = best;
        Grid {
            outer,
            content_w,
            left,
            grid_top,
            avail_h,
            cols,
            m,
            rows,
            total_h,
        }
    }
}

fn grid_rows(
    cards: &[&Account],
    cols: usize,
    m: &Metrics,
    now: DateTime<Utc>,
) -> (Vec<(f32, f32)>, f32) {
    let mut out = Vec::new();
    let mut y = 0.0;
    for chunk in cards.chunks(cols) {
        let h = chunk
            .iter()
            .map(|a| card_height(a, m, now))
            .fold(0.0, f32::max);
        out.push((y, h));
        y += h + m.gap;
    }
    let total = (y - m.gap).max(0.0);
    (out, total)
}

/// Height of a group's note line.
const NOTE_H: f32 = 22.0;

/// Height of each line under a weekly bar about the 5-hour windows it holds.
const FIT_H: f32 = 18.0;

/// Lines under a bar: the windows it holds, and whether the week moved away from its usual.
/// None once the week has renewed: the reading no longer tells either.
fn lines_under(w: &Window, now: DateTime<Utc>) -> usize {
    match w.fit {
        Some(f) if w.resets_at.is_none_or(|t| t > now) => {
            usize::from(f.left.is_some()) + usize::from(f.shift.is_some())
        }
        _ => 0,
    }
}

/// Under a weekly bar: about how many full 5-hour windows the week still holds, and, for the
/// rest of a week whose windows cost clearly more or less of it than usual, that it does.
/// The time left in the week caps the windows at the frame's own time (`Fit::left_at`); once
/// the week has renewed, nothing is said until the next reading (`lines_under`).
fn fit_lines(
    ui: &Ui,
    c: &RowCtx<'_>,
    id: &str,
    fit: &Fit,
    resets_at: Option<DateTime<Utc>>,
    row: Rect,
) {
    let (p, a, lang) = (c.painter, c.alpha, c.lang);
    let font = FontId::proportional(12.0);
    let pct = |x: f32| (x * 100.0).round().max(1.0) as i32;
    // The longest wording that fits the card, else the short one.
    let fitting = |long: String, short: String, color: Color32| {
        let g = p.layout_no_wrap(long, font.clone(), color);
        if g.size().x <= row.width() {
            g
        } else {
            p.layout_no_wrap(short, font.clone(), color)
        }
    };
    let mut top = row.top() + 31.0;
    let share = pct(fit.share);
    if resets_at.is_some_and(|t| t <= c.now_utc) {
        return;
    }
    if let Some(left) = fit.left_at(resets_at, c.now_utc) {
        let (long, short) = windows_text(left.floor().max(0.0) as u32, lang);
        let (long, short) = (capitalize(&long), capitalize(&short));
        let muted = c.pal.muted.gamma_multiply(a * 0.8);
        let g = fitting(long, short, muted);
        let line = Rect::from_min_size(pos2(row.left(), top), vec2(g.size().x, FIT_H));
        p.galley(pos2(row.left(), top), g, muted);
        ui.interact(line, ui.scope_id().with(id), Sense::hover())
            .on_hover_text(match lang {
                Lang::Pt => format!(
                    "Cada janela de 5 horas inteira gasta cerca de {share}% da semana, medido nas leituras desta conta."
                ),
                Lang::En => format!(
                    "Each full 5-hour window takes about {share}% of the week, measured from this account's own readings."
                ),
            });
        top += FIT_H;
    }
    let Some((shift, usual)) = fit.shift else {
        return;
    };
    let warn = c.pal.status(Status::Warning).gamma_multiply(a);
    let faster = shift == Shift::Faster;
    let (long, short) = match (lang, faster) {
        (Lang::Pt, true) => (
            "Semana gastando mais rápido que o normal",
            "Mais rápido que o normal",
        ),
        (Lang::Pt, false) => (
            "Semana gastando mais devagar que o normal",
            "Mais devagar que o normal",
        ),
        (Lang::En, true) => ("Week going faster than usual", "Faster than usual"),
        (Lang::En, false) => ("Week going slower than usual", "Slower than usual"),
    };
    let g = fitting(long.into(), short.into(), warn);
    let line = Rect::from_min_size(pos2(row.left(), top), vec2(g.size().x, FIT_H));
    p.galley(pos2(row.left(), top), g, warn);
    let usual = pct(usual);
    ui.interact(line, ui.scope_id().with((id, "shift")), Sense::hover())
        .on_hover_text(match lang {
            Lang::Pt => format!(
                "Uma janela de 5 horas inteira gasta cerca de {share}% da semana agora, contra cerca de {usual}% antes. O provedor pode ter mudado algo."
            ),
            Lang::En => format!(
                "A full 5-hour window takes about {share}% of the week now, against about {usual}% before. The provider may have changed something."
            ),
        });
}

/// "About 4 full 5-hour windows left this week", and a shorter wording for narrow cards.
fn windows_text(n: u32, lang: Lang) -> (String, String) {
    match (lang, n) {
        (Lang::Pt, 0) => (
            "menos de 1 janela inteira de 5 horas".into(),
            "menos de 1 janela de 5 h".into(),
        ),
        (Lang::Pt, 1) => (
            "resta cerca de 1 janela inteira de 5 horas".into(),
            "resta ~1 janela de 5 h".into(),
        ),
        (Lang::Pt, n) => (
            format!("restam cerca de {n} janelas inteiras de 5 horas"),
            format!("restam ~{n} janelas de 5 h"),
        ),
        (Lang::En, 0) => (
            "less than 1 full 5-hour window left this week".into(),
            "under 1 full 5-hour window".into(),
        ),
        (Lang::En, 1) => (
            "about 1 full 5-hour window left this week".into(),
            "~1 full 5-hour window left".into(),
        ),
        (Lang::En, n) => (
            format!("about {n} full 5-hour windows left this week"),
            format!("~{n} full 5-hour windows left"),
        ),
    }
}

/// Height of a card whose content ends exactly `pad` above its bottom edge, like the top.
fn card_height(a: &Account, m: &Metrics, now: DateTime<Utc>) -> f32 {
    let body = match &a.reading {
        // The last placeholder bar ends 30 px into its row.
        Reading::Loading => m.row + 30.0,
        Reading::Unavailable(_) => 40.0,
        Reading::Ok(groups) => {
            let rows: usize = groups.iter().map(|g| g.windows.len()).sum();
            let heads = if groups.len() > 1 {
                groups.len() as f32 * m.group
            } else {
                0.0
            };
            let notes = (groups.iter().filter(|g| g.note.is_some()).count()
                + usize::from(a.note.is_some())) as f32
                * NOTE_H;
            let fits: usize = groups
                .iter()
                .flat_map(|g| &g.windows)
                .map(|w| lines_under(w, now))
                .sum();
            // The last row's bar ends 28 px into it.
            rows.saturating_sub(1) as f32 * m.row
                + if rows > 0 { 28.0 } else { 0.0 }
                + heads
                + notes
                + fits as f32 * FIT_H
        }
    };
    m.pad * 2.0 + m.head + m.gap * BODY_GAP + body
}

/// One switch of the menu's provider list.
#[derive(Clone)]
struct Switch {
    key: String,
    provider: Provider,
    title: String,
    on: bool,
    /// Set for an account that hid itself: the card it shows on.
    card: Option<String>,
}

/// Every card, shown or hidden, plus each account that hid itself, alphabetical like the grid.
fn switches(accounts: &[Account], prefs: &Prefs, now: DateTime<Utc>) -> Vec<Switch> {
    let (gone, active): (Vec<&Account>, Vec<&Account>) =
        accounts.iter().partition(|a| a.inactive());
    let active: Vec<Account> = active.into_iter().cloned().collect();
    let mut out: Vec<Switch> = crate::model::merge_claude(&active, now)
        .iter()
        .map(|a| Switch {
            key: a.key.clone(),
            provider: a.provider,
            title: a.title().to_string(),
            on: !prefs.hidden.contains(&a.key),
            card: None,
        })
        .collect();
    for a in gone {
        // Named only when the provider has other accounts to tell it from.
        let several = accounts.iter().filter(|b| b.provider == a.provider).count() > 1;
        let title = match &a.account {
            Some(name) if several => format!("{} · {name}", a.title()),
            _ => a.title().to_string(),
        };
        out.push(Switch {
            key: a.key.clone(),
            provider: a.provider,
            title,
            on: prefs.shows_inactive(&a.key, a.card_key()),
            card: Some(a.card_key().to_string()),
        });
    }
    out.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then(a.key.cmp(&b.key))
    });
    out
}

fn status_name(st: Status, lang: Lang) -> &'static str {
    match st {
        Status::Ok => lang.t("No ritmo", "On pace"),
        Status::Warning => lang.t("Atenção", "Attention"),
        Status::Critical => lang.t("Crítica", "Critical"),
        Status::Empty => lang.t("Esgotada", "Depleted"),
    }
}

fn pct(v: f32) -> i32 {
    (v * 100.0).round() as i32
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn countdown(secs: i64, lang: Lang) -> String {
    if secs <= 0 {
        return lang.t("agora", "now").into();
    }
    let m = secs / 60;
    let h = m / 60;
    let d = h / 24;
    if d >= 1 {
        format!("{d}d {}h", h % 24)
    } else if h >= 1 {
        format!("{h}h {}m", m % 60)
    } else if m >= 1 {
        format!("{m} min")
    } else {
        format!("{secs} s")
    }
}

fn local_when(at: DateTime<Utc>, lang: Lang) -> String {
    use chrono::{Datelike, Timelike};
    let l = at.with_timezone(&Local);
    let today = Local::now().date_naive();
    let day = if l.date_naive() == today {
        lang.t("hoje", "today").to_string()
    } else if l.date_naive() == today.succ_opt().unwrap_or(today) {
        lang.t("amanhã", "tomorrow").to_string()
    } else {
        let wd = l.weekday().num_days_from_monday() as usize;
        let mo = l.month0() as usize;
        match lang {
            Lang::Pt => {
                const WD: [&str; 7] = ["seg", "ter", "qua", "qui", "sex", "sáb", "dom"];
                const MO: [&str; 12] = [
                    "jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov",
                    "dez",
                ];
                format!("{}, {} {}", WD[wd], l.day(), MO[mo])
            }
            Lang::En => {
                const WD: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                const MO: [&str; 12] = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ];
                format!("{}, {} {}", WD[wd], MO[mo], l.day())
            }
        }
    };
    format!("{day} {:02}:{:02}", l.hour(), l.minute())
}

/// Plain-language pace: will this window run out before it resets?
fn pace_text(w: &Window, now: DateTime<Utc>, lang: Lang) -> Option<String> {
    let t_left = w.time_left_fraction(now)?;
    let len = w.length?.as_secs_f32();
    let elapsed = (1.0 - t_left) * len;
    let used = 1.0 - w.remaining;
    if w.remaining <= 0.005 {
        return None;
    }
    if elapsed < len * 0.02 || used < 0.01 {
        return None;
    }
    let rate = used / elapsed; // fraction per second
    let to_empty = w.remaining / rate;
    let until_reset = t_left * len;
    Some(if to_empty < until_reset {
        let a = countdown(to_empty as i64, lang);
        match lang {
            Lang::Pt => format!("Acaba em {a}"),
            Lang::En => format!("Runs out in {a}"),
        }
    } else {
        let leftover = pct((w.remaining - rate * until_reset).max(0.0));
        match lang {
            Lang::Pt => format!("Sobra ~{leftover}%"),
            Lang::En => format!("~{leftover}% left at reset"),
        }
    })
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

fn arc(p: &Painter, c: Pos2, r: f32, frac: f32, stroke: Stroke) {
    if frac <= 0.001 {
        return;
    }
    let n = (48.0 * frac).ceil().max(2.0) as usize;
    let start = -TAU / 4.0;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = start + TAU * frac * i as f32 / n as f32;
            c + Vec2::angled(a) * r
        })
        .collect();
    p.add(Shape::line(
        pts,
        PathStroke::new(stroke.width, stroke.color),
    ));
}

fn refresh_icon(p: &Painter, c: Pos2, rot: f32, color: Color32) {
    let svg = egui::include_image!("../assets/icons/refresh.svg");
    icons::paint_line(p, svg, c, color, rot);
}

/// Sun (light), moon (dark) or monitor (follow the system).
fn theme_icon(p: &Painter, c: Pos2, mode: ThemeMode, color: Color32) {
    let s = Stroke::new(1.5, color);
    match mode {
        ThemeMode::Light => {
            p.circle_stroke(c, 3.4, s);
            for i in 0..8 {
                let d = Vec2::angled(i as f32 / 8.0 * TAU);
                p.line_segment([c + d * 5.6, c + d * 7.6], s);
            }
        }
        ThemeMode::Dark => {
            let svg = egui::include_image!("../assets/icons/dark-theme.svg");
            icons::paint_line(p, svg, c, color, 0.0);
        }
        ThemeMode::System => {
            let screen = Rect::from_center_size(c - vec2(0.0, 1.5), vec2(14.0, 9.5));
            p.rect_stroke(screen, 1.5, s, StrokeKind::Middle);
            p.line_segment(
                [pos2(c.x, screen.bottom()), pos2(c.x, screen.bottom() + 3.0)],
                s,
            );
            p.line_segment(
                [
                    pos2(c.x - 3.5, screen.bottom() + 3.2),
                    pos2(c.x + 3.5, screen.bottom() + 3.2),
                ],
                s,
            );
        }
    }
}

/// A check mark drawn from its short stroke to its long one as `t` goes 0 to 1.
fn check_icon(p: &Painter, c: Pos2, t: f32, color: Color32) {
    let a = c + vec2(-5.0, 0.2);
    let b = c + vec2(-1.6, 3.6);
    let e = c + vec2(5.2, -3.6);
    let (l1, l2) = (a.distance(b), b.distance(e));
    let d = t.clamp(0.0, 1.0) * (l1 + l2);
    let mut pts = vec![a];
    if d <= l1 {
        pts.push(a + (b - a) * (d / l1).max(0.01));
    } else {
        pts.push(b);
        pts.push(b + (e - b) * ((d - l1) / l2));
    }
    p.add(Shape::line(pts, PathStroke::new(1.8, color)));
}

/// An arrow coming down onto a tray: download the new version.
fn update_icon(p: &Painter, c: Pos2, color: Color32) {
    let svg = egui::include_image!("../assets/icons/update.svg");
    icons::paint_line(p, svg, c, color, 0.0);
}

/// A menu switch: the track fills with the "on pace" color as `on` goes 0 to 1, the knob slides.
fn switch(p: &Painter, pal: &Palette, c: Pos2, on: f32, shown: f32) {
    let sw = Rect::from_center_size(c, vec2(26.0, 14.0));
    p.rect_filled(
        sw,
        CornerRadius::same(7),
        lerp_color(pal.track, pal.ok, on).gamma_multiply(shown),
    );
    let kx = egui::lerp(sw.left() + 7.0..=sw.right() - 7.0, on);
    p.circle_filled(
        pos2(kx, sw.center().y),
        5.0,
        lerp_color(pal.faint, Color32::WHITE, on).gamma_multiply(shown),
    );
}

/// A written page: the usage log.
fn log_icon(p: &Painter, c: Pos2, color: Color32) {
    let svg = egui::include_image!("../assets/icons/usage-log.svg");
    icons::paint_line(p, svg, c, color, 0.0);
}

/// An eye with a line through it: streamer mode.
fn streamer_icon(p: &Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.5, color);
    let lid = |sign: f32| -> Vec<Pos2> {
        (0..=16)
            .map(|i| {
                let t = i as f32 / 16.0;
                let x = -7.0 + 14.0 * t;
                c + vec2(x, sign * 4.5 * (1.0 - (2.0 * t - 1.0).powi(2)))
            })
            .collect()
    };
    p.add(Shape::line(lid(-1.0), PathStroke::new(s.width, s.color)));
    p.add(Shape::line(lid(1.0), PathStroke::new(s.width, s.color)));
    p.circle_stroke(c, 2.0, s);
    p.line_segment([c + vec2(-6.0, 6.0), c + vec2(6.0, -6.0)], s);
}

/// A power symbol: start with Windows.
fn power_icon(p: &Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.5, color);
    let r = 6.0;
    let gap = 0.16;
    let n = 32;
    let start = -TAU / 4.0 + TAU * gap / 2.0;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| c + Vec2::angled(start + TAU * (1.0 - gap) * i as f32 / n as f32) * r)
        .collect();
    p.add(Shape::line(pts, PathStroke::new(s.width, s.color)));
    p.line_segment([c + vec2(0.0, -7.5), c + vec2(0.0, -1.0)], s);
}

/// Four tiles: the providers' cards.
fn providers_icon(p: &Painter, c: Pos2, color: Color32) {
    for d in [
        vec2(-3.5, -3.5),
        vec2(3.5, -3.5),
        vec2(-3.5, 3.5),
        vec2(3.5, 3.5),
    ] {
        p.rect_stroke(
            Rect::from_center_size(c + d, Vec2::splat(5.0)),
            1.0,
            Stroke::new(1.2, color),
            StrokeKind::Middle,
        );
    }
}

/// Two sliders: Settings.
fn settings_icon(p: &Painter, c: Pos2, color: Color32, bg: Color32) {
    let s = Stroke::new(1.5, color);
    for (dy, knob) in [(-3.5, 2.5), (3.5, -2.5)] {
        p.line_segment([c + vec2(-6.5, dy), c + vec2(6.5, dy)], s);
        p.circle(c + vec2(knob, dy), 2.4, bg, s);
    }
}

/// Points right when folded and turns down as `open` goes 0 to 1.
fn chevron(p: &Painter, c: Pos2, open: f32, color: Color32) {
    let turn = egui::emath::Rot2::from_angle(open * TAU / 4.0);
    let pts = [vec2(-2.0, -4.0), vec2(2.0, 0.0), vec2(-2.0, 4.0)]
        .map(|v| c + turn * v)
        .to_vec();
    p.add(Shape::line(pts, PathStroke::new(1.5, color)));
}

/// A clock face: the refresh interval.
fn clock_icon(p: &Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.5, color);
    p.circle_stroke(c, 6.5, s);
    p.line_segment([c, c + vec2(0.0, -3.5)], s);
    p.line_segment([c, c + vec2(3.0, 0.0)], s);
}

fn close_icon(p: &Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.5, color);
    let d = CLOSE_R;
    p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], s);
    p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], s);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Vec2 = vec2(800.0, 600.0);
    // Where things land in an 800 x 600 window before any card is laid out.
    const MENU_BUTTON: Pos2 = pos2(638.0, 19.0);
    const FIRST_ROW: Pos2 = pos2(480.0, 62.0);
    const SECOND_ROW: Pos2 = pos2(480.0, 96.0);
    const THEME_ICON: Pos2 = pos2(527.0, 145.0);
    const UPDATE_ICON: Pos2 = pos2(567.0, 145.0);
    // Settings is 300 x 296 in the middle: from (250, 152), rows 34 apart.
    const CLOSE_MARK: Pos2 = pos2(522.5, 181.0);

    /// The middle of Settings' row `i`.
    fn setting(i: u8) -> Pos2 {
        pos2(300.0, 181.0 + 34.0 * f32::from(i))
    }

    struct Window {
        ctx: egui::Context,
        dash: Dashboard,
        accounts: Vec<Account>,
        prefs: Prefs,
        time: f64,
        /// Seconds between frames.
        step: f64,
    }

    impl Window {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let mut w = Self {
                ctx,
                dash: Dashboard::new(),
                accounts: crate::demo::accounts(),
                prefs: Prefs::default(),
                time: 0.0,
                step: 0.5,
            };
            w.frame(vec![]);
            w
        }

        /// One frame `step` later; at half a second every animation has finished.
        fn frame(&mut self, events: Vec<egui::Event>) -> Actions {
            self.time += self.step;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut all = Actions::default();
            let mut out = self.ctx.run_ui(input, |ui| {
                let f = Frame {
                    accounts: &self.accounts,
                    busy: false,
                    now: Utc::now(),
                    lang: Lang::En,
                    theme: ThemeMode::Light,
                    update: UpdateState::Idle,
                    prefs: &self.prefs,
                    autostart: Some(false),
                };
                let bar = Rect::from_min_size(Pos2::ZERO, vec2(SCREEN.x, 38.0));
                let act = self
                    .dash
                    .title_buttons(ui, &Palette::light(), &f, bar, SCREEN.x - 138.0);
                all.cycle_theme |= act.cycle_theme;
                all.toggle_lang |= act.toggle_lang;
                all.check_update |= act.check_update;
                all.toggle_autostart |= act.toggle_autostart;
                all.toggle_log |= act.toggle_log;
                all.cycle_refresh |= act.cycle_refresh;
                all.toggle_streamer |= act.toggle_streamer;
                all.toggle_card = all.toggle_card.take().or(act.toggle_card);
            });
            // Nothing is painted here.
            out.textures_delta.clear();
            all
        }

        fn click(&mut self, at: Pos2) -> Actions {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.frame(vec![button(true)]);
            let act = self.frame(vec![button(false)]);
            self.frame(vec![]);
            act
        }
    }

    #[test]
    fn providers_start_folded_every_time_the_menu_opens() {
        let mut w = Window::new();
        w.click(MENU_BUTTON);
        w.click(FIRST_ROW);
        assert!(w.dash.providers_open);
        assert!(w.click(SECOND_ROW).toggle_card.is_some());
        w.click(MENU_BUTTON);
        // Quick frames: reopened, the list must already be folded, not still folding.
        w.step = 0.01;
        w.click(MENU_BUTTON);
        assert!(!w.dash.providers_open);
        // Folded, Settings sits right under Providers.
        assert!(w.click(SECOND_ROW).toggle_card.is_none());
        assert!(w.dash.settings_open && !w.dash.menu_open);
    }

    #[test]
    fn settings_holds_its_rows_in_alphabetical_order() {
        let mut w = Window::new();
        w.click(MENU_BUTTON);
        w.click(SECOND_ROW);
        assert!(w.click(setting(1)).toggle_lang);
        assert!(w.click(setting(2)).cycle_refresh);
        assert!(w.click(setting(3)).toggle_autostart);
        assert!(w.click(setting(4)).toggle_streamer);
        assert!(w.click(setting(5)).cycle_theme);
        assert!(w.click(setting(6)).check_update);
        assert!(w.click(setting(7)).toggle_log);
        assert!(w.dash.settings_open);
        w.click(pos2(100.0, 500.0));
        assert!(!w.dash.settings_open, "a click outside closes Settings");
        w.click(MENU_BUTTON);
        w.click(SECOND_ROW);
        w.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        assert!(!w.dash.settings_open, "Escape closes Settings");
    }

    #[test]
    fn settings_closes_on_its_mark_and_on_github() {
        let mut w = Window::new();
        w.click(MENU_BUTTON);
        w.click(SECOND_ROW);
        w.click(CLOSE_MARK);
        assert!(!w.dash.settings_open);
        w.click(MENU_BUTTON);
        w.click(SECOND_ROW);
        w.click(setting(0));
        assert!(!w.dash.settings_open, "the browser takes over");
    }

    #[test]
    fn the_menu_ends_in_icon_buttons() {
        let mut w = Window::new();
        w.click(MENU_BUTTON);
        assert!(w.click(THEME_ICON).cycle_theme);
        assert!(w.click(UPDATE_ICON).check_update);
        assert!(w.dash.menu_open);
    }

    #[test]
    fn update_tooltip_says_how_the_check_went() {
        assert_eq!(update_tip(&UpdateState::Idle, Lang::En), "Update");
        assert_eq!(
            update_tip(&UpdateState::UpToDate, Lang::En),
            "Update · up to date"
        );
        assert_eq!(
            update_tip(&UpdateState::Failed, Lang::Pt),
            "Atualizar · sem conexão"
        );
    }
}

#[cfg(test)]
pub(crate) mod streamer_tests {
    use super::*;
    use crate::model::Group;
    use crate::streamer::Streamer;
    use serde_json::json;

    const SCREEN: Vec2 = vec2(1180.0, 780.0);
    /// Settings holds eight rows here (300 x 296 in the middle): the middle of row `i`.
    fn setting(i: u8) -> Pos2 {
        pos2(490.0, 271.0 + 34.0 * f32::from(i))
    }

    /// Parts of the invented identifiers below; none may be drawn or announced in streamer mode.
    pub(crate) const PARTS: [&str; 8] = [
        "4815", "unit", "example", "invalid", "192.0.2", "spaced", "files", "users",
    ];

    /// The invented identifier `unit-a` in the shapes it could take in text from outside.
    pub(crate) const SHAPES: [&str; 17] = [
        "unit-a",
        "Unit-A",
        "unit-a@example.invalid",
        "\"unit-a\"@example.invalid",
        "<unit-a@example.invalid>",
        "(unit-a@example.invalid)",
        "unit-a@[192.0.2.7]",
        r"C:\Users\unit-a\.claude",
        r"\\files\unit-a\home",
        "~/.claude-unit-a",
        "/home/unit-a/.claude",
        r"C:\Users\Unit A Spaced\.claude",
        "token for unit-a@example.invalid expired",
        // A number standing for someone, shaped like the app's own notes.
        "4815162342",
        "há 4815 1623 42",
        "serviço respondeu 4815162342",
        "sem login · há dhmin4815",
    ];

    /// Drawn texts that hold part of an invented identifier, or of `more`.
    pub(crate) fn found(texts: &[String], more: &[&str]) -> Vec<String> {
        let set: std::collections::BTreeSet<&String> = texts
            .iter()
            .filter(|t| {
                let t = t.to_lowercase();
                t.contains('@') || PARTS.iter().chain(more).any(|p| t.contains(p))
            })
            .collect();
        set.into_iter().cloned().collect()
    }

    fn leaks(texts: &[String]) -> Vec<String> {
        found(texts, &[])
    }

    fn windows(now: DateTime<Utc>) -> Vec<Window> {
        vec![
            Window::new("5 horas", 0.4)
                .resets(Some(now + chrono::Duration::minutes(120)))
                .length_mins(300),
            Window::new("Semanal", 0.7)
                .resets(Some(now + chrono::Duration::days(3)))
                .length_mins(10_080),
        ]
    }

    fn ok(key: &str, provider: Provider, name: Option<&str>) -> Account {
        Account {
            key: key.into(),
            provider,
            title: None,
            account: name.map(Into::into),
            reading: Reading::Ok(vec![Group {
                name: String::new(),
                windows: windows(Utc::now()),
                note: None,
                tip: None,
            }]),
            fetched_at: Some(Utc::now()),
            error: None,
            note: None,
        }
    }

    /// Accounts of every provider whose names, addresses and folders must never be drawn.
    fn accounts() -> Vec<Account> {
        let down = |key: &str, provider, name: Option<&str>, why: &str| Account {
            reading: Reading::Unavailable(why.into()),
            ..ok(key, provider, name)
        };
        let failed = |key: &str, provider, name: Option<&str>, why: &str| Account {
            error: Some(why.into()),
            fetched_at: Some(Utc::now() - chrono::Duration::minutes(200)),
            ..ok(key, provider, name)
        };
        vec![
            failed(
                "c1",
                Provider::Claude,
                Some("unit-a"),
                "token for unit-a@example.invalid expired",
            ),
            ok("c2", Provider::Claude, Some("unit-b")),
            down(
                "c3",
                Provider::Claude,
                Some("~/.claude-unit-c"),
                r"no login in C:\Users\unit-c\.claude-unit-c",
            ),
            down(
                "c4",
                Provider::Claude,
                Some("unit-d"),
                crate::providers::INACTIVE,
            ),
            Account {
                title: Some("Plus · unit-e@example.invalid".into()),
                ..ok("codex", Provider::Codex, Some("unit-e"))
            },
            ok("codex-2", Provider::Codex, Some("unit-f")),
            down(
                "agy",
                Provider::Antigravity,
                Some("unit-g"),
                "failed for unit-g@example.invalid",
            ),
            failed(
                "opencode",
                Provider::OpenCode,
                None,
                "key of unit-h@example.invalid refused",
            ),
        ]
    }

    /// The window as `main` runs it: the accounts go through streamer mode, and the pass that
    /// saw a click on its switch is not shown.
    struct Screen {
        ctx: egui::Context,
        dash: Dashboard,
        raw: Vec<Account>,
        prefs: Prefs,
        streamer: Streamer,
        lang: Lang,
        dark: bool,
        time: f64,
        /// Seconds between frames.
        step: f64,
        /// How far apart the pointer stops when it looks for tooltips.
        sweep: f32,
    }

    impl Screen {
        fn new(lang: Lang, streamer: bool) -> Self {
            Self::with(accounts(), lang, streamer)
        }

        fn with(raw: Vec<Account>, lang: Lang, streamer: bool) -> Self {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            ctx.enable_accesskit();
            ctx.all_styles_mut(|s| {
                s.interaction.tooltip_delay = 0.0;
                s.interaction.show_tooltips_only_when_still = false;
            });
            Self {
                ctx,
                dash: Dashboard::new(),
                raw,
                prefs: Prefs {
                    // The account without a subscription is turned back on, so it shows too.
                    shown: vec!["c4".into()],
                    streamer,
                    ..Prefs::default()
                },
                streamer: Streamer::default(),
                lang,
                dark: false,
                time: 0.0,
                step: 0.5,
                sweep: 6.0,
            }
        }

        /// One frame later: what the user asked for, and every text it drew or announced.
        fn frame(&mut self, events: Vec<egui::Event>) -> (Actions, Vec<String>) {
            self.time += self.step;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let pal = if self.dark {
                Palette::dark()
            } else {
                Palette::light()
            };
            let mut asked = Actions::default();
            let mut out = self.ctx.run_ui(input, |ui| {
                let full = ui.max_rect();
                let bar = Rect::from_min_size(full.min, vec2(full.width(), 38.0));
                let mut shown = self.raw.clone();
                self.streamer
                    .mask(&mut shown, self.prefs.streamer, self.lang);
                let f = Frame {
                    accounts: &shown,
                    busy: false,
                    now: Utc::now(),
                    lang: self.lang,
                    theme: ThemeMode::Light,
                    update: UpdateState::Idle,
                    prefs: &self.prefs,
                    autostart: Some(false),
                };
                let act = self
                    .dash
                    .title_buttons(ui, &pal, &f, bar, full.width() - 138.0);
                let body = Rect::from_min_max(pos2(full.left(), bar.bottom()), full.max);
                let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
                self.dash.show(&mut body_ui, &pal, f);
                if act.toggle_streamer {
                    self.prefs.streamer = !self.prefs.streamer;
                    ui.ctx().request_discard("streamer mode");
                }
                asked.toggle_streamer |= act.toggle_streamer;
            });
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                collect(&clipped.shape, &mut texts);
            }
            if let Some(update) = &out.platform_output.accesskit_update {
                for (_, node) in &update.nodes {
                    let said = [node.label(), node.value(), node.description()];
                    texts.extend(said.into_iter().flatten().map(str::to_string));
                }
            }
            (asked, texts)
        }

        fn click(&mut self, at: Pos2) -> (Actions, Vec<String>) {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let mut texts = self.frame(vec![egui::Event::PointerMoved(at)]).1;
            texts.extend(self.frame(vec![button(true)]).1);
            let (act, more) = self.frame(vec![button(false)]);
            texts.extend(more);
            texts.extend(self.frame(vec![]).1);
            (act, texts)
        }

        fn menu_button(&self) -> Pos2 {
            let at = self.dash.buttons_at.expect("laid out");
            pos2(at.x - BTN_R, at.y - BTN_GAP - BTN_R)
        }

        /// The middle of the menu's row `i`.
        fn menu_row(&self, i: u8) -> Pos2 {
            let c = self.menu_button();
            pos2(
                c.x + BTN_R - 190.0,
                c.y + BTN_R + 29.0 + 34.0 * f32::from(i),
            )
        }

        /// Everything shown: the cards, every tooltip on them, the menu with its provider list
        /// unfolded, and Settings.
        fn everything(&mut self) -> Vec<String> {
            let mut texts = Vec::new();
            for _ in 0..8 {
                texts.extend(self.frame(vec![]).1);
            }
            let cards: Vec<Rect> = self.dash.last.values().map(|(_, r, _)| *r).collect();
            assert!(!cards.is_empty(), "the cards are laid out");
            for r in cards {
                let mut y = r.top() + 2.0;
                while y < r.bottom() {
                    for x in [r.left() + 40.0, r.center().x, r.right() - 38.0] {
                        let at = pos2(x, y);
                        texts.extend(self.frame(vec![egui::Event::PointerMoved(at)]).1);
                        texts.extend(self.frame(vec![]).1);
                    }
                    y += self.sweep;
                }
            }
            texts.extend(self.click(self.menu_button()).1);
            texts.extend(self.click(self.menu_row(0)).1);
            for _ in 0..2 {
                texts.extend(self.frame(vec![]).1);
            }
            assert!(self.dash.providers_open);
            texts.extend(self.click(self.menu_button()).1);
            texts.extend(self.click(self.menu_button()).1);
            texts.extend(self.click(self.menu_row(1)).1);
            assert!(self.dash.settings_open);
            // An area is measured unseen the first time it shows.
            for _ in 0..2 {
                texts.extend(self.frame(vec![]).1);
            }
            texts
        }
    }

    /// Everything a window showing `raw` in streamer mode draws or announces.
    pub(crate) fn drawn(raw: Vec<Account>, lang: Lang, sweep: f32) -> Vec<String> {
        let mut w = Screen::with(raw, lang, true);
        w.sweep = sweep;
        w.everything()
    }

    fn collect(shape: &Shape, out: &mut Vec<String>) {
        match shape {
            Shape::Text(t) => out.push(t.galley.text().to_string()),
            Shape::Vec(all) => all.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    #[test]
    fn nothing_the_window_draws_names_an_account_in_streamer_mode() {
        for lang in [Lang::Pt, Lang::En] {
            for dark in [false, true] {
                let mut w = Screen::new(lang, true);
                w.dark = dark;
                let texts = w.everything();
                assert_eq!(leaks(&texts), Vec::<String>::new(), "{lang:?}");
                let label = lang.t("Conta", "Account").to_uppercase();
                for n in 1..=4 {
                    let shown = format!("{label} {n}");
                    assert!(texts.contains(&shown), "{shown} is drawn ({lang:?})");
                }
                // The switch is in Settings, named in the app's language.
                let name = lang.t("MODO STREAMER", "STREAMER MODE");
                assert!(texts.iter().any(|t| t == name), "{name}");
            }
        }
    }

    #[test]
    fn without_streamer_mode_the_same_window_shows_the_accounts() {
        // The check above would pass on a window that drew nothing: this one finds the names.
        let texts = Screen::new(Lang::En, false).everything();
        let found = leaks(&texts).join("\n").to_lowercase();
        for name in [
            "unit-a", "unit-b", "unit-d", "unit-e", "unit-f", "unit-g", "unit-h",
        ] {
            assert!(found.contains(name), "{name} not found");
        }
    }

    #[test]
    fn switching_on_hides_every_name_from_the_frame_of_the_click() {
        let mut w = Screen::new(Lang::Pt, false);
        for _ in 0..8 {
            w.frame(vec![]);
        }
        w.click(w.menu_button());
        w.click(w.menu_row(1));
        assert!(w.dash.settings_open);
        let at = setting(4);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        w.frame(vec![egui::Event::PointerMoved(at)]);
        let (_, before) = w.frame(vec![button(true)]);
        assert!(!leaks(&before).is_empty(), "names show while it is off");
        let (act, texts) = w.frame(vec![button(false)]);
        assert!(act.toggle_streamer);
        assert!(w.prefs.streamer);
        assert_eq!(leaks(&texts), Vec::<String>::new());
        for _ in 0..4 {
            assert_eq!(leaks(&w.frame(vec![]).1), Vec::<String>::new());
        }
        // Back off: the real names return.
        let (act, _) = w.click(at);
        assert!(act.toggle_streamer && !w.prefs.streamer);
        assert!(!leaks(&w.frame(vec![]).1).is_empty());
    }

    #[test]
    fn a_card_leaving_as_the_mode_turns_on_does_not_show_its_old_name() {
        let mut w = Screen::new(Lang::En, false);
        for _ in 0..8 {
            w.frame(vec![]);
        }
        // The second Codex account goes away and its card starts to fade out where it was.
        w.step = 0.05;
        w.raw.retain(|a| a.key != "codex-2");
        let (_, texts) = w.frame(vec![]);
        assert_eq!(w.dash.leaving.len(), 1, "the card fades out");
        assert!(texts.iter().any(|t| t.contains("unit-f")));
        // The mode turns on halfway: the card goes at once instead of fading under its name.
        w.prefs.streamer = true;
        let (_, texts) = w.frame(vec![]);
        assert!(w.dash.leaving.is_empty());
        assert_eq!(leaks(&texts), Vec::<String>::new());
        // A card that leaves once the mode is on fades out under its new name.
        w.step = 0.5;
        w.frame(vec![]);
        w.step = 0.05;
        w.raw.retain(|a| a.key != "agy");
        let (_, texts) = w.frame(vec![]);
        assert_eq!(w.dash.leaving.len(), 1, "the card fades out");
        assert_eq!(leaks(&texts), Vec::<String>::new());
    }

    #[test]
    fn the_menu_is_gone_when_settings_switches_the_mode_on_at_once() {
        let mut w = Screen::new(Lang::En, false);
        for _ in 0..8 {
            w.frame(vec![]);
        }
        // Settings shown once and closed (an area is measured unseen the first time).
        w.click(w.menu_button());
        w.click(w.menu_row(1));
        assert!(w.dash.settings_open);
        w.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        for _ in 0..2 {
            w.frame(vec![]);
        }
        // The menu open with its account list unfolded, then Settings, then the switch, fast.
        w.click(w.menu_button());
        w.click(w.menu_row(0));
        for _ in 0..2 {
            w.frame(vec![]);
        }
        assert!(w.dash.providers_open);
        w.step = 0.02;
        let rows = switches(&w.raw, &w.prefs, Utc::now()).len() as u8;
        w.click(w.menu_row(1 + rows));
        assert!(w.dash.settings_open);
        let at = setting(4);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        w.frame(vec![egui::Event::PointerMoved(at)]);
        w.frame(vec![button(true)]);
        let (act, texts) = w.frame(vec![button(false)]);
        assert!(act.toggle_streamer && w.prefs.streamer);
        assert_eq!(leaks(&texts), Vec::<String>::new());
    }

    /// An Antigravity account named `name` whose reading, through the real parser, has the
    /// Gemini group and a second group labelled `label`.
    fn agy(name: Option<&str>, label: &str) -> Account {
        let v = json!({"command": {"data": {"groups": [
            {"name": "Gemini Models", "buckets": [
                {"window": "5h", "remaining_fraction": 0.5},
                {"window": "weekly", "remaining_fraction": 0.7},
            ]},
            {"name": label, "buckets": [{"window": "weekly", "remaining_fraction": 0.4}]},
        ]}}});
        let groups = crate::providers::antigravity::parse(&v);
        assert_eq!(groups.len(), 2);
        Account {
            reading: Reading::Ok(groups),
            ..ok("agy", Provider::Antigravity, name)
        }
    }

    /// The Antigravity card of an account named `name` with a second group labelled `label`,
    /// drawn in English in streamer mode, shows no part of the label, and the two groups are
    /// still told apart.
    fn outside_group_label(name: Option<&str>, label: &str, parts: &[&str]) {
        let texts = drawn(vec![agy(name, label)], Lang::En, 6.0);
        assert_eq!(found(&texts, parts), Vec::<String>::new(), "{label}");
        assert!(texts.contains(&"GEMINI".to_string()), "{label}");
        assert!(texts.contains(&"GROUP 1".to_string()), "{label}");
    }

    #[test]
    fn a_drive_path_with_spaces_as_a_group_label_is_not_drawn() {
        outside_group_label(
            None,
            r"C:\Users\Unit Hidden Blue\.test",
            &["hidden", "blue", ".test"],
        );
    }

    #[test]
    fn a_home_folder_with_spaces_as_a_group_label_is_not_drawn() {
        outside_group_label(None, "~/.test-Unit Canary", &["canary", ".test"]);
    }

    #[test]
    fn a_drive_path_beside_a_one_letter_account_is_not_drawn() {
        outside_group_label(Some("c"), r"C:\Users\Canary\.test", &["canary", ".test"]);
    }

    #[test]
    fn an_address_at_a_bracketed_ip_as_a_group_label_is_not_drawn() {
        outside_group_label(None, "blue@[192.0.2.1]", &["blue"]);
    }

    #[test]
    fn an_account_named_like_a_caption_leaves_the_captions_alone() {
        for (lang, weekly, hours) in [
            (Lang::En, "Weekly", "5 hours"),
            (Lang::Pt, "Semanal", "5 horas"),
        ] {
            let raw = vec![
                agy(Some("semanal"), "Gemini 4 Argon"),
                ok("c1", Provider::Claude, Some("Semanal")),
                ok("c2", Provider::Claude, Some("5 horas")),
                ok("c3", Provider::Claude, Some("Gemini")),
                ok("codex", Provider::Codex, Some("weekly")),
            ];
            let texts = drawn(raw, lang, 12.0);
            let count = |s: &str| texts.iter().filter(|t| *t == s).count();
            // Every card draws its own captions, frame after frame.
            assert!(count(weekly) >= 4 && count(hours) >= 3, "{lang:?}");
            for group in ["GEMINI", "GEMINI 4 ARGON"] {
                assert!(count(group) > 0, "{group}");
            }
            // The account names themselves are numbered.
            let label = lang.t("CONTA", "ACCOUNT");
            assert!(count(&format!("{label} 3")) > 0, "{lang:?}");
        }
    }

    /// Every outside text field of `a` set to one shape of the invented identifier each.
    fn fill(a: &mut Account, pick: &mut impl FnMut() -> &'static str) {
        a.account = Some(pick().to_string());
        a.title = Some(pick().to_string());
        a.error = Some(pick().to_string());
        a.note = Some(pick().to_string());
        if let Reading::Ok(groups) = &mut a.reading {
            for g in groups.iter_mut() {
                g.name = pick().to_string();
                g.note = Some(pick().to_string());
                g.tip = Some(pick().to_string());
                for w in &mut g.windows {
                    w.label = pick().to_string();
                }
            }
        }
    }

    /// What a stored reading gives back: its groups and its account.
    pub(crate) type Restore<'a> =
        dyn Fn(&[Group], Option<&str>) -> (Vec<Group>, Option<String>) + 'a;

    /// For each round, every provider with one account whose every outside field holds a shape
    /// of the identifier (each field meets every shape over the rounds), and one that cannot be
    /// read for a reason that is one more shape. `restore` stands for the stored reading.
    pub(crate) fn rounds(restore: &Restore<'_>) -> Vec<Vec<Account>> {
        let providers = [
            Provider::Antigravity,
            Provider::Claude,
            Provider::Codex,
            Provider::Cursor,
            Provider::OpenCode,
        ];
        (0..SHAPES.len())
            .map(|round| {
                let mut next = round;
                let mut pick = || {
                    next += 1;
                    SHAPES[next % SHAPES.len()]
                };
                let mut out = Vec::new();
                for (i, p) in providers.into_iter().enumerate() {
                    let mut a = ok(&format!("k{i}"), p, None);
                    a.reading = Reading::Ok(vec![
                        Group {
                            name: String::new(),
                            windows: windows(Utc::now()),
                            note: None,
                            tip: None,
                        },
                        Group {
                            name: String::new(),
                            windows: windows(Utc::now()),
                            note: None,
                            tip: None,
                        },
                    ]);
                    fill(&mut a, &mut pick);
                    a.fetched_at = Some(Utc::now() - chrono::Duration::minutes(200));
                    if let Reading::Ok(groups) = &a.reading {
                        let (groups, who) = restore(groups, a.account.as_deref());
                        a.reading = Reading::Ok(groups);
                        a.account = who;
                    }
                    let down = Account {
                        key: format!("d{i}"),
                        account: Some(pick().to_string()),
                        reading: Reading::Unavailable(pick().to_string()),
                        ..ok("", p, None)
                    };
                    out.extend([a, down]);
                }
                out
            })
            .collect()
    }

    #[test]
    fn no_part_of_an_identifier_in_any_shape_or_field_is_drawn() {
        let fresh = |g: &[Group], who: Option<&str>| (g.to_vec(), who.map(str::to_string));
        for raw in rounds(&fresh) {
            for lang in [Lang::Pt, Lang::En] {
                let texts = drawn(raw.clone(), lang, 11.0);
                assert_eq!(leaks(&texts), Vec::<String>::new(), "{lang:?}");
            }
        }
    }
}
