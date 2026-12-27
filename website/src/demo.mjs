// Starts Quarter, built for the web (GPUI's browser platform, see
// vendor/gpui_platform_web), in the website's demo. Each Quarter window is an
// element with its own canvas inside the desktop element; this module makes
// them behave as Mac windows: buttons, moving, resizing, stacking, zooming,
// tiling and minimizing. mac.mjs draws the menu bar and the Dock around them.
import { TileMenu } from "./tile-menu.mjs";

/** Why this browser cannot run the demo, or null when it can. Quarter draws
 *  with WebGPU, or WebGL2 where WebGPU is missing. */
export async function unsupported() {
  if (typeof WebAssembly !== "object") return "WebAssembly is not available";
  if (!document.createElement("canvas").getContext("webgl2") && !navigator.gpu) {
    return "neither WebGPU nor WebGL2 is available";
  }
  return null;
}

/**
 * Starts Quarter in `container`. `onWindows` gets Quarter's windows
 * ({ id, title, titled, focused, minimized, hidden, z, thumbnail, focus() }) whenever
 * they change; `onTray(title, detail)` gets what the menu bar would show (both
 * "" when idle); `onProgress(share)` how much is downloaded, 0 to 1;
 * `dockTarget()` is where minimized windows go. Resolves once Quarter is
 * running. A page runs Quarter once. Quarter saves its data in this browser;
 * `reset()` forgets it, then reload to start over.
 */
export async function boot({ container, onWindows = () => {}, onTray = () => {}, onProgress = () => {}, dockTarget }) {
  container.dataset.gpuiWindows = "";
  alwaysLight();
  window.quarterTray = (title, detail) => onTray(title, detail);
  const frames = new Frames(container, onWindows, dockTarget);
  // The glue runs Quarter's main as soon as the module is instantiated.
  const [app, { default: size }] = await Promise.all([import("./app/quarter.js"), import("./app/size.js")]);
  await app.default({ module_or_path: download(new URL("./app/quarter_bg.wasm", import.meta.url), size, onProgress) });
  return {
    /** A menu command for Quarter (see crates/desktop/src/demo.rs). */
    send: (command) => {
      if (command !== "stop") frames.unhide(); // opening a window shows the app
      app.quarterCommand(command);
    },
    /** Forgets the saved demo and API key (see crates/platform/src/web_store.js). */
    reset: () => app.quarterReset(),
    closeAll: () => frames.hosts().forEach(close),
    hide: () => frames.hide(),
    showAll: () => frames.showAll(),
  };
}

/** Quarter follows the system's light or dark setting, which on the web is one
 *  media query. The demo's desktop is dark, so its windows are always light. */
function alwaysLight() {
  const matchMedia = window.matchMedia.bind(window);
  window.matchMedia = (query) => matchMedia(query === "(prefers-color-scheme: dark)" ? "not all" : query);
}

/** Fetches the module, reporting progress. `size` is its uncompressed size,
 *  from the build: the response's Content-Length is of the compressed one. */
async function download(url, size, onProgress) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url.pathname}: ${response.status}`);
  let done = 0;
  const counted = response.body.pipeThrough(new TransformStream({
    transform(chunk, out) {
      done += chunk.length;
      onProgress(Math.min(done / size, 1));
      out.enqueue(chunk);
    },
  }));
  return new Response(counted, { headers: { "Content-Type": "application/wasm" } });
}

/** Quarter's windows draw their own title row, as under the Mac's transparent
 *  title bar: 40px tall, its left 84px kept free for the window controls. */
const TITLE_ROW = 40;
const CONTROLS = 84;
/** From where to where Review Time's title row has its week and the arrows
 *  around it (crates/desktop/src/history.rs), with room for the longest dates. */
const WEEK = [165, 480];
/** How far the pointer moves on the title row before it drags the window;
 *  a shorter press is a click for Quarter (its week arrows live there). */
const DRAG_SLOP = 4;
/** Zoomed windows, and those too tall for the desktop, stop above the Dock. */
const DOCK = 78;
/** Tiled windows keep this far from each other and the desktop's edges. */
const GAP = 8;
/** Where tiled windows go: left, top, width and height, as shares of the desktop. */
const TILES = {
  left: [0, 0, .5, 1], right: [.5, 0, .5, 1], top: [0, 0, 1, .5], bottom: [0, .5, 1, .5], fill: [0, 0, 1, 1],
  topLeft: [0, 0, .5, .5], topRight: [.5, 0, .5, .5], bottomLeft: [0, .5, .5, .5], bottomRight: [.5, .5, .5, .5],
};
/** Arrangements of several windows, for the last used ones in order. */
const ARRANGEMENTS = {
  halves: ["left", "right"],
  thirds: ["left", "topRight", "bottomRight"],
  quarters: ["topLeft", "topRight", "bottomLeft", "bottomRight"],
};

/** Window buttons, with the glyphs they show while the pointer is over them. */
const BUTTONS = `
  <button type="button" class="close" aria-label="Close"><svg viewBox="0 0 14 14"><path d="M4.4 4.4l5.2 5.2M9.6 4.4L4.4 9.6"/></svg></button>
  <button type="button" class="minimize" aria-label="Minimize"><svg viewBox="0 0 14 14"><path d="M4 7h6"/></svg></button>
  <button type="button" class="zoom" aria-label="Zoom"><svg viewBox="0 0 14 14"><path d="M4.3 4.3h3.9L4.3 8.2zM9.7 9.7H5.8L9.7 5.8z"/></svg></button>`;

/** Window frames: GPUI owns each window element (it adds it, sizes it and
 *  removes it when the window closes); this adds the window controls,
 *  moving, resizing and placement. */
class Frames {
  constructor(container, onChange, dockTarget) {
    this.container = container;
    this.onChange = onChange;
    this.dockTarget = dockTarget;
    this.ids = 0;
    // host -> { id, height, thumbnail, restore, tile }: `height` is how tall the
    // window is given the room, `restore` the box a zoomed or tiled window goes
    // back to, `tile` where it is tiled (not when zoomed).
    this.info = new WeakMap();
    this.full = null; // the window in full screen
    this.menu = new TileMenu(container.parentElement);
    // Whether the last press was on this Mac rather than the page around it.
    this.engaged = true;
    this.finder = false; // the desktop itself was clicked last
    document.addEventListener("pointerdown", (e) => {
      this.engaged = container.parentElement.contains(e.target);
      if (this.engaged) this.finder = e.target === container;
    }, true);
    this.top = 1;
    this.known = new WeakSet();
    // Only the container's children: the controls this adds inside windows
    // must not trigger it again.
    this.observer = new MutationObserver((changes) => {
      this.sync();
      if (changes.some((c) => c.removedNodes.length)) this.focusNext();
    });
    this.observer.observe(container, { childList: true });
    this.titles = new MutationObserver(() => this.sync());
    this.layout = new ResizeObserver(() => this.fit());
    this.layout.observe(container);
    for (const type of ["focusin", "focusout"]) {
      // After the focus change settles, so document.activeElement is final.
      document.addEventListener(type, () => setTimeout(() => this.report()));
    }
  }

  hosts() {
    return [...this.container.querySelectorAll(":scope > [data-gpui-window]")];
  }

  sync() {
    if (this.menu.button && !this.menu.button.isConnected) this.menu.close();
    if (this.full && !this.full.isConnected) this.setFull(null);
    for (const host of this.hosts()) {
      if (!this.known.has(host)) this.adopt(host);
      host.classList.toggle("titled", !!host.dataset.title);
    }
    this.report();
  }

  adopt(host) {
    this.known.add(host);
    this.info.set(host, { id: ++this.ids, height: parseFloat(host.style.height) });
    this.titles.observe(host, { attributes: true, attributeFilter: ["data-title", "style"] });
    host.classList.add("frame");
    // Titled windows get the Mac's window controls; the Task Picker has none
    // (it closes when it loses focus).
    const controls = document.createElement("div");
    controls.className = "frame-controls";
    controls.innerHTML = BUTTONS;
    controls.querySelector(".close").addEventListener("click", () => close(host));
    controls.querySelector(".minimize").addEventListener("click", () => this.minimize(host));
    const zoom = controls.querySelector(".zoom");
    zoom.disabled = !host.dataset.minSize; // as on the Mac, for windows of a fixed size
    this.menu.bind(zoom, {
      click: () => this.zoom(host),
      available: () => this.full !== host,
      choose: (tile) => this.tile(host, tile),
    });
    // The buttons work on a window behind others without bringing it forward.
    controls.addEventListener("mousedown", (e) => e.preventDefault());
    const glass = document.createElement("div");
    glass.className = "glass";
    const edges = ["n", "s", "e", "w", "ne", "nw", "se", "sw"].map((edge) => {
      const el = document.createElement("div");
      el.className = "frame-edge";
      el.dataset.edge = edge;
      el.addEventListener("mousedown", (e) => e.preventDefault());
      el.addEventListener("pointerdown", (e) => { if (e.button === 0) this.resize(host, e, edge); });
      return el;
    });
    host.append(glass, controls, ...edges);
    // Capture phase: runs before Quarter's canvas sees the event.
    host.addEventListener("pointerdown", (e) => {
      if (e.target.closest(".frame-controls")) return;
      this.raise(host);
      if (host.dataset.title && e.target.tagName === "CANVAS" && e.button === 0 && e.offsetY < TITLE_ROW) {
        this.drag(host, e, DRAG_SLOP);
      }
    }, true);
    host.addEventListener("dblclick", (e) => {
      if (e.target.tagName === "CANVAS" && onTitleBar(host, e.offsetX, e.offsetY)) this.toggleFull(host);
    });
    host.addEventListener("focusin", () => this.raise(host));
    this.raise(host);
    this.center(host);
  }

  /** Hides Quarter: its windows disappear, without going to the Dock. */
  hide() {
    if (this.full) this.leaveFull();
    this.finder = true; // no window takes over
    for (const host of this.hosts()) {
      if (!host.dataset.title) { // the Task Picker: its shortcut opens a new one
        close(host);
        continue;
      }
      this.info.get(host).hidden = true;
      host.dataset.hidden = "";
    }
    if (this.container.contains(document.activeElement)) document.activeElement.blur();
    this.report();
  }

  unhide() {
    const hidden = this.hosts().filter((h) => this.info.get(h)?.hidden);
    if (!hidden.length) return;
    this.finder = false;
    for (const host of hidden) {
      this.info.get(host).hidden = false;
      delete host.dataset.hidden;
    }
    this.report();
  }

  /** Every window, also hidden and minimized ones, with the last used in front. */
  showAll() {
    this.unhide();
    const hosts = this.hosts().filter((h) => h.dataset.title).sort((a, b) => a.style.zIndex - b.style.zIndex);
    for (const host of hosts) if (this.info.get(host).minimized) this.restore(host);
    const top = hosts.at(-1);
    if (!top) return;
    this.raise(top);
    focusWindow(top);
  }

  raise(host) {
    if (host.style.zIndex !== String(this.top)) host.style.zIndex = String(++this.top);
  }

  /** Centers a new window, a little above the middle where the eye expects a
   *  launcher. GPUI placed it for the whole browser window, not this desktop. */
  center(host) {
    this.fitHeight(host);
    const { clientWidth: cw, clientHeight: ch } = this.container;
    const top = Math.min((ch - host.offsetHeight) * 0.4, ch - DOCK - host.offsetHeight);
    host.style.left = `${Math.max(0, Math.round((cw - host.offsetWidth) / 2))}px`;
    host.style.top = `${Math.max(0, Math.round(top))}px`;
  }

  /** Keeps `host` short enough to show whole above the Dock, as macOS does.
   *  Quarter's windows scroll, but their buttons are in the bottom row, and a
   *  window of a fixed size (Settings) could not be made shorter by hand. */
  fitHeight(host) {
    const height = this.info.get(host)?.height, room = this.container.clientHeight - DOCK;
    if (height && room > 0) place(host, { height: Math.min(height, room) });
  }

  /** Keep controls reachable when the page changes size. Hidden demos have
   *  no layout; wait until they are visible before adjusting their windows. */
  fit() {
    const { clientWidth: width, clientHeight: height } = this.container;
    if (!width || !height) return;
    this.menu?.close();
    for (const host of this.hosts()) {
      const info = this.info.get(host);
      this.fitHeight(host);
      if (info?.restore) {
        place(host, tileBox(host, info.tile, width, height));
      } else {
        place(host, {
          left: clamp(host.offsetLeft, 0, Math.max(0, width - host.offsetWidth)),
          top: clamp(host.offsetTop, 0, Math.max(0, height - TITLE_ROW)),
        });
      }
    }
  }

  /** Moves `host` with the pointer once it has moved `slop` pixels. Until
   *  then Quarter gets the events as usual; after, they are the drag's. */
  drag(host, e, slop) {
    if (this.full === host) return;
    let { offsetLeft: left, offsetTop: top } = host;
    const { clientWidth: cw, clientHeight: ch } = this.container;
    let dragging = false;
    track(e, (dx, dy, m) => {
      if (!dragging && Math.hypot(dx, dy) < slop) return;
      if (!dragging) {
        settle(host);
        const info = this.info.get(host);
        if (info.tile) { // back to its own size, under the pointer
          const { width, height } = info.restore, at = host.getBoundingClientRect();
          left += (e.clientX - at.left) * (1 - width / at.width);
          place(host, { width, height });
          this.fitHeight(host); // the desktop may have changed since
          info.tile = info.restore = null;
        }
      }
      dragging = true;
      m.stopPropagation();
      place(host, {
        left: clamp(left + dx, CONTROLS - host.offsetWidth, cw - CONTROLS),
        top: clamp(top + dy, 0, ch - TITLE_ROW),
      });
    });
  }

  /** Resizes `host` from one of its edges or corners. GPUI redraws when the
   *  element's size changes. */
  resize(host, e, edge) {
    focusWindow(host);
    settle(host);
    const { offsetLeft: left, offsetTop: top, offsetWidth: width, offsetHeight: height } = host;
    const [minWidth, minHeight] = minSize(host);
    const info = this.info.get(host);
    info.tile = info.restore = null;
    track(e, (dx, dy, m) => {
      m.stopPropagation();
      const box = { left, top, width, height };
      if (edge.includes("e")) box.width = Math.max(minWidth, width + dx);
      if (edge.includes("s")) box.height = Math.max(minHeight, height + dy);
      if (edge.includes("w")) {
        box.width = Math.max(minWidth, width - dx);
        box.left = left + width - box.width;
      }
      if (edge.includes("n")) {
        box.height = clamp(height - dy, minHeight, height + top); // not under the menu bar
        box.top = top + height - box.height;
      }
      if (box.height !== height) info.height = box.height;
      place(host, box);
    });
  }

  /** The green button: fills the desktop, or goes back to the size before. */
  zoom(host) {
    if (this.full === host) return this.leaveFull();
    const info = this.info.get(host);
    if (info.minimizing) return;
    this.move(host, () => {
      if (info.restore) {
        place(host, info.restore);
        info.tile = info.restore = null;
        this.fit();
      } else {
        this.put(host);
      }
    });
    this.raise(host);
    focusWindow(host);
  }

  /** Tiles `host` as chosen in the green button's menu. Arrangements take the
   *  windows used before it along. */
  tile(host, tile) {
    if (this.info.get(host).minimizing) return;
    if (tile === "full") {
      this.move(host, () => this.setFull(host));
    } else if (ARRANGEMENTS[tile]) {
      const others = this.hosts()
        .filter((h) => h !== host && h !== this.full && h.dataset.title)
        .filter((h) => { const i = this.info.get(h); return !i.minimized && !i.minimizing && !i.hidden; })
        .sort((a, b) => b.style.zIndex - a.style.zIndex);
      const windows = [host, ...others].slice(0, ARRANGEMENTS[tile].length);
      windows.forEach((h, i) => this.move(h, () => this.put(h, ARRANGEMENTS[tile][i])));
      // Above any window that isn't part of it.
      for (const h of windows.reverse()) this.raise(h);
    } else {
      this.move(host, () => this.put(host, tile));
    }
    this.raise(host);
    focusWindow(host);
  }

  /** Places `host` in a tile, or zoomed without one, remembering its own box. */
  put(host, tile = null) {
    const info = this.info.get(host);
    const { offsetLeft: left, offsetTop: top, offsetWidth: width, offsetHeight: height } = host;
    info.restore ??= { left, top, width, height };
    info.tile = tile;
    place(host, tileBox(host, tile, this.container.clientWidth, this.container.clientHeight));
  }

  /** Full screen: `host` covers the menu bar and the Dock, which come back
   *  while the pointer is at their edge (mac.css). Null ends it. */
  setFull(host) {
    const last = this.full;
    if (last) {
      last.classList.remove("full");
      last.querySelector(".minimize").disabled = false;
      last.querySelector(".zoom").setAttribute("aria-label", "Zoom");
    }
    this.full = host;
    this.container.parentElement.classList.toggle("full-screen-on", !!host);
    if (!host) return;
    host.classList.add("full");
    host.querySelector(".minimize").disabled = true; // as on the Mac
    host.querySelector(".zoom").setAttribute("aria-label", "Exit Full Screen");
    this.put(host, "full");
  }

  /** A double click on the title row. Windows of a fixed size stay as they are. */
  toggleFull(host) {
    if (this.full === host) this.leaveFull();
    else if (host.dataset.minSize) this.tile(host, "full");
  }

  leaveFull() {
    const host = this.full, info = this.info.get(host);
    this.move(host, () => {
      this.setFull(null);
      place(host, info.restore);
      info.tile = info.restore = null;
      this.fit();
    });
  }

  /** Runs `change`, which places `host`, and animates it there. */
  move(host, change) {
    const from = host.getBoundingClientRect(); // as seen, even halfway through a move
    settle(host);
    change();
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    // No fill, as in shrink(): the transform must not stay.
    const to = host.getBoundingClientRect();
    host.animate([
      { transformOrigin: "0 0", transform: `translate(${from.left - to.left}px, ${from.top - to.top}px) scale(${from.width / to.width}, ${from.height / to.height})` },
      { transformOrigin: "0 0", transform: "none" },
    ], { duration: 250, easing: "cubic-bezier(.77, 0, .175, 1)" });
  }

  /** The yellow button: shrinks the window into the Dock. */
  async minimize(host) {
    const info = this.info.get(host);
    if (info.minimizing || info.minimized) return;
    info.minimizing = true;
    info.thumbnail = await thumbnail(host);
    await this.shrink(host, "normal");
    info.minimizing = false;
    info.minimized = true;
    host.dataset.minimized = "";
    if (host.contains(document.activeElement)) document.activeElement.blur();
    this.focusNext();
    this.report();
  }

  async restore(host) {
    const info = this.info.get(host);
    info.minimized = false;
    delete host.dataset.minimized;
    this.raise(host);
    focusWindow(host);
    this.report();
    await this.shrink(host, "reverse");
  }

  /** Animates `host` into (or out of) the Dock. The transform must not stay:
   *  it would misplace the window's fixed text area. */
  shrink(host, direction) {
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return Promise.resolve();
    settle(host);
    const box = host.getBoundingClientRect(), to = this.dockTarget();
    const x = to.x - (box.left + box.width / 2), y = to.y - (box.top + box.height / 2);
    return host.animate([
      { transform: "none", opacity: 1 },
      { transform: `translate(${x}px, ${y}px) scale(${46 / box.width})`, opacity: 0.4 },
    ], { duration: 320, easing: "cubic-bezier(.4, 0, .2, 1)", direction }).finished.catch(() => {});
  }

  /** When the focused window went away, the next one takes over, as on the
   *  Mac, unless the user has moved on to the desktop or the page. */
  focusNext() {
    if (!this.engaged || this.finder || document.activeElement !== document.body) return;
    const next = this.hosts()
      .filter((h) => h.dataset.title && !this.info.get(h)?.minimized && !this.info.get(h)?.hidden)
      .sort((a, b) => b.style.zIndex - a.style.zIndex)[0];
    if (next) focusWindow(next);
  }

  list() {
    const active = document.activeElement;
    return this.hosts()
      .filter((h) => h.style.display !== "none")
      .map((element) => {
        const { id, minimized = false, hidden = false, thumbnail } = this.info.get(element);
        return {
          id, minimized, hidden, thumbnail,
          title: element.dataset.title || "Task Picker",
          titled: !!element.dataset.title,
          focused: element.contains(active),
          z: Number(element.style.zIndex),
          focus: () => {
            this.unhide();
            if (minimized) return this.restore(element);
            this.raise(element);
            focusWindow(element);
          },
        };
      });
  }

  report() {
    for (const host of this.hosts()) {
      const focused = host.contains(document.activeElement);
      if (host.classList.contains("focused") !== focused) host.classList.toggle("focused", focused);
    }
    this.onChange(this.list());
  }
}

const clamp = (n, min, max) => Math.min(Math.max(n, min), max);

const close = (host) => host.dispatchEvent(new Event("gpui-close"));

function place(host, box) {
  for (const [side, value] of Object.entries(box)) host.style[side] = `${Math.round(value)}px`;
}

const minSize = (host) => host.dataset.minSize.split(" ").map((n) => Math.max(Number(n), 160));

/** Whether this point of a window is on its title row, clear of Quarter's own
 *  buttons there: quick presses on the week arrows are not a double click. */
function onTitleBar(host, x, y) {
  const { title } = host.dataset;
  return !!title && y < TITLE_ROW && !(title === "Review Time" && x >= WEEK[0] && x < WEEK[1]);
}

/** The box of a tile on a desktop of this size; no tile is a zoomed window. A
 *  window too large for its tile stays at the tile's outer edges; one of a
 *  fixed size only moves. */
function tileBox(host, tile, width, height) {
  if (tile === "full") return { left: 0, top: 0, width, height };
  if (!tile) return { left: 0, top: 0, width, height: Math.max(TITLE_ROW, height - DOCK) };
  const [x, y, w, h] = TILES[tile];
  const fixed = !host.dataset.minSize;
  const [minWidth, minHeight] = fixed ? [host.offsetWidth, host.offsetHeight] : minSize(host);
  const across = width - GAP, down = height - DOCK; // the Dock keeps its own distance
  const box = {
    left: GAP + x * across, top: GAP + y * down,
    width: fixed ? minWidth : Math.max(w * across - GAP, minWidth),
    height: fixed ? minHeight : Math.max(h * down - GAP, minHeight),
  };
  // Never past the right or bottom edge, where that leaves the top left in view.
  box.left = Math.max(0, Math.min(box.left, width - GAP - box.width));
  box.top = Math.max(0, Math.min(box.top, height - DOCK - box.height));
  return box;
}

/** Ends a window's move, or its way out of the Dock, where it was going. */
function settle(host) {
  for (const animation of host.getAnimations()) animation.cancel();
}

/** Calls `onMove(dx, dy, event)` as the pointer that caused `e` moves, until
 *  it is released. */
function track(e, onMove) {
  const move = (m) => {
    if (m.pointerId === e.pointerId) onMove(m.clientX - e.clientX, m.clientY - e.clientY, m);
  };
  const end = (u) => {
    if (u.pointerId !== e.pointerId) return;
    window.removeEventListener("pointermove", move, true);
    window.removeEventListener("pointerup", end, true);
    window.removeEventListener("pointercancel", end, true);
  };
  window.addEventListener("pointermove", move, true);
  window.addEventListener("pointerup", end, true);
  window.addEventListener("pointercancel", end, true);
}

/** A small picture of a window for the Dock. */
async function thumbnail(host) {
  const canvas = host.querySelector("canvas");
  const scale = Math.min(46 / host.offsetWidth, 40 / host.offsetHeight);
  const small = document.createElement("canvas");
  small.className = "thumb";
  small.width = Math.round(host.offsetWidth * scale * 3);
  small.height = Math.round(host.offsetHeight * scale * 3);
  small.style.width = `${Math.round(host.offsetWidth * scale)}px`;
  const draw = small.getContext("2d");
  draw.fillStyle = matchMedia("(prefers-color-scheme: dark)").matches ? "#1e1e20" : "#fff";
  draw.fillRect(0, 0, small.width, small.height);
  draw.imageSmoothingQuality = "high";
  // The browser drops a canvas's pixels once they are shown, so make Quarter
  // draw a frame (it does when resized) and copy it before that one is.
  const height = host.offsetHeight;
  await new Promise((done) => {
    let first = true; // observing reports the current size once
    const observer = new ResizeObserver(() => {
      if (first) {
        first = false;
        host.style.height = `${height - 1}px`;
        return;
      }
      observer.disconnect();
      try { draw.drawImage(canvas, 0, 0, small.width, small.height); } catch {}
      done();
    });
    observer.observe(canvas);
    setTimeout(done, 200); // a plain window will do
  });
  host.style.height = `${height}px`;
  return small;
}

/** Gives a window keyboard focus: GPUI reads keys from the window's hidden
 *  text area (its IME mirror). */
function focusWindow(host) {
  (host.querySelector("textarea") ?? host.querySelector("canvas"))?.focus({ preventScroll: true });
}
