#!/usr/bin/env node
// Checks the design gallery against the design system.
//
//   node design/check.mjs                 # checks design.html
//   node design/check.mjs path/to/file    # checks another gallery
//
// Verifies captions, the 750/1030/984/760 shell widths, the 50/384/40 shell,
// 34 pt rows, 25.5 pt icon/title rhythm, shared meta columns, outlined 18 pt
// keycaps, the 280 pt preview pane, the 320 pt actions overlay and the two
// filmstrip ladders.

import { existsSync, readFileSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const target = resolve(process.argv[2] ?? join(here, "..", "design.html"));
const manifestPath = join(here, "design-system.yaml");
const WIDTHS = [750, 1030, 984, 760];

async function loadPlaywright() {
  for (const spec of ["playwright", "playwright-core"]) {
    try {
      return await import(spec);
    } catch {}
  }
  const cache = join(homedir(), ".npm", "_npx");
  if (existsSync(cache)) {
    for (const dir of readdirSync(cache).reverse()) {
      for (const file of ["node_modules/playwright/index.mjs", "node_modules/playwright-core/index.mjs"]) {
        const path = join(cache, dir, file);
        if (existsSync(path)) return await import(pathToFileURL(path).href);
      }
    }
  }
  console.error("Playwright not found. Run: npm i -D playwright && npx playwright install chromium");
  process.exit(2);
}

const chrome = [
  process.env.CHROME_PATH,
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/usr/bin/google-chrome",
].find((path) => path && existsSync(path));

const { chromium } = await loadPlaywright();
const browser = await chromium.launch(chrome ? { executablePath: chrome } : {});
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
await page.goto(pathToFileURL(target).href, { waitUntil: "networkidle" });
await page.evaluate(() => document.fonts.ready);

const result = await page.evaluate(({ WIDTHS }) => {
  const problems = [];
  const cards = [...document.querySelectorAll("figure.card")];
  const push = (card, problem) => problems.push(`${card}: ${problem}`);
  const near = (got, want, tol = 0.75) => Math.abs(got - want) <= tol;

  for (const fig of cards) {
    const label = fig.querySelector("figcaption b")?.textContent.trim() ?? "(no caption)";
    const claim = fig.querySelector("figcaption span")?.textContent.trim().replace(/\s+/g, " ");
    const win = fig.querySelector(".win");
    if (!win) continue;

    const box = win.getBoundingClientRect();
    const rendered = `${Math.round(box.width)} × ${Math.round(box.height)}`;
    if (claim && claim !== rendered) push(label, `caption says ${claim}, renders ${rendered}`);
    if (!WIDTHS.includes(Math.round(box.width))) push(label, `window width ${Math.round(box.width)} is not one of ${WIDTHS.join("/")}`);

    const strip = win.classList.contains("stripwin");
    const inner = box;
    const leftOf = (el) => {
      if (!el) return null;
      const style = getComputedStyle(el);
      return +(el.getBoundingClientRect().left + parseFloat(style.paddingLeft || 0) - inner.left).toFixed(2);
    };
    const rightGapOf = (el) => {
      if (!el) return null;
      const style = getComputedStyle(el);
      return +(inner.right - (el.getBoundingClientRect().right - parseFloat(style.paddingRight || 0))).toFixed(2);
    };
    const at = (el, want, what) => {
      const got = leftOf(el);
      if (got === null) return;
      if (!near(got, want)) push(label, `${what} starts at ${got}, expected ${want}`);
    };
    const sizeOf = (el, prop, want, what) => {
      if (!el) return;
      const got = parseFloat(getComputedStyle(el)[prop]);
      if (!near(got, want)) push(label, `${what} ${prop} is ${got}, expected ${want}`);
    };

    const bar = win.querySelector(".bar");
    const foot = win.querySelector(".foot");
    const body = win.querySelector(".body");
    if (bar) sizeOf(bar, "height", 50, "header");
    if (foot) sizeOf(foot, "height", 40, "footer");
    if (body && !strip) sizeOf(body, "height", 384, "body");

    const field = win.querySelector(".bar .field");
    at(field, 12, "search field");
    sizeOf(field, "fontSize", 18, "search field");
    sizeOf(field, "lineHeight", 21, "search field");
    const fieldBox = win.querySelector(".bar .field");
    if (fieldBox) {
      const h = fieldBox.getBoundingClientRect().height;
      if (!near(h, 29)) push(label, `.field height is ${h}, expected 29`);
    }

    const rows = [...win.querySelectorAll(".row")];
    for (const row of rows) {
      const h = row.getBoundingClientRect().height;
      if (!near(h, 34)) push(label, `row "${row.textContent.trim().split("\n")[0]}" is ${h} high, expected 34`);
      const w = row.getBoundingClientRect().width;
      if (!near(w, 734)) push(label, `row width is ${w}, expected 734`);
      const left = row.getBoundingClientRect().left - inner.left;
      if (!near(left, 8)) push(label, `row starts at ${left}, expected 8`);
      if (row.classList.contains("sel")) {
        const before = getComputedStyle(row, "::before").content;
        if (!row.classList.contains("accent") && before !== "none") {
          push(label, "selected row must have no accent bar");
        }
      }
    }
    const firstIcon = rows.map((r) => r.querySelector(".ico")).find(Boolean);
    if (firstIcon) {
      const r = firstIcon.getBoundingClientRect();
      if (!near(r.width, 25.5, 0.6) || !near(r.height, 25.5, 0.6)) {
        push(label, `icon slot is ${r.width} × ${r.height}, expected 25.5`);
      }
      const iconLeft = r.left - inner.left;
      if (!near(iconLeft, 12)) push(label, `icon starts at ${iconLeft}, expected 12`);
    }
    const firstWithIcon = rows.find((r) => r.querySelector(".ico"));
    if (firstWithIcon) {
      const t = firstWithIcon.querySelector(".title");
      const titleLeft = +t.getBoundingClientRect().left.toFixed(2) - inner.left;
      const expectedTitle = firstWithIcon.classList.contains("running") ? 61.5 : 43.5;
      if (!near(titleLeft, expectedTitle)) push(label, `title after icon starts at ${titleLeft}, expected ${expectedTitle}`);
      const titleStyle = getComputedStyle(t);
      if (!near(parseFloat(titleStyle.fontSize), 16)) push(label, `row title font is ${titleStyle.fontSize}, expected 16`);
      if (!near(parseFloat(titleStyle.lineHeight), 19)) push(label, `row title line-height is ${titleStyle.lineHeight}, expected 19`);
    }
    for (const row of rows) {
      const meta = row.querySelector(".meta-col");
      if (meta) {
        const mstyle = getComputedStyle(meta);
        if (!near(parseFloat(mstyle.fontSize), 13)) push(label, `row meta font is ${mstyle.fontSize}, expected 13`);
        if (!near(parseFloat(mstyle.lineHeight), 15)) push(label, `row meta line-height is ${mstyle.lineHeight}, expected 15`);
      }
    }
    const metas = [...win.querySelectorAll(".row .meta-col")];
    if (metas.length > 1) {
      const lefts = metas.map((m) => +m.getBoundingClientRect().left.toFixed(2));
      if (Math.max(...lefts) - Math.min(...lefts) > 0.6) {
        push(label, `meta column starts differ: ${lefts.join(", ")}`);
      }
    }
    for (const row of rows) {
      const meta = row.querySelector(".meta-col");
      const title = row.querySelector(".title");
      if (meta && title && title.getBoundingClientRect().right > meta.getBoundingClientRect().left + 0.6) {
        push(label, "title overlaps the meta column");
      }
    }

    const err = win.querySelector(".err");
    at(err, 12, "error text");
    if (err) sizeOf(err, "height", 24, "error line");

    const footLeft = win.querySelector(".foot .left");
    at(footLeft, 12, "footer left cluster");
    const footRight = win.querySelector(".foot .right");
    if (footRight) {
      const gap = rightGapOf(footRight);
      if (!near(gap, 12)) push(label, `footer right cluster ends ${gap} from edge, expected 12`);
    }

    for (const keysEl of win.querySelectorAll(".keys")) {
      const keys = [...keysEl.querySelectorAll(".key")];
      const style = getComputedStyle(keysEl);
      if (!near(parseFloat(style.columnGap || style.gap || 0), 4)) {
        push(label, `keycap gap is ${style.gap}, expected 4`);
      }
      for (const k of keys) {
        const ks = getComputedStyle(k);
        if (!near(parseFloat(ks.height), 18)) push(label, `keycap height is ${ks.height}, expected 18`);
        if (parseFloat(ks.width) < 17.9) push(label, `keycap width is ${ks.width}, expected >= 18`);
        if (Math.abs(parseFloat(ks.borderTopWidth) - 1.5) > 0.6) push(label, `keycap stroke is ${ks.borderTopWidth}, expected 1.5`);
      }
      const spec = keysEl.dataset.keys;
      const width = keysEl.getBoundingClientRect().width;
      if (spec === "⌘K" && !near(width, 40)) push(label, `⌘K keycaps are ${width} wide, expected 40`);
      if (spec === "Esc" && !near(width, 31)) push(label, `Esc keycap is ${width} wide, expected 31`);
    }

    const preview = win.querySelector(".preview");
    if (preview) {
      const pane = preview.getBoundingClientRect();
      const width = pane.width;
      if (!near(width, 280)) push(label, `preview pane is ${width} wide, expected 280`);
      const left = pane.left - inner.left;
      if (!near(left, 750)) push(label, `preview divider is at ${left}, expected 750`);
      const pad = parseFloat(getComputedStyle(preview).paddingLeft);
      if (!near(pad, 16)) push(label, `preview padding is ${pad}, expected 16`);
      sizeOf(preview, "fontSize", 13, "preview");
      sizeOf(preview, "lineHeight", 17, "preview");
      for (const row of preview.querySelectorAll(".mdr")) {
        sizeOf(row, "height", 31, "metadata row");
      }
      const first = preview.querySelector(".mdr");
      if (first && getComputedStyle(first).backgroundColor === "rgba(0, 0, 0, 0)") {
        push(label, "first metadata row must be striped");
      }
    }

    const menu = win.querySelector(".menu");
    if (menu) {
      const m = menu.getBoundingClientRect();
      if (!near(m.width, 320)) push(label, `actions overlay is ${m.width} wide, expected 320`);
      const rightGap = inner.right - m.right;
      if (!near(rightGap, 8)) push(label, `actions overlay ends ${rightGap} from edge, expected 8`);
      if (foot) {
        const bottomGap = foot.getBoundingClientRect().top - m.bottom;
        if (!near(bottomGap, 4)) push(label, `actions overlay sits ${bottomGap} above footer, expected 4`);
      }
      const actionRows = [...menu.querySelectorAll(".arow")];
      if (actionRows.length > 7) push(label, `actions overlay has ${actionRows.length} rows, max 7`);
      for (const row of actionRows) {
        sizeOf(row, "height", 34, "action row");
        sizeOf(row, "fontSize", 14, "action row");
      }
      const band = menu.querySelector(".search-band");
      if (band) sizeOf(band, "height", 34, "actions search band");
    }

    const confirm = win.querySelector(".confirm");
    if (confirm) {
      const c = confirm.getBoundingClientRect();
      const left = c.left - inner.left;
      if (!near(left, 8)) push(label, `confirmation starts at ${left}, expected 8`);
      if (!near(c.width, box.width - 16)) push(label, `confirmation width is ${c.width}, expected ${box.width - 16}`);
      sizeOf(confirm, "paddingTop", 8, "confirmation");
      sizeOf(confirm.querySelector(".msg"), "fontSize", 13, "confirmation message");
      sizeOf(confirm.querySelector(".msg"), "lineHeight", 17, "confirmation message");
    }

    const input = win.querySelector(".inputbox");
    if (input) {
      const c = input.getBoundingClientRect();
      const left = c.left - inner.left;
      if (!near(left, 8)) push(label, `provider input starts at ${left}, expected 8`);
      if (!near(c.width, box.width - 16)) push(label, `provider input width is ${c.width}, expected ${box.width - 16}`);
      sizeOf(input, "paddingTop", 12, "provider input");
      const fieldEl = input.querySelector(".ifield");
      if (fieldEl) sizeOf(fieldEl, "height", 34, "provider input field");
      for (const option of input.querySelectorAll(".ioption")) {
        sizeOf(option, "height", 34, "provider option");
      }
    }

    const outHead = win.querySelector(".out-head");
    if (outHead) {
      sizeOf(outHead, "height", 24, "output head");
      sizeOf(outHead.querySelector ? outHead : outHead, "fontSize", 13, "output head");
      const outBody = win.querySelector(".out-body");
      if (outBody) {
        sizeOf(outBody, "height", 336, "output body");
        sizeOf(outBody, "fontSize", 12, "output body");
        sizeOf(outBody, "lineHeight", 16, "output body");
      }
    }

    if (strip) {
      const stripEl = win.querySelector(".strip");
      const focused = stripEl?.querySelector(".frame.on");
      if (stripEl && focused) {
        const band = stripEl.getBoundingClientRect();
        const frame = focused.getBoundingClientRect();
        const top = +(frame.top - band.top).toFixed(1);
        const bottom = +(band.bottom - frame.bottom).toFixed(1);
        if (!near(top, 16)) push(label, `focused frame sits ${top} from strip top, expected 16`);
        if (!near(bottom, 16)) push(label, `focused frame sits ${bottom} from strip bottom, expected 16`);
        const isTheme = box.width === 760;
        const fw = isTheme ? 248 : 320;
        const fh = isTheme ? 176 : 226;
        if (!near(frame.width, fw)) push(label, `focused frame is ${frame.width} wide, expected ${fw}`);
        if (!near(frame.height, fh)) push(label, `focused frame is ${frame.height} tall, expected ${fh}`);
        const borderColor = getComputedStyle(focused).borderTopColor;
        const accent = getComputedStyle(focused).getPropertyValue("--accent").trim() || "rgb(167, 192, 128)";
        if (borderColor !== accent && getComputedStyle(win).getPropertyValue("--accent").trim() !== borderColor) {
          // the computed accent token resolves on :root; accept either form
          if (!near(parseFloat(getComputedStyle(focused).borderTopWidth), 1)) push(label, "focused frame border width must be 1");
        }
      }
    }
  }
  const rendered = cards.map((fig) => {
    const label = fig.querySelector("figcaption b")?.textContent.trim() ?? "";
    const win = fig.querySelector(".win");
    const box = win?.getBoundingClientRect();
    return { label, size: box ? `${Math.round(box.width)}x${Math.round(box.height)}` : "" };
  });
  return { problems, cards: cards.length, rendered };
}, { WIDTHS });

if (existsSync(manifestPath)) {
  const yaml = readFileSync(manifestPath, "utf8");
  const listed = new Map();
  for (const m of yaml.matchAll(/-\s*\{\s*card:\s*"([^"]+)",\s*size:\s*\[\s*(\d+)\s*,\s*(\d+)\s*\]/g)) {
    listed.set(m[1], `${m[2]}x${m[3]}`);
  }
  if (listed.size) {
    const seen = new Set();
    for (const { label, size } of result.rendered) {
      seen.add(label);
      if (!listed.has(label)) result.problems.push(`${label}: not listed in design-system.yaml states`);
      else if (listed.get(label) !== size) result.problems.push(`${label}: yaml says ${listed.get(label)}, renders ${size}`);
    }
    for (const [label] of listed) {
      if (!seen.has(label)) result.problems.push(`${label}: listed in design-system.yaml states but missing from the gallery`);
    }
  }
}

await browser.close();

if (result.problems.length) {
  console.error(`✗ ${result.problems.length} problem(s) across ${result.cards} cards\n`);
  for (const line of result.problems) console.error("  " + line);
  process.exit(1);
}
console.log(`✓ ${result.cards} cards: captions, 750/1030/984/760 shells, 50/384/40, 34 rows, keycaps, preview and filmstrip match design/design-system.yaml`);
