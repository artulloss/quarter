// The shortcut's launch: ⌘ and ⇧ light up and press the Task Picker in (page.css),
// Space sends their light across to it, and it springs back where the light lands.
// The light then runs around the window while Quarter downloads (page.css).
//
// Only the picture of the Task Picker ever moves: nothing may transform
// Quarter's own windows. Everything here is transform and opacity, started up
// front with delays, so it stays smooth while the app loads.

const EASE_OUT = "cubic-bezier(.23, 1, .32, 1)";
export const EASE_IN_OUT = "cubic-bezier(.77, 0, .175, 1)";
/** A spring (0.6 s, bounce 0.3) let go with some speed, so that it overshoots. */
const SPRING = "linear(0, .391, .69, .905, 1.049, 1.137, 1.18, 1.192, 1.183, 1.162, 1.135, 1.106, 1.079, 1.055, " +
  "1.035, 1.02, 1.008, 1, .995, .992, .991, .991, .992, .993, 1)";

const PRESS = 120; // the press before the light lands
const FLIGHT = 460;
const GATHER = 260; // the three keys' lights become one, already on their way
const TRAIL = 18; // copies of the light, each a little behind and fainter

const onScreen = (el) => {
  const { top, bottom, width } = el.getBoundingClientRect();
  return width > 0 && bottom > 0 && top < innerHeight;
};

/**
 * Plays the launch on `still` (the picture) and `light` (behind it). `from` is
 * where the light starts, if the visitor used the keys or the line of text.
 */
export function launch({ still, light, from, calm }) {
  if (calm) return land(still, light, 0, true);
  if (from && onScreen(from)) {
    fly(from, still, light);
    return land(still, light, FLIGHT, false);
  }
  // Started from further down the page: wait until the Mac scrolls into view.
  const observer = new IntersectionObserver((entries) => {
    if (!entries.some((e) => e.isIntersecting)) return;
    observer.disconnect();
    if (!still.hidden) land(still, light, PRESS, false);
  }, { threshold: 0.6 });
  observer.observe(still);
}

/** The light drops from the keys, ahead of the page's scrolling, and sweeps in
 *  along the window's top edge. It runs on around the window the same way.
 *  Each key gives its own light, and they run together on the way: gathering
 *  them first would hold up the launch. */
function fly(from, still, light) {
  const a = from.getBoundingClientRect(), b = still.getBoundingClientRect();
  const x = a.left + a.width / 2, y = a.top + a.height / 2;
  const dx = b.left + b.width / 2 - x, dy = b.top - y;
  light.style.setProperty("--way", dx < 0 ? -1 : 1);

  function shoot(size, opacity, delay = 0) {
    const spark = document.createElement("div"), glow = document.createElement("i");
    spark.className = "spark";
    spark.ariaHidden = "true";
    // On the page, not the window: it stays on course while the page scrolls.
    spark.style.left = `${x + scrollX}px`;
    spark.style.top = `${y + scrollY}px`;
    spark.append(glow);
    document.body.append(spark);
    const timing = { duration: FLIGHT, delay, fill: "both" };
    spark.animate({ transform: ["none", `translateX(${dx}px)`] }, { ...timing, easing: EASE_IN_OUT });
    glow.animate({ transform: [`scale(${size})`, `translateY(${dy}px) scale(${size})`] }, { ...timing, easing: EASE_OUT });
    glow.animate(opacity, timing).onfinish = () => spark.remove();
    return spark;
  }

  for (let i = 0; i < TRAIL; i++) {
    const seen = i ? 0.35 * (1 - i / TRAIL) : 1;
    shoot(1 - i / TRAIL * 0.7, { opacity: [0, seen, seen, 0], offset: [0, 0.15, 0.9, 1] }, i * 5);
  }
  for (const key of from.querySelectorAll("[data-key]")) {
    const k = key.getBoundingClientRect();
    shoot(0.6, { opacity: [1, 1, 0], offset: [0, 0.45, 0.65] }).animate(
      { translate: [`${k.left + k.width / 2 - x}px ${k.top + k.height / 2 - y}px`, "0px 0px"] },
      { duration: GATHER, easing: EASE_IN_OUT, fill: "both" },
    );
  }
}

/** After `delay` ms, the window springs back and light washes over the wallpaper. */
function land(still, light, delay, calm) {
  light.style.setProperty("--land", `${delay}ms`);
  light.dataset.lit = "";
  if (calm) return;
  const spring = 750, duration = delay + spring;
  const pressed = 0.955, now = getComputedStyle(still).scale;
  still.animate([
    { scale: now === "none" ? 1 : now, easing: EASE_OUT },
    { scale: pressed, offset: Math.min(delay, PRESS) / duration },
    { scale: pressed, offset: delay / duration, easing: SPRING },
    { scale: 1 },
  ], duration);
  light.querySelector(".wave").animate(
    { transform: ["scale(.15)", "scale(2.6)"], opacity: [1, 0] },
    { duration: 1300, delay, easing: EASE_OUT },
  );
}
