// The landing page's sticky keys: ⌘, ⇧ and Space start the demo together or
// tapped one at a time. Another app may own ⌘⇧Space (1Password, or Quarter
// itself), and then the page never sees the full combination, but no app
// takes the single keys. page.mjs draws the state.

/** How long latched keys stay down after the last tap. */
export const EXPIRES = 5000;

/**
 * Tracks the keys from DOM events passed to `keydown`, `keyup`, `pointerdown`,
 * `blur` and `focus`. The two modifiers are "command" (⌘, or Ctrl off the Mac)
 * and "shift". `onChange({ command, shift })` runs when a key latches or pops
 * up; `onStart()` each time Space completes them, until `stop()`.
 */
export class StickyKeys {
  constructor({ mac, onChange = () => {}, onStart = () => {}, clock = () => performance.now() }) {
    this.commandKey = mac ? "Meta" : "Control";
    this.onChange = onChange;
    this.onStart = onStart;
    this.clock = clock;
    this.latched = { command: false, shift: false };
    this.held = new Set(); // modifiers physically down, as far as the page knows
    this.spoiled = false; // another key was pressed during this hold
    this.focused = true;
    this.left = 0; // time until the latched keys pop up
    this.since = 0;
    this.timer = null;
    this.done = false;
  }

  get both() {
    return this.latched.command && this.latched.shift;
  }

  /**
   * `latch`: whether modifiers may latch now (the Mac is on screen).
   * `busy`: another control has keyboard focus, so a lone Space belongs to it.
   * Returns true when this key completed the shortcut.
   */
  keydown(e, { latch = true, busy = false } = {}) {
    if (this.done) return;
    const name = this.name(e.key);
    if (name) {
      if (e.repeat) return;
      this.held.add(name);
      if (latch && !this.spoiled) this.latch(name);
      return;
    }
    if (e.code === "Space") {
      const held = e.shiftKey && !e.altKey && (this.commandKey === "Meta" ? e.metaKey : e.ctrlKey);
      const tapped = this.both && !this.spoiled && !busy;
      if (e.repeat || !(held || tapped)) return;
      e.preventDefault();
      this.finish();
      return true;
    }
    if (e.key === "Escape") this.clear();
    else this.spoil();
  }

  keyup(e) {
    const name = this.name(e.key);
    if (!name) return;
    this.held.delete(name);
    if (!this.held.size) this.spoiled = false;
  }

  /** A click with a modifier down is ⌘-click or ⇧-click, not a tap. */
  pointerdown() {
    this.spoil();
  }

  blur() {
    this.focused = false;
    // Their keyups go to another app.
    this.held.clear();
    this.spoiled = false;
    if (!this.both) return this.clear();
    clearTimeout(this.timer);
    this.left -= this.clock() - this.since;
  }

  focus() {
    if (this.focused) return;
    this.focused = true;
    if (this.both) this.wait(this.left);
  }

  /** Stops for good: the demo can't run. */
  stop() {
    this.done = true;
    clearTimeout(this.timer);
  }

  // ---- Internal -------------------------------------------------------------

  name(key) {
    return key === this.commandKey ? "command" : key === "Shift" ? "shift" : null;
  }

  latch(name) {
    this.wait(EXPIRES);
    if (this.latched[name]) return;
    this.latched[name] = true;
    this.onChange({ ...this.latched });
  }

  /** Another key was pressed with the held modifiers: they were a shortcut. */
  spoil() {
    if (!this.held.size) return;
    this.spoiled = true;
    let changed = false;
    for (const name of this.held) {
      changed ||= this.latched[name];
      this.latched[name] = false;
    }
    if (changed) this.onChange({ ...this.latched });
  }

  clear() {
    clearTimeout(this.timer);
    if (!this.latched.command && !this.latched.shift) return;
    this.latched = { command: false, shift: false };
    this.onChange({ ...this.latched });
  }

  wait(ms) {
    clearTimeout(this.timer);
    this.left = ms;
    this.since = this.clock();
    this.timer = setTimeout(() => this.clear(), Math.max(0, ms));
  }

  /** Back to nothing latched, so the shortcut works again. */
  finish() {
    this.clear();
    this.onStart();
  }
}
