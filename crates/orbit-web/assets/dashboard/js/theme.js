// Run before the stylesheet so a remembered theme applies on first paint.
(() => {
  const key = "orbit.dashboard.theme";
  const system = matchMedia("(prefers-color-scheme: light)");
  const root = document.documentElement;
  const scheme = document.querySelector('meta[name="color-scheme"]');
  let choice = "dark";

  try {
    const saved = localStorage.getItem(key);
    if (saved === "dark" || saved === "light" || saved === "system") choice = saved;
  } catch {
    // Storage may be disabled. The picker still works for this tab.
  }

  function applyTheme() {
    const active = choice === "system" ? (system.matches ? "light" : "dark") : choice;
    if (root.dataset.theme === active) return;
    root.dataset.theme = active;
    scheme.content = active;
    document.dispatchEvent(new Event("orbit:theme-change"));
  }

  applyTheme();
  system.addEventListener("change", () => {
    if (choice === "system") applyTheme();
  });
  document.addEventListener("DOMContentLoaded", () => {
    const picker = document.getElementById("dashboard-theme");
    picker.querySelector(`input[value="${choice}"]`).checked = true;
    picker.addEventListener("change", (event) => {
      choice = event.target.value;
      applyTheme();
      try {
        localStorage.setItem(key, choice);
      } catch {
        // Keep the current selection even when storage is unavailable.
      }
    });
  });
})();
