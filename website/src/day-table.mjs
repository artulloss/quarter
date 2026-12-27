// The example day as a table, in a window over the page. The browser's modal
// dialog closes it with Escape, keeps the focus in it and gives it back.
const sheet = document.getElementById("day-table");

document.getElementById("show-day").addEventListener("click", () => sheet.showModal());
sheet.querySelector("button").addEventListener("click", () => sheet.close());

// Beside it: a press that starts in the window, such as selecting text, may end there.
let outside = false;
const beside = (e) => {
  const { left, right, top, bottom } = sheet.getBoundingClientRect();
  return e.target === sheet && (e.clientX < left || e.clientX > right || e.clientY < top || e.clientY > bottom);
};
sheet.addEventListener("pointerdown", (e) => { outside = beside(e); });
sheet.addEventListener("click", (e) => { if (outside && beside(e)) sheet.close(); });
