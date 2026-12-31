use std::{
    borrow::Cow,
    sync::{Arc, LazyLock},
};

use anyhow::Context as _;
use gpui_kit::{
    App, Background, Font, FontFallbacks, FontFeatures, Global, Hsla, Rems,
    component::{Colorize as _, Theme, ThemeMode},
    font, linear_color_stop, linear_gradient, px, rems, rgb,
};

use foil_project::session::ChannelId;
use foil_registry::packs::Colors;

const BASE_SIZE: f32 = 16.;
pub(crate) const BODY: &str = "Pretendard";
pub(crate) const TITLE: &str = "Plus Jakarta Sans";
pub(crate) const MONO: &str = "JetBrains Mono";

// Text sizes measured from Studio Pro 8.1.1 (ink heights of Hangul and Latin digits at 2x).
/// Captions above toolbar values and ruler beat numbers.
pub(crate) const CAPTION_SIZE: Rems = unit(10.);
/// Ruler bar numbers.
pub(crate) const RULER_TEXT_SIZE: Rems = unit(11.);
/// Captions under bottom bar values (박자, 템포, 퍼포먼스).
pub(crate) const BAR_CAPTION_SIZE: Rems = unit(11.5);
pub(crate) const LABEL_SIZE: Rems = unit(11.);
/// Panel, list, button and menu text.
pub(crate) const BODY_SIZE: Rems = unit(12.);
/// Bottom bar values (4/4, 120.00, 44.1 kHz, locators).
pub(crate) const VALUE_SIZE: Rems = unit(13.);
/// Main transport time display.
pub(crate) const DISPLAY_SIZE: Rems = unit(18.);
pub(crate) const TOOLBAR_ICON_SIZE: Rems = unit(18.);
pub(crate) const TOOLBAR_CONTROL_RADIUS: Rems = unit(6.);
pub(crate) const BROWSER_TITLE_SIZE: Rems = unit(15.);
const CONTROL_RADIUS: Rems = unit(4.);
const OVERLAY_RADIUS: Rems = unit(8.);

pub(crate) const fn unit(n: f32) -> Rems {
    rems(n / BASE_SIZE)
}

pub(crate) fn body_font() -> Font {
    // Text that changes only the family inherits this: the title and mono faces have no Korean.
    static FALLBACKS: LazyLock<FontFallbacks> =
        LazyLock::new(|| FontFallbacks::from_fonts(vec![BODY.to_owned()]));
    Font {
        fallbacks: Some(FALLBACKS.clone()),
        ..font(BODY)
    }
}

/// Body font with tabular figures: Studio Pro shows positions and tempo in its proportional UI face,
/// and fixed-width digits keep running counters from shifting.
pub(crate) fn numeric_font() -> Font {
    static FEATURES: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
    Font {
        features: FEATURES.clone(),
        ..body_font()
    }
}

// macOS picks a weight by file and never moves the axis of a variable font, so the face that
// appears in several weights has a file for each.
const FONT_ASSETS: &[(&str, &[u8])] = &[
    (
        "PlusJakartaSans[wght].ttf",
        include_bytes!("../assets/fonts/plusjakartasans/PlusJakartaSans[wght].ttf"),
    ),
    (
        "JetBrainsMono[wght].ttf",
        include_bytes!("../assets/fonts/jetbrainsmono/JetBrainsMono[wght].ttf"),
    ),
    (
        "Pretendard-Regular.otf",
        include_bytes!("../assets/fonts/pretendard/Pretendard-Regular.otf"),
    ),
    (
        "Pretendard-Medium.otf",
        include_bytes!("../assets/fonts/pretendard/Pretendard-Medium.otf"),
    ),
    (
        "Pretendard-SemiBold.otf",
        include_bytes!("../assets/fonts/pretendard/Pretendard-SemiBold.otf"),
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
    /// Bright value text in the toolbar and bottom bar.
    pub(crate) value: Hsla,
    /// Captions under or above values.
    pub(crate) caption: Hsla,
    pub(crate) secondary: Hsla,
    pub(crate) faint: Hsla,
    pub(crate) header: Hsla,
    pub(crate) browser_tab_rule: Hsla,
    pub(crate) browser_tab_highlight: Hsla,
    pub(crate) browser_tab_separator: Hsla,
    pub(crate) ruler: Hsla,
    pub(crate) ruler_rule: Hsla,
    pub(crate) overview: Hsla,
    pub(crate) overview_edge: Hsla,
    pub(crate) header_edge: Hsla,
    pub(crate) header_rule: Hsla,
    pub(crate) arrange_strip: Hsla,
    pub(crate) arrange_strip_divider: Hsla,
    pub(crate) arrange_scroll_thumb: Hsla,
    pub(crate) arrange_zoom_track: Hsla,
    pub(crate) lane: Hsla,
    pub(crate) grid_subdivision: Hsla,
    pub(crate) grid_beat: Hsla,
    pub(crate) grid_bar: Hsla,
    pub(crate) playhead: Hsla,
    pub(crate) tool_selected: Hsla,
    pub(crate) toolbar_icon: Hsla,
    pub(crate) tool_selected_icon: Hsla,
    pub(crate) toolbar_caret: Hsla,
    pub(crate) gutter: Hsla,
    pub(crate) gutter_edge: Hsla,
    pub(crate) gutter_grip: Hsla,
    pub(crate) footer: Hsla,
    /// Fill and bottom highlight of toolbar and bottom bar groups.
    pub(crate) group: Hsla,
    pub(crate) group_highlight: Hsla,
    pub(crate) transport: Hsla,
    pub(crate) transport_gradient: Background,
    pub(crate) transport_highlight: Hsla,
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
    pub(crate) browser_tree: Hsla,
    pub(crate) browser_pool: Hsla,
    pub(crate) browser_card: Hsla,
    pub(crate) console_strip_selected: Hsla,
    pub(crate) console_pan_well: Hsla,
    pub(crate) console_pan_marker: Hsla,
    pub(crate) fader_grip: Hsla,
    pub(crate) fader_cap: Hsla,
    pub(crate) fader_track: Hsla,
    pub(crate) track_header: Hsla,
    pub(crate) track_header_selected: Hsla,
    pub(crate) track_header_button: Hsla,
    pub(crate) track_header_button_selected: Hsla,
    pub(crate) track_header_button_idle: Hsla,
    pub(crate) track_header_route: Hsla,
    pub(crate) editor_track_header: Hsla,
    pub(crate) editor_scale: Hsla,
    pub(crate) settings_chrome: Hsla,
    pub(crate) settings_page: Hsla,
    pub(crate) settings_group: Hsla,
    pub(crate) settings_field: Hsla,
    pub(crate) settings_readout: Hsla,
    pub(crate) settings_selection: Hsla,
    pub(crate) settings_selection_text: Hsla,
    pub(crate) piano_background: Hsla,
    pub(crate) piano_part: Hsla,
    pub(crate) piano_part_stripe: Hsla,
    pub(crate) piano_controller_part: Hsla,
    pub(crate) piano_natural_key: Hsla,
    pub(crate) piano_accidental_key: Hsla,
    pub(crate) piano_key_line: Hsla,
    pub(crate) piano_key_label: Hsla,
    pub(crate) settings_button: Hsla,
    pub(crate) settings_button_disabled: Hsla,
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
            ChannelId::Reverb
            | ChannelId::Delay
            | ChannelId::Master
            | ChannelId::Mastering
            | ChannelId::Fx(_)
            | ChannelId::Group(_) => {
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
    value: color(0xF0F2F2),
    caption: color(0xBDBFC1),
    secondary: color(0xA5A6A7),
    faint: color(0x777B7F),
    header: color(0x272A2D),
    browser_tab_rule: color(0x3B3F42),
    browser_tab_highlight: color(0x4C5156),
    browser_tab_separator: color(0x212325),
    ruler: color(0x2B2D2F),
    ruler_rule: color(0x1E2023),
    overview: color(0x3B3F43),
    overview_edge: color(0x43464B),
    header_edge: color(0x323438),
    header_rule: color(0x0F0F0F),
    arrange_strip: color(0x26282B),
    arrange_strip_divider: color(0x222426),
    arrange_scroll_thumb: color(0x5B5E62),
    arrange_zoom_track: color(0x6B6E71),
    lane: color(0x26282A),
    grid_subdivision: color(0x2E3133),
    grid_beat: color(0x36393C),
    grid_bar: color(0x414447),
    playhead: color(0xB2B2B2),
    tool_selected: color(0x0069CC),
    toolbar_icon: color(0xCBCBCB),
    tool_selected_icon: color(0xFFFFFF),
    toolbar_caret: color(0x8E8F91),
    gutter: color(0x212325),
    gutter_edge: color(0x0A0C0D),
    gutter_grip: color(0x3C678E),
    footer: color(0x373A3D),
    group: color(0x323538),
    group_highlight: color(0x585B5D),
    transport: color(0x1A1D23),
    transport_gradient: linear_gradient(
        180.,
        linear_color_stop(color(0x14161A), 0.),
        linear_color_stop(color(0x1C2025), 1.),
    ),
    transport_highlight: color(0x5A5E61),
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
    browser_tree: color(0x26282B),
    browser_pool: color(0x2B2D2F),
    browser_card: color(0x34383B),
    console_strip_selected: color(0x5F656B),
    console_pan_well: color(0x1C1C1C),
    console_pan_marker: color(0x68C2E5),
    fader_grip: color(0x55595D),
    fader_cap: color(0xCAD0D3),
    fader_track: color(0x53565A),
    track_header: color(0x3B3F43),
    track_header_selected: color(0x565B61),
    track_header_button: color(0x4D4F53),
    track_header_button_selected: color(0x3B3E42),
    track_header_button_idle: color(0x25282B),
    track_header_route: color(0x494D53),
    editor_track_header: color(0x222325),
    editor_scale: color(0x151718),
    settings_chrome: color(0x1B1E20),
    settings_page: color(0x2B2D2F),
    settings_group: color(0x333639),
    settings_field: color(0x2B2E30),
    settings_readout: color(0x3D3F42),
    settings_selection: color(0x0069CC),
    settings_selection_text: color(0xFFFFFF),
    piano_background: color(0x212325),
    piano_part: color(0x292D31),
    piano_part_stripe: color(0x232527),
    piano_controller_part: color(0x26282B),
    piano_natural_key: color(0xEEF0F1),
    piano_accidental_key: color(0x272B2D),
    piano_key_line: color(0xA1A6AA),
    piano_key_label: color(0x202428),
    settings_button: color(0x3B3F43),
    settings_button_disabled: color(0x35373A),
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
    value: color(0x111318),
    caption: color(0x3D4352),
    secondary: color(0x525969),
    faint: color(0x8A91A0),
    header: color(0xE6E8EC),
    browser_tab_rule: color(0xB4BAC6),
    browser_tab_highlight: color(0xF7F8F9),
    browser_tab_separator: color(0x9CA3B0),
    ruler: color(0xE6E8EC),
    ruler_rule: color(0xCDD1D9),
    overview: color(0xD5D9E0),
    overview_edge: color(0xE6E8EC),
    header_edge: color(0xF2F3F5),
    header_rule: color(0xB4BAC6),
    arrange_strip: color(0xE6E8EC),
    arrange_strip_divider: color(0xCDD1D9),
    arrange_scroll_thumb: color(0x8A91A0),
    arrange_zoom_track: color(0x727A89),
    lane: color(0xF2F3F5),
    grid_subdivision: color(0xE6E8EC),
    grid_beat: color(0xCDD1D9),
    grid_bar: color(0xB4BAC6),
    playhead: color(0x1B1E26),
    tool_selected: color(0xD0D5DE),
    toolbar_icon: color(0x3D4352),
    tool_selected_icon: color(0x111318),
    toolbar_caret: color(0x525969),
    gutter: color(0xD5D9E0),
    gutter_edge: color(0xB4BAC6),
    gutter_grip: color(0x525969),
    footer: color(0xE6E8EC),
    group: color(0xF7F8F9),
    group_highlight: color(0xFFFFFF),
    transport: color(0xD5D9E0),
    transport_gradient: linear_gradient(
        180.,
        linear_color_stop(color(0xF7F8F9), 0.),
        linear_color_stop(color(0xE0E3E8), 1.),
    ),
    transport_highlight: color(0xFFFFFF),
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
    browser_tree: color(0xF2F3F5),
    browser_pool: color(0xF7F8F9),
    browser_card: color(0xE6E8EC),
    console_strip_selected: color(0xC5CAD3),
    console_pan_well: color(0xD5D9E0),
    console_pan_marker: color(0x245FCA),
    fader_grip: color(0x727883),
    fader_cap: color(0xF7F8F9),
    fader_track: color(0xB4BAC6),
    track_header: color(0xE6E8EC),
    track_header_selected: color(0xD0D5DE),
    track_header_button: color(0xF7F8F9),
    track_header_button_selected: color(0xE6E8EC),
    track_header_button_idle: color(0x525969),
    track_header_route: color(0xF7F8F9),
    editor_track_header: color(0xE6E8EC),
    editor_scale: color(0xD5D9E0),
    settings_chrome: color(0xF2F3F5),
    settings_page: color(0xE6E8EC),
    settings_group: color(0xF7F8F9),
    settings_field: color(0xF2F3F5),
    settings_readout: color(0xE1E4E9),
    settings_selection: color(0x245FCA),
    settings_selection_text: color(0xFFFFFF),
    piano_background: color(0xE5E8EB),
    piano_part: color(0xF7F8F9),
    piano_part_stripe: color(0xE8EDF2),
    piano_controller_part: color(0xF2F4F6),
    piano_natural_key: color(0xF7F8F9),
    piano_accidental_key: color(0x343942),
    piano_key_line: color(0x9EA6AE),
    piano_key_label: color(0x1B1E26),
    settings_button: color(0xDCE0E5),
    settings_button_disabled: color(0xE6E8EC),
});

pub(crate) fn dark(cx: &App) -> bool {
    Theme::global(cx).is_dark()
}

fn built_in(dark: bool) -> Palette {
    if dark { *DARK } else { *LIGHT }
}

struct Active {
    dark: bool,
    colors: Option<Colors>,
    palette: Palette,
}

impl Global for Active {}

pub(crate) fn palette(cx: &App) -> Palette {
    let dark = dark(cx);
    cx.try_global::<Active>()
        .filter(|active| active.dark == dark)
        .map_or_else(|| built_in(dark), |active| active.palette)
}

/// Whether this mode and these pack colors are the ones in use.
pub(crate) fn is_active(dark: bool, colors: Option<Colors>, cx: &App) -> bool {
    cx.try_global::<Active>()
        .is_some_and(|active| (active.dark, active.colors) == (dark, colors))
}

impl Palette {
    /// Panels and the bottom bar share one surface in both built-in palettes.
    fn customized(mut self, colors: &Colors) -> Self {
        for (slot, value) in [
            (&mut self.bg, colors.bg),
            (&mut self.panel, colors.panel),
            (&mut self.footer, colors.panel),
            (&mut self.control, colors.control),
            (&mut self.hairline, colors.hairline),
            (&mut self.outline, colors.outline),
        ] {
            if let Some(value) = value {
                *slot = color(value);
            }
        }
        self
    }
}

fn contrast(a: Hsla, b: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = color.to_rgb();
        let [r, g, b] = [color.r, color.g, color.b].map(|channel| {
            if channel <= 0.040_45 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The surface token on which these colors would hide text, signals or control edges.
/// Pairs that the built-in palette already draws fainter only have to match it.
pub(crate) fn unreadable(dark: bool, colors: &Colors) -> Option<&'static str> {
    let base = built_in(dark);
    let custom = base.customized(colors);
    let inks = [
        (base.text, 4.5),
        (base.value, 4.5),
        (base.caption, 4.5),
        (base.secondary, 4.5),
        (base.accent, 3.),
        (base.ink, 3.),
        (base.ok, 3.),
        (base.warn, 3.),
        (base.danger, 3.),
        (base.solo, 3.),
    ];
    let worse = |before: [Hsla; 2], after: [Hsla; 2], minimum: f32| {
        let allowed = minimum.min(contrast(before[0], before[1]));
        // Colors make a round trip through HSL.
        contrast(after[0], after[1]) < allowed - 0.005
    };
    [
        ("--bg", base.bg, custom.bg),
        ("--panel", base.panel, custom.panel),
        ("--control", base.control, custom.control),
    ]
    .into_iter()
    .find(|(_, before, after)| {
        inks.iter()
            .any(|&(ink, minimum)| worse([ink, *before], [ink, *after], minimum))
    })
    .map(|(token, ..)| token)
    .or_else(|| {
        worse(
            [base.outline, base.panel],
            [custom.outline, custom.panel],
            1.2,
        )
        .then_some("--outline")
    })
}

pub(crate) fn change(dark: bool, colors: Option<Colors>, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);
    let base = built_in(dark);
    let p = colors.map_or(base, |colors| base.customized(&colors));
    cx.set_global(Active {
        dark,
        colors,
        palette: p,
    });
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
        colors.table = p.panel;
        colors.table_head = p.well;
        colors.table_head_foreground = p.secondary;
        colors.table_hover = p.hover;
        colors.link = p.text;
        colors.link_hover = p.value;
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

#[cfg(test)]
mod tests {
    use super::{Colors, unreadable};

    #[test]
    fn pack_colors_must_keep_text_and_controls_visible() {
        for dark in [true, false] {
            assert_eq!(unreadable(dark, &Colors::default()), None);
        }
        let panel = |value| Colors {
            panel: Some(value),
            ..Colors::default()
        };
        // The dark palette's secondary text color.
        assert_eq!(unreadable(true, &panel(0xA5A6A7)), Some("--panel"));
        // A darker panel swallows the built-in outline unless the pack changes it too.
        assert_eq!(unreadable(true, &panel(0x202226)), Some("--outline"));
        let outlined = Colors {
            outline: Some(0x3A3F45),
            ..panel(0x202226)
        };
        assert_eq!(unreadable(true, &outlined), None);
        assert_eq!(unreadable(false, &panel(0xFFFFFF)), None);
        assert_eq!(unreadable(false, &panel(0x808080)), Some("--panel"));
        let edgeless = Colors {
            outline: Some(0x373A3D),
            ..Colors::default()
        };
        assert_eq!(unreadable(true, &edgeless), Some("--outline"));
    }
}
