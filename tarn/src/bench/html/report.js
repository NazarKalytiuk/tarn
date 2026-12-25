"use strict";

const SVG = "http://www.w3.org/2000/svg";
const data = JSON.parse(document.getElementById("data").textContent);
const PERCENTILES = [
  { name: "p50", field: "median_ms", color: "var(--p50)" },
  { name: "p95", field: "p95_ms", color: "var(--p95)" },
  { name: "p99", field: "p99_ms", color: "var(--p99)" },
];

// ---- elements ----

function el(tag, attributes, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes || {})) node.setAttribute(name, value);
  node.append(...present(children));
  return node;
}

/** The parts that are there; a part may be a list of parts. */
const present = (parts) => parts.flat(Infinity).filter((part) => part !== null && part !== undefined);

function svg(tag, attributes, text) {
  const node = document.createElementNS(SVG, tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  if (text !== undefined) node.textContent = text;
  return node;
}

const card = (title, ...children) => el("section", { class: "card" }, el("h3", {}, title), children);

function verdict(passed, text) {
  const icon = el("span", { class: "icon", "aria-hidden": "true" }, passed ? "✓" : "✗");
  return el("span", { class: passed ? "good" : "bad" }, icon, text || (passed ? "Passed" : "Failed"));
}

/** Columns are [title, isNumber]; a cell is text or an element. */
function table(columns, rows) {
  const kind = (index) => ({ class: columns[index][1] ? "num" : "text" });
  const head = el("tr", {}, columns.map(([title], i) => el("th", { scope: "col", ...kind(i) }, title)));
  const body = rows.map((row) => el("tr", {}, row.map((cell, i) => el("td", kind(i), cell))));
  return el("div", { class: "scroll" }, el("table", {}, el("thead", {}, head), el("tbody", {}, body)));
}

const list = (items) => el("ul", {}, items.map((item) => el("li", {}, item)));

// ---- numbers ----

const count = (value) => value.toLocaleString("en-US");
const decimal = (value, digits) =>
  value.toLocaleString("en-US", { minimumFractionDigits: 0, maximumFractionDigits: digits });
const perSecond = (value) => decimal(value, value < 100 ? 1 : 0);
const percentage = (value) => decimal(value, 2) + "%";

function ms(value) {
  if (value === null || value === undefined) return "–";
  const digits = value < 1 ? 3 : value < 10 ? 2 : value < 100 ? 1 : 0;
  return value.toFixed(digits) + " ms";
}

const tickMs = (value) => decimal(value, 3) + " ms";

function time(value) {
  if (value < 1000) return decimal(value, 0) + " ms";
  if (value < 60000) return decimal(value / 1000, 2) + " s";
  const seconds = Math.round(value / 1000);
  return Math.floor(seconds / 60) + "m " + String(seconds % 60).padStart(2, "0") + "s";
}

/** Round steps from 0 to at least `max`. */
function ticks(max, wanted) {
  if (!(max > 0)) return [0, 1];
  const rough = max / wanted;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 5, 10].map((m) => m * power).find((s) => s >= rough * (1 - 1e-9));
  const steps = Math.ceil(max / step - 1e-9);
  return Array.from({ length: steps + 1 }, (_, i) => Number((i * step).toPrecision(12)));
}

// ---- line chart ----

const HEIGHT = 240;
const MARGIN = { top: 22, right: 16, bottom: 26, left: 64 };

/**
 * chart: { label, x: [number], xMax, showX, showY, showTick, dots, noTable,
 *          series: [{ name, color, values: [number | null] }],
 *          marks: [{ x, text }], limits: [{ y, text }] }
 */
function lineChart(chart) {
  const plot = el("div", { class: "plot" });
  const legend = el(
    "div",
    { class: "legend" },
    chart.series.map((s) =>
      el("span", {}, el("span", { class: "key", style: `background:${s.color}` }), s.name),
    ),
  );
  const draw = () => drawLines(plot, chart);
  new ResizeObserver(() => requestAnimationFrame(draw)).observe(plot);
  if (chart.noTable) return [legend, plot];
  const rows = chart.x.map((x, i) => [chart.showX(x), ...chart.series.map((s) => showValue(chart, s, i))]);
  const columns = [[chart.xName, false], ...chart.series.map((s) => [s.name, true])];
  const details = el("details", {}, el("summary", {}, "Data"), table(columns, rows));
  return [chart.series.length > 1 ? legend : null, plot, details];
}

function showValue(chart, series, index) {
  const value = series.values[index];
  return value === null || value === undefined ? "–" : chart.showY(value);
}

function drawLines(plot, chart) {
  const width = plot.clientWidth;
  if (width === 0 || plot.dataset.width === String(width)) return;
  plot.dataset.width = width;
  const right = width - MARGIN.right;
  const bottom = HEIGHT - MARGIN.bottom;
  const limits = chart.limits || [];
  const values = chart.series.flatMap((s) => s.values).filter((v) => v !== null);
  const highest = Math.max(0, ...values, ...limits.map((limit) => limit.y));
  const yTicks = ticks(highest, 4);
  const yMax = yTicks[yTicks.length - 1];
  const xOf = (x) => MARGIN.left + (x / chart.xMax) * (right - MARGIN.left);
  const yOf = (y) => bottom - (y / yMax) * (bottom - MARGIN.top);

  const root = svg("svg", {
    viewBox: `0 0 ${width} ${HEIGHT}`,
    height: HEIGHT,
    role: "img",
    tabindex: "0",
    "aria-label": `${chart.label}. The numbers are in the table below; the arrow keys move along the chart.`,
  });
  for (const tick of yTicks) {
    root.append(svg("line", { class: "grid", x1: MARGIN.left, x2: right, y1: yOf(tick), y2: yOf(tick) }));
    root.append(svg("text", { x: MARGIN.left - 8, y: yOf(tick) + 4, "text-anchor": "end" }, chart.showTick(tick)));
  }
  for (const tick of ticks(chart.xMax, Math.max(2, Math.floor(width / 140)))) {
    if (tick > chart.xMax) continue;
    const anchor = xOf(tick) > right - 24 ? "end" : "middle";
    root.append(svg("text", { x: xOf(tick), y: HEIGHT - 6, "text-anchor": anchor }, chart.showX(tick)));
  }
  let free = 0;
  for (const mark of chart.marks || []) {
    const x = xOf(mark.x);
    root.append(svg("line", { class: "grid", x1: x, x2: x, y1: 4, y2: bottom }));
    // A label that would run into the last one is left to the table.
    if (x + 4 >= free) {
      root.append(svg("text", { x: x + 4, y: 14 }, mark.text));
      free = x + 12 + mark.text.length * 7;
    }
  }
  for (const limit of limits) {
    const y = yOf(limit.y);
    root.append(svg("line", { class: "limit", x1: MARGIN.left, x2: right, y1: y, y2: y }));
    root.append(svg("text", { x: right, y: y - 6, "text-anchor": "end" }, limit.text));
  }
  for (const series of chart.series) {
    let path = "";
    let pen = "M";
    series.values.forEach((value, i) => {
      if (value === null) {
        pen = "M";
        return;
      }
      path += `${pen}${xOf(chart.x[i]).toFixed(1)},${yOf(value).toFixed(1)}`;
      pen = "L";
      const alone = [i - 1, i + 1].every((near) => (series.values[near] ?? null) === null);
      if (chart.dots || alone) {
        const at = { cx: xOf(chart.x[i]), cy: yOf(value) };
        root.append(svg("circle", { class: "dot", r: 4, style: `fill:${series.color}`, ...at }));
      }
    });
    root.append(svg("path", { class: "series", d: path, style: `stroke:${series.color}` }));
  }
  plot.replaceChildren(root);
  addCrosshair(plot, root, chart, { xOf, yOf, right, bottom });
}

function addCrosshair(plot, root, chart, { xOf, yOf, right, bottom }) {
  const line = svg("line", { class: "grid", y1: MARGIN.top, y2: bottom, visibility: "hidden" });
  const dots = chart.series.map((s) =>
    svg("circle", { class: "dot", r: 5, style: `fill:${s.color}`, visibility: "hidden" }),
  );
  root.append(line, ...dots);
  const tip = el("div", { class: "tip", hidden: "" });
  plot.append(tip);
  let shown = -1;

  const show = (index) => {
    shown = index;
    const x = xOf(chart.x[index]);
    line.setAttribute("x1", x);
    line.setAttribute("x2", x);
    line.setAttribute("visibility", "visible");
    chart.series.forEach((series, i) => {
      const value = series.values[index];
      dots[i].setAttribute("visibility", value === null ? "hidden" : "visible");
      if (value === null) return;
      dots[i].setAttribute("cx", x);
      dots[i].setAttribute("cy", yOf(value));
    });
    tip.replaceChildren(
      el("div", { class: "at" }, chart.showX(chart.x[index])),
      ...chart.series.map((series) =>
        el(
          "div",
          {},
          el("span", { class: "key", style: `background:${series.color}` }),
          el("b", {}, showValue(chart, series, index)),
          el("span", { class: "name" }, series.name),
        ),
      ),
    );
    tip.hidden = false;
    const left = x + 12 + tip.offsetWidth > right ? x - 12 - tip.offsetWidth : x + 12;
    tip.style.left = `${Math.max(0, left)}px`;
  };
  const hide = () => {
    shown = -1;
    tip.hidden = true;
    for (const mark of [line, ...dots]) mark.setAttribute("visibility", "hidden");
  };

  root.addEventListener("pointermove", (event) => {
    const at = event.clientX - root.getBoundingClientRect().left;
    let nearest = 0;
    chart.x.forEach((x, i) => {
      if (Math.abs(xOf(x) - at) < Math.abs(xOf(chart.x[nearest]) - at)) nearest = i;
    });
    show(nearest);
  });
  root.addEventListener("pointerleave", hide);
  root.addEventListener("blur", hide);
  root.addEventListener("focus", () => show(0));
  root.addEventListener("keydown", (event) => {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!step) return;
    event.preventDefault();
    show(Math.min(chart.x.length - 1, Math.max(0, shown + step)));
  });
}

// ---- parts of a result ----

const succeeded = (result) => result.total_requests > result.failed;
const labelOf = (result) => (result.test ? `${result.test} › ${result.step_name}` : result.step_name);

function tiles(result) {
  const latency = (field) => (succeeded(result) ? ms(result.latency[field]) : "–");
  const medians = result.runs ? `median of ${result.runs.length} runs` : null;
  const rate = result.rate ? `of ${perSecond(result.rate.target_rps)}/s asked for` : null;
  const all = [
    ["Requests", count(result.total_requests), `in ${time(result.total_duration_ms)}`],
    ["Failed", percentage(result.error_rate), `${count(result.failed)} requests`],
    ["Requests/s", perSecond(result.throughput_rps), medians || rate],
    ["p50", latency("median_ms"), medians],
    ["p95", latency("p95_ms"), medians],
    ["p99", latency("p99_ms"), medians],
  ];
  return el(
    "div",
    { class: "tiles" },
    all.map(([label, value, note]) =>
      el(
        "div",
        { class: "card" },
        el("div", { class: "tile-label" }, label),
        el("div", { class: "tile-value" }, value),
        note ? el("div", { class: "tile-note" }, note) : null,
      ),
    ),
  );
}

/** Limits of the latency as lines of a chart. */
function latencyLimits(gates) {
  return gates
    .map((gate) => [gate, /^latency_(p\d+)_ms$/.exec(gate.name)])
    .filter(([, match]) => match)
    .map(([gate, match]) => ({
      y: Number(gate.expected.replace(/^[<>=\s]+/, "")),
      text: `${match[1]} ${gate.expected} ms`,
    }));
}

function overTime(result) {
  const intervals = result.intervals || [];
  if (intervals.length < 2) {
    const hint = "The run fits into one interval. A shorter --interval shows how it went over time.";
    return card("Over time", el("p", { class: "sub" }, hint));
  }
  let begin = 0;
  const marks = (result.runs ? [] : result.stages || []).map((stage) => {
    const mark = { x: begin, text: `${stage.target_rps}/s` };
    begin += stage.duration_ms;
    return mark;
  });
  const base = {
    x: intervals.map((interval) => interval.start_ms),
    xMax: Math.max(result.total_duration_ms, intervals[intervals.length - 1].start_ms),
    xName: "From",
    showX: time,
    marks,
  };
  const single = (name, field, color) => [
    { name, color, values: intervals.map((interval) => interval[field]) },
  ];
  const cards = [
    card(
      "Latency over time",
      lineChart({
        ...base,
        label: "Latency over time",
        showY: ms,
        showTick: tickMs,
        limits: latencyLimits(result.gates),
        series: PERCENTILES.map(({ name, color }) => ({
          name,
          color,
          values: intervals.map((interval) => interval[`${name}_ms`]),
        })),
      }),
    ),
    card(
      "Requests per second",
      lineChart({
        ...base,
        label: "Requests per second",
        showY: perSecond,
        showTick: (tick) => decimal(tick, 3),
        series: single("Requests per second", "rps", "var(--p50)"),
      }),
    ),
  ];
  if (result.failed > 0) {
    cards.push(
      card(
        "Failed requests",
        lineChart({
          ...base,
          label: "Failed requests in each interval",
          showY: count,
          showTick: (tick) => decimal(tick, 3),
          series: single("Failed", "errors", "var(--bad)"),
        }),
      ),
    );
  }
  return cards;
}

function stages(result) {
  if (!result.stages) return null;
  const failed = result.stages.findIndex((stage) => !stage.passed);
  const kept = result.stages[failed - 1];
  const summary =
    failed < 0
      ? "Every stage passed."
      : kept
        ? `Passed up to ${kept.target_rps}/s.`
        : "No stage passed before the first failure.";
  const rows = result.stages.map((stage) => [
    `${stage.target_rps}/s`,
    count(stage.total_requests),
    percentage(stage.error_rate),
    perSecond(stage.achieved_rps),
    ...PERCENTILES.map(({ field }) => (succeeded(stage) ? ms(stage.latency[field]) : "–")),
    count(stage.late),
    count(stage.dropped),
    verdict(stage.passed),
  ]);
  const columns = ["Requests", "Failed", "Started/s", "p50", "p95", "p99", "Late", "Dropped"];
  const headings = [["Rate", false], ...columns.map((name) => [name, true]), ["Limits", false]];
  // Rates that go up make a curve; the others only a table.
  const rates = result.stages.map((stage) => stage.target_rps);
  const rising = rates.length > 1 && rates.every((rate, i) => i === 0 || rate > rates[i - 1]);
  const chart = rising
    ? lineChart({
        label: "Latency by rate",
        x: rates,
        xMax: rates[rates.length - 1],
        xName: "Rate",
        showX: (rate) => `${perSecond(rate)}/s`,
        showY: ms,
        showTick: tickMs,
        dots: true,
        noTable: true,
        limits: latencyLimits(result.stages[0].gates),
        series: PERCENTILES.map(({ name, field, color }) => ({
          name,
          color,
          values: result.stages.map((stage) => (succeeded(stage) ? stage.latency[field] : null)),
        })),
      })
    : null;
  return card("Latency by stage", el("p", { class: "sub" }, summary), chart, table(headings, rows));
}

function runs(result) {
  if (!result.runs) return null;
  const rows = result.runs.map((run, index) => [
    String(index + 1),
    count(run.total_requests),
    count(run.failed),
    perSecond(run.throughput_rps),
    ms(run.p50_ms),
    ms(run.p95_ms),
    ms(run.p99_ms),
  ]);
  const columns = ["Requests", "Failed", "Requests/s", "p50", "p95", "p99"];
  return card("Runs", table([["Run", false], ...columns.map((name) => [name, true])], rows));
}

function timings(result) {
  if (!succeeded(result)) return null;
  const parts = [
    ["Latency", result.latency],
    // At a fixed rate the latency includes the wait for a free worker.
    ...(result.rate || result.stages ? [["Request alone", result.timings.total]] : []),
    ["Time to first byte", result.timings.ttfb],
    ["Reading the body", result.timings.body_read],
    ...Object.entries(result.server_timings || {}).map(([name, stats]) => [
      name === "outside" ? "Outside the server" : `Server: ${name}`,
      stats,
    ]),
  ];
  const columns = [
    ["min", "min_ms"],
    ["p50", "median_ms"],
    ["p90", "p90_ms"],
    ["p95", "p95_ms"],
    ["p99", "p99_ms"],
    ["p99.9", "p999_ms"],
    ["max", "max_ms"],
  ].filter(([, field]) => parts.some(([, stats]) => stats[field] !== undefined));
  const rows = parts.map(([name, stats]) => [name, ...columns.map(([, field]) => ms(stats[field]))]);
  return card("Where the time goes", table([["", false], ...columns.map(([name]) => [name, true])], rows));
}

function gates(result) {
  if (result.gates.length === 0) return null;
  const rows = result.gates.map((gate) => [
    gate.name,
    gate.expected,
    gate.actual,
    verdict(gate.passed),
  ]);
  return card("Limits", table([["Limit", false], ["Expected", true], ["Actual", true], ["", false]], rows));
}

function answers(result) {
  const codes = Object.entries(result.status_codes);
  return [
    codes.length === 0
      ? null
      : card(
          "Status codes",
          table([["Code", false], ["Responses", true]], codes.map(([code, n]) => [code, count(n)])),
        ),
    result.errors.length === 0 ? null : card("Errors", list(result.errors)),
  ];
}

function details(result) {
  return [
    result.stopped ? card("Stopped early", el("p", { class: "sub" }, result.stopped)) : null,
    tiles(result),
    stages(result),
    overTime(result),
    gates(result),
    timings(result),
    runs(result),
    answers(result),
    result.teardown_errors ? card("Teardown failures", list(result.teardown_errors)) : null,
  ];
}

// ---- parts of a report ----

function comparison(compared) {
  if (!compared) return null;
  const value = (metric, number) =>
    metric.name.endsWith("_ms") ? ms(number) : decimal(number, 2);
  const rows = compared.steps.flatMap((step) =>
    step.metrics.map((metric, index) => [
      index === 0 ? labelOf(step) : "",
      metric.name,
      value(metric, metric.before),
      value(metric, metric.after),
      metric.change_percent === null
        ? "–"
        : (metric.change_percent > 0 ? "+" : "") + percentage(metric.change_percent),
      metric.regressed ? verdict(false, "Worse") : "",
    ]),
  );
  const headings = [["Step", false], ["Metric", false], ["Before", true], ["Now", true], ["Change", true], ["", false]];
  const notes = [
    ...compared.steps.flatMap((step) => (step.notes || []).map((note) => `${labelOf(step)}: ${note}`)),
    ...compared.missing_in_baseline.map((step) => `Not in the baseline: ${step}`),
    ...compared.missing_in_run.map((step) => `Only in the baseline: ${step}`),
  ];
  return card(
    `Compared with ${compared.baseline}`,
    table(headings, rows),
    notes.length === 0 ? null : list(notes),
  );
}

function overview(report) {
  const row = (label, result) => [
    label,
    count(result.total_requests),
    percentage(result.error_rate),
    perSecond(result.throughput_rps),
    ...PERCENTILES.map(({ field }) => (succeeded(result) ? ms(result.latency[field]) : "–")),
    verdict(result.passed),
  ];
  const names = ["Requests", "Failed", "Requests/s", "p50", "p95", "p99"];
  const headings = [["Step", false], ...names.map((name) => [name, true]), ["", false]];
  const files = new Set(report.steps.map((step) => step.file));
  const label = (step) => (files.size > 1 ? `${step.file}: ${labelOf(step)}` : labelOf(step));
  return card("Steps", table(headings, report.steps.map((step) => row(label(step), step))));
}

function scenarios(report) {
  if (!report.scenarios) return null;
  const rows = report.scenarios.map((scenario) => [
    scenario.name,
    count(scenario.weight),
    count(scenario.runs),
    count(scenario.failed),
    ...PERCENTILES.map(({ field }) => (scenario.completed > 0 ? ms(scenario.latency[field]) : "–")),
  ]);
  const names = ["Weight", "Runs", "Failed", "p50", "p95", "p99"];
  const headings = [["Scenario", false], ...names.map((name) => [name, true])];
  const problems = report.scenarios.flatMap((s) => (s.cleanup_errors || []).map((e) => `${s.name}: ${e}`));
  return [
    card("Scenarios", table(headings, rows)),
    problems.length === 0 ? null : card("Clean-up failures", list(problems)),
  ];
}

function header(title, sub, passed, interrupted) {
  const state = interrupted ? " Interrupted: the numbers are for what was measured until then." : "";
  return el(
    "header",
    {},
    el("h1", {}, title),
    sub ? el("p", { class: "sub" }, sub) : null,
    el("p", { class: "verdict" }, verdict(passed), state),
  );
}

function singleReport(result) {
  const passed = result.passed && (!result.comparison || result.comparison.passed);
  const sub = `${result.method} ${result.url} · ${result.file} · ${result.concurrency} concurrent`;
  return [
    header(labelOf(result), sub, passed, result.interrupted),
    comparison(result.comparison),
    details(result),
  ];
}

function fullReport(report) {
  const problems = report.errors.map((error) => {
    const at = [error.file, error.test, error.step_name].filter(Boolean).join(" › ");
    return `${at}: ${error.message}`;
  });
  const skipped = report.skipped.map((step) => `${step.file}: ${labelOf(step)}: ${step.reason}`);
  const title = report.scenarios
    ? report.scenarios.map((scenario) => scenario.name).join(", ")
    : "Tarn benchmark";
  const several = report.steps.length + (report.total ? 1 : 0) > 0;
  return [
    header(title, null, report.passed, report.interrupted),
    problems.length === 0 ? null : card("Could not be benchmarked", list(problems)),
    comparison(report.comparison),
    several ? overview(report) : null,
    scenarios(report),
    report.total ? [el("h2", {}, "All requests"), details(report.total)] : null,
    report.steps.map((step) => [
      el("h2", {}, labelOf(step)),
      el("p", { class: "sub" }, `${step.method} ${step.url} · ${step.file}`),
      details(step),
    ]),
    report.teardown_errors ? card("Teardown failures", list(report.teardown_errors)) : null,
    skipped.length === 0 ? null : card("Not benchmarked", list(skipped)),
  ];
}

const page = data.steps ? fullReport(data) : singleReport(data);
document.getElementById("report").append(...present(page));
document.title = `${document.querySelector("h1").textContent} · Tarn benchmark`;
