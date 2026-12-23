// Draws the charts of the overview from the numbers in its table.
(() => {
  const rows = [...document.querySelectorAll("#days tr")].reverse();
  if (rows.length === 0) return;

  const times = rows.map((row) => row.querySelector("time"));
  const labels = times.map((time) => time.textContent);
  const shortDate = new Intl.DateTimeFormat("en", { month: "short", day: "numeric", timeZone: "UTC" });
  const ticks = times.map((time) => shortDate.format(new Date(time.dateTime)));
  const days = rows.map((_, index) => index);
  const last = days.length - 1;
  const axisWidth = 44;
  // Whole numbers only: there are no half players.
  const steps = Array.from({ length: 10 }, (_, power) => [1, 2, 5].map((digit) => digit * 10 ** power)).flat();

  // The canvas cannot read light-dark(), so the browser resolves the colors first.
  function resolve(color) {
    const probe = document.body.appendChild(document.createElement("span"));
    probe.style.color = color;
    const resolved = getComputedStyle(probe).color;
    probe.remove();
    return resolved;
  }

  function draw(element) {
    const column = Number(element.dataset.chart);
    const counts = rows.map((row) => Number(row.cells[column].textContent.replaceAll(",", "")));
    const bar = resolve("var(--color-accent)");
    const today = resolve("color-mix(in srgb, var(--color-accent) 45%, var(--color-page))");
    const text = resolve("var(--color-muted)");
    const line = resolve("var(--color-line)");
    const font = `12px ${getComputedStyle(document.body).fontFamily}`;

    const band = document.createElement("div");
    band.className = "chart-band";
    const tip = document.createElement("div");
    tip.className = "chart-tip";
    const number = tip.appendChild(document.createElement("strong"));
    const date = tip.appendChild(document.createElement("span"));
    band.hidden = tip.hidden = true;

    function point(chart) {
      const day = chart.cursor.left >= 0 ? chart.cursor.idx : null;
      band.hidden = tip.hidden = day == null;
      if (day == null) return;
      number.textContent = counts[day].toLocaleString("en");
      date.textContent = labels[day];
      const center = chart.valToPos(day, "x");
      const width = chart.valToPos(1, "x") - chart.valToPos(0, "x");
      band.style.width = `${width}px`;
      band.style.transform = `translateX(${center - width / 2}px)`;
      // Above the bar, but not beyond the sides of the chart.
      const left = Math.min(Math.max(center - tip.offsetWidth / 2, 0), chart.over.clientWidth - tip.offsetWidth);
      const top = chart.valToPos(counts[day], "y") - tip.offsetHeight - 6;
      tip.style.transform = `translate(${left}px, ${top}px)`;
    }

    return new uPlot(
      {
        width: element.clientWidth,
        height: element.clientHeight,
        padding: [8, 0, 0, 0],
        legend: { show: false },
        cursor: {
          x: false,
          y: false,
          points: { show: false },
          drag: { x: false, y: false },
          sync: { key: "days" },
        },
        scales: {
          x: { time: false, range: () => [-0.5, last + 0.5] },
          y: { range: (_chart, _min, max) => [0, Math.max(max ?? 0, 1) * 1.05] },
        },
        axes: [
          {
            stroke: text,
            font,
            grid: { show: false },
            ticks: { show: false },
            size: 28,
            splits: (chart) => {
              const fitting = Math.max(1, Math.floor((chart.width - axisWidth) / 70));
              const step = Math.ceil(days.length / fitting);
              const dayWidth = (chart.width - axisWidth) / days.length;
              // Labels are centered, so one at the very left would be cut off.
              return days.filter((day) => (last - day) % step === 0 && (day + 0.5) * dayWidth > 22);
            },
            values: (_chart, splits) => splits.map((day) => ticks[day]),
          },
          {
            // On the right, next to the newest days.
            side: 1,
            stroke: text,
            font,
            grid: { stroke: line, width: 1 },
            ticks: { show: false },
            size: axisWidth,
            space: 24,
            incrs: steps,
            values: (_chart, splits) => splits.map((count) => count.toLocaleString("en")),
          },
        ],
        series: [
          {},
          {
            width: 0,
            fill: bar,
            points: { show: false },
            paths: uPlot.paths.bars({
              size: [0.75, 48],
              radius: 0.12,
              disp: { fill: { unit: 3, values: () => days.map((day) => (day === last ? today : bar)) } },
            }),
          },
        ],
        hooks: {
          init: [(chart) => chart.over.append(band, tip)],
          setCursor: [point],
        },
      },
      [days, counts],
      element,
    );
  }

  const elements = [...document.querySelectorAll("[data-chart]")];
  let charts = elements.map(draw);

  const resized = new ResizeObserver(() => {
    charts.forEach((chart, index) => {
      const { clientWidth: width, clientHeight: height } = elements[index];
      if (width !== chart.width || height !== chart.height) chart.setSize({ width, height });
    });
  });
  elements.forEach((element) => resized.observe(element));

  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
    charts.forEach((chart) => chart.destroy());
    charts = elements.map(draw);
  });
})();
