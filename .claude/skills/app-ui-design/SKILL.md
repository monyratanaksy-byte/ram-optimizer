---
name: app-ui-design
description: Design rules and building blocks for the RAM Optimizer desktop app's Slint UI (crates/app/ui/*.slint) — the soft neumorphic look, palette, components, copy style and the layout gotchas this project has already hit. Use this whenever adding or changing anything the user sees in the app window or tray: a new panel, setting, button, row, finding, status message, icon or color, or when the user says the app UI looks off, too big, cramped or inconsistent — even if they don't mention Slint or design.
---

# RAM Optimizer app UI

The app is a small frameless window that *is* a rounded neumorphic card on a
transparent background, with mac-style traffic lights. It starts compact (a
summary card with a toolbar) and slides open one panel at a time. The owner
cares a lot about it feeling minimal, compact and calm, so the default answer
to "should this be bigger/louder/another row?" is no.

Files: `crates/app/ui/neu.slint` (palette, icons, Raised, Inset, NeuButton),
`widgets.slint` (everything reusable), `app.slint` (the window and panels).
Rust fills the UI from `crates/app/src/view.rs`.

## Look

- **Surfaces are either raised or pressed in, never flat boxes with borders.**
  `Raised` stacks two faces because Slint allows one shadow per element (dark
  bottom-right, light top-left). `Inset` fakes an inner shadow with shifted,
  progressively lighter copies of the shape. Reuse them; don't hand-roll
  shadows.
- **Pressed = active.** A button sinks (`active: true`) to show it's on or its
  panel is open. Toggles that change a mode (game mode, a RAM limit) also turn
  their icon amber (`accent-when-active: true`); panel buttons just stay
  pressed (`accent-when-active: false`).
- **Colors come only from `Palette`** so light, dark and "follow system" all
  work. Ink for text and data, `ink-soft` for captions, `ink-faint` for hints
  and off states, `accent` (amber) sparingly for "on" and attention,
  `warn-bg`/`warn-ink` for warning chips and the status line, `good` for
  healthy findings. No new hex values in widgets; add a palette entry (both
  themes) if something truly needs one.
- **Type:** Space Grotesk. Big number 34px, available 20px, row names 13–14px,
  captions 11–12px, chips 10px.
- **Round everything:** pills (`height / 2`) for buttons and chips, 22–30px
  radius for cards and wells.
- **Icons** are SVG path strings on a 24×24 grid in `Icons`, stroked (1.8px),
  not filled. Add new ones there.

## Building blocks (prefer these over new components)

| Need | Use |
|---|---|
| Button, icon button, pill text button | `NeuButton` (`text`, `icon`, `warn`, `active`, `label`) |
| Flat icon in the title bar | `IconButton` |
| On/off | `NeuToggle` (controlled: `checked` in, `toggled(bool)` out) |
| Setting with explanation + switch | `SettingRow` |
| Number in steps | `NeuSlider` (`minimum`, `maximum`, `step`, `value <=>`) |
| A few choices | `Segmented` |
| Small tag in a row | `Chip` (`warn` for attention) |
| App, startup, gaming, finding rows | `AppRowView`, `StartupRowView`, `GamingRowView`, `FindingRowView` |

Every interactive element sets `accessible-role`/`accessible-label` (and a
default action), including icon-only buttons — e.g. `label: "Close " + name`.

## Layout rules learned the hard way

- **Compact first.** The card is 380px wide. New features go in an existing
  panel or settings tab, or a row's inline state (like the close confirmation
  or the RAM limit slider replacing the row), not new windows.
- **One chip per app row,** picked by priority (closing › growth › limit ›
  idle). More chips push the buttons off the row. Chips `elide` and have a
  min width.
- **Rows are keyed by app name, not index.** Rows re-sort every second, so
  per-row UI state (confirming, editing) lives in the window as
  `confirming-app` / `limiting-app` strings, and slider drafts live in window
  properties so the refresh doesn't move the knob under the pointer.
- **Rust updates lists with `sync_rows`** (in place, only changed rows) so
  items keep hover/press state. Don't `set_vec` every tick.
- **Long text:** wrapped `Text` inside panels and flickables mis-measures its
  height. For multi-line details write explicit `"\n"` lines with
  `overflow: elide`; reserve `wrap: word-wrap` for places already proven to
  size correctly (settings details, findings).
- **Panel height animation:** the window jumps to the tallest size
  (`max-panel`) while animating, then settles. If a new panel is taller than
  `max-panel`, raise it.
- **Slint names to avoid:** `row` and `close` clash with built-ins (use
  `item`, `close-app`). Use `content-height`, not `viewport-height`.

## Words

Short, plain, honest. Say what happened or what will happen, in a few words:
"Freed 1.2 GB from 6 background apps", "Chrome now stays under 2 GB",
"Admin mode needs Windows' permission". No hype ("boost", "turbo"), no
promises the app can't keep — if something is a trade-off, say so briefly
("lower is slower", "Short gaps can make idle apps slow to wake"). Status
messages show for 4 seconds in the caption line; keep them under ~40
characters so they don't elide.

## Checking your change

1. `cargo build -p ram-optimizer`, then run the Mac demo:
   `cp target/debug/ram-optimizer target/debug/RAMOptimizer.app/Contents/MacOS/ram-optimizer && open target/debug/RAMOptimizer.app --args --demo`
   (demo data on macOS; settings land in `~/Library/Application Support/RAM Optimizer/`).
2. Look at it — screenshot the window and zoom into the change, in light
   **and** dark (Settings › General › Theme). Open the panel you touched and
   check nothing is clipped or pushed out.
3. `cargo clippy --workspace` and
   `cargo clippy -p ram-optimizer -p ram-core --target x86_64-pc-windows-gnu`
   both clean; `cargo test --workspace` passes.
