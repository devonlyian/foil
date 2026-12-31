# Foil design

Foil's desktop UI follows **Studio Pro 8.1.1**: its window structure, track headers, console, inspector, editor, browser, type sizes and dark surfaces. When a screen has no rule here, match Studio Pro first and keep Foil's own additions (Assistant, History, comparison) in the same visual language.

This file holds rules that the code cannot state. Colors, sizes and breakpoints live in one place each:

| What | Source of truth |
|---|---|
| Colors, fonts and text sizes | [`theme.rs`](../crates/foil-gpui/src/theme.rs) |
| Bar and panel sizes, breakpoints, track heights | [`layout.rs`](../crates/foil-gpui/src/layout.rs) |
| Mixer density thresholds and the fader scale | [`mixer.rs`](../crates/foil-gpui/src/mixer.rs) |

Change the value there and do not copy it here. The [PRD](prd.md) §6 separates the monitor-only Live Set from future broadcast routing.

## 1. Principles

- One window for playing, recording, editing and reviewing one song. The timeline leads. Show a result in its editor, not only in a message.
- Dark is the default. Light and System are also available, and switching never resets work.
- Large areas stay neutral. Track colors identify content; signal colors describe meters and operational state.
- No marketing, card grids, nested cards, glow or decorative motion.

## 2. Color

Take every color from the active `Palette`. Add a role there instead of writing a color in a view.

- **Blue** marks the primary command, keyboard focus, input monitoring, the active tool and open panel buttons. Use at most one primary button per view.
- **Track colors** come in pairs: a strong color for the header stripe, the strip's name plate and the waveform or notes, and a muted bed for the clip. A track keeps its color when it is reordered. Groups, returns and Master are neutral.
- **Selection** is a neutral fill or a solid neutral outline, never a track color.
- **Mute** is red, **solo** is yellow, **record arm** is red and **bypass** is amber. Each also has a letter, an icon or a label, because color alone is not enough.
- M is lit on every channel that mute or solo silences, not only where it was pressed. If solo lifts a mute, M is unlit and its label says so.
- S is lit on every channel that a solo lets be heard. While a return is soloed, a channel that is heard only through its sends lights neither M nor S.
- S is green on a solo safe channel while nothing is soloed, and between green and yellow while something is. Its label says so.
- **Meters** are green up to −12 dBFS, amber up to −3 dBFS and red above. Do not use these colors for proposals.
- **Proposals** use a dashed outline, Δ and the proposed value.

Theme packs can change only the surface colors listed in [Languages and themes](customization.md). Check both built-in themes after any color change.

## 3. Type

- Pretendard is the UI face for both Korean and Latin. Plus Jakarta Sans is for the app name and song title.
- Running positions and tempo use Pretendard with fixed-width digits, so they do not shift. JetBrains Mono is for values in columns and scales.
- Use the named sizes in `theme.rs`. Do not add a size for one view.
- When space runs out, shorten the name or move metadata; do not shrink the text. A shortened name shows in full in its tooltip and accessibility label.
- Write short sentence-case labels that name the action: “Import audio…”. Use an ellipsis when more input follows. Every string has English and Korean; check both at the smallest window.

## 4. Controls

- Use real buttons, checkboxes and sliders, and expose their name, state and value to assistive technology. Icons need an accessible name and a tooltip.
- Dense buttons are 24 high. A few mixer strip rows are shorter to save the fader's height; do not go below their 18.
- Every control works from the keyboard and shows a visible focus ring. Selection and focus look different and can appear together.
- Do not hide an essential action until hover. A disabled control explains why nearby or in its tooltip.
- Panels are flat and separated by the gutter. Only menus, popovers and dialogs cast a shadow; the beveled groups in the toolbar and bottom bar are the exception.

## 5. Window

- From top to bottom: title bar, toolbar, body, bottom bar. The body holds the Inspector, the track headers and timeline, and one right panel (Browser, Assistant, History, Analysis or Mastering).
- Edit and Mix share one dock below the timeline. Pressing the active one folds it. On a large window the Inspector runs beside both the timeline and the dock.
- The smallest window is 640×480 and the default is 1280×800. When panels do not fit, `layout.rs` folds the Inspector, moves the right panel into a band, or replaces the timeline with one panel. Never scroll the whole window.
- Switching panels does not interrupt playback, change routing or lose the selection, loop, zoom or panel sizes.
- Check a layout change at 640×480 and 1280×800, on a tall narrow window and on a large one, in both languages and both themes.

## 6. Timeline and editors

- The ruler, loop, playhead, clips and automation share one time axis. Headers and lanes share heights and vertical scrolling.
- Tell bars, beats and subdivisions apart by brightness.
- Draw real material: sample peaks for audio, and pitches with lengths for MIDI.
- Before a move, trim, split or drop lands, show the target lane, position and result. Escape cancels and leaves the source as it was.
- Arrange, the editor and the Inspector show the same clip value, including during a drag. One finished gesture is one Undo step.
- Group rows follow the last track. They have a console icon and no number, and offer mute, solo and automation but never arm, monitor or input. Their lanes take no clips, ranges, pastes or file drops.
- Everything that can be dragged from the Browser also has a command.

## 7. Mixer

- Strips have a fixed width and run tracks, groups, returns. One divider starts the groups and one starts the returns. Master stays pinned at the right while the bank scrolls. Leave spare room empty instead of stretching strips.
- Every strip uses the same density, so faders line up. Density depends on the height left for strips, after the Channel Overview:

| Density | Inserts and sends | Output |
|---|---|---|
| Compact | Counts that open the lists | Takes the track number's row |
| Standard | One header row each | Own row |
| Expanded | The first insert inline, and the first send once the song has one | Own row |

- The fader and meter take all remaining height. When a new row costs height, raise the density thresholds instead of shrinking the fader.
- Every strip except Master names its output on a button. That button also changes the output and creates groups.
- Master's output button opens Mastering. It shows whether mastering is active without changing the sound.
- The fader and its meter share one scale, from −48 to +6 dB. The fader shows gain, never level.
- The two meter bars show left and right, with a peak-hold line. The clip light comes on only for a real overload and stays on until it is reset.
- Faders, sends and pan take arrow keys, Shift for fine steps, Home and End for the limits, and typed values. Double-click resets.
- The Channel Overview reads from input through the effects to the output. Bypass is separate from opening an editor.

## 8. Assistant, History and comparison

- Show what a request covers before it is sent, and what it changes before it is applied. The primary action is Send while writing and **Apply selected** while reviewing.
- The Assistant and History show changes in the same way. Locating a change and checking it are separate actions.
- Mark changes on the actual notes, clips and controls, and name each state in words: pending, previewing, applied or discarded.
- A preview never writes to the song. Applying a batch is one Undo step and leaves unchecked changes pending.
- If a checked change cannot be heard, say what blocks it. Never clear a mute, solo or bypass to make it audible.
- State an unknown cost or missing analysis as unknown. Never show an estimate as a measurement.

## 9. Keyboard, focus and motion

- Incoming results never move focus or the timeline. Closing a view returns focus to the control that opened it, or to the nearest one left.
- Escape closes only the topmost overlay. The dedicated Panic shortcut works regardless of focus.
- Text fields and Korean composition come before every other shortcut, including Space. The first Escape during composition ends the composition.
- Song edits share one Undo history across the toolbar, History and keyboard. Selection, playback, panels and A/B are not song edits.
- Panels switch immediately, without animation.

### Live Set

Keep the setlist, backing and vocal rack in one window. The middle layout moves the rack below the waveform; the narrow layout uses Songs, Backing and Vocal tabs. Keep the current song and transport visible across tabs. Separate list focus, the song being prepared and the preset actually in use. Keep Stop, Talk, mic off and Panic reachable during inline edits.

Up and Down move list focus. Enter, a row click and Previous or Next select without playing. Space plays or pauses; T toggles the shared Talk preset. Text input, composition and menus take precedence. Escape cancels composition, then dismisses one editing layer at a time; only the unoccupied Live surface uses it for Panic. Ctrl+Shift+. always takes priority.

## 10. States

| State | What to show |
|---|---|
| Empty song | The working ruler and transport, with commands to add a track or import audio. No welcome screen. |
| Working | The current step and a way to stop it. Keep the input and the last result visible. |
| Failed | The operation that failed, beside its target, and how to recover. Keep edits and drafts. |
| Missing file or plug-in | What is missing and how to locate or replace it. Never substitute something else silently. |
| Device lost | What was kept, and an explicit way to restart. Never reroute the output automatically. |
| Conflict | Both values and only the choices that are valid. |
