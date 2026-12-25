// Says so if the part of a page that is loaded separately does not arrive.
(() => {
  const failed = (event) => {
    const part = event.detail.target ?? document;
    part.querySelector("[data-status]").textContent = "Counting failed. Reload the page to try again.";
  };
  document.addEventListener("htmx:responseError", failed);
  document.addEventListener("htmx:sendError", failed);
})();
