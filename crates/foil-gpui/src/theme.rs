use std::{borrow::Cow, sync::LazyLock};

use anyhow::Context as _;
use gpui_kit::{
    App, Font, FontFallbacks, Hsla, Rems,
    component::{Colorize as _, Theme, ThemeMode},
    font, px, rems, rgb,
};

use foil_project::session::ChannelId;

const BASE_SIZE: f32 = 16.;
pub(crate) const BODY: &str = "Geist";
pub(crate) const TITLE: &str = "Plus Jakarta Sans";
pub(crate) const KOREAN: &str = "Wanted Sans";
pub(crate) const MONO: &str = "JetBrains Mono";

pub(crate) const LABEL_SIZE: Rems = unit(12.);
pub(crate) const BODY_SIZE: Rems = unit(14.);
const CONTROL_RADIUS: Rems = unit(4.);
const OVERLAY_RADIUS: Rems = unit(8.);

pub(crate) const fn unit(n: f32) -> Rems {
    rems(n / BASE_SIZE)
}

pub(crate) fn body_font() -> Font {
    static FALLBACKS: LazyLock<FontFallbacks> =
        LazyLock::new(|| FontFallbacks::from_fonts(vec![KOREAN.to_owned()]));
    Font {
        fallbacks: Some(FALLBACKS.clone()),
        ..font(BODY)
    }
}

const FONT_ASSETS: &[(&str, &[u8])] = &[
    (
        "PlusJakartaSans[wght].ttf",
        include_bytes!("../assets/fonts/plusjakartasans/PlusJakartaSans[wght].ttf"),
    ),
    (
        "Geist[wght].ttf",
        include_bytes!("../assets/fonts/geist/Geist[wght].ttf"),
    ),
    (
        "JetBrainsMono[wght].ttf",
        include_bytes!("../assets/fonts/jetbrainsmono/JetBrainsMono[wght].ttf"),
    ),
    (
        "WantedSans-Regular.ttf",
        include_bytes!("../assets/fonts/wanted-sans/WantedSans-Regular.ttf"),
    ),
    (
        "WantedSans-Medium.ttf",
        include_bytes!("../assets/fonts/wanted-sans/WantedSans-Medium.ttf"),
    ),
    (
        "WantedSans-SemiBold.ttf",
        include_bytes!("../assets/fonts/wanted-sans/WantedSans-SemiBold.ttf"),
    ),
];

pub(crate) fn fonts(cx: &mut App) -> anyhow::Result<()> {
    let text = cx.text_system();
    for &(name, bytes) in FONT_ASSETS {
        text.add_fonts(vec![Cow::Borrowed(bytes)])
            .with_context(|| format!("Couldn’t register bundled font {name}"))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
#[non_exhaustive]
pub(crate) struct Palette {
    pub(crate) bg: Hsla,
    pub(crate) panel: Hsla,
    pub(crate) control: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) selected: Hsla,
    pub(crate) well: Hsla,
    pub(crate) hairline: Hsla,
    pub(crate) outline: Hsla,
    pub(crate) text: Hsla,
    pub(crate) secondary: Hsla,
    pub(crate) faint: Hsla,
    pub(crate) header: Hsla,
    pub(crate) ruler: Hsla,
    pub(crate) ruler_rule: Hsla,
    pub(crate) overview: Hsla,
    pub(crate) overview_edge: Hsla,
    pub(crate) header_edge: Hsla,
    pub(crate) header_rule: Hsla,
    pub(crate) lane: Hsla,
    pub(crate) grid_subdivision: Hsla,
    pub(crate) grid_beat: Hsla,
    pub(crate) grid_bar: Hsla,
    pub(crate) playhead: Hsla,
    pub(crate) tool_selected: Hsla,
    pub(crate) gutter: Hsla,
    pub(crate) gutter_edge: Hsla,
    pub(crate) gutter_grip: Hsla,
    pub(crate) section: Hsla,
    pub(crate) footer: Hsla,
    pub(crate) footer_group: Hsla,
    pub(crate) transport: Hsla,
    pub(crate) stopped: Hsla,
    pub(crate) console: Hsla,
    pub(crate) main_strip: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) on_accent: Hsla,
    pub(crate) ink: Hsla,
    pub(crate) ok: Hsla,
    pub(crate) warn: Hsla,
    pub(crate) solo: Hsla,
    pub(crate) danger: Hsla,
    pub(crate) on_signal: Hsla,
    pub(crate) on_danger: Hsla,
    tracks: &'static [(Hsla, Hsla); 8],
}

impl Palette {
    pub(crate) fn track(self, id: ChannelId) -> (Hsla, Hsla) {
        let slot = match id {
            ChannelId::Vocal => 0,
            ChannelId::Piano => 1,
            ChannelId::Strings => 2,
            ChannelId::Bass => 3,
            ChannelId::Drums => 4,
            ChannelId::Guitar => 5,
            ChannelId::Pad => 6,
            ChannelId::Harmony => 7,
            ChannelId::Track(id) => (id % 8) as usize,
            ChannelId::Reverb | ChannelId::Delay | ChannelId::Master | ChannelId::Fx(_) => {
                return (self.secondary, self.panel);
            }
        };
        self.tracks[slot]
    }
}

fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

static DARK_TRACKS: LazyLock<[(Hsla, Hsla); 8]> = LazyLock::new(|| {
    [
        (0xCD97C3, 0x2F2833),
        (0x8EC6DE, 0x253038),
        (0xC1A3ED, 0x2D2A3A),
        (0x7EC9BA, 0x223032),
        (0xD5A484, 0x302A29),
        (0xC7C989, 0x2E302A),
        (0x99A8C9, 0x272B34),
        (0xCF9AA1, 0x2F292E),
    ]
    .map(|(detail, bed)| (color(detail), color(bed)))
});

static LIGHT_TRACKS: LazyLock<[(Hsla, Hsla); 8]> = LazyLock::new(|| {
    [
        (0x92457E, 0xE3D7E2),
        (0x226780, 0xD1DDE2),
        (0x6A48A3, 0xDCD8E8),
        (0x246D61, 0xD1DEDD),
        (0x8B512B, 0xE2D9D5),
        (0x616622, 0xDBDCD3),
        (0x455C89, 0xD6DBE4),
        (0x914859, 0xE2D8DC),
    ]
    .map(|(detail, bed)| (color(detail), color(bed)))
});

static DARK: LazyLock<Palette> = LazyLock::new(|| Palette {
    bg: color(0x373A3D),
    panel: color(0x373A3D),
    control: color(0x313436),
    hover: color(0x424649),
    selected: color(0x484D50),
    well: color(0x232629),
    hairline: color(0x292D2F),
    outline: color(0x292D2F),
    text: color(0xD7D8D9),
    secondary: color(0xA5A6A7),
    faint: color(0x777B7F),
    header: color(0x272A2D),
    ruler: color(0x2B2D2F),
    ruler_rule: color(0x1E2023),
    overview: color(0x3B3F43),
    overview_edge: color(0x43464B),
    header_edge: color(0x323438),
    header_rule: color(0x0F0F0F),
    lane: color(0x26282A),
    grid_subdivision: color(0x2E3133),
    grid_beat: color(0x36393C),
    grid_bar: color(0x414447),
    playhead: color(0xB2B2B2),
    tool_selected: color(0x0069CC),
    gutter: color(0x212325),
    gutter_edge: color(0x0A0C0D),
    gutter_grip: color(0x3C678E),
    section: color(0x222325),
    footer: color(0x373A3D),
    footer_group: color(0x323538),
    transport: color(0x1A1D23),
    stopped: color(0x339CFF),
    console: color(0x26282B),
    main_strip: color(0x2E3236),
    accent: color(0x5B9DFF),
    on_accent: color(0x111318),
    ink: color(0x72ACFF),
    ok: color(0x3DD68C),
    warn: color(0xF5B83D),
    solo: color(0xFFDC45),
    danger: color(0xFF5C5C),
    on_signal: color(0x111318),
    on_danger: color(0x111318),
    tracks: &DARK_TRACKS,
});

static LIGHT: LazyLock<Palette> = LazyLock::new(|| Palette {
    bg: color(0xF2F3F5),
    panel: color(0xE6E8EC),
    control: color(0xF7F8F9),
    hover: color(0xDCDFE5),
    selected: color(0xD0D5DE),
    well: color(0xD5D9E0),
    hairline: color(0xCDD1D9),
    outline: color(0xB4BAC6),
    text: color(0x1B1E26),
    secondary: color(0x525969),
    faint: color(0x8A91A0),
    header: color(0xE6E8EC),
    ruler: color(0xE6E8EC),
    ruler_rule: color(0xCDD1D9),
    overview: color(0xD5D9E0),
    overview_edge: color(0xE6E8EC),
    header_edge: color(0xF2F3F5),
    header_rule: color(0xB4BAC6),
    lane: color(0xF2F3F5),
    grid_subdivision: color(0xE6E8EC),
    grid_beat: color(0xCDD1D9),
    grid_bar: color(0xB4BAC6),
    playhead: color(0x1B1E26),
    tool_selected: color(0xD0D5DE),
    gutter: color(0xD5D9E0),
    gutter_edge: color(0xB4BAC6),
    gutter_grip: color(0x525969),
    section: color(0xD5D9E0),
    footer: color(0xE6E8EC),
    footer_group: color(0xF7F8F9),
    transport: color(0xD5D9E0),
    stopped: color(0x245FCA),
    console: color(0xE6E8EC),
    main_strip: color(0xD5D9E0),
    accent: color(0x245FCA),
    on_accent: color(0xF7F8F9),
    ink: color(0x174DA6),
    ok: color(0x1E9E62),
    warn: color(0xC98A0B),
    solo: color(0xF3CB22),
    danger: color(0xB62D38),
    on_signal: color(0x111318),
    on_danger: color(0xF7F8F9),
    tracks: &LIGHT_TRACKS,
});

pub(crate) fn dark(cx: &App) -> bool {
    Theme::global(cx).is_dark()
}

pub(crate) fn palette(cx: &App) -> Palette {
    if dark(cx) { *DARK } else { *LIGHT }
}

pub(crate) fn change(dark: bool, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);
    let p = palette(cx);
    Theme::update(cx, |theme| {
        theme.font_family = BODY.into();
        theme.font_size = px(BASE_SIZE);
        theme.mono_font_family = MONO.into();
        theme.mono_font_size = LABEL_SIZE.to_pixels(theme.font_size);
        theme.radius = CONTROL_RADIUS.to_pixels(theme.font_size);
        theme.radius_lg = OVERLAY_RADIUS.to_pixels(theme.font_size);

        let colors = &mut theme.colors;
        colors.background = p.bg;
        colors.foreground = p.text;
        colors.border = p.outline;
        colors.input = p.outline;
        colors.ring = p.accent;
        colors.caret = p.text;
        colors.selection = p.selected;
        colors.muted = p.well;
        colors.muted_foreground = p.secondary;
        colors.accent = p.hover;
        colors.accent_foreground = p.text;
        colors.secondary = p.control;
        colors.secondary_foreground = p.text;
        colors.secondary_hover = p.hover;
        colors.secondary_active = p.selected;

        // Kit's checked controls share `primary`; only the primary command is blue.
        colors.primary = p.selected;
        colors.primary_foreground = p.text;
        colors.primary_hover = p.hover;
        colors.primary_active = p.selected;
        colors.button = p.control;
        colors.button_foreground = p.text;
        colors.button_hover = p.hover;
        colors.button_active = p.selected;
        colors.button_secondary = p.control;
        colors.button_secondary_foreground = p.text;
        colors.button_secondary_hover = p.hover;
        colors.button_secondary_active = p.selected;
        colors.button_primary = p.accent;
        colors.button_primary_foreground = p.on_accent;
        colors.button_primary_hover = p.accent.mix_oklab(p.ink, 0.4);
        colors.button_primary_active = p.accent.mix_oklab(p.ink, 0.8);

        colors.title_bar = p.panel;
        colors.title_bar_border = p.hairline;
        colors.status_bar = p.footer;
        colors.status_bar_border = p.hairline;
        colors.sidebar = p.panel;
        colors.sidebar_border = p.hairline;
        colors.sidebar_foreground = p.text;
        colors.popover = p.panel;
        colors.popover_foreground = p.text;
        colors.tab = p.panel;
        colors.tab_bar = p.panel;
        colors.tab_bar_segmented = p.control;
        colors.tab_foreground = p.secondary;
        colors.tab_active = p.selected;
        colors.tab_active_foreground = p.text;
        colors.list = p.panel;
        colors.list_hover = p.hover;
        colors.list_active = p.selected;
        colors.list_active_border = p.secondary;
        colors.scrollbar = p.well;
        colors.scrollbar_thumb = p.outline;
        colors.scrollbar_thumb_hover = p.secondary;
        colors.slider_bar = p.well;
        colors.slider_thumb = p.text;
        colors.success = p.ok;
        colors.success_foreground = p.on_signal;
        colors.warning = p.warn;
        colors.warning_foreground = p.on_signal;
        colors.danger = p.danger;
        colors.danger_foreground = p.on_danger;

        // Replace built-in gradients as well as their representative colors.
        theme.tokens = theme.colors.into();
    });
}
