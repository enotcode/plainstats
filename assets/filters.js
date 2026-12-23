// Closes an open filter menu with a click elsewhere or the Escape key. The menus work without this.
(() => {
  const open = () => document.querySelector(".menu[open]");

  document.addEventListener("click", (event) => {
    const menu = open();
    if (menu && !menu.contains(event.target)) menu.open = false;
  });

  document.addEventListener("keydown", (event) => {
    const menu = open();
    if (event.key !== "Escape" || !menu) return;
    menu.open = false;
    menu.querySelector("summary").focus();
  });

  // The browser may show the page again as it was left, with the menu open.
  addEventListener("pagehide", () => {
    const menu = open();
    if (menu) menu.open = false;
  });
})();
