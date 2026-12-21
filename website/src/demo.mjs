// Starts Quarter, built for the web (GPUI's browser platform, see
// vendor/gpui_platform_web), in the website's demo. Each Quarter window is an
// element with its own canvas inside the desktop element; this module gives
// them window controls, centers new ones and lets the user move and stack
// them.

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
 * ({ title, element, focused, focus() }) whenever they change; `onTray(title,
 * detail)` gets what the menu bar would show (both "" when idle). Resolves
 * once Quarter is running. A page runs Quarter once. Quarter saves its data
 * in this browser; `reset()` forgets it, then reload to start over.
 */
export async function boot({ container, onWindows = () => {}, onTray = () => {} }) {
  container.dataset.gpuiWindows = "";
  window.quarterTray = (title, detail) => onTray(title, detail);
  const frames = new Frames(container, onWindows);
  // The glue runs Quarter's main as soon as the module is instantiated.
  const app = await import("./app/quarter.js");
  await app.default({ module_or_path: new URL("./app/quarter_bg.wasm", import.meta.url) });
  return {
    /** A menu command for Quarter (see crates/desktop/src/demo.rs). */
    send: (command) => app.quarterCommand(command),
    /** Forgets the saved demo and API key (see crates/platform/src/web_store.js). */
    reset: () => app.quarterReset(),
    windows: () => frames.list(),
  };
}

/** Quarter's windows draw their own title row, as under the Mac's transparent
 *  title bar: 40px tall, its left 84px kept free for the window controls. */
const TITLE_ROW = 40;
const CONTROLS = 84;
/** How far the pointer moves on the title row before it drags the window;
 *  a shorter press is a click for Quarter (its week arrows live there). */
const DRAG_SLOP = 4;

/** Window frames: GPUI owns each window element (it adds it, sizes it and
 *  removes it when the window closes); this adds the window controls, the
 *  title-row drag and placement. */
class Frames {
  constructor(container, onChange) {
    this.container = container;
    this.onChange = onChange;
    this.top = 1;
    this.known = new WeakSet();
    // Only the container's children: the controls this adds inside windows
    // must not trigger it again.
    this.observer = new MutationObserver(() => this.sync());
    this.observer.observe(container, { childList: true });
    this.titles = new MutationObserver(() => this.sync());
    for (const type of ["focusin", "focusout"]) {
      // After the focus change settles, so document.activeElement is final.
      document.addEventListener(type, () => setTimeout(() => this.report()));
    }
  }

  hosts() {
    return [...this.container.querySelectorAll(":scope > [data-gpui-window]")];
  }

  sync() {
    for (const host of this.hosts()) {
      if (!this.known.has(host)) this.adopt(host);
      host.classList.toggle("titled", !!host.dataset.title);
    }
    this.report();
  }

  adopt(host) {
    this.known.add(host);
    this.titles.observe(host, { attributes: true, attributeFilter: ["data-title", "style"] });
    host.classList.add("frame");
    // Titled windows get the Mac's window controls; the Task Picker has none
    // (it closes when it loses focus).
    const controls = document.createElement("div");
    controls.className = "frame-controls";
    controls.innerHTML = '<button type="button" class="close" aria-label="Close"></button>' +
      '<span aria-hidden="true"></span><span aria-hidden="true"></span>';
    controls.querySelector(".close").addEventListener("click", () => {
      host.dispatchEvent(new Event("gpui-close"));
    });
    controls.addEventListener("pointerdown", (e) => {
      if (e.target.closest("button")) return;
      e.preventDefault();
      this.drag(host, e, 0);
    });
    host.append(controls);
    // Capture phase: runs before Quarter's canvas sees the event.
    host.addEventListener("pointerdown", (e) => {
      this.raise(host);
      if (host.dataset.title && e.target.tagName === "CANVAS" && e.button === 0 && e.offsetY < TITLE_ROW) {
        this.drag(host, e, DRAG_SLOP);
      }
    }, true);
    host.addEventListener("focusin", () => this.raise(host));
    this.raise(host);
    this.center(host);
  }

  raise(host) {
    if (host.style.zIndex !== String(this.top)) host.style.zIndex = String(++this.top);
  }

  /** Centers a new window, a little above the middle where the eye expects a
   *  launcher. GPUI placed it for the whole browser window, not this desktop. */
  center(host) {
    const { clientWidth: cw, clientHeight: ch } = this.container;
    host.style.left = `${Math.max(0, Math.round((cw - host.offsetWidth) / 2))}px`;
    host.style.top = `${Math.max(0, Math.round((ch - host.offsetHeight) * 0.4))}px`;
  }

  /** Moves `host` with the pointer once it has moved `slop` pixels. Until
   *  then Quarter gets the events as usual; after, they are the drag's. */
  drag(host, e, slop) {
    const id = e.pointerId;
    const start = { x: e.clientX, y: e.clientY, left: host.offsetLeft, top: host.offsetTop };
    const { clientWidth: cw, clientHeight: ch } = this.container;
    let dragging = slop === 0;
    if (dragging) focusWindow(host);
    const move = (m) => {
      if (m.pointerId !== id) return;
      const dx = m.clientX - start.x, dy = m.clientY - start.y;
      if (!dragging && Math.hypot(dx, dy) < slop) return;
      dragging = true;
      m.stopPropagation();
      host.style.left = `${Math.min(Math.max(start.left + dx, CONTROLS - host.offsetWidth), cw - CONTROLS)}px`;
      host.style.top = `${Math.min(Math.max(start.top + dy, 0), ch - TITLE_ROW)}px`;
    };
    const end = (u) => {
      if (u.pointerId !== id) return;
      window.removeEventListener("pointermove", move, true);
      window.removeEventListener("pointerup", end, true);
      window.removeEventListener("pointercancel", end, true);
    };
    window.addEventListener("pointermove", move, true);
    window.addEventListener("pointerup", end, true);
    window.addEventListener("pointercancel", end, true);
  }

  list() {
    const active = document.activeElement;
    return this.hosts()
      .filter((h) => h.style.display !== "none")
      .map((element) => ({
        title: element.dataset.title || "Task Picker",
        element,
        focused: element.contains(active),
        focus: () => { this.raise(element); focusWindow(element); },
      }));
  }

  report() {
    for (const host of this.hosts()) {
      const focused = host.contains(document.activeElement);
      if (host.classList.contains("focused") !== focused) host.classList.toggle("focused", focused);
    }
    this.onChange(this.list());
  }
}

/** Gives a window keyboard focus: GPUI reads keys from the window's hidden
 *  text area (its IME mirror). */
function focusWindow(host) {
  (host.querySelector("textarea") ?? host.querySelector("canvas"))?.focus({ preventScroll: true });
}
