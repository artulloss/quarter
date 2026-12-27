import { beforeEach, mock, test } from "node:test";
import assert from "node:assert/strict";
import { StickyKeys } from "../src/keys.mjs";

let keys, starts, now;
const advance = (ms) => { now += ms; mock.timers.tick(ms); };
const ev = (key, more = {}) => ({
  key, code: key === " " ? "Space" : key, repeat: false,
  metaKey: false, shiftKey: false, ctrlKey: false, altKey: false,
  prevented: false, preventDefault() { this.prevented = true; }, ...more,
});
const down = (key, more, where) => { const e = ev(key, more); keys.keydown(e, where); return e; };
const up = (key) => keys.keyup(ev(key));
const tap = (key) => { down(key); up(key); };
const latched = () => `${keys.latched.command ? "c" : "-"}${keys.latched.shift ? "s" : "-"}`;
const make = (mac = true) => {
  starts = 0;
  keys = new StickyKeys({ mac, onStart: () => starts++, clock: () => now });
};

beforeEach(() => {
  mock.timers.reset();
  mock.timers.enable({ apis: ["setTimeout"] });
  now = 0;
  make();
});

test("tapping the keys one by one starts it, in either order", () => {
  tap("Meta"); assert.equal(latched(), "c-");
  tap("Shift"); assert.equal(latched(), "cs");
  assert.equal(starts, 0);
  assert.equal(down(" ").prevented, true);
  assert.equal(starts, 1);
  make();
  tap("Shift"); tap("Meta"); down(" ");
  assert.equal(starts, 1);
});

test("the held combination starts it, once, even with the keys off screen or a control focused", () => {
  down("Meta", {}, { latch: false }); down("Shift", {}, { latch: false });
  down(" ", { metaKey: true, shiftKey: true }, { latch: false, busy: true });
  down(" ", { metaKey: true, shiftKey: true, repeat: true });
  assert.equal(starts, 1);
});

test("⌘ and ⇧ stay latched when another app takes the combination", () => {
  down("Meta"); down("Shift");
  keys.blur(); // the other app's window opened; no keyups arrive
  advance(60_000);
  assert.equal(latched(), "cs");
  keys.focus();
  down(" ");
  assert.equal(starts, 1);
});

test("they also stay latched when that app leaves the page focused", () => {
  down("Meta"); down("Shift"); up("Shift"); up("Meta");
  down(" ");
  assert.equal(starts, 1);
});

test("shortcuts do not latch", () => {
  down("Meta"); down("c", { metaKey: true }); up("Meta");
  assert.equal(latched(), "--");
  down("Meta"); down("Shift"); down("t"); up("Shift"); up("Meta");
  assert.equal(latched(), "--");
  down("Meta"); keys.pointerdown(); up("Meta");
  assert.equal(latched(), "--");
  // A modifier added after the other key is still part of the shortcut.
  down("Meta"); down("c"); down("Shift"); up("Shift"); up("Meta");
  assert.equal(latched(), "--");
  tap("Meta");
  assert.equal(latched(), "c-", "the next clean tap latches again");
});

test("⌘Tab clears a single latched key", () => {
  down("Meta"); keys.blur(); keys.focus();
  assert.equal(latched(), "--");
});

test("latched keys pop up 5 s after the last tap, counting only focused time", () => {
  tap("Meta"); advance(4000);
  tap("Shift"); advance(4000);
  assert.equal(latched(), "cs");
  keys.blur(); advance(9000); keys.focus();
  advance(900); assert.equal(latched(), "cs");
  advance(200); assert.equal(latched(), "--");
});

test("Esc pops them up at once", () => {
  tap("Meta"); tap("Shift"); down("Escape");
  assert.equal(latched(), "--");
});

test("Space is the page's own unless both are latched and no control has focus", () => {
  assert.equal(down(" ").prevented, false);
  tap("Shift");
  assert.equal(down(" ").prevented, false);
  tap("Meta");
  assert.equal(down(" ", {}, { busy: true }).prevented, false);
  assert.equal(starts, 0);
});

test("off the Mac, Ctrl takes the place of ⌘", () => {
  make(false);
  tap("Meta"); assert.equal(latched(), "--");
  tap("Control"); tap("Shift"); down(" ");
  assert.equal(starts, 1);
});

test("it works again after it started the demo", () => {
  tap("Meta"); tap("Shift"); down(" ");
  assert.equal(latched(), "--");
  assert.equal(down(" ").prevented, false, "a lone Space is the page's own again");
  tap("Meta"); tap("Shift"); down(" ");
  assert.equal(starts, 2);
});

test("nothing happens after stop", () => {
  tap("Meta"); tap("Shift"); keys.stop(); down(" ");
  assert.equal(starts, 0);
});
