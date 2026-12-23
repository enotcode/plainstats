// Keeps the page of an event consistent with its breakdown, which is loaded separately.
(() => {
  // The other filters should keep the parameter that was chosen.
  document.addEventListener("htmx:afterSettle", () => {
    const by = document.querySelector("#breakdown[data-by]")?.dataset.by;
    if (!by) return;
    for (const link of document.querySelectorAll('[aria-label="Filters"] a')) {
      const address = new URL(link.href);
      address.searchParams.set("by", by);
      link.href = address;
    }
  });

  const failed = () => {
    document.querySelector("#breakdown [data-status]").textContent = "Counting failed. Reload the page to try again.";
  };
  document.addEventListener("htmx:responseError", failed);
  document.addEventListener("htmx:sendError", failed);
})();
