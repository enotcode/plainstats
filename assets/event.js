// Keeps the page of an event consistent with its breakdown, which is loaded separately.
(() => {
  // The other filters should keep the parameter and the order that were chosen.
  document.addEventListener("htmx:afterSettle", () => {
    const chosen = document.querySelector("#breakdown[data-by]")?.dataset;
    if (!chosen?.by) return;
    for (const link of document.querySelectorAll('[aria-label="Filters"] a')) {
      const address = new URL(link.href);
      address.searchParams.set("by", chosen.by);
      address.searchParams.set("order", chosen.order);
      link.href = address;
    }
  });

  const failed = () => {
    document.querySelector("#breakdown [data-status]").textContent = "Counting failed. Reload the page to try again.";
  };
  document.addEventListener("htmx:responseError", failed);
  document.addEventListener("htmx:sendError", failed);
})();
