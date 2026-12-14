# GPUI API notes

GPUI dependencies are pinned (root `CLAUDE.md`), so the facts verified here stay
valid until `Cargo.lock` moves a `gpui-*` version — re-verify the affected
entries when it does. This file exists so agents do not re-grep the cargo
registry for each lookup.

Registry sources live under `C:\Users\Wahdam\.cargo\registry\src\index.crates.io-*\`.
Where to look first:

| Question | Start at |
| --- | --- |
| `div()` style builders (`flex`, `px`, `bg`, `gap`, …) | `gpui-pre-0.3.16\src\styled.rs`, `src\style.rs` |
| Units and conversions (`Pixels`, `DefiniteLength`) | `gpui-pre-0.3.16\src\geometry.rs` |
| Elements (`svg()`, `img()`, …) | `gpui-pre-0.3.16\src\elements\` |
| Test harness (`TestAppContext`, render/inspect loop) | `gpui-kit-0.13.0\src\` |

## Verified facts

Provenance: verified against the pinned sources and exercised in
`crates/host-window` tests (2026-12). `file:line` where recorded.

### Layout

- `line_height(px(16.8))` compiles: `line_height` takes `impl Into<DefiniteLength>`
  (styled.rs:740) and `Pixels` converts into it (geometry.rs:3698).
- `w_full()`, `min_w_0()`, `max_w_full()`, `flex_shrink_0()`, `flex_1()` exist on `div()`.
- `overflow_hidden()` exists (styled.rs:148).
- Sizing is border-box (Taffy default): `w_full()` on a bordered, padded element
  already includes border and padding — no `box-sizing` equivalent needed.
- `svg()` (elements/svg.rs:30) inherits its size from the surrounding `text_style`:
  wrap an `IconName` child in `div().text_size(px(16.))` to set the icon size.
- `Pixels` supports `+`, `-`, `/` and `PartialEq`/`PartialOrd` — bounds arithmetic
  in test assertions is safe.

### Testing

- `#[gpui_kit::test]` attribute; the repo's standard opener is
  `cx.update(gpui_kit::init)` followed by `cx.executor().allow_parking()`.
- `div().test_support().aria_label(text)` makes an element findable by id and
  inspectable; `.label()` on a found element returns its aria label.
- `window.find(id)` / `window.try_find(id)` return handles with `.bounds()`,
  `.label()`, `.visible()`. `bounds()` is border-box: a test asserts a 440px
  bordered dialog reports exactly `px(440)`.
- Render and inspect in one closure:
  `cx.update_window(window, |_, window, cx| { window.render_frame(cx); ... })`.
- Canonical end-to-end examples: the test bodies in
  `crates/host-window/src/shell.rs` and the screen modules beside it;
  the shared harness (`TestShell`, `open_shell_window*`, `wait_for_window`, the runtime
  helpers) lives in `crates/host-window/src/test_support.rs` (issue #107).
- GPUI timers are virtual under `TestAppContext`: a background task's timer does not
  fire while `wait_for_window` pumps in real time, so a window loop driven by
  `background_executor().timer` never ticks. Advance it with
  `cx.executor().advance_clock(Duration::from_millis(50))` once per wait round, keeping
  the step below the loop's interval (the window observes the control face every
  200 ms; issue #102). Without it, observation-driven UI assertions fail.
- `past_poll_rounds(cx, n)` (test_support.rs) waits `n` observation rounds, allowing
  `OBSERVATION_INTERVAL + 50 ms` per round.

### Background work in the window

- A blocking call in a fast poll is a hazard: `if_addrs::get_if_addrs()` (the adapter
  list) is an OS enumeration, and running it on the window's 200 ms observation tick
  under the `SharedHost` lock serialised Start/Stop and settings writes. Give such a
  read its own cadence plus an on-demand refresh after the actions that change it, and
  keep a failed read from blanking the last known value (issue #102).

## Adding an entry

Append new verified facts with the registry `file:line` when known; delete an
entry when a dependency bump invalidates it.