(() => {
  const nav = document.querySelector('nav[aria-label="Pages"]');
  if (!nav) return;

  const links = Array.from(nav.querySelectorAll(':scope > a'));
  if (links.length < 2) return;

  const menu = document.createElement('details');
  menu.className = 'menu mobile-nav-more';
  const summary = document.createElement('summary');
  summary.textContent = 'More';
  const list = document.createElement('div');
  menu.append(summary, list);

  const compact = window.matchMedia('(max-width: 1023px)');
  let previousWidth = -1;
  let previousCompact;

  function update() {
    const width = nav.clientWidth;
    if (width === previousWidth && compact.matches === previousCompact) return;
    previousWidth = width;
    previousCompact = compact.matches;

    links.forEach(link => nav.append(link));
    menu.remove();
    if (!compact.matches || !width) {
      menu.open = false;
      return;
    }

    const gap = parseFloat(getComputedStyle(nav).columnGap) || 0;
    const widths = links.map(link => link.getBoundingClientRect().width);
    const total = widths.reduce((sum, value) => sum + value, 0) + gap * (links.length - 1);
    if (total <= width) {
      menu.open = false;
      return;
    }

    nav.append(menu);
    let remaining = width - menu.getBoundingClientRect().width;
    let visible = 0;
    for (const linkWidth of widths) {
      if (remaining < linkWidth + gap) break;
      remaining -= linkWidth + gap;
      visible++;
    }
    links.slice(visible).forEach(link => list.append(link));
  }

  new ResizeObserver(update).observe(nav);
  compact.addEventListener('change', update);
  document.fonts.ready.then(() => {
    previousWidth = -1;
    update();
  });
  update();
})();
