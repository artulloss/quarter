import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { faqEntries, withSchema } from "../schema.mjs";

const html = readFileSync(new URL("../src/index.html", import.meta.url), "utf8");
const faq = (body) => `<!-- faq-schema --><section id="faq">${body}</section>`;

test("the schema has every question on the page, with its answer", () => {
  const entries = faqEntries(html);
  assert.equal(entries.length, 8);
  const blocks = [...withSchema(html).matchAll(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)]
    .map((m) => JSON.parse(m[1]));
  assert.deepEqual(blocks.map((b) => b["@type"]).sort(), ["FAQPage", "SoftwareApplication"]);
  assert.deepEqual(blocks.find((b) => b["@type"] === "FAQPage").mainEntity.map((q) => q.name),
    entries.map((e) => e.question));
});

test("answers become plain text that can't close the script", () => {
  const out = withSchema(faq("<h3><button>A &amp; B?</button></h3><div><p>One <b>two</b>.</p>\n<p>&lt;/script&gt; $&amp;</p></div>"));
  const json = /json">([\s\S]*?)<\/script>/.exec(out)[1];
  const [q] = JSON.parse(json).mainEntity;
  assert.equal(q.name, "A & B?");
  assert.equal(q.acceptedAnswer.text, "One two. </script> $&");
});

test("the build stops on a missing question, answer or marker", () => {
  assert.throws(() => withSchema(faq("")), /no questions/);
  assert.throws(() => withSchema(faq("<h3><button>Why?</button></h3> <p></p>")), /no answer to "Why\?"/);
  assert.throws(() => withSchema("<section id=\"faq\"></section>"), /needs one/);
});

test("every accordion button controls its own closed content", () => {
  const buttons = [...html.matchAll(/<button type="button" class="unfold" aria-expanded="false" aria-controls="([\w-]+)">/g)].map((m) => m[1]);
  const folds = [...html.matchAll(/<div class="fold" id="([\w-]+)" hidden="until-found">/g)].map((m) => m[1]);
  assert.equal(buttons.length, html.match(/class="unfold"/g).length);
  assert.equal(new Set(folds).size, 8);
  assert.deepEqual(buttons, folds);
});

test("the example day is rounded the way Quarter rounds it", () => {
  const minutes = (s) => { const [h, m] = s.split(":").map(Number); return h * 60 + m; };
  const quarter = (n) => Math.floor((n + 7.5) / 15) * 15; // as crates/core/src/rounding.rs
  const blocks = (row) => [...html.split(`class="row ${row}"`)[1].split("</div>")[0]
    .matchAll(/--at:(\d+);--for:(\d+)/g)].map((m) => [Number(m[1]), Number(m[2])]);
  const clock = (s) => { const n = minutes(s); return n < 540 ? n + 720 : n; };
  const length = (s) => { const [, h = 0, m] = /^(?:(\d+)h )?(\d+)m$/.exec(s); return h * 60 + Number(m); };
  const rows = [...html.matchAll(/<small>Tracked ([\d:]+) to ([\d:]+)<\/small><\/th><td>([\d:]+) ([AP]M)<\/td><td>([\dhm ]+)<\/td><td>([\dhm ]+)<\/td>/g)]
    .map(([, start, end, from, half, actual, billable]) => {
      assert.equal(half, clock(from) < 720 ? "AM" : "PM");
      assert.equal(length(actual), clock(end) - clock(start));
      return [clock(start), clock(end), clock(from), clock(from) + length(billable)];
    });
  assert.equal(rows.length, 9);
  let tracked = 0, billed = 0, last = 0;
  for (const [start, end, from, to] of rows) {
    assert.equal(from, quarter(start));
    assert.equal(to - from, quarter(end - start));
    assert.ok(from >= last, "billed entries don't overlap");
    last = to;
    tracked += end - start;
    billed += to - from;
  }
  assert.deepEqual([tracked, billed], [419, 420]);
  assert.ok(html.includes("<span>6 h 59 min</span>") && html.includes("<span>7 h</span>"));
  assert.ok(html.includes("<td>6h 59m</td><td>7h 00m</td>"));
  assert.deepEqual(blocks("tracked"), rows.map(([s, e]) => [s - 540, e - s]));
  assert.deepEqual(blocks("billed"), rows.map(([, , s, e]) => [s - 540, e - s]));
  // What the blocks say on phones is what the table says.
  const said = (row, name) => [...html.split(`class="row ${row}"`)[1].split("</div>")[0]
    .matchAll(new RegExp(`data-${name}="([^"]+)"`, "g"))].map((m) => m[1]);
  assert.deepEqual(said("tracked", "time").map(length), rows.map(([s, e]) => e - s));
  assert.deepEqual(said("billed", "time").map(length), rows.map(([, , s, e]) => e - s));
  assert.deepEqual(said("billed", "task"), [...html.matchAll(/<th scope="row">([^<]+) <small>Tracked/g)].map((m) => m[1]));
});

test("Download is offered once up top and once at the end, never on the simulated Mac", () => {
  const links = [...html.matchAll(/<a\b([^>]*)>([\s\S]*?)<\/a>/g)].filter(([, attrs, body]) => /Download/.test(attrs + body));
  assert.equal(links.length, 2);
  for (const [, attrs] of links) assert.match(attrs, /href="https:\/\/github\.com\/artulloss\/quarter\/releases\/latest\/download\/Quarter\.dmg"/);
  assert.ok(html.includes('"downloadUrl": "https://github.com/artulloss/quarter/releases/latest/download/Quarter.dmg"'));
  const mac = html.slice(html.indexOf('id="demo"'), html.indexOf('<video id="reel"'));
  assert.ok(mac.includes('class="menubar"') && mac.includes('class="dock"'));
  assert.doesNotMatch(mac, /<a\b|releases\/latest/);
});

test("the page's styles leave the simulated Mac's own elements alone", () => {
  const read = (name) => readFileSync(new URL(`../src/${name}`, import.meta.url), "utf8");
  const drawn = new Set([...(read("mac.mjs") + read("demo.mjs")).matchAll(/(?:className = |classList\.add\()"([^"]+)"/g)]
    .flatMap((m) => m[1].split(" ")));
  assert.ok(drawn.has("key") && drawn.has("frame"));
  // A selector that is only a class matches inside the Mac too.
  const bare = [...read("page.css").replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{/g)]
    .flatMap((m) => m[1].split(",")).map((s) => /^\.([\w-]+)$/.exec(s.trim())?.[1]).filter(Boolean);
  assert.deepEqual(bare.filter((name) => drawn.has(name)), []);
});
