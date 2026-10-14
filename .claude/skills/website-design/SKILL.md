---
name: website-design
description: Design, copy and publishing rules for the RAM Optimizer website (site/ — index.html, style.css, app.js, live at https://ramoptimizer.is-a.dev on Netlify). Covers the neumorphic look shared with the app, the no-hyphen minimal copy rules, the interactive app demo that must match the real app, previewing at phone and desktop sizes, and deploying. Use this whenever editing the site, its text, download links or demo, adding a section, or when an app feature changes and the website should reflect it — even if the user just says "update the site" or "add this to the page".
---

# RAM Optimizer website

A single static page in `site/` (no build step, no frameworks): `index.html`,
`style.css`, `app.js`, `assets/`. Netlify publishes `site/` (see
`netlify.toml`) to https://ramoptimizer.is-a.dev. It should look like the
app's big sibling: the same soft neumorphism, light by default.

## Look

- **Tokens in `:root`** mirror the app's `Palette` (`--bg`, `--ink`,
  `--ink-soft`, `--ink-faint`, `--accent`, `--accent-bg`, `--accent-ink`,
  `--track`, `--well`…) plus shadow recipes: `--raise`, `--raise-sm`,
  `--press`, `--press-sm`. Use them; don't introduce raw colors.
- **Light is the default.** Dark exists only through the toggle
  (`:root[data-theme="dark"]`), remembered in `localStorage`. Every new color
  needs its dark value there too.
- Raised cards (`box-shadow: var(--raise)`) for content, pressed wells
  (`var(--press-sm)`) for tracks and inputs, pill buttons (`.btn`,
  `.btn-primary`, `.btn-ghost`). Space Grotesk from Google Fonts; SVG icons are
  stroked with `currentColor`.
- Motion is gentle: `.reveal` elements fade up when scrolled into view
  (staggered automatically), and everything respects
  `prefers-reduced-motion`.

## Words

The owner wants it **short, simple and minimal**:

- **No hyphenated words** in visible copy — "auto clear" not "auto-clear",
  "built in" not "built-in", "one click" not "one-click". Reword rather than
  hyphenate. (Code, class names and URLs are fine.)
- Few words per line; headings are 2–4 words ("Simple. Small. Honest.",
  "Your game first.").
- Honest claims only. Don't say "signed" (releases aren't code signed yet;
  the updater *verifies* downloads), don't promise speedups the app can't
  deliver, keep the "No fake boosts" spirit.

## Downloads

Buttons link to the latest GitHub release asset, so they never need updating
per version:

- Installer (main buttons): `https://github.com/monyratanaksy-byte/ram-optimizer/releases/latest/download/RAMOptimizerSetup.exe`
- App only ("Just the app"): `.../releases/latest/download/RAMOptimizer.exe`

`.version-label` elements are filled at runtime from the GitHub API
(`releases/latest`); leave a sensible fallback in the HTML.

## The interactive demo

The hero holds a working HTML copy of the app window (`#app`, logic in the
"interactive app" part of `app.js`). Visitors judge the app by it, so:

- **Keep it in sync with the real app.** When an app feature ships or its
  wording changes (panels, row buttons, settings, status messages), mirror it
  here with the same labels and the same honest notes. Current parts: Optimize,
  Top apps with close and RAM limit per row, History, Auto clear with
  threshold and "Every" interval, Game mode, Settings panel (toggles + theme).
- It must **look interactive**: the "Live demo · Try it" label with arrow, the
  tapping hand and glowing buttons run until the first touch, then get out of
  the way. Keep that behavior for new controls (add them to `hintTargets` if
  they're key).
- It renders at a fixed 380px and is scaled with CSS `zoom` by `fitDemo()`
  (up to 1.22× on wide screens, down to fit phones). Size things in the
  unscaled 380px space.
- Re-render loops run every second; update existing nodes instead of
  rebuilding, and keep row order stable while a control inside a row is in
  use.
- Don't shadow browser globals with top-level names (a `const history`
  once broke `history.replaceState`); pick specific names like `samples`.

## Previewing

The `website` preview server (`/Users/monyratanaksy/Actual game/.claude/launch.json`)
serves `site/` on port 8080. Check every change at **desktop (1366×860)** and
**phone (375×812)**: no horizontal scroll, demo fully visible, text not
crowding the header. Click through any demo control you touched and read the
console for errors.

## Publishing

Deploying is public, so do it when the user asked for the site to be updated:

```bash
npx -y netlify-cli deploy --prod --no-build --dir site --site ramoptimizer-app
```

Then confirm the live page has the change
(`curl -s https://ramoptimizer.is-a.dev/ | grep -c "<something new>"`) and
commit the `site/` changes.
