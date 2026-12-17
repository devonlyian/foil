const CHROME: f32 = 40. + 40. + 56.; // Title, tools, transport.
const INLINE_SIDE_WIDTH: f32 = 1120.;
const WIDE_WIDTH: f32 = 1680.;
const NARROW_HEADER_WIDTH: f32 = 768.;
const SIDE_BAND_WINDOW_HEIGHT: f32 = 1200.;
const SIDE_BAND_HEIGHT: f32 = 256.;
const OVERVIEW_HEIGHT: f32 = 32.;
const MIN_TIMELINE: f32 = 400.;
const MIN_UPPER: f32 = 240.;
const MIN_INSPECTOR: f32 = 160.;
const MIN_RIGHT: f32 = 288.;
const MIN_DOCK: f32 = 240.;
const MIN_MIX_STRIPS: f32 = 208.;
const MAX_DOCK: f32 = 480.;
const WIDE_AXIS_WIDTH: f32 = 1088.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Dock {
    Mix,
    Edit,
}

impl Dock {
    fn resize_min(self) -> f32 {
        match self {
            // Mix can fold Channel Overview to keep the whole strip usable.
            Self::Mix => MIN_MIX_STRIPS,
            Self::Edit => MIN_DOCK,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Side {
    Assistant,
    History,
    Browser,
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
    side_widths: [Option<f32>; 3],
    dock_heights: [Option<f32>; 2],
}

impl Default for Panels {
    fn default() -> Self {
        Self {
            inspector: true,
            overview: None,
            side: Some(Side::Assistant),
            dock: Some(Dock::Mix),
            lane_height: None,
            workspace: Workspace::Arrange,
            inspector_width: None,
            side_widths: [None; 3],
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
    pub(crate) lane: f32,
    pub(crate) overview: f32,
    pub(crate) wide_axis: bool,
    pub(crate) show_dock: bool,
    pub(crate) show_side: bool,
    pub(crate) show_arrange: bool,
    pub(crate) show_inspector: bool,
}

impl Layout {
    pub(crate) fn output_summary(self) -> bool {
        self.width >= INLINE_SIDE_WIDTH
    }

    pub(crate) fn compact_transport(self) -> bool {
        self.width < NARROW_HEADER_WIDTH
    }
}

impl Panels {
    pub(crate) const LANE_HEIGHTS: [f32; 7] = [24., 32., 48., 64., 96., 128., 192.];
    pub(crate) const DEFAULT_LANE_HEIGHT_INDEX: usize = 3;

    pub(crate) fn set_lane_height(&mut self, height: f32) {
        self.lane_height = Some(height.clamp(Self::LANE_HEIGHTS[0], Self::LANE_HEIGHTS[6]));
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

    pub(crate) fn toggle_inspector(&mut self, width: f32) {
        let (header, right) = self.columns(width, false);
        if width >= INLINE_SIDE_WIDTH && width - header - right - MIN_TIMELINE >= MIN_INSPECTOR {
            self.inspector = !self.inspector;
            self.arrange();
        } else if self.workspace == Workspace::Inspector {
            self.arrange();
        } else {
            self.workspace = Workspace::Inspector;
        }
    }

    /// Store the requested size, not the size available in today's window.
    pub(crate) fn resize(&mut self, split: Split, value: f32) {
        match split {
            Split::Inspector => self.inspector_width = Some(value.max(MIN_INSPECTOR)),
            Split::Right => {
                if let Some(side) = self.side {
                    self.side_widths[side as usize] = Some(value.max(MIN_RIGHT));
                }
            }
            Split::Dock => {
                if let Some(dock) = self.dock {
                    self.dock_heights[dock as usize] =
                        Some(value.clamp(dock.resize_min(), MAX_DOCK));
                }
            }
        }
    }

    fn columns(&self, width: f32, hybrid: bool) -> (f32, f32) {
        let (header, right): (f32, f32) = if hybrid {
            (192., 432.)
        } else if width >= WIDE_WIDTH {
            (208., 400.)
        } else if width >= INLINE_SIDE_WIDTH {
            (184., 336.)
        } else if width >= NARROW_HEADER_WIDTH {
            (160., 0.)
        } else {
            (128., 0.)
        };
        let header = header.min(width);
        let right = if right > 0. {
            self.side.map_or(0., |side| {
                self.side_widths[side as usize]
                    .unwrap_or(right)
                    .min(width - header - MIN_TIMELINE)
            })
        } else {
            0.
        };
        (header, right)
    }

    pub(crate) fn layout(&self, width: f32, height: f32) -> Layout {
        let body = (height - CHROME).max(0.);
        let hybrid = (width, height) == (1920., 1080.);
        let inline = width >= INLINE_SIDE_WIDTH;
        let (mut header, right) = self.columns(width, hybrid);
        let work = width - right;
        let inspector_room = work - header - MIN_TIMELINE;
        let default_inspector = if hybrid {
            208.
        } else if width >= WIDE_WIDTH {
            224.
        } else {
            200.
        };
        let mut inspector = if inline && self.inspector && inspector_room >= MIN_INSPECTOR {
            self.inspector_width
                .unwrap_or(default_inspector)
                .min(inspector_room)
        } else {
            0.
        };
        let mut band = if self.side.is_some() && !inline && height >= SIDE_BAND_WINDOW_HEIGHT {
            SIDE_BAND_HEIGHT
        } else {
            0.
        };
        let mut dock = self.dock.map_or(0., |dock| {
            let available = body - band - MIN_UPPER;
            if let Some(requested) = self.dock_heights[dock as usize] {
                if available >= dock.resize_min() {
                    return requested.min(available);
                }
            } else {
                let initial = if hybrid {
                    368.
                } else {
                    (body * 0.36).clamp(MIN_DOCK, MAX_DOCK)
                };
                if initial <= available {
                    return initial;
                }
            }
            0.
        });
        let replacement = match self.workspace {
            Workspace::Inspector if !inline || inspector_room < MIN_INSPECTOR => {
                Workspace::Inspector
            }
            Workspace::Side if self.side.is_some() && right == 0. && band == 0. => Workspace::Side,
            Workspace::Dock if self.dock.is_some() && dock == 0. => Workspace::Dock,
            _ => Workspace::Arrange,
        };
        let show_arrange = replacement == Workspace::Arrange;
        if !show_arrange {
            header = 0.;
            band = 0.;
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
        let timeline = if show_arrange {
            work - header - inspector
        } else {
            0.
        };
        Layout {
            width,
            height,
            body,
            work,
            upper: body - band - dock,
            inspector,
            header,
            timeline,
            right,
            band,
            dock,
            lane: self
                .lane_height
                .unwrap_or(Self::LANE_HEIGHTS[Self::DEFAULT_LANE_HEIGHT_INDEX]),
            overview: if show_arrange && self.overview.unwrap_or(inline && height >= 800.) {
                OVERVIEW_HEIGHT
            } else {
                0.
            },
            wide_axis: timeline >= WIDE_AXIS_WIDTH,
            show_dock: dock > 0.,
            show_side: right > 0. || band > 0. || replacement == Workspace::Side,
            show_arrange,
            show_inspector: inspector > 0.,
        }
    }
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
        let lane = panels.layout(1280., 800.).lane;
        // Width, height, Inspector, headers, timeline, right, band, dock, overview.
        for (w, h, inspector, header, axis, right, band, dock, overview) in [
            (640., 480., 0., 128., 512., 0., 0., 0., 0.),
            (683., 768., 0., 128., 555., 0., 0., 240., 0.),
            (960., 1080., 0., 160., 800., 0., 0., 339.84, 0.),
            (1080., 1920., 0., 160., 920., 0., 256., 480., 0.),
            (1280., 800., 200., 184., 560., 336., 0., 240., 32.),
            (1366., 768., 200., 184., 646., 336., 0., 240., 0.),
            (1440., 900., 200., 184., 720., 336., 0., 275.04, 32.),
            (1920., 1080., 208., 192., 1088., 432., 0., 368., 32.),
            (2560., 1440., 224., 208., 1728., 400., 0., 469.44, 32.),
        ] {
            let l = panels.layout(w, h);
            assert_eq!((l.width, l.height), (w, h));
            assert_eq!(
                (l.inspector, l.header, l.timeline, l.right, l.band),
                (inspector, header, axis, right, band),
                "{w}×{h}"
            );
            assert_eq!((l.lane, l.overview), (lane, overview));
            near(l.dock, dock);
            near(l.body, h - 136.);
            near(l.upper, h - 136. - band - dock);
            assert_eq!(l.work, w - right);
            assert!(l.show_arrange);
            assert_eq!(l.show_inspector, inspector > 0.);
            assert_eq!(l.show_side, right > 0. || band > 0.);
            assert_eq!(l.show_dock, dock > 0.);
            assert_eq!(l.wide_axis, axis >= 1088.);
        }
    }

    #[test]
    fn responsive_boundaries_and_overview_override() {
        let mut panels = Panels::default();
        assert_eq!(panels.layout(767., 800.).header, 128.);
        assert_eq!(panels.layout(768., 800.).header, 160.);
        assert_eq!(panels.layout(1119., 1200.).band, 256.);
        assert_eq!(panels.layout(1119., 1199.).band, 0.);
        let inline = panels.layout(1120., 1200.);
        assert_eq!(
            (inline.timeline, inline.right, inline.band),
            (400., 336., 0.)
        );
        assert_eq!(panels.layout(1679., 800.).header, 184.);
        assert_eq!(panels.layout(1680., 800.).header, 208.);
        assert!(!panels.layout(1280., 615.).show_dock);
        let split = panels.layout(1280., 616.);
        assert_eq!((split.upper, split.dock), (240., 240.));
        assert_eq!(panels.layout(1280., 799.).overview, 0.);
        assert_eq!(panels.layout(1280., 800.).overview, 32.);
        panels.overview = Some(false);
        assert_eq!(panels.layout(1920., 1080.).overview, 0.);
        panels.overview = Some(true);
        assert_eq!(panels.layout(640., 480.).overview, 32.);
    }

    #[test]
    fn narrow_replacements_are_explicit_and_return_to_arrange() {
        let mut panels = Panels::default();
        panels.set_side(Some(Side::History));
        let history = panels.layout(640., 480.);
        assert!(history.show_side && !history.show_arrange && !history.show_dock);
        assert_eq!((history.right, history.band), (0., 0.));
        let tall = panels.layout(1080., 1920.);
        assert!(tall.show_side && tall.show_arrange && tall.show_dock);
        assert_eq!(tall.band, 256.);

        panels.set_dock(Some(Dock::Edit));
        let edit = panels.layout(640., 480.);
        assert!(edit.show_dock && !edit.show_arrange && !edit.show_side);
        assert_eq!((edit.dock, edit.upper), (edit.body, 0.));
        let wide_short = panels.layout(1280., 480.);
        assert!(wide_short.show_side && wide_short.show_dock);
        assert_eq!((wide_short.right, wide_short.dock), (336., wide_short.body));

        panels.toggle_inspector(640.);
        let inspector = panels.layout(640., 480.);
        assert!(inspector.show_inspector && !inspector.show_arrange);
        assert_eq!(
            (inspector.inspector, inspector.upper),
            (inspector.work, inspector.body)
        );
        panels.toggle_inspector(640.);
        assert!(panels.layout(640., 480.).show_arrange);
        panels.set_side(Some(Side::History));
        panels.arrange();
        let returned = panels.layout(683., 768.);
        assert!(returned.show_arrange && returned.show_dock && !returned.show_side);
        assert_eq!(
            (panels.side, panels.dock),
            (Some(Side::History), Some(Dock::Edit))
        );

        panels.toggle_inspector(1280.);
        let collapsed = panels.layout(1280., 800.);
        assert!(!collapsed.show_inspector && collapsed.show_arrange);
        assert_eq!(collapsed.timeline, 760.);
        panels.toggle_inspector(1280.);
        assert!(panels.layout(1280., 800.).show_inspector);
    }

    #[test]
    fn width_clamps_preserve_the_axis_and_remember_each_panel() {
        let mut panels = Panels::default();
        panels.resize(Split::Inspector, 300.);
        panels.resize(Split::Right, 440.);
        let generous = panels.layout(1440., 900.);
        assert_eq!((generous.inspector, generous.right), (300., 440.));
        let reduced = panels.layout(1280., 800.);
        assert_eq!((reduced.inspector, reduced.timeline), (256., 400.));
        let folded = panels.layout(1120., 800.);
        assert_eq!(
            (folded.inspector, folded.right, folded.timeline),
            (0., 440., 496.)
        );
        assert!(folded.show_arrange && !folded.show_inspector);
        assert_eq!(panels.layout(1440., 900.).inspector, 300.);

        panels.set_side(Some(Side::History));
        panels.resize(Split::Right, 1000.);
        let reduced = panels.layout(1280., 800.);
        assert_eq!((reduced.right, reduced.timeline), (696., 400.));
        panels.set_side(None);
        let closed = panels.layout(1280., 800.);
        assert!(!closed.show_side);
        assert_eq!((closed.inspector, closed.timeline), (300., 796.));
        panels.set_side(Some(Side::History));
        assert_eq!(panels.layout(2560., 1440.).right, 1000.);
        panels.set_side(Some(Side::Assistant));
        assert_eq!(panels.layout(1440., 900.).right, 440.);

        panels.resize(Split::Right, 0.);
        panels.resize(Split::Inspector, 0.);
        let minima = panels.layout(1120., 800.);
        assert_eq!(
            (minima.inspector, minima.right, minima.timeline),
            (160., 288., 488.)
        );
    }

    #[test]
    fn dock_resize_clamps_without_overwriting_other_views() {
        let mut panels = Panels::default();
        panels.resize(Split::Dock, 450.);
        let constrained = panels.layout(1280., 800.);
        assert_eq!((constrained.upper, constrained.dock), (240., 424.));
        assert_eq!(panels.layout(1920., 1080.).dock, 450.);

        panels.set_dock(Some(Dock::Edit));
        assert_eq!(panels.layout(1920., 1080.).dock, 368.);
        panels.resize(Split::Dock, 800.);
        assert_eq!(panels.layout(1920., 1080.).dock, 480.);
        panels.set_dock(None);
        let closed = panels.layout(1280., 800.);
        assert!(!closed.show_dock);
        assert_eq!(closed.upper, closed.body);
        panels.set_dock(Some(Dock::Edit));
        assert_eq!(panels.layout(1920., 1080.).dock, 480.);
        panels.set_dock(Some(Dock::Mix));
        assert_eq!(panels.layout(1920., 1080.).dock, 450.);

        panels.resize(Split::Dock, 120.);
        let compact = panels.layout(1280., 584.);
        assert!(compact.show_arrange && compact.show_dock);
        assert_eq!((compact.upper, compact.dock), (240., 208.));
        let replacement = panels.layout(1280., 583.);
        assert!(!replacement.show_arrange && replacement.show_dock);
        assert_eq!(replacement.dock, replacement.body);
    }
}
