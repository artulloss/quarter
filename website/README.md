# Website

The page opens on a simulated Mac with Quarter's Task Picker on it. At first
that is a picture. Clicking it, using the Mac's menu bar or Dock, or pressing
⌘⇧Space starts the app itself in the same place: Quarter compiled to
WebAssembly (GPUI's web platform) with mock data and a seeded week of time.
Nothing of it downloads before that. Without JS, on screens too small for
Quarter's windows, and where the demo can't run (it needs WebGPU or WebGL2) or
fails to start, a recorded reel takes the Mac's place. `#demo` in the address
starts the live demo directly; Reset Demo reloads with it.

The shortcut works held down or one key at a time, and from elsewhere on the
page it goes back to a demo that is already running; the line beside Download
shows the keys as they register. Scrolling that stops just short of the Mac
settles on it, until Quarter runs.

Site links and Download stay outside the simulated Mac, which only holds what a
Mac would.

The live demo needs a viewport at least 720px wide and 560px tall. Resizing
below that switches to the reel; enlarging it restores the same live session.
Pages opened on smaller screens offer the demo once there is enough room.
Run the responsive behavior checks with `npm --prefix website test`.

| File | Role |
| --- | --- |
| `src/index.html`, `src/page.css` | The page and its looks |
| `src/page.mjs` | Starting and resetting the demo, settling on the Mac, and the reel |
| `src/accordion.mjs` | Opening and closing the questions |
| `src/day-table.mjs` | The example day as a table, in a window that looks like Review Time (`crates/desktop/src/history.rs`) |
| `src/examples.mjs` | Playing the two examples once as they scroll into view: time settling on what is billed, and lunch cut out |
| `src/keys.mjs` | The shortcut that starts the demo, held or one key at a time |
| `src/launch.mjs` | What the shortcut looks like: the keys' lights join, cross to the Task Picker and run around it while Quarter downloads |
| `src/fonts/` | Onest, the page's typeface (SIL Open Font License) |
| `src/mac.mjs`, `src/mac.css` | The simulated Mac around Quarter: menu bar, menus, Dock, window looks |
| `src/media/` | The reel: AV1 and H.264 MP4s and a poster (`scripts/demo/record.sh`); the picture of the Task Picker (`scripts/demo/still.mjs`); the wallpaper, generated with Codex and then darkened; the app icon |
| `src/demo.mjs` | Starts Quarter, makes its windows behave like Mac windows (buttons, move, resize, zoom, tile, full screen, minimize, stacking) |
| `src/tile-menu.mjs` | The green button's menu, which opens when the pointer rests on the button or holds it: tiling and full screen |
| `schema.mjs` | Writes the FAQ in `index.html` into the page as structured data, for the build and the dev server |
| `test/` | Tests for the shortcut, the schema, the page's example day, the Download links and the recording's script (`npm --prefix website test`) |
| `build.mjs` | Builds Quarter for the web into `target/web/app`, then assembles `dist/` |
| `serve.mjs` | Dev server (`src/` plus the built app) or preview (`--dist`) |

## Prerequisites

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked   # must match Cargo.lock
brew install llvm        # macOS: a clang with a wasm target, for SQLite and ring
brew install binaryen    # optional: wasm-opt shrinks the module further
```

On Linux the system clang already targets wasm. `build.mjs` checks the
wasm-bindgen version and finds Homebrew's clang by itself (or set
`CC_wasm32_unknown_unknown`).

## Develop

```sh
npm --prefix website start             # build everything and serve http://localhost:8173/
```

No npm packages are needed; the scripts only run Node.

| Script | Does |
| --- | --- |
| `dev` | Build the app, then serve `src/` directly, so page edits need no rebuild |
| `app` | Rebuild only Quarter for the web after Rust changes (reload the page) |
| `build` | `app`, then assemble `dist/` |
| `preview` | Serve `dist/` as built |
| `test` | Run the tests |

Pass a port to the server, e.g. `node website/serve.mjs 8080`.

## Deploy

```sh
npm --prefix website run build      # then `run preview` to check the result
```

Upload `website/dist` to any static host. No special headers are needed: the
build is single-threaded, so it does not need cross-origin isolation. Serve
`.wasm` as `application/wasm` with compression (about 6 MB gzipped, under
5 MB with Brotli).

`scripts/release.sh` builds this site and deploys it to Cloudflare Pages after
publishing the desktop release. Authenticate once with `npx --yes wrangler@4 login`.
The default project is `quarter` (served at quarter-1ix.pages.dev), production branch `main`; set
`QUARTER_PAGES_PROJECT` / `QUARTER_PAGES_BRANCH` to override them. The branch must
match the project's production branch to update the main site address.
`--no-upload` builds without publishing; `--no-website` skips the site entirely.

To update the site without releasing a new version of the app:

```sh
scripts/deploy-website.sh              # build, then deploy to production
scripts/deploy-website.sh --preview    # deploy to a preview URL instead
scripts/deploy-website.sh --no-build   # deploy website/dist as is (e.g. retry a failed upload)
```

It uses the same `QUARTER_PAGES_PROJECT` / `QUARTER_PAGES_BRANCH` settings.

## How the demo works

- The web build (`cfg(target_family = "wasm")` in `crates/desktop`) always
  runs in demo mode (`crates/desktop/src/demo.rs`) with its database in
  memory: it seeds the mock catalog and a working week (older days
  submitted, recent ones drafts). Reloading the page starts over, which is
  what **Reset Demo** does.
- The page simulates macOS 27 around Quarter (`mac.mjs`, `mac.css`): sizes
  were measured on macOS 27.2 and are listed in `mac.css`. Quarter's menu bar
  menu mirrors `crates/platform/src/macos.rs`; change both together. It and
  the ⌘⇧Space shortcut call the exported `quarterCommand("palette" | "toggle" |
  "history" | "settings" | "email" | "stop")`; Quarter reports the menu bar's
  title and status line through `window.quarterTray`. The Apple and Finder
  menus are scenery, with every item disabled. Icons and wallpaper are our own: SF Symbols, SF
  fonts and Apple's wallpapers may not be shipped on a website. The menu bar
  text uses the visitor's own system font, so it is SF on a Mac.
- The picture of the Task Picker must match the live one. Run
  `node scripts/demo/still.mjs` after changing Quarter's looks, the mock data or
  the wallpaper. The recording shows the same Mac: `scripts/demo/record.sh` makes
  it from this page's demo, so run that too, and when the simulated Mac changes.
- The page is always dark and Quarter's windows on it always light, whatever the
  visitor's system says: `demo.mjs` answers the media query GPUI asks.
- Another app may own ⌘⇧Space (1Password, or Quarter itself), and then the page
  never sees it. Its keys one by one, clicking, the menu bar and the Dock always
  work, though once Quarter runs its keys one by one only work while the page is
  scrolled away from it. F6 moves the
  keyboard out of the demo, whose windows use Tab themselves.
- GPUI's web platform supports a single window. `vendor/gpui_platform_web`
  patches it so every window gets its own canvas in an element inside
  `[data-gpui-windows]`, sharing one GPU device (WebGL2: one each); see its
  `QUARTER_PATCHES.md`. `demo.mjs` adds the window buttons in the
  space Quarter keeps free in its title row, moves windows dragged by that
  row (a double click there is full screen, and back), resizes them by sizing
  the element, and closes them by sending it a
  `gpui-close` event.
- Browsers have no system fonts: the web build embeds subsets of Inter (text)
  and DejaVu Sans (key symbols such as ⌘ ↵ ⌫) from `assets/fonts`.
- Network calls fail in the browser (no sockets); the demo only uses the
  mock provider, so nothing ever leaves the page.
- The `web` Cargo profile builds for size (`opt-level = "s"`, fat LTO,
  `panic = "abort"`).
