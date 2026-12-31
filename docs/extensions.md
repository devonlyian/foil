# Creating and installing Foil extensions

In **View → Settings → Extensions**, install a language or theme pack, install a local tool, or open a tool folder for this session. A tool can propose transposing selected piano-roll notes. It cannot edit the song directly. An archive may hold up to 64 files and 4 MiB, a manifest 64 KiB and each resource 1 MiB.

Foil extensions let users add custom themes, translations, and editing tools without rebuilding the app. As in VS Code, developers work on extensions in folders and users install them as packages, but Foil does not run VSIX packages or support the VS Code API. Audio plug-ins such as instruments and effects that process audio blocks use a separate VST3, CLAP, and AU host.

## From developer to user

1. **Develop:** Put `foil-extension.json` and the required resources at the root of the folder. In development mode, Foil reads only folders the developer explicitly selects with `Open Extension Folder…`. Validation results show the file, the invalid field, and the reason. `Reload Extension` replaces only the selected extension.
2. **Distribute:** ZIP the contents of the validated folder and share the archive as a `.foil-ext` file. The manifest must be at the root of the archive. No installation scripts or external package downloads are required.
3. **Install:** The user selects a file with `Extensions → Install from File…`. Foil first shows the source, verification status, version, contributions, and permissions. Users can install and use extensions without an account or internet access. Opening a project does not install files bundled with it or run code.
4. **Use:** Users choose their theme and language in Settings. Commands appear in the command palette and in their registered menus, and users can assign shortcuts to them. Installing an extension does not change the current theme, language, music, or shortcuts.
5. **Manage:** Users can enable or disable each extension, revoke its permissions, change its version, or remove it. Disabling an extension stops its execution, cancels unapproved requests, and unregisters its commands, menus, shortcuts, and panels. Previously approved music edits and user files remain intact.

## Example 1 · Code-free language and theme packs

```json
{
  "id": "studio.colors",
  "name": "Studio Colors",
  "version": "1.0.0",
  "apiVersion": 1,
  "contributes": {
    "themes": [{ "id": "slate", "label": "Slate", "path": "themes/slate.json" }],
    "languages": [{ "locale": "fr", "path": "messages/fr.json" }]
  }
}
```

To make a theme only, omit `languages`. Foil identifies the theme as `studio.colors/slate`, so another author can use the same display name without a conflict. See [Languages and themes](customization.md) for file contents and fallback rules. Resource packs have no entry point or execution permissions, and selecting one does not run code.

## Example 2 · A command to transpose selected MIDI notes up one octave

```json
{
  "id": "studio.transpose",
  "name": "Transpose",
  "version": "1.0.0",
  "apiVersion": 1,
  "main": "main.js",
  "permissions": ["selection.notes.read", "edits.propose"],
  "contributes": {
    "commands": [{ "id": "upOctave", "titleKey": "commands.upOctave" }],
    "menus": [{ "target": "pianoRoll.selection", "command": "upOctave" }]
  }
}
```

Put `{"commands.upOctave":"Transpose up one octave"}` in `l10n/en.json` and `{"commands.upOctave":"한 옥타브 올리기"}` in `l10n/ko.json`. These translations apply only to this extension. Bind shortcuts to `studio.transpose/upOctave`, not to the translated title.

A tool package may contain only `foil-extension.json`, `main.js`, `l10n/en.json` and, optionally, `l10n/ko.json`. Any other file, such as a README or source map, makes Foil refuse the archive.

`main.js` is a single UTF-8 JavaScript module without imports. Compile TypeScript before distribution. After confirmation Foil calls `activate` in a temporary process to check command registration. Register each declared command exactly once. Each command invocation gets a fresh process and calls `activate` again. Only the handler may read the selection or make a proposal.

```js
export function activate(foil) {
  foil.commands.register("upOctave", async () => {
    const { revision, noteIds } = await foil.selection.notes();
    if (noteIds.length === 0) return;
    await foil.edits.propose({
      baseRevision: revision,
      operations: [{ kind: "transpose", noteIds, semitones: 12 }]
    });
  });
}
```

`selection.notes.read` can read only the IDs of the notes selected at the time of the call and the base revision. `edits.propose` can propose changes within that scope but cannot approve them. Foil checks locks, pitch ranges, and revision conflicts, and shows the proposal in Music Diff. If any note falls outside the MIDI range, Foil rejects the entire batch. Once the user approves the edit, a single Undo reverts it, and the result opens as ordinary MIDI even without the extension.

Select 1–256 notes in one MIDI clip. Choose **View → Extension commands…** (`Cmd+Shift+P` on macOS, `Ctrl+Shift+P` on Windows) or open the piano-roll menu. The handler can read once, then propose once. Revisions and IDs are decimal strings. Use each returned ID at most once across all operations. A shift is an integer from −127 to 127, excluding zero. Listen to B before choosing **Apply all**, or choose **Discard**. If the song changes, run the command again.

## Permission rules

Open **Permissions…** in Extensions to see the path to `extension-permissions.json`. The same rules apply whether saved here or edited in that file:

```json
{
  "version": 1,
  "defaults": {"selection.notes.read":"ask","edits.propose":"ask"},
  "extensions": {"studio.transpose":{"selection.notes.read":"allow"}},
  "commands": {"studio.transpose/upOctave":{"edits.propose":"ask"}}
}
```

A `deny` at any level wins. Otherwise the first explicit rule wins, from command to extension to defaults. Omit a rule to inherit it. Without a rule Foil asks. You can allow once, for the open song, or always. Permanent choices in a prompt affect only that command's requested permissions shown in the prompt. A broken rules file blocks execution and approval until corrected. No rule skips listening or edit approval.

A folder stays connected only while Foil is open. Saved changes in that same folder can run under existing grants after validation. New commands or permissions require confirmation. If a reload fails, correct the indicated file or close the folder; closing does not delete it. A replacement archive must be confirmed even at the same version. Start `foil-app --safe-mode` to use built-in resources and disable or remove installed tools without evaluating them.

Automatic reload keeps song permissions only for existing commands and permissions in that same open folder. If **Reload Extension** finds different code, confirm it again. A confirmed manual update clears song permissions. If you decline the update, saving identical contents will not activate them automatically.

## Menus and auxiliary panels

- Users can find registered commands by name and author in the command palette. In `contributes.menus`, `target` is a menu location exposed by Foil, and `command` is the ID of a command registered in the same package. If a shortcut conflicts with an existing binding, it continues to invoke the original command until the user changes the binding.
- Add `"views": [{"id":"transpose","titleKey":"commands.upOctave","command":"upOctave"}]` inside `contributes` for a command button in the side panel. Foil renders the lists and buttons. Opening a panel does not run the command.
- Assign shortcuts in Extensions. Use Command (Control on Windows) with Shift and a letter other than P, Q, S or Z. Existing bindings take priority.

## Boundaries enforced by the host

| Area | Rule |
|---|---|
| Package | `id` is a unique ID in `publisher.name` format, `version` is the release version, and `apiVersion` identifies the compatible host API version. An ID does not authenticate the author. A package from a different source with the same ID does not automatically replace the installed package. Foil rejects unsupported APIs or permissions, duplicate IDs, paths that point outside the package, and damaged resources before registration. |
| Updates | Foil validates each new version separately and asks for consent again if it requests more permissions. If the user declines, validation fails, or activation fails, Foil keeps the previous version and settings. Results from the new version do not carry over to tasks already in progress. |
| Execution | Extensions that run code operate in a restricted extension host separate from the app. They cannot directly access OS files, networking, or processes; built-in Node.js modules; native libraries; audio callbacks; or app memory. Foil renders the UI from registered contributions, and panels can use only allowed controls. |
| Permissions | On every call, the host checks the extension ID and version, the current project, the granted permissions, and the scope of the request. Approving installation does not authorize music edits, media transfers, recording, or broadcast. If permissions are revoked, the host discards late responses to in-flight requests. Extensions cannot intercept the dedicated Panic shortcut, text input, or IME handling. |
| Failures | The host limits execution time, memory, and request volume. If an extension fails or stops responding, the host stops it and shows the cause and how to restart or disable it. Playback, recording, and other extensions continue running. Users can recover by starting in safe mode without external extensions. |

The process and limited JavaScript API are not an OS sandbox. Use tools from sources you trust. Foil does not verify the publisher's identity.

## Licensing

Foil is licensed under the GNU GPL version 3 or later. The [Foil Extension Exception](../LICENSE-EXTENSION-EXCEPTION.md) lets extensions that communicate with Foil only through the extension manifest, resource formats and host API described here use any license, including a proprietary one. The exception does not cover changes to Foil itself or code that links against Foil.
