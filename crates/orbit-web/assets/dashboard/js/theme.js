// Run before the stylesheet so a remembered theme applies on first paint.
(() => {
  const key = "orbit.dashboard.theme";
  const root = document.documentElement;
  const scheme = document.querySelector('meta[name="color-scheme"]');
  let choice = "dark";

  function remember() {
    try {
      localStorage.setItem(key, choice);
    } catch {
      // Storage may be disabled. The choice still holds for this tab.
    }
  }

  try {
    const saved = localStorage.getItem(key);
    if (saved === "light" || saved === "dark") {
      choice = saved;
    } else if (saved === "system") {
      // An earlier dashboard offered System. Keep the theme the system shows now.
      choice = matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
      remember();
    }
  } catch {
    // Storage may be disabled. The button still works for this tab.
  }

  function applyTheme() {
    if (root.dataset.theme === choice) return;
    root.dataset.theme = choice;
    scheme.content = choice;
    document.dispatchEvent(new Event("orbit:theme-change"));
  }

  // The name says what a press does. The button has no native tooltip (STD-07 R41).
  function describe(toggle) {
    const target = choice === "dark" ? "light" : "dark";
    toggle.setAttribute("aria-label", `Switch to ${target} theme`);
  }

  applyTheme();
  document.addEventListener("DOMContentLoaded", () => {
    const toggle = document.getElementById("dashboard-theme");
    describe(toggle);
    toggle.addEventListener("click", () => {
      choice = choice === "dark" ? "light" : "dark";
      applyTheme();
      remember();
      describe(toggle);
    });
  });
})();
