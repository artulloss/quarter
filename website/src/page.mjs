// The landing page: the simulated Mac, the recording, and starting Quarter.
// demo.mjs runs the app and mac.mjs the Mac around it; both are small, and the
// app itself (several MB) loads only once the visitor asks.
import { StickyKeys } from "./keys.mjs";
import { launch } from "./launch.mjs";

const $ = (id) => document.getElementById(id);
const demo = $("demo"), still = $("try"), progress = $("progress"), about = $("about"), note = $("note");
const reset = $("reset"), video = $("reel");
const line = $("keys");
const demoViewport = matchMedia("(min-width: 720px) and (min-height: 560px)");
const demoAvailable = () => demoViewport.matches && !document.documentElement.classList.contains("recorded");
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const mac = /Mac|iP(hone|ad)/.test(navigator.platform);

if (!mac) {
  for (const key of note.querySelectorAll(".hotkey")) key.textContent = "Ctrl+Shift+Space";
  line.querySelector('[data-key="command"]').textContent = "Ctrl+";
  line.querySelector('[data-key="shift"]').textContent = "Shift+";
}

/** Lights the pressed keys in the line of text (page.css). */
let unlight = null;
function showKeys({ command = false, shift = false, space = false } = {}) {
  for (const [key, down] of Object.entries({ command, shift, space })) {
    line.querySelector(`[data-key="${key}"]`).classList.toggle("down", down);
  }
  const charge = command + shift + space, lit = line.querySelector(".keys");
  // The thread between ⌘ and ⇧ grows from the one that was pressed first.
  if (charge === 1) lit.style.setProperty("--from", shift ? "right" : "left");
  lit.dataset.charge = charge;
  // Each key also presses the picture of the Task Picker in (page.css).
  still.dataset.pressed = space ? 0 : command + shift;
  clearTimeout(unlight);
}

// The recording loops without controls, starting whenever it comes on screen
// (page.css shows it only where the demo can't run). Controls stay where it
// needs them to play: with reduced motion, without JS, or if the browser
// refuses to start it, as iPhones do in Low Power Mode.
video.controls = calm.matches;
new IntersectionObserver((entries) => {
  if (calm.matches || !entries.at(-1).isIntersecting) return;
  video.play().catch((e) => { if (e.name === "NotAllowedError") video.controls = true; });
}, { threshold: 0.4 }).observe(video);

/** Scrolling that stops just short of the Mac settles on it. CSS scroll snap
 *  would also hold on to visitors leaving it: one wheel notch wouldn't get
 *  away. Not while Quarter runs, nor with reduced motion. */
function settleOnMac() {
  let rest = scrollY;
  document.addEventListener("scrollend", () => {
    const from = rest, to = rest = scrollY;
    if (demo.dataset.state || calm.matches || !demo.offsetParent) return;
    const top = Math.round(demo.getBoundingClientRect().top + to);
    const before = Math.abs(from - top), after = Math.abs(to - top);
    const passed = Math.sign(from - top) !== Math.sign(to - top) && after > 60;
    if (after < 2 || after >= before || passed || after > innerHeight * 0.35) return;
    scrollTo({ top, behavior: "smooth" });
  });
}

/** Quarter can't run here: shows the recording in the Mac's place. */
const showRecording = () => document.documentElement.classList.add("recorded");

function offerDemo({ boot }, { Mac }) {
  let session = null, started = false, ready = false, wanted = null;
  const screen = new Mac(demo, {
    // Quarter opens with its Task Picker; anything else waits until it runs.
    send(command) {
      if (session && ready) return session.send(command);
      if (command !== "palette") wanted = command;
      start();
    },
    closeAll: () => session?.closeAll(),
    hide: () => session?.hide(),
    showAll: () => session?.showAll(),
  });

  /** Passes on what was chosen before Quarter ran, once it can act on it. */
  function sendWanted() {
    if (!session || !ready || !wanted) return;
    session.send(wanted);
    wanted = null;
  }

  function showWindows(windows) {
    if (windows.length && !ready) {
      ready = true;
      demo.dataset.state = "ready";
      progress.hidden = true;
      handOver();
    }
    screen.setWindows(windows);
    sendWanted();
  }

  /** The picture fades to show the real window, exactly behind it. */
  function handOver() {
    still.style.pointerEvents = "none";
    still.animate({ opacity: [1, 0] }, { duration: 200, easing: "ease", fill: "forwards" })
      .onfinish = () => { still.hidden = true; };
  }

  const scrollToMac = () => demo.scrollIntoView({ block: "start", behavior: calm.matches ? "auto" : "smooth" });
  /** The page is scrolled away from the Mac. */
  const away = () => Math.abs(demo.getBoundingClientRect().top) > 60;

  /** The day's table is open over the page (day-table.mjs), so no key is for the demo. */
  const covered = () => $("day-table").open;

  /** Starts Quarter, or goes back to it with its Task Picker open. */
  function goToDemo() {
    if (!demoAvailable()) return;
    const launching = !started && !calm.matches;
    open();
    // All three light up. In a launch their light leaves for the Mac at once
    // (launch.mjs); otherwise it stays while the page scrolls there.
    showKeys({ command: true, shift: true, space: true });
    unlight = setTimeout(showKeys, launching ? 160 : 900);
  }

  function open() {
    if (!started) return start(line.querySelector(".keys"));
    scrollToMac();
    if (ready) session?.send("palette"); // also after Quit
  }

  /** `from`: the keys, when it was they or their line of text that started it. */
  async function start(from) {
    if (started || !demoAvailable()) return;
    started = true;
    launch({ still, light: $("light"), from, calm: calm.matches });
    demo.dataset.state = "starting";
    still.disabled = true;
    about.hidden = true;
    note.hidden = reset.hidden = progress.hidden = false;
    reset.disabled = true;
    progress.textContent = "Downloading Quarter…";
    screen.starting();
    history.replaceState(null, "", "#demo");
    scrollToMac();
    try {
      session = await boot({
        container: $("desktop"), onWindows: showWindows,
        onProgress: (share) => { progress.textContent = share < 1 ? `Downloading Quarter… ${Math.floor(share * 100)}%` : "Starting Quarter…"; },
        onTray: (title, info) => screen.setTray(title, info), dockTarget: () => screen.dockTarget(),
      });
      reset.disabled = false;
      sendWanted();
    } catch (e) {
      console.error(e);
      demo.dataset.state = "failed";
      keys.stop();
      showKeys();
      showRecording();
      $("failed").textContent = "The demo couldn't start in this browser. Reload the page to try again, or watch the recording above.";
      $("failed").hidden = false;
    }
  }

  // The shortcut goes to the demo, also one key at a time (keys.mjs). Once
  // Quarter runs, only while the page is scrolled away: beside the Mac the
  // keys are Quarter's.
  const keys = new StickyKeys({ mac, onChange: showKeys, onStart: goToDemo });
  document.addEventListener("keydown", (e) => {
    if (!demoAvailable() || covered() || (started && !away())) return;
    const active = document.activeElement;
    const completed = keys.keydown(e, {
      latch: demo.getBoundingClientRect().bottom > 0,
      // Quarter keeps the focus when the page scrolls away from it.
      busy: !demo.contains(active) && active !== document.body && active !== document.documentElement && active.tabIndex >= 0,
    });
    // Not also Quarter's: it would type the space, or toggle the Task Picker.
    if (completed) e.stopImmediatePropagation();
  }, true);
  document.addEventListener("keyup", (e) => keys.keyup(e), true);
  document.addEventListener("pointerdown", () => keys.pointerdown(), true);
  window.addEventListener("blur", () => keys.blur());
  window.addEventListener("focus", () => keys.focus());

  // Capture phase, before Quarter's windows see the keys.
  document.addEventListener("keydown", (e) => {
    if (!demoAvailable() || covered() || !started || demo.dataset.state === "failed") return;
    // The way out for keyboard users: Quarter's windows use Tab themselves.
    if (e.key === "F6" && ready) {
      e.preventDefault();
      e.stopImmediatePropagation();
      note.focus();
      return;
    }
    // Quarter's global shortcut, while no other app on this computer owns it.
    if (e.code !== "Space" || !e.shiftKey || !(e.metaKey || e.ctrlKey) || e.altKey) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (e.repeat || screen.quit) return;
    if (ready) session?.send("toggle");
  }, true);

  // The demo is saved in this browser (IndexedDB); Reset Demo forgets it,
  // and the API key, then starts fresh (#demo is in the address).
  reset.addEventListener("click", async () => {
    reset.disabled = true;
    reset.textContent = "Resetting…";
    try {
      await session?.reset();
    } catch (e) {
      console.warn("quarter: reset failed", e);
    }
    location.reload();
  });

  settleOnMac();
  still.addEventListener("click", () => start());
  line.addEventListener("click", goToDemo);
  // Opened in a new tab, or clicked before this ran, #demo starts it by itself.
  $("try-link").addEventListener("click", (e) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    goToDemo();
  });
  still.disabled = line.disabled = false;
  const resize = () => {
    if (!demoAvailable()) {
      keys.blur();
      showKeys();
    } else if (!started && location.hash === "#demo") start();
  };
  resize();
  return resize;
}

// CSS switches between the Mac and recording at the same viewport limits.
// Initialize once, including when a page opened on mobile grows large enough.
let checking = false, resizeDemo = null;
async function updateViewport() {
  if (!demoAvailable()) {
    resizeDemo?.();
    if (demo.contains(document.activeElement)) document.activeElement.blur();
    return;
  }
  video.pause();
  if (resizeDemo) return resizeDemo();
  if (checking) return;
  checking = true;
  try {
    const [app, mac] = await Promise.all([import("./demo.mjs"), import("./mac.mjs")]);
    if (await app.unsupported()) return showRecording();
    // offerDemo guards starting while a capability check finishes on mobile.
    resizeDemo = offerDemo(app, mac);
    updateViewport();
  } catch (e) {
    console.warn("quarter: demo unavailable", e);
    showRecording();
  }
}
demoViewport.addEventListener("change", updateViewport);
updateViewport();
