// The demo recording's script: its steps, the key events they send to Chrome
// and the labels that show them. record.mjs plays it.
//
// One step per line (`#` starts a comment):
//
//   wait <ms>       Pause
//   pace <ms>       Delay between typed characters from here on (90 at first)
//   hotkey <key>    Press Quarter's global shortcut, whichever window has the keyboard
//   key <key>…      Press each key (cmd-y, down, enter) in the focused Quarter window
//   type <text>     Type the rest of the line, one character at a time

/** Named keys: Chrome's `key`, `code` and key code, the label, and any text typed. */
const NAMED = {
  enter: ["Enter", "Enter", 13, "↵", "\r"],
  tab: ["Tab", "Tab", 9, "⇥"],
  escape: ["Escape", "Escape", 27, "esc"],
  space: [" ", "Space", 32, "Space", " "],
  backspace: ["Backspace", "Backspace", 8, "⌫"],
  delete: ["Delete", "Delete", 46, "⌦"],
  up: ["ArrowUp", "ArrowUp", 38, "↑"],
  down: ["ArrowDown", "ArrowDown", 40, "↓"],
  left: ["ArrowLeft", "ArrowLeft", 37, "←"],
  right: ["ArrowRight", "ArrowRight", 39, "→"],
};

/** A US keyboard's other keys: [plain, with Shift, code, key code]. */
const PRINTED = [
  ...[..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"].map((c) => [c.toLowerCase(), c, `Key${c}`, c.charCodeAt(0)]),
  ...[...")!@#$%^&*("].map((shifted, n) => [String(n), shifted, `Digit${n}`, 48 + n]),
  [";", ":", "Semicolon", 186], ["=", "+", "Equal", 187], [",", "<", "Comma", 188], ["-", "_", "Minus", 189],
  [".", ">", "Period", 190], ["/", "?", "Slash", 191], ["`", "~", "Backquote", 192], ["[", "{", "BracketLeft", 219],
  ["\\", "|", "Backslash", 220], ["]", "}", "BracketRight", 221], ["'", '"', "Quote", 222],
];

/** Modifiers in Apple's order, with the DevTools protocol's bit for each. */
const MODIFIERS = { ctrl: ["⌃", 2], alt: ["⌥", 1], shift: ["⇧", 8], cmd: ["⌘", 4] };

/** Splits `cmd-shift-space` into its modifiers and its key. */
function split(spec) {
  const held = new Set();
  let name = spec;
  for (let m; (m = /^(ctrl|alt|shift|cmd)-(?=.)/.exec(name)); name = name.slice(m[0].length)) held.add(m[1]);
  return { held, name: name === " " ? "space" : name };
}

/** What `Input.dispatchKeyEvent` needs to press `spec`: `cmd-shift-space`,
 *  `enter`, or one typed character such as `:`. */
export function keyEvent(spec) {
  const { held, name } = split(spec);
  let key, code, keyCode, text;
  if (Object.hasOwn(NAMED, name)) {
    [key, code, keyCode, , text] = NAMED[name];
  } else {
    const printed = PRINTED.find((k) => k[0] === name || k[1] === name);
    if (!printed) throw new Error(`unknown key "${name}"`);
    if (name === printed[1]) held.add("shift");
    key = text = printed[held.has("shift") ? 1 : 0];
    [, , code, keyCode] = printed;
  }
  const modifiers = [...held].reduce((bits, m) => bits | MODIFIERS[m][1], 0);
  const event = { key, code, windowsVirtualKeyCode: keyCode, modifiers };
  // With Ctrl or Command down a key is a command, not text.
  return text && !held.has("ctrl") && !held.has("cmd") ? { ...event, text } : event;
}

/** How a key reads on a Mac: `⇧⌘Space`, `↵`, `⌘Y`. */
export function keyLabel(spec) {
  const { held, name } = split(spec);
  const glyphs = Object.keys(MODIFIERS).filter((m) => held.has(m)).map((m) => MODIFIERS[m][0]);
  return glyphs.join("") + (Object.hasOwn(NAMED, name) ? NAMED[name][3] : name.toUpperCase());
}

/** The script's steps, `{ line, do, … }`. Throws on the first mistake, naming its line. */
export function parseScript(text) {
  const steps = [];
  text.split(/\r?\n/).forEach((raw, i) => {
    const line = i + 1;
    const [, word, verbatim] = /^\s*(\S*)\s?(.*)$/.exec(raw);
    if (!word || word.startsWith("#")) return;
    // `type` keeps its text as it is; it may contain a #.
    const rest = verbatim.split("#")[0].trim();
    const step = { line, do: word };
    try {
      if (word === "wait" || word === "pace") {
        if (!/^\d+$/.test(rest)) throw new Error(`${word} needs milliseconds`);
        step.ms = Number(rest);
      } else if (word === "hotkey") {
        keyEvent(rest);
        step.key = rest;
      } else if (word === "key") {
        if (!rest) throw new Error("key needs at least one key");
        step.keys = rest.split(/\s+/);
        step.keys.forEach(keyEvent);
      } else if (word === "type") {
        if (!verbatim) throw new Error("type needs text");
        step.text = verbatim;
        [...verbatim].forEach(keyEvent);
      } else {
        throw new Error(`unknown step "${word}"`);
      }
    } catch (e) {
      throw new Error(`line ${line}: ${e.message}`);
    }
    steps.push(step);
  });
  return steps;
}

/** How long a label stays after its last press, and how long of that it fades. */
const HOLD = 1300;
const FADE = 220;
/** Presses closer together than this extend the last label. */
const JOIN = 900;
/** The most labels at once; the oldest goes first. */
const MOST = 3;

/** The labels for the keys being pressed. Times are in ms, from any start. */
export class Keycast {
  labels = [];

  /** A key or combination: pressed again soon, it counts (`↓ ×2`). */
  combo(text, now) {
    const last = this.labels.at(-1);
    if (last && !last.typed && last.text === text && now - last.at < JOIN) {
      last.times++;
      last.at = now;
    } else {
      this.push({ text, typed: false, times: 1, at: now });
    }
  }

  /** A typed character: joins the ones just before it. */
  typed(ch, now) {
    const last = this.labels.at(-1);
    if (last?.typed && now - last.at < JOIN) {
      last.text += ch;
      last.at = now;
    } else {
      this.push({ text: ch, typed: true, times: 1, at: now });
    }
  }

  push(label) {
    this.labels.push(label);
    if (this.labels.length > MOST) this.labels.shift();
  }

  /** The labels to show at `now`. Opacity goes in eighths, so a fade is a
   *  handful of frames. */
  visible(now) {
    this.labels = this.labels.filter((l) => now - l.at < HOLD);
    return this.labels.map(({ text, times, at }) => ({
      text: times > 1 ? `${text} ×${times}` : text,
      opacity: Math.round(Math.min((HOLD - (now - at)) / FADE, 1) * 8) / 8,
    }));
  }
}

/** ffmpeg's concat list for `frames` ({ file, at }, in seconds): each lasts
 *  until the next, and the last until `end`. ffmpeg shows the list's final
 *  entry for as long as the one before it, so the last frame is listed again
 *  for 1 ms and once more: its time then isn't doubled. */
export function concatList(frames, end) {
  const lines = frames.flatMap(({ file, at }, i) =>
    [`file ${file}`, `duration ${Math.max(0, (frames[i + 1]?.at ?? end) - at).toFixed(6)}`]);
  const last = `file ${frames.at(-1).file}`;
  return ["ffconcat version 1.0", ...lines, last, "duration 0.001000", last, ""].join("\n");
}
