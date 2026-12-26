// Only offers what can work with what is typed. The server checks it too.
for (const form of document.querySelectorAll("[data-telegram]")) {
  const { token, chat } = form.elements;
  const update = () => {
    const hasToken = "hasToken" in token.dataset || token.value.trim() !== "";
    form.querySelector('[value="discover"]').disabled = !hasToken;
    form.querySelector('[value="test"]').disabled = !hasToken || !chat.value.trim();
  };
  form.addEventListener("input", update);
  // The dialog resets the form when it is closed.
  form.addEventListener("cleared", () => {
    update();
    // The server drops what was not saved when it shows the page without the dialog.
    // The dialog is also closed for a moment when the page opens it.
    if ("draft" in form.dataset && !form.closest("dialog").open) location.reload();
  });
  update();
}

// Keep the original form controls for submission and for browsers without scripts.
(() => {
  const template = document.querySelector("#choice");
  function choice(label, options, index, change) {
    const menu = template.content.firstElementChild.cloneNode(true);
    const summary = menu.querySelector("summary");
    const list = menu.querySelector("div");
    function select(i) {
      list.children[index].removeAttribute("aria-current");
      index = i;
      list.children[i].setAttribute("aria-current", "true");
      summary.textContent = options[i];
      summary.setAttribute("aria-label", label + ": " + options[i]);
    }
    options.forEach((text, i) => {
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = text;
      button.addEventListener("click", () => {
        select(i);
        change(i);
        menu.open = false;
        summary.focus();
      });
      list.append(button);
    });
    select(index);
    menu.addEventListener("toggle", () => {
      if (!menu.open) return;
      const bounds = summary.getBoundingClientRect();
      list.classList.toggle("above", innerHeight - bounds.bottom < 260 && bounds.top > innerHeight - bounds.bottom);
      list.children[index].scrollIntoView({ block: "nearest" });
    });
    menu.addEventListener("keydown", event => {
      if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
      event.preventDefault();
      menu.open = true;
      const current = Array.from(list.children).indexOf(event.target);
      let next = current < 0 ? index : current + (event.key === "ArrowDown" ? 1 : -1);
      if (event.key === "Home") next = 0;
      if (event.key === "End") next = options.length - 1;
      list.children[(next + options.length) % options.length].focus();
    });
    return menu;
  }

  for (const select of document.querySelectorAll("select")) {
    const options = Array.from(select.options, option => option.text);
    select.before(choice(select.ariaLabel, options, select.selectedIndex, i => select.selectedIndex = i));
    select.hidden = true;
  }

  for (const time of document.querySelectorAll('input[type="time"]')) {
    const parts = time.value.split(":");
    for (const [index, unit] of ["hour", "minute"].entries()) {
      const values = Array.from({ length: index ? 60 : 24 }, (_, i) => String(i).padStart(2, "0"));
      if (index) time.before(":");
      time.before(choice(time.ariaLabel + " " + unit, values, Number(parts[index]), i => {
        parts[index] = values[i];
        time.value = parts.join(":");
      }));
    }
    time.hidden = true;
  }
})();
