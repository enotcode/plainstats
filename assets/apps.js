// Dialogs and copy buttons of the app pages. Without JavaScript, the server opens the dialogs.
(() => {
  function open(dialog) {
    // Opened by the server, it is not modal yet.
    if (dialog.open) dialog.close();
    dialog.showModal();
  }

  for (const link of document.querySelectorAll("[data-opens]")) {
    const dialog = document.getElementById(link.dataset.opens);
    link.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey) return;
      event.preventDefault();
      open(dialog);
    });
  }

  for (const dialog of document.querySelectorAll("dialog")) {
    if (dialog.open) open(dialog);
    // What was typed and then canceled does not come back.
    dialog.addEventListener("close", () => dialog.querySelector("form").reset());
  }
  // So a dialog or message does not come back when the page is loaded again.
  if (location.search) history.replaceState(null, "", location.pathname);

  for (const button of document.querySelectorAll("[data-copy]")) {
    button.hidden = false;
    button.addEventListener("click", async () => {
      try {
        // Browsers only allow this with HTTPS or on localhost.
        await navigator.clipboard.writeText(button.dataset.copy);
        button.textContent = "Copied";
      } catch {
        getSelection().selectAllChildren(button.previousElementSibling);
        button.textContent = "Selected";
      }
      setTimeout(() => (button.textContent = "Copy"), 2000);
    });
  }
})();
