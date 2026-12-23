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
    dialog.addEventListener("close", () => {
      const form = dialog.querySelector("form");
      form.reset();
      form.dispatchEvent(new Event("cleared"));
    });
  }
  // The browser may show the page again as it was left, after the form was sent.
  addEventListener("pageshow", (event) => {
    if (event.persisted) location.reload();
  });
  // So a dialog or message does not come back when the page is loaded again.
  if (location.search) history.replaceState(null, "", location.pathname);

  // The server checks what is typed. Without an answer, it does so when the form is sent.
  for (const form of document.querySelectorAll("[data-check]")) {
    const fields = [...form.querySelectorAll("input")];
    const touched = new Set();
    let latest = 0;
    let waiting;
    let isSending = false;

    function show(field, error, hint) {
      const message = document.getElementById(field.getAttribute("aria-describedby"));
      message.textContent = error || hint;
      message.toggleAttribute("data-error", Boolean(error));
      if (error) field.setAttribute("aria-invalid", "true");
      else field.removeAttribute("aria-invalid");
    }

    async function check() {
      clearTimeout(waiting);
      const number = ++latest;
      const address = new URL(form.dataset.check, location.origin);
      for (const field of fields) address.searchParams.set(field.name, field.value);
      const answer = await (await fetch(address)).json();
      // Something else was typed in the meantime.
      if (number !== latest) return null;
      for (const field of fields) {
        if (touched.has(field)) show(field, answer.errors[field.name], answer.hints[field.name]);
      }
      return answer;
    }

    for (const field of fields) {
      field.addEventListener("input", () => {
        touched.add(field);
        latest += 1;
        clearTimeout(waiting);
        // An error should not appear before a word is finished, but disappear quickly.
        waiting = setTimeout(() => check().catch(() => {}), field.ariaInvalid ? 150 : 600);
      });
      field.addEventListener("change", async () => {
        const answer = await check().catch(() => null);
        if (answer && field.name === "store_url") field.value = answer.store_url;
      });
    }

    form.addEventListener("submit", async (event) => {
      if (event.submitter?.formMethod === "dialog") return;
      event.preventDefault();
      // After a double click, there should not be two apps.
      if (isSending) return;
      isSending = true;
      fields.forEach((field) => touched.add(field));
      const answer = await check().catch(() => null);
      // Canceled in the meantime.
      if (!form.closest("dialog").open) {
        isSending = false;
        return;
      }
      const wrong = answer && fields.find((field) => answer.errors[field.name]);
      if (!wrong) return form.submit();
      isSending = false;
      wrong.focus();
    });

    form.addEventListener("cleared", () => {
      clearTimeout(waiting);
      latest += 1;
      touched.clear();
      fields.forEach((field) => show(field, "", ""));
    });
  }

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
