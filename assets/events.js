// Finds events by a part of their name.
(() => {
  const search = document.querySelector("[data-search]");
  if (!search) return;
  const rows = [...document.querySelectorAll("[data-event]")];
  const nothingFound = document.querySelector("[data-nothing-found]");
  const table = rows[0].closest("table");

  function find() {
    const text = search.value.trim().toLowerCase();
    let found = 0;
    for (const row of rows) {
      row.hidden = !row.dataset.event.toLowerCase().includes(text);
      if (!row.hidden) found += 1;
    }
    table.hidden = found === 0;
    nothingFound.hidden = found > 0;
  }

  search.hidden = false;
  search.addEventListener("input", find);
  // The browser may show the page again with the text that was entered.
  addEventListener("pageshow", find);
})();
