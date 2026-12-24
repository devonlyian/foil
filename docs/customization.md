# UI languages and themes

This guide is for implementers and creators of language packs and theme packs. Foil installs them from local `.foil-ext` files in Settings → General → **Extensions…**.

## M1 · Built-in UI languages

- By default, the UI follows the OS language. Users can also select built-in Korean (`ko`) or English (`en`) directly.
- Normalize BCP 47 tags and look up each message key in the order `full tag → base language → en` (for example, `ko-KR → ko → en`). Built-in `en` provides every key.
- Change only UI text. Project language and AI response language are separate. Do not translate user content such as track and clip names, notes and prompts. Use stable IDs rather than translated display names to identify commands, objects and settings.
- Do not concatenate translated sentence fragments. Preserve placeholders and follow locale rules for word order, plurals, numbers, dates and times. Change only how values are displayed; preserve stored values and musical units.
- While a Korean IME composition is in progress, text input takes precedence over ordinary shortcuts. Switching languages must not discard text being composed. At the minimum window size and when zoomed in, long translations must wrap or let users see the full text without obscuring essential controls.

## M1 · Built-in themes

- **Dark** is the default mode. **Light** and **System** are also available. System maps the OS dark and light modes to independently selected themes. In M1, each slot uses its corresponding built-in theme. Starting in M2, users can choose a custom theme from the corresponding family for each slot.
- The built-in Dark and Light palettes are defined in [`theme.rs`](../crates/foil-gpui/src/theme.rs), and the [design guide](design.md) explains how each color is used. The UI uses the active theme's role tokens rather than hard-coded color values.

## M2 · Language packs and theme packs

Users can install multiple packs and custom themes side by side. Language and theme packs use only declarative JSON and do not run JavaScript. See the [extension system](extensions.md) for manifest and distribution rules.

`messages/<locale>.json` is a JSON object that maps message keys to translated strings. For example: `messages/fr.json`. A key is the module prefix and the lowercase constant name of a `catalog!` entry in `crates/foil-gpui/src`. The English text there is the reference.

```json
{"transport.play":"Lire"}
```

Installing a pack does not override built-in `ko` or `en`. At each lookup step, check the pack's translations before the built-in translations only if the user explicitly selected a pack for that locale. Resolve missing keys through the built-in translations and the default fallback order. Use only built-in translations for permission approvals, consent to external transfers and safety text identifying Panic, recording and broadcast. These messages have no key, and Foil ignores keys it does not know.

A translation must contain the same `{placeholders}` as the English text, in any order; otherwise the pack is not installed. Messages ending in `_one` and `_many` are used for one item and for other counts. If an app update changes a message, Foil ignores the outdated translation and shows the built-in text.

Example `themes/slate.json`. The `base` is built-in `dark` or `light`; omitted colors inherit from that palette.

```json
{"base":"dark","colors":{"--bg":"#15171C"}}
```

- Only these surface and decorative tokens can be overridden: `--bg`, `--panel`, `--control`, `--hairline`, `--outline`. Other tokens and the meaning and behavior of components cannot be changed.
- Protect the visibility of signal and clipping indicators and of Panic, recording and broadcast states and controls. Do not rely on color alone to distinguish states. Verify contrast for text, essential controls, status indicators and focus rings against the full palette after inheritance. Foil refuses a theme whose `--bg`, `--panel` or `--control` lowers the contrast of text below 4.5:1 or of status colors below 3:1, or whose `--outline` is below 1.2:1 on `--panel`. A pair that is already fainter in the built-in palette only has to match it. Keyboard navigation order, shortcuts and ways to reach controls do not change.

Example `contributes` section from `foil-extension.json`:

```json
{
  "contributes": {
    "languages": [{"locale":"fr","path":"messages/fr.json"}],
    "themes": [{"id":"slate","label":"Slate","path":"themes/slate.json"}]
  }
}
```

The theme's stable ID combines the extension ID and the local theme ID: `publisher.name/slate`. `Slate` is a display name, not an ID to persist.

## Applying changes and recovering

- Validate new resources before applying them to the entire UI at once. If a requested change fails validation, leave the current settings and UI unchanged. If an active resource is removed or breaks, explain why and switch the UI language to its built-in fallback or the theme to the built-in theme in the same family, as appropriate.
- Store the language mode, selected pack, theme mode and Dark and Light slots in per-user app settings. A temporary fallback does not overwrite saved selections.
- Switching and recovery do not affect playback, recording, broadcast, audio routing or the Panic state. Preserve in-progress input, selection and focus. Project files, unsaved state and undo history remain unchanged.
