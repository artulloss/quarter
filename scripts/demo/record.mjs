// Plays a demo script on the website's Mac and saves what it shows as frames
// for ffmpeg. record.sh runs this and encodes them.
//
//   node website/build.mjs app      (once, or when Quarter changes)
//   node scripts/demo/record.mjs scripts/demo/reel.txt <frames dir>
//
// It opens the real demo in headless Chrome (chrome.mjs), sends it the
// script's keys (script.mjs) and writes a PNG each time the page changes, with
// `frames.txt`, an ffmpeg concat list holding how long each one lasts. What
// only the recording has, such as the key labels, is added to the page here.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { sleep, withDemo } from "./chrome.mjs";
import { concatList, Keycast, keyEvent, keyLabel, parseScript } from "./script.mjs";

/** The frame, in points; it is recorded at 2x. */
const WIDTH = 1000;
const HEIGHT = 760;
/** How often the key labels are updated. */
const TICK = 33;
/** Pauses after the shortcut and after each key, for Quarter to react. */
const AFTER_HOTKEY = 250;
const AFTER_KEY = 220;
/** How long the last frame stays before the recording loops. */
const LAST_HOLD = 1500;

/** The Mac fills the frame, and the labels go between the window and the Dock
 *  (which starts at y = 689). */
const STYLE = `
  body { overflow: hidden; }
  .screen { position: fixed; inset: 0; z-index: 99; height: 100vh; min-height: 0; }
  .frame.titled { top: 12px !important; } /* Review Time ends at y = 602 */
  #keycast { position: absolute; inset: 621px 0 auto; height: 48px; z-index: 3; display: flex; justify-content: center;
             gap: 10px; pointer-events: none; }
  #keycast span { padding: 0 18px; border-radius: 13px; font: 500 22px/48px var(--mac); color: var(--menu-fg);
                  background: var(--menu-bg); backdrop-filter: blur(30px) saturate(1.8); white-space: pre;
                  box-shadow: 0 0 0 .5px var(--edge), inset 0 0 0 .5px var(--menu-rim), 0 10px 30px #00000040; }`;

/** Runs before the page's own scripts. The demo's sample data depends on the
 *  day and the hour, so the page's clock starts on a Wednesday at 17:30. */
function prepare(style) {
  const RealDate = Date;
  const shift = new RealDate(2026, 11, 9, 17, 30).getTime() - RealDate.now();
  window.Date = class Date extends RealDate {
    constructor(...args) {
      if (args.length) super(...args); else super(RealDate.now() + shift);
    }
    static now() {
      return RealDate.now() + shift;
    }
  };
  document.addEventListener("DOMContentLoaded", () => {
    document.head.append(Object.assign(document.createElement("style"), { textContent: style }));
    document.querySelector(".screen").append(Object.assign(document.createElement("div"), { id: "keycast" }));
  });
}

/** Draws the labels ({ text, opacity }) in the page. */
function drawLabels(labels) {
  document.getElementById("keycast").replaceChildren(...labels.map(({ text, opacity }) => {
    const label = Object.assign(document.createElement("span"), { textContent: text });
    label.style.opacity = opacity;
    return label;
  }));
}

const OPEN_WINDOWS = `[...document.querySelectorAll("[data-gpui-window]")].filter((w) => w.style.display !== "none")`;

const [scriptFile, dir] = process.argv.slice(2);
try {
  if (!scriptFile || !dir) throw new Error("usage: node scripts/demo/record.mjs <script> <frames dir>");
  const steps = parseScript(readFileSync(scriptFile, "utf8")); // before Chrome starts
  mkdirSync(dir, { recursive: true });
  const demo = { port: 8138, width: WIDTH, height: HEIGHT, prepare: `(${prepare})(${JSON.stringify(STYLE)})` };
  await withDemo(demo, async (page) => {
    await warmUp(page);
    const { frames, seconds } = await record(page, steps);
    console.log(`${frames} frames, ${seconds.toFixed(1)} s, in ${dir}`);
  });
} catch (e) {
  console.error(`record.mjs: ${e.message}`);
  process.exitCode = 1;
}

async function press(page, spec) {
  const event = keyEvent(spec);
  await page.send("Input.dispatchKeyEvent", { type: event.text ? "keyDown" : "rawKeyDown", ...event });
  await page.send("Input.dispatchKeyEvent", { type: "keyUp", ...event, text: undefined });
}

/** Opens and closes Review Time, so it opens as fast as the keys shown for it.
 *  It also closes the Task Picker the demo starts with: the story opens it. */
async function warmUp(page) {
  await sleep(1000); // fonts and the list settle
  await press(page, "cmd-y");
  await until(page, `${OPEN_WINDOWS}.some((w) => w.dataset.title)`, "Review Time didn't open");
  await sleep(600);
  await page.evaluate(`document.querySelector(".frame.titled .close").click()`);
  await until(page, `!${OPEN_WINDOWS}.length`, "Quarter's windows didn't close");
  await sleep(500);
}

async function until(page, condition, otherwise) {
  for (const end = Date.now() + 5000; !(await page.evaluate(condition)); await sleep(50)) {
    if (Date.now() > end) throw new Error(otherwise);
  }
}

async function record(page, steps) {
  const frames = [], writes = [];
  let failure = null;
  const fail = (e) => { failure ??= e; };
  const first = new Promise((arrived) => {
    page.on("Page.screencastFrame", ({ data, metadata, sessionId }) => {
      page.send("Page.screencastFrameAck", { sessionId }).catch(fail);
      const file = `${String(frames.length).padStart(5, "0")}.png`;
      frames.push({ file, at: metadata.timestamp });
      writes.push(writeFile(join(dir, file), data, "base64").catch(fail));
      arrived();
    });
  });
  await page.send("Page.startScreencast", { format: "png", everyNthFrame: 1 });
  await Promise.race([first, sleep(5000)]);
  if (!frames.length) throw new Error("Chrome sent no frames");

  const keycast = new Keycast();
  let drawn = "[]";
  const ticking = setInterval(() => {
    const labels = JSON.stringify(keycast.visible(performance.now()));
    if (labels === drawn) return;
    drawn = labels;
    page.evaluate(`(${drawLabels})(${labels})`).catch(fail);
  }, TICK);
  try {
    await play(page, steps, keycast, () => { if (failure) throw failure; });
  } finally {
    clearInterval(ticking);
  }
  const end = Date.now() / 1000 + LAST_HOLD / 1000;
  await page.send("Page.stopScreencast");
  await Promise.all(writes);
  if (failure) throw failure;
  writeFileSync(join(dir, "frames.txt"), concatList(frames, end));
  return { frames: frames.length, seconds: end - frames[0].at };
}

async function play(page, steps, keycast, check) {
  let pace = 90;
  const pressInWindow = async (spec, line) => {
    const focused = await page.evaluate(`!!document.activeElement?.closest("[data-gpui-window]")`);
    if (!focused) throw new Error(`line ${line}: no Quarter window has the keyboard`);
    await press(page, spec);
  };
  for (const step of steps) {
    check();
    if (step.do === "wait") await sleep(step.ms);
    if (step.do === "pace") pace = step.ms;
    if (step.do === "hotkey") {
      keycast.combo(keyLabel(step.key), performance.now());
      await press(page, step.key);
      await sleep(AFTER_HOTKEY);
    }
    for (const key of step.keys ?? []) {
      keycast.combo(keyLabel(key), performance.now());
      await pressInWindow(key, step.line);
      await sleep(AFTER_KEY);
    }
    for (const ch of step.text ?? "") {
      keycast.typed(ch, performance.now());
      await pressInWindow(ch, step.line);
      await sleep(pace);
    }
  }
  check();
}
