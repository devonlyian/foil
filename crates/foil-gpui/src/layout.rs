use crate::timeline::globals::{GlobalTracks, Lane};

pub(crate) const AUTOMATION_LANE_HEIGHT: f32 = 96.;
/// Marker and signature rows of the global tracks.
pub(crate) const GLOBAL_ROW_HEIGHT: f32 = 24.;
/// The tempo row shrinks towards its minimum before the global rows scroll.
pub(crate) const GLOBAL_TEMPO_HEIGHT: f32 = 96.;
pub(crate) const GLOBAL_TEMPO_MIN_HEIGHT: f32 = 64.;
pub(crate) const WINDOW_WIDTH: f32 = 1280.;
pub(crate) const WINDOW_HEIGHT: f32 = 800.;
pub(crate) const MIN_WINDOW_WIDTH: f32 = 640.;
pub(crate) const MIN_WINDOW_HEIGHT: f32 = 480.;
pub(crate) const TITLE_HEIGHT: f32 = 36.;
pub(crate) const TOOLBAR_HEIGHT: f32 = 80. - TITLE_HEIGHT;
pub(crate) const TRANSPORT_HEIGHT: f32 = 48.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiveColumns {
    Three,
    Two,
    One,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LiveLayout {
    pub(crate) columns: LiveColumns,
    pub(crate) setlist: f32,
    pub(crate) height: f32,
    pub(crate) footer: f32,
}

impl LiveLayout {
    pub(crate) fn new(width: f32, height: f32) -> Self {
        let (columns, setlist, footer) = if width >= 1120. {
            (LiveColumns::Three, 240., TRANSPORT_HEIGHT)
        } else if width >= 768. {
            (LiveColumns::Two, 200., TRANSPORT_HEIGHT)
        } else {
            (LiveColumns::One, width, 88.)
        };
        Self {
            columns,
            setlist,
            height,
            footer,
        }
    }
}
pub(crate) const FOOTER_MARGIN: f32 = 5.5;
pub(crate) const FOOTER_GROUP_GAP: f32 = 11.;
pub(crate) const TRANSPORT_PANEL_HEIGHT: f32 = TRANSPORT_HEIGHT - 4.;
pub(crate) const TRANSPORT_PANEL_WIDTH: f32 = 474.;
pub(crate) const TRANSPORT_POSITION_WIDTH: f32 = 148.;
pub(crate) const TRANSPORT_BUTTON_WIDTH: f32 = 34.;
pub(crate) const TRANSPORT_COMPACT_BUTTON_WIDTH: f32 = 28.;
pub(crate) const TRANSPORT_NARROW_BUTTON_WIDTH: f32 = 24.;
pub(crate) const FOOTER_TEMPO_WIDTH: f32 = 88.;
pub(crate) const FOOTER_OUTPUT_WIDTH: f32 = 95.;
pub(crate) const FOOTER_OUTPUT_WITH_BUTTON_WIDTH: f32 = 115.;
pub(crate) const GUTTER: f32 = 9.;
/// Studio Pro's gutter before the right-hand browser is 1 pt wider than the others.
pub(crate) const SIDE_GUTTER: f32 = GUTTER + 1.;
/// Toolbar and bottom bar groups, excluding the 1 pt highlight below them.
pub(crate) const GROUP_HEIGHT: f32 = 39.;
pub(crate) const TOOLBAR_MARGIN: f32 = 5.5;
pub(crate) const TOOLBAR_GROUP_GAP: f32 = 7.;
// The group box's 1 pt highlight extends below its layout bounds.
pub(crate) const TOOLBAR_GROUP_BOTTOM_INSET: f32 = 6.;
pub(crate) const TOOLBAR_CONTROL_HEIGHT: f32 = 33.;
pub(crate) const TOOLBAR_ICON_BUTTON_WIDTH: f32 = 32.;
pub(crate) const TOOLBAR_SNAP_BUTTON_WIDTH: f32 = 30.;
pub(crate) const TOOLBAR_GRID_MIN_WIDTH: f32 = 64.;
/// Header rows of the side panel and mixer.
pub(crate) const PANEL_HEADER_HEIGHT: f32 = 30.;
/// The editor's track rail, waveform scale and default ruler interval in Studio Pro.
pub(crate) const EDITOR_TRACK_WIDTH: f32 = 220.;
pub(crate) const EDITOR_TRACK_MIN_WIDTH: f32 = 112.;
pub(crate) const EDITOR_TRACK_MARK_WIDTH: f32 = 13.;
pub(crate) const EDITOR_LEVEL_WIDTH: f32 = 30.;
pub(crate) const EDITOR_BEAT_WIDTH: f32 = 50.;
pub(crate) const PIANO_KEY_WIDTH: f32 = 90.;
pub(crate) const PIANO_KEY_ROW: f32 = 8.;
pub(crate) const PIANO_CONTROLLER_HEIGHT: f32 = 60.;
pub(crate) const PIANO_CONTROLLER_FRACTION: f32 = 0.24;
pub(crate) const PIANO_CONTROLLER_TAB_HEIGHT: f32 = 18.;
pub(crate) const PIANO_LANE_TABS_MIN_WIDTH: f32 = 360.;
pub(crate) const BROWSER_TAB_WIDTH: f32 = 33.5;
pub(crate) const BROWSER_TAB_GAP: f32 = 5.5;
/// An icon tab, the overflow button and the close button of the side panel's header.
pub(crate) const PANEL_TAB_WIDTH: f32 = 24.;
/// A titled extension tab in the same header.
pub(crate) const TOOL_TAB_WIDTH: f32 = 96.;
const BROWSER_GROUP_WIDTH: f32 = 5. * BROWSER_TAB_WIDTH + 4. * BROWSER_TAB_GAP;
/// Room the header keeps for the panel's left and right edges.
const PANEL_HEADER_EDGE: f32 = 2.;
pub(crate) const BROWSER_SEARCH_HEIGHT: f32 = 28.;
pub(crate) const BROWSER_INSET: f32 = 8.;
pub(crate) const BROWSER_BAR_HEIGHT: f32 = 22.;
pub(crate) const BROWSER_ROW_HEIGHT: f32 = 22.;
pub(crate) const BROWSER_TREE_INDENT: f32 = 12.;
pub(crate) const BROWSER_INFO_HEIGHT: f32 = 140.;
pub(crate) const BROWSER_POOL_INFO_HEIGHT: f32 = 150.;
pub(crate) const BROWSER_WAV_INFO_HEIGHT: f32 = 208.;
pub(crate) const BROWSER_CARD_HEIGHT: f32 = 60.;
pub(crate) const BROWSER_CARD_GAP: f32 = 10.;
/// Loop strip, ticks and the 2 pt rule that separates the time header from the lanes.
/// Studio Pro's vertical lane scroller between the timeline and the arrange frame.
pub(crate) const LANE_SCROLL_WIDTH: f32 = 16.;
pub(crate) const RULER_HEIGHT: f32 = 32.;
pub(crate) const RULER_TICKS_HEIGHT: f32 = 24.;
pub(crate) const RULER_RULE_HEIGHT: f32 = 2.;
pub(crate) const RULER_STRIP_HEIGHT: f32 = RULER_HEIGHT - RULER_TICKS_HEIGHT - RULER_RULE_HEIGHT;
/// Fixed strip below the Arrange lanes for track height, scrolling and zoom.
pub(crate) const ARRANGE_STRIP_HEIGHT: f32 = 17.;
pub(crate) const MIN_MIX_STRIPS: f32 = 208.;
pub(crate) const MIX_STRIP_WIDTH: f32 = 88.;
pub(crate) const MIX_OVERVIEW_HEIGHT: f32 = 32.;
/// Studio console's channel list, excluding the unsupported I/O and instrument panes.
pub(crate) const MIX_CHANNEL_LIST_WIDTH: f32 = 198.;
pub(crate) const MIX_RACK_HEADER: f32 = 24.;
pub(crate) const MIX_NAME_HEIGHT: f32 = 18.;
pub(crate) const INSPECTOR_CHANNEL_HEIGHT: f32 = 320.;
const CONTENT_TOP: f32 = TITLE_HEIGHT + TOOLBAR_HEIGHT + GUTTER;
const CONTENT_BOTTOM: f32 = TRANSPORT_HEIGHT + GUTTER;
const STUDIO_MIN_WIDTH: f32 = 1000.;
const STUDIO_MIN_HEIGHT: f32 = 732.;
const INSPECTOR_WIDTH: f32 = 200.;
const TRACK_HEADER_WIDTH: f32 = 255.;
const BROWSER_WIDTH: f32 = 370.;
const INLINE_SIDE_WIDTH: f32 = 1120.;
const COMPACT_TRANSPORT_WIDTH: f32 = 1280.;
const WIDE_WIDTH: f32 = 1680.;
const NARROW_HEADER_WIDTH: f32 = 768.;
const SIDE_BAND_WINDOW_HEIGHT: f32 = 1200.;
const SIDE_BAND_HEIGHT: f32 = 256.;
const OVERVIEW_HEIGHT: f32 = 32.;
const MIN_TIMELINE: f32 = 400.;
const MIN_UPPER: f32 = 240.;
const MIN_INSPECTOR: f32 = 160.;
const MIN_RIGHT: f32 = 312.;
const MIN_DOCK: f32 = 23.;
const DEFAULT_DOCK: f32 = 423.;
const DOCK_FRACTION: f32 = 0.57;
const FOIL_MIN_DOCK: f32 = 240.;
const FOIL_MAX_DOCK: f32 = 480.;
const WIDE_AXIS_WIDTH: f32 = 1000.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Dock {
    Mix,
    Edit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Side {
    Assistant,
    History,
    Browser,
    Analysis,
    Mastering,
    Tools,
}

const SIDE_COUNT: usize = Side::Tools as usize + 1;

/// The selected tab of the side panel's header, apart from the Browser's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeaderTab {
    /// Assistant, History, Analysis and Mastering, in that order.
    Panel(usize),
    Tool(usize),
}

/// Which side panel header tabs are visible; the rest are in the overflow menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HeaderFit {
    /// The Browser's five tabs are folded into one button.
    pub(crate) collapse_browser: bool,
    pub(crate) overflow: bool,
    panels: [bool; 4],
    /// Extension tabs shown from the first.
    tools: usize,
    /// The selected extension tab, shown even past `tools`.
    active_tool: Option<usize>,
}

impl HeaderFit {
    /// Every tab, without an overflow button.
    pub(crate) fn all(tools: usize) -> Self {
        Self {
            collapse_browser: false,
            overflow: false,
            panels: [true; 4],
            tools,
            active_tool: None,
        }
    }

    /// Fits `panels` icon tabs and `tools` titled tabs into a header `width` units wide.
    /// Extension tabs fold first, from the right, then the panel tabs from the right; the
    /// selected tab keeps its place while any tab fits.
    pub(crate) fn new(
        width: f32,
        browser_open: bool,
        panels: usize,
        tools: usize,
        active: Option<HeaderTab>,
    ) -> Self {
        let fixed = PANEL_TAB_WIDTH + PANEL_HEADER_EDGE;
        let group = if browser_open {
            BROWSER_GROUP_WIDTH
        } else {
            BROWSER_TAB_WIDTH
        };
        let all = panels as f32 * PANEL_TAB_WIDTH + tools as f32 * TOOL_TAB_WIDTH;
        if all <= width - fixed - group {
            return Self::all(tools);
        }
        let fixed = fixed + PANEL_TAB_WIDTH;
        let collapse_browser = browser_open && group > width - fixed;
        let group = if collapse_browser {
            BROWSER_TAB_WIDTH
        } else {
            group
        };
        let mut room = width - fixed - group;
        let mut fit = Self {
            collapse_browser,
            overflow: true,
            panels: [false; 4],
            tools: 0,
            active_tool: None,
        };
        match active {
            Some(HeaderTab::Panel(ix)) if ix < panels && room >= PANEL_TAB_WIDTH => {
                fit.panels[ix] = true;
                room -= PANEL_TAB_WIDTH;
            }
            Some(HeaderTab::Tool(ix)) if ix < tools && room >= TOOL_TAB_WIDTH => {
                fit.active_tool = Some(ix);
                room -= TOOL_TAB_WIDTH;
            }
            _ => {}
        }
        for shown in fit.panels.iter_mut().take(panels) {
            if !*shown {
                if room < PANEL_TAB_WIDTH {
                    return fit;
                }
                *shown = true;
                room -= PANEL_TAB_WIDTH;
            }
        }
        while fit.tools < tools {
            if fit.active_tool != Some(fit.tools) {
                if room < TOOL_TAB_WIDTH {
                    break;
                }
                room -= TOOL_TAB_WIDTH;
            }
            fit.tools += 1;
        }
        fit
    }

    pub(crate) fn shows_panel(&self, ix: usize) -> bool {
        self.panels[ix]
    }

    pub(crate) fn shows_tool(&self, ix: usize) -> bool {
        ix < self.tools || self.active_tool == Some(ix)
    }

    pub(crate) fn shows(&self, tab: HeaderTab) -> bool {
        match tab {
            HeaderTab::Panel(ix) => self.shows_panel(ix),
            HeaderTab::Tool(ix) => self.shows_tool(ix),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Split {
    Inspector,
    Right,
    Dock,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Workspace {
    Arrange,
    Inspector,
    Side,
    Dock,
}

#[derive(Clone)]
pub(crate) struct Panels {
    pub(crate) inspector: bool,
    /// `None` follows the window size; `Some` is the user's explicit choice.
    pub(crate) overview: Option<bool>,
    pub(crate) side: Option<Side>,
    pub(crate) dock: Option<Dock>,
    lane_height: Option<f32>,
    workspace: Workspace,
    inspector_width: Option<f32>,
    side_widths: [Option<f32>; SIDE_COUNT],
    dock_heights: [Option<f32>; 2],
}

impl Default for Panels {
    fn default() -> Self {
        Self {
            inspector: false,
            overview: None,
            side: Some(Side::Browser),
            dock: None,
            lane_height: None,
            workspace: Workspace::Arrange,
            inspector_width: None,
            side_widths: [None; SIDE_COUNT],
            dock_heights: [None; 2],
        }
    }
}

/// Resolved design units at 16 units per rem. Pane measurements include borders.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) body: f32,
    pub(crate) work: f32,
    pub(crate) upper: f32,
    pub(crate) inspector: f32,
    pub(crate) header: f32,
    pub(crate) timeline: f32,
    pub(crate) right: f32,
    pub(crate) band: f32,
    pub(crate) dock: f32,
    /// Width of the Edit/Mix dock; narrower than `work` while the Inspector runs full height.
    pub(crate) dock_width: f32,
    pub(crate) lane: f32,
    pub(crate) overview: f32,
    /// Height of the fixed global rows between the ruler and the channel lanes.
    pub(crate) globals: f32,
    pub(crate) wide_axis: bool,
    pub(crate) show_dock: bool,
    pub(crate) show_side: bool,
    pub(crate) show_arrange: bool,
    pub(crate) show_inspector: bool,
    /// The Inspector spans the timeline and the dock, as in Studio Pro.
    pub(crate) inspector_column: bool,
    pub(crate) split_dock: bool,
}

impl Layout {
    pub(crate) fn lane_area(self) -> f32 {
        (self.upper - self.overview - RULER_HEIGHT - self.globals - ARRANGE_STRIP_HEIGHT).max(0.)
    }

    /// The width of the side panel, in its column, band or replacement of the timeline.
    pub(crate) fn side_width(self) -> f32 {
        if self.right > 0. {
            self.right
        } else {
            self.work
        }
    }

    pub(crate) fn output_summary(self) -> bool {
        self.width > 1440.
    }

    pub(crate) fn inline_views(self) -> bool {
        self.width >= STUDIO_MIN_WIDTH
    }

    pub(crate) fn inline_tools(self) -> bool {
        self.width >= STUDIO_MIN_WIDTH
    }

    pub(crate) fn inline_performance(self) -> bool {
        self.width > INLINE_SIDE_WIDTH
    }

    pub(crate) fn inline_overview(self) -> bool {
        self.width > WINDOW_WIDTH
    }

    pub(crate) fn inline_audio_output(self) -> bool {
        self.width >= INLINE_SIDE_WIDTH
    }

    pub(crate) fn routing_row_fits(self) -> bool {
        self.dock >= MIN_MIX_STRIPS + MIX_OVERVIEW_HEIGHT
    }

    pub(crate) fn inline_snap(self) -> bool {
        self.width > INLINE_SIDE_WIDTH
    }

    pub(crate) fn compact_transport(self) -> bool {
        self.width <= COMPACT_TRANSPORT_WIDTH
    }

    pub(crate) fn transport_click(self) -> bool {
        self.width >= NARROW_HEADER_WIDTH
    }

    pub(crate) fn split_size(self, split: Split, x: f32, y: f32) -> f32 {
        let grip = GUTTER / 2.;
        match split {
            Split::Inspector => x - GUTTER - grip,
            Split::Right => self.width - GUTTER - x - SIDE_GUTTER / 2.,
            Split::Dock => self.height - CONTENT_BOTTOM - y - grip,
        }
    }
}

impl Panels {
    /// One height per Studio Pro track size, from Minimal to X-Large.
    pub(crate) const LANE_HEIGHTS: [f32; 8] = [24., 32., 48., 64., 96., 128., 192., 256.];
    pub(crate) const DEFAULT_LANE_HEIGHT_INDEX: usize = 3;

    pub(crate) fn lane(&self) -> f32 {
        self.lane_height
            .unwrap_or(Self::LANE_HEIGHTS[Self::DEFAULT_LANE_HEIGHT_INDEX])
    }

    pub(crate) fn set_lane_height(&mut self, height: f32) {
        self.lane_height = Some(height.clamp(
            Self::LANE_HEIGHTS[0],
            Self::LANE_HEIGHTS[Self::LANE_HEIGHTS.len() - 1],
        ));
    }

    /// The preset whose height is closest to `height`.
    pub(crate) fn lane_size_index(height: f32) -> usize {
        Self::LANE_HEIGHTS
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| (*a - height).abs().total_cmp(&(*b - height).abs()))
            .map_or(Self::DEFAULT_LANE_HEIGHT_INDEX, |(index, _)| index)
    }

    pub(crate) fn set_dock(&mut self, dock: Option<Dock>) {
        self.dock = dock;
        if dock.is_some() {
            self.workspace = Workspace::Dock;
        } else if self.workspace == Workspace::Dock {
            self.arrange();
        }
    }

    pub(crate) fn set_side(&mut self, side: Option<Side>) {
        self.side = side;
        if side.is_some() {
            self.workspace = Workspace::Side;
        } else if self.workspace == Workspace::Side {
            self.arrange();
        }
    }

    pub(crate) fn arrange(&mut self) {
        self.workspace = Workspace::Arrange;
    }

    pub(crate) fn toggle_inspector(&mut self, width: f32, height: f32) {
        if self.columns(width, height).inspector_room >= MIN_INSPECTOR {
            self.inspector = !self.inspector;
            self.arrange();
        } else if self.workspace == Workspace::Inspector {
            self.arrange();
        } else {
            self.workspace = Workspace::Inspector;
        }
    }

    pub(crate) fn resize(&mut self, split: Split, requested: f32) {
        match split {
            Split::Inspector => self.inspector_width = Some(requested),
            Split::Right => {
                if let Some(side) = self.side {
                    self.side_widths[side as usize] = Some(requested);
                }
            }
            Split::Dock => {
                if let Some(dock) = self.dock {
                    self.dock_heights[dock as usize] = Some(requested);
                }
            }
        }
    }

    fn columns(&self, width: f32, height: f32) -> Columns {
        let studio = width >= STUDIO_MIN_WIDTH && height >= STUDIO_MIN_HEIGHT;
        let inner = (width - 2. * GUTTER).max(0.);
        let inline = studio || width >= INLINE_SIDE_WIDTH;
        let header = if studio {
            TRACK_HEADER_WIDTH
        } else if width >= WIDE_WIDTH {
            208.
        } else if inline {
            184.
        } else if width >= NARROW_HEADER_WIDTH {
            160.
        } else {
            128.
        }
        .min(inner);
        let default_inspector = if !studio && width >= WIDE_WIDTH {
            224.
        } else {
            INSPECTOR_WIDTH
        };
        let default_right = match self.side {
            Some(Side::Browser) if studio => BROWSER_WIDTH,
            _ if width >= WIDE_WIDTH => 400.,
            _ => 336.,
        };
        // The measured desktop fits both fixed panels even when the ruler is narrow.
        // Dragging either panel wider must not consume that remaining ruler.
        let fixed = header + LANE_SCROLL_WIDTH;
        let axis_min = if studio {
            (inner - fixed - default_right - default_inspector - GUTTER - SIDE_GUTTER)
                .clamp(0., MIN_TIMELINE)
        } else {
            MIN_TIMELINE
        };
        let right = self.side.filter(|_| inline).map_or(0., |side| {
            let room = inner - fixed - axis_min - SIDE_GUTTER;
            self.side_widths[side as usize]
                .unwrap_or(default_right)
                .max(MIN_RIGHT)
                .min(room.max(0.))
        });
        let work = inner - right - if right > 0. { SIDE_GUTTER } else { 0. };
        let inspector_room = if inline {
            work - fixed - axis_min - GUTTER
        } else {
            0.
        };
        Columns {
            studio,
            inner,
            work,
            header,
            right,
            inspector_room,
            default_inspector,
        }
    }

    pub(crate) fn layout(&self, width: f32, height: f32) -> Layout {
        let body = (height - CONTENT_TOP - CONTENT_BOTTOM).max(0.);
        let Columns {
            studio,
            inner,
            mut work,
            mut header,
            mut right,
            inspector_room,
            default_inspector,
        } = self.columns(width, height);
        let mut inspector = if self.inspector && inspector_room >= MIN_INSPECTOR {
            self.inspector_width
                .unwrap_or(default_inspector)
                .clamp(MIN_INSPECTOR, inspector_room)
        } else {
            0.
        };
        let mut band = if self.side.is_some() && right == 0. && height >= SIDE_BAND_WINDOW_HEIGHT {
            SIDE_BAND_HEIGHT
        } else {
            0.
        };
        let mut dock = self.dock.map_or(0., |dock| {
            let room = body - band - GUTTER * if band > 0. { 2. } else { 1. };
            let requested = self.dock_heights[dock as usize];
            if studio {
                let maximum = if requested.is_some() {
                    room
                } else {
                    room * DOCK_FRACTION
                };
                return requested.unwrap_or(DEFAULT_DOCK).clamp(MIN_DOCK, maximum);
            }
            let minimum = match dock {
                Dock::Mix => MIN_MIX_STRIPS,
                Dock::Edit => MIN_DOCK,
            };
            let available = room - MIN_UPPER;
            let initial = (body * 0.36).clamp(FOIL_MIN_DOCK, FOIL_MAX_DOCK);
            match requested {
                Some(requested) if available >= minimum => {
                    requested.clamp(minimum, available.min(FOIL_MAX_DOCK))
                }
                None if initial <= available => initial,
                _ => 0.,
            }
        });
        let replacement = match self.workspace {
            Workspace::Inspector if inspector_room < MIN_INSPECTOR => Workspace::Inspector,
            Workspace::Side if self.side.is_some() && right == 0. && band == 0. => Workspace::Side,
            Workspace::Dock if self.dock.is_some() && dock == 0. => Workspace::Dock,
            _ => Workspace::Arrange,
        };
        let show_arrange = replacement == Workspace::Arrange;
        if !show_arrange {
            header = 0.;
            band = 0.;
            if replacement == Workspace::Inspector {
                right = 0.;
                work = inner;
            }
            inspector = if replacement == Workspace::Inspector {
                work
            } else {
                0.
            };
            dock = if replacement == Workspace::Dock {
                body
            } else {
                0.
            };
        }
        let split_dock = show_arrange && dock > 0.;
        let upper = body
            - if split_dock { dock + GUTTER } else { dock }
            - if band > 0. { band + GUTTER } else { 0. };
        let show_arrange = show_arrange && upper >= RULER_HEIGHT + ARRANGE_STRIP_HEIGHT;
        let timeline = if show_arrange {
            work - header - LANE_SCROLL_WIDTH - inspector - if inspector > 0. { GUTTER } else { 0. }
        } else {
            0.
        };
        let inspector_column = show_arrange && inspector > 0. && band == 0.;
        let dock_width = if inspector_column {
            work - inspector - GUTTER
        } else {
            work
        };
        Layout {
            width,
            height,
            body,
            work,
            upper,
            inspector,
            header,
            timeline,
            right,
            band,
            dock,
            dock_width,
            lane: self.lane(),
            globals: 0.,
            overview: if show_arrange
                && upper >= RULER_HEIGHT + ARRANGE_STRIP_HEIGHT + OVERVIEW_HEIGHT
                && self.overview.unwrap_or(false)
            {
                OVERVIEW_HEIGHT
            } else {
                0.
            },
            wide_axis: timeline >= WIDE_AXIS_WIDTH,
            show_dock: dock > 0.,
            show_side: right > 0. || band > 0. || replacement == Workspace::Side,
            show_arrange,
            show_inspector: inspector > 0. && upper >= RULER_HEIGHT,
            inspector_column,
            split_dock,
        }
    }
}

impl GlobalTracks {
    /// Height of the shown rows, leaving one default channel row of `available`.
    pub(crate) fn height(&self, available: f32) -> f32 {
        let preferred: f32 = Lane::ALL
            .into_iter()
            .filter(|&lane| self.visible(lane))
            .map(|lane| match lane {
                Lane::Tempo => GLOBAL_TEMPO_HEIGHT,
                Lane::Markers | Lane::Signature => GLOBAL_ROW_HEIGHT,
            })
            .sum();
        let channel = Panels::LANE_HEIGHTS[Panels::DEFAULT_LANE_HEIGHT_INDEX];
        preferred.min((available - channel).max(0.))
    }
}

struct Columns {
    studio: bool,
    inner: f32,
    work: f32,
    header: f32,
    right: f32,
    inspector_room: f32,
    default_inspector: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }

    #[test]
    fn default_geometry_at_all_target_sizes() {
        let panels = Panels::default();
        for (w, h) in [
            (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
            (999., STUDIO_MIN_HEIGHT),
            (STUDIO_MIN_WIDTH, STUDIO_MIN_HEIGHT),
            (STUDIO_MIN_WIDTH, 731.),
            (1120., 768.),
            (1280., 800.),
            (1440., 900.),
            (1628., 1044.),
            (1920., 1080.),
            (1080., 1920.),
        ] {
            let l = panels.layout(w, h);
            assert!(l.show_arrange && !l.show_inspector && !l.show_dock);
            near(
                l.work + l.right + if l.right > 0. { SIDE_GUTTER } else { 0. },
                w - 2. * GUTTER,
            );
            near(l.header + l.timeline + LANE_SCROLL_WIDTH, l.work);
            near(l.body + CONTENT_TOP + CONTENT_BOTTOM, h);
            near(
                l.upper + if l.band > 0. { l.band + GUTTER } else { 0. },
                l.body,
            );
            assert_eq!(l.show_side, l.right > 0. || l.band > 0.);
        }
    }

    #[test]
    fn inspector_spans_timeline_and_dock_like_studio_pro() {
        let mut panels = Panels::default();
        panels.toggle_inspector(1628., 1044.);
        panels.set_dock(Some(Dock::Edit));
        let l = panels.layout(1628., 1044.);
        assert!(l.show_inspector && l.show_arrange && l.show_dock && l.inspector_column);
        // Studio Pro 8.1.1 at 1628×1044: Inspector x 9–209, dock and timeline from x 218.
        near(l.dock_width, l.work - l.inspector - GUTTER);
        near(l.dock_width, l.header + l.timeline + LANE_SCROLL_WIDTH);
        panels.toggle_inspector(1628., 1044.);
        let closed = panels.layout(1628., 1044.);
        assert!(!closed.inspector_column);
        near(closed.dock_width, closed.work);
    }

    #[test]
    fn responsive_boundaries_and_overview_override() {
        let mut panels = Panels::default();
        let narrow = panels.layout(NARROW_HEADER_WIDTH - 1., 800.);
        let wider = panels.layout(NARROW_HEADER_WIDTH, 800.);
        assert!(narrow.header < wider.header);
        let just_short = panels.layout(STUDIO_MIN_WIDTH, STUDIO_MIN_HEIGHT - 1.);
        assert!(!just_short.show_side && just_short.timeline >= MIN_TIMELINE);
        let studio = panels.layout(STUDIO_MIN_WIDTH, STUDIO_MIN_HEIGHT);
        let large = panels.layout(1628., 1044.);
        assert!(studio.show_side && studio.timeline < large.timeline);
        assert_eq!((studio.header, studio.right), (large.header, large.right));
        let band = panels.layout(960., SIDE_BAND_WINDOW_HEIGHT);
        assert!(band.show_side && band.band > 0. && band.right == 0.);
        assert!(!panels.layout(960., SIDE_BAND_WINDOW_HEIGHT - 1.).show_side);
        panels.overview = Some(false);
        assert_eq!(panels.layout(1628., 1044.).overview, 0.);
        panels.overview = Some(true);
        assert!(panels.layout(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT).overview > 0.);
    }

    #[test]
    fn narrow_replacements_are_explicit_and_return_to_arrange() {
        let mut panels = Panels::default();
        let (w, h) = (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
        panels.set_side(Some(Side::History));
        let history = panels.layout(w, h);
        assert!(history.show_side && !history.show_arrange && !history.show_dock);
        panels.set_dock(Some(Dock::Edit));
        let edit = panels.layout(w, h);
        assert!(edit.show_dock && !edit.show_arrange && !edit.show_side);
        near(edit.dock, edit.body);
        let wide_short = panels.layout(1280., h);
        assert!(wide_short.show_side && wide_short.show_dock && !wide_short.show_arrange);
        panels.toggle_inspector(w, h);
        let inspector = panels.layout(w, h);
        assert!(inspector.show_inspector && !inspector.show_arrange);
        near(inspector.inspector, inspector.work);
        panels.toggle_inspector(w, h);
        assert!(panels.layout(w, h).show_arrange);
        panels.set_side(Some(Side::History));
        panels.arrange();
        let returned = panels.layout(683., 768.);
        assert!(returned.show_arrange && returned.show_dock && !returned.show_side);
        assert_eq!(
            (panels.side, panels.dock),
            (Some(Side::History), Some(Dock::Edit))
        );
    }

    #[test]
    fn width_clamps_preserve_the_axis_and_remember_each_panel() {
        let mut panels = Panels::default();
        panels.toggle_inspector(1628., 1044.);
        panels.resize(Split::Inspector, 300.);
        panels.resize(Split::Right, 440.);
        let generous = panels.layout(1628., 1044.);
        let reduced = panels.layout(1280., 800.);
        assert!(generous.inspector > reduced.inspector);
        assert!(reduced.timeline >= MIN_TIMELINE - 1.);
        let folded = panels.layout(1120., 700.);
        assert!(folded.show_arrange && !folded.show_inspector && folded.timeline >= MIN_TIMELINE);
        panels.set_side(Some(Side::History));
        panels.resize(Split::Right, 700.);
        assert!(panels.layout(2560., 1440.).right > generous.right);
        panels.set_side(Some(Side::Browser));
        let restored = panels.layout(1628., 1044.);
        near(restored.right, generous.right);
        near(restored.inspector, generous.inspector);
    }

    #[test]
    fn extension_header_folds_tool_tabs_before_panel_tabs() {
        let visible = |fit: HeaderFit, tools| {
            (
                (0..4).filter(|&ix| fit.shows_panel(ix)).collect::<Vec<_>>(),
                (0..tools)
                    .filter(|&ix| fit.shows_tool(ix))
                    .collect::<Vec<_>>(),
            )
        };
        // Browser button 33.5, four 24 tabs, close 24 and the edges leave two 96 tabs.
        let wide = HeaderFit::new(400., false, 4, 2, None);
        assert_eq!(wide, HeaderFit::all(2));
        let one = HeaderFit::new(312., false, 4, 2, None);
        assert!(one.overflow);
        assert_eq!(visible(one, 2), (vec![0, 1, 2, 3], vec![0]));
        // The selected tool keeps a slot ahead of the earlier one.
        let active = HeaderFit::new(312., false, 4, 2, Some(HeaderTab::Tool(1)));
        assert_eq!(visible(active, 2), (vec![0, 1, 2, 3], vec![1]));
    }

    #[test]
    fn extension_header_keeps_the_selected_tab_and_collapses_the_browser_last() {
        let panels = |fit: HeaderFit| (0..4).filter(|&ix| fit.shows_panel(ix)).collect::<Vec<_>>();
        // The open Browser's five tabs fit, with room for only two more.
        let width = BROWSER_GROUP_WIDTH + PANEL_HEADER_EDGE + 4. * PANEL_TAB_WIDTH;
        let open = HeaderFit::new(width, true, 4, 3, Some(HeaderTab::Panel(3)));
        assert!(!open.collapse_browser);
        assert_eq!(panels(open), [0, 3]);
        assert!(!(0..3).any(|ix| open.shows_tool(ix)));
        let narrow = HeaderFit::new(200., true, 4, 1, Some(HeaderTab::Tool(0)));
        assert!(narrow.collapse_browser && narrow.overflow);
        assert!(narrow.shows_tool(0));
        assert_eq!(panels(narrow), Vec::<usize>::new());
    }

    #[test]
    fn dock_resize_clamps_without_overwriting_other_views() {
        let mut panels = Panels::default();
        panels.set_dock(Some(Dock::Mix));
        let default = panels.layout(1628., 1044.).dock;
        assert!(panels.layout(1280., 800.).dock < default);
        assert_eq!(panels.layout(1628., 1044.).dock, default);
        panels.resize(Split::Dock, 680.);
        let collapsed = panels.layout(1280., 800.);
        assert!(collapsed.split_dock);
        near(collapsed.upper, 0.);
        let restored = panels.layout(1628., 1044.);
        assert!(restored.dock > collapsed.dock && restored.upper > 0.);
        panels.set_dock(Some(Dock::Edit));
        assert_eq!(panels.layout(1628., 1044.).dock, default);
        panels.resize(Split::Dock, 0.);
        let folded = panels.layout(1628., 1044.);
        assert!(folded.split_dock && folded.dock > 0. && folded.dock < default);
        panels.set_dock(Some(Dock::Mix));
        assert_eq!(panels.layout(1628., 1044.).dock, restored.dock);
    }
}
