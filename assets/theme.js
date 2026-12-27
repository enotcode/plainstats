// The theme of the system, or the one chosen with the button in the header, and the chosen accent color.
// Loaded before the page is drawn, so it does not flash in the wrong colors.
(() => {
  const system = matchMedia("(prefers-color-scheme: dark)");
  const systemTheme = () => (system.matches ? "dark" : "light");
  const DEFAULT_ACCENT = "green";

  function apply() {
    const { dataset } = document.documentElement;
    const theme = localStorage.getItem("theme") ?? systemTheme();
    const accent = window.plainstatsAccent ?? DEFAULT_ACCENT;
    if (dataset.theme === theme && dataset.accent === accent) return;
    dataset.theme = theme;
    dataset.accent = accent;
    document.dispatchEvent(new Event("themechange"));
  }

  apply();
  system.addEventListener("change", apply);
  // Chosen in another tab.
  addEventListener("storage", apply);
  // The browser may show a page as it was before the choice.
  addEventListener("pageshow", apply);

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

    const accents = document.querySelector("[data-accents]");
    if (!accents) return;
    const choices = Array.from(accents.querySelectorAll("input"));
    const check = () => {
      const { accent } = document.documentElement.dataset;
      // A color that does not exist any more looks like the default.
      const chosen = choices.find(choice => choice.value === accent) ?? choices[0];
      chosen.checked = true;
    };
    check();
    accents.hidden = false;
    document.addEventListener("themechange", check);
    let pending = Promise.resolve();
    accents.addEventListener("change", event => {
      const accent = event.target.value;
      const status = document.querySelector("[data-accent-status]");
      status.textContent = "Saving…";
      pending = pending.then(async () => {
        try {
          const response = await fetch("/appearance", {
            method: "POST",
            headers: { "Content-Type": "application/x-www-form-urlencoded" },
            body: new URLSearchParams({ accent }),
          });
          if (!response.ok) throw new Error("save failed");
          window.plainstatsAccent = accent;
          apply();
          status.textContent = "Saved.";
        } catch (_) {
          check();
          status.textContent = "Could not save the color. Please try again.";
        }
      });
    });
  });
})();
