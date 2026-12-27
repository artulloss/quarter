// Opens the website's demo in headless Chrome, for still.mjs and record.mjs.
// Talks to Chrome over the DevTools protocol, so there are no npm packages.
// CHROME names another binary. Needs Node 22 or later.
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const chrome = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const serve = fileURLToPath(new URL("../../website/serve.mjs", import.meta.url));

export const sleep = (ms) => new Promise((done) => setTimeout(done, Math.max(0, ms)));

/**
 * Serves the website on `port`, opens its demo in a `width` x `height` window
 * at 2x with reduced motion, and calls `use(page)` once Quarter runs. The page
 * has `send(method, params)`, `on(event, handler)` and `evaluate(expression)`.
 * `prepare` is JavaScript to run before the page's own. The server and Chrome
 * are stopped, and Chrome's profile removed, whatever happens.
 */
export async function withDemo({ port, width, height, prepare }, use) {
  const server = await startServer(port);
  try {
    return await withChrome(width, height, async (page) => {
      await page.send("Page.enable");
      await page.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
      if (prepare) await page.send("Page.addScriptToEvaluateOnNewDocument", { source: prepare });
      await page.send("Page.navigate", { url: `http://localhost:${port}/#demo` });
      await demoReady(page);
      return use(page);
    });
  } finally {
    server.kill();
  }
}

async function startServer(port) {
  const taken = new Error(`port ${port} is in use`);
  // Asked first: a server on only one of localhost's addresses wouldn't stop
  // ours from starting, and Chrome might open that one.
  const answers = await Promise.all(["127.0.0.1", "::1"].map((host) => new Promise((done) => {
    const socket = connect({ port, host });
    socket.on("connect", () => { socket.destroy(); done(true); }).on("error", () => done(false));
  })));
  if (answers.includes(true)) throw taken;
  const server = spawn(process.execPath, [serve, String(port)], { stdio: ["ignore", "pipe", "ignore"] });
  await new Promise((ready, failed) => {
    server.stdout.once("data", ready); // it prints its address once it listens
    server.once("exit", () => failed(taken));
  });
  return server;
}

async function withChrome(width, height, use) {
  const profile = mkdtempSync(join(tmpdir(), "quarter-demo-"));
  const browser = spawn(chrome, ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
    "--no-first-run", `--window-size=${width},${height}`, "--force-device-scale-factor=2", "about:blank"],
  { stdio: ["ignore", "ignore", "pipe"] });
  const gone = new Promise((done) => browser.once("exit", done).once("error", done));
  let page;
  try {
    const endpoint = await new Promise((found, failed) => {
      let log = "";
      browser.stderr.on("data", (text) => {
        const url = /DevTools listening on (\S+)/.exec(log += text)?.[1];
        if (url) found(url);
      });
      browser.on("error", (e) => failed(new Error(`can't start Chrome at ${chrome} (${e.code}); set CHROME to its binary`)));
      browser.on("exit", () => failed(new Error(`Chrome (${chrome}) quit: ${log}`)));
    });
    const targets = await (await fetch(`http://${new URL(endpoint).host}/json`)).json();
    page = await attach(targets.find((t) => t.type === "page").webSocketDebuggerUrl);
    await page.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: false });
    return await use(page);
  } finally {
    page?.close();
    browser.kill();
    await gone;
    rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

async function attach(url) {
  const socket = new WebSocket(url);
  await new Promise((open, failed) => {
    socket.addEventListener("open", open, { once: true });
    socket.addEventListener("error", () => failed(new Error("can't connect to Chrome")), { once: true });
  });
  let ids = 0;
  const waiting = new Map();
  const handlers = new Map();
  socket.addEventListener("message", ({ data }) => {
    const { id, result, error, method, params } = JSON.parse(data);
    if (!id) return handlers.get(method)?.(params);
    const { done, failed } = waiting.get(id);
    waiting.delete(id);
    if (error) failed(new Error(error.message)); else done(result);
  });
  socket.addEventListener("close", () => {
    for (const { failed } of waiting.values()) failed(new Error("Chrome closed the page"));
    waiting.clear();
  });
  const send = (method, params = {}) => new Promise((done, failed) => {
    if (socket.readyState !== WebSocket.OPEN) return failed(new Error("Chrome closed the page"));
    waiting.set(++ids, { done, failed });
    socket.send(JSON.stringify({ id: ids, method, params }));
  });
  return {
    send,
    on: (event, handler) => handlers.set(event, handler),
    async evaluate(expression) {
      const { result, exceptionDetails: thrown } =
        await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
      if (thrown) throw new Error(`in the page: ${thrown.exception?.description ?? thrown.text}`);
      return result.value;
    },
    close: () => socket.close(),
  };
}

async function demoReady(page) {
  for (const end = Date.now() + 40_000; ;) {
    const state = await page.evaluate(`document.documentElement.classList.contains("recorded")
      ? "failed" : document.getElementById("demo")?.dataset.state`);
    if (state === "ready") return;
    if (state === "failed") throw new Error("the demo couldn't start in Chrome (is target/web/app built?)");
    if (Date.now() > end) throw new Error("Quarter opened no window");
    await sleep(250);
  }
}
