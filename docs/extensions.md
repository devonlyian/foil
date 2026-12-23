# Creating and installing Foil extensions

This is the design from [PRD §7.3](prd.md). Language and theme packs (Example 1) can be installed from local `.foil-ext` files today. Everything that runs code, including commands, menus, panels, permissions and development mode, is still **proposed**; Foil refuses such packages. An archive may hold up to 64 files and 4 MiB, a manifest 64 KiB and each resource 1 MiB.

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

`main.js` is a JavaScript module that uses only the API provided by the host. If you write it in TypeScript, compile it to JavaScript before distribution. The first time a command is invoked, the host activates the module and runs the registered command.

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

## Menus and auxiliary panels

- Users can find registered commands by name and author in the command palette. In `contributes.menus`, `target` is a menu location exposed by Foil, and `command` is the ID of a command registered in the same package. If a shortcut conflicts with an existing binding, it continues to invoke the original command until the user changes the binding.
- Register `id`, `titleKey`, and `command` in `contributes.views` so users can open the view in the right-hand auxiliary panel. For example, a user can select an item from a list of suggested chords to invoke an arrangement command. Foil renders the lists and buttons; extensions cannot inject arbitrary windows or web pages. Opening a panel does not run an edit command.

## Boundaries enforced by the host

| Area | Rule |
|---|---|
| Package | `id` is a unique ID in `publisher.name` format, `version` is the release version, and `apiVersion` identifies the compatible host API version. An ID does not authenticate the author. A package from a different source with the same ID does not automatically replace the installed package. Foil rejects unsupported APIs or permissions, duplicate IDs, paths that point outside the package, and damaged resources before registration. |
| Updates | Foil validates each new version separately and asks for consent again if it requests more permissions. If the user declines, validation fails, or activation fails, Foil keeps the previous version and settings. Results from the new version do not carry over to tasks already in progress. |
| Execution | Extensions that run code operate in a restricted extension host separate from the app. They cannot directly access OS files, networking, or processes; built-in Node.js modules; native libraries; audio callbacks; or app memory. Foil renders the UI from registered contributions, and panels can use only allowed controls. |
| Permissions | On every call, the host checks the extension ID and version, the current project, the granted permissions, and the scope of the request. Approving installation does not authorize music edits, media transfers, recording, or broadcast. If permissions are revoked, the host discards late responses to in-flight requests. Extensions cannot intercept the dedicated Panic shortcut, text input, or IME handling. |
| Failures | The host limits execution time, memory, and request volume. If an extension fails or stops responding, the host stops it and shows the cause and how to restart or disable it. Playback, recording, and other extensions continue running. Users can recover by starting in safe mode without external extensions. |

The first stable release will support development in folders and distribution through local files. Authors and users must be able to complete this workflow with the same package, without an online marketplace.

## Licensing

Foil is licensed under the GNU GPL version 3 or later. The [Foil Extension Exception](../LICENSE-EXTENSION-EXCEPTION.md) lets extensions that communicate with Foil only through the extension manifest, resource formats and host API described here use any license, including a proprietary one. The exception does not cover changes to Foil itself or code that links against Foil.
