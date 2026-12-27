// The demo recording's script, keys and labels (scripts/demo/script.mjs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { concatList, Keycast, keyEvent, keyLabel, parseScript } from "../../scripts/demo/script.mjs";

test("parses the script", () => {
  const steps = parseScript("# intro\nwait 500\nhotkey cmd-shift-space # opens\ntype a # b\nkey down enter\n");
  assert.deepEqual(steps.map((s) => s.do), ["wait", "hotkey", "type", "key"]);
  assert.deepEqual(steps.map((s) => s.line), [2, 3, 4, 5]);
  assert.equal(steps[0].ms, 500);
  assert.equal(steps[1].key, "cmd-shift-space");
  assert.equal(steps[2].text, "a # b");
  assert.deepEqual(steps[3].keys, ["down", "enter"]);
});

test("a mistake in the script names its line", () => {
  assert.throws(() => parseScript("wait 5\njump 3"), /line 2.*jump/);
  assert.throws(() => parseScript("wait soon"), /line 1/);
  assert.throws(() => parseScript("wait"), /line 1/);
  assert.throws(() => parseScript("key cmd-nope"), /line 1.*nope/);
  assert.throws(() => parseScript("key"), /line 1/);
  assert.throws(() => parseScript("type"), /line 1/);
  assert.throws(() => parseScript("type é"), /line 1.*é/);
});

test("the real script parses", () => {
  assert.ok(parseScript(readFileSync(new URL("../../scripts/demo/reel.txt", import.meta.url), "utf8")).length > 20);
});

test("labels read like a Mac", () => {
  assert.deepEqual(["cmd-shift-space", "cmd-y", "enter", "down", "s"].map(keyLabel), ["⇧⌘Space", "⌘Y", "↵", "↓", "S"]);
});

test("keys become Chrome's key events", () => {
  assert.deepEqual(keyEvent("cmd-y"), { key: "y", code: "KeyY", windowsVirtualKeyCode: 89, modifiers: 4 });
  assert.deepEqual(keyEvent(":"), { key: ":", code: "Semicolon", windowsVirtualKeyCode: 186, modifiers: 8, text: ":" });
  assert.deepEqual(keyEvent("A"), { key: "A", code: "KeyA", windowsVirtualKeyCode: 65, modifiers: 8, text: "A" });
  assert.deepEqual(keyEvent("3"), { key: "3", code: "Digit3", windowsVirtualKeyCode: 51, modifiers: 0, text: "3" });
  assert.equal(keyEvent("enter").text, "\r");
  assert.equal(keyEvent(" ").code, "Space");
  assert.equal(keyEvent("cmd-shift-space").modifiers, 12);
});

test("typing joins into one label, repeats count, and labels fade", () => {
  const k = new Keycast();
  for (const c of "abc") k.typed(c, 0);
  k.combo("↓", 100); k.combo("↓", 200);
  assert.deepEqual(k.visible(200), [{ text: "abc", opacity: 1 }, { text: "↓ ×2", opacity: 1 }]);
  assert.equal(k.visible(1390)[0].text, "↓ ×2");
  assert.equal(k.visible(1390)[0].opacity, 0.5);
  assert.deepEqual(k.visible(1500), []);
});

test("at most three labels show, and presses far apart don't join", () => {
  const k = new Keycast();
  for (const t of ["A", "B", "C", "D"]) k.combo(t, 0);
  assert.deepEqual(k.visible(0).map((l) => l.text), ["B", "C", "D"]);
  k.combo("D", 900);
  assert.deepEqual(k.visible(900).map((l) => l.text), ["C", "D", "D"]);
});

test("each frame lasts until the next, and the last one until the end", () => {
  assert.equal(concatList([{ file: "00000.png", at: 10 }, { file: "00001.png", at: 10.25 }], 12), [
    "ffconcat version 1.0",
    "file 00000.png", "duration 0.250000",
    "file 00001.png", "duration 1.750000",
    "file 00001.png", "duration 0.001000",
    "file 00001.png", ""].join("\n"));
});
