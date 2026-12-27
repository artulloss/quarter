// The questions: buttons that open and close the answer that follows them,
// animated in page.css. Closed content is hidden="until-found",
// so the browser's find-in-page still reaches it, and opens it.
for (const button of document.querySelectorAll(".unfold")) {
  const fold = document.getElementById(button.getAttribute("aria-controls"));

  function open() {
    button.setAttribute("aria-expanded", "true");
    fold.hidden = false;
    fold.offsetHeight; // the closed size, for the transition to start from
    fold.classList.add("open");
  }

  async function close() {
    button.setAttribute("aria-expanded", "false");
    fold.classList.remove("open");
    // Reopening cancels these, or finds the fold open again below.
    await Promise.allSettled(fold.getAnimations().map((a) => a.finished));
    if (!fold.classList.contains("open")) fold.setAttribute("hidden", "until-found");
  }

  button.addEventListener("click", () => fold.classList.contains("open") ? close() : open());

  // At once: the browser scrolls to the match right after this.
  fold.addEventListener("beforematch", () => {
    fold.style.transition = "none";
    open();
    fold.offsetHeight;
    fold.style.transition = "";
  });
}
