# Design System: Foil DAW

## 1. Visual Theme & Atmosphere

Open directly into Arrange on Windows and macOS. Play, record, edit and review one song in one window. The timeline leads; conversation supports the selected music. Show the result in its editor, not just in a message. These rules describe supported interactions; each comparison prompt specifies one visible state, not every capability at once.

Default to Dark. Offer Light and System, which follows OS appearance without resetting work. Treat 60/30/10 as a visual budget: dominant neutral workspace, secondary neutral surfaces and at most a tenth for emphasis. Never fill a quota. Blue is the only UI accent. Track hues identify content; signal colors describe meters and operational status. No web navigation, marketing, card grids, nested cards, gradients, glow, colored shadows or decorative motion.

## 2. Design Tokens

Resolve roles through the active theme. The table below takes precedence over generated Material palettes and component defaults. Map the window to `--bg`, panels to `--panel`, inputs to `--control` and tracks to their own paired roles. Do not substitute generic primary, tertiary, surface or error ramps. No ad hoc colors or pure black or white surfaces. Use solid fills, including clip beds, so the same object reads identically over the grid and loop.

| Token | Dark | Light | Role |
|---|---|---|---|
| `--bg` | #111318 | #F2F3F5 | Charcoal or soft gray window base and timeline. |
| `--panel` | #161920 | #E6E8EC | Graphite or mist gray chrome, side panes and strips. |
| `--control` | #1D2129 | #F7F8F9 | Slate or paper buttons, fields, slots and value bars. |
| `--hover` | #252A34 | #DCDFE5 | Subtle neutral pointer feedback. |
| `--selected` | #303746 | #D0D5DE | Strong neutral fill for selected rows, tabs, targets and active toggles. |
| `--well` | #0C0E12 | #D5D9E0 | Recessed meter, fader, waveform and spectrum beds. |
| `--hairline` | #232732 | #CDD1D9 | Quiet dividers between regions and lanes. |
| `--outline` | #323846 | #B4BAC6 | Muted edges around resting controls, never the selection boundary. |
| `--text` | #E6E8EC | #1B1E26 | High-contrast labels, values, clip names and playhead. |
| `--text-2` | #9AA1AE | #525969 | Cool secondary ink for units, scale labels, metadata, inactive tabs and solid selection outlines. |
| `--text-3` | #646B7A | #8A91A0 | Faint nonessential ticks and disabled marks only. |
| `--accent` | #5B9DFF | #245FCA | Signal blue for the primary action fill and keyboard focus ring. |
| `--on-accent` | #111318 | #F7F8F9 | Contrasting ink on the primary action. |
| `--accent-ink` | #72ACFF | #174DA6 | Same blue tuned for proposal values and change symbols on neutral surfaces. |
| `--ok` | #3DD68C | #1E9E62 | Green meter below −12 dBFS and running engine indicator. |
| `--warn` | #F5B83D | #C98A0B | Amber meter from −12 through −3 dBFS, active mute and FX bypass. |
| `--danger` | #FF5C5C | #B62D38 | Red meter above −3 dBFS, clip latch, errors and Panic. |
| `--on-signal` | #111318 | #111318 | Dark ink on green and amber fills. |
| `--on-danger` | #111318 | #F7F8F9 | Contrasting ink on red fills. |
| `--track-01` | #CD97C3 | #92457E | Mauve identity mark and musical detail (Vocal example). |
| `--clip-01` | #2F2833 | #E3D7E2 | Muted mauve bed for matching clips only. |
| `--track-02` | #8EC6DE | #226780 | Sky identity mark and musical detail (Piano example). |
| `--clip-02` | #253038 | #D1DDE2 | Muted sky bed for matching clips only. |
| `--track-03` | #C1A3ED | #6A48A3 | Violet identity mark and musical detail (Strings example). |
| `--clip-03` | #2D2A3A | #DCD8E8 | Muted violet bed for matching clips only. |
| `--track-04` | #7EC9BA | #246D61 | Teal identity mark and musical detail (Bass example). |
| `--clip-04` | #223032 | #D1DEDD | Muted teal bed for matching clips only. |
| `--track-05` | #D5A484 | #8B512B | Copper identity mark and musical detail (Drums example). |
| `--clip-05` | #302A29 | #E2D9D5 | Muted copper bed for matching clips only. |
| `--track-06` | #C7C989 | #616622 | Olive identity mark and musical detail (Guitar example). |
| `--clip-06` | #2E302A | #DBDCD3 | Muted olive bed for matching clips only. |
| `--track-07` | #99A8C9 | #455C89 | Periwinkle identity mark and musical detail (Pad example). |
| `--clip-07` | #272B34 | #D6DBE4 | Muted periwinkle bed for matching clips only. |
| `--track-08` | #CF9AA1 | #914859 | Rose identity mark and musical detail (Harmony example). |
| `--clip-08` | #2F292E | #E2D8DC | Muted rose bed for matching clips only. |

Palette slots follow track identity across reordering, not row number. Use `--track-*` only for a small mark before the header name and the waveform or notes inside the paired `--clip-*` bed. Use `--text` for clip names. Never tint a lane or channel selection. Use neutral luminance and a solid outline for selection, `--text` for the playhead, and neutral brackets and shading for a loop. Mark proposals with + / − / Δ, a dashed contour and the proposed value. Put `--accent-ink` on a neutral backing. Never use signal colors for changes or as standalone text. Pair signal fills with contrasting ink, a label and an icon.

Geometry uses logical units at default scale. Scale type, spacing, controls, hit targets and pane minima together; resolve shared edges once at device scale.

- `--space-1` 4 inside controls, `--space-2` 8 between related controls, `--space-3` 16 for panel insets and groups, `--space-4` 24 between sections, `--space-5` 48 around empty states. The parent owns gaps; avoid double padding.
- `--radius-track` 2 for tracks, `--radius` 4 for controls, `--radius-overlay` 8 for overlays. Clip fills to their silhouette, not outward focus rings. `--border` 1 per shared edge; `--focus` 2 for the focus ring.
- `--compact` 24 for dense controls and slots; `--standard` 32 for forms and dialogs. Use `--compact` as the minimum hit width and height, including arm, monitor, M/S, power and checkboxes. A small glyph may sit in a full target. `--rail` 4 per fader or individual meter bar, `--thumb` 24×12 with a center line.
- Flat panes. Only menus, popovers and dialogs use `--shadow-overlay`: offset 0 8, blur 24, neutral black at 40% in Dark or 16% in Light.

## 3. Typography Rules

Load Plus Jakarta Sans 600 for titles, Geist 400/500 for body and controls, Wanted Sans for Korean with `word-break: keep-all`, and JetBrains Mono with `tabular-nums` for numbers, time, counts and units in fixed right-aligned columns. Ship or import all four, including the Korean face; declaring a fallback without loading it is insufficient. Never use Inter, Roboto, Arial or default system sans. Reserve room for signs, decimals, units and full badges before shortening names. Reveal long names on focus as well as hover.

Use 12px for labels and scales, 14px for body, tabs and buttons, 16px for time and tempo, 20px for measurements and 24px for major titles (tracking −0.02em, line height 1.2). The label size is the floor for all readable content, even in strips. Use `--text-2` or stronger for bar numbers, values, status and units. Shorten slot names or stack metadata rather than shrinking type. Align baselines. Use short sentence case and name the action and object: “Restart engine”, “Open file…”. Use an ellipsis when more input is required.

## 4. Component Stylings

### Commands and selection

Use native buttons for commands, links only for external resources. Default buttons use `--control` and `--outline`; quiet toolbar commands use ghost buttons. Give every icon an accessible name, label unfamiliar actions visibly and expose shortcuts in menus. Use one icon family. Tabs and segments share one outline with square inner joins. Mark selection on the item itself, never with a leading stripe. Keep critical controls available without hover.

Use actual buttons, labeled checkboxes and adjustable controls, not glyphs posing as inputs. Expose toggle state and value to assistive technology. Provide hover, pressed, disabled and keyboard focus-visible states even in the comparison exports. Never suppress a focus ring without a visible replacement. Use neutral selected surfaces for tabs, loop, play and audition; no colored selection bars or tab underlines.

### Inspector, tracks and editing

Show the selected track’s input, output, ordered inserts and sends alongside selected clip properties (take, bounds, gain and fades). When the Inspector folds, keep name, arm, monitor, mute and solo in each header. Align switches and values in fixed columns. Header and console selection follow the same track ID in both directions.

Groups take Arrange rows after the last track, in the same header column, unnumbered and marked with a console glyph. A group header offers Mute, Solo, volume and automation, never arm, monitor or input. Its lane holds no clips: a click selects the group and places the cursor, and clip moves, ranges, pastes and drops stay on track rows.

Use one time transform for ruler, markers, loop, playhead, audio, MIDI and automation. Distinguish bars from beats by luminance. Headers share exact lane heights and vertical scroll, including expanded takes. Draw actual envelopes, pitched notes with durations and discrete drum hits. Show automation points and distinguish editing a curve from changing its base value. Before moving, trimming, splitting or dropping, show affected lanes, snap position, bounds and result. Cancel leaves the source intact.

The collapsible **Arrangement Overview** above the ruler shows miniature lanes for the whole song. Use `--text-2` at about half opacity over `--well` for legible material outside the viewport. Preserve entry points, breaks and the ending. Never tile track hues. Draw the viewport with a solid `--text` outline, stronger than any lane. Pointer drag and keyboard pan move only the viewport, never playback or the loop. Seeking belongs to the ruler. Indicate an off-screen playhead in the overview rather than jumping to it.

Draw audio as a dense envelope of sample minima and maxima around a center line. Vary phrase lengths, attacks, decay and gaps by instrument. Do not draw a single zigzag, repeated diamonds or a decorative equalizer. Draw chords as simultaneous pitches, bass as individual notes and percussion as separate onsets. Continue repeated material to the clip end. Layer automation independently, leaving notes readable. Put EQ proposal labels on a neutral inset beside the affected content, with a dashed range inside any solid selection edge. Repeat Δ at both affected EQ slots, including unchecked proposals.

Double-click a clip or invoke Edit to open the matching editor. Align the piano roll’s pitch, start and duration with velocity bars and MIDI CC below. Audio stays a waveform. For comping, align the composite above its original takes. Swipe or select a range by keyboard, label the active take segment and update the composite without deleting takes. Overlay read-only previews on the source with distinct boundaries and labels; do not expose edit handles on previews.

**One clip, two views.** Drive Arrange, Edit and the Inspector from the same clip value, including live drag feedback, cancel, undo and redo. Scale audio around its original center by `10^(gain dB / 20)`. Scale MIDI note intensity and velocity stems from each original velocity. Never accumulate transformations or change the Piano volume curve. Keep these edits clip-local: adjacent takes, channel gain, captured meters and proposal data do not change. The edited projection survives closing Edit and changing the selected track. Commit one completed gesture as one history entry.

### Browser

Search and audition instruments, samples, effects and presets. Preview the destination, time and operation before commit. An instrument on an empty lane creates a track and its console channel in one Undo step. A sample creates an audio clip at the chosen time. An effect on a track appends an insert. Only **Replace…** on the specific insert or send slot replaces an effect. Provide the same commands by keyboard and menu, including **Add instrument track**, **Add to selected track** and **Return to timeline**. Keep the chosen insertion point while browsing.

### Console and Master

Pack fixed-width tracks, then groups, then returns from the left. Pin Master to the right edge outside the scrolling bank. Leave any surplus between the last return and Master as uninterrupted `--panel` space. Never stretch strips, draw empty channels or add a utility pane to fill it. When space runs out, scroll the bank horizontally without moving Master.

Separate groups and then FX returns from ordinary tracks with one neutral divider each, and a small group or FX identifier on each strip. Every strip except Master names its output (Master or a group) on a button that changes it or starts a new group. Distinguish the pinned Master as an output with a stronger name, gain and boundary. Emphasize the selected channel’s name and gain by weight and luminance, not another hue. Keep slot controls and complete numeric values accessible when the bank scrolls.

Align name, inserts, sends, pan, peak, vertical fader with stereo meter, gain and M/S across the bank. Use one density for the whole bank (§6). Reserve unused slot rows so every fader starts at the same height. Use neutral value bars for sends and center-origin pan. Keep gain, peak and limiter status readable at every density.

Use `--rail` in `--well` with `--thumb` for the fader. Place labels between fader and stereo meter. Use the same vertical map for all channels: −48, −24, −12, −6, 0 and +6 dB at 0%, 18%, 38%, 58%, 78% and 100% from the bottom, interpolating between marks. Center the thumb on **gain**, not peak. Inset endpoints to protect the thumb and labels. Emphasize unity. Label all six in `--text-2` in Standard and Expanded; in Compact label 0, −12 and −48, retaining other ticks and exact numeric readout.

Use two independent `--rail` bars with solid, stacked signal bands clipped to each live level. Follow the thresholds in the token table: the lower band stays green as amber and then red appear above it. Never tint the whole meter with the peak color or use the UI accent. Add a `--border` peak-hold line at the held level. Above the meter place a neutral numeric peak in dBFS and a square clip latch. Red headroom is not a clip: light the latch only on an actual overload; keep it until reset. Silence shows empty rails, no held line and −∞, not mute. Returns may still decay.

A fader and an assigned send must be operable, not pictures. Give each a named keyboard target, numeric readout and value in dB. Vertical gain uses the scale above for both drawing and pointer input; horizontal sends show a neutral value bar. Leave unused positions empty. Reflect gain in the corresponding header and Vocal sends in the Inspector during adjustment. Do not move the held peak when a control moves. The comparison prototype uses a captured signal snapshot, not a simulation of an audio engine.

**Channel Overview** is one collapsible row inside Mix, not another dock tab. Read input → ordered devices → output. Give each device its own labeled bypass toggle with visible state, separate from the editor button. A global rack bypass is not a substitute. Provide reorder commands and **Open editor…** for the native editor. Keep power controls aligned. Label mapped writable parameters T1, interpretable unmapped ones T2 and unsupported or read-only ones Manual. Flag Missing and Quarantined separately; never infer permission from appearance.

In Master, compare reference and output curves behind directly editable EQ points. Show measurement range, target and measured LUFS and True Peak in aligned columns. Recheck rendered output; explain a loudness shortfall when the peak ceiling wins. Listening compensation never changes export gain.

### Assistant, History and Music Diff

Beside the input, show branch, revision, tracks, bars, locks and read/write scope. Ask reads; Plan proposes steps and cost for separate approval; Agent writes only to an isolated proposal; Review reports findings without editing. Show running step, tool results, cost (label estimates) and Stop. Only one primary action per view: Send while composing a new request, Stop during execution, **Apply selected** during proposal review. Follow-up Send stays secondary during review.

History shows branches, switch, commits with author, time and parents, tags, checkpoints, restore and merge. Preserve uncommitted work before switching; block switching during recording. Checkpoint before agent work, switch, restore or merge. Partial restore adds a change without erasing unrelated work. Show both parents of a full merge.

Use the same flat Music Diff rows in both panels. Identify source and target branches, author, channel, bars, old and proposed values, selection count, dependencies and conflicts. Separate locating a row from checking it. Show differences on the actual notes, clips, controls or automation.

Distinguish the request selection from what will change. Show the affected parameter and scope with its values in both Assistant and History:

- **Track parameter · Entire track** changes the base value, not the automation curve. Flag existing automation that overrides it. A loop never limits a base edit.
- **Range automation** changes only the named parameter from the start boundary up to, but not including, the end boundary. For bars 5–8, start at 5.1.1 and resume the original curve or base value at 9.1.1. Preserve the sound outside the range. Mark the span in the lane and the corresponding device control, not an unrelated automation curve.

Compare A Before and B Preview at matched loudness over the same start, duration and output, solo or in context. Re-render only the selected combination when checks change. Keep unchecked proposals visible but out of B. Offer loop, partial apply, keep on a branch and Discard. Approval creates one undoable change; unchecked edits never enter the working copy or its history. Applying EQ alone leaves notes and volume automation untouched.

Keep the source → target branch pair intact on its own line if needed. Put the count beside the scope, not across the branch name. In review, keep audition, aligned changes and the approval controls together. Show the affected bars and the return to the original value next to the decision. Do not add nested cards, empty chat bubbles or filler. Toggling a checkbox updates the count and preview membership, never the underlying mix. With zero selected, disable Apply selected and explain why.

Use the available Assistant space for the decision, not decoration. Near the request, explain the proposed remedy and distinguish a hypothesis from a measured finding. Show the affected controls, lock state, permission and actual run status. Near approval, summarize the effective change and anything preventing audition. State when cost or analysis is unavailable; never invent a price, measured improvement or live model execution. Keep the details flat, aligned and short enough for the action row to stay visible.

**EQ range plot.** Use one linear dB axis for the baseline, ticks, labels and paths, not the console’s nonlinear scale. Compute `y = y₀ − gain × pixelsPerDb` from one origin and a positive scale factor. With 32 units per dB, −1.5 and −2.0 sit 48 and 64 units below zero. Use one time transform for both curves. Label the tracks or use a keyed solid/dashed legend so the lines remain identifiable without color. Before shows the current working values; Preview adds only checked, pending changes. Neither view hides edits already applied.

**Review states.** Store pending, included in Preview and applied as distinct facts. A checkbox chooses a proposal, not the selected track. Checking, toggling A/B, applying, discarding or undoing must update the Inspector, headers, timeline, EQ slots, plot, counts and decision controls together. Identify each state with words and shape:
- Pending: use a quiet dashed range, Δ and the proposed value. A check and a neutral row fill show inclusion only. Before retains checks and the count but removes all preview emphasis, including the value in the table.
- Previewing: use `--accent-ink` on proposal values, marks and plot lines only for changes in the effective audition set below. Name that subset next to B. Do not change track gain or Piano volume automation.
- Bypassed: a device bypass overrides audition, never selection or stored values. Show “EQ bypassed” on the affected route, review row and explanation. Remove the affected curve and preview emphasis from both A and B. Keep the range identifiable and allow other enabled changes to play. If a checked change cannot be auditioned, block the batch and explain how to re-enable the device or uncheck that row. Never silently skip, apply or re-enable it. Restore the current checks and A/B intent on re-enable. Bypassing the Compressor must not suppress EQ.
- Apply selected: change only the checked ranges. Replace their pending marks with solid, labeled automation. Show Applied, the actual values, an unsaved working copy, and one Undo for that batch. Leave unchecked rows pending and unchecked. Count only pending rows in the next decision.
- Discard: remove all remaining pending ranges and marks, restore their original values, and keep already applied edits. When no proposals remain, replace the decision buttons with the outcome. The comparison prototype must let the reviewer return to the prior state without reloading.

**Effective audition.** Keep stored edits, checked proposals, routing and current position separate. For B, evaluate each checked pending EQ on the active path at the transport position, not the viewport or selected clip. In 4/4 the example spans beats `[16, 32)` from song start:

| Condition | Display and effect |
|---|---|
| Before 5.1.1 | Preview ready. Show the original current value, not a live change. |
| 5.1.1 through the last instant before 9.1.1 | Preview active. List and emphasize only eligible EQs. |
| At or after 9.1.1 | Outside preview range. Return the current signal to its original value without deleting the proposal. |
| EQ bypassed, channel or Master muted, or another source soloed exclusively | Identify each blocked target and reason. Omit it from audition and its plot; retain checks and values. A muted soloed channel stays muted. |

Re-evaluate at range crossings, loop wraps, seek, route changes and history navigation. With looping off the effect ends precisely at the end boundary. A Before excludes all proposals. A stopped transport shows the audition position, not a claim of sound output. If every checked target is blocked, never report an active preview. Block approval of a batch containing a routing exclusion until the user restores the path or unchecks that row. The playhead alone does not limit approval. Never switch devices, clear mute or alter solo automatically. Applied curves remain stored; distinguish a range plot from the value at the playhead.

**One project history.** The toolbar, History panel and keyboard use one chronological Undo/Redo stack. Show the object and operation in the action description. Do not offer a separate Assistant undo stack. Group one continuous drag, one numeric commit or one approved batch into one entry. Record gain, send, pan, mute/solo, bypass, clip edits and approvals. A discarded proposal can be restored without marking the mix dirty. Preserve subsequent selection and audition intent across unrelated mixer edits. Checkbox, A/B, navigation, transport and typing are not project edits. Undo must not undo an unrelated later change out of order. A new edit after undo clears the redo branch. Indicate Unsaved relative to the saved project state, not the current panel. Keep the review-only prototype local; a browser save is not a disk project export.

## 5. Layout Principles

1. Title bar: preserve native window controls and drag space. Show project, branch, save state and Arrange / Mix / Master / Live.
2. Toolbar: show the active editing tool, grid, snapping, quantize, undo, redo and overview visibility.
3. Body: Inspector, headers, Arrange and at most one right panel (Browser / Assistant / History). Below the Inspector through the timeline, open either Edit or Mix; pressing the active switch folds the dock. The right panel continues beside the dock. No duplicate switcher.
4. Fixed full-width bottom transport, independent of the dock. Left: Inspector, Track list and engine (actual sample rate, buffer, DSP). Center: bar and time position, return, stop, play, record, loop, click, tempo, meter and key. Right: Edit, Mix, Browser. On narrow windows consolidate panel switches in View, keeping playback and Live safety visible.

Mix expands the same console. Return to Arrange at its previous dock height and timeline position. Master adds an independent output chain, measurement and export to the same project. Recording belongs to Arrange. Live has Song/Analyze and scenes including Voice. One fader bank edits independent Monitor and Broadcast values. Show the editing target separately from actual Out B status. Keep Talk, FX, Panic and actual broadcast status visible in the bottom transport even when the mixer replaces the Live workspace. Never show these Live-only controls in Arrange.

Switching panels or workspaces must not interrupt playback, alter routing, start broadcast or apply changes. Preserve selection by ID, loop, zoom, timeline position, per-panel sizes, search, drafts and comparison target. Allow resizing and clamp remembered splits to the current window.

## 6. Window Sizes

These are Foil layout targets, not measurements. Dimensions include borders. Review both themes at the minimum 640×480, default 1280×800 and at 683×768, 960×1080, 1080×1920, 1366×768, 1440×900, 1920×1080 and 2560×1440. Recheck OS scaling and interface zoom with longer labels and visible keyboard focus.

- Title 40, toolbar 40, transport 56. Body takes the rest. Arrangement Overview 32, expanded by default only at width ≥1120 and height ≥800. Ruler and markers together 48. Tracks default to 64, minimum 48. Channel Overview consumes 32 **within** the dock.
- At width ≥1120 start with Inspector / headers / right panel at 200 / 184 / 336. At ≥1680 use 224 / 208 / 400. Give surplus to the timeline. Protect a timeline minimum of 400; fold the Inspector first if needed.
- Below 1120 fold the Inspector and use headers of 160. Below 768 use 128 with name above controls. At narrow widths and height ≥1200, place the auxiliary panel in a 256-high band between timeline and dock. Otherwise switch it with the work area as a tab. Keep Browser’s non-drag commands and return path visible. Move secondary tools into More.
- An open Arrange dock takes 36% of body height clamped to 240–480. If subtracting band and dock leaves less than 240 for the timeline including ruler, fold the dock and switch Edit or Mix into the work area instead. Never scroll the whole window. Scroll only overflowing timelines, lists and channel banks, with scrollbars at their own edges.
- Only the Live mixer takes 38% of window height clamped to 304–760. Below height 600 switch between Live workspace and mixer. Standard strips are 88 wide; below width 768 Live strips use 64 and move inserts and sends into menus. Retain safety controls in both views.

### Mixer density

Choose density by usable strip height **after** subtracting the open Channel Overview once, not by window width or workspace name. Reserve four `--compact` rows: name and peak above the fader, gain and M/S below. Insert the routing and pan rows between name and peak. Rows include boundaries and padding; give all remaining height to the fader and meter.

| Usable height | Density | Routing and pan | Minimum fader / meter height |
|---|---|---|---:|
| 208 to <264 | Compact | One row: insert count, send count and pan. Each count opens its slot list. | 88 |
| 264 to <336 | Standard | Three rows: first insert, first send, pan. Show additional slot counts with access to the full lists. | 96 |
| 336 and up | Expanded | Five rows: two inserts, two sends, pan. Keep further slots accessible in each list. | 120 |

In a project, every strip also has an output row: Compact reuses the track number row for it, and Standard and Expanded add one, so their thresholds are 20 higher (284 and 372). Use `--compact` for each routing row. In narrow Live strips the menu rule above takes precedence: retain only pan in this group. Keep all slots keyboard-accessible. At 1280×800 the default open Mix dock is 240; with the overview open, 208 remains. Compact uses five rows in total, leaving 88 for the fader. If a resize would leave less than 208, fold the overview first, then use the full work area rather than clipping the strip.

### Default Arrange window · 1280×800

This is a separate working-size study, not a scaled-down comparison frame. Keep native typography and targets. The body is 664 high. Inspector 200 + headers 184 + timeline 560 + side panel 336 use the entire width. The side panel runs beside the dock. The upper area is 424 high with Mix open.

- Open with bars 3–10 visible at 70 units per bar. Show the end of Intro, all of Verse and the start of Chorus. The overview window spans 2/64 to 10/64 of the song. Loop bars 5–8 at x=140–420 and place the playhead at x=175 in the timeline, not window coordinates. Pan across the first 16 detailed bars. Keep labels legible at a cropped clip edge.
- After the 32-high overview and 48-high marker/ruler, show seven full 49-high lanes plus a single divider. All eight tracks exist; reach Harmony by scrolling the linked header and lane area, keyboard or selection. Keep the time header and transport fixed.
- Compact Mix occupies 944×240 including Channel Overview. Its 208-high strips use 88 units for fader and meters. Label 0, −12 and −48, retaining all six ticks. Use a single insert-count / send-count / pan row; counts open the actual slots and preserve EQ state cues. Keep nine 88-wide strips visible, two 32-wide bank controls and an 88-wide pinned Master. Scroll one strip to reach Delay. Do not shrink the strips or crop the last channel.
- Keep the Assistant request, branch, checkboxes, A/B, range, effective status and decision together. Use progressive disclosure for the rationale and run details, not for a blocking reason. Allow only the overflowing pane to scroll. Identify the prototype as a visual audition with captured meters, illustrative audio envelopes and no live analysis, playback engine, external plug-ins or disk persistence.

### Initial Arrange comparison only

At 1920×1080 override the initial splits and track height for these studies. Do not render study letters or names. Use normal responsive rules at other sizes. Body height is 1080 − 40 − 40 − 56 = 944. Timeline width is window width minus the three columns; each of eight lanes takes (944 − 32 − 48 − dock height) / 8. All docks fit 11 × 88 = 968 across, including the pinned Master.

| Study | Inspector | Headers | Right | Mix height | Timeline width | Lane height | Usable strip height | Gap before Master |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A · Studio | 240 | 224 | 336 | 384 | 1120 | 60 | 352 · Expanded | 616 |
| B · Modern | 200 | 192 | 368 | 320 | 1160 | 68 | 288 · Standard | 584 |
| C · Agent | 208 | 192 | 480 | 352 | 1040 | 64 | 320 · Standard | 472 |
| D · Hybrid | 208 | 192 | 432 | 368 | 1088 | 62 | 336 · Expanded | 520 |
| D.1 · Hybrid refinement | 208 | 192 | 432 | 368 | 1088 | 62 | 336 · Expanded | 520 |
| D.2 · Hybrid review | 208 | 192 | 432 | 368 | 1088 | 62 | 336 · Expanded | 520 |

Studio groups controls by signal path with a compact change list. Modern keeps tools inline and gives the arrangement and faders priority. Agent aligns before/after columns with matching EQ marks in the Inspector, headers and console. Hybrid pairs a routed Inspector and Expanded mixer with inline header controls, a second metadata line and a flat before/after comparison. Its timeline uses 68 units per bar; the EQ spans start 272 from the left and end at 544, with the playhead at 306. These coordinates belong to the timeline, not the window.

D.1 holds D’s geometry fixed to test the linear EQ plot, synchronized decision states, adjustable strips and phrase detail. At this size keep the gain and M/S rows separate. The plot belongs within the flat review area, not in a new panel.

D.2 preserves this opening frame. Review the same proposal with EQ enabled and bypassed, then interleave a manual mixer edit and a partial approval in History. Exercise the alternate dock and side panels in place, not as extra windows. Keep the original snapshot stable until the user operates transport. This prototype visualizes the listening state and captured meters; it does not play or analyze audio.

### Shared comparison session

Use the same snapshot for every layout, not as product defaults. The wide studies show bars 1–16 of a 64-bar song; the default window opens on bars 3–10. Set 92 BPM, 4/4, B♭ major. Loop bars 5–8. At 5.3.1 (00:11.739) audition only the checked Vocal EQ change. All channels are unmuted, no solos, no clipping. Slot order is significant. Rev and Dly are sends to Reverb and Delay; the last three columns are distinct controls or readings.

| Channel | Inserts | Sends (dB) | Pan | Gain (dB) | Held peak (dBFS) |
|---|---|---|---|---:|---:|
| Vocal | EQ, Comp | Rev −12, Dly −18 | C | −2.4 | −6.2 |
| Piano | EQ | Rev −16 | L8 | −6.0 | −9.4 |
| Strings | — | Rev −10 | R12 | −8.2 | −∞ |
| Bass | Comp | — | C | −4.5 | −7.8 |
| Drums | Glue | Rev −22 | C | −3.0 | −2.1 |
| Guitar | EQ | Rev −18, Dly −20 | R18 | −7.5 | −14.2 |
| Pad | EQ | Rev −14 | L16 | −11.0 | −16.0 |
| Harmony | EQ | Rev −12 | L14 | −7.5 | −∞ |
| Reverb | Plate | — | C | −6.0 | −18.4 |
| Delay | Tape | — | C | −8.0 | −19.5 |
| Master | Limiter | — | C | 0.0 | −1.4 |

For this still, the left bar reaches the held peak and the right trails by 2 dB on active channels. Keep the performance deterministic across renders and layouts; only change the visible window and time scale. The default window crops the same session to bars 3–10. Do not duplicate a short pattern to fill the screen.

- Bars 1–16: B♭, Gm, E♭, F, one chord per bar. Vary Piano inversions, broken chords, velocity and note releases. Sustain common Pad tones across changes. Strings enter at bar 9. Fingerpick Guitar through bar 8, then switch to accented strums with varied decay.
- Bars 5–16: show two unequal Vocal phrases with short breaths before bars 7 and 9, then longer sustained peaks. Harmony answers with gaps in the chorus. Bass plays roots on beats 1 and 3 with pickups into bars 9 and 13. Vary eighth-note hats over kick on 1/3 and snare on 2/4, with fills in bars 8 and 16.
- The overview’s first quarter matches those entries. Continue verse and chorus at 17–32, a sparse break at 33–40, full chorus at 41–56 and a thinning outro at 57–64.

## 7. Motion & Interaction

Never move focus or the timeline on incoming results. Only explicit navigation to a change reveals its channel and bars. Remember the prior editor, scroll position, selection, zoom and cursor; restore them when comparison closes. History must locate the same change by persistent identity. Do not reset a running loop when toggling panels.

- F2 toggles Edit, F3 Mix, F5 Browser. Space plays or stops. In Live, T toggles Talk. Esc dismisses the topmost overlay first and restores focus to its trigger; otherwise in Live it invokes Panic. Provide a separately assignable focus-independent Panic shortcut and a persistent button. Protect text editing and Korean IME composition from ordinary shortcuts. Follow Windows Ctrl and macOS ⌘ conventions.
- Tab follows visual task order; arrows navigate lists, Space on a focused checkbox toggles it, and Enter invokes the focused command. Support keyboard selection, audition, editing, apply and cancel. Return focus to the initiating control or nearest surviving object.
- Use Ctrl+Z on Windows or ⌘Z on macOS to undo, with Shift to redo. Keep native text undo, IME composition and focused controls ahead of project shortcuts. In D.2, Space controls the visual transport. F2/F3 switch the shared Edit/Mix area, F5 opens Browser or restores the preceding tab. Make track and clip selection, device editor entry, History and returning to Assistant keyboard-accessible. Enter or double-click opens the selected clip for editing; Esc dismisses the device editor first. Selection refreshes Inspector and channel routing without retargeting a pending request.
- In the comparison session, drag gain vertically (−48 to +6 dB) and sends horizontally (−48 to 0 dB). Support arrows, Shift for fine adjustment, Home/End for bounds and direct numeric input. Enter confirms, Esc cancels. Double-click resets a fader to unity or a send to its stored session value. Keep keyboard focus visible at both ends of the range.
- Update meters from signal data. Keep pane switches immediate. Only overlays may transition, within 120ms; switch instantly under reduced motion. No decorative animation.

## 8. States

| State | Visible feedback and recovery |
|---|---|
| Rest / hover | Show the affordance at rest; use `--hover` for pointer feedback without revealing essential actions only on hover. |
| Focus-visible | Draw the `--focus` ring in `--accent` against neutral space, independent of selection. Keep it clear of clipping. |
| Pressed / open | Immediately inset the control with a strong inner edge. Retain the pressed appearance until its menu closes. |
| Selected / checked | Use `--selected` and stronger text for rows and tabs; retain the paired bed for clips. Draw a solid inner `--border` in `--text-2` around the selection. Show a check for inclusion in the preview. Keep the keyboard ring outside and put dashed proposal marks on the affected span or value, never over the selection edge. |
| Disabled / read-only | Suppress disabled hover and presses; give a readable reason nearby. Read-only objects remain inspectable and playable, with a lock label and a path to request access. |
| Loading / analyzing | Keep input and last results visible, label the active step and prevent duplicate submission. Stop halts new work, not completed takes or the proposal. Discard drops the proposal; ignore late results for discarded requests or other songs. |
| Error / offline | Name the failed operation next to its target. Keep edits and drafts. For model errors or offline providers, offer reconnect or model selection; check completed steps before resuming. For permission denial, show the denied scope and request access separately. |
| Empty project | Show the working ruler and transport with Add instrument track, Import audio… and recording setup. No welcome dashboard. |
| Device disconnected | Stop affected recording, show the preserved range and recovery location. Reselect the device and explicitly restart the engine; never redirect broadcast automatically. |
| Missing or failed plug-in | Preserve state and show the cause. Bypass failed effects, mute failed instruments, identify quarantined items and mark incomplete renders. Offer reconnect, available frozen audio or explicit replacement. |
| Original / pending | Label the intact source Original. Label the isolated proposal Pending; preview never writes. Explain missing dependencies and block approval until resolved. |
| Conflict | If the base changed on the same object, show both values and only valid choices: keep current, use proposed or preserve on a separate track. Revalidate before applying. On failure keep the current version. |
| Applied | Replace pending marks with an Applied label, actual values and a History entry for the approved subset. Offer Undo. |

In Live, mute Out B until connection is verified and broadcast explicitly enabled. Switching the fader target never switches output. Chat and Click stay monitor-only, including downstream sends. Talk temporarily bypasses reverb, delay and pitch correction and restores their preceding states on exit. FX bypasses tone processing only, never opens Edit. Neither defeats output protection. Keep proposals monitor-only until separate broadcast approval. Panic immediately mutes all outputs and latches until manual resume; reconnect, scene changes and Undo cannot clear it.
