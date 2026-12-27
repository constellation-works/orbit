// One button folds a page's filters on a phone. Above 760px the button is not
// shown and nothing is hidden: the styles in components.css hide the marked
// controls only at that width and below, and only while the fold is closed.
//
// The page marks each control with `data-fold-region` and an id, also the ones
// it renders again on a read, and tells the fold what is set.
import { el } from './common.js';

/// The fold of one page. `host` holds its button and every marked control and
/// carries the state, so a page that redraws them keeps the fold as it was.
function createFilterFold(host) {
  let text = "Filters";
  let open = false;
  const paint = (button) => {
    button.setAttribute("aria-expanded", String(open));
    button.firstElementChild.textContent = text;
  };
  const paintAll = () => host.querySelectorAll(".filter-fold").forEach(paint);
  const setOpen = (next) => {
    open = next;
    host.dataset.fold = open ? "open" : "closed";
    paintAll();
  };
  setOpen(false);
  // Leaving the page hides the host or one of its ancestors, which the observer
  // reports as a change of size. The fold is then closed when the page opens again.
  new ResizeObserver(() => {
    if (open && !host.getClientRects().length) setOpen(false);
  }).observe(host);
  return {
    /// A button for the controls with the ids in `regions`. A page that redraws
    /// the place where the button stands asks for a new one each time.
    button(regions) {
      const button = el("button", { class: "chip filter-fold", type: "button", "aria-controls": regions.join(" ") }, [
        el("span", { class: "chip-label" }),
      ]);
      button.addEventListener("click", () => setOpen(!open));
      paint(button);
      return button;
    },
    /// `parts` are the settings that limit or shape the page, in the words of
    /// its controls. The whole text is the button's accessible name.
    summarize(parts) {
      const next = parts.length ? `Filters: ${parts.join(", ")}` : "Filters";
      if (next === text) return;
      text = next;
      paintAll();
    },
  };
}

export { createFilterFold };
