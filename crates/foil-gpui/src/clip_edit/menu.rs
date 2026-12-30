mod audio;

use std::cmp::Reverse;

use foil_project::session::Material;
use gpui_kit::component::{
    Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};

use super::*;
use crate::{
    app_assets::StudioIcon,
    arrange::{button, chrome_group, column, row, toolbar_button, toolbar_icon_button},
    layout::{Layout, TOOLBAR_GRID_MIN_WIDTH, TOOLBAR_SNAP_BUTTON_WIDTH},
    messages::{
        Locale, Message, audio_timing as at, globals as g, overlaps as o, performance as perf,
        transport::FOLLOW,
    },
    theme::{BODY_SIZE, CAPTION_SIZE, Palette, palette, unit},
    timeline::Viewport,
};

impl FoilApp {
    pub(crate) fn clip_toolbar(&self, l: Layout, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(editing) = &self.clip_edit else {
            return Vec::new();
        };
        let viewport = self.time.viewport();
        let inline_snap = l.inline_snap();
        let inline_time_options = l.output_summary();
        let inline_tools = l.inline_tools();
        let compact_menu = l.height < 600.;
        let disabled = !l.show_arrange || editing.pending.is_some() || self.time.gesturing();
        let tool = editing.tool;
        let snap = viewport.snap_enabled;
        let accessible = m::actions(crate::messages::Locale::get(cx), tool.label(cx));
        let view = cx.weak_entity();
        let menu_view = view.clone();
        let trigger = if inline_snap {
            toolbar_icon_button("clip-actions", StudioIcon::Overflow, accessible.clone(), cx)
        } else {
            let label = m::compact_tool(
                crate::messages::Locale::get(cx),
                tool.label(cx),
                snap.then_some(viewport.arrange_grid()),
            );
            toolbar_button(button("clip-actions", label))
                .child(
                    StudioIcon::Caret
                        .icon()
                        .size(unit(8.))
                        .text_color(palette(cx).toolbar_caret),
                )
                .accessibility_label(accessible.clone())
        };
        let menu = trigger
            .tooltip(m::ACTIONS_TOOLTIP.text(cx))
            .disabled(disabled)
            .dropdown_menu(move |menu, w, cx| {
                let Some(view) = menu_view.upgrade() else {
                    return menu;
                };
                let app = view.read(cx);
                let Some(editing) = &app.clip_edit else {
                    return menu;
                };
                let viewport = app.time.viewport();
                let selection = app.editable_selection();
                let group = selection.and_then(|selection| app.clip_group(selection));
                let moves = [
                    Direction::Earlier,
                    Direction::Later,
                    Direction::Up,
                    Direction::Down,
                ]
                .map(|direction| {
                    group.is_some_and(|group| app.move_target(group, direction).is_ok())
                });
                let trim = app.trim_target().is_some();
                let parts = app.selected_parts();
                let wav = app.timing_clip().is_some();
                let [fit_bar, detect, extract, fit_clip, define] = [
                    TempoCommand::FitBar,
                    TempoCommand::Detect,
                    TempoCommand::Extract,
                    TempoCommand::FitClip,
                    TempoCommand::DefineFile,
                ]
                .map(|command| app.tempo_command_available(command));
                let overlapping = app.overlapping_clips();
                let layered = app.audio_layers();
                let view = menu_view.clone();
                let current_tool = editing.tool;
                let zoom = [-1, 1, 0].map(|direction| viewport.zoom_available(direction));
                let move_trim = move |menu: PopupMenu, cx: &App| {
                    menu.menu_with_enable(
                        m::MOVE_EARLIER.text(cx),
                        Box::new(NudgeEarlier),
                        moves[0],
                    )
                    .menu_with_enable(m::MOVE_LATER.text(cx), Box::new(NudgeLater), moves[1])
                    .menu_with_enable(m::MOVE_ABOVE.text(cx), Box::new(MoveUpTrack), moves[2])
                    .menu_with_enable(m::MOVE_BELOW.text(cx), Box::new(MoveDownTrack), moves[3])
                    .menu_with_enable(m::TRIM_START.text(cx), Box::new(TrimStart), trim)
                    .menu_with_enable(
                        m::TRIM_END.text(cx),
                        Box::new(TrimEnd),
                        trim,
                    )
                };
                let menu = tool_menu(
                    menu.accessibility_label(accessible.clone())
                        .action_context(app.timeline_action_target(editing, w, cx))
                        // The default of half the window hides commands that fit below the toolbar.
                        .max_h(w.viewport_size().height * 0.75)
                        .scrollable(true),
                    current_tool,
                    cx,
                )
                .separator()
                .menu_with_enable(
                    if matches!(editing.selection, Some(Selection::Range { .. })) {
                        m::SPLIT_RANGE.text(cx)
                    } else {
                        m::SPLIT_AT_CURSOR.text(cx)
                    },
                    Box::new(SplitClips),
                    selection.is_some(),
                )
                .menu_with_enable(
                    m::DUPLICATE.text(cx),
                    Box::new(DuplicateClips),
                    selection.is_some(),
                )
                .menu_with_enable(m::COPY.text(cx), Box::new(CopyClips), selection.is_some())
                .menu_with_enable(
                    m::PASTE.text(cx),
                    Box::new(PasteClips),
                    app.paste_content().is_some(),
                )
                .menu_with_enable(
                    m::DELETE.text(cx),
                    Box::new(DeleteClips),
                    selection.is_some(),
                )
                .menu_with_enable(
                    match parts {
                        Some((_, true)) => print::UNMUTE_PARTS.text(cx),
                        _ => print::MUTE_PARTS.text(cx),
                    },
                    Box::new(MuteParts),
                    parts.is_some(),
                )
                .menu_with_enable(
                    print::BOUNCE_SELECTION.text(cx),
                    Box::new(BounceSelection),
                    matches!(selection, Some(Selection::Clips(_))),
                );
                let menu = overlap_menu(menu, overlapping, view, w, cx).separator();
                let menu = if compact_menu {
                    menu.submenu(m::MOVE_TRIM.text(cx), w, cx, move |menu, _, cx| {
                        move_trim(menu.scrollable(true), cx)
                    })
                } else {
                    move_trim(menu, cx)
                };
                let menu = menu
                    .separator()
                    .menu_with_enable(at::FILE_TEMPO_MENU.text(cx), Box::new(EditFileTempo), wav)
                    .menu_with_enable(at::SPEED_MENU.text(cx), Box::new(EditClipSpeed), wav)
                    .menu_with_enable(perf::FIT_BAR_MENU.text(cx), Box::new(FitBarToTime), fit_bar)
                    .menu_with_enable(perf::DETECT_MENU.text(cx), Box::new(DetectTempo), detect)
                    .menu_with_enable(perf::EXTRACT_MENU.text(cx), Box::new(ExtractTempo), extract)
                    .menu_with_enable(
                        perf::FIT_CLIP_MENU.text(cx),
                        Box::new(FitClipToTime),
                        fit_clip,
                    )
                    .menu_with_enable(
                        perf::DEFINE_TEMPO_MENU.text(cx),
                        Box::new(DefineFileTempo),
                        define,
                    )
                    .separator()
                    .menu_with_check(
                        m::SNAP.text(cx),
                        viewport.snap_enabled,
                        Box::new(ToggleSnap),
                    )
                    .submenu(m::GRID_SIZE.text(cx), w, cx, move |menu, _, _| {
                        grid_menu(menu, viewport.grid)
                    })
                    .menu_with_check(o::NO_OVERLAP.text(cx), !layered, Box::new(ToggleNoOverlap));
                let menu = if inline_time_options {
                    menu
                } else {
                    menu.submenu(m::RULER_UNIT.text(cx), w, cx, move |menu, _, cx| {
                        ruler_menu(menu, viewport, cx)
                    })
                    .submenu(
                        m::SNAP_MODE.text(cx),
                        w,
                        cx,
                        move |menu, _, cx| snap_mode_menu(menu, viewport.adaptive_grid, cx),
                    )
                };
                menu.menu_with_enable(m::ZOOM_IN.text(cx), Box::new(ZoomIn), zoom[1])
                    .menu_with_enable(m::ZOOM_OUT.text(cx), Box::new(ZoomOut), zoom[0])
                    .menu_with_enable(m::RESET_ZOOM.text(cx), Box::new(ResetZoom), zoom[2])
            });

        let mut controls = Vec::with_capacity(
            1 + usize::from(inline_tools)
                + usize::from(inline_snap)
                + usize::from(editing.selection.is_some()),
        );
        let colors = palette(cx);
        let group = || {
            chrome_group(colors).capture_any_mouse_down(cx.listener(
                |app, event: &MouseDownEvent, w, cx| {
                    // The button can take focus before GPUI draws its next focus frame.
                    if event.button == MouseButton::Left
                        && let Some(editing) = &mut app.clip_edit
                        && let Some(focus) = w
                            .focused(cx)
                            .filter(|focus| editing.timeline_focus.contains(focus, w))
                    {
                        editing.last_timeline_focus = Some(focus.downgrade());
                    }
                },
            ))
        };
        if inline_tools {
            controls.push(
                group()
                    .child(row().children([
                        tool_button(
                            &view,
                            "range-tool",
                            Tool::Range,
                            tool,
                            RangeTool,
                            disabled,
                            cx,
                        ),
                        tool_button(
                            &view,
                            "pointer-tool",
                            Tool::Pointer,
                            tool,
                            PointerTool,
                            disabled,
                            cx,
                        ),
                        tool_button(
                            &view,
                            "split-tool",
                            Tool::Split,
                            tool,
                            SplitTool,
                            disabled,
                            cx,
                        ),
                        tool_button(
                            &view,
                            "eraser-tool",
                            Tool::Eraser,
                            tool,
                            EraserTool,
                            disabled,
                            cx,
                        ),
                        tool_button(
                            &view,
                            "paint-tool",
                            Tool::Paint,
                            tool,
                            PaintTool,
                            disabled,
                            cx,
                        ),
                    ]))
                    .into_any_element(),
            );
        }
        let mut edit_group = group().child(menu);
        if inline_snap {
            let grid_view = view.clone();
            edit_group = edit_group
                .child(grid_dropdown(
                    toolbar_value_trigger(
                        "arrange-grid",
                        m::GRID_SIZE.text(cx),
                        crate::messages::editor::QUANTIZE.text(cx),
                        viewport.grid.label(),
                        disabled,
                        cx,
                    ),
                    viewport.grid,
                    move |w, cx| {
                        let app = grid_view.upgrade()?;
                        let app = app.read(cx);
                        Some(app.timeline_action_target(app.clip_edit.as_ref()?, w, cx))
                    },
                ))
                .when(inline_time_options, |group| {
                    group.children(self.arrange_time_options(&view, disabled, cx))
                })
                .child(
                    selected_tool(
                        toolbar_icon_button("snap-grid", StudioIcon::Snap, m::SNAP.text(cx), cx)
                            .w(unit(TOOLBAR_SNAP_BUTTON_WIDTH)),
                        snap,
                        disabled,
                        colors,
                    )
                    .on_click(timeline_action(&view, ToggleSnap)),
                )
                .when(self.audio.is_some(), |group| {
                    group.child(
                        selected_tool(
                            toolbar_icon_button(
                                "arrange-follow",
                                StudioIcon::Follow,
                                FOLLOW.text(cx),
                                cx,
                            )
                            .tab_stop(true),
                            self.follow_active(),
                            disabled || !self.can_toggle_follow(cx),
                            colors,
                        )
                        .on_click(cx.listener(|app, _, w, cx| app.toggle_follow(w, cx))),
                    )
                });
        }
        controls.push(edit_group.into_any_element());
        if inline_snap {
            controls.push(
                group()
                    .child(
                        toolbar_icon_button(
                            "zoom-out",
                            StudioIcon::ZoomOut,
                            m::ZOOM_OUT.text(cx),
                            cx,
                        )
                        .disabled(disabled || !viewport.zoom_available(-1))
                        .on_click(timeline_action(&view, ZoomOut)),
                    )
                    .child(
                        toolbar_icon_button("zoom-in", StudioIcon::ZoomIn, m::ZOOM_IN.text(cx), cx)
                            .disabled(disabled || !viewport.zoom_available(1))
                            .on_click(timeline_action(&view, ZoomIn)),
                    )
                    .into_any_element(),
            );
        }
        if let Some(selection) = &editing.selection {
            let summary = match selection {
                Selection::Clips(ids) => {
                    m::selected_clips(crate::messages::Locale::get(cx), ids.len())
                }
                Selection::Range { tracks, time } => m::selected_range(
                    crate::messages::Locale::get(cx),
                    tracks.len(),
                    time,
                    self.session.tempo(),
                ),
            };
            controls.push(
                chrome_group(colors)
                    .min_w_0()
                    .flex_shrink_1()
                    .child(
                        div()
                            .id("clip-selection-summary")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(summary.clone())
                            .min_w_0()
                            .max_w(unit(224.))
                            .truncate()
                            .text_size(BODY_SIZE)
                            .text_color(colors.secondary)
                            .child(summary),
                    )
                    .into_any_element(),
            );
        }
        controls
    }

    /// Tempo commands of a lane's context menu. The WAV ones act on the clip in front at
    /// `beat`, or on the selected clip when the menu was opened from the keyboard.
    pub(crate) fn lane_tempo_menu(
        &self,
        mut menu: PopupMenu,
        view: &WeakEntity<Self>,
        track: ChannelId,
        beat: Option<f64>,
        cx: &App,
    ) -> PopupMenu {
        let clip = match beat {
            Some(beat) => self.session.tempo().time_at(beat).ok().and_then(|at| {
                self.session
                    .clips()
                    .iter()
                    .filter(|clip| {
                        clip.channel() == track
                            && clip.time_range().is_some_and(|range| range.contains(&at))
                    })
                    .max_by_key(|clip| {
                        (
                            clip.layer(),
                            clip.time_range().map(|range| range.start),
                            clip.id(),
                        )
                    })
                    .map(AsRef::as_ref)
            }),
            None => self.timing_clip().filter(|clip| clip.channel() == track),
        }
        .filter(|clip| matches!(clip.material(), Material::Wav(_)));
        let item = |label: Message, command, target: Option<ClipId>, enabled: bool| {
            let view = view.clone();
            PopupMenuItem::new(label.text(cx))
                .disabled(!enabled || self.session.is_demo())
                .on_click(move |_, window, cx| {
                    let view = view.clone();
                    // The menu gives the focus back first.
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |app, cx| {
                            if let Some(id) = target {
                                if !app.clip_actions_allowed(window, cx) {
                                    return;
                                }
                                app.select_clip(id, window, cx);
                                app.focus_timeline_clip(id, window, cx);
                                app.refresh_waveforms(window);
                                cx.notify();
                            }
                            app.run_tempo_command(command, window, cx);
                        })
                        .ok();
                    });
                })
        };
        menu = menu.item(item(perf::FIT_BAR_MENU, TempoCommand::FitBar, None, true));
        if let Some(clip) = clip {
            for (label, command) in [
                (perf::DETECT_MENU, TempoCommand::Detect),
                (perf::EXTRACT_MENU, TempoCommand::Extract),
                (perf::FIT_CLIP_MENU, TempoCommand::FitClip),
                (perf::DEFINE_TEMPO_MENU, TempoCommand::DefineFile),
            ] {
                menu = menu.item(item(
                    label,
                    command,
                    Some(clip.id()),
                    self.tempo_command_fits(command, clip),
                ));
            }
        }
        menu
    }

    /// The selected WAV clip and every clip sharing time with it on its track, front first.
    /// Empty when nothing overlaps, so covered material stays reachable without a pointer.
    fn overlapping_clips(&self) -> Vec<(ClipId, SharedString, bool)> {
        let Some(primary) = self
            .selected_clip()
            .filter(|clip| matches!(clip.material(), Material::Wav(_)))
        else {
            return Vec::new();
        };
        let Some(range) = primary.time_range() else {
            return Vec::new();
        };
        let mut clips: Vec<_> = self
            .session
            .clips()
            .iter()
            .filter_map(|clip| {
                let time = clip.time_range()?;
                (clip.channel() == primary.channel()
                    && time.start < range.end
                    && range.start < time.end)
                    .then_some((clip, time))
            })
            .collect();
        if clips.len() < 2 {
            return Vec::new();
        }
        clips.sort_unstable_by_key(|(clip, time)| Reverse((clip.layer(), time.start, clip.id())));
        clips
            .into_iter()
            .map(|(clip, time)| {
                let bounds = m::time_bounds(&time, self.session.tempo());
                (
                    clip.id(),
                    format!("{} · {bounds}", clip.name()).into(),
                    clip.id() == primary.id(),
                )
            })
            .collect()
    }

    fn arrange_time_options(
        &self,
        view: &WeakEntity<Self>,
        disabled: bool,
        cx: &App,
    ) -> [AnyElement; 2] {
        let viewport = self.time.viewport();
        let ruler = m::RULER_UNIT.text(cx);
        let mode = m::SNAP_MODE.text(cx);
        [
            arrange_dropdown(
                toolbar_value_trigger(
                    "arrange-timebase",
                    ruler,
                    ruler,
                    ruler_unit_label(viewport.ruler_unit, cx),
                    disabled,
                    cx,
                ),
                view.clone(),
                |menu, app, cx| ruler_menu(menu, app.time.viewport(), cx),
            ),
            arrange_dropdown(
                toolbar_value_trigger(
                    "arrange-snap-mode",
                    mode,
                    mode,
                    m::snap_mode(
                        Locale::get(cx),
                        viewport.adaptive_grid.is_some(),
                        viewport.arrange_grid(),
                    ),
                    disabled,
                    cx,
                ),
                view.clone(),
                |menu, app, cx| snap_mode_menu(menu, app.time.viewport().adaptive_grid, cx),
            ),
        ]
    }
}

/// Selecting an entry leaves moving and deleting to the ordinary clip commands.
fn overlap_menu(
    menu: PopupMenu,
    clips: Vec<(ClipId, SharedString, bool)>,
    view: WeakEntity<FoilApp>,
    w: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let title = o::OVERLAPPING.text(cx);
    if clips.is_empty() {
        return menu.item(PopupMenuItem::new(title).disabled(true));
    }
    menu.submenu(title, w, cx, move |mut menu, _, _| {
        menu = menu.scrollable(true);
        for (id, label, current) in &clips {
            let (id, view) = (*id, view.clone());
            menu = menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(*current)
                    .on_click(move |_, w, cx| {
                        view.update(cx, |app, cx| {
                            if !app.clip_actions_allowed(w, cx) {
                                return;
                            }
                            app.select_clip(id, w, cx);
                            app.focus_timeline_clip(id, w, cx);
                            app.refresh_waveforms(w);
                            cx.notify();
                        })
                        .ok();
                    }),
            );
        }
        menu
    })
}

pub(crate) fn tool_menu(mut menu: PopupMenu, current: Tool, cx: &App) -> PopupMenu {
    let tools: [(Tool, Box<dyn Action>); 5] = [
        (Tool::Pointer, Box::new(PointerTool)),
        (Tool::Range, Box::new(RangeTool)),
        (Tool::Split, Box::new(SplitTool)),
        (Tool::Eraser, Box::new(EraserTool)),
        (Tool::Paint, Box::new(PaintTool)),
    ];
    for (tool, action) in tools {
        menu = menu.menu_with_check(tool.label(cx), tool == current, action);
    }
    menu
}

fn grid_menu(mut menu: PopupMenu, current: Grid) -> PopupMenu {
    for grid in Grid::ALL {
        menu = menu.menu_with_check(grid.label(), grid == current, Box::new(SetGrid { grid }));
    }
    menu
}

pub(crate) fn grid_button(
    id: &'static str,
    grid: Grid,
    disabled: bool,
    focus: impl Fn(&Window, &App) -> Option<FocusHandle> + 'static,
    cx: &App,
) -> impl IntoElement {
    grid_dropdown(
        button(id, grid.label())
            .accessibility_label(m::GRID_SIZE.text(cx))
            .tooltip(m::GRID_SIZE.text(cx))
            .dropdown_caret(true)
            .disabled(disabled),
        grid,
        focus,
    )
}

fn ruler_unit_label(unit: RulerUnit, cx: &App) -> &'static str {
    match unit {
        RulerUnit::Bars => m::BARS.text(cx),
        RulerUnit::Seconds => m::SECONDS.text(cx),
    }
}

/// Ruler labels, then the spacing of the time axis; the two are independent.
fn ruler_menu(mut menu: PopupMenu, viewport: Viewport, cx: &App) -> PopupMenu {
    for unit in [RulerUnit::Bars, RulerUnit::Seconds] {
        menu = menu.menu_with_check(
            ruler_unit_label(unit, cx),
            unit == viewport.ruler_unit,
            Box::new(SetRulerUnit { unit }),
        );
    }
    menu = menu.separator();
    for (scale, label) in [
        (AxisScale::Beats, g::BEAT_LINEAR),
        (AxisScale::Time, g::TIME_LINEAR),
    ] {
        menu = menu.menu_with_check(
            label.text(cx),
            scale == viewport.scale,
            Box::new(SetAxisScale { scale }),
        );
    }
    menu
}

fn snap_mode_menu(menu: PopupMenu, adaptive: Option<Grid>, cx: &App) -> PopupMenu {
    let adaptive_title = adaptive.map_or_else(
        || SharedString::from(m::ADAPTIVE.text(cx)),
        |grid| m::snap_mode(Locale::get(cx), true, grid).into(),
    );
    menu.menu_with_check(
        m::GRID.text(cx),
        adaptive.is_none(),
        Box::new(SetAdaptiveSnap { enabled: false }),
    )
    .menu_with_check(
        adaptive_title,
        adaptive.is_some(),
        Box::new(SetAdaptiveSnap { enabled: true }),
    )
}

fn arrange_dropdown(
    trigger: Button,
    view: WeakEntity<FoilApp>,
    items: impl Fn(PopupMenu, &FoilApp, &App) -> PopupMenu + 'static,
) -> AnyElement {
    trigger
        .dropdown_menu(move |menu, window, cx| {
            let Some(app) = view.upgrade() else {
                return menu;
            };
            let app = app.read(cx);
            let Some(editing) = &app.clip_edit else {
                return menu;
            };
            items(
                menu.action_context(app.timeline_action_target(editing, window, cx)),
                app,
                cx,
            )
        })
        .into_any_element()
}

fn toolbar_value_trigger(
    id: &'static str,
    label: &'static str,
    caption: &'static str,
    value: impl Into<SharedString>,
    disabled: bool,
    cx: &App,
) -> Button {
    let p = palette(cx);
    let value: SharedString = value.into();
    let opacity = if disabled { 0.5 } else { 1. };
    toolbar_button(Button::new(id).ghost().xsmall())
        .min_w(unit(TOOLBAR_GRID_MIN_WIDTH))
        .tab_stop(true)
        .accessibility_label(label)
        .tooltip(label)
        .disabled(disabled)
        .child(
            column()
                .w_full()
                .items_center()
                .gap_0p5()
                .child(
                    div()
                        .text_size(CAPTION_SIZE)
                        .text_color(p.caption.opacity(opacity))
                        .child(caption),
                )
                .child(
                    row()
                        .relative()
                        .w_full()
                        .justify_center()
                        .px_2()
                        .text_size(BODY_SIZE)
                        .text_color(p.value.opacity(opacity))
                        .child(value)
                        .child(
                            div().absolute().right_0().child(
                                StudioIcon::Caret
                                    .icon()
                                    .size(unit(8.))
                                    .text_color(p.toolbar_caret.opacity(opacity)),
                            ),
                        ),
                ),
        )
}

fn grid_dropdown(
    trigger: Button,
    grid: Grid,
    focus: impl Fn(&Window, &App) -> Option<FocusHandle> + 'static,
) -> impl IntoElement {
    trigger.dropdown_menu(move |menu, w, cx| {
        let Some(focus) = focus(w, cx) else {
            return menu;
        };
        grid_menu(menu.action_context(focus), grid)
    })
}

fn timeline_action(
    view: &WeakEntity<FoilApp>,
    action: impl Action,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |_, w, cx| {
        let Some(view) = view.upgrade() else { return };
        let app = view.read(cx);
        if !app.clip_pointer_allowed(w, cx) || app.time.gesturing() {
            return;
        }
        let Some(editing) = &app.clip_edit else {
            return;
        };
        // A Button press leaves text focus in place. Route this explicit command
        // through the timeline without relaxing the shared keyboard action guard.
        app.timeline_action_target(editing, w, cx).focus(w, cx);
        w.dispatch_action(action.boxed_clone(), cx);
    }
}

fn tool_button(
    view: &WeakEntity<FoilApp>,
    id: &'static str,
    tool: Tool,
    current: Tool,
    action: impl Action,
    disabled: bool,
    cx: &App,
) -> AnyElement {
    let icon = match tool {
        Tool::Range => StudioIcon::Range,
        Tool::Pointer => StudioIcon::Pointer,
        Tool::Split => StudioIcon::Split,
        Tool::Eraser => StudioIcon::Eraser,
        Tool::Paint => StudioIcon::Pencil,
    };
    selected_tool(
        toolbar_icon_button(id, icon, tool.label(cx), cx),
        tool == current,
        disabled,
        palette(cx),
    )
    .on_click(timeline_action(view, action))
    .into_any_element()
}

fn selected_tool(button: Button, selected: bool, disabled: bool, colors: Palette) -> Button {
    button
        .selected(selected)
        .toggled(selected)
        .disabled(disabled)
        .when(selected, |button| {
            let opacity = if disabled { 0.5 } else { 1. };
            button
                .bg(colors.tool_selected.opacity(opacity))
                .when(!disabled, |button| {
                    button.text_color(colors.tool_selected_icon)
                })
        })
}
