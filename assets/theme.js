// The theme of the system, or the one chosen with the button in the header.
// Loaded before the page is drawn, so it does not flash in the wrong colors.
(() => {
  const system = matchMedia("(prefers-color-scheme: dark)");
  const systemTheme = () => (system.matches ? "dark" : "light");

  function apply() {
    const theme = localStorage.getItem("theme") ?? systemTheme();
    if (document.documentElement.dataset.theme === theme) return;
    document.documentElement.dataset.theme = theme;
    document.dispatchEvent(new Event("themechange"));
  }

  apply();
  system.addEventListener("change", apply);
  // Chosen in another tab.
  addEventListener("storage", apply);

  document.addEventListener("DOMContentLoaded", () => {
    const button = document.querySelector("[data-theme-switch]");
    button.hidden = false;
    button.addEventListener("click", () => {
      const theme = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
      // Back to the theme of the system: follow it again when it changes.
      if (theme === systemTheme()) localStorage.removeItem("theme");
      else localStorage.setItem("theme", theme);
      apply();
    });
  });
})();
