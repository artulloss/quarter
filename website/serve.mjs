// Development server for the website. No dependencies.
//
//   node website/serve.mjs [port] [--dist]
//
// Routes: /app/* -> target/web/app (`node build.mjs app`), /fonts/* ->
// assets/fonts, / -> website/src.
// With --dist: everything from website/dist (build.mjs's output).
import { createServer } from "node:http";
import { createReadStream, readFileSync, statSync } from "node:fs";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { withSchema } from "./schema.mjs";

const root = fileURLToPath(new URL(".", import.meta.url));
const args = process.argv.slice(2);
const port = Number(args.find((a) => /^\d+$/.test(a)) ?? 8173);
const mounts = args.includes("--dist") ? [["/", join(root, "dist")]] : [
  ["/app/", join(root, "../target/web/app")],
  ["/fonts/", join(root, "../assets/fonts")],
  ["/", join(root, "src")],
];
const types = {
  ".html": "text/html; charset=utf-8", ".mjs": "text/javascript", ".js": "text/javascript",
  ".css": "text/css", ".wasm": "application/wasm", ".json": "application/json",
  ".svg": "image/svg+xml", ".png": "image/png", ".ico": "image/x-icon",
  ".mp4": "video/mp4", ".webp": "image/webp",
};

function resolve(pathname) {
  for (const [prefix, dir] of mounts) {
    if (!pathname.startsWith(prefix)) continue;
    let rel = normalize(decodeURIComponent(pathname.slice(prefix.length)));
    if (rel.startsWith("..")) return null;
    if (rel === "." || rel.endsWith("/")) rel = join(rel, "index.html");
    const file = join(dir, rel);
    try {
      const st = statSync(file);
      if (st.isFile()) return { file, size: st.size };
    } catch {}
  }
  return null;
}

createServer((req, res) => {
  const { pathname } = new URL(req.url, "http://x");
  const hit = resolve(pathname);
  res.setHeader("Cache-Control", "no-cache");
  if (!hit) return res.writeHead(404).end("not found");
  const type = types[extname(hit.file)] ?? "application/octet-stream";
  if (hit.file === join(root, "src/index.html")) {
    // build.mjs writes the FAQ's structured data into dist/; do the same here.
    try {
      const page = Buffer.from(withSchema(readFileSync(hit.file, "utf8")));
      res.writeHead(200, { "Content-Type": type, "Content-Length": page.length });
      return res.end(req.method === "HEAD" ? undefined : page);
    } catch (e) {
      return res.writeHead(500, { "Content-Type": "text/plain" }).end(e.message);
    }
  }
  // Byte ranges: Safari only plays <video> from servers that support them.
  const range = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range ?? "");
  if (range && (range[1] || range[2])) {
    let start = range[1] ? Number(range[1]) : hit.size - Number(range[2]);
    let end = range[1] && range[2] ? Math.min(Number(range[2]), hit.size - 1) : hit.size - 1;
    start = Math.max(0, start);
    if (start > end) {
      return res.writeHead(416, { "Content-Range": `bytes */${hit.size}` }).end();
    }
    res.writeHead(206, {
      "Content-Type": type,
      "Content-Length": end - start + 1,
      "Content-Range": `bytes ${start}-${end}/${hit.size}`,
      "Accept-Ranges": "bytes",
    });
    return req.method === "HEAD" ? res.end() : createReadStream(hit.file, { start, end }).pipe(res);
  }
  res.writeHead(200, { "Content-Type": type, "Content-Length": hit.size, "Accept-Ranges": "bytes" });
  req.method === "HEAD" ? res.end() : createReadStream(hit.file).pipe(res);
}).on("error", (err) => {
  if (err.code !== "EADDRINUSE") throw err;
  console.error(`port ${port} is in use; pass another: node website/serve.mjs <port>`);
  process.exit(1);
}).listen(port, () => console.log(`http://localhost:${port}/`));
