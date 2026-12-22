---
description: Required before Foil GPUI work, including desktop input, async results and test clocks.
globs: ["crates/foil-gpui/**"]
---

# Foil desktop rules

Use only `gpui_kit` and `gpui_kit::component`; verify signatures against the locked version. Read the [Coding Guides](../skills/gpui-kit/references/coding-guides.md). For interaction or visual changes also read `gpui-kit-design-guides` and [Foil design](../../.stitch/DESIGN.md).

## Input and presentation

- Use message keys and active semantic theme tokens. Persist stable command, keybinding and theme IDs, never translated labels. See [customization](../../docs/customization.md); planned pack formats are not implemented APIs.
- Buttons, menus and keys dispatch one action or owner method. Put key context and handler on the focus path. Bind before `cx.set_menus`; rebuild native menus after binding or label changes.
- Do not intercept ordinary shortcuts during text editing or IME composition. First Esc cancels composition only; a later Esc may dismiss the top overlay. Restore focus to the invoker or the next logical target if it disappeared.
- Dedicated Panic (`Ctrl+Shift+.`) works even in text, IME and overlays. Never conflate it with Live's contextual Esc. Resume is explicit and does not start playback.

## Ownership and async work

- `App` owns global access. Name `Context<T>` `cx`; pass `window` before `cx` for window-local focus or actions. Use `entity.read(cx)` for inspection, `entity.update(cx, |state, cx| …)` for mutation with the inner `cx`. Never re-enter an entity update.
- Prefer `RenderOnce` for inputs alone and entity-backed `Render` for retained state. Do not recreate entities or subscriptions, start tasks, perform I/O or notify unconditionally during render. Use domain IDs for repeated elements, not indices or translations.
- Use `cx.listener` for owner mutations. Finish related changes before `cx.notify()`. Publish semantic events with `cx.emit` and retain `Subscription` handles on the owner.
- `cx.spawn` remains foreground. Use `cx.background_spawn` for reads and analysis. Across awaits use the async context from `cx.spawn` or `cx.spawn_in`, never borrowed entity/window contexts. Retain or await tasks; drop cancels them. Detach only intentional longer-lived work with an explicit failure path.
- Capture a downgraded entity when the callback must not retain the view. Apply on the foreground only to the original live view, project ID and revision. **Never redirect to the active window.** Keep input and the last valid result on failure and show recovery in the UI.

## GPUI tests

Use the GPUI executor timer and test clock, not thread sleeps or timers from other runtimes. Exit the window update before `cx.run_until_parked()`. For eventual state use `cx.wait_for(...)` with a timeout.

For scheduler failures run `SEED=<failing-seed> ITERATIONS=1 cargo test --locked -p foil-gpui --bin foil-app <case>`; add `PENDING_TRACES=1` for `Parking forbidden`. Fix the cause first, then run with the same seed and `ITERATIONS=20` for adjacent seeds. Do not retry until green.

Use the [feature map](../../docs/feature-map.md) for input, settings and invalidated work. Headless tests do not replace native screenshot, focus and keyboard checks for UI changes.
