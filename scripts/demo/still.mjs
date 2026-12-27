// Captures the picture of the Task Picker that the website shows until the
// live demo starts: website/src/media/picker.webp.
//
//   node website/build.mjs app      (once, or when Quarter's looks change)
//   node scripts/demo/still.mjs
//
// It runs the real demo in headless Chrome (chrome.mjs) and photographs its
// first window, so the live one can take the picture's place without a jump.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { sleep, withDemo } from "./chrome.mjs";

const file = fileURLToPath(new URL("../../website/src/media/picker.webp", import.meta.url));

await withDemo({ port: 8139, width: 1440, height: 1000 }, async (page) => {
  await sleep(1500); // fonts and the list settle
  const box = await page.evaluate(`(() => {
    const r = document.querySelector("[data-gpui-window]").getBoundingClientRect();
    return { x: r.x + scrollX, y: r.y + scrollY, width: r.width, height: r.height };
  })()`);
  const { data } = await page.send("Page.captureScreenshot",
    { format: "webp", quality: 88, clip: { ...box, scale: 1 }, captureBeyondViewport: true });
  writeFileSync(file, Buffer.from(data, "base64"));
  console.log(`${file} (${box.width} x ${box.height} at 2x)`);
});
