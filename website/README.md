# Website

The page shows a recorded reel of Quarter (`src/media`, made by
`scripts/demo/record.sh`). Where the live demo can run (WebGPU or WebGL2, a
screen large enough for Quarter's windows) it adds **Try it in your browser**,
which swaps the reel for the app itself: Quarter compiled to WebAssembly
(GPUI's web platform) with mock data and a seeded week of time. The page
works with no JS (the reel plays; the button stays hidden), and goes back to
the reel if the demo fails to start. `#demo` in the address starts the live
demo directly; Reset Demo reloads with it.

| File | Role |
| --- | --- |
| `src/index.html` | The page: the reel, the Try button, the demo's taskbar and Reset |
| `src/media/` | The reel: AV1 and H.264 MP4s and a poster (`scripts/demo/record.sh`) |
| `src/demo.mjs` | Starts Quarter, frames its windows (controls, drag, stacking), centers new ones |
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
- The page's taskbar stands in for the menu bar. Its menu calls the exported
  `quarterCommand("palette" | "history" | "settings" | "stop")`; Quarter
  reports the menu bar's title and status line through `window.quarterTray`.
- GPUI's web platform supports a single window. `vendor/gpui_platform_web`
  patches it so every window gets its own canvas in an element inside
  `[data-gpui-windows]`, all sharing one GPU device; see its
  `QUARTER_PATCHES.md`. `demo.mjs` adds Mac-style window controls in the
  space Quarter keeps free in its title row, moves windows dragged by that
  row, and closes them by sending the element a `gpui-close` event.
- Browsers have no system fonts: the web build embeds subsets of Inter (text)
  and DejaVu Sans (key symbols such as ⌘ ↵ ⌫) from `assets/fonts`.
- Network calls fail in the browser (no sockets); the demo only uses the
  mock provider, so nothing ever leaves the page.
- The `web` Cargo profile builds for size (`opt-level = "s"`, fat LTO,
  `panic = "abort"`).
