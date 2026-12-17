use gpui_kit::component::{
    Disableable as _, Selectable as _,
    menu::{DropdownMenu as _, PopupMenu},
};

use super::*;
use crate::{
    arrange::{button, row},
    layout::Layout,
    theme::{palette, unit},
};

impl FoilApp {
    pub(crate) fn clip_toolbar(&self, l: Layout, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(editing) = &self.clip_edit else {
            return Vec::new();
        };
        let viewport = self.time.viewport();
        let inline_snap = l.inline_snap();
        let inline_tools = l.inline_tools();
        let compact_menu = l.height < 600.;
        let disabled = !l.show_arrange || editing.pending.is_some() || self.time.gesturing();
        let tool = editing.tool;
        let snap = viewport.snap_enabled;
        let accessible = m::actions(crate::messages::Locale::get(cx), tool.label(cx));
        let label = if inline_snap {
            SharedString::from(tool.label(cx))
        } else {
            m::compact_tool(
                crate::messages::Locale::get(cx),
                tool.label(cx),
                snap.then_some(viewport.grid),
            )
            .into()
        };
        let view = cx.weak_entity();
        let menu_view = view.clone();
        let menu = button("clip-actions", label)
            .accessibility_label(accessible.clone())
            .tooltip(m::ACTIONS_TOOLTIP.text(cx))
            .dropdown_caret(true)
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
                .separator();
                let menu = if compact_menu {
                    menu.submenu(m::MOVE_TRIM.text(cx), w, cx, move |menu, _, cx| {
                        move_trim(menu.scrollable(true), cx)
                    })
                } else {
                    move_trim(menu, cx)
                };
                menu.separator()
                    .menu_with_check(
                        m::SNAP.text(cx),
                        viewport.snap_enabled,
                        Box::new(ToggleSnap),
                    )
                    .submenu(m::GRID_SIZE.text(cx), w, cx, move |menu, _, _| {
                        grid_menu(menu, viewport.grid)
                    })
                    .menu_with_enable(m::ZOOM_IN.text(cx), Box::new(ZoomIn), zoom[1])
                    .menu_with_enable(m::ZOOM_OUT.text(cx), Box::new(ZoomOut), zoom[0])
                    .menu_with_enable(m::RESET_ZOOM.text(cx), Box::new(ResetZoom), zoom[2])
            });

        let mut controls = Vec::with_capacity(1 + usize::from(editing.selection.is_some()));
        let colors = palette(cx);
        let mut group = row()
            .gap_1()
            .px_1()
            .flex_none()
            .rounded_sm()
            .border_1()
            .border_color(colors.outline)
            .bg(colors.control)
            .capture_any_mouse_down(cx.listener(|app, event: &MouseDownEvent, w, cx| {
                // The button can take focus before GPUI draws its next focus frame.
                if event.button == MouseButton::Left
                    && let Some(editing) = &mut app.clip_edit
                    && let Some(focus) = w
                        .focused(cx)
                        .filter(|focus| editing.timeline_focus.contains(focus, w))
                {
                    editing.last_timeline_focus = Some(focus.downgrade());
                }
            }));
        if inline_tools {
            group = group.children([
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
            ]);
        }
        group = group.child(menu);
        if inline_snap {
            let grid_view = view.clone();
            group = group.child(grid_button(
                "arrange-grid",
                viewport.grid,
                disabled,
                move |w, cx| {
                    let app = grid_view.upgrade()?;
                    let app = app.read(cx);
                    Some(app.timeline_action_target(app.clip_edit.as_ref()?, w, cx))
                },
                cx,
            ));
            group = group.children([
                button("snap-grid", m::SNAP.text(cx))
                    .selected(snap)
                    .toggled(snap)
                    .when(snap, |b| b.bg(colors.tool_selected))
                    .disabled(disabled)
                    .on_click(timeline_action(&view, ToggleSnap))
                    .into_any_element(),
                zoom_button(
                    &view,
                    "zoom-out",
                    "−",
                    m::ZOOM_OUT.text(cx),
                    ZoomOut,
                    disabled || !viewport.zoom_available(-1),
                ),
                zoom_button(
                    &view,
                    "zoom-in",
                    "+",
                    m::ZOOM_IN.text(cx),
                    ZoomIn,
                    disabled || !viewport.zoom_available(1),
                ),
            ]);
        }
        controls.push(group.into_any_element());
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
                div()
                    .id("clip-selection-summary")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .min_w_0()
                    .max_w(unit(224.))
                    .truncate()
                    .text_xs()
                    .text_color(palette(cx).secondary)
                    .child(summary)
                    .into_any_element(),
            );
        }
        controls
    }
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
    button(id, grid.label())
        .accessibility_label(m::GRID_SIZE.text(cx))
        .tooltip(m::GRID_SIZE.text(cx))
        .dropdown_caret(true)
        .disabled(disabled)
        .dropdown_menu(move |menu, w, cx| {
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
    button(id, tool.label(cx))
        .selected(tool == current)
        .toggled(tool == current)
        .when(tool == current, |b| b.bg(palette(cx).tool_selected))
        .disabled(disabled)
        .on_click(timeline_action(view, action))
        .into_any_element()
}

fn zoom_button(
    view: &WeakEntity<FoilApp>,
    id: &'static str,
    symbol: &'static str,
    label: &'static str,
    action: impl Action,
    disabled: bool,
) -> AnyElement {
    button(id, symbol)
        .accessibility_label(label)
        .tooltip(label)
        .disabled(disabled)
        .on_click(timeline_action(view, action))
        .into_any_element()
}
