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
        let inline_snap = l.width >= 1120.;
        let inline_tools = l.width >= 1440.;
        let compact_menu = l.height < 600.;
        let disabled = !l.show_arrange || editing.pending.is_some() || self.time.gesturing();
        let tool = editing.tool;
        let snap = viewport.snap_enabled;
        let accessible = m::actions(tool.label());
        let label = if inline_snap {
            SharedString::from(tool.label())
        } else {
            m::compact_tool(tool.label(), snap).into()
        };
        let view = cx.weak_entity();
        let menu_view = view.clone();
        let menu = button("clip-actions", label)
            .accessibility_label(accessible.clone())
            .tooltip(m::ACTIONS_TOOLTIP)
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
                let move_trim = move |menu: PopupMenu| {
                    menu.menu_with_enable(m::MOVE_EARLIER, Box::new(NudgeEarlier), moves[0])
                        .menu_with_enable(m::MOVE_LATER, Box::new(NudgeLater), moves[1])
                        .menu_with_enable(m::MOVE_ABOVE, Box::new(MoveUpTrack), moves[2])
                        .menu_with_enable(m::MOVE_BELOW, Box::new(MoveDownTrack), moves[3])
                        .menu_with_enable(m::TRIM_START, Box::new(TrimStart), trim)
                        .menu_with_enable(m::TRIM_END, Box::new(TrimEnd), trim)
                };
                let menu = menu
                    .accessibility_label(accessible.clone())
                    .action_context(app.timeline_action_target(editing, w, cx))
                    .scrollable(true)
                    .menu_with_check(
                        m::POINTER,
                        current_tool == Tool::Pointer,
                        Box::new(PointerTool),
                    )
                    .menu_with_check(m::RANGE, current_tool == Tool::Range, Box::new(RangeTool))
                    .menu_with_check(m::SPLIT, current_tool == Tool::Split, Box::new(SplitTool))
                    .separator()
                    .menu_with_enable(
                        if matches!(editing.selection, Some(Selection::Range { .. })) {
                            m::SPLIT_RANGE
                        } else {
                            m::SPLIT_AT_CURSOR
                        },
                        Box::new(SplitClips),
                        selection.is_some(),
                    )
                    .menu_with_enable(m::DUPLICATE, Box::new(DuplicateClips), selection.is_some())
                    .menu_with_enable(m::COPY, Box::new(CopyClips), selection.is_some())
                    .menu_with_enable(
                        m::PASTE,
                        Box::new(PasteClips),
                        app.paste_content().is_some(),
                    )
                    .menu_with_enable(m::DELETE, Box::new(DeleteClips), selection.is_some())
                    .separator();
                let menu = if compact_menu {
                    menu.submenu(m::MOVE_TRIM, w, cx, move |menu, _, _| {
                        move_trim(menu.scrollable(true))
                    })
                } else {
                    move_trim(menu)
                };
                menu.separator()
                    .menu_with_check(m::SNAP, viewport.snap_enabled, Box::new(ToggleSnap))
                    .menu_with_enable(m::ZOOM_IN, Box::new(ZoomIn), zoom[1])
                    .menu_with_enable(m::ZOOM_OUT, Box::new(ZoomOut), zoom[0])
                    .menu_with_enable(m::RESET_ZOOM, Box::new(ResetZoom), zoom[2])
            });

        let mut controls = Vec::with_capacity(1 + usize::from(editing.selection.is_some()));
        let mut group = row()
            .gap_2()
            .flex_none()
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
            }))
            .child(menu);
        if inline_tools {
            group = group.children([
                tool_button(
                    &view,
                    "pointer-tool",
                    Tool::Pointer,
                    tool,
                    PointerTool,
                    disabled,
                ),
                tool_button(&view, "range-tool", Tool::Range, tool, RangeTool, disabled),
                tool_button(&view, "split-tool", Tool::Split, tool, SplitTool, disabled),
            ]);
        }
        if inline_snap {
            group = group.children([
                button("snap-grid", m::SNAP)
                    .selected(snap)
                    .toggled(snap)
                    .disabled(disabled)
                    .on_click(timeline_action(&view, ToggleSnap))
                    .into_any_element(),
                zoom_button(
                    &view,
                    "zoom-out",
                    "−",
                    m::ZOOM_OUT,
                    ZoomOut,
                    disabled || !viewport.zoom_available(-1),
                ),
                zoom_button(
                    &view,
                    "zoom-in",
                    "+",
                    m::ZOOM_IN,
                    ZoomIn,
                    disabled || !viewport.zoom_available(1),
                ),
            ]);
        }
        controls.push(group.into_any_element());
        if let Some(selection) = &editing.selection {
            let summary = match selection {
                Selection::Clips(ids) => m::selected_clips(ids.len()),
                Selection::Range { tracks, time } => {
                    m::selected_range(tracks.len(), time, self.session.tempo())
                }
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
) -> AnyElement {
    button(id, tool.label())
        .selected(tool == current)
        .toggled(tool == current)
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
