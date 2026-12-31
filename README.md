# Foil

Foil is an open-source digital audio workstation (DAW) for macOS and Windows, written in Rust.

You can write and record a song, branch it into alternative versions, ask an AI assistant for changes to a chosen passage, and audition every proposal against the original before you keep any of it. Nothing the assistant suggests touches your project until you listen and approve it. Everything else, including recording, editing, version control and export, works offline without an account or an AI subscription.

> **Status:** early development. Foil builds and runs from source on macOS (Apple silicon) and Windows (x64), but there is no release yet. See the [roadmap](#roadmap).

## Features

### Compose and record

- Arrange, Mix and Edit views of one project, with a mixer, inspector and Browser.
- **Foil Piano**, a built-in instrument that needs no sample library.
- **Plug-ins:** stereo CLAP and VST3 instruments and effects, and Audio Units on macOS, each kept outside the app so that a crash cannot take the project down. Plug-ins on Windows have not been tested yet.
- Choose an instrument in Browser → Instruments to add a MIDI track. Use the track’s instrument slot to replace it, open its editor or, for an Audio Unit, choose a factory preset. The project saves the sound with the track.
- If an instrument is unavailable, Foil keeps its settings and silences that instrument rather than substituting a piano. Install it again or explicitly replace it with Foil Piano before exporting the mix. An Audio Unit needs the version the project was saved with; a CLAP or VST3 plug-in may be another version, and its slot shows both.
- Piano roll for notes, velocity and controller (CC) data, with snap, quantize, clipboard and full keyboard editing.
- Turn on **Preview notes** in the piano roll to hear the track’s instrument while selecting, drawing or moving notes. It starts off and never records the preview or sends it through the mixer.
- MIDI recording from a MIDI keyboard or the computer keyboard, in Merge, Takes or Replace mode.
- Automate volume, pan and the parameters of built-in effects and plug-ins with curves that you can edit during playback. A parameter reads in its own unit, or as a percentage in a VST3 plug-in.
- Multitrack audio recording with count-in, loop takes, punch in/out and a click.
- Take lanes and comping, with non-destructive fades and equal-power crossfades.
- Import WAV and Standard MIDI Files. Export the mix or the stems of chosen channels to WAV, with the tail of reverbs and delays if you want it, and the arrangement to MIDI.

### Perform with a Live Set

Choose **View → Live Set** or **Live** in the title bar. Create a set, then add WAV, MP3 or FLAC backing tracks (up to 20 minutes each). Move the whole folder, including the `.foil-live` file and `media`, when taking the set to another computer. To perform an Arrange song, export a mix without the lead vocal first.

- Select a song to load its vocal preset. **Play** starts the backing. At the end it returns to the beginning of the same song. Nothing queues the next song.
- Adjust the key by up to six semitones, correct the beat grid, set an A–B loop or save a mix as a scene. **T** switches to the set’s Talk preset without interrupting the backing.
- If you turn off Talk while the song’s vocal preset is unavailable, Talk stays on until the preset is usable again. Turn off the mic to silence your voice without stopping the backing.
- Output is monitor-only. Choose the input and turn the mic on separately. **Ctrl+Shift+.** mutes all output. **Esc** does the same in Live when no editor, input or menu is active. Resuming does not restart playback or the mic. Live does not record or broadcast.

**Pitch correction:** Stop playback and turn the mic off. In the vocal rack, choose **Choose processor… → Foil built-in** or an approved external insert and apply. Enable correction in the scene. **Follow song** uses the backing’s key, not the microphone. If that key is unknown, choose a key or use **Chromatic**. Manual keys and note overrides transpose with the backing. Use **Save scene** to keep your changes, then save the set. Talk and the backing never go through the corrector.

The built-in processor is for one singer. It adds 16 ms even when bypassed; choose **None** to remove that delay. With an external effect, use its own window or connect the parameters it exposes. Connected values take priority during performance. Check the pitch in the plug-in itself.

**Before a show**, select a song, connect headphones, turn on the mic and open **Devices → Soundcheck**. Play a loud section, loop it if needed and sing at performance level. Run the 10-second check or the 10-minute check. Neither starts playback or records audio. Changing the setup invalidates the result.

Check both the mic and the processed vocal. A plug-in can silence the vocal while the backing still plays. If either part goes quiet for three seconds, repeat with a continuous passage.

**Performance** shows DSP load (output render time relative to the block duration, not total CPU), external plug-in response time, missed deadlines and dropouts. The toolbar keeps the gap count but stops highlighting past incidents after three seconds of clean audio. Mic-to-output latency uses device timestamps, not analog loopback. Missing or discontinuous timestamps leave the result unconfirmed.

**Processing budget:** at 48 kHz / 128 frames, five external effects without built-in correction, or two with it, use 1,387 of the 1,440 frames allowed by the 30 ms processing budget, including the limiter. That leaves 53 frames for additional delays across the chain. Five external effects exceed the budget at 44.1 kHz / 128 frames and at 48 kHz / 256 frames. If the rack is refused, choose a smaller buffer or fewer effects and check again.

If the mic disconnects, the backing keeps playing. Turn the mic on again explicitly after reconnecting. If the output disconnects, refresh the device list, select an output again and restart playback or the mic when ready. Foil never switches to another output on its own.

### Mix

- **EQ:** up to 24 bands, with a live spectrum and another channel’s spectrum over it. Bells and shelves can react to the level. Choose zero latency or linear phase.
- **Compressor** and true-peak **Limiter** with gain reduction meters.
- **Mastering** after the Master fader. Add effects before the final limiter, set a LUFS target and peak ceiling, then choose **Match target**. Compare before and after at equal loudness. WAV export uses the playback settings unless you clear **Include mastering**. Stems stay unmastered.
- **Gate** with hold, cuts on what it reacts to and a 2 ms look-ahead. **Listen** plays only what it reacts to.
- **De-Esser** for a band or for everything above a frequency, also with **Listen**.
- **Reverb** with size, decay, pre-delay, damping, cuts and width.
- **Delay** in time with the tempo or in milliseconds, stereo or ping-pong. Use it and the reverb on a send or as an insert. All these effects are built in and need no plug-ins.
- Route tracks, FX returns and other groups into groups that have their own inserts, sends, fader, mute, solo and automation. Foil refuses connections that would feed back.
- Send tracks and groups to FX returns, before or after the fader.
- Muting a group also stops what its members send. Solo opens the soloed channel’s way through its groups, the returns and Master even if they are muted, and their mutes return when the solo ends.
- **M** is lit on every channel that mute or solo silences. Press it to hear the channel: it joins the solo, or opens in its muted group. **S** is lit on every channel that a solo lets be heard. Press it to take the channel out of the solo.
- Solo an FX return to hear it without the direct sound of the channels that send to it. **S** on Master solos everything that is heard, or ends every solo.
- Shift-click **S** to make a channel solo safe: it stays open while others are soloed. FX returns start that way.
- Let another channel trigger the compressor, the gate, the EQ’s dynamic bands or an external effect that has a sidechain input. A muted track still triggers it.
- Playback and export line up channels delayed by effects and plug-ins.
- **Analysis:** measure the whole song or the loop in one pass, for the mix and every channel you hear. It shows loudness, true peak, dynamics, stereo width and frequency balance, and takes you to the loudest passage or to a peak. It also estimates how much of a channel the others cover, by which channel and where.

### Versions and comparison

- Undo and redo for every musical edit.
- Checkpoints and branches inside the project file, drawn as a tree. Switch between versions, merge a branch or restore a whole song in one step.
- Restore only the changes you check from a checkpoint or another branch. Listen to the result against your current mix first. Foil names anything the changes depend on before you confirm, keeps your other work, and undoes the whole restore in one step.
- Bring chosen bars of chosen tracks from another version, even one at a different tempo. Notes keep their beats and audio keeps its length. Foil shows both ranges in bars and time before you confirm. Automation comes along only if you ask, and never changes outside those bars.
- Range A/B comparison of two versions, with loudness matching for fair listening.

### AI assistant

- Ask, Review, Plan and Agent modes. Only Agent can propose edits, and only inside the range, tracks and locks you choose.
- Before anything is sent, Foil shows exactly what will leave your computer: no project names, file paths, audio or credentials.
- Ask about the whole mix. The assistant reads the mixer and measures every channel on your computer, then explains the figures. Only these requests send channel names.
- Proposals arrive as isolated changes of MIDI, or of gain, pan and EQ. Listen to them, pick the ones you want, apply them as a single Undo step, or keep them as a branch. For a mix, Foil also measures the song again and shows what changes, before and after.
- Connect ChatGPT (Codex sign-in), OpenAI, OpenRouter, Anthropic, Gemini, any OpenAI-compatible endpoint, or local models through Ollama, LM Studio and llama.cpp. API keys and tokens are stored encrypted, with the key held in the OS keychain.
- External AI tools on your computer can read the open song and propose edits over MCP. This is off by default and needs a token, and edits need your permission for each project. Connected tools can see track and clip names and may send them to their own AI provider; audio is never shared.

### Everyday safety

- Automatic recovery of unsaved projects and interrupted recordings.
- A Panic control that silences all output until you resume.
- Korean and English interface, with Dark, Light and System themes. Add languages and themes from local packs that run no code; see [languages and themes](docs/customization.md).

## Roadmap

Each milestone builds on the previous one. The [product requirements](docs/prd.md) describe the goals and acceptance criteria in detail.

| Milestone | Scope | Status |
|---|---|---|
| **M1 · First public release** | Arrange and piano roll, built-in instrument, audio import, recording and playback, basic mixer, AI chat with MIDI tools, checkpoints and branches, range A/B comparison, WAV export, Korean/English and themes | Features in place. Remaining: verification on Windows and real audio/MIDI hardware, signed builds. |
| **M2 · Arrangement and recording** | Automation, a multibranch version tree, Music Diff, partial apply and restore, three-way merge, external MCP, plug-in hosting (CLAP, VST3, AU) in floating windows, installable language and theme packs | In progress. Done: multitrack recording, takes and comping, automation of volume, pan and plug-in parameters, CLAP, VST3 and AU hosting, the version tree, comparison, partial restore and merging, language and theme packs, external MCP. Remaining: verification of plug-ins on Windows. |
| **M3 · Mixing and mastering** | Buses, sidechains, latency compensation, plug-in state comparison, measurement-based AI mixing, reference tracks, a mastering chain, stems, Freeze, isolated plug-in processing, extensions with commands and panels | In progress. Done: group buses, sidechains, latency compensation, plug-in state comparison, plug-ins in separate processes, built-in EQ, compressor, gate, de-esser, limiter, reverb and delay, stems, mix analysis, measurement-based AI mixing, a mastering chain, [extension commands and panels for MIDI transposition](docs/extensions.md). Remaining: reference tracks, Freeze. |
| **M4 · Live and stable release** | Live sets with pinned arrangements, backing tracks and beat grids, low-latency chains, scenes, separate monitor and broadcast outputs, ASIO/WASAPI/CoreAudio verification, signed installers, published extension packages | Planned |

## License

Copyright (C) 2026 Ian Kim and the Foil contributors.

Foil is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [LICENSE](LICENSE).

Foil is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.

As an additional permission under section 7 of the GNU GPL, extensions that use only the Foil extension interface may use any license. See the [Foil Extension Exception](LICENSE-EXTENSION-EXCEPTION.md).

Third-party files keep their own licenses: the bundled fonts are under the SIL Open Font License 1.1 (see the `OFL.txt` file next to each font), and the agent skills under `.agents/skills` keep the licenses of their upstream projects.

VST is a trademark of Steinberg Media Technologies GmbH, registered in Europe and other countries.
