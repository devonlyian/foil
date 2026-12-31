# Foil — Product requirements for an AI-native DAW (PRD v2.2)

> **Foil is an open-source desktop DAW where musicians compose, arrange, record, mix and master with AI in the same project they play and edit by hand.** They can audition an AI-generated version alongside the original and keep just the bars or settings they like.

This document defines product goals and release criteria, not the current implementation. **Windows and macOS are equally required from the first release.** Foil uses Rust and GPUI Kit. The current Live Set is an independent monitor-only document. Pinned project arrangements and broadcasting remain separate release goals.

## 1. Product goals and scope

### 1.1. Users and their needs

| User | What is difficult today | What they should be able to do in Foil |
|---|---|---|
| Composers and producers | Changing one instrument or a few bars in a finished AI-generated recording is difficult. | Develop an 8-bar sketch into several arrangements and keep only the notes or tracks they want. |
| Vocalists and cover artists | Comping takes and adjusting plug-ins can cost them the original tone and performance. | Preserve the original recordings, combine the best passages and refine the vocal with their own plug-ins. |
| Mixing and mastering engineers | It is hard to tell what changed or whether a mix only sounds better because it is louder. | Inspect parameter changes and measurements, listen at matched loudness, then export the deliverables. |
| Live singers and streamers | Backing tracks, chat, click and vocals need separate monitor and broadcast mixes. | Open the song they were working on, sing with low latency and keep private audio out of the broadcast. |

### 1.2. Product principles

1. **Editable results.** An arrangement consists of tracks, MIDI notes, audio clips, devices, routing and automation. Closing the chat must not interrupt any musical work.
2. **Experiment without losing the original.** By default, AI works in a separate proposal. It must not change the working copy, recordings or broadcast before the user has listened and approved the changes.
3. **Separate measurement from taste.** Show evidence of clipping, loudness and frequency conflicts. Let the user decide which arrangement or tone sounds better.
4. **Local first.** Recording, editing, version control and rendering must work without an account, internet access or an AI subscription. AI operates within the user's choice of models and spending limits.
5. **Real-time audio comes first.** Playback and recording must not wait for model responses, project saves, plug-in scans or version comparisons. Show measured or estimated latency. Do not promise zero latency.
6. **A customizable workspace.** Users can add languages, themes and editing tools without rebuilding the app. Personal preferences and installed extensions must not change the music in a project.

The first stable release should let one person finish a song and perform it live. Mobile and web editors, real-time multiuser collaboration, remote repository hosting and training a large music generation model in-house are not required.

## 2. Core workflow: making a song

| Stage | User action or request | Observable result |
|---|---|---|
| Sketch | “Write 8 bars of a piano ballad in B♭ major at 92 BPM.” | A MIDI clip plays through a built-in instrument. The user changes the last note in the piano roll. |
| Edit a passage | Select bars 5–8 and ask, “Make just this part sound more subdued. Keep the last note.” | Confirm the range and the note to protect. Highlight only the notes that changed. Bars 1–4 and the protected note remain intact. |
| Try arrangements | “Save this version and make two arrangements: acoustic and full band.” | Two branches start from the same commit. The user loops each version without changing the original. |
| Combine versions | “Bring just the guitar solo from bars 49–56 of the band version into the acoustic version.” | Show the guitar clips and the instruments, effects and sends they need. If the range is missing or the versions differ in length, confirm placement first. |
| Record | Record three vocal takes, then choose the first for the verse and the third for the chorus. | Create one comp while preserving all three takes. The user can restore just the vocal from a previous version. |
| Mix | “The vocal gets buried in the backing. Soften the harsh highs but keep the breath sounds.” | Analyze masking, resonances and sibilance in the selection. The user can audition the vocal EQ and backing changes separately and apply only the EQ. |
| Master | “Use a little less bass than the reference. Get it ready for streaming.” | Provide targets, measurements, a mastering chain and loudness-matched comparisons. Tag the approved version and export a WAV and stems. |
| Perform live | Export a backing without the lead vocal, add it to a Live Set and select the song. | Load the vocal preset without starting playback. Play starts the copied backing. The production mix stays intact. |

## 3. DAW workspaces and tools

### 3.1. Production views and the performance document

| Workspace | Primary tasks | Retained state |
|---|---|---|
| **Arrange** | Multitrack timeline, recording, piano roll, audio editing, song structure and automation | Track and clip IDs, tempo map, selection and playhead position |
| **Mix** | Channel strips, inserts, sends, buses, sidechains, meters and analysis | The same devices, parameters and automation as Arrange |
| **Master** | Edit the mastering chain, compare references, measure the final result and export | Mastering settings separate from the source mix, and the output version |
| **Live** | Choose a song, play its backing and switch vocal presets and scenes | An independent `.foil-live` set, copied audio, per-song settings and one shared Talk preset |

Assistant and History belong to the production project. Switching views must not change the sound, apply edits or acquire devices. Live takes the monitor output only on Play or explicit microphone activation.

### 3.2. Composition and arrangement

- Support audio, instrument, group and FX return tracks and a master bus. Convert between bars and beats and elapsed time. Store time signatures, tempo changes, key, chords and section markers.
- Provide timeline selection, move, duplicate, split, join, trim, loop, snap and range editing across tracks. Show the unit of the edit and affected tracks before execution.
- Let users edit pitch, start, duration, velocity and MIDI CC in the piano roll. Support chord progressions, inversions and voicings, transposition, quantize strength, swing and humanization. Save the resulting notes even for randomized transformations.
- Support external MIDI keyboards, computer keyboard input, MIDI file import and export, and built-in synths, piano sounds, samplers and drum kits. The core workflow must play back without a commercial instrument.
- Show generated audio and separated stems as new audio clips. Do not describe audio as editable MIDI unless it has been converted to notes.

### 3.3. Recording and audio editing

- Provide per-track record arming, input selection and monitoring, simultaneous multitrack recording, count-in, loop takes and punch in/out. Align recordings using input latency and the user's calibration offset.
- Never overwrite source samples. Store clip ranges, gain, fades, crossfades, pitch and time transformations and take selections as edit data. Original takes remain selectable after comping.
- Freeze renders a track to audio while retaining its instruments, plug-ins and automation. When Bounce creates a new track, separate the audition paths so the source and result do not play together.
- Stop recording on input loss or insufficient disk space. Report the preserved range and recovery location. Canceling or discarding AI work must not discard completed takes.

### 3.4. Mixing, analysis and mastering

- For each channel, let users edit gain, pan, Mute/Solo, insert order and bypass, pre- and post-fader sends, group and bus outputs, and sidechains. Reject routing cycles before applying changes.
- Provide built-in EQ, compressor, gate, de-esser, reverb, delay and limiter. Let users draw or record volume, pan and device parameter automation. Distinguish a change to the base value from an edit to an existing automation curve.
- Analyze a full song, loop or selected tracks. Show integrated and short-term LUFS, true peak (dBTP), RMS and crest factor, stereo correlation and width, band energy and inter-track masking with their positions and measurement ranges.
- For vocal analysis, guide the user through a 30–50 second recording with low notes, high notes and silence, or accept a file. Compare energy below 80 Hz and in the 150–400 Hz, 2–5 kHz and 8–12 kHz bands, the top 5 resonances, the incidence of sibilance at 5–10 kHz and the noise floor. Mark passages with insufficient evidence as not measurable.
- **Master** adds an editable processing chain on top of the mix. The user sets the LUFS target and peak ceiling. An example for streaming is −14 LUFS / −1 dBTP, not a universal platform requirement. Compare tonal balance and loudness against the reference separately.
- Render through the final output stage and measure again. Prioritize the peak ceiling over target loudness and explain any shortfall. Loudness compensation for comparing the pre-master and master affects listening only, not the exported file.
- Import WAV, FLAC and MP3. Export WAV and FLAC mixdowns, aligned stems and MIDI. Specify the output range, sample rate, bit depth, effect tails, whether to include the mastering chain and the source version. A regular export must not apply mastering twice.

## 4. Assistant — an agent for project editing

### 4.1. Permissions and modes

| Mode | User request | Permitted actions |
|---|---|---|
| **Ask** | “What's clashing with the bass here?” | Read and analyze the project only. |
| **Plan** | “Show me how to turn this loop into a 3-minute song.” | Propose targets, steps, instruments, materials and estimated cost. Execution requires separate approval. |
| **Agent** | “Add backing vocals only to the second chorus.” | Edit, render and reanalyze in an isolated proposal. Bring only approved changes into the working copy. |
| **Review** | “Find problems before I release this.” | Report locations, measurements, severity and proposed fixes. Handle requests to make changes separately in Agent mode. |

Enforce read-only modes at tool execution time, not in prompts. Built-in chat and external agents follow the same rules. Edit approval does not authorize file overwrites, external transfers, installation of new models or plug-ins, starting a recording or enabling broadcast.

### 4.2. Request lifecycle

1. **Fix the scope.** Capture the project, branch, revision, selected tracks, notes and bars, playhead position, locked objects, available devices and user constraints at request time. If “here” is ambiguous, ask what the user means first.
2. **Gather context.** Read the song structure and summary first. Fetch only the notes, parameters and analysis needed. Read the latest state again after manual edits. A conversation summary is not a substitute for project state.
3. **Run tools.** The model proposes structured edit commands. The host validates IDs, units, supported ranges, permissions and references. If any command fails validation, reject the entire batch and return the reason.
4. **Verify.** Render the target passage and measure before and after under identical conditions. Use hybrid verification (§4.3) when appropriate. If the result still misses the target, retry only within the call, time and cost limits. Do not claim to have listened to the audio when only numerical analysis was performed.
5. **Review and apply.** Show the tracks, bars and values that changed, the actual results and any exclusions. The user can audition A/B, apply all or part, give further instructions, keep the proposal on a separate branch or discard it. One Undo reverses one approved batch.

While a request runs, show the current step, tool results, cost and a way to stop. **Stop prevents further execution; Discard removes the proposal.** A late result from a render that could not be canceled must not affect discarded work or another song. After a disconnect, check which commands completed before resuming. Label uncertain costs as estimates.

### 4.3. Music tools and model connections

- Shared tools expose session and selection queries, chord progression, MIDI and clip editing, track, bus, plug-in and automation changes, range rendering, analysis, mastering, version comparison and proposal creation. Models do not click screen coordinates or write values directly into the audio callback.
- A coordinator divides composition, arrangement, mixing, mastering and per-device sound design into tasks. Run independent analyses and proposals in parallel, but verify interacting changes such as EQ and compression in the same chain in sequence. Use separate branches for different arrangements.
- Target bring-your-own-key providers (OpenAI, Anthropic, Gemini, OpenRouter), local models such as Ollama, and user-installed Codex and Claude Code integrations. Show support for tool calls, audio input and cost reporting by provider. Each external provider sets its own fees and authentication requirements.
- **Model connections for built-in chat** are distinct from **the MCP server that lets external tools control Foil**. MCP is off by default. Restrict it to local loopback, require authentication, allow access revocation and grant write permissions per project. Record the author and request ID for external calls too.
- Keep project-specific creative intent, references, user preferences and conversation history distinct. Users explicitly save sounds or chains they want to reuse in other songs. Switching chat branches does not switch the musical version.
- **Hybrid verification is optional.** For models that accept audio, provide a rendered excerpt, DSP measurements (JSON) from the same version, tracks and range, and the song context needed to interpret them. Use 5–15 seconds within the selection. Do not extend a shorter selection in either direction. Report the actual range and input types and distinguish the model's assessment of tone from measured facts.
- The default cloud payload is the request plus necessary project summaries and measurements. **Rendered excerpts follow the same audio transfer rules as originals, stems and references.** Before sending audio externally, show the provider, tracks, range and version to be sent and obtain consent separately from edit approval. Never send audio outside that scope. If the user declines or the model lacks audio support, verify with DSP measurements alone and disclose the limitation.
- Keep API keys in the OS credential store, never in projects, logs or version history.

## 5. History — version control for music projects

### 5.1. Saving and undoing changes

Use the concepts of Git commits and branches without requiring users to install Git or learn its commands. **Branches represent versions of the music project, not the chat.**

| Feature | Behavior and preservation rules |
|---|---|
| Undo / Redo | Treat one fader drag, one recorded take and one approved batch of changes as one step each. |
| Autosave / Checkpoint | Record recoverable edits as the user works. Create a recovery point immediately before AI execution, version switches, merges and restores. Autosave never overwrites a user's commit. |
| Commit / Tag | Record parent commits, the project snapshot, author, time and description. Attach names such as `Demo`, `Vocal approved` and `Release 1.0`. |
| Branch / Switch | Create a version from a snapshot of current work or a past commit. Store each branch's base commit and uncommitted changes separately and restore them on return. Do not switch branches while recording. |
| Music Diff | Show changed objects and ranges between two versions and alternate playback at the same position. |
| Apply selection / Partial restore | Bring selected tracks, clips, takes, effects or parameters from another version into the working copy as a new change. Preserve unrelated later edits. |
| Merge / Revert | Compare changes on both sides relative to a common ancestor. Record both parents for a full merge. Revert a commit by adding an inverse change, not by deleting history. |

### 5.2. Music Diff and conflict resolution

- **Structure:** Compare track additions, deletions and order, bars and tempo, clip moves, active takes, MIDI pitch, duration and velocity, routing, plug-in order and automation curves. Match objects by persistent ID rather than name or display order.
- **Sound:** Jump to a changed passage and compare it at matched loudness using the same start, duration and output path. Support both solo and full-mix playback. If tempo maps differ, distinguish bar-based alignment from elapsed-time alignment. Flag limitations when devices cannot be reproduced.
- **Partial application:** If the target branch lacks instruments, samples or sends required by a guitar solo, show the dependencies that must accompany it. Do not apply until they are resolved. Render the new combination whenever the selection changes.
- **Concurrent editing:** Users can edit or record another track while AI works. At application time, compare the base revision with the working copy. Do not automatically overwrite changes if both sides edited the same note or parameter, or if one side deleted the object.
- **Conflict resolution:** When applicable, offer to keep the current version, choose the proposal or preserve it on a separate track. Do not automatically merge or average opaque plug-in states or recorded waveforms. Revalidate after resolution and preserve the pre-application state on failure.

#### Bringing a passage into another version

Ranges include the start and exclude the end. For example, bars 49–56 run from the first beat of bar 49 up to, but not including, the first beat of bar 57. Show the source and target positions in bars, beats and elapsed time alongside the resulting end position. Do not implicitly change other tracks or the target tempo map or time signatures.

| Condition | Default behavior and requirements for applying changes |
|---|---|
| Different tempo maps for audio | Place the audio at the confirmed start and preserve its original playback duration. If it differs from the target range, show the difference and confirm placement. Do not trim or stretch automatically. Apply nondestructive time stretching to fit the target beats only when selected by the user. |
| MIDI or time signature changes | Preserve MIDI offsets from the start and durations in beats. When time signatures differ or corresponding bars do not exist, confirm the target start and resulting range rather than relying on bar numbers alone. |
| Replacing part of an automation curve | Anchor the target curve's values at both boundaries and preserve values and interpolation outside the range. Join continuous values inside the selection and retain discrete transitions for stepped values. Do not apply automatically if the original curve outside the selection cannot be preserved. |
| Missing sidechain source | Block application until the source bus is included or the sidechain is connected to a target bus. If the user explicitly chooses to disconnect it, retain the original reference and mark it unconnected. Never substitute another input automatically. |

Whenever placement, time stretching or connections change, recheck routing cycles and dependencies and let the user audition the result again. Apply the approved passage and its dependencies together and undo them in one step.

### 5.3. Storage format and portability

- Keep the `.foil` project file, recordings, samples, frozen tracks and version objects together in the project folder. Deduplicate media by content hash. Creating a branch or changing one EQ setting must not copy the source WAV again.
- Journal edits for recovery and store commits as immutable snapshots that share unchanged objects. The last complete version must open even if the app quits between writing files and updating references. Exclude snapshots and media referenced by branches, tags, recovery points or Live sets from cleanup.
- Store project paths as relative paths. Let users collect external files into the project and relink missing files. Store each plug-in's format, unique ID, version, parameters and state separately from OS-specific installation paths and audio device mappings.
- If a plug-in is missing or incompatible when moving between Windows and macOS, preserve its state and offer frozen audio, a replacement device or relinking. Do not bundle commercial plug-in binaries with the project. Identical sound across different environments is not guaranteed.
- Exclude waveform caches and regenerable previews from history. Record the format version and retain the original during migration. Version control does not replace an external backup against disk failure.

## 6. Live — vocals, backing and broadcast

### Current scope: independent Live Set

A set has up to 256 entries. Copy selected WAV, MP3 and FLAC files into the set folder and deduplicate by SHA-256. Repeated entries share beat and key corrections but not transposition, loops, vocal presets or scenes. Save neither the device mapping nor runtime switches. The set cannot import a `.foil` project, follow a branch, record or feed Out B.

**Live Set acceptance (separate from AC-17):** Select A without playing, then press Play. Switch Talk on and off without interrupting the backing. With looping off, EOF leaves A and its last scene selected at zero. Choosing B during A fades out A’s backing over 20 ms and loads B’s starting scene without starting B. Do not prefetch, queue or automatically select another song. Pause alone keeps position. Talk works without a song, persists across selection and returns to the selected song’s last scene, or silence if none. It cannot enable input or release Panic.

Use 44.1 or 48 kHz and fixed blocks of 32, 64, 128 or 256 frames. Cap vocal processing including limiter at 30 ms; the 50 ms round-trip target requires actual device measurements. The following routing and arrangement goals extend beyond this monitor-only scope.

### 6.1. Routing and performance

| Path | Behavior |
|---|---|
| Vocal | Mono or stereo input, pre-gain, a gate, EQ, compressor, de-esser and pitch correction chain, and sends to spatial effects |
| MR / Backing | Project backing, a local file, or a separate system or hardware loopback input. Analyze the 2–4 kHz band for conflicts with the vocal. |
| Chat / Click | Incoming chat audio, metronome and count-in are for monitoring only. Never send them to the broadcast bus or its downstream sends. |
| Reverb / Delay | Parallel FX returns, low-end cleanup, tempo sync and reverb ducking while the vocalist sings |
| Out A · Monitor | A personal mix for headphones or speakers. Adjust Chat, Click, backing, vocals and returns independently. |
| Out B · Broadcast | A separate hardware or virtual loopback output for Discord or OBS. Keep it muted until the destination connection is verified. |

One fader bank edits either Monitor or Broadcast. **Changing the editing target does not change the actual output path.** Do not assume chat can be separated automatically from a system source that already includes it. Guide users to a dedicated input and let them audition Out B alone before broadcasting.

- Provide a backing waveform and A–B loop, automatic BPM and key analysis, transposition by ±6 semitones, and synchronization of pitch correction Key/Scale and tempo-based effects. Let users correct analysis with a first-beat marker, ±10 ms adjustments, ½×/2× and a dynamic beat map. Remember song-specific corrections by file hash.
- Provide click sound and volume, count-in, a fade into the first phrase, and scenes and shortcuts for ballads, rock, spoken introductions and voice chat. Scenes are mix settings recalled during a performance, not project commits. Optionally keep the app in the system tray or menu bar.
- **Talk** temporarily disables reverb, delay and pitch correction and restores their previous states on exit. **FX** bypasses tone processing only. Neither action disables output protection or monitor-only routing.
- **Panic** mutes every output without waiting for AI or UI work. Device reconnection, scene changes and Undo must not clear it. Only the user can resume output. Place a −0.5 dBTP safety limiter at the end of the live output chain and verify actual latency and output peaks.
- Exclude lookahead and linear-phase devices that exceed the latency budget from the live monitor path and show why. Leave the production chain untouched. Play AI comparisons only in the monitor mix. Applying a change to broadcast requires separate user approval.

### 6.2. Future project integration: pinning and updating a performance arrangement

- A **Live set** references a specific arrangement snapshot in the same project. Choose a commit or tag, or freeze uncommitted work into a new snapshot. The set does not follow a moving branch or tag. It can use frozen backing stems from that version when needed.
- Store lead vocal exclusions, scenes, beat grid corrections, transposition and per-output mixes in the set. Recalling a scene does not change the base arrangement. If a track is deleted or the song length changes in Arrange, the existing set only indicates that a new arrangement is available.
- **Update arrangement** is available only after playback and recording have stopped and Live output is off. Before applying the update, show differences in track IDs, excluded vocals, backing duration, tempo, time signatures, loops, beat grid and scene connections. Do not replace missing tracks automatically based on similar names.
- Once the user resolves missing connections and ranges, auditions the result and approves it, replace the base snapshot and set settings together. On validation failure or cancellation, keep the existing set. Do not automatically enable output after an update.

## 7. Platforms, audio plug-ins and user extensions

### 7.1. Cross-platform requirements

| Area | Windows | macOS |
|---|---|---|
| Required target | x86_64 MSVC | Apple Silicon arm64 |
| Audio | Prefer ASIO for audio interfaces. WASAPI Shared is the default path. Exclusive requires separate implementation and verification. | CoreAudio, input permissions and device switching |
| Plug-ins | VST3, CLAP | VST3, CLAP, AU |
| Native editors | HWND, with management of the module's message loop and creation and teardown threads | NSView, with window lifecycle management on the AppKit main thread |
| Distribution | EXE or MSI, code signing for the stable release | DMG, Developer ID signing and notarization for the stable release |
| Verification | Native Windows CI and a physical audio interface | Native macOS CI and a physical audio interface |

- Use the same core and project format on both operating systems from the first build. A milestone does not pass if a required workflow fails on either platform. Windows ARM64, Intel Mac and Linux (JACK/PipeWire) are candidates for additional support.
- Offer the device-supported combinations of 44.1/48 kHz and 32, 64, 128 or 256 samples. Show requested and actual settings, whether round-trip latency is measured or estimated, dropouts and DSP load. Correct drift when input and output clocks differ.
- Target the Topping E2x2 OTG, Scarlett and Yamaha AG families for channel mapping verification. Do not infer loopback support from a device name alone. After permission denial, disconnection or reconnection, offer device reselection and restart. Never broadcast to another device without permission.

### 7.2. Audio plug-in hosting and AI control

Verify **scan isolation, real-time processing isolation and offline render isolation** separately. Separate threads alone do not guarantee crash isolation. Assess a plug-in's AI control tier independently of its runtime stability.

| Path | Isolation and failure handling |
|---|---|
| Scanning | Run in a process separate from playback. Do not reuse scan instances for playback. Continue scanning other bundles if one item fails. |
| Real-time processing | Run built-in DSP in the app. By default, group external devices in separate hosts by chain and verified compatibility. Isolate unstable devices individually. A group failure must not spread to unrelated tracks. |
| Offline rendering | Use a host separate from playback. Identify the failed device and affected range. Never mark an incomplete file as a successful deliverable. |

- **Enumerating multiple plug-ins:** Enumerate every plug-in exposed by a single bundle such as WaveShell. Distinguish entries by format and unique plug-in ID. Record bundle location and version separately. A rescan must reconnect each entry to the correct saved project state.
- **Authorization and failures:** When an authorization request is confirmed, show `Awaiting authorization` and offer authorization, skip and retry. Lack of response alone does not establish an authorization problem or a crash. On `Timeout`, stop the scan for that item and allow retry. On `Crash`, quarantine the confirmed problem entry. If the specific item cannot be identified, report a bundle-level failure.
- **Live suitability:** Verify actual chain latency and dropouts for each OS, format, version, buffer size and isolation configuration. Exclude devices that exceed the latency budget as described in §6.1 and notify the user. Do not automatically disable isolation for lower latency or treat Tier 1 as permission to run in the app process.
- **Native editors:** Open the plug-in's original UI only in a separate floating window, never directly inside a GPUI dock. Closing the window preserves the processing instance and settings. Reflect changes from the native editor, automation and AI in the same project state.
- Control parameters by their reported IDs, units, ranges, steps and write permissions. Convert between actual and normalized values by format and read values back after applying them. Never use screen coordinates or knob order as persistent identifiers.

| Tier | Criteria | AI behavior |
|---|---|---|
| Tier 1 | Readable and writable with a version-specific semantic mapping | Validate real units such as frequency and gain and check profile constraints before proposing changes. |
| Tier 2 | Clear names and units but no dedicated mapping | Include only interpretable parameters in the proposal and request confirmation for uncertain values. |
| Manual | Hidden, read-only or semantically unclear parameters | Exclude them from automatic changes and point to the manual editor and available alternatives. |

Maintain a compatibility registry and chain presets by microphone and genre. Publish support for FabFilter, Waves, Antares, Valhalla and others by the OS, format and version actually tested. Do not replace uninstalled devices without consent. On real-time failure, safely bypass affected effects and mute affected instruments. Keep output protection and monitor-only routing in force.

### 7.3. User extensions (Foil Extensions)

Users can turn frequent edits into commands or install tools and themes made by others. For example, an author can add `Transpose up one octave` to the piano roll. The user can audition the proposed changes to the selected notes and apply or cancel them together. The result remains editable MIDI after uninstalling the extension.

| Type | What users can add | Execution boundary |
|---|---|---|
| Resource pack | UI translations and color themes | Read declarative data only. No executable code or additional permissions are required. |
| Tool extension | Command palette and menu entries, commands that can be bound to shortcuts and auxiliary panels | Run on demand in an extension host separate from the app. Use only Foil's APIs and permitted UI surfaces. |
| Audio plug-in | Virtual instruments and effects | Process in the separate host described in §7.2. Tool extensions cannot run audio callbacks. |

- **Authoring and sharing:** Develop and validate an extension in a folder and reload it without restarting the app. Users must be able to install the shared package file offline on both operating systems. The [extension authoring and distribution specification](extensions.md) defines the manifest, API version and examples.
- **User control:** The extension manager shows origin, version, requested permissions and contributions and provides installation, disabling, updates and removal. Opening a project never installs extensions automatically. Keep the previous version if the user declines additional permissions or an update fails.
- **Editing and safety:** The host checks permissions on every call. Extensions can propose changes only within their granted scope and follow the validation, approval and Undo path in §4.2. Installation alone grants no access to source files, external transfers, recording, broadcast or output safety controls. Stopping an unresponsive extension must not interrupt playback or recording. Provide a safe mode that starts without external extensions.

## 8. Desktop UX

**The primary UI and UX reference is the Session view in Fender Studio Pro 8.2.** Keep the arrangement at the center and let users browse instruments, record, edit in detail and mix in one window. Borrow interactions from other DAWs only where they make a specific task easier. Open directly in Arrange, ready to play or record, not in a dashboard or chat.

### 8.1. Arranging and mixing in one window

| Area | Role and interactions |
|---|---|
| Top · Title and tools | Show project name, branch, unsaved state and workspace. Below them, place the current editing tools such as selection, split, grid and snap. |
| Left · Inspector and track headers | The collapsible Inspector shows the selected track's I/O, inserts and sends and the selected clip's properties. Track name, record arm, monitoring and Mute/Solo remain beside each lane when the Inspector is closed. |
| Center · Arrange | Align the bar ruler, markers, playhead and track lanes to one time axis. Show audio waveforms and MIDI notes inside clips. Closing tool panels expands this area. The collapsible Arrangement Overview above the ruler shows the full song and the visible range. |
| Right · Browser / Assistant / History / Analysis | Open one panel at a time. The Browser supports browsing and previewing instruments, effects, presets and samples. Extension panels share this area and open only when invoked. Preserve queries, chat drafts and comparison targets across tabs. |
| Bottom dock · Edit / Mix | `Edit` opens the selected clip's piano roll or audio editor. `Mix` opens the console. They share the same area; pressing the active control again collapses it. The Mix workspace in §3 expands this console. Returning to Arrange restores the previous dock height and timeline position. Channel Overview in Mix shows the selected channel's signal path in one row. |
| Bottom of window · Transport | Keep play, stop, record, loop, time and bars, BPM, time signature, key and engine status in a fixed area independent of the dock. In Live, keep Talk, FX, Panic and actual broadcast status visible as well. Group Inspector and track list controls on the left, playback in the center and view switches on the right. |

### 8.2. Working directly on the selection

- **Add:** Drop an instrument from the Browser onto an empty lane to create an instrument track, or drop a sample to create an audio clip at that time. Dropping an effect on an existing track adds an insert. Preview the target, position and result before the drop. Replace a device explicitly through the target slot's Replace… menu. Provide the same commands by keyboard and menu.
- **Edit:** Double-click a clip to edit it below. As in Logic Pro comping, swipe across the desired passages in expanded takes to see the comp above them. Preserve the original takes.
- **Mix:** Synchronize selection between track headers and console channels. Use Channel Overview to inspect and adjust processing order, bypass and key parameters for the selected channel in one row. Open a native editor in its own window from there. Return focus to the invoking slot on close.
- **Switch panels:** Default shortcuts are `F2` for Edit, `F3` for Mix and `F5` for Browser. Opening and closing panels preserves playback, looping, the selected range and timeline zoom. Remember panel sizes but constrain them to the current window. Live `FX` only bypasses effects; it never opens the editing dock.

### 8.3. Connecting Assistant and History to the timeline

- When Assistant opens from selected tracks, clips or bars, show the request target next to the input. AI work must not steal editing focus or move the timeline automatically.
- Assistant and History use the same Music Diff. Selecting a change navigates to the relevant bar or channel and marks changed notes, clips, knobs and automation points in the original editor. Users can loop, switch A/B and apply part of the proposal there. Closing the comparison returns to the previous editing position.
- During review, allow at most one primary button per view so `Apply selected` does not compete with `Send`. Distinguish proposals, applied changes, omissions and conflicts with both color and text.

### 8.4. Visual standards and responsive behavior

Follow the [Foil design guide](design.md) for the current screens. Recording belongs to Arrange. Talk is a set-wide microphone preset, not a song scene. Broadcast and voice chat are future routing goals.

- On neutral surfaces, use differences in brightness between bars and beats, lane boundaries and the contrast of waveforms and notes to communicate song structure. Limit track colors to header markers and associated clips and show track names alongside them. Distinguish AI change markers from track colors and channel selection.
- Built-in themes use neutral backgrounds and panels, one blue accent and signal colors reserved for meters and status. Use product spacing tokens based on 4, 8, 16, 24 and 48. Use Plus Jakarta Sans for titles, Geist for body text, Wanted Sans for Korean and JetBrains Mono for numbers in columns and scales. Supply language-specific fallback fonts for missing glyphs. Keep Korean words together and align numbers using fixed-width digits.
- **The minimum usable window is 640×480; the recommended working size is 1280×800.** Essential tasks must be accessible at the minimum size without requiring all panels to be visible together. At widths of 1120 or more, show the right panel alongside the workspace. Below that, collapse the Inspector first. In narrow windows at least 1200 high, place auxiliary panels in a band below the timeline. In other narrow windows, use workspace tabs. When the timeline and dock cannot fit together, switch Edit/Mix into the work area.
- Retain alternatives to dragging in small windows, such as `Add to selected track` in the Browser. Below a width of 768, reduce Live strips to 64px and move inserts and sends into menus. Scroll only the areas that overflow.
- **Input priority:** Follow Windows `Ctrl` and macOS `⌘` conventions. The dedicated Panic shortcut takes priority regardless of focus. Keep a persistent Panic button as well. Ordinary keys respect focus and text input or IME composition in the topmost modal or overlay. Do not pass handled keys back to the underlying workspace. While editing text or composing Korean, `Space` must not toggle playback and Live `T` must not trigger Talk.
- **`Esc` is distinct from the dedicated Panic shortcut.** During composition, the IME handles it first. Otherwise, dismiss only the topmost overlay and return focus to its trigger. `Esc` triggers Panic only in the Live workspace when no text edit or overlay is active.
- Provide recovery actions for an empty project, analysis in progress, offline mode, read-only access, permission denial, device disconnection, model errors and conflicts. Preserve user input and previous results. Allow selection, audition, application and cancellation from the keyboard alone. Distinguish focus, disabled, progress and error states.

### 8.5. Choosing a language and theme

- **Language:** Follow the OS language by default. Include Korean and English. Let users choose a language in settings or select an additional language pack. Resolve missing messages individually in order: regional variant → base language → English. Changing the UI language must not change song or track names, lyrics, conversations or the AI response language.
- **Theme:** Dark is the default. Users can preview and select installed themes or assign different themes to light and dark appearances in System mode. Custom themes must not obscure or change the meaning of focus, meters, clipping, recording, broadcast or Panic indicators.
- **Application:** Switch without restarting the app and remember preferences per user. Do not modify the project or Undo history. Preserve text being edited, selection, focus, playback, recording, broadcast and Panic state. Recover with built-in resources if the selected pack is missing or damaged. See [languages and themes](customization.md) for file formats and fallback order.

## 9. Technical design and constraints

### 9.1. Separating editing state from audio processing

- **The project owns editing state.** GPUI, the built-in Assistant, CLI, MCP and tool extensions use the same command validation, permission and history paths. Record musical object IDs, the actor, request ID and base revision. Keep AI conversations, UI focus and audio device connections separate from the project itself.
- **Separate presentation from identity.** From the first screen, reference UI text by message key and colors by semantic token. Connect commands, keybindings, extensions, themes and project objects by stable IDs rather than display strings. Values and units in storage and tool APIs are independent of the UI language.
- **The control thread prepares the playback graph.** Compute track and bus connections and plug-in delay compensation (PDC). For structural changes, swap in the prepared graph at a block boundary. Deliver and smooth fader and parameter changes without rebuilding the graph. Reclaim the old graph on the control side as well.
- **The audio callback meets its deadline.** No memory allocation or deallocation, blocking locks, file or network I/O, model calls or unbounded IPC waits. Use preallocated buffers and bounded queues. If an isolated host misses its deadline, follow the failure policy in §7.2 and never mix the late result into the next block. Panic must work even when the regular edit queue is full.
- **Analyze and export a fixed revision.** Use the same DSP path as playback and record intentional differences such as live bypass and offline quality settings. Never update the current mix's verification status with results from another revision.

### 9.2. Target Rust workspace structure

Divide responsibilities around the existing crates as follows. Introduce new boundaries when implementing the corresponding features. Ship the required native scanner and isolated hosts with the app. Do not require Python or a separate Git installation.

| Boundary | Responsibilities and candidate technologies |
|---|---|
| `foil-core`, `foil-project` | Time and musical units, persistent IDs, project model, commands and inverse operations, checkpoints, branches and merges. `serde`, `rusqlite` for local indexing |
| `foil-engine`, `foil-audio`, `foil-midi` | Playback graph, timeline scheduling, recording and rendering, OS device adapters. Candidates: `cpal`, `rtrb` |
| `foil-dsp` | Built-in processing, decoding, resampling and analysis. `symphonia`, `rubato`, `rustfft`, `ebur128` |
| `foil-plugin`, `foil-plugin-host`, `foil-registry` | VST3, CLAP and AU adapters, native windows, isolated processes, semantic mappings and presets. Evaluate `clack-host` first for CLAP. |
| `foil-ai`, `foil-tools`, `foil-mcp` | Model adapters, conversation and task budgets, shared music tools and external MCP connections. `tokio`, `reqwest`, `schemars`, `keyring` |
| `foil-gpui`, `foil-cli` | Native app built with `gpui-kit`, language and theme application, headless editing, analysis, comparison and render verification |
| `foil-extensions`, `foil-extension-host` | User extension packages, compatibility, permissions and runtime isolation. Separate from the real-time audio plug-in host. |

**Technology decisions to verify:** [ASIO in CPAL 0.18.2](https://docs.rs/crate/cpal/0.18.2/features) is optional and the [default WASAPI implementation](https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/wasapi/device.rs#L867-L877) uses Shared mode. Verify host selection, SDK distribution terms and the Exclusive path separately. Choose VST3 and AU hosts by comparing compatibility and latency on actual devices. Check redistribution terms for commercial SDKs, fonts, model weights and reference code before finalizing the open-source license.

## 10. Release milestones and acceptance criteria

Each milestone retains the acceptance criteria of previous milestones. The checks below are planned requirements. A successful CI build is distinct from verification on physical hardware.

| Milestone | Scope | Exit criteria |
|---|---|---|
| **M1 · First public release** | App on both operating systems, Arrange and piano roll, built-in instruments, audio import, recording and playback, basic mixer, built-in chat and MIDI tools, checkpoints, basic branch creation and switching, pre-rendered range A/B and WAV export | On both platforms, generate 8 bars → edit manually → branch → edit part with AI → compare with the original → approve or discard → save, reopen and export. The user can return to the original and complete the manual workflow without AI. Automate the keyboard path from a selected clip through Edit and Mix back to Arrange in a real window. Verify that selection, loop and zoom persist. |
| **M2 · Arrangement and recording** | Multitrack recording, takes, comping, automation, Pool multi-selection, multibranch tree, Music Diff, partial application and restore, common-ancestor 3-way merge, external MCP, plug-in hosting and floating windows | Select two clips sharing a source file in the Pool by keyboard and pointer. Filtering must preserve the same clips, primary clip and count across the Pool, timeline and Inspector. A plain click replaces the selection without adding an Undo entry. Develop two arrangements in parallel and restore only two nonadjacent guitar changes from History. Locating or filtering other changes must not alter the restore set. Show changes and dependencies before confirmation and undo the approved set in one step. Preserve concurrent recording. Pass each format-specific hosting check below. |
| **M3 · Mixing and mastering** | Buses, sidechains, PDC, plug-in state comparison and dependency conflict resolution, measurement-based AI mixing and optional hybrid verification, references, mastering chain, stems, Freeze, plug-in processing isolation and extension panels in narrow windows | Analyze and correct vocals and backing, then remeasure the same passage. Export the master and stems from the approved version. A plug-in failure must not cause loss of the original or other tracks. |
| **M4 · Live and stable distribution** | Live sets with pinned arrangements and approved updates, backing tracks and beat grids, low-latency chains, scenes, dual outputs, ASIO, WASAPI and CoreAudio verification, signed installers | Verify recording, broadcast and recovery on real hardware on both platforms and round-trip projects between them. All required scenarios below must pass before the stable release. |

**M2 hosting verification order:** CLAP on both platforms → VST3 on both platforms → AU on macOS. For each format, verify discovery, playback, reopening the editor, changing parameters and restoring saved state. Verify musical merges independently with built-in devices. Add external plug-in state and sidechain conflict checks in M3.

**Milestone criteria for languages, themes and user extensions** must pass alongside the music workflows above.

| Milestone | Exit criteria |
|---|---|
| M1 | Switch between Korean and English and among the built-in Dark, Light and System modes. Preserve preferences across restarts. Run the Arrange keyboard check in both languages at 640×480 and 1280×800. Find controls by stable IDs, check localized names and focus, and capture each layout. With each OS’s Korean keyboard, move focus while composing the last syllable of a checkpoint name. Enter on Cancel creates nothing and returns focus to the trigger; Enter on Confirm saves the final syllable exactly once. |
| M2 | Install code-free language and theme packs from local files. Switch between packs and recover using built-in resources after removing an active pack. |
| M3 | Authors develop commands and panels in a folder and reload them. When right-hand tabs overflow, reach every panel by keyboard through the overflow menu. Disabling the active extension removes its entries and returns focus to an available panel. The Browser query, Assistant draft and song remain unchanged. Limit permissions in an isolated host and review, apply and undo proposed MIDI changes. |
| M4 | Install, update and uninstall the same package built by an external author using the published specification on both platforms. Verify recording and broadcast protection when permissions are denied or an extension fails. |

### Required regression scenarios

| ID | Conditions | Expected result |
|---|---|---|
| AC-01 | While AI edits selected bars 5–8, record another track, then undo the AI change once. | Bars 1–4, the protected note and the new recording remain intact. Only the approved change disappears. |
| AC-02 | Test a write request in Ask, a command batch containing an invalid parameter and a late result after cancellation during execution. | There are 0 unauthorized changes, partial applications or working-copy changes after cancellation. |
| AC-03 | Create two versions from the same commit and change the same EQ value differently. | Show a conflict and do not overwrite either value before the user chooses. Both original branches remain after applying only the guitar and restarting the app. |
| AC-04 | Commit mix-only changes several times while referencing the same WAV, then quit the app during a save. | There is only one audio object. Open the last complete commit and show recoverable unsaved changes separately. |
| AC-05 | Move a project with collected media from Windows to macOS and open it again. One platform lacks a plug-in. | Clip positions and media are preserved. The missing device's state survives and frozen audio is available for listening. The device reconnects in the original environment. |
| AC-06 | Compare two renders of the same range that differ only in loudness and export the master. | For measurable comparisons, playback loudness differs by at most 0.5 LU. The final WAV stays within the specified peak ceiling. Show the difference between target and measured LUFS. |
| AC-07 | Feed identifiable signals into Chat and Click, then switch scenes, bypass FX, use Solo and audition an AI preview. | Monitor-only signals are audible on Out A and absent from Foil's Out B render. |
| AC-08 | Trigger Panic with a full edit queue, then reconnect the device. | All outputs are silent starting with the next processing block after the engine receives the request. They stay silent until the user manually resumes. |
| AC-09 | Cause plug-in crashes and hangs separately during scanning, real-time playback and offline rendering. | The host app and the rest of the session survive. Identify the affected device and recovery steps. Never report corrupted output as successful. |
| AC-10 | On reference interfaces on both platforms at 48 kHz/128 samples, play and record for 10 minutes with 8 audio tracks, vocal input and built-in EQ and compression while running AI and saving. | Target 0 app-induced dropouts. Record and publish hardware, driver, actual buffer size, round-trip latency and error counts. |
| AC-11 | On both platforms and in both themes, check 640×480, 683×768, 960×1080, 1280×800, 1366×768, 1920×1080, 2560×1440, 1080×1920 and OS scaling changes. While composing Korean inside a Live overlay, test `Space`, `T`, `Esc` and the dedicated Panic shortcut separately. | Essential tasks remain keyboard-accessible at the minimum size and Live safety controls stay visible. Text input does not trigger playback or Talk. A single keystroke cannot both cancel composition and dismiss the overlay. The dedicated Panic shortcut works immediately. |
| AC-12 | On both platforms, loop bars 5–8, add an instrument from the Browser, edit a clip and alternately open and close Edit and Mix. | The added track matches its console channel. Playback is uninterrupted, the loop and timeline zoom persist and one Undo removes the added instrument. |
| AC-13 | Select and compare proposed note and EQ changes separately in Assistant. Apply only the EQ, then reopen the change in History. | Both views show the changes at the same bars and channel. The notes remain unchanged and only the EQ enters history. Closing the comparison restores the previous editing position. |
| AC-14 | Separately from the built-in chain test in AC-10, monitor and record vocals for 10 minutes on both platforms at 48 kHz/128 samples through 5 isolated external effects in series. After the normal run, cause a host hang and restart. | To qualify for Live support, a configuration must meet its predeclared round-trip latency budget without unrequested bypass and have 0 app- or host-induced dropouts in the normal run. Publish devices, versions, isolation configuration and measurements. On failure, unrelated tracks and output protection remain active and late results never play. |
| AC-15 | Save two different plug-ins from one bundle and rescan. Trigger authorization waiting, a timeout and a crash separately, then scan another bundle. | IDs and settings do not get swapped. Distinguish all three states and offer authorization and retry. A timeout alone does not cause a permanent block. Other bundles scan normally. |
| AC-16 | Bring bars 49–56 from a 96 BPM source into a 92 BPM target. Test time signature changes, MIDI and audio, partial automation and a missing sidechain bus separately. | The target remains unchanged until confirmation. By default, preserve audio playback duration and relative MIDI beat positions. Stretch only on request. Automation outside the range remains identical. A missing input blocks application until reconnected, brought over with the selection or explicitly disconnected. |
| AC-17 | Save a Live set, then delete a track and change backing duration and tempo in Arrange. Clean up media and restart. Try updating during broadcast, then test validation failure, cancellation and approval separately with output stopped. | Preserve the existing backing, vocal exclusions, beat grid, transposition and scenes. Updates are unavailable during broadcast. Only a successfully approved update changes the arrangement and settings together. Output remains off. |
| AC-18 | While playing on both platforms, open an external device editor and move it between displays with different scaling. Change a value, close and reopen the editor, then reopen the project. | The floating window's visuals and input positions align. On close, focus returns to the invoking slot without interrupting processing. Parameters and saved state are restored after reopening the editor and restarting the app. |
| AC-19 | Run the same request with a model lacking audio input, with external transfer declined and with a supported model authorized for a specific passage only. Also test a selection shorter than 5 seconds. | In the first two cases, there are 0 audio transfers and the report uses only DSP measurements. Even with consent, send no audio outside the selection. The excerpt and measurements match in version and range. Distinguish model assessments from measurements. |
| AC-20 | Switch between OS language detection and manual selection, then apply an additional language pack missing some translations. Test Korean composition and long translations. | Fall back only for missing messages and never expose message keys. Preserve input, shortcuts, musical values, user content and unsaved state. The language selection survives restart. |
| AC-21 | Install several light and dark themes. Assign a theme to each appearance in System mode, change the OS appearance, then try applying an invalid pack and removing the active pack. | Switch to the assigned theme. Reject invalid packs and fall back to the corresponding built-in theme on removal. Preserve focus and the visibility and behavior of Live safety controls. |
| AC-22 | Reload a MIDI editing command from a development folder and distribute it as a package. Install it offline on both platforms, invoke it from a menu and shortcut, approve, undo, reapply and uninstall the extension. | One Undo restores the original notes. Uninstalling removes the command and shortcut registrations. The final approved notes can be reopened and edited without the extension. |
| AC-23 | Try separate updates with an incompatible API version and a request for additional permissions. Decline the permissions and also revoke permission for an in-flight request. | Keep the previous version. There are 0 reads, writes or transfers outside the authorized scope. Do not apply responses received after revocation. |
| AC-24 | Make one extension unresponsive while recording and broadcasting. Use another extension and Panic, then reopen in safe mode. | Stop only the affected extension. Other commands and recording remain available, broadcast routing does not change and Panic follows AC-08. Safe mode does not run external extensions. |

Candidates after the stable release include an online extension marketplace, a Session clip launcher, opt-in retrospective recording, ARA/Melodyne, local stem separation and audio-to-MIDI conversion, DAWproject interchange and remote branch sharing. Evaluate each feature's impact on storage, portability, privacy and real-time processing separately.

## 11. Reference projects and adoption criteria

| Reference | Decisions it informs in Foil |
|---|---|
| [Fender Studio Pro 8.2 · Official announcement](https://www.fender.com/newsroom/273556-fender-studio-pro-8-2-expands-mixing-and-creative-production-tools/) · [Product information](https://intl.fender.com/products/fender-studio-pro) | **Primary UI and UX reference.** Session's Arrangement Overview, Channel Overview, grouped bottom transport and drag and drop. |
| [Logic Pro · Quick Swipe Comping](https://support.apple.com/guide/logicpro/create-and-save-comps-lgcpb193382e/mac) · [Ableton Live · Device View](https://www.ableton.com/en/live-manual/12/working-with-instruments-and-effects/#device-view) | Direct selection of passages across takes for comping and per-track device chain editing |
| [Cadenza · Session agent](https://github.com/Pep3M/cadenza/blob/v0.3.3/crates/agent/src/session.rs) · [Playback graph](https://github.com/Pep3M/cadenza/blob/v0.3.3/crates/engine/src/player.rs) | Undo per request, refreshing project context and separating control-thread work from the audio callback |
| [AI DAW · Built-in chat](https://github.com/heshengtao/ai-daw/blob/v1.9.2/crates/daemon/src/agent/mod.rs) · [Plug-in thread](https://github.com/heshengtao/ai-daw/blob/v1.9.2/crates/host-vst3/src/plugin_thread.rs) | Shared tools for built-in chat and MCP, recording who made changes, and OS-specific native window constraints |
| [Monody · MCP](https://monody.ai/mcp) · [Finish](https://monody.ai/finish) · [Plug-ins](https://monody.ai/plugins) | Validated command batches, highlighting changes in place, loudness-matched mastering comparisons and preserving missing device state |
| [MAGDA · Agents](https://magda.land/features/ai-dsl) · [Mix analysis](https://magda.land/features/mixing-analysis) · [Project format](https://docs.magda.land/reference/file-formats/) | Instrument-specific sound design, measurement-based advice separate from edit permissions, media collection and interchange formats |
| [Sesh · Version History](https://sesh.fm/features/version-history) · [Git object model](https://git-scm.com/book/en/v2/Git-Internals-Git-Objects) | Independent musical versions, partial restore and local history using parent commits and shared snapshots |
| [GPUI Kit 1.0](https://github.com/longbridge/gpui-kit/releases/tag/v1.0.0) · [1.1](https://github.com/longbridge/gpui-kit/releases/tag/v1.1.0) · [Driver](https://gpui-kit.com/docs/driver) | Accessible controls, multiple selection and overflow menus. Keep clip selection and edit approval separate from list focus. Enable the driver only in opt-in development builds with test projects and no credentials, never in distributed builds. Verify Korean composition separately because driver input bypasses the OS input method. |
