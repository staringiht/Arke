//! The welcome page: on the very first run it is the first tab, with what most people want
//! already picked and listed as a summary, and one "Get started" that applies it all; the tab
//! then turns into Home in place.
//!
//! The choices are the ones the setup guide used to ask for in four steps, now four sections
//! that "Customize" unfolds on the same page (a summary cell unfolds them at its section):
//!
//! 1. Where you're coming from: File Explorer (picked on a first run), Total/Double Commander,
//!    Directory Opus/XYplorer, Finder, or Arke as it is; each a preset of existing settings
//!    (`onboarding.rs`).
//! 2. The look: theme, background material, list density and where the tabs go, which change as
//!    they are picked, as in Settings.
//! 3. Open folders in Arke: nothing (picked), folders from other apps, or Win+E as well, with
//!    keeping Arke running, the Start menu shortcut and starting with Windows. Nothing outside
//!    Arke is ticked unless the user ticks it.
//! 4. Folders pinned to File Explorer's Quick access that aren't favorites yet, read in the
//!    background when the page opens, all ticked.
//!
//! Every choice is a value Settings has. Only the look applies as it is picked; the preset, the
//! folder handling and the pins wait for Get started, which writes them in one go through the
//! same settings as Settings › Integration (the registry, the Start menu and the Startup folder
//! follow those settings, `follow_settings.rs`). Below the button the page says what Get started
//! will change.
//!
//! The page opens by itself only on a first run (no settings file); someone who updates doesn't
//! get it, What's new mentions it once instead. It opens again in a tab of its own from
//! Settings › About, the command palette and that What's new entry; there Get started (or Esc,
//! or Back) closes the tab and goes back to the one it was opened from.
//!
//! From the keyboard: the keyboard is on Get started when the page opens, so Enter takes the
//! recommended values; Tab and Shift+Tab go down and up the page's controls in the order they
//! are drawn, Esc leaves without changing anything, and F6 still goes round the window's areas.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Global, ScrollHandle, Subscription, WeakEntity, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::pages::Owner;
use super::settings_panel::{self as panel, OnPick, TileLook};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop as _;
use crate::onboarding::{self, Connect, Item, Source, Takeover};
use crate::settings::{
    DarkShade, Density, Material, Settings, SettingsStore, TabLayout, ThemeMode,
};
use crate::shell::{Place, Shell};
use crate::theme;

/// Quick access pins, read when the page opens.
#[derive(Clone, Debug)]
enum Pins {
    Reading,
    Failed,
    /// The pinned folders that aren't favorites yet, and whether each is ticked.
    Read(Vec<(PathBuf, bool)>),
}

/// Tile groups, one tab stop each.
#[derive(Clone, Copy)]
enum Group {
    Source,
    Theme,
    Material,
    Density,
    Tabs,
    Takeover,
}

const GROUPS: usize = 6;

/// The sections "Customize" unfolds, in the order of the summary's cells.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Source,
    Look,
    Connect,
    Pins,
}

impl Section {
    const ALL: [Self; 4] = [Self::Source, Self::Look, Self::Connect, Self::Pins];

    /// Its place among the page's blocks (the heading, the summary and the buttons come first),
    /// for scrolling to it.
    const fn block(self) -> usize {
        match self {
            Self::Source => 3,
            Self::Look => 4,
            Self::Connect => 5,
            Self::Pins => 6,
        }
    }
}

/// The source tiles: the four programs, then Arke as it is (no preset).
const SOURCES: [Option<Source>; 5] = [
    Some(Source::Explorer),
    Some(Source::Commander),
    Some(Source::Opus),
    Some(Source::Finder),
    None,
];

/// The page's state: what is picked, held until Get started.
pub(crate) struct WelcomePage {
    /// The preset Get started applies; `None`: Arke's settings stay as they are.
    source: Option<Source>,
    /// The tab position was picked here: it is set already, and the preset leaves it alone.
    tabs_picked: bool,
    /// The folder handling; `None` until changed (the settings' values).
    connect: Option<Connect>,
    pins: Pins,
    /// The four sections are unfolded.
    customize: bool,
    /// Get started's focus: the keyboard starts there.
    start: FocusHandle,
    /// One per tile group ([`Group`]).
    groups: Vec<FocusHandle>,
    scroll: ScrollHandle,
    /// The sidebar's places, for telling which pins are favorites already.
    places: Arc<[Place]>,
    _redraw: Vec<Subscription>,
}

/// What the page asks of the window.
pub(crate) enum WelcomeEvent {
    /// Get started: the choices are written; the page goes.
    Started,
    /// Esc: the page goes without changing anything.
    Close,
}

impl EventEmitter<WelcomeEvent> for WelcomePage {}

impl Focusable for WelcomePage {
    /// Get started, the page's first control: where the keyboard goes when the page shows.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.start.clone()
    }
}

/// The settings as they are now.
fn current(cx: &App) -> Option<&Settings> {
    SettingsStore::try_global(cx).map(|store| &store.read(cx).settings)
}

fn set(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
}

/// Whether the Start menu row is offered: not when the installer made its own shortcut.
fn offers_start_menu() -> bool {
    !crate::update::installed_by_setup()
}

/// The page was left without Get started: it isn't offered again, and nothing else changes.
fn mark_done(cx: &mut App) {
    set(cx, |s| {
        s.onboarding_done = true;
        s.start_menu_offered = true;
    });
}

impl WelcomePage {
    /// No preset is picked, on the first run too: Get started keeps Arke's settings as they are,
    /// and someone used to another program picks it under Customize.
    fn new(shell: Arc<dyn Shell>, places: Arc<[Place]>, cx: &mut Context<Self>) -> Self {
        Self::read_pins(shell, Arc::clone(&places), cx);
        Self {
            source: None,
            tabs_picked: false,
            connect: None,
            pins: Pins::Reading,
            customize: false,
            start: cx.focus_handle(),
            groups: (0..GROUPS)
                .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                .collect(),
            scroll: ScrollHandle::new(),
            places,
            _redraw: crate::redraw::follow(crate::redraw::Stores::SETTINGS, cx),
        }
    }

    /// Reads Quick access in the background, keeping the folders that aren't favorites yet, all
    /// ticked.
    fn read_pins(shell: Arc<dyn Shell>, places: Arc<[Place]>, cx: &mut Context<Self>) {
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("welcome-pins", move || {
            let _ = tx.send(shell.quick_access_pinned());
        });
        cx.spawn(async move |this, cx| {
            let pinned = rx.recv_async().await.ok().flatten();
            let _ = this.update(cx, |page, cx| {
                page.pins = match pinned {
                    None => Pins::Failed,
                    Some(pinned) => {
                        let default = Settings::default();
                        let settings = current(cx).unwrap_or(&default);
                        Pins::Read(
                            pinned
                                .into_iter()
                                .filter(|p| !crate::quick_access::is_favorite(settings, p, &places))
                                .map(|p| (p, true))
                                .collect(),
                        )
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// The preset's settings Get started sets: all of them, but the tab position once it was
    /// picked here.
    fn preset_items(&self) -> Vec<Item> {
        let Some(source) = self.source else {
            return Vec::new();
        };
        source
            .items()
            .iter()
            .copied()
            .filter(|item| !(self.tabs_picked && matches!(item, Item::Tabs(_))))
            .collect()
    }

    /// What Get started's preset changes: the items `s` doesn't have yet.
    fn preset_changes(&self, s: &Settings) -> Vec<Item> {
        self.preset_items()
            .into_iter()
            .filter(|item| !item.is_set(s))
            .collect()
    }

    /// The tab position after Get started: as picked here, else the preset's, else as it is.
    fn tabs_after(&self, s: &Settings) -> TabLayout {
        self.preset_items()
            .into_iter()
            .find_map(|item| match item {
                Item::Tabs(layout) => Some(layout),
                _ => None,
            })
            .unwrap_or(s.tab_layout)
    }

    /// The folder handling as it stands.
    fn connect_now(&self, s: &Settings) -> Connect {
        self.connect
            .unwrap_or_else(|| Connect::from_settings(s, offers_start_menu()))
    }

    fn change_connect(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Connect)) {
        let mut connect = match current(cx) {
            Some(s) => self.connect_now(s),
            None => self.connect_now(&Settings::default()),
        };
        f(&mut connect);
        self.connect = Some(connect);
        cx.notify();
    }

    /// The pins Get started adds to the favorites.
    fn ticked_pins(&self) -> Vec<PathBuf> {
        match &self.pins {
            Pins::Read(list) => list
                .iter()
                .filter(|(_, on)| *on)
                .map(|(path, _)| path.clone())
                .collect(),
            Pins::Reading | Pins::Failed => Vec::new(),
        }
    }

    /// Get started: writes the preset, the folder handling and the pins in one go, as the
    /// switches in Settings would, and lets the workspace close the page.
    fn start(&mut self, cx: &mut Context<Self>) {
        let items = self.preset_items();
        let connect = match current(cx) {
            Some(s) => self.connect_now(s),
            None => self.connect_now(&Settings::default()),
        };
        let pins = self.ticked_pins();
        let places = Arc::clone(&self.places);
        set(cx, move |s| {
            for item in &items {
                item.apply(s);
            }
            connect.apply(s);
            for path in &pins {
                s.pin(path, &places);
            }
            s.onboarding_done = true;
            // As "Not now" on the old first-run card: the shortcut was offered.
            s.start_menu_offered = true;
        });
        cx.emit(WelcomeEvent::Started);
    }

    /// A summary cell was clicked: the sections unfold, scrolled to its own.
    fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.customize = true;
        self.scroll.scroll_to_top_of_item(section.block());
        cx.notify();
    }

    /// Focus and keyboard state of a tile group.
    fn held(&self, group: Group, window: &Window) -> (FocusHandle, panel::Held) {
        let focus = self.groups[group as usize].clone();
        let focused = focus.is_focused(window);
        let keys = focused && window.last_input_was_keyboard();
        (focus, (focused, keys))
    }

    /// What Get started will change, one line each; empty when nothing.
    fn will(&self, s: &Settings) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(source) = self.source {
            let count = self.preset_changes(s).len();
            if count > 0 {
                lines
                    .push(tn!("welcome.will_preset", count, program = source.label()).into_owned());
            }
        }
        let connect = self.connect_now(s);
        let setting = |name: Cow<'static, str>, value: Cow<'static, str>| {
            t!("welcome.will_setting", name = name, value = value).into_owned()
        };
        if connect.takeover != Takeover::of(s) {
            lines.push(setting(
                t!("settings.takeover"),
                takeover_title(connect.takeover),
            ));
        }
        if connect.background() != s.keep_running {
            lines.push(setting(
                t!("settings.keep_running"),
                on_off(connect.background()),
            ));
        }
        if let Some(on) = connect.start_menu
            && on != s.start_menu
        {
            lines.push(setting(
                t!(super::settings_panel::START_MENU_TITLE),
                on_off(on),
            ));
        }
        if connect.autostart != s.autostart {
            lines.push(setting(
                t!(super::settings_panel::AUTOSTART_TITLE),
                on_off(connect.autostart),
            ));
        }
        let pins = match &self.pins {
            Pins::Read(list) => list.iter().filter(|(_, on)| *on).count(),
            Pins::Reading | Pins::Failed => 0,
        };
        if pins > 0 {
            lines.push(tn!("welcome.will_pins", pins).into_owned());
        }
        lines
    }
}

fn on_off(on: bool) -> Cow<'static, str> {
    if on {
        t!("onboarding.on")
    } else {
        t!("onboarding.off")
    }
}

fn takeover_title(takeover: Takeover) -> Cow<'static, str> {
    match takeover {
        Takeover::Off => t!(crate::onboarding::KEEP_TITLE),
        Takeover::Folders => t!("settings.takeover"),
        Takeover::FoldersAndWinE => t!("onboarding.takeover_all"),
    }
}

fn takeover_desc(takeover: Takeover) -> Cow<'static, str> {
    match takeover {
        Takeover::Off => t!("onboarding.takeover_off_desc"),
        Takeover::Folders => t!("onboarding.takeover_folders_desc"),
        Takeover::FoldersAndWinE => t!("onboarding.takeover_all_desc"),
    }
}

fn theme_name(s: &Settings) -> Cow<'static, str> {
    match s.theme {
        ThemeMode::System => t!("settings.theme_system"),
        ThemeMode::Light => t!("settings.theme_light"),
        ThemeMode::Dark if s.dark_shade == DarkShade::Gray => t!("settings.theme_gray"),
        ThemeMode::Dark => t!("settings.theme_dark"),
    }
}

fn density_name(density: Density) -> Cow<'static, str> {
    match density {
        Density::Compact => t!("density.compact"),
        Density::Standard => t!("density.standard"),
        Density::Comfortable => t!("density.comfortable"),
    }
}

fn tabs_name(layout: TabLayout) -> Cow<'static, str> {
    match layout {
        TabLayout::Vertical => t!("settings.tabs_side"),
        TabLayout::Horizontal => t!("settings.tabs_top"),
    }
}

/// The source tile's name: the program, or Arke as it is.
fn source_name(source: Option<Source>) -> Cow<'static, str> {
    source.map_or_else(|| t!("welcome.source_arke"), Source::label)
}

// --- The page ---

impl Render for WelcomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        // Tab brings the control it moves to into view in this page's scroll.
        crate::keynav::set_view(Some(self.scroll.clone()));
        let mut blocks = Vec::new();
        if let Some(s) = current(cx) {
            blocks.push(heading());
            blocks.push(self.summary(s, cx));
            blocks.push(self.actions(s, cx));
            if self.customize {
                blocks.push(self.source_section(s, window, cx));
                blocks.push(self.look_section(s, window, cx));
                blocks.push(self.connect_section(s, window, cx));
                blocks.push(self.pins_section(cx));
                blocks.push(
                    div()
                        .pt(theme::s_4())
                        .flex()
                        .child(start_button("welcome-start-bottom", None, cx))
                        .into_any_element(),
                );
            }
        }
        div()
            .id("welcome-page")
            .debug_selector(|| "welcome-page".to_owned())
            .key_context("WelcomePage")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_key_down(cx.listener(|_, e: &gpui::KeyDownEvent, window, cx| {
                let m = &e.keystroke.modifiers;
                match e.keystroke.key.as_str() {
                    "escape" if !m.modified() => {
                        cx.stop_propagation();
                        cx.emit(WelcomeEvent::Close);
                    }
                    // Tab and Shift+Tab: from control to control, top to bottom, as in Settings.
                    "tab" if !(m.control || m.alt || m.platform) => {
                        if m.shift {
                            crate::keynav::prev(window, cx);
                        } else {
                            crate::keynav::next(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .px(theme::s_32())
            .pt(theme::s_24())
            .pb(theme::s_32())
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::s_16())
            .children(
                blocks
                    .into_iter()
                    .map(|block| div().w_full().max_w(px(760.)).child(block)),
            )
    }
}

/// The page's title and its line.
fn heading() -> AnyElement {
    let title = t!("onboarding.welcome").into_owned();
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .child(
            // A heading screen readers can jump to, as Settings' and What's new's titles are.
            div()
                .id("welcome-title")
                .a11y(gpui::Role::Heading, title.clone())
                .aria_level(1)
                .map(theme::type_page_title)
                .child(title),
        )
        .child(
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(t!("welcome.lead").into_owned()),
        )
        .into_any_element()
}

/// Get started: a large accent button. `focus`: the page's first control, where the keyboard
/// starts (the one at the top).
fn start_button(
    id: &'static str,
    focus: Option<&FocusHandle>,
    cx: &Context<WelcomePage>,
) -> AnyElement {
    use crate::components::{Button, ButtonSize, ButtonVariant};
    let button = Button::new(id, t!("welcome.start").into_owned())
        .variant(ButtonVariant::Primary)
        .size(ButtonSize::Regular)
        .key_stop();
    let button = match focus {
        Some(focus) => button.track_focus(focus),
        None => button,
    };
    button
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start(cx)))
        .into_any_element()
}

impl WelcomePage {
    /// The four choices as they stand, each a cell that unfolds its section.
    fn summary(&self, s: &Settings, cx: &Context<Self>) -> AnyElement {
        let source = match self.source {
            Some(source) => {
                let count = self.preset_changes(s).len();
                let sub = if count == 0 {
                    t!("onboarding.no_changes").into_owned()
                } else {
                    tn!("welcome.source_sub", count).into_owned()
                };
                (source.label().into_owned(), sub)
            }
            None => (
                t!("welcome.source_arke").into_owned(),
                t!("welcome.source_keep").into_owned(),
            ),
        };
        let look = (
            format!(
                "{} \u{b7} {} \u{b7} {}: {}",
                theme_name(s),
                density_name(s.density),
                t!("settings.tabs"),
                tabs_name(self.tabs_after(s))
            ),
            t!("onboarding.look_desc").into_owned(),
        );
        let takeover = self.connect_now(s).takeover;
        let connect = (
            takeover_title(takeover).into_owned(),
            takeover_desc(takeover).into_owned(),
        );
        let pins = match &self.pins {
            Pins::Reading => (
                t!(onboarding::PINS_READING).into_owned(),
                t!(onboarding::PINS_DESC).into_owned(),
            ),
            Pins::Failed => (
                t!("welcome.pins_nothing").into_owned(),
                t!(onboarding::PINS_FAILED).into_owned(),
            ),
            Pins::Read(list) => {
                let names: Vec<String> = list
                    .iter()
                    .filter(|(_, on)| *on)
                    .map(|(path, _)| folder_name(path))
                    .collect();
                if names.is_empty() {
                    (
                        t!("welcome.pins_nothing").into_owned(),
                        t!(onboarding::PINS_DESC).into_owned(),
                    )
                } else {
                    (
                        tn!("welcome.pins_value", names.len()).into_owned(),
                        t!(onboarding::PINS_SUB, names = names.join(", ")).into_owned(),
                    )
                }
            }
        };
        let titles = [
            t!("welcome.sum_source"),
            t!("welcome.sum_look"),
            t!("welcome.sum_connect"),
            t!(onboarding::SUM_PINS),
        ];
        let cells = Section::ALL
            .into_iter()
            .zip(titles)
            .zip([source, look, connect, pins])
            .enumerate()
            .map(|(ix, ((section, title), (value, sub)))| {
                summary_cell(ix, section, (title, value, sub), cx)
            });
        div()
            .flex()
            .flex_wrap()
            .gap(theme::s_8())
            .children(cells)
            .into_any_element()
    }

    /// Get started and Customize, and what Get started will change.
    fn actions(&self, s: &Settings, cx: &Context<Self>) -> AnyElement {
        use crate::components::{Button, ButtonSize, ButtonVariant};
        let customize = Button::new("welcome-customize", t!("welcome.customize").into_owned())
            .variant(ButtonVariant::Standard)
            .size(ButtonSize::Regular)
            .key_stop()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.customize = !this.customize;
                cx.notify();
            }))
            .into_div()
            .aria_expanded(self.customize);
        let lines = self.will(s);
        let will = div()
            .id("welcome-will")
            .debug_selector(|| "welcome-will".to_owned())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .text_size(theme::fs_12())
            .text_color(theme::text_muted());
        let will = if lines.is_empty() {
            will.child(t!("welcome.will_nothing").into_owned())
        } else {
            will.child(t!("welcome.will_title").into_owned())
                .children(lines.into_iter().map(|line| {
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_8())
                        .pl(theme::s_4())
                        .child(
                            div()
                                .mt(theme::s_6())
                                .size(px(4.))
                                .flex_none()
                                .rounded(theme::R_FULL)
                                .bg(theme::text_muted()),
                        )
                        .child(div().flex_1().min_w_0().child(line))
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme::s_8())
                    .child(start_button("welcome-start", Some(&self.start), cx))
                    .child(customize),
            )
            .child(will)
            .into_any_element()
    }

    /// The tiles of the program someone comes from, and what its preset changes.
    fn source_section(&self, s: &Settings, window: &Window, cx: &Context<Self>) -> AnyElement {
        let picked = self.source;
        let (focus, (focused, keys)) = self.held(Group::Source, window);
        let page = cx.weak_entity();
        let on_pick = picks(&page, &SOURCES, |p, source| p.source = source);
        let tiles = SOURCES
            .iter()
            .enumerate()
            .map(|(ix, &source)| {
                let selected = picked == source;
                let preview = match source {
                    Some(source) => source_preview(source, SOURCE_TILE),
                    None => tabs_preview(TabLayout::Vertical, SOURCE_TILE),
                };
                panel::tile_with(
                    ("welcome-source", ix),
                    source_name(source).into_owned(),
                    selected,
                    SOURCE_TILE,
                    preview.into_any_element(),
                    (focused && selected, keys && selected),
                    Rc::clone(&on_pick[ix]),
                )
            })
            .collect();
        let at = SOURCES.iter().position(|s| *s == picked);
        let group = panel::radio_group_with(
            "welcome-sources",
            t!("onboarding.source_title"),
            &focus,
            on_pick,
            at,
            tiles,
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(group)
            .child(self.changes(s));
        section_frame(
            Section::Source,
            (t!("onboarding.source_title"), t!("onboarding.source_desc")),
            body,
        )
    }

    /// What the picked preset will change, before Get started applies it.
    fn changes(&self, s: &Settings) -> AnyElement {
        let note = |text: Cow<'static, str>| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(text.into_owned())
                .into_any_element()
        };
        if self.source.is_none() {
            return note(t!("welcome.source_keep"));
        }
        let items = self.preset_changes(s);
        if items.is_empty() {
            return note(t!("onboarding.no_changes"));
        }
        div()
            .id("welcome-changes")
            .debug_selector(|| "welcome-changes".to_owned())
            .p(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .rounded(theme::r_8())
            .bg(theme::wash())
            .text_size(theme::fs_12())
            .child(
                div()
                    .font_weight(theme::FW_STRONG)
                    .child(t!("onboarding.changes").into_owned()),
            )
            .children(items.into_iter().map(|item| {
                div()
                    .flex()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(theme::text_muted())
                            .child(item.name().into_owned()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(theme::scaled_px(180.))
                            .text_right()
                            .child(item.value().into_owned()),
                    )
            }))
            .into_any_element()
    }

    /// Theme, material, density and tab position: each applies as it is picked.
    fn look_section(&self, s: &Settings, window: &Window, cx: &Context<Self>) -> AnyElement {
        let (theme_focus, theme_held) = self.held(Group::Theme, window);
        let mut body = div().flex().flex_col().gap(theme::s_16()).child(labelled(
            t!("settings.theme"),
            panel::theme_tiles(s, &theme_focus, theme_held, THEME_TILE),
        ));
        if theme::mica_available() {
            let options = [
                Material::Mica,
                Material::MicaAlt,
                Material::Acrylic,
                Material::Solid,
            ];
            let labels = [
                t!("material.mica"),
                t!("material.mica_alt"),
                t!("material.acrylic"),
                t!("material.solid"),
            ];
            body = body.child(labelled(
                t!("settings.material"),
                self.tiles(
                    ("welcome-material", Group::Material, t!("settings.material")),
                    (&options[..], &labels[..]),
                    s.material,
                    live(&options, |m, s| s.material = m),
                    material_preview,
                    window,
                ),
            ));
        }
        let options = [Density::Compact, Density::Standard, Density::Comfortable];
        let labels = [
            t!("density.compact"),
            t!("density.standard"),
            t!("density.comfortable"),
        ];
        body = body.child(labelled(
            t!("settings.list_density"),
            self.tiles(
                (
                    "welcome-density",
                    Group::Density,
                    t!("settings.list_density"),
                ),
                (&options[..], &labels[..]),
                s.density,
                live(&options, |d, s| s.density = d),
                density_preview,
                window,
            ),
        ));
        let options = [TabLayout::Vertical, TabLayout::Horizontal];
        let labels = [t!("settings.tabs_side"), t!("settings.tabs_top")];
        // Picked here, it applies at once like the rest of the look, and the preset's own tab
        // position (File Explorer's tabs on top) gives way to it.
        let page = cx.weak_entity();
        let on_pick: Vec<OnPick> = options
            .iter()
            .map(|&layout| -> OnPick {
                let page = page.clone();
                Rc::new(move |cx: &mut App| {
                    set(cx, |s| s.tab_layout = layout);
                    let _ = page.update(cx, |p, cx| {
                        p.tabs_picked = true;
                        cx.notify();
                    });
                })
            })
            .collect();
        body = body.child(labelled(
            t!("settings.tabs"),
            self.tiles(
                ("welcome-tabs", Group::Tabs, t!("settings.tabs")),
                (&options[..], &labels[..]),
                self.tabs_after(s),
                on_pick,
                tabs_preview,
                window,
            ),
        ));
        section_frame(
            Section::Look,
            (t!("onboarding.look_title"), t!("onboarding.look_desc")),
            body,
        )
    }

    /// A row of small tiles, one radio group.
    fn tiles<T: Copy + PartialEq + 'static>(
        &self,
        (id, group, label): (&'static str, Group, Cow<'static, str>),
        (options, labels): (&[T], &[Cow<'static, str>]),
        current: T,
        on_pick: Vec<OnPick>,
        preview: fn(T, (f32, f32)) -> gpui::Div,
        window: &Window,
    ) -> AnyElement {
        let (focus, (focused, keys)) = self.held(group, window);
        let tiles = options
            .iter()
            .zip(labels)
            .enumerate()
            .map(|(ix, (&value, label))| {
                let selected = value == current;
                panel::tile_with(
                    (id, ix),
                    label.to_string(),
                    selected,
                    SMALL_TILE,
                    preview(value, SMALL_TILE).into_any_element(),
                    (focused && selected, keys && selected),
                    Rc::clone(&on_pick[ix]),
                )
            })
            .collect();
        let at = options.iter().position(|v| *v == current);
        panel::radio_group_with(id, label, &focus, on_pick, at, tiles).into_any_element()
    }

    /// Open folders in Arke, and keeping Arke running, the Start menu and starting with Windows.
    fn connect_section(&self, s: &Settings, window: &Window, cx: &Context<Self>) -> AnyElement {
        let connect = self.connect_now(s);
        let (focus, (focused, keys)) = self.held(Group::Takeover, window);
        let page = cx.weak_entity();
        let options = Takeover::OFFERED;
        let on_pick: Vec<OnPick> = options
            .iter()
            .map(|&takeover| -> OnPick {
                let page = page.clone();
                Rc::new(move |cx: &mut App| {
                    let _ = page.update(cx, |p, cx| {
                        p.change_connect(cx, |c| c.takeover = takeover);
                    });
                })
            })
            .collect();
        let rows = options
            .iter()
            .enumerate()
            .map(|(ix, &takeover)| {
                let selected = connect.takeover == takeover;
                option_row(
                    ix,
                    takeover,
                    selected,
                    (focused && selected, keys && selected),
                    Rc::clone(&on_pick[ix]),
                )
            })
            .collect();
        let at = options.iter().position(|t| *t == connect.takeover);
        let group = panel::radio_group_with(
            "welcome-takeover",
            t!("onboarding.connect_title"),
            &focus,
            on_pick,
            at,
            rows,
        );
        let note = if connect.takeover.needs_background() {
            t!("onboarding.registry_note")
        } else {
            t!("onboarding.registry_none")
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(group)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(
                        svg()
                            .path(Icon::Info.path())
                            .flex_none()
                            .mt(theme::s_2())
                            .size(theme::icon_sm())
                            .text_color(theme::text_muted()),
                    )
                    .child(div().flex_1().min_w_0().child(note.into_owned())),
            )
            .child(connect_checks(connect, &page));
        section_frame(
            Section::Connect,
            (
                t!("onboarding.connect_title"),
                t!("onboarding.connect_desc"),
            ),
            body,
        )
    }

    /// The Quick access folders to bring in, each with its box.
    fn pins_section(&self, cx: &Context<Self>) -> AnyElement {
        let note = |id: &'static str, text: Cow<'static, str>| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .text_color(theme::text_muted())
                .child(text.into_owned())
                .into_any_element()
        };
        let body = match &self.pins {
            Pins::Reading => note("welcome-pins-reading", t!(onboarding::PINS_READING)),
            Pins::Failed => note("welcome-pins-failed", t!(onboarding::PINS_FAILED)),
            Pins::Read(list) if list.is_empty() => {
                note("welcome-pins-none", t!("onboarding.pins_none"))
            }
            Pins::Read(list) => {
                let page = cx.weak_entity();
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .children(
                        list.iter()
                            .enumerate()
                            .map(|(ix, (path, on))| pin_row(ix, path, *on, &page)),
                    )
                    .into_any_element()
            }
        };
        section_frame(
            Section::Pins,
            (t!(onboarding::PINS_TITLE), t!(onboarding::PINS_DESC)),
            body,
        )
    }
}

/// A summary cell: what is picked for `section`, which a click unfolds. Read as one group by
/// screen readers ("Look: System · Standard · Tab position: Top. Changes show right away."); the
/// keyboard reaches the same choices through Customize, right after Get started.
fn summary_cell(
    ix: usize,
    section: Section,
    (title, value, sub): (Cow<'static, str>, String, String),
    cx: &Context<WelcomePage>,
) -> AnyElement {
    let spoken = format!("{title}: {value}. {sub}");
    div()
        .id(("welcome-summary", ix))
        .debug_selector(move || format!("welcome-summary-{ix}"))
        .a11y(gpui::Role::Group, spoken)
        .flex_1()
        .min_w(theme::scaled_px(300.))
        .p(theme::s_12())
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .cursor_pointer()
        .hover(|st| st.bg(theme::wash()))
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(title.into_owned()),
        )
        .child(div().font_weight(theme::FW_STRONG).truncate().child(value))
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .line_clamp(2)
                // Room for both lines: the text changes once Quick access is read, and the
                // buttons under the cells would move just as they are clicked.
                .when(section == Section::Pins, |d| {
                    d.min_h(theme::fs_12() * (2. * std::f32::consts::GOLDEN_RATIO))
                })
                .child(sub),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.show_section(section, cx);
        }))
        .into_any_element()
}

/// A section that Customize unfolds: its heading, its line and its controls.
fn section_frame(
    section: Section,
    (title, desc): (Cow<'static, str>, Cow<'static, str>),
    body: impl IntoElement,
) -> AnyElement {
    let ix = section.block();
    let title = title.into_owned();
    div()
        .p(theme::s_16())
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .rounded(theme::r_12())
        .border_1()
        .border_color(theme::line())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .id(("welcome-heading", ix))
                        .a11y(gpui::Role::Heading, title.clone())
                        .aria_level(2)
                        .text_size(theme::fs_14())
                        .font_weight(theme::FW_STRONG)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(desc.into_owned()),
                ),
        )
        .child(body)
        .into_any_element()
}

/// A labelled row of tiles.
fn labelled(label: Cow<'static, str>, tiles: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_12())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text_muted())
                .child(label.into_owned()),
        )
        .child(tiles)
}

/// Picks held on the page until Get started, as tile clicks and arrow keys.
fn picks<T: Copy + 'static>(
    page: &WeakEntity<WelcomePage>,
    options: &[T],
    pick: fn(&mut WelcomePage, T),
) -> Vec<OnPick> {
    options
        .iter()
        .map(|&option| -> OnPick {
            let page = page.clone();
            Rc::new(move |cx: &mut App| {
                let _ = page.update(cx, |p, cx| {
                    pick(p, option);
                    cx.notify();
                });
            })
        })
        .collect()
}

/// Picks of a setting that applies as it is picked (material, density), as in Settings.
fn live<T: Copy + 'static>(options: &[T], write: fn(T, &mut Settings)) -> Vec<OnPick> {
    options
        .iter()
        .map(|&value| -> OnPick { Rc::new(move |cx: &mut App| set(cx, |s| write(value, s))) })
        .collect()
}

/// Source tiles: preview width and height.
const SOURCE_TILE: (f32, f32) = (200., 76.);
/// Theme tiles on the page (four across).
const THEME_TILE: (f32, f32) = (96., 60.);
/// Material (four across), density (three across) and tab position tiles.
const SMALL_TILE: (f32, f32) = (130., 44.);

/// Keep running, the Start menu shortcut and starting with Windows.
fn connect_checks(connect: Connect, page: &WeakEntity<WelcomePage>) -> AnyElement {
    let needed = connect.takeover.needs_background();
    let toggle = |f: fn(&mut Connect)| {
        let page = page.clone();
        move |cx: &mut App| {
            let _ = page.update(cx, |p, cx| p.change_connect(cx, f));
        }
    };
    let mut rows = div().flex().flex_col().gap(theme::s_8());
    let keep_running = toggle(|c| c.keep_running = !c.keep_running);
    rows = rows.child(
        div()
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .child(super::report_page::check_row(
                "welcome-keep-running",
                t!("settings.keep_running"),
                connect.background(),
                move |cx| {
                    // Opening folders in Arke needs it running: the box stays ticked.
                    if !needed {
                        keep_running(cx);
                    }
                },
            ))
            .when(needed, |d| {
                d.child(
                    div()
                        .pl(theme::icon() + theme::s_8())
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!("onboarding.background_needed").into_owned()),
                )
            }),
    );
    if let Some(start_menu) = connect.start_menu {
        rows = rows.child(super::report_page::check_row(
            "welcome-start-menu",
            t!(super::settings_panel::START_MENU_TITLE),
            start_menu,
            toggle(|c| c.start_menu = c.start_menu.map(|on| !on)),
        ));
    }
    rows.child(super::report_page::check_row(
        "welcome-autostart",
        t!(super::settings_panel::AUTOSTART_TITLE),
        connect.autostart,
        toggle(|c| c.autostart = !c.autostart),
    ))
    .child(
        div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("welcome.later_hint").into_owned()),
    )
    .into_any_element()
}

/// A folder handling choice: a small picture, its name and what it does, the whole row picked
/// like a tile (accent border).
fn option_row(
    ix: usize,
    takeover: Takeover,
    selected: bool,
    (claim, ring): (bool, bool),
    on_pick: OnPick,
) -> AnyElement {
    let title = takeover_title(takeover);
    let desc = takeover_desc(takeover);
    let label = title.to_string();
    let row = div()
        .id(("welcome-takeover", ix))
        .debug_selector(move || format!("welcome-takeover-{ix}"))
        .a11y_lazy(gpui::Role::RadioButton, move || label)
        .aria_toggled(crate::a11y::toggled(selected))
        .when(
            claim,
            gpui::StatefulInteractiveElement::aria_active_descendant,
        )
        .w_full()
        .p(theme::s_6())
        .flex()
        .items_center()
        .gap(theme::s_12())
        .rounded(theme::r_8())
        .border_2()
        .cursor_pointer()
        .when(selected, |d| d.border_color(theme::signal()))
        .when(!selected, |d| {
            d.border_color(theme::line())
                .hover(|s| s.border_color(theme::line_strong()))
        })
        .child(
            div()
                .w(px(84.))
                .h(px(44.))
                .flex_none()
                .rounded(theme::r_4())
                .overflow_hidden()
                .child(takeover_preview(takeover, (84., 44.))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .when(selected, |d| d.font_weight(theme::FW_STRONG))
                        .child(title.into_owned()),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        // At most two lines, whatever the language.
                        .line_clamp(2)
                        .child(desc.into_owned()),
                ),
        )
        .on_click(move |_, _, cx| on_pick(cx));
    // The keyboard ring, as on the tiles in Settings: outside the row, taking no room.
    let room = px(4.);
    div()
        .w_full()
        .relative()
        .child(row)
        .when(ring, |d| {
            d.child(
                div()
                    .absolute()
                    .top(-room)
                    .left(-room)
                    .right(-room)
                    .bottom(-room)
                    .rounded(theme::r_8() + room)
                    .border_2()
                    .border_color(theme::text()),
            )
        })
        .into_any_element()
}

/// A folder's name, or its whole path for a drive.
fn folder_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// A pinned folder with its box: name, and the path below.
fn pin_row(
    ix: usize,
    path: &std::path::Path,
    on: bool,
    page: &WeakEntity<WelcomePage>,
) -> AnyElement {
    let name = folder_name(path);
    let label = name.clone();
    let page = page.clone();
    div()
        .id(("welcome-pin", ix))
        .debug_selector(move || format!("welcome-pin-{ix}"))
        .a11y_lazy(gpui::Role::CheckBox, move || label)
        .key_stop()
        .aria_toggled(crate::a11y::toggled(on))
        .flex()
        .items_center()
        .gap(theme::s_8())
        .cursor_pointer()
        .child(
            div()
                .size(theme::icon())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(theme::r_4())
                .border_1()
                .when(on, |d| {
                    d.bg(theme::signal()).border_color(theme::signal()).child(
                        svg()
                            .path(Icon::Check.path())
                            .size(theme::icon_sm())
                            .text_color(theme::on_signal()),
                    )
                })
                .when(!on, |d| d.border_color(theme::line_strong())),
        )
        .child(
            svg()
                .path(Icon::Folder.path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_muted()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().truncate().child(name))
                .child(
                    div()
                        .truncate()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(path.display().to_string()),
                ),
        )
        .on_click(move |_, _, cx| {
            let _ = page.update(cx, |p, cx| {
                if let Pins::Read(list) = &mut p.pins
                    && let Some(row) = list.get_mut(ix)
                {
                    row.1 = !row.1;
                }
                cx.notify();
            });
        })
        .into_any_element()
}

// --- In the window: the tab that shows it, and the note after Get started ---

/// The page, with the tab that shows it.
pub(super) struct WelcomeView {
    view: Entity<WelcomePage>,
    /// Tab that owns the page.
    pub(super) owner: Owner,
    /// It opened over the first tab of a first run: Get started turns that tab into Home.
    in_place: bool,
    /// Where the keyboard was when it was opened by hand (see [`open_guide`]).
    back: Option<FocusHandle>,
    _events: Subscription,
}

/// Whether this process already decided about the first run's page (once, in the first window
/// that has the settings loaded).
struct WelcomeDecided;

impl Global for WelcomeDecided {}

/// Opens the welcome page again, in a tab of its own in `window` (the one it was asked from).
/// `back`: where the keyboard was, for when the page closes (see [`Workspace::close_welcome`]).
pub(crate) fn open_guide(back: Option<FocusHandle>, window: &Window, cx: &mut App) {
    let Some(Some(workspace)) = window.root::<Workspace>() else {
        return;
    };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |ws, cx| ws.open_welcome(false, back, window, cx));
    });
}

impl Workspace {
    /// Whether the active tab shows the welcome page.
    pub(super) fn welcome_open(&self) -> bool {
        self.pages
            .welcome
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Get started's focus, while the active tab shows the page.
    pub(super) fn welcome_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.pages
            .welcome
            .as_ref()
            .filter(|p| self.shows(&p.owner))
            .map(|p| p.view.focus_handle(cx))
    }

    /// Opens the page: over the active tab on a first run (`first_run`), otherwise in a tab of
    /// its own, or the tab that has it already. The keyboard goes to Get started.
    pub(super) fn open_welcome(
        &mut self,
        first_run: bool,
        back: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.pages.welcome.as_ref().map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            self.focus_active(window, cx);
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let places = Arc::clone(&self.active_view().read(cx).places);
        let view = cx.new(|cx| WelcomePage::new(shell, places, cx));
        let events = cx.subscribe_in(&view, window, Self::on_welcome_event);
        if first_run {
            self.clear_pages_here();
        } else {
            self.open_page_tab(window, cx);
        }
        let owner = self.owner_here(!first_run, cx);
        self.pages.welcome = Some(WelcomeView {
            view,
            owner,
            in_place: first_run,
            back,
            _events: events,
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    fn on_welcome_event(
        &mut self,
        _: &Entity<WelcomePage>,
        event: &WelcomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WelcomeEvent::Started => self.welcome_started(window, cx),
            WelcomeEvent::Close => self.close_welcome(window, cx),
        }
    }

    /// Get started wrote the choices: on a first run the tab turns into Home in place, with a
    /// note on where the page is found again; opened by hand, its tab closes.
    fn welcome_started(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.pages.welcome.take() else {
            return;
        };
        if page.in_place && self.shows(&page.owner) {
            self.open_home_fresh(false, true, window, cx);
            self.pages.welcome_tip = true;
        } else {
            self.leave_welcome(page, window, cx);
        }
        cx.notify();
    }

    /// Esc, or Back in the sidebar: the page the active tab shows goes without changing anything
    /// (but that it isn't offered again).
    pub(super) fn close_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.welcome_open() {
            return;
        }
        let Some(page) = self.pages.welcome.take() else {
            return;
        };
        mark_done(cx);
        self.leave_welcome(page, window, cx);
    }

    /// Closes the page's tab if it was opened for it (the one it was opened from comes back),
    /// else shows the folder under it; the keyboard goes back where it was if that is still
    /// drawn (What's new's page), else to what the tab shows.
    fn leave_welcome(&mut self, page: WelcomeView, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_page(&page.owner, window, cx);
        // A control's own focus is gone once its tab was hidden: only a page's focus, which
        // stays, is worth going back to.
        if let Some(back) = page.back
            && self.page_focus(cx).as_ref() == Some(&back)
        {
            window.focus(&back, cx);
        }
    }

    /// Called before paint: the page goes once its tab is gone or has gone to another folder,
    /// which counts as leaving it.
    pub(super) fn welcome_follow_navigation(&mut self, cx: &mut Context<Self>) {
        if self
            .pages
            .welcome
            .as_ref()
            .is_some_and(|page| !self.owner_alive(&page.owner, cx))
        {
            self.pages.welcome = None;
            mark_done(cx);
        }
    }

    /// Once per run, as soon as the settings are loaded: on a first run (no settings file yet),
    /// the page opens over the first tab, or in a tab of its own beside a folder the window was
    /// opened on, so Get started doesn't turn the folder asked for into Home.
    pub(super) fn welcome_on_startup(window: &Window, cx: &mut Context<Self>) {
        if cx.try_global::<WelcomeDecided>().is_some() {
            return;
        }
        let Some(store) = SettingsStore::try_global(cx) else {
            return;
        };
        let (loaded, due) = {
            let store = store.read(cx);
            (
                store.loaded,
                store.first_run && !store.settings.onboarding_done,
            )
        };
        if !loaded {
            return;
        }
        cx.set_global(WelcomeDecided);
        if due {
            // After this frame, so the start tab is in place first.
            cx.defer_in(window, |this, window, cx| {
                let over_start_tab = !this.opened_on_folder;
                this.open_welcome(over_start_tab, None, window, cx);
            });
        }
    }

    /// The welcome page for the content area, or `None` when the active tab doesn't show it.
    pub(super) fn render_welcome_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self
            .pages
            .welcome
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        let top_bar = div()
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .pl(theme::title_content_inset())
            .pr(theme::s_8())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .px(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Explorer.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("onboarding.welcome").into_owned()),
                    ),
            )
            .child(super::drag_area("welcome-drag", cx).flex_1().h_full())
            .child(crate::explorer::caption_buttons(window));
        Some(
            div()
                .id("welcome-tab")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .mr(theme::paper_gap())
                        .mb(theme::paper_gap())
                        .rounded(theme::r_paper())
                        .bg(theme::paper())
                        .shadow(theme::elev_2())
                        .overflow_hidden()
                        .child(page.view.clone()),
                )
                .into_any_element(),
        )
    }

    /// After a first run's Get started: a note in the corner saying where the page is found
    /// again, until its × is clicked. Read out as it appears; it doesn't take the keyboard. An
    /// update's notice, which takes the same corner, goes first.
    pub(super) fn render_welcome_tip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.pages.welcome_tip || crate::update::UpdateState::has_news(cx) {
            return None;
        }
        let text = t!("welcome.tip").into_owned();
        let close = crate::components::IconButton::new(
            "welcome-tip-close",
            Icon::Close,
            t!("palette.hint_close"),
        )
        .size(crate::components::IconButtonSize::Medium)
        .quiet()
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.pages.welcome_tip = false;
            cx.notify();
        }));
        Some(crate::motion::corner_card(
            div()
                .id("welcome-tip")
                .debug_selector(|| "welcome-tip".to_owned())
                .a11y_live(gpui::Role::Status, text.clone())
                .occlude()
                .w_full()
                .p(theme::s_16())
                .flex()
                .items_start()
                .gap(theme::s_12())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_float())
                .text_size(theme::fs_13())
                .child(
                    svg()
                        .path(Icon::Info.path())
                        .flex_none()
                        .mt(theme::s_2())
                        .size(theme::icon())
                        .text_color(theme::signal()),
                )
                .child(div().flex_1().min_w_0().child(text))
                .child(close)
                .with_animation("welcome-tip-appear", crate::motion::enter(), |el, t| {
                    crate::motion::slide_in(el, t, 0., crate::motion::SLIDE)
                }),
        ))
    }
}

/// Whether What's new after an update offers the page: only the first time (it is recorded
/// here), and not to someone who has been through it.
pub(super) fn offer_once(cx: &mut App) -> bool {
    let offer = current(cx).is_some_and(|s| !s.onboarding_done && !s.onboarding_offered);
    if offer {
        set(cx, |s| s.onboarding_offered = true);
    }
    offer
}

/// The What's new entry for someone who updated and hasn't been through the page, or `None`.
/// The keyboard goes back to `page` when the welcome page closes (the entry is gone by then).
pub(super) fn whats_new_entry(page: FocusHandle, cx: &App) -> Option<AnyElement> {
    if current(cx).is_none_or(|s| s.onboarding_done) {
        return None;
    }
    let open = crate::components::Button::new(
        "whats-new-guide-open",
        t!("onboarding.whats_new_open").into_owned(),
    )
    .variant(crate::components::ButtonVariant::Primary)
    .key_stop()
    .on_click(move |_, window, cx| open_guide(Some(page.clone()), window, cx));
    Some(
        div()
            .id("whats-new-guide")
            .debug_selector(|| "whats-new-guide".to_owned())
            .p(theme::s_16())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::signal_line())
            .bg(theme::signal_wash())
            .child(
                svg()
                    .path(Icon::Bolt.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(theme::signal()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("onboarding.whats_new_title").into_owned()),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(t!("onboarding.whats_new_body").into_owned()),
                    ),
            )
            .child(open)
            .into_any_element(),
    )
}

// --- Mini previews, drawn in the current theme ---

/// The colors previews are drawn in.
fn colors() -> TileLook {
    TileLook::current((theme::frame_solid(), theme::surface()), theme::signal())
}

/// A rounded line standing for text.
fn bar(width: f32, color: gpui::Rgba) -> gpui::Div {
    div()
        .h(px(3.))
        .w(px(width))
        .flex_none()
        .rounded(theme::R_FULL)
        .bg(color)
}

/// A list row: a small icon and text lines of `widths` (the first is the name).
fn list_row(widths: &[f32], selected: bool, c: TileLook) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(2.))
        .py(px(1.))
        .rounded(px(2.))
        .when(selected, |d| d.bg(gpui::Rgba { a: 0.2, ..c.accent }))
        .child(div().size(px(4.)).flex_none().rounded(px(1.)).bg(c.faint))
        .children(
            widths
                .iter()
                .enumerate()
                .map(|(ix, &w)| bar(w, if ix == 0 && selected { c.ink } else { c.faint })),
        )
}

/// A tab strip: one active tab (paper colored) and another.
fn tab_strip(c: TileLook) -> gpui::Div {
    div()
        .h(px(9.))
        .flex_none()
        .flex()
        .items_end()
        .gap(px(3.))
        .child(
            div()
                .w(px(36.))
                .h(px(8.))
                .rounded(px(2.))
                .bg(c.paper)
                .flex()
                .items_center()
                .px(px(3.))
                .child(bar(18., c.ink)),
        )
        .child(
            div()
                .w(px(30.))
                .h(px(8.))
                .flex()
                .items_center()
                .px(px(3.))
                .child(bar(16., c.faint)),
        )
}

/// Rows in a paper area.
fn paper(c: TileLook) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .overflow_hidden()
        .rounded(px(3.))
        .bg(c.paper)
}

fn source_preview(source: Source, (width, height): (f32, f32)) -> gpui::Div {
    let c = colors();
    let frame = div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .bg(c.frame)
        .overflow_hidden();
    let details = |widths: &[f32]| {
        paper(c)
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .pb(px(1.))
                    .border_b_1()
                    .border_color(theme::line())
                    .children(widths.iter().map(|&w| bar(w * 0.7, c.faint))),
            )
            .children((0..4).map(|row| list_row(widths, row == 1, c)))
    };
    match source {
        // Tabs on top, the navigation pane, details.
        Source::Explorer => frame.child(tab_strip(c)).child(
            div()
                .flex_1()
                .flex()
                .gap(px(5.))
                .child(nav_pane(c, false))
                .child(details(&[46., 22., 16.])),
        ),
        // Two panels, each with its tabs and columns, the function key bar below.
        Source::Commander => {
            let panel = || {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(tab_strip(c))
                    .child(details(&[22., 8., 10., 12.]))
            };
            frame
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .gap(px(4.))
                        .child(panel())
                        .child(panel()),
                )
                .child(
                    div().h(px(5.)).flex_none().flex().gap(px(2.)).children(
                        (0..7).map(|_| div().flex_1().h_full().rounded(px(1.)).bg(c.paper)),
                    ),
                )
        }
        // Tabs, a folder tree and details.
        Source::Opus => frame.child(tab_strip(c)).child(
            div()
                .flex_1()
                .flex()
                .gap(px(5.))
                .child(nav_pane(c, true))
                .child(details(&[42., 20., 18.])),
        ),
        // Window buttons, the sidebar, and icons.
        Source::Finder => {
            frame
                .child(div().flex().gap(px(3.)).children(
                    (0..3).map(|_| div().size(px(5.)).rounded(theme::R_FULL).bg(c.faint)),
                ))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .gap(px(5.))
                        .child(nav_pane(c, false))
                        .child(icon_grid(c)),
                )
        }
    }
}

/// The sidebar: place names, or a tree (indented).
fn nav_pane(c: TileLook, tree: bool) -> gpui::Div {
    let lines: &[(f32, f32)] = if tree {
        &[(0., 24.), (4., 20.), (8., 16.), (8., 18.), (4., 20.)]
    } else {
        &[(0., 24.), (0., 18.), (0., 22.), (0., 16.)]
    };
    div()
        .w(px(32.))
        .flex_none()
        .pt(px(2.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .children(
            lines
                .iter()
                .map(|&(indent, w)| div().pl(px(indent)).child(bar(w, c.faint))),
        )
}

/// Large icons: folders with a name under each, one selected.
fn icon_grid(c: TileLook) -> gpui::Div {
    paper(c).child(
        div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .children((0..8).map(|ix| {
                let selected = ix == 1;
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(2.))
                    .p(px(1.))
                    .rounded(px(2.))
                    .when(selected, |d| d.bg(gpui::Rgba { a: 0.2, ..c.accent }))
                    .child(div().w(px(16.)).h(px(12.)).rounded(px(2.)).bg(c.faint))
                    .child(bar(12., if selected { c.ink } else { c.faint }))
            })),
    )
}

fn density_preview(density: Density, (width, height): (f32, f32)) -> gpui::Div {
    let c = colors();
    let (rows, gap) = match density {
        Density::Compact => (6, 2.),
        Density::Standard => (4, 5.),
        Density::Comfortable => (3, 8.),
    };
    div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .p(px(6.))
        .flex()
        .bg(c.frame)
        .child(
            paper(c)
                .gap(px(gap))
                .children((0..rows).map(|row| list_row(&[44., 18.], row == 1, c))),
        )
}

fn material_preview(material: Material, (width, height): (f32, f32)) -> gpui::Div {
    let c = colors();
    // The desktop behind the window, which Mica lets through blurred, Mica Alt with more of
    // the accent, Solid not at all.
    let desktop = gpui::linear_gradient(
        135.,
        gpui::linear_color_stop(c.accent, 0.),
        gpui::linear_color_stop(theme::text_disabled(), 1.),
    );
    let frame_alpha = match material {
        Material::Mica => 0.72,
        Material::MicaAlt => 0.84,
        // The window shows more of what is behind it than with Mica.
        Material::Acrylic => 0.6,
        Material::Solid => 1.,
    };
    let frame = match material {
        Material::MicaAlt => theme::blend(c.frame, c.accent, 0.12),
        _ => c.frame,
    };
    div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .relative()
        .bg(desktop)
        .child(
            div()
                .absolute()
                .inset_0()
                .p(px(6.))
                .flex()
                .gap(px(6.))
                .bg(gpui::Rgba {
                    a: frame_alpha,
                    ..frame
                })
                .child(nav_pane(c, false).w(px(28.)))
                .child(
                    paper(c)
                        .child(list_row(&[40.], true, c))
                        .child(list_row(&[32.], false, c)),
                ),
        )
}

/// File Explorer alone; a folder opening in Arke; Win+E opening Arke.
fn takeover_preview(takeover: Takeover, (width, height): (f32, f32)) -> gpui::Div {
    let c = colors();
    let glyph = |icon: Icon| {
        svg()
            .path(icon.path())
            .flex_none()
            .size(px(16.))
            .text_color(c.ink)
    };
    let arrow = svg()
        .path(Icon::ArrowRight.path())
        .flex_none()
        .size(px(10.))
        .text_color(c.accent);
    // A small Arke window: frame, paper and a selected row.
    let arke = div()
        .w(px(26.))
        .h(px(20.))
        .flex_none()
        .p(px(2.))
        .flex()
        .rounded(px(3.))
        .border_1()
        .border_color(c.accent)
        .bg(c.frame)
        .child(
            paper(c)
                .p(px(2.))
                .child(bar(12., c.accent))
                .child(bar(9., c.faint)),
        );
    let base = div()
        .w(px(width))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .bg(c.frame);
    match takeover {
        Takeover::Off => base.child(glyph(Icon::Explorer)),
        Takeover::Folders => base.child(glyph(Icon::Folder)).child(arrow).child(arke),
        Takeover::FoldersAndWinE => base
            .child(
                div()
                    .px(px(3.))
                    .py(px(1.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(c.ink)
                    .text_size(theme::fs_11())
                    .text_color(c.ink)
                    // A key name, the same in every language.
                    .child("Win+E"),
            )
            .child(arrow)
            .child(arke),
    }
}

/// Tabs in the sidebar (Arke's own) or on top (like a browser), beside or over a list.
fn tabs_preview(layout: TabLayout, (width, height): (f32, f32)) -> gpui::Div {
    let c = colors();
    let frame = div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .p(px(6.))
        .flex()
        .gap(px(4.))
        .bg(c.frame)
        .overflow_hidden();
    let list = paper(c).children((0..4).map(|row| list_row(&[40., 16.], row == 1, c)));
    match layout {
        TabLayout::Vertical => frame.child(side_tabs(c)).child(list),
        TabLayout::Horizontal => frame.flex_col().child(tab_strip(c)).child(list),
    }
}

/// Tabs in a column: the active one paper colored, another below.
fn side_tabs(c: TileLook) -> gpui::Div {
    div()
        .w(px(30.))
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .h(px(8.))
                .rounded(px(2.))
                .bg(c.paper)
                .flex()
                .items_center()
                .px(px(3.))
                .child(bar(18., c.ink)),
        )
        .child(
            div()
                .h(px(8.))
                .flex()
                .items_center()
                .px(px(3.))
                .child(bar(16., c.faint)),
        )
}

#[cfg(test)]
impl SettingsStore {
    /// Pretends this is a first run (tests).
    pub(crate) fn set_first_run_for_test(&mut self, first_run: bool) {
        self.first_run = first_run;
        self.loaded = true;
    }
}
