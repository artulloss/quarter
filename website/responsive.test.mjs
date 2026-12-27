import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

function page({ fits = false, hash = "", capability = Promise.resolve(null), fail = false } = {}) {
  const elements = new Map();
  const classes = () => {
    const values = new Set();
    return { add: (v) => values.add(v), contains: (v) => values.has(v), toggle() {} };
  };
  const element = (id) => {
    if (!elements.has(id)) elements.set(id, {
      disabled: true, dataset: {}, style: { setProperty() {} }, classList: classes(),
      addEventListener(type, fn) { this[type] = fn; },
      querySelector(selector) { return element(id + selector); },
      querySelectorAll() { return []; },
      contains(target) { return id === "demo" && target === element("input"); },
      pause() {}, play() { return Promise.resolve(); }, scrollIntoView() {},
      animate() { return {}; }, getBoundingClientRect() { return { top: 0, bottom: 600 }; },
      blur() { this.blurred = true; },
    });
    return elements.get(id);
  };
  const viewport = { matches: fits, addEventListener(_, fn) { this.change = fn; } };
  const context = vm.createContext({
    document: { getElementById: element, activeElement: element("input"),
      documentElement: element("html"), addEventListener() {} },
    window: { addEventListener() {} }, navigator: { platform: "Mac" },
    matchMedia: (query) => query.includes("min-width") ? viewport : { matches: true },
    location: { hash }, history: { replaceState() {} }, console: { warn() {}, error() {} },
    IntersectionObserver: class { observe() {} },
    StickyKeys: class { blur() {} stop() {} }, launch() {}, scrollY: 0,
    setTimeout() {}, clearTimeout() {},
    loadDemo: async () => ({ unsupported: () => capability, boot: async () => {
      context.boots++;
      if (fail) throw new Error("startup failed");
      return {};
    } }),
    loadMac: async () => ({ Mac: class { starting() {} } }), boots: 0,
  });
  const source = readFileSync(new URL("src/page.mjs", import.meta.url), "utf8")
    .replace(/^import .*;$/gm, "")
    .replace('import("./demo.mjs")', "loadDemo()")
    .replace('import("./mac.mjs")', "loadMac()");
  vm.runInContext(source, context);
  return { element, context, resize(matches) { viewport.matches = matches; viewport.change(); } };
}
const settle = () => new Promise((resolve) => setImmediate(resolve));

test("mobile load offers the demo after widening and retains one session", async () => {
  const p = page();
  assert.equal(p.element("try").disabled, true);
  p.resize(true);
  await settle();
  assert.equal(p.element("try").disabled, false);
  p.element("try").click();
  await settle();
  assert.equal(p.context.boots, 1);
  p.resize(false);
  assert.equal(p.element("input").blurred, true);
  p.element("try").click();
  p.element("keys").click();
  p.resize(true);
  assert.equal(p.context.boots, 1);
});

test("a mobile #demo link waits for sufficient space", async () => {
  const p = page({ hash: "#demo" });
  assert.equal(p.context.boots, 0);
  p.resize(true);
  await settle();
  assert.equal(p.context.boots, 1);
});

test("shrinking during capability detection cannot start the demo", async () => {
  let resolve;
  const capability = new Promise((done) => { resolve = done; });
  const p = page({ fits: true, hash: "#demo", capability });
  p.resize(false);
  resolve(null);
  await settle();
  assert.equal(p.context.boots, 0);
  p.element("keys").click();
  assert.equal(p.context.boots, 0);
  p.resize(true);
  await settle();
  assert.equal(p.context.boots, 1);
});

test("unsupported browsers and startup failures keep the recording across resizes", async () => {
  const p = page({ fits: true, capability: Promise.resolve("no GPU") });
  await settle();
  p.resize(false);
  p.resize(true);
  assert.equal(p.element("html").classList.contains("recorded"), true);
  assert.equal(p.element("try").disabled, true);
  const broken = page({ fits: true, hash: "#demo", fail: true });
  await settle();
  broken.resize(false);
  broken.resize(true);
  assert.equal(broken.element("html").classList.contains("recorded"), true);
  assert.equal(broken.context.boots, 1);
});

test("desktop resize keeps window controls reachable and zoomed windows fitted", () => {
  const source = readFileSync(new URL("src/demo.mjs", import.meta.url), "utf8");
  const context = vm.createContext({});
  vm.runInContext(source.slice(source.indexOf("const TITLE_ROW"), source.indexOf("/** Calls `onMove")) +
    "\nglobalThis.Frames = Frames;", context);
  const normal = { offsetLeft: 900, offsetTop: 800, offsetWidth: 500, style: {} };
  const zoomed = { style: {} };
  const info = new WeakMap([[normal, {}], [zoomed, { restore: { left: 30 } }]]);
  const frames = Object.assign(Object.create(context.Frames.prototype),
    { container: { clientWidth: 800, clientHeight: 600 }, info, hosts: () => [normal, zoomed] });
  frames.fit();
  assert.deepEqual(normal.style, { left: "300px", top: "560px" });
  assert.deepEqual(zoomed.style, { left: "0px", top: "0px", width: "800px", height: "522px" });
  frames.container.clientWidth = 0;
  frames.fit();
  assert.equal(zoomed.style.width, "800px");
});

test("tiles share the desktop above the Dock, and large windows keep their size", () => {
  const source = readFileSync(new URL("src/demo.mjs", import.meta.url), "utf8");
  const context = vm.createContext({});
  vm.runInContext(source.slice(source.indexOf("const TITLE_ROW"), source.indexOf("/** Calls `onMove")) +
    "\nglobalThis.tileBox = tileBox;", context);
  const box = (tile, minSize = "200 160") => ({ ...context.tileBox({ dataset: { minSize } }, tile, 1008, 678) });
  assert.deepEqual(box("left"), { left: 8, top: 8, width: 492, height: 592 });
  assert.deepEqual(box("right"), { left: 508, top: 8, width: 492, height: 592 });
  assert.deepEqual(box("bottomRight"), { left: 508, top: 308, width: 492, height: 292 });
  assert.deepEqual(box("fill"), { left: 8, top: 8, width: 992, height: 592 });
  assert.deepEqual(box("full"), { left: 0, top: 0, width: 1008, height: 678 });
  assert.deepEqual(box("bottomRight", "600 400"), { left: 400, top: 200, width: 600, height: 400 });
  const fixed = { dataset: {}, offsetWidth: 400, offsetHeight: 500 };
  assert.deepEqual({ ...context.tileBox(fixed, "right", 1008, 678) }, { left: 508, top: 8, width: 400, height: 500 });
});

test("windows taller than the desktop shrink to stay above the Dock, and grow back", () => {
  const source = readFileSync(new URL("src/demo.mjs", import.meta.url), "utf8");
  const context = vm.createContext({});
  vm.runInContext(source.slice(source.indexOf("const TITLE_ROW"), source.indexOf("/** Calls `onMove")) +
    "\nglobalThis.Frames = Frames;", context);
  // Settings: 600 x 760, a fixed size.
  const host = {
    dataset: {}, style: { left: "0px", top: "0px", width: "600px", height: "760px" },
    get offsetLeft() { return parseFloat(this.style.left); }, get offsetTop() { return parseFloat(this.style.top); },
    get offsetWidth() { return parseFloat(this.style.width); }, get offsetHeight() { return parseFloat(this.style.height); },
  };
  const frames = Object.assign(Object.create(context.Frames.prototype), {
    container: { clientWidth: 1000, clientHeight: 600 }, info: new WeakMap([[host, { height: 760 }]]), hosts: () => [host],
  });
  frames.center(host);
  assert.deepEqual(host.style, { left: "200px", top: "0px", width: "600px", height: "522px" });
  frames.container.clientHeight = 870;
  frames.fit();
  assert.equal(host.style.height, "760px");
  frames.center(host); // its bottom row clear of the Dock
  assert.equal(host.offsetTop + host.offsetHeight <= 870 - 78, true);
  frames.container.clientHeight = 600;
  frames.fit();
  assert.equal(host.style.height, "522px");
});

test("a double click on the title row toggles full screen, but not on the week arrows", () => {
  const source = readFileSync(new URL("src/demo.mjs", import.meta.url), "utf8");
  const context = vm.createContext({});
  vm.runInContext(source.slice(source.indexOf("const TITLE_ROW"), source.indexOf("/** Calls `onMove")) +
    "\nObject.assign(globalThis, { Frames, onTitleBar });", context);
  const review = { dataset: { title: "Review Time", minSize: "560 320" } };
  assert.equal(context.onTitleBar(review, 120, 20), true);
  assert.equal(context.onTitleBar(review, 120, 40), false); // below the row
  assert.equal(context.onTitleBar(review, 177, 20), false); // previous week
  assert.equal(context.onTitleBar(review, 449, 20), false); // next week
  assert.equal(context.onTitleBar(review, 500, 20), true);
  assert.equal(context.onTitleBar({ dataset: {} }, 120, 20), false); // the Task Picker
  const calls = [];
  const frames = Object.assign(Object.create(context.Frames.prototype),
    { full: null, tile: (_, tile) => calls.push(tile), leaveFull: () => calls.push("leave") });
  frames.toggleFull({ dataset: { title: "Settings" } }); // a fixed size
  frames.toggleFull(review);
  frames.full = review;
  frames.toggleFull(review);
  assert.deepEqual(calls, ["full", "leave"]);
});
