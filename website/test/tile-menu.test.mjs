import { test } from "node:test";
import assert from "node:assert/strict";
import { TileMenu } from "../src/tile-menu.mjs";

/** As much of an element as the menu needs to follow the pointer. */
class Element {
  constructor() {
    this.handlers = {}; this.style = {}; this.children = []; this.attributes = new Set();
    const classes = this.classes = new Set();
    this.classList = { add: (c) => classes.add(c), remove: (c) => classes.delete(c) };
  }
  addEventListener(type, handler) { this.handlers[type] = handler; }
  setAttribute(name) { this.attributes.add(name); }
  hasAttribute(name) { return this.attributes.has(name); }
  append(el) { this.children.push(el); }
  contains(el) { return el === this || this.children.includes(el); }
  querySelector(selector) { // only by class
    return this.children.find((el) => el.classes.has(selector.slice(1))) ?? null;
  }
  closest() { return this.row ? this : null; }
  getBoundingClientRect() { return { left: 0, right: 0, top: 0, width: 0, height: 0 }; }
}

function row(...classes) {
  const el = new Element();
  el.row = true;
  classes.forEach((c) => el.classes.add(c));
  return el;
}

test("the pointer can cross both menus' padding to Entire Screen", () => {
  const left = row(), full = row("full-screen"), entire = row();
  const contents = [[left, full], [entire]]; // the menu, then its submenu
  globalThis.document = {
    addEventListener() {},
    createElement: () => Object.assign(new Element(), { children: contents.shift() }),
  };
  globalThis.window = { addEventListener() {} };
  const { menu, sub } = new TileMenu(new Element());
  const move = (el, target) => el.handlers.pointermove({ target });

  move(menu, menu);
  assert.equal(sub.hidden, true, "padding doesn't open it");
  move(menu, full);
  assert.equal(sub.hidden, false);
  for (const el of [menu, sub]) { // the submenu's round corner shows the menu's padding
    move(el, el);
    assert.equal(sub.hidden, false, "it stays open");
    assert.ok(full.classes.has("active"), "and its row lit");
  }
  move(sub, entire);
  assert.ok(entire.classes.has("active"));
  move(sub, sub);
  assert.ok(!entire.classes.has("active"), "off the rows, none of them is lit");
  move(menu, left);
  assert.equal(sub.hidden, true, "another item closes it");
});
