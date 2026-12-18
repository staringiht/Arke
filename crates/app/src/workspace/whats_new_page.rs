//! What's new page, like Home and the Recycle Bin a page owned by one tab. It opens by itself
//! the first time Arke runs after an update to a version with highlights (`whats_new.rs` decides
//! when; after other updates a notice in the corner opens it), from Settings › About, and for an
//! update that isn't installed yet (from its notice, the Updates card or the tray).
//!
//! The first version on the page leads with its highlights as cards, one large and up to three
//! under it, each with its picture (`media.rs`) when this build has it; the rest of its notes
//! ("other new features and fixes") are folded under them, their counts in the header. Without
//! highlights its list starts folded too, the counts beside its version. After an update past a
//! feature release to a fix release, that feature release's cards lead instead, above every
//! version's whole list. Older versions are listed as before.

use std::collections::BTreeSet;

use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, Corners, Div, Entity, EventEmitter,
    FocusHandle, Focusable, Global, Pixels, ScrollHandle, Stateful, StyledText, Subscription,
    Window, canvas, div, prelude::*, svg,
};
use rust_i18n::t;

mod media;

use media::CardMedia;

use super::Workspace;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::build_info;
use crate::keynav::KeyStop as _;
use crate::settings::SettingsStore;
use crate::theme;
use crate::update::{self, UpdateState};
use crate::whats_new::{self, Block, Highlight, Release, Startup};

/// Why the page is open, which decides its heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Arke was just updated from `seen` (`None`: an older version that didn't record it).
    Updated { seen: Option<String> },
    /// Opened by hand: this version and the ones before.
    Browse,
    /// An update that isn't installed yet, with its notes from GitHub.
    Available(update::Release),
}

/// An update that showed its notice instead of the page (see
/// [`Workspace::render_updated_notice`]).
pub(super) struct UpdatedNotice {
    /// The version Arke was updated to.
    version: String,
    /// The version before it, for the page the notice opens.
    seen: Option<String>,
}

/// One version on the page.
struct Section {
    release: Release,
    /// This RC or nightly build's own changes, not in a release yet.
    testing: bool,
    /// Its highlights, drawn as cards: one version's only (see [`Cards`]).
    highlights: Vec<Highlight>,
    /// What its list shows: its notes without the highlights' section, and under the cards
    /// without what they already say.
    blocks: Vec<Block>,
}

/// Whether a version's highlights are drawn as cards, and where.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cards {
    /// No cards: its highlights are in its list.
    No,
    /// It is the first version: its cards, then its other changes, folded.
    Lead,
    /// An update went past it to a fix release (0.11 to 0.12.1, past 0.12.0): its cards lead
    /// the page, and its own list stays whole, under the newer version's.
    Above,
}

impl Section {
    /// `release` as the page shows it, with its highlights as `cards`.
    fn new(release: Release, testing: bool, cards: Cards) -> Self {
        let (highlights, rest) = whats_new::split(&release.blocks);
        let (highlights, blocks) = match cards {
            Cards::Lead if !highlights.is_empty() => {
                let others = whats_new::others(&rest, &highlights);
                (highlights, others)
            }
            Cards::Above => (highlights, rest),
            Cards::Lead | Cards::No => (Vec::new(), rest),
        };
        Self {
            release,
            testing,
            highlights,
            blocks,
        }
    }
}

pub(crate) struct WhatsNewPage {
    mode: Mode,
    /// This build's version.
    version: String,
    sections: Vec<Section>,
    /// The first version's highlights' pictures, by card (`None`: none in this build).
    pictures: Vec<Option<Entity<CardMedia>>>,
    /// How wide the page's column was last drawn, which decides how the cards are laid out; zero
    /// before the first frame.
    width: Pixels,
    /// Sections shown open: the first one, or under its cards, its other changes once clicked.
    expanded: BTreeSet<usize>,
    /// The welcome page's entry is on the page (once, after the first update that has it, for
    /// someone who never went through it).
    guide: bool,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Redraws when the update's download moves on, and when the guide is done (its entry goes).
    _redraw: Vec<gpui::Subscription>,
}

pub(crate) enum WhatsNewEvent {
    Close,
}

impl EventEmitter<WhatsNewEvent> for WhatsNewPage {}

impl Focusable for WhatsNewPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl WhatsNewPage {
    fn new(mode: Mode, version: String, cx: &mut Context<Self>) -> Self {
        let lang = whats_new::notes_lang();
        let all = whats_new::releases(lang);
        let released = |releases: Vec<Release>| releases.into_iter().map(|r| (r, false));
        // Each version, and whether it is this build's own changes.
        let mut versions: Vec<(Release, bool)> = Vec::new();
        match &mode {
            Mode::Available(release) => {
                versions.push((
                    whats_new::available(&release.version, &release.notes),
                    false,
                ));
                versions.extend(released(whats_new::since(&all, None, &version)));
            }
            Mode::Updated { seen } => {
                versions.extend(whats_new::this_build(lang).map(|r| (r, true)));
                versions.extend(released(whats_new::since(&all, seen.as_deref(), &version)));
            }
            Mode::Browse => {
                versions.extend(whats_new::this_build(lang).map(|r| (r, true)));
                versions.extend(released(all));
            }
        }
        // The version whose highlights are cards: the first, or after an update the newest
        // since the last run that has any, so an update past a feature release to a fix
        // release still shows that release's cards.
        let featured = match &mode {
            Mode::Updated { .. } => whats_new::first_highlighted(versions.iter().map(|(r, _)| r)),
            Mode::Browse | Mode::Available(_) => versions
                .first()
                .filter(|(r, _)| whats_new::highlighted(r))
                .map(|_| 0),
        };
        let sections: Vec<Section> = versions
            .into_iter()
            .enumerate()
            .map(|(ix, (release, testing))| {
                let cards = match featured {
                    Some(0) if ix == 0 => Cards::Lead,
                    Some(at) if at == ix => Cards::Above,
                    _ => Cards::No,
                };
                Section::new(release, testing, cards)
            })
            .collect();
        // The pictures built in are those of the last version with highlights: never an update's
        // not installed yet.
        let pictures = if matches!(mode, Mode::Available(_)) {
            Vec::new()
        } else {
            Self::pictures(sections.iter().find(|s| !s.highlights.is_empty()), cx)
        };
        // An update not installed yet: its notes, open (asked for from its notice). Otherwise
        // every list starts folded, the newest with how many changes of each kind it has.
        let expanded = sections
            .first()
            .filter(|s| s.highlights.is_empty() && matches!(mode, Mode::Available(_)))
            .map(|_| 0)
            .into_iter()
            .collect();
        let guide = matches!(mode, Mode::Updated { .. }) && super::welcome::offer_once(cx);
        if let Mode::Available(release) = &mode
            && lang != "en"
        {
            Self::fetch_localized_notes(release.version.clone(), lang, cx);
        }
        Self {
            mode,
            version,
            sections,
            pictures,
            width: Pixels::ZERO,
            expanded,
            guide,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _redraw: crate::redraw::follow(
                crate::redraw::Stores::UPDATE | crate::redraw::Stores::SETTINGS,
                cx,
            ),
        }
    }

    /// The GitHub release body is English only. Fetches the new version's section of the
    /// changelog in the UI language (what What's new shows after the update) and swaps it in when
    /// it arrives; on any failure the English notes stay.
    fn fetch_localized_notes(version: String, lang: &'static str, cx: &mut Context<Self>) {
        let (tx, rx) = flume::bounded(1);
        let asked = version.clone();
        crate::explorer::spawn_thread("update-notes", move || {
            let _ = tx.send(whats_new::fetch_localized_changelog(lang, &asked));
        });
        cx.spawn(async move |this, cx| {
            let Ok(text) = rx.recv_async().await else {
                return;
            };
            let Some(localized) = whats_new::available_in(&version, text.as_deref()) else {
                return;
            };
            let _ = this.update(cx, |page, cx| {
                if let Some(first) = page.sections.first_mut()
                    && first.release.version == version
                {
                    let cards = if whats_new::highlighted(&localized) {
                        Cards::Lead
                    } else {
                        Cards::No
                    };
                    *first = Section::new(localized, first.testing, cards);
                    if !first.highlights.is_empty() {
                        page.expanded.remove(&0);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pictures of `featured`'s highlights that the build has (the last version with
    /// highlights up to this one: `cargo xtask version` keeps them until the next). Nothing is
    /// decoded until a card is on screen.
    fn pictures(
        featured: Option<&Section>,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Entity<CardMedia>>> {
        let Some(featured) = featured else {
            return Vec::new();
        };
        featured
            .highlights
            .iter()
            .map(|h| {
                let media = whats_new::media(h.media.as_deref()?)?;
                let media = cx.new(|cx| CardMedia::new(media, cx));
                // Decoded: the page draws it.
                cx.observe(&media, |_, _, cx| cx.notify()).detach();
                Some(media)
            })
            .collect()
    }

    fn heading(&self) -> (String, Option<String>) {
        match &self.mode {
            Mode::Updated { seen } => (
                t!("whats_new.updated", version = self.version).into_owned(),
                seen.as_ref()
                    .map(|v| t!("whats_new.since", version = v).into_owned()),
            ),
            Mode::Browse => (
                t!("whats_new.title").into_owned(),
                Some(t!("update.desc", version = self.version).into_owned()),
            ),
            Mode::Available(release) => (
                t!("update.available", version = release.version).into_owned(),
                Some(t!("whats_new.not_installed").into_owned()),
            ),
        }
    }

    /// Download, progress or restart for an update that isn't installed yet.
    fn update_action(&self, cx: &App) -> Option<AnyElement> {
        let Mode::Available(release) = &self.mode else {
            return None;
        };
        let line = |text: String| {
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(text)
                .into_any_element()
        };
        Some(match UpdateState::get(cx) {
            UpdateState::Downloading(r, got, total) if r.version == release.version => {
                line(super::update_page::downloading_text(&r.version, got, total))
            }
            UpdateState::Ready(r, exe) | UpdateState::Canceled(r, exe)
                if r.version == release.version =>
            {
                super::update_page::button(
                    "whats-new-restart",
                    t!("update.restart"),
                    true,
                    move |_, _, cx| update::restart(&exe, cx),
                )
            }
            _ => {
                let release = release.clone();
                super::update_page::button(
                    "whats-new-install",
                    t!("update.install"),
                    true,
                    move |_, _, cx| update::start_download(release.clone(), cx),
                )
            }
        })
    }

    /// Opens or folds the notes of version `ix`.
    fn toggle_section(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(&ix) {
            self.expanded.insert(ix);
        }
        cx.notify();
    }

    /// The tag after a version: this build's own changes, or an update not installed yet.
    fn tag(&self, ix: usize, section: &Section) -> Option<String> {
        if section.testing {
            Some(t!("whats_new.testing").into_owned())
        } else if ix == 0 && matches!(self.mode, Mode::Available(_)) {
            Some(t!("whats_new.not_installed_tag").into_owned())
        } else {
            None
        }
    }

    /// The button that opens or folds the notes of version `ix`, read as `spoken`; the caller
    /// adds what it shows after the chevron.
    fn fold_header(
        ix: usize,
        open: bool,
        spoken: impl FnOnce() -> String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(("whats-new-section", ix))
            .debug_selector(move || format!("whats-new-section-{ix}"))
            .a11y_lazy(gpui::Role::Button, spoken)
            // Expanded or collapsed, and opened or folded by a screen reader's Expand and
            // Collapse (#322).
            .a11y_open_close(open, cx.entity().downgrade(), move |this, _, cx| {
                this.toggle_section(ix, cx);
            })
            .key_stop()
            .h(theme::h_row())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .child(
                svg()
                    .path(Icon::ChevronRight.path())
                    .size(theme::icon_sm())
                    .text_color(theme::text_muted())
                    .when(open, |s| {
                        s.with_transformation(gpui::Transformation::rotate(gpui::radians(
                            std::f32::consts::FRAC_PI_2,
                        )))
                    }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_section(ix, cx);
            }))
    }

    fn section(&self, ix: usize, section: &Section, cx: &mut Context<Self>) -> AnyElement {
        if ix == 0 && !section.highlights.is_empty() {
            return self.featured(ix, section, cx);
        }
        let open = self.expanded.contains(&ix);
        let release = &section.release;
        let tag = self.tag(ix, section);
        // The newest version says how many changes of each kind it has, as its list starts
        // folded.
        let counts = (ix == 0)
            .then(|| counts_text(&section.blocks))
            .filter(|c| !c.is_empty());
        // Read as "0.10.2 · What's new, date, counts, tag": the version alone didn't say what the
        // button is for (#322).
        let spoken = || {
            let mut name = format!("{} · {}", release.version, t!("whats_new.title"));
            for part in release
                .date
                .iter()
                .map(String::as_str)
                .chain(counts.as_deref())
                .chain(tag.as_deref())
            {
                name.push_str(", ");
                name.push_str(part);
            }
            name
        };
        let header = Self::fold_header(ix, open, spoken, cx)
            .child(
                div()
                    .font_weight(theme::FW_STRONG)
                    .child(release.version.clone()),
            )
            .children(release.date.clone().map(|d| {
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(d)
            }))
            .children(counts.map(|c| {
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(c)
            }))
            .children(tag.map(tag_label));
        fold_frame(
            header,
            open.then(|| notes(ix, &release.version, &section.blocks)),
        )
    }

    /// The widest the page's column gets: wider with the cards' pictures than for text alone.
    fn max_width(&self) -> Pixels {
        if self.pictures.iter().any(Option::is_some) {
            theme::scaled_px(952.)
        } else {
            gpui::px(760.)
        }
    }

    /// `section`'s highlights as cards. Four with pictures on a wide page: the first across it,
    /// its text on the picture; under it the second, tall, beside the third and fourth. Otherwise
    /// the first large, the others side by side under it with their text under the picture, as
    /// many to a row as fit at a readable width (three, wrapping when the page is narrow).
    fn cards(&self, section: &Section, cx: &App) -> AnyElement {
        /// The narrowest a small card is drawn before the row wraps.
        const SMALL_CARD_MIN: f32 = 200.;
        let gap = theme::s_12();
        let highlights: Vec<&Highlight> = section
            .highlights
            .iter()
            .take(usize::from(arke_notes::MAX_HIGHLIGHTS))
            .collect();
        let picture = |i: usize| self.pictures.get(i).and_then(Option::as_ref);
        let card = |i: usize, look| highlight_view(i, highlights[i], picture(i), look, cx);
        let first = if picture(0).is_some() && self.width >= theme::scaled_px(600.) {
            Look::Beside {
                share: 0.34,
                height: self.width * (420. / 951.),
            }
        } else {
            Look::Under
        };
        if highlights.len() == 4
            && (0..4).all(|i| picture(i).is_some())
            && self.width >= theme::scaled_px(860.)
        {
            let half = (self.width - gap) / 2.;
            let beside = || Look::Beside {
                share: 0.41,
                height: half * (215. / 467.),
            };
            return div()
                .flex()
                .flex_col()
                .gap(gap)
                .child(card(0, first))
                .child(
                    div()
                        .flex()
                        .gap(gap)
                        .child(div().flex_1().min_w_0().flex().child(card(1, Look::Plate)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(gap)
                                .child(card(2, beside()))
                                .child(card(3, beside())),
                        ),
                )
                .into_any_element();
        }
        let mut cards =
            (0..highlights.len()).map(|i| card(i, if i == 0 { first } else { Look::Under }));
        let large = cards.next();
        let mut small: Vec<AnyElement> = cards
            .map(|card| {
                div()
                    .flex_1()
                    .min_w(gpui::px(SMALL_CARD_MIN))
                    .child(card)
                    .into_any_element()
            })
            .collect();
        if small.len() == 1 {
            // A second card alone keeps the size it has beside a third.
            small.push(div().flex_1().into_any_element());
        }
        let min = gpui::px(SMALL_CARD_MIN);
        if small.len() == 3 && self.width < min * 3. + gap * 2. {
            // Two to a row: the last keeps the size of the two above it.
            small.push(div().flex_1().min_w(min).into_any_element());
        }
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .children(large)
            .when(!small.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap(theme::s_12())
                        .children(small),
                )
            })
            .into_any_element()
    }

    /// The first version when it has highlights: its cards, then its other changes, folded,
    /// with how many there are of each kind.
    fn featured(&self, ix: usize, section: &Section, cx: &mut Context<Self>) -> AnyElement {
        let others = (!section.blocks.is_empty()).then(|| {
            let open = self.expanded.contains(&ix);
            let tag = self.tag(ix, section);
            let label = t!("whats_new.others").into_owned();
            let counts = counts_text(&section.blocks);
            // Read as "Other new features and fixes, Features 6 · Fixes 24, tag".
            let spoken = || {
                let mut name = label.clone();
                for part in [counts.as_str()]
                    .into_iter()
                    .chain(tag.as_deref())
                    .filter(|p| !p.is_empty())
                {
                    name.push_str(", ");
                    name.push_str(part);
                }
                name
            };
            let header = Self::fold_header(ix, open, spoken, cx)
                .child(div().font_weight(theme::FW_STRONG).child(label.clone()))
                .when(!counts.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(counts.clone()),
                    )
                })
                .children(tag.map(tag_label));
            fold_frame(
                header,
                open.then(|| notes(ix, &section.release.version, &section.blocks)),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(self.cards(section, cx))
            .children(others)
            .into_any_element()
    }
}

/// How many items each heading of `blocks` has, as a fold's header shows it ("Features 6 ·
/// Fixes 24"); empty without any.
fn counts_text(blocks: &[Block]) -> String {
    whats_new::counts(blocks)
        .into_iter()
        .map(|(heading, n)| {
            t!(
                "whats_new.group_count",
                heading = heading,
                count = arke_core::format::format_count(n)
            )
            .into_owned()
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The small rounded tag after a version ("In testing", "Available").
fn tag_label(tag: String) -> Div {
    div()
        .px(theme::s_6())
        .rounded(theme::R_FULL)
        .bg(theme::signal_wash())
        .text_size(theme::fs_12())
        .child(tag)
}

/// A version's fold: its header, and its notes while open.
fn fold_frame(header: Stateful<Div>, notes: Option<AnyElement>) -> AnyElement {
    div()
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .overflow_hidden()
        .child(header)
        .children(notes)
        .into_any_element()
}

/// Where a card's text goes.
#[derive(Clone, Copy)]
enum Look {
    /// On the left of the picture, in `share` of the card's width, the card at least `height`.
    Beside { share: f32, height: Pixels },
    /// On a plate along the bottom of the picture.
    Plate,
    /// Under the picture.
    Under,
}

/// The button of the card whose picture is `media`: what to try right away.
fn try_button(media: &str) -> Option<AnyElement> {
    use crate::components::{Button, ButtonSize, ButtonVariant};
    (media == "layout-editor").then(|| {
        Button::new("whats-new-try", t!("layout.edit").into_owned())
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Regular)
            .key_stop()
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::layout::EditLayout), cx);
            })
            .into_any_element()
    })
}

/// Card `i`'s picture: the whole card's background, or its top with the text under it.
fn highlight_picture(i: usize, media: &Entity<CardMedia>, look: Look, cx: &App) -> Div {
    // Inside the card's border.
    let round = theme::r_12() - gpui::px(1.);
    let el = div().debug_selector(move || format!("whats-new-media-{i}"));
    let (el, corners) = match look {
        Look::Under => (
            el.relative().w_full().aspect_ratio(1.5),
            Corners {
                top_left: round,
                top_right: round,
                ..Corners::default()
            },
        ),
        Look::Beside { .. } | Look::Plate => (el.absolute().inset_0(), Corners::all(round)),
    };
    el.child(media::picture(media, corners, cx))
}

/// A highlight's card: its picture when this build has it, its title (a heading under the page's
/// title) and its sentence. For a screen reader a group named by the title and described by the
/// sentence, which Tab stops at; the picture says nothing more.
fn highlight_view(
    i: usize,
    highlight: &Highlight,
    media: Option<&Entity<CardMedia>>,
    look: Look,
    cx: &App,
) -> AnyElement {
    let large = i == 0;
    let title = whats_new::plain(&highlight.title);
    let text = whats_new::card_text(&highlight.text);
    let described = text.clone();
    let spoken_title = title.clone();
    let spoken_text = text.clone();
    let button = media
        .and(highlight.media.as_deref())
        .and_then(try_button)
        .map(|button| div().flex().pt(theme::s_8()).child(button));
    let picture = media.map(|media| highlight_picture(i, media, look, cx));
    let words = div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .when(!title.is_empty(), |d| {
            d.child(
                div()
                    .id(("whats-new-highlight-title", i))
                    .a11y(gpui::Role::Heading, spoken_title)
                    .aria_level(2)
                    .map(theme::type_page_section)
                    .when(large, |d| d.text_size(theme::scaled_px(20.)))
                    .child(title),
            )
        })
        .child(
            div()
                .id(("whats-new-highlight-text", i))
                .a11y_text(|| spoken_text)
                // On a picture's colors the muted text would be too faint.
                .text_color(if matches!(look, Look::Beside { .. }) {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(text),
        );
    let pad = if large { theme::s_24() } else { theme::s_16() };
    div()
        .id(("whats-new-highlight", i))
        .debug_selector(move || format!("whats-new-highlight-{i}"))
        .a11y(gpui::Role::Group, whats_new::plain(&highlight.title))
        .a11y_node(move |node| node.set_description(described))
        .key_stop()
        .relative()
        .w_full()
        .flex()
        .rounded(theme::r_12())
        .border_1()
        .border_color(theme::line())
        .bg(theme::card())
        .overflow_hidden()
        .children(picture)
        .map(|card| match look {
            Look::Beside { share, height } => card.min_h(height).child(
                div()
                    .relative()
                    .w(gpui::relative(share))
                    .pl(pad)
                    .py(pad)
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(words)
                    .children(button),
            ),
            Look::Plate => card.flex_col().justify_end().p(theme::s_12()).child(
                words
                    .relative()
                    .px(theme::s_16())
                    .py(theme::s_12())
                    .rounded(theme::r_8())
                    .bg(gpui::Rgba {
                        a: 0.92,
                        ..theme::overlay()
                    })
                    .shadow(theme::elev_1())
                    .children(button),
            ),
            Look::Under => card.flex_col().child(
                words
                    .p(if large { theme::s_16() } else { theme::s_12() })
                    .children(button),
            ),
        })
        .into_any_element()
}

/// An open version's notes (`blocks`, see [`Section::blocks`]). For a screen reader they are a
/// group right after the version's button, which Tab stops at: it is read with the notes as its
/// description, and each line is a text node of its own for reading line by line (#322).
fn notes(ix: usize, version: &str, blocks: &[Block]) -> AnyElement {
    let spoken = crate::a11y::active().then(|| {
        if blocks.is_empty() {
            t!("whats_new.no_notes").into_owned()
        } else {
            let lines: Vec<String> = blocks.iter().map(block_text).collect();
            lines.join("\n")
        }
    });
    div()
        .id(("whats-new-notes", ix))
        .debug_selector(move || format!("whats-new-notes-{ix}"))
        .a11y_lazy(gpui::Role::Group, || version.to_owned())
        .a11y_node(move |node| {
            if let Some(text) = spoken {
                node.set_description(text);
            }
        })
        .key_stop()
        .px(theme::s_16())
        .pb(theme::s_12())
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .children(
            blocks
                .iter()
                .enumerate()
                .map(|(line, block)| render_block(line, block)),
        )
        .when(blocks.is_empty(), |d| {
            d.child(
                div()
                    .id("whats-new-no-notes")
                    .a11y_text(|| t!("whats_new.no_notes").into_owned())
                    .text_color(theme::text_muted())
                    .child(t!("whats_new.no_notes").into_owned()),
            )
        })
        .into_any_element()
}

/// A block's text as read out.
fn block_text(block: &Block) -> String {
    match block {
        Block::Heading(text) | Block::Item(text) | Block::Text(text) => whats_new::plain(text),
    }
}

impl WhatsNewPage {
    /// The versions, led after an update by the setup guide's entry (see [`Self::guide`]).
    fn sections_shown(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let guide = self
            .guide
            .then(|| super::welcome::whats_new_entry(self.focus.clone(), cx))
            .flatten();
        // An update past a feature release to a fix release: that release's cards first, then
        // every version's list (the first version's cards are drawn with it instead).
        let above = self
            .sections
            .iter()
            .skip(1)
            .find(|s| !s.highlights.is_empty())
            .map(|s| self.cards(s, cx));
        guide
            .into_iter()
            .chain(above)
            .chain(
                self.sections
                    .iter()
                    .enumerate()
                    .map(|(ix, s)| self.section(ix, s, cx)),
            )
            .collect()
    }
}

/// One line of the notes: a heading or a text node for a screen reader (see [`notes`]).
fn render_block(line: usize, block: &Block) -> AnyElement {
    let spoken = || block_text(block);
    let el = div().id(("whats-new-line", line));
    match block {
        // A heading under the page's title, so a screen reader can jump between "Features" and
        // "Fixes" as the eye does.
        Block::Heading(text) => el
            .a11y_lazy(gpui::Role::Heading, spoken)
            .aria_level(2)
            .pt(theme::s_8())
            .text_size(theme::fs_12())
            .font_weight(theme::FW_STRONG)
            .text_color(theme::signal())
            .child(whats_new::plain(text))
            .into_any_element(),
        Block::Item(text) => el
            .a11y_text(spoken)
            .flex()
            .gap(theme::s_8())
            .child(div().flex_none().text_color(theme::text_muted()).child("•"))
            .child(div().flex_1().min_w_0().child(whats_new::plain(text)))
            .into_any_element(),
        Block::Text(text) => el
            .a11y_text(spoken)
            .pt(theme::s_4())
            .text_color(theme::text_muted())
            .child(whats_new::plain(text))
            .into_any_element(),
    }
}

impl Render for WhatsNewPage {
    #[expect(
        clippy::too_many_lines,
        reason = "the page's layout, read top to bottom"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if self.width == Pixels::ZERO {
            // Not measured yet: about what it will be, so the cards don't change places.
            let room = window.viewport_size().width - theme::sidebar_width() - theme::s_32() * 2.;
            self.width = room.min(self.max_width());
        }
        let drawn = self.width;
        let page = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, _, cx| {
                if bounds.size.width != drawn {
                    cx.defer(move |cx| {
                        let _ = page.update(cx, |page, cx| {
                            page.width = bounds.size.width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let (title, subtitle) = self.heading();
        let sections = self.sections_shown(cx);
        let changelog = format!(
            "{}/blob/main/{}",
            build_info::SOURCE_URL,
            whats_new::changelog_file(whats_new::notes_lang())
        );
        // Tab brings the control it moves to into view in this page's scroll.
        crate::keynav::set_view(Some(self.scroll.clone()));
        div()
            .id("whats-new-scroll")
            .key_context("WhatsNewPage")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_key_down(cx.listener(|_, e: &gpui::KeyDownEvent, window, cx| {
                let m = &e.keystroke.modifiers;
                match e.keystroke.key.as_str() {
                    "escape" => cx.emit(WhatsNewEvent::Close),
                    // Tab and Shift+Tab: from control to control, as in Settings (#322).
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
            .child(
                div()
                    .w_full()
                    .px(theme::s_32())
                    .pt(theme::s_24())
                    .pb(theme::s_32())
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .max_w(self.max_width())
                            .flex()
                            .flex_col()
                            .gap(theme::s_12())
                            .child(measure)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(theme::s_12())
                                    .child(crate::brand::about_mark())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(theme::s_4())
                                            .child(
                                                // The page's title, as Settings' is: a heading
                                                // screen readers can jump to.
                                                div()
                                                    .id("whats-new-title")
                                                    .a11y(gpui::Role::Heading, title.clone())
                                                    .aria_level(1)
                                                    .map(theme::type_page_title)
                                                    .child(title),
                                            )
                                            .children(subtitle.map(|s| {
                                                div()
                                                    .text_size(theme::fs_13())
                                                    .text_color(theme::text_muted())
                                                    .child(s)
                                            })),
                                    )
                                    .children(self.update_action(cx)),
                            )
                            .children(sections)
                            .child(
                                div()
                                    .pt(theme::s_8())
                                    .flex()
                                    .flex_wrap()
                                    .gap_x(theme::s_16())
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_muted())
                                    .when(matches!(self.mode, Mode::Updated { .. }), |d| {
                                        d.child(t!("whats_new.reopen").into_owned())
                                    })
                                    .child(
                                        crate::components::Link::new(
                                            "whats-new-changelog",
                                            t!("whats_new.changelog").into_owned(),
                                        )
                                        .key_stop()
                                        .on_click(
                                            move |_, _, cx| {
                                                super::update_page::open_url(&changelog, cx);
                                            },
                                        ),
                                    ),
                            )
                            .child(div().flex().child(star_line())),
                    ),
            )
    }
}

/// The page's last line: if Arke is useful, a star on GitHub helps other people find it. Small
/// and muted, since the page opens after every update; "GitHub" is drawn as a link and the whole
/// line opens the repository. Nothing is recorded and nothing depends on it.
fn star_line() -> AnyElement {
    const NAME: &str = "GitHub";
    let text = t!("whats_new.star").into_owned();
    let github = text.find(NAME).map(|at| {
        (
            at..at + NAME.len(),
            gpui::HighlightStyle {
                color: Some(theme::signal().into()),
                ..gpui::HighlightStyle::default()
            },
        )
    });
    div()
        .id("whats-new-star")
        .debug_selector(|| "whats-new-star".to_owned())
        .a11y(gpui::Role::Link, text.clone())
        .key_stop()
        .cursor_pointer()
        .hover(Styled::underline)
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(StyledText::new(text).with_highlights(github))
        .on_click(|_, _, cx| super::update_page::open_url(build_info::SOURCE_URL, cx))
        .into_any_element()
}

pub(super) struct WhatsNewView {
    view: Entity<WhatsNewPage>,
    /// Tab that owns the page.
    pub(super) owner: super::pages::Owner,
    _events: Subscription,
}

/// Whether this process already decided about opening the page after an update (once, in the
/// first window that has the settings loaded).
#[derive(Default)]
struct StartupDone(bool);

impl Global for StartupDone {}

/// The version and channel to go by: this build's, or what a test pretends to be.
fn build(cx: &App) -> (String, Option<build_info::Channel>) {
    #[cfg(test)]
    if let Some(PretendBuild(version, channel)) = cx.try_global::<PretendBuild>() {
        return (version.clone(), *channel);
    }
    let _ = cx;
    (build_info::VERSION.to_string(), build_info::built_channel())
}

/// Tests run as a dev build; this makes What's new behave as in a release of `.0`.
#[cfg(test)]
struct PretendBuild(String, Option<build_info::Channel>);

#[cfg(test)]
impl Global for PretendBuild {}

impl Workspace {
    /// Whether the active tab is showing What's new.
    pub(super) fn whats_new_open(&self) -> bool {
        self.pages
            .whats_new
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Opens the page in a new tab (or the tab that already has it, showing `mode`).
    pub(crate) fn open_whats_new(
        &mut self,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.pages.whats_new.as_ref().map(|p| p.owner.clone());
        let (version, _) = build(cx);
        // The notice says the rest; the page itself is open now.
        self.pages.updated_notice = None;
        if let Mode::Available(release) = &mode {
            // Read before installing: after restarting into it, only the notice says so.
            let previewed = release.version.clone();
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.whats_new_previewed = Some(previewed), cx);
            });
        }
        let view = cx.new(|cx| WhatsNewPage::new(mode, version, cx));
        let events = cx.subscribe_in(&view, window, Self::on_whats_new_event);
        if !self.go_to_page(existing.as_ref(), window, cx) {
            self.open_page_tab(window, cx);
        }
        let owner = existing.unwrap_or_else(|| self.owner_here(true, cx));
        self.pages.whats_new = Some(WhatsNewView {
            view,
            owner,
            _events: events,
        });
        if let Some(focus) = self.whats_new_focus(cx) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn whats_new_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.pages
            .whats_new
            .as_ref()
            .map(|p| p.view.focus_handle(cx))
    }

    pub(super) fn close_whats_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.pages.whats_new.take() {
            self.dismiss_page(&page.owner, window, cx);
        }
    }

    fn on_whats_new_event(
        &mut self,
        _: &Entity<WhatsNewPage>,
        event: &WhatsNewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WhatsNewEvent::Close => self.close_whats_new(window, cx),
        }
    }

    /// Called before paint: closes the page once its tab is gone or has navigated elsewhere.
    pub(super) fn whats_new_follow_navigation(&mut self, cx: &App) {
        if self
            .pages
            .whats_new
            .as_ref()
            .is_some_and(|page| !self.owner_alive(&page.owner, cx))
        {
            self.pages.whats_new = None;
        }
    }

    /// Once per run, as soon as the settings are loaded: after an update, opens the page for a
    /// version with highlights and otherwise shows the notice that opens it (and remembers the
    /// version either way).
    pub(super) fn whats_new_on_startup(window: &Window, cx: &mut Context<Self>) {
        if cx.try_global::<StartupDone>().is_some_and(|d| d.0) {
            return;
        }
        let store = SettingsStore::global(cx);
        let (seen, previewed, first_run, auto) = {
            let store = store.read(cx);
            if !store.loaded {
                return;
            }
            let s = &store.settings;
            (
                s.whats_new_seen.clone(),
                s.whats_new_previewed.clone(),
                store.first_run,
                s.whats_new_auto,
            )
        };
        cx.set_global(StartupDone(true));
        let (version, channel) = build(cx);
        let decision = whats_new::on_startup(seen.as_deref(), first_run, &version, channel, auto);
        if decision == Startup::Nothing {
            return;
        }
        let recorded = version.clone();
        store.update(cx, |s, cx| {
            s.update(|st| st.whats_new_seen = Some(recorded), cx);
        });
        if decision != Startup::Show {
            return;
        }
        // Only now, after an update: reads the changelog.
        let how = whats_new::show_as(
            whats_new::highlights_since(seen.as_deref(), &version),
            previewed.as_deref() == Some(version.as_str()),
        );
        // After this frame, so the restored tabs are in place first.
        cx.defer_in(window, move |this, window, cx| {
            if how == Startup::Show {
                this.open_whats_new(Mode::Updated { seen }, window, cx);
            } else {
                this.pages.updated_notice = Some(UpdatedNotice { version, seen });
                cx.notify();
            }
        });
    }

    /// The corner notice after an update that didn't open the page ("Updated to 0.12.1 · See
    /// what changed"): its button opens the page, its × closes it. Not over the welcome page's
    /// note or a newer update's notice.
    pub(super) fn render_updated_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.pages.updated_notice.as_ref()?;
        if self.pages.welcome_tip || UpdateState::has_news(cx) {
            return None;
        }
        let title = t!("whats_new.notice_title", version = notice.version).into_owned();
        let seen = notice.seen.clone();
        let workspace = cx.weak_entity();
        let open = super::update_page::button(
            "updated-notice-open",
            t!("whats_new.notice_open"),
            true,
            move |_, window, cx| {
                let seen = seen.clone();
                let _ = workspace.update(cx, |ws, cx| {
                    ws.open_whats_new(Mode::Updated { seen }, window, cx);
                });
            },
        );
        let workspace = cx.weak_entity();
        let close = crate::components::IconButton::new(
            "updated-notice-close",
            Icon::Close,
            t!("palette.hint_close"),
        )
        .size(crate::components::IconButtonSize::Medium)
        .quiet()
        .into_div()
        .on_click(move |_, _, cx| {
            let _ = workspace.update(cx, |ws, cx| {
                ws.pages.updated_notice = None;
                cx.notify();
            });
        });
        Some(crate::motion::corner_card(
            div()
                .id("updated-notice")
                .debug_selector(|| "updated-notice".to_owned())
                .a11y(gpui::Role::Dialog, title.clone())
                .occlude()
                .w_full()
                .p(theme::s_16())
                .flex()
                .flex_col()
                .gap(theme::s_12())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_float())
                .text_size(theme::fs_13())
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_12())
                        .child(
                            svg()
                                .path(Icon::Bolt.path())
                                .flex_none()
                                .mt(theme::s_2())
                                .size(theme::icon())
                                .text_color(theme::signal()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::fs_14())
                                .font_weight(theme::FW_STRONG)
                                .child(title),
                        )
                        .child(close),
                )
                .child(div().flex().justify_end().child(open))
                .with_animation("updated-notice-appear", crate::motion::enter(), |el, t| {
                    crate::motion::slide_in(el, t, 0., crate::motion::SLIDE)
                }),
        ))
    }

    /// Runs as a release build of `version` and lets startup decide again, as on a new run.
    #[cfg(test)]
    pub(crate) fn pretend_build_for_test(
        version: &str,
        channel: Option<build_info::Channel>,
        cx: &mut App,
    ) {
        cx.set_global(PretendBuild(version.to_string(), channel));
        cx.set_global(StartupDone(false));
    }

    #[cfg(test)]
    pub(crate) fn whats_new_for_test(&self) -> Option<Entity<WhatsNewPage>> {
        self.pages.whats_new.as_ref().map(|p| p.view.clone())
    }

    /// What's new page for the content area, or `None` when closed.
    pub(super) fn render_whats_new_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self
            .pages
            .whats_new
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
            .children(Self::page_lead(cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .px(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Bolt.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("whats_new.title").into_owned()),
                    ),
            )
            .child(super::drag_area("whats-new-drag", cx).flex_1().h_full())
            .children(Self::page_caption(window, cx));
        Some(
            div()
                .id("whats-new-page")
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
}
