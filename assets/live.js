// Keeps the page small while it stays open: otherwise, it would grow with every new event.
(() => {
  const MAX_ROWS = 500;
  const list = document.querySelector("[data-live]");
  if (!list) return;

  new MutationObserver(() => {
    const rows = [...list.querySelectorAll(":scope > .event, :scope > [data-skipped]")];
    for (const row of rows.slice(MAX_ROWS)) {
      // Someone may be reading it. It is removed after it was closed.
      if (!row.querySelector("details[open]")) row.remove();
    }
  }).observe(list, { childList: true });
})();
