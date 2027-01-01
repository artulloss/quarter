// The menu of a window's green button: where to tile the window, and full
// screen. It opens when the pointer rests on the button or holds it down.
// demo.mjs moves the windows; mac.css has the looks.
//
// Like the other menus (mac.mjs) it leaves keyboard focus alone and reads
// keys from the document.
import { bubble } from "./mac.mjs";

/** How long the pointer rests on the button, or holds it, before the menu
 *  opens, and how long it may be off both before it closes, in ms. */
const REST = 600;
const HOLD = 400;
const LEAVE = 300;

const rect = (x, y, w, h, faint) => `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="1"${faint ? ' opacity=".35"' : ""}/>`;
const icon = (cells, faint) => `<svg width="25" height="20" viewBox="0 0 25 20" aria-hidden="true">`
  + `<rect x="1" y="1" width="23" height="18" rx="3" fill="none" stroke="currentColor" stroke-width="2"${faint ? ' opacity=".5"' : ""}/>${cells}</svg>`;
const tile = (id, label, cells, faint) =>
  `<div role="menuitem" class="tile-to" data-tile="${id}" aria-label="${label}" title="${label}">${icon(cells, faint)}</div>`;

const MENU = `
  <h6>Move &amp; Resize</h6>
  <div class="tiles">
    ${tile("left", "Left", rect(3.5, 3.5, 8.5, 13))}
    ${tile("right", "Right", rect(13, 3.5, 8.5, 13))}
    ${tile("top", "Top", rect(3.5, 3.5, 18, 6.5))}
    ${tile("bottom", "Bottom", rect(3.5, 10, 18, 6.5))}
  </div>
  <hr>
  <h6>Fill &amp; Arrange</h6>
  <div class="tiles">
    ${tile("fill", "Fill", rect(3.5, 3.5, 18, 13))}
    ${tile("halves", "Left &amp; Right", rect(3.5, 3.5, 8.25, 13) + rect(13.25, 3.5, 8.25, 13, true), true)}
    ${tile("thirds", "Left &amp; Quarters", rect(3.5, 3.5, 8.25, 13) + rect(13.25, 3.5, 8.25, 5.75, true) + rect(13.25, 10.75, 8.25, 5.75, true), true)}
    ${tile("quarters", "Quarters", rect(3.5, 3.5, 8.25, 5.75) + rect(13.25, 3.5, 8.25, 5.75) + rect(3.5, 10.75, 8.25, 5.75) + rect(13.25, 10.75, 8.25, 5.75))}
  </div>
  <hr>
  <div role="menuitem" class="full-screen" aria-haspopup="menu">
    <svg width="13" height="11" viewBox="0 0 13 11" fill="none" stroke="currentColor" stroke-width="1.2" aria-hidden="true"><rect x=".6" y=".6" width="11.8" height="9.8" rx="1.8"/><path d="M6.5 .6v9.8"/></svg>
    <span>Full Screen</span>
    <span class="key sub"><svg width="6" height="10" viewBox="0 0 6 10" aria-hidden="true"><path d="M1 1l4 4-4 4"/></svg></span>
  </div>`;

// Sharing a full screen takes a second app, so those are scenery.
const SUB = `
  <div role="menuitem" data-tile="full"><span>Entire Screen</span></div>
  <div role="menuitem" aria-disabled="true"><span>Left of Screen</span></div>
  <div role="menuitem" aria-disabled="true"><span>Right of Screen</span></div>`;

export class TileMenu {
  /** Draws in `screen` (the .screen element). */
  constructor(screen) {
    this.screen = screen;
    this.button = null; // the green button whose menu is open
    const make = (cls, label, html) => {
      const el = document.createElement("div");
      el.className = `mac-menu ${cls}`;
      el.hidden = true;
      el.innerHTML = html;
      el.setAttribute("role", "menu");
      el.setAttribute("aria-label", label);
      el.addEventListener("mousedown", (e) => e.preventDefault()); // keep the window's focus
      // An open submenu stays until the pointer is on another item: on its way
      // there it crosses the padding of both menus.
      el.addEventListener("pointermove", (e) =>
        this.highlight(e.target.closest('[role="menuitem"]') ?? (this.sub.hidden ? null : this.full)));
      el.addEventListener("pointerenter", () => clearTimeout(this.leaving));
      el.addEventListener("pointerleave", (e) => this.leave(e));
      screen.append(el);
      return el;
    };
    this.menu = make("bubble tile-menu", "Window", MENU);
    this.sub = make("tile-sub", "Full Screen", SUB);
    this.full = this.menu.querySelector(".full-screen");

    const inside = (e) => [this.menu, this.sub, this.button].some((el) => el.contains(e.target));
    document.addEventListener("pointerdown", (e) => { if (this.button && !inside(e)) this.close(); }, true);
    // Click an item, or hold the button, slide to one and let go.
    document.addEventListener("pointerup", (e) => {
      const row = this.button && e.button === 0 && e.target.closest?.('[role="menuitem"]');
      if (row && inside(e)) this.choose(row);
    });
    window.addEventListener("blur", () => this.close());
    // Capture phase, so the menu gets its keys before Quarter does.
    document.addEventListener("keydown", (e) => {
      if (!this.button || !this.key(e.key)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
    }, true);
  }

  /** Gives a green button its click and its menu. `available()` says whether
   *  it has the menu now; `choose(tile)` gets what was chosen from it. */
  bind(button, { click, available, choose }) {
    let resting, holding, held = false;
    const stop = () => { clearTimeout(resting); clearTimeout(holding); };
    const open = () => {
      // Another menu that is open keeps the pointer to itself.
      if (!button.isConnected || button.disabled || !available()
        || this.screen.querySelector('[aria-haspopup="menu"][aria-expanded="true"]')) return;
      this.open(button, choose);
    };
    button.setAttribute("aria-haspopup", "menu");
    button.setAttribute("aria-expanded", "false");
    button.addEventListener("pointerenter", (e) => {
      if (this.button === button) clearTimeout(this.leaving);
      else if (e.pointerType === "mouse" && !e.buttons) resting = setTimeout(open, REST);
    });
    button.addEventListener("pointerleave", (e) => {
      stop();
      if (this.button === button) this.leave(e);
    });
    button.addEventListener("pointerdown", (e) => {
      stop();
      held = false;
      if (e.button !== 0) return;
      // So a touch can also slide to an item and choose it by letting go.
      if (button.hasPointerCapture(e.pointerId)) button.releasePointerCapture(e.pointerId);
      holding = setTimeout(() => {
        if (!available()) return;
        held = true; // letting go is not a click
        open();
      }, HOLD);
    });
    for (const type of ["pointerup", "pointercancel"]) button.addEventListener(type, stop);
    button.addEventListener("contextmenu", (e) => e.preventDefault()); // a held touch
    button.addEventListener("click", (e) => {
      const skip = held && e.detail > 0; // not for keyboard clicks
      held = false;
      if (skip) return;
      this.close();
      click();
    });
    button.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowDown" || this.button) return;
      e.preventDefault();
      open();
      if (this.button) this.highlight(this.menu.querySelector('[role="menuitem"]'));
    });
  }

  open(button, choose) {
    if (this.button === button) return;
    this.close();
    this.button = button;
    this.chosen = choose;
    button.setAttribute("aria-expanded", "true");
    this.menu.hidden = false;
    const box = this.screen.getBoundingClientRect(), at = button.getBoundingClientRect();
    const x = at.left + at.width / 2 - box.left, y = at.top + at.height / 2 - box.top;
    const { offsetWidth: width, offsetHeight: height } = this.menu;
    const left = Math.max(6, Math.min(x - 27.5, box.width - width - 6));
    const below = y + 19.5 + height + 6 <= box.height;
    this.menu.classList.toggle("below", below);
    this.menu.style.left = `${left}px`;
    this.menu.style.top = `${below ? y + 19.5 : y - 19.5 - height}px`;
    bubble(this.menu, x - left, 13);
  }

  close() {
    clearTimeout(this.leaving);
    if (!this.button) return;
    this.button.setAttribute("aria-expanded", "false");
    this.button = null;
    this.highlight(null);
    this.menu.hidden = true;
  }

  /** The mouse left the button or a menu: closes unless it reaches another of
   *  them soon. A touch leaves whenever it lifts. */
  leave(e) {
    if (e.pointerType !== "mouse") return;
    clearTimeout(this.leaving);
    this.leaving = setTimeout(() => this.close(), LEAVE);
  }

  highlight(row) {
    const inSub = this.sub.contains(row);
    for (const el of [this.menu, this.sub]) el.querySelector(".active")?.classList.remove("active");
    if (row && !row.hasAttribute("aria-disabled")) row.classList.add("active");
    if (inSub) this.full.classList.add("active"); // its row stays lit
    this.sub.hidden = !inSub && row !== this.full;
    if (row === this.full) this.placeSub();
  }

  /** Beside the Full Screen row, on the left if the right has no room. */
  placeSub() {
    const box = this.screen.getBoundingClientRect(), menu = this.menu.getBoundingClientRect();
    const right = menu.right - box.left - 5;
    const fits = right + this.sub.offsetWidth + 6 <= box.width;
    const top = this.full.getBoundingClientRect().top - box.top - 5;
    this.sub.style.left = `${fits ? right : menu.left - box.left + 5 - this.sub.offsetWidth}px`;
    this.sub.style.top = `${Math.min(top, box.height - this.sub.offsetHeight - 6)}px`;
  }

  choose(row) {
    if (row.hasAttribute("aria-disabled")) return;
    if (row === this.full) return this.highlight(row);
    const { chosen } = this;
    this.close();
    chosen(row.dataset.tile);
  }

  /** Handles a key while the menu is open; false leaves it to the window. */
  key(key) {
    const rows = [...this.menu.querySelectorAll('[role="menuitem"]')]; // two rows of four, then Full Screen
    const entire = this.sub.querySelector(".active");
    const at = rows.findIndex((r) => r.classList.contains("active"));
    const last = rows.length - 1;
    if (key === "Escape") this.close();
    else if (key === "Enter" || key === " ") {
      if (at < 0) return false;
      if (!entire && at === last) this.highlight(this.sub.querySelector('[role="menuitem"]'));
      else this.choose(entire ?? rows[at]);
    } else if (!key.startsWith("Arrow")) return false;
    else if (entire) { if (key === "ArrowLeft") this.highlight(this.full); }
    else if (at < 0) this.highlight(rows[key === "ArrowUp" ? last : 0]);
    else if (key === "ArrowDown") this.highlight(rows[Math.min(at + 4, last)]);
    else if (key === "ArrowUp") this.highlight(rows[at === last ? 4 : at < 4 ? at : at - 4]);
    else if (key === "ArrowRight") this.highlight(at === last ? this.sub.querySelector('[role="menuitem"]') : rows[at + 1]);
    else if (key === "ArrowLeft" && at < last) this.highlight(rows[Math.max(at - 1, 0)]);
    return true;
  }
}
