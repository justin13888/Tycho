"use strict";
// Draws every chart as plain SVG. Days are integers: days since 1970-01-01.

const $ = (selector, root = document) => root.querySelector(selector);
const css = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();
const iso = (day) => new Date(day * 864e5).toISOString().slice(0, 10);
const full = new Intl.NumberFormat("en-US");
const short = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });
const number = (n) => (n == null ? "n/a" : full.format(n));

function el(name, attributes = {}, ...children) {
  const node = document.createElement(name);
  for (const [key, value] of Object.entries(attributes)) {
    if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
    else if (value != null) node.setAttribute(key, value);
  }
  node.append(...children.filter((c) => c != null));
  return node;
}

function svg(name, attributes = {}, text) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
  if (text != null) node.textContent = text;
  return node;
}

function swatch(color) {
  const key = el("i", { class: "key" });
  key.style.background = css(color);
  return key;
}

function ticks(min, max, count = 5) {
  const raw = (max - min) / count || 1;
  const power = 10 ** Math.floor(Math.log10(raw));
  const step = Math.max(1, [1, 2, 5, 10].find((m) => m * power >= raw) * power);
  const out = [];
  for (let v = Math.ceil(min / step) * step; v <= max + step / 1e6; v += step) out.push(v);
  return out;
}

function dayTicks(from, to, width) {
  const most = Math.max(3, Math.floor(width / 90));
  const date = (day) => new Date(day * 864e5);
  const span = to - from;
  if (span <= 45) {
    const step = Math.max(1, Math.ceil(span / most));
    const out = [];
    for (let day = Math.ceil(from); day <= to; day += step) out.push([day, iso(day).slice(5)]);
    return out;
  }
  const months = [1, 2, 3, 6, 12, 24, 36, 60, 120].find((m) => span / (m * 30.4) <= most) || 240;
  const out = [];
  let year = date(from).getUTCFullYear();
  let month = months >= 12 ? 0 : date(from).getUTCMonth();
  if (months >= 12) year -= year % (months / 12);
  else month -= month % months;
  for (;;) {
    const day = Date.UTC(year, month, 1) / 864e5;
    if (day > to) return out;
    const name = date(day).toLocaleString("en-US", { month: "short", timeZone: "UTC" });
    const y = date(day).getUTCFullYear();
    if (day >= from) out.push([day, months >= 12 ? String(y) : date(day).getUTCMonth() === 0 ? String(y) : name]);
    month += months;
  }
}

function save(name, content, type) {
  const url = URL.createObjectURL(content instanceof Blob ? content : new Blob([content], { type }));
  el("a", { href: url, download: name }).click();
  setTimeout(() => URL.revokeObjectURL(url), 10000);
}

function savePng(name, drawing) {
  const text = new XMLSerializer().serializeToString(drawing);
  const url = URL.createObjectURL(new Blob([text], { type: "image/svg+xml" }));
  const image = new Image();
  image.onload = () => {
    const canvas = el("canvas", { width: image.width * 2, height: image.height * 2 });
    canvas.getContext("2d").drawImage(image, 0, 0, canvas.width, canvas.height);
    URL.revokeObjectURL(url);
    canvas.toBlob((blob) => save(name, blob));
  };
  image.src = url;
}

const cell = (value) => {
  let text = String(value ?? "");
  if (typeof value !== "number" && /^[=+\-@]/.test(text)) text = "'" + text; // no spreadsheet formulas
  return /[",\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
};

/**
 * One card with a chart. `build(from, to, width)` returns what to draw:
 *   {svg(tools), rows: [header, ...rows], legend: [[label, color]], note}
 */
const charts = [];
function card(parent, title, build) {
  const box = el("div", { class: "chart" });
  const legend = el("div", { class: "legend" });
  const note = el("p", { class: "note" });
  const table = el("div", { class: "data", hidden: "" });
  const file = () => (document.title + " " + title).toLowerCase().replace(/[^a-z0-9]+/g, "-");
  let current;
  const exported = () => {
    const copy = current.drawing.cloneNode(true);
    copy.querySelectorAll(".hover").forEach((n) => n.remove());
    const [w, h] = [current.width, current.height];
    const items = current.legend.length > 1 ? current.legend : [];
    const top = items.length ? 58 : 36;
    copy.setAttribute("viewBox", `0 ${-top} ${w} ${h + top}`);
    copy.setAttribute("width", w);
    copy.setAttribute("height", h + top);
    copy.prepend(svg("rect", { x: 0, y: -top, width: w, height: h + top, fill: css("--surface") }));
    const heading = `${document.title.replace(" · Tycho", "")}: ${title}`;
    copy.append(svg("text", { x: 12, y: 24 - top, fill: css("--text"), "font-size": 16, "font-weight": 600 }, heading));
    let x = 12;
    for (const [label, color] of items) {
      copy.append(svg("rect", { x, y: 37 - top, width: 10, height: 10, rx: 3, fill: css(color) }));
      copy.append(svg("text", { x: x + 15, y: 46 - top, fill: css("--text"), "font-size": 12 }, label));
      x += 32 + label.length * 7;
    }
    return copy;
  };
  const fillTable = () => {
    const [head, ...rows] = current.rows;
    const line = (row, tag) =>
      el("tr", {}, ...row.map((v) => el(tag, { class: typeof v === "number" ? "n" : null }, typeof v === "number" ? number(v) : String(v ?? ""))));
    table.replaceChildren(el("table", {}, el("thead", {}, line(head, "th")), el("tbody", {}, ...rows.slice(-1000).reverse().map((r) => line(r, "td")))));
  };
  const button = (label, action) => el("button", { type: "button", onclick: action }, label);
  const toggle = button("Table", () => {
    table.hidden = !table.hidden;
    toggle.setAttribute("aria-pressed", String(!table.hidden));
    if (!table.hidden) fillTable();
  });
  parent.append(
    el("section", { class: "card" }, el("h2", {}, title), note, legend, box, table,
      el("div", { class: "row tools" }, toggle,
        button("SVG", () => save(file() + ".svg", new XMLSerializer().serializeToString(exported()), "image/svg+xml")),
        button("PNG", () => savePng(file() + ".png", exported())),
        button("CSV", () => save(file() + ".csv", current.rows.map((r) => r.map(cell).join(",")).join("\n") + "\n", "text/csv")))),
  );
  const draw = () => {
    const width = Math.max(300, Math.round(box.clientWidth));
    current = build(width);
    current.width = width;
    legend.replaceChildren(...(current.legend.length > 1 ? current.legend.map(([label, color]) => el("span", {}, swatch(color), label)) : []));
    note.textContent = current.note || "";
    note.hidden = !current.note;
    current.drawing.setAttribute("aria-label", title);
    box.replaceChildren(current.drawing);
    if (current.hover) attachHover(box, current);
    if (!table.hidden) fillTable();
  };
  charts.push(draw);
  draw();
}

function attachHover(box, chart) {
  const tip = el("div", { class: "tip", hidden: "" });
  const marks = svg("g", { class: "hover" });
  chart.drawing.append(marks);
  box.append(tip);
  const hide = () => { tip.hidden = true; marks.replaceChildren(); };
  const show = (x) => {
    const found = chart.hover(x, marks);
    if (!found) return hide();
    tip.replaceChildren(el("div", {}, el("strong", {}, found.title)),
      ...found.rows.map(([label, value, color]) => el("div", {}, color ? swatch(color) : null, label, el("b", {}, value))));
    tip.hidden = false;
    const left = found.x + 14 + tip.offsetWidth > chart.width ? found.x - 14 - tip.offsetWidth : found.x + 14;
    tip.style.left = Math.max(0, left) + "px";
    tip.style.top = "12px";
  };
  chart.drawing.addEventListener("pointermove", (e) => show(((e.clientX - box.getBoundingClientRect().left) * chart.width) / box.clientWidth));
  chart.drawing.addEventListener("pointerleave", hide);
  let at = chart.width / 2;
  chart.drawing.setAttribute("tabindex", "0");
  chart.drawing.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    at = Math.min(chart.width, Math.max(0, at + (e.key === "ArrowLeft" ? -8 : 8)));
    show(at);
  });
  chart.drawing.addEventListener("blur", hide);
}

/** Axes and scales shared by line and bar charts. */
function frame(width, height, [x0, x1], [y0, y1], options = {}) {
  const drawing = svg("svg", {
    viewBox: `0 0 ${width} ${height}`, width, height, role: "img", xmlns: "http://www.w3.org/2000/svg",
    "font-family": "system-ui, sans-serif", "font-size": 12,
  });
  const labels = options.log
    ? [1, 10, 100, 1e3, 1e4, 1e5, 1e6, 1e7].filter((v) => v >= y0 && v <= y1 * 1.01)
    : ticks(y0, y1);
  const text = (v) => (Math.max(Math.abs(y0), y1) >= 1e4 && !options.fine ? short.format(v) : full.format(v));
  const left = 14 + Math.max(...labels.map((v) => text(options.absolute ? Math.abs(v) : v).length), 1) * 7.2;
  const [top, bottom, right] = [options.top ?? 12, height - 28, width - 14];
  const scale = options.log ? (v) => Math.log(Math.max(v, y0)) : (v) => v;
  const x = (v) => left + ((v - x0) / (x1 - x0 || 1)) * (right - left);
  const y = (v) => bottom - ((scale(v) - scale(y0)) / (scale(y1) - scale(y0) || 1)) * (bottom - top);
  for (const [a, b] of options.gaps || []) {
    if (b + 1 < x0 || a - 1 > x1) continue;
    const from = Math.max(left, x(a - 0.5));
    drawing.append(svg("rect", { x: from, y: top, width: Math.max(2, Math.min(right, x(b + 0.5)) - from), height: bottom - top, fill: css("--band") }));
  }
  for (const v of labels) {
    drawing.append(svg("line", { x1: left, x2: right, y1: y(v), y2: y(v), stroke: css("--line") }));
    drawing.append(svg("text", { x: left - 8, y: y(v) + 4, "text-anchor": "end", fill: css("--muted") }, text(options.absolute ? Math.abs(v) : v)));
  }
  const xs = options.age
    ? ticks(x0 / 365.25, x1 / 365.25, Math.min(8, width / 100)).map((v) => [v * 365.25, v === 0 ? "created" : `${v} y`])
    : dayTicks(x0, x1, right - left);
  for (const [day, label] of xs) {
    const half = label.length * 3.4;
    drawing.append(svg("text", { x: Math.min(Math.max(x(day), left + half - 6), right - half + 6), y: height - 8, "text-anchor": "middle", fill: css("--muted") }, label));
  }
  return { drawing, x, y, left, right, top, bottom, invert: (px) => x0 + ((px - left) / (right - left)) * (x1 - x0) };
}

/** The last point at or before a day. */
function at(points, day) {
  let [low, high] = [0, points.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    if (points[middle][0] <= day) low = middle + 1;
    else high = middle;
  }
  return low ? points[low - 1] : null;
}

/** series: [{name, color, points: [[day, value]], step}] */
function lines(series, range, options = {}) {
  return (width) => {
    let [from, to] = range();
    const everything = series.flatMap((s) => s.points);
    const first = Math.min(...everything.map((p) => p[0]));
    const all = from === -Infinity;
    from = Math.max(from, options.age ? 0 : first);
    if (options.end) to = Math.max(...everything.map((p) => p[0]));
    if (to - from < 1) from = to - 1;
    const visible = series.map((s) => {
      const before = at(s.points, from);
      const inside = s.points.filter((p) => p[0] > from && p[0] <= to);
      return { ...s, points: before ? [[from, before[1]], ...inside] : inside };
    });
    const values = visible.flatMap((s) => s.points.map((p) => p[1]));
    let low = Math.min(...values, Infinity);
    let high = Math.max(...values, -Infinity);
    if (!values.length) [low, high] = [0, 1];
    if (options.log?.()) low = Math.max(1, low);
    else if (all || low < (high - low) * 0.6) low = 0;
    const pad = (high - low) * 0.06 || 1;
    high = options.log?.() ? Math.max(high * 1.1, 10) : high + pad;
    if (low > 0 && !options.log?.()) low = Math.max(0, low - pad);
    const f = frame(width, options.height || 340, [from, to], [low, high],
      { gaps: options.gaps, age: options.age, log: options.log?.(), top: options.releases ? 26 : 12, fine: high - low < 5000 && high >= 1e4 });
    let lastLabel = -Infinity;
    for (const [tag, day] of options.releases || []) {
      if (day < from || day > to) continue;
      const px = f.x(day);
      f.drawing.append(svg("path", { d: `M${px - 4} ${f.top - 8}h8l-4 6z`, fill: css("--muted") }));
      if (px - lastLabel > 12 + tag.length * 6.5 && px + tag.length * 3 < f.right) {
        f.drawing.append(svg("text", { x: px, y: f.top - 13, "text-anchor": "middle", "font-size": 11, fill: css("--muted") }, tag.length > 14 ? tag.slice(0, 13) + "…" : tag));
        lastLabel = px;
      }
    }
    for (const s of visible) {
      if (!s.points.length) continue;
      const end = s.points.at(-1);
      const path = s.points.map(([d, v], i) => {
        const [px, py] = [f.x(d).toFixed(1), f.y(v).toFixed(1)];
        return i === 0 ? `M${px} ${py}` : options.step ? `H${px}V${py}` : `L${px} ${py}`;
      }).join("");
      f.drawing.append(svg("path", { d: path, fill: "none", stroke: css(s.color), "stroke-width": 2, "stroke-linejoin": "round", "stroke-linecap": "round" }));
      f.drawing.append(svg("circle", { cx: f.x(end[0]), cy: f.y(end[1]), r: 4, fill: css(s.color), stroke: css("--surface"), "stroke-width": 2 }));
    }
    const label = (day) => (options.age ? `${(day / 365.25).toFixed(1)} years old` : iso(day));
    return {
      drawing: f.drawing, height: options.height || 340, note: options.note,
      legend: series.map((s) => [s.name, s.color]),
      rows: [[options.age ? "age in days" : "date", "series", "value"],
        ...visible.flatMap((s) => s.points.map(([d, v]) => [options.age ? d : iso(Math.floor(d)), s.name, v]))],
      hover(px, marks) {
        const day = Math.min(to, Math.max(from, Math.round(f.invert(px))));
        const rows = [];
        const x = f.x(day);
        marks.replaceChildren(svg("line", { x1: x, x2: x, y1: f.top, y2: f.bottom, stroke: css("--muted") }));
        for (const s of visible) {
          const p = at(s.points, day);
          if (!p) continue;
          marks.append(svg("circle", { cx: x, cy: f.y(p[1]), r: 4, fill: css(s.color), stroke: css("--surface"), "stroke-width": 2 }));
          rows.push([s.name, number(p[1]), s.color]);
        }
        if (!rows.length) return null;
        for (const [tag, d] of options.releases || []) if (Math.abs(f.x(d) - x) < 5) rows.push(["Release", tag]);
        if ((options.gaps || []).some(([a, b]) => day >= a && day <= b)) rows.push(["Not collected", ""]);
        return { title: label(day), x, rows: rows.slice(0, 12) };
      },
    };
  };
}

/** Groups days into bars that stay wide enough to see and point at. */
function buckets(from, to, width) {
  const span = to - from + 1;
  const room = width / 7;
  if (span <= room) return { name: "day", key: (d) => d, next: (k) => k + 1 };
  if (span / 7 <= room) return { name: "week", key: (d) => d - ((((d + 4) % 7) + 7) % 7), next: (k) => k + 7 };
  const month = (d, add) => { const t = new Date(d * 864e5); return Date.UTC(t.getUTCFullYear(), t.getUTCMonth() + add, 1) / 864e5; };
  if (span / 30.4 <= room) return { name: "month", key: (d) => month(d, 0), next: (k) => month(k, 1) };
  return { name: "year", key: (d) => Date.UTC(new Date(d * 864e5).getUTCFullYear(), 0, 1) / 864e5, next: (k) => month(k, 12) };
}

/** Up and down bars: series [{name, color, points, down}] */
function bars(series, range, options = {}) {
  return (width) => {
    let [from, to] = range();
    const days = series.flatMap((s) => s.points.map((p) => p[0]));
    from = Math.max(from, options.start ?? Math.min(...days, to - 30));
    const height = options.height || 260;
    const b = buckets(from, to, width);
    const start = b.key(from);
    const end = b.next(b.key(to));
    const sums = series.map((s) => {
      const map = new Map();
      for (const [d, n] of s.points) if (d >= from && d <= to) map.set(b.key(d), (map.get(b.key(d)) || 0) + n);
      return map;
    });
    const most = (down) => Math.max(0, ...series.flatMap((s, i) => (!!s.down === down ? [...sums[i].values()] : [])));
    const [up, down] = [most(false), most(true)];
    const f = frame(width, height, [start, end], [-down * 1.05, Math.max(up * 1.05, 1)], { gaps: options.gaps, absolute: true });
    const slot = f.x(b.next(start)) - f.x(start);
    const w = Math.min(24, Math.max(1, slot - 2));
    series.forEach((s, i) => {
      for (const [k, n] of sums[i]) {
        if (!n) continue;
        const x = (f.x(k) + f.x(b.next(k))) / 2 - w / 2;
        const [zero, tip] = [f.y(0), f.y(s.down ? -n : n)];
        const length = Math.max(1.5, Math.abs(tip - zero));
        const r = Math.min(4, w / 2, length);
        const sign = s.down ? 1 : -1;
        f.drawing.append(svg("path", {
          d: `M${x} ${zero}v${sign * (length - r)}q0 ${sign * r} ${r} ${sign * r}h${w - 2 * r}q${r} 0 ${r} ${-sign * r}v${-sign * (length - r)}z`, fill: css(s.color),
        }));
      }
    });
    f.drawing.append(svg("line", { x1: f.left, x2: f.right, y1: f.y(0), y2: f.y(0), stroke: css("--muted") }));
    const keys = [];
    for (let k = start; k < end; k = b.next(k)) keys.push(k);
    const title = (k) => (b.name === "day" ? iso(k) : b.name === "week" ? `Week of ${iso(k)}` : iso(k).slice(0, b.name === "year" ? 4 : 7));
    return {
      drawing: f.drawing, height, note: [options.note, `One bar per ${b.name}.`].filter(Boolean).join(" "),
      legend: series.map((s) => [s.name, s.color]),
      rows: [[`${b.name} starting`, ...series.map((s) => s.name)], ...keys.map((k) => [iso(k), ...sums.map((m) => m.get(k) || 0)])],
      hover(px, marks) {
        const k = b.key(Math.floor(f.invert(px)));
        if (k < start || k >= end) return null;
        const [x, x2] = [f.x(k), f.x(b.next(k))];
        marks.replaceChildren(svg("rect", { x, y: f.top, width: x2 - x, height: f.bottom - f.top, fill: css("--text"), opacity: 0.07 }));
        const rows = series.map((s, i) => [s.name, number(sums[i].get(k) || 0), s.color]);
        return { title: title(k), x: (x + x2) / 2, rows: rows.concat(options.extra?.(k, b.next(k)) || []) };
      },
    };
  };
}

function radar(data) {
  return (width) => {
    const w = Math.min(width, 460);
    const h = 300;
    const drawing = svg("svg", { viewBox: `0 0 ${w} ${h}`, width: w, height: h, role: "img", xmlns: "http://www.w3.org/2000/svg", "font-family": "system-ui, sans-serif", "font-size": 12 });
    const [cx, cy, r] = [w / 2, 158, 98];
    const point = (i, value) => { const a = (i / data.length) * 2 * Math.PI - Math.PI / 2; return [cx + Math.cos(a) * r * value, cy + Math.sin(a) * r * value]; };
    const ring = (values) => values.map((v, i) => point(i, v).map((n) => n.toFixed(1)).join(",")).join(" ");
    for (const level of [0.25, 0.5, 0.75, 1]) drawing.append(svg("polygon", { points: ring(data.map(() => level)), fill: "none", stroke: css("--line") }));
    data.forEach((d, i) => {
      const [x, y] = point(i, 1);
      drawing.append(svg("line", { x1: cx, y1: cy, x2: x, y2: y, stroke: css("--line") }));
    });
    drawing.append(svg("polygon", { points: ring(data.map((d) => (d.score || 0) / 100)), fill: css("--s1"), "fill-opacity": 0.12, stroke: css("--s1"), "stroke-width": 2, "stroke-linejoin": "round" }));
    data.forEach((d, i) => {
      const [x, y] = point(i, 1.13);
      const anchor = Math.abs(x - cx) < 5 ? "middle" : x > cx ? "start" : "end";
      const lift = i === 0 ? -14 : 0;
      const text = svg("text", { x, y: y + lift, "text-anchor": anchor, fill: css("--text") }, d.name.replace(" / week", ""));
      text.append(svg("tspan", { x, dy: 14, fill: css("--muted") }, d.value == null ? "no data yet" : short.format(d.value) + (d.name.includes("week") ? " / wk" : "")));
      drawing.append(text);
      if (d.score != null) {
        const [px, py] = point(i, d.score / 100);
        drawing.append(svg("circle", { cx: px, cy: py, r: 4, fill: css("--s1"), stroke: css("--surface"), "stroke-width": 2 }));
      }
    });
    return { drawing, height: h, legend: [], rows: [["measure", "value", "score of 100", "value for 100"], ...data.map((d) => [d.name, d.value, d.score, d.full])], note: "" };
  };
}

/** Range buttons that redraw every chart. */
let days = Infinity;
function rangeButtons(parent) {
  const choices = [["1M", 30], ["3M", 91], ["1Y", 365], ["5Y", 1826], ["All", Infinity]];
  const buttons = choices.map(([label, n]) => el("button", {
    type: "button", "aria-pressed": String(n === days), onclick(e) {
      days = n;
      buttons.forEach((b) => b.setAttribute("aria-pressed", String(b === e.currentTarget)));
      charts.forEach((draw) => draw());
    },
  }, label));
  parent.append(...buttons);
}

async function load(id) {
  const response = await fetch(`/api/repos/${id}`);
  if (response.redirected || response.status === 401) location.reload();
  if (!response.ok) throw new Error(await response.text());
  return response.json();
}

async function repoPage(main) {
  const d = await load(main.dataset.repo);
  const last = d.last_run ?? Math.floor(Date.now() / 864e5);
  const range = () => [last - days, last];
  const tracked = () => [Math.max(last - days, d.first_run ?? last), last];
  const releases = Object.entries(d.releases).sort((a, b) => a[1] - b[1]);
  const target = $("#charts");
  rangeButtons($("#ranges"));
  const drawn = radar(d.radar)(Math.max(300, $("#radar").clientWidth));
  drawn.drawing.setAttribute("aria-label", "Profile, logarithmic scale");
  const drawRadar = () => $("#radar").replaceChildren(radar(d.radar)(Math.max(300, $("#radar").clientWidth)).drawing);
  charts.push(drawRadar);
  drawRadar();
  if (!d.stars.length) {
    target.append(el("p", { class: "card" }, "No star history has been collected yet."));
    return;
  }

  const since = iso(d.first_run);
  card(target, "Star history", lines([{ name: "Stars", color: "--s1", points: d.stars }], range, {
    step: true, gaps: d.gaps, releases,
    note: `Recorded since ${since}. Earlier values count only stars that still exist, so earlier dips are not visible.`,
  }));
  const removed = d.removed.map((r) => [r.to, r.lost]);
  const returned = d.removed.map((r) => [r.to, r.returned]);
  card(target, "Stars gained and lost", bars([
    { name: "Gained", color: "--s1", points: d.gained },
    { name: "Lost", color: "--s8", points: removed, down: true },
  ], range, {
    gaps: d.gaps,
    note: `Lost stars are only known since ${since}.`,
    extra(from, to) {
      const rows = [];
      const back = returned.filter(([day]) => day >= from && day < to).reduce((sum, p) => sum + p[1], 0);
      if (back) rows.push(["Returned", number(back)]);
      for (const r of d.removed) if (r.lost && r.from < r.to && r.to >= from && r.to < to) rows.push([`${number(r.lost)} lost between`, `${iso(r.from)} and ${iso(r.to)}`]);
      return rows.slice(0, 4);
    },
  }));
  if (d.removed_by_origin.length) {
    const first = d.removed_by_origin[0][0];
    card(target, "When the lost stars had been given", bars([{ name: "Lost since tracking began", color: "--s8", points: d.removed_by_origin }],
      () => [-Infinity, last], { start: first, note: "All removals recorded so far, by the day the star was first given." }));
  }
  if (d.first_run === d.last_run) {
    target.append(el("p", { class: "card" }, "Charts of forks, issues, commits and other totals appear after the second daily collection."));
  }
  const pair = el("div", { class: "half" });
  target.append(pair);
  const small = (title, points, color = "--s1") => {
    if (points?.length > 1) card(pair, title, lines([{ name: title, color, points }], tracked, { height: 220, gaps: d.gaps }));
  };
  small("Forks", d.series.forks);
  small("Contributors", d.series.contributors);
  small("Open issues", d.series.issues_open);
  small("Open pull requests", d.series.prs_open);
  small("Commits", d.series.commits);
  if (d.downloads.at(-1)?.[1]) small("Release downloads", d.downloads);
  if (d.traffic.length > 1) {
    const visits = (a, b) => [
      { name: a, color: "--s1", points: d.traffic.map((t) => [t[0], t[a === "Views" ? 1 : 3]]) },
      { name: b, color: "--s2", points: d.traffic.map((t) => [t[0], t[a === "Views" ? 2 : 4]]) },
    ];
    const daily = () => [Math.max(last - days, d.traffic[0][0]), last];
    card(pair, "Views", lines(visits("Views", "Unique visitors"), daily, { height: 220 }));
    card(pair, "Clones", lines(visits("Clones", "Unique cloners"), daily, { height: 220 }));
  }
  for (const [title, rows] of [["Top referrers, 14 days", d.referrers], ["Popular pages, 14 days", d.paths]]) {
    if (!rows.length) continue;
    const row = ([name, count, unique]) => el("tr", {}, el("td", { class: "wrap" }, name), el("td", { class: "n" }, number(count)), el("td", { class: "n" }, number(unique)));
    pair.append(el("section", { class: "card" }, el("h2", {}, title),
      el("table", {}, el("thead", {}, el("tr", {}, el("th", {}, "Name"), el("th", { class: "n" }, "Views"), el("th", { class: "n" }, "Unique"))), el("tbody", {}, ...rows.map(row)))));
  }
}

async function comparePage() {
  const chosen = new URLSearchParams(location.search).getAll("id").slice(0, 8);
  if (!chosen.length) return;
  const repos = [];
  for (const id of chosen) repos.push(await load(id));
  const target = $("#charts");
  const last = Math.max(...repos.map((r) => r.last_run ?? 0));
  const named = repos.map((r, i) => ({ r, name: r.meta.name || String(r.id), color: `--s${i + 1}` })).filter((s) => s.r.stars.length);
  rangeButtons($("#ranges"));
  let log = false;
  const logButton = el("button", { type: "button", "aria-pressed": "false", onclick() {
    log = !log;
    logButton.setAttribute("aria-pressed", String(log));
    charts.forEach((draw) => draw());
  } }, "Log scale");
  $("#ranges").append(logButton);
  card(target, "Stars by date", lines(named.map((s) => ({ ...s, points: s.r.stars })), () => [last - days, last], { step: true, log: () => log }));
  card(target, "Stars by repository age", lines(named.map((s) => {
    const born = Date.parse(s.r.meta.created) / 864e5 || s.r.stars[0][0];
    return { ...s, points: s.r.stars.map(([d, v]) => [Math.max(0, Math.round(d - born)), v]) };
  }), () => [-Infinity, 0], { step: true, age: true, end: true, log: () => log }));
  const sum = (points, from) => points.filter((p) => p[0] >= from).reduce((n, p) => n + p[1], 0);
  const body = named.map(({ r, name, color }) => {
    const row = [name, r.stars.at(-1)[1], sum(r.gained, last - 30), r.removed.length ? sum(r.removed.map((x) => [x.to, x.lost]), last - 30) : null, r.current?.forks, r.current?.contributors];
    return el("tr", {}, el("td", {}, swatch(color), " ", el("a", { href: `/repos/${r.id}` }, row[0])), ...row.slice(1).map((v) => el("td", { class: "n" }, number(v))));
  });
  const heads = ["Stars", "Gained, 30 days", "Lost, 30 days", "Forks", "Contributors"].map((h) => el("th", { class: "n" }, h));
  target.append(el("section", { class: "card scroll" }, el("table", {}, el("thead", {}, el("tr", {}, el("th", {}, "Repository"), ...heads)), el("tbody", {}, ...body))));
}

function start() {
  const root = document.documentElement;
  const redraw = () => charts.forEach((draw) => draw());
  $("#theme").addEventListener("click", () => {
    const dark = root.dataset.theme ? root.dataset.theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = dark ? "light" : "dark";
    localStorage.setItem("theme", root.dataset.theme);
    redraw();
  });
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", redraw);
  let timer;
  let width = innerWidth;
  addEventListener("resize", () => {
    if (innerWidth === width) return;
    width = innerWidth;
    clearTimeout(timer);
    timer = setTimeout(redraw, 150);
  });
  const main = $("main");
  const page = main.dataset.repo ? repoPage(main) : main.dataset.compare != null ? comparePage() : Promise.resolve();
  page.catch((e) => $("#charts").append(el("p", { class: "card" }, `Could not load the data: ${e.message}`)));
}

if (localStorage.getItem("theme")) document.documentElement.dataset.theme = localStorage.getItem("theme");
document.addEventListener("DOMContentLoaded", start);
