// The two examples show their point once, as they scroll into view: tracked time
// settles on the quarter hours that are billed, and lunch is cut out of a timer.
// The page holds the finished pictures. They are only taken back to their start
// while out of sight, and not with reduced motion.
import { EASE_IN_OUT } from "./launch.mjs";

/** Holds `animations` at their first frame until `el` is well in view. */
function playWhenSeen(el, animations, threshold = 0.5) {
  for (const a of animations) a.pause();
  const observer = new IntersectionObserver((entries) => {
    if (!entries.some((e) => e.isIntersecting)) return;
    observer.disconnect();
    for (const a of animations) a.play();
  }, { threshold, rootMargin: "0px 0px -15%" });
  observer.observe(el);
  return observer;
}

/** Whether the day runs down the page (page.css). */
const upright = matchMedia("(max-width: 599px)");

/** Each billed block starts as long and as late as the time that was tracked. */
function settle(row, tracked) {
  const time = (el) => ["--at", "--for"].map((name) => Number(el.style.getPropertyValue(name)));
  const down = upright.matches;
  const animations = [...row.children].map((block, i) => {
    const [at, length] = time(block), [from, was] = time(tracked.children[i]);
    // Upright blocks hold text, which scaling would squash: they change height.
    const quarters = (n) => `calc(${n / 15} * var(--quarter))`;
    const frames = down
      ? { top: [quarters(from), quarters(at)], height: [quarters(was), quarters(length)] }
      : { transform: [`translateX(${(from - at) / length * 100}%) scaleX(${was / length})`, "none"], transformOrigin: ["left", "left"] };
    return block.animate(frames, { duration: 500, delay: i * 40, easing: EASE_IN_OUT, fill: "backwards" });
  });
  // Upright, the row can be taller than the screen: a quarter of it is enough.
  const observer = playWhenSeen(row, animations, down ? 0.25 : 0.5);
  // Turned the other way, the frames no longer fit: show the finished picture.
  upright.addEventListener("change", () => {
    observer.disconnect();
    for (const a of animations) a.cancel();
  }, { once: true });
}

/** The bar starts whole: two covers over the gap draw back to its ends. */
function cut(bar) {
  const gap = bar.querySelector(".gone");
  playWhenSeen(bar, ["left", "right"].map((side) => {
    const cover = document.createElement("i");
    cover.className = `cover ${side}`;
    cover.style.cssText = gap.style.cssText;
    bar.append(cover);
    const drawBack = cover.animate(
      { transform: ["none", "scaleX(0)"] },
      { duration: 400, delay: 300, easing: EASE_IN_OUT, fill: "both" },
    );
    drawBack.onfinish = () => cover.remove();
    return drawBack;
  }));
}

const below = (el) => el.getBoundingClientRect().top >= innerHeight;

if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
  const billed = document.querySelector(".day .billed"), after = document.querySelector(".bar:has(.gone)");
  if (below(billed)) settle(billed, document.querySelector(".day .tracked"));
  if (below(after)) cut(after);
}
