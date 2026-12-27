// The demo's Mac: the menu bar with its menus, and the Dock. Quarter's own
// windows are framed by demo.mjs; mac.css has the looks.
//
// Nothing here may take keyboard focus on a click: the Task Picker closes
// when its window loses focus, and on the Mac using the menu bar leaves the
// focused window alone. Open menus read keys from the document instead.

const SEP = null;
/** A menu item. One that neither runs anything nor has a submenu is disabled. */
const item = (label, key = "", more = {}) => ({ label, key, disabled: !more.run && !more.menu, ...more });

// Finder is in front while no Quarter window is, as on a Mac whose menu bar
// app has only its picker open. These menus are scenery: every item
// is disabled.
const APPLE = [
  item("About This Mac"), SEP, item("System Settings…"), item("App Store…"), SEP, item("Recent Items", "›"), SEP,
  item("Force Quit…", "⌥⌘⎋"), SEP, item("Sleep"), item("Restart…"), item("Shut Down…"), SEP,
  item("Lock Screen", "⌃⌘Q"), item("Log Out…", "⇧⌘Q"),
];
const FINDER = [
  ["Finder", [item("About Finder"), SEP, item("Settings…", "⌘,"), SEP, item("Empty Trash…", "⇧⌘⌫"), SEP,
    item("Services", "›"), SEP, item("Hide Finder", "⌘H"), item("Hide Others", "⌥⌘H"), item("Show All")]],
  ["File", [item("New Finder Window", "⌘N"), item("New Folder", "⇧⌘N"), item("New Folder with Selection", "⌃⌘N"),
    item("New Smart Folder"), item("New Tab", "⌘T"), item("Open", "⌘O"), item("Open With", "›"), item("Close Window", "⌘W"),
    SEP, item("Get Info", "⌘I"), item("Rename"), SEP, item("Duplicate", "⌘D"), item("Make Alias", "⌃⌘A"),
    item("Quick Look", "⌘Y"), SEP, item("Move to Trash", "⌘⌫"), item("Eject", "⌘E"), SEP, item("Find", "⌘F")]],
  ["Edit", [item("Undo", "⌘Z"), item("Redo", "⇧⌘Z"), SEP, item("Cut", "⌘X"), item("Copy", "⌘C"), item("Paste", "⌘V"),
    item("Select All", "⌘A"), SEP, item("Show Clipboard"), SEP, item("Start Dictation…"), item("Emoji & Symbols")]],
  ["View", [item("as Icons", "⌘1"), item("as List", "⌘2"), item("as Columns", "⌘3"), item("as Gallery", "⌘4"), SEP,
    item("Use Stacks", "⌃⌘0"), item("Sort By", "›"), item("Clean Up"), item("Clean Up By", "›"), SEP,
    item("Show Tab Bar", "⇧⌘T"), item("Show All Tabs", "⇧⌘\\"), SEP, item("Show Sidebar", "⌃⌘S"),
    item("Show Preview", "⇧⌘P"), SEP, item("Show View Options", "⌘J")]],
  ["Go", [item("Back", "⌘["), item("Forward", "⌘]"), item("Enclosing Folder", "⌘↑"), SEP, item("Recents", "⇧⌘F"),
    item("Documents", "⇧⌘O"), item("Desktop", "⇧⌘D"), item("Downloads", "⌥⌘L"), item("Home", "⇧⌘H"),
    item("Computer", "⇧⌘C"), item("AirDrop", "⇧⌘R"), item("Network", "⇧⌘K"), item("iCloud Drive", "⇧⌘I"),
    item("Applications", "⇧⌘A"), item("Utilities", "⇧⌘U"), SEP, item("Recent Folders", "›"), SEP,
    item("Go to Folder…", "⇧⌘G"), item("Connect to Server…", "⌘K")]],
  ["Window", [item("Minimize", "⌘M"), item("Zoom"), item("Fill", "⌃⌘F"), item("Center", "⌃⌘C"), SEP,
    item("Move & Resize", "›"), item("Full Screen Tile", "›"), SEP, item("Cycle Through Windows", "⌘`"), SEP,
    item("Bring All to Front")]],
  ["Help", [item("Send Finder Feedback"), SEP, item("macOS Help", "⌘?")]],
];

const ICON = "media/icon.webp";

/** How long a press on the Dock icon takes to open its menu, in ms. */
const HOLD = 500;

/** Shapes `el` as a Dock bubble that points down at `x` (from its left edge):
 *  one outline for the box and the pointer, so neither the glass nor its edge
 *  has a seam. mac.css turns it over for a menu below its button. Traced from macOS 27.2; `size` 1 is the menu's pointer. */
export function bubble(el, x, radius, size = 1) {
  const w = el.offsetWidth, h = el.offsetHeight, r = radius;
  const right = (dx, dy) => `${Math.min(x + dx * size, w - r)} ${h + dy * size}`;
  const left = (dx, dy) => `${Math.max(x - dx * size, r)} ${h + dy * size}`;
  const path = `M${r} 0H${w - r}A${r} ${r} 0 0 1 ${w} ${r}V${h - r}A${r} ${r} 0 0 1 ${w - r} ${h}`
    + `L${right(16, 0)}C${right(11, 0)} ${right(9.6, 1)} ${right(8, 3)}L${right(4.2, 7.8)}C${right(2.6, 10)} ${right(1.6, 10.3)} ${right(0, 10.3)}`
    + `C${left(1.6, 10.3)} ${left(2.6, 10)} ${left(4.2, 7.8)}L${left(8, 3)}C${left(9.6, 1)} ${left(11, 0)} ${left(16, 0)}`
    + `L${r} ${h}A${r} ${r} 0 0 1 0 ${h - r}V${r}A${r} ${r} 0 0 1 ${r} 0Z`;
  const glass = document.createElement("div");
  glass.className = "bubble-glass";
  glass.style.clipPath = `path("${path}")`;
  // The rim is inside the edge: both are strokes, the rim's clipped to the shape.
  glass.innerHTML = `<svg><path class="rim" d="${path}"/></svg>`;
  const edge = document.createElement("div");
  edge.className = "bubble-edge";
  edge.innerHTML = `<svg><path d="${path}"/></svg>`;
  el.querySelectorAll(":scope > .bubble-glass, :scope > .bubble-edge").forEach((old) => old.remove());
  el.append(glass, edge);
}

/**
 * Draws the menu bar and the Dock in `screen` (the .screen element).
 * `send(command)` passes a menu command to Quarter; `closeAll()` closes its
 * windows (for Quit), `hide()` hides them and `showAll()` brings them all back.
 * Until `starting()`, Quarter isn't running: its icons
 * start it, through `send`.
 */
export class Mac {
  constructor(screen, { send, closeAll, hide, showAll }) {
    this.screen = screen;
    this.bar = screen.querySelector(".menubar");
    this.apps = this.bar.querySelector(".apps");
    this.menu = screen.querySelector(".mac-menu");
    this.dock = screen.querySelector(".dock");
    this.sub = document.createElement("div"); // the open menu's submenu
    this.sub.className = "mac-menu";
    this.sub.setAttribute("role", "menu");
    this.sub.hidden = true;
    // The Dock's labels are outside it: glass inside glass can't blur what is behind both.
    this.label = document.createElement("div");
    this.label.className = "dock-label";
    this.label.setAttribute("aria-hidden", "true");
    this.menu.after(this.sub, this.label);
    this.tray = screen.querySelector("#tray");
    this.send = send;
    this.closeAll = closeAll;
    this.hideWindows = hide;
    this.showAll = showAll;
    this.windows = [];
    this.info = "";
    this.quit = false;
    this.ready = false;
    this.launched = false;
    this.tray.disabled = false;
    this.open = null; // the menu bar button whose menu is open

    this.items = new Map([[this.tray, () => this.quarterMenu()]]);
    this.front = "";
    this.setFront("Finder");
    this.drawDock();

    for (const el of [this.bar, this.menu, this.sub, this.dock]) {
      el.addEventListener("mousedown", (e) => e.preventDefault()); // keep Quarter's focus
    }
    this.bindMenus();
    screen.querySelector("#desktop").addEventListener("pointerdown", (e) => {
      if (e.target.id === "desktop") this.setFront("Finder"); // a click on the desktop
    });
    this.tick();
  }

  /** Quarter is being downloaded: its Dock icon bounces until it opens. */
  starting() {
    this.launched = true;
    this.closeMenu(true);
    this.tray.disabled = true;
    this.drawDock();
  }

  // ---- What Quarter reports -------------------------------------------------

  /** The menu bar item's title and status line (both "" when idle). */
  setTray(title, info) {
    this.screen.querySelector("#tray-title").textContent = title;
    if (this.info === info) return;
    this.info = info;
    if (this.open === this.tray) this.drawMenu();
  }

  setWindows(windows) {
    const titled = windows.filter((w) => w.titled);
    this.visible = windows.some((w) => !w.hidden && !w.minimized); // also the Task Picker
    if (windows.length) {
      this.ready = true;
      this.tray.disabled = false;
      this.quit = false;
    }
    if (titled.some((w) => w.focused)) this.setFront("Quarter");
    else if (!titled.length) this.setFront("Finder");
    const key = (list) => JSON.stringify(list.map((w) => [w.id, w.title, w.minimized]));
    const changed = key(titled) !== key(this.windows);
    this.windows = titled;
    if (changed || !this.dockReady) this.drawDock();
  }

  // ---- Menu bar -------------------------------------------------------------

  setFront(app) {
    if (this.front === app) return;
    this.front = app;
    if (this.open && this.open !== this.tray) this.closeMenu();
    for (const b of this.apps.querySelectorAll("button")) this.items.delete(b);
    const button = (label, items, cls = "") => {
      const b = document.createElement("button");
      b.type = "button";
      b.tabIndex = -1;
      b.className = cls;
      b.innerHTML = label;
      b.setAttribute("aria-haspopup", "menu");
      b.setAttribute("aria-expanded", "false");
      this.items.set(b, () => items);
      return b;
    };
    const apple = button('<svg width="14" height="17" viewBox="0 0 24 24" preserveAspectRatio="xMidYMid slice"><use href="#apple"/></svg>', APPLE);
    apple.setAttribute("aria-label", "Apple");
    if (app === "Finder") {
      this.apps.replaceChildren(apple, ...FINDER.map(([name, items], i) => button(name, items, i ? "" : "bold")));
    } else {
      // Quarter is a menu bar app: it has a name here but no menus of its own.
      const name = document.createElement("span");
      name.className = "app bold";
      name.textContent = app;
      this.apps.replaceChildren(apple, name);
    }
  }

  tick() {
    const clock = this.bar.querySelector("time");
    const draw = () => {
      const now = new Date();
      const part = (options) => now.toLocaleString("en-US", options);
      const time = now.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
      clock.textContent = `${part({ weekday: "short" })} ${part({ month: "short", day: "numeric" })}  ${time}`;
      clock.dateTime = now.toISOString();
      setTimeout(draw, 60_000 - (now.getTime() % 60_000) + 20); // on the minute
    };
    draw();
  }

  // ---- Menus ----------------------------------------------------------------

  /** Quarter's menu, item for item as in crates/platform/src/macos.rs. */
  quarterMenu() {
    return [
      item(this.info || "Not tracking"), item("Open Current Task"), SEP,
      item("Open Task Picker…", "⇧⌘Space", { run: () => this.send("palette") }),
      item("Stop Timer", "", { disabled: !this.info, run: () => this.send("stop") }),
      item("Review Time…", "", { run: () => this.send("history") }),
      item("New Task from Email…", "", { run: () => this.send("email") }),
      item("Settings…", "", { run: () => this.send("settings") }), SEP,
      item("Check for Updates…"), // the web build has nothing to update
      item("Quit Quarter", "", { disabled: !this.ready, run: () => this.quitQuarter() }),
    ];
  }

  drawMenu() {
    this.closeSub();
    this.fill(this.menu, this.items.get(this.open)());
  }

  fill(menu, list) {
    menu.replaceChildren(...list.map((it) => {
      if (it === SEP) return document.createElement("hr");
      const row = document.createElement("div");
      row.setAttribute("role", "menuitem");
      if (it.disabled) row.setAttribute("aria-disabled", "true");
      if (it.menu) row.setAttribute("aria-haspopup", "menu");
      const label = document.createElement("span");
      label.textContent = it.label;
      row.append(label);
      if (it.key) {
        const key = document.createElement("span");
        key.className = "key";
        if (it.key === "›") { // has a submenu
          key.className = "key sub";
          key.innerHTML = '<svg width="6" height="10" viewBox="0 0 6 10" aria-hidden="true"><path d="M1 1l4 4-4 4"/></svg>';
        } else {
          const [, keys, word] = it.key.match(/^(.*?)([A-Za-z]{2,})?$/); // "⇧⌘", "Space"
          key.textContent = keys;
          if (word) key.append(Object.assign(document.createElement("span"), { className: "word", textContent: word }));
        }
        row.append(key);
      }
      row.item = it;
      return row;
    }));
  }

  openMenu(button) {
    clearTimeout(this.closing);
    this.hideLabel();
    if (this.open) this.open.setAttribute("aria-expanded", "false");
    this.open = button;
    button.setAttribute("aria-expanded", "true");
    this.menu.classList.remove("closing");
    this.menu.setAttribute("aria-label", button.getAttribute("aria-label") || button.textContent);
    this.menu.style.minWidth = button === this.tray ? "259px" : "";
    const docked = button === this.app;
    this.menu.classList.toggle("bubble", docked);
    this.drawMenu();
    this.menu.hidden = false;
    const box = this.screen.getBoundingClientRect();
    this.menu.style.bottom = "auto";
    if (docked) {
      const icon = button.getBoundingClientRect();
      const x = 27.5; // the pointer, from the menu's left
      this.menu.style.top = "auto";
      this.menu.style.bottom = `${box.bottom - this.dock.getBoundingClientRect().top + 24}px`;
      this.menu.style.left = `${icon.left + icon.width / 2 - box.left - x}px`;
      return bubble(this.menu, x, 13);
    }
    const left = button.getBoundingClientRect().left - box.left - 4; // the highlight's edge (mac.css)
    this.menu.style.top = "32px";
    this.menu.style.left = `${Math.max(5, Math.min(left, box.width - this.menu.offsetWidth - 6))}px`;
  }

  closeMenu(now = false) {
    if (!this.open) return;
    this.open.setAttribute("aria-expanded", "false");
    this.open = null;
    this.closeSub();
    const hide = () => { this.menu.hidden = true; };
    if (now) return hide();
    this.menu.classList.add("closing");
    this.closing = setTimeout(hide, 150);
  }

  highlight(row, menu = row?.parentElement ?? this.menu) {
    menu.querySelector(".active")?.classList.remove("active");
    if (row && !row.item.disabled) row.classList.add("active");
    if (menu !== this.menu) return;
    if (row?.item.menu) this.openSub(row); else this.closeSub();
  }

  /** Opens the submenu of `row` beside it, on the left if the right has no room. */
  openSub(row) {
    if (this.subOf === row) return;
    this.subOf = row;
    this.fill(this.sub, row.item.menu);
    this.sub.hidden = false;
    const box = this.screen.getBoundingClientRect(), menu = this.menu.getBoundingClientRect();
    const right = menu.right - box.left - 5; // overlaps the menu's padding
    const left = right + this.sub.offsetWidth + 6 <= box.width ? right : menu.left - box.left + 5 - this.sub.offsetWidth;
    this.sub.style.left = `${left}px`;
    this.sub.style.top = `${row.getBoundingClientRect().top - box.top - 5}px`; // first rows level
    this.sub.setAttribute("aria-label", row.item.label);
  }

  closeSub() {
    this.subOf = null;
    this.sub.hidden = true;
  }

  /** Blinks the chosen item, then closes the menu and runs it, as macOS does. */
  choose(row) {
    if (!row || row.item.disabled || this.choosing) return;
    if (row.item.menu) return this.highlight(row);
    this.choosing = true;
    row.classList.add("blink");
    setTimeout(() => row.classList.remove("blink"), 60);
    setTimeout(() => {
      this.choosing = false;
      this.closeMenu();
      row.item.run?.();
    }, 120);
  }

  bindMenus() {
    const buttonAt = (e) => [...this.items.keys()].find((b) => b.contains(e.target));
    const rowAt = (e) => e.target.closest?.('.mac-menu [role="menuitem"]');
    this.bar.addEventListener("pointerdown", (e) => {
      const button = buttonAt(e);
      if (!button || button.disabled || e.button !== 0) return;
      if (e.target.hasPointerCapture?.(e.pointerId)) e.target.releasePointerCapture(e.pointerId);
      if (this.open === button) this.closeMenu(); else this.openMenu(button);
    });
    // Enter or Space on a focused button (a mouse click has a detail).
    this.bar.addEventListener("click", (e) => {
      const button = buttonAt(e);
      if (button && e.detail === 0) this.openMenu(button);
    });
    // With one menu open, moving along the menu bar opens the others.
    this.bar.addEventListener("pointerover", (e) => {
      const button = buttonAt(e);
      if (this.open && button && button !== this.open && !button.disabled) this.openMenu(button);
    });
    for (const menu of [this.menu, this.sub]) {
      menu.addEventListener("pointermove", (e) => { if (!this.choosing) this.highlight(rowAt(e), menu); });
      // Its row stays lit while the pointer is in the submenu.
      menu.addEventListener("pointerleave", () => {
        if (!this.choosing && !(menu === this.menu && this.subOf)) this.highlight(null, menu);
      });
    }
    // Click to open then click an item, or press, drag and release on one.
    document.addEventListener("pointerup", (e) => {
      if (this.open && rowAt(e)) this.choose(rowAt(e));
    });
    document.addEventListener("pointerdown", (e) => {
      if (this.open && ![this.bar, this.menu, this.sub].some((el) => el.contains(e.target))
        && !(this.open === this.app && this.app.contains(e.target))) this.closeMenu(); // the icon closes its own
    }, true);
    window.addEventListener("blur", () => this.closeMenu());
    // Capture phase, so an open menu gets the keys before Quarter does.
    document.addEventListener("keydown", (e) => {
      if (!this.open) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      const inSub = this.subOf && this.sub.querySelector(".active");
      const rows = [...(inSub ? this.sub : this.menu).querySelectorAll('[role="menuitem"]:not([aria-disabled])')];
      const at = rows.findIndex((r) => r.classList.contains("active"));
      const step = (d) => this.highlight(rows[at < 0 ? (d > 0 ? 0 : rows.length - 1) : (at + d + rows.length) % rows.length]);
      const bar = [...this.apps.querySelectorAll("button"), this.tray].filter((b) => b.offsetParent);
      const enter = () => this.highlight(this.sub.querySelector('[role="menuitem"]'));
      const across = (d) => this.open !== this.app && this.openMenu(bar[(bar.indexOf(this.open) + d + bar.length) % bar.length]);
      if (e.key === "Escape") this.closeMenu();
      else if (e.key === "ArrowDown") step(1);
      else if (e.key === "ArrowUp") step(-1);
      else if (e.key === "ArrowLeft" && inSub) this.highlight(null, this.sub);
      else if (this.subOf && !inSub && ["ArrowRight", "Enter", " "].includes(e.key)) enter();
      else if (e.key === "ArrowRight") across(1);
      else if (e.key === "ArrowLeft") across(-1);
      else if (e.key === "Enter" || e.key === " ") this.choose(rows[at]);
    }, true);
  }

  // ---- Dock -----------------------------------------------------------------

  /** Quit closes the windows and removes the menu bar item. The WebAssembly
   *  program keeps running, so the Dock icon can open Quarter again. */
  quitQuarter() {
    this.quit = true;
    this.closeAll();
    this.setFront("Finder");
    this.drawDock();
  }

  /** The menu of Quarter's Dock icon. Its options are scenery, so disabled. */
  dockMenu() {
    const options = item("Options", "›", {
      menu: [item("Keep in Dock"), item("Open at Login"), item("Show in Finder")],
    });
    if (!this.ready || this.quit) return [options, SEP, item("Open", "", { run: () => this.activate() })];
    const none = !this.windows.length;
    return [
      options, SEP,
      item("Show All Windows", "", { disabled: none, run: () => this.showAll() }),
      item("Hide", "", { disabled: !this.visible, run: () => { this.hideWindows(); this.setFront("Finder"); } }),
      item("Quit", "", { run: () => this.quitQuarter() }),
    ];
  }

  /** Opens the Dock icon's menu on a right click, or when the icon is held. */
  bindIcon(icon) {
    const stop = () => clearTimeout(this.holding);
    icon.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      stop();
      this.held = e.button === 0; // Control-click, which may also click
      if (this.open !== icon) this.openMenu(icon);
    });
    icon.addEventListener("pointerdown", (e) => {
      stop();
      this.held = false;
      if (this.open === icon) {
        this.held = true;
        return this.closeMenu();
      }
      if (e.button !== 0 || e.ctrlKey) return;
      // So a touch can also slide to an item and choose it by letting go.
      if (e.target.hasPointerCapture?.(e.pointerId)) e.target.releasePointerCapture(e.pointerId);
      this.holding = setTimeout(() => {
        this.held = true; // letting go is not a click
        this.openMenu(icon);
      }, HOLD);
    });
    for (const type of ["pointerup", "pointerleave", "pointercancel"]) icon.addEventListener(type, stop);
    icon.addEventListener("click", (e) => {
      const held = this.held && e.detail > 0; // not for keyboard clicks
      this.held = false;
      if (!held) this.activate();
    });
  }

  showLabel(button) {
    if (this.open === button) return;
    this.label.textContent = button.getAttribute("aria-label");
    const box = this.screen.getBoundingClientRect(), at = button.getBoundingClientRect();
    this.label.style.bottom = `${box.bottom - this.dock.getBoundingClientRect().top + 13}px`;
    this.label.style.left = `${at.left + at.width / 2 - box.left - this.label.offsetWidth / 2}px`;
    bubble(this.label, this.label.offsetWidth / 2, 12, .76);
    this.label.classList.add("shown");
  }

  hideLabel() {
    this.label.classList.remove("shown");
  }

  /** The Dock icon: brings a window forward, else opens Review Time. */
  activate() {
    this.quit = false;
    const shown = this.windows.filter((w) => !w.minimized);
    const top = shown.sort((a, b) => b.z - a.z)[0] ?? this.windows[0];
    if (top) top.focus(); else this.send("history");
    this.drawDock();
  }

  drawDock() {
    this.dockReady = this.ready;
    this.tray.hidden = this.quit;
    const make = (label, body, click) => {
      const b = document.createElement("button");
      b.type = "button";
      b.setAttribute("aria-label", label);
      b.append(body);
      b.addEventListener("pointerenter", () => this.showLabel(b));
      b.addEventListener("pointerleave", () => this.hideLabel());
      b.addEventListener("focus", () => { if (b.matches(":focus-visible")) this.showLabel(b); });
      b.addEventListener("blur", () => this.hideLabel());
      if (click) b.addEventListener("click", click);
      return b;
    };
    const image = (cls = "") => Object.assign(new Image(), { src: ICON, alt: "", className: cls, draggable: false });
    const tile = document.createElement("span");
    tile.className = this.launched && !this.ready ? "tile bounce" : "tile";
    tile.append(image());
    const app = make("Quarter", tile);
    this.bindIcon(app);
    app.setAttribute("aria-haspopup", "menu");
    app.setAttribute("aria-expanded", "false");
    clearTimeout(this.holding);
    this.hideLabel();
    if (this.open && this.open === this.app) this.closeMenu(true);
    this.items.delete(this.app);
    this.items.set(app, () => this.dockMenu());
    this.app = app;
    app.disabled = this.launched && !this.ready;
    app.classList.toggle("running", this.ready && !this.quit);
    const divider = document.createElement("span");
    divider.className = "divider";
    this.dock.replaceChildren(app, divider, ...this.windows.filter((w) => w.minimized).map((w) => {
      const b = make(w.title, w.thumbnail, () => w.focus());
      b.append(image("badge"));
      return b;
    }));
  }

  /** Where the next minimized window lands, in client coordinates. */
  dockTarget() {
    const r = this.dock.getBoundingClientRect();
    return { x: r.right, y: r.top + r.height / 2 };
  }
}
