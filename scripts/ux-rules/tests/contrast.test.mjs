import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

import { check, rule } from "../ui/contrast.mjs";

const target = {
  id: "analytics-metrics|dark|1440|default",
  view: "analytics-metrics",
  width: 1440,
  theme: "dark",
  state: "default",
};

// Browser-boundary coverage: the in-page measurement decides which text is an
// inactive control, and only real Chromium resolves :disabled (including
// fieldset-disabled controls and the first-legend exception). When no browser
// kit is available the cases skip rather than pass silently.
async function checkInBrowser(t, bodyHtml) {
  const modulePath =
    process.env.PLAYWRIGHT_MODULE ||
    path.join(process.env.HOME ?? "", ".local/chromium-deps/kit/node_modules/playwright/index.mjs");
  let chromium;
  try {
    const loaded = await import(pathToFileURL(modulePath).href);
    chromium = (loaded.default ?? loaded).chromium;
    if (!chromium) throw new Error("playwright module does not export chromium");
  } catch (error) {
    t.skip(`browser kit unavailable at ${modulePath}: ${error.message}`);
    return null;
  }
  let browser;
  try {
    browser = await chromium.launch({ headless: true });
  } catch (error) {
    t.skip(`Chromium launch failed (source the browser kit env.sh): ${error.message}`);
    return null;
  }
  try {
    const page = await browser.newPage({ viewport: { width: 800, height: 400 } });
    await page.setContent(
      `<!doctype html><html><head><style>body{font:16px/1.5 Arial,sans-serif;margin:0}</style></head><body>${bodyHtml}</body></html>`,
    );
    await page.evaluate(() => document.fonts?.ready);
    return await check({ page, target });
  } finally {
    await browser.close().catch(() => {});
  }
}

// #999 on white is about 2.85:1, below the 4.5:1 body-text threshold.
const LOW = "color:#999;background:#fff";

test("contrast exempts a native disabled control and its text descendants, but still fails enabled controls and informational text", async (t) => {
  const result = await checkInBrowser(
    t,
    `<button id="tab" disabled style="${LOW}">low<span id="count">0</span></button>` +
      `<button id="live" style="${LOW}">Live</button>` +
      `<button id="aria" aria-disabled="true" style="${LOW}">Aria</button>` +
      `<p id="note" style="${LOW}">Informational note</p>`,
  );
  if (result === null) return;
  assert.equal(result.rule, rule.id);
  assert.equal(result.status, "fail");
  assert.deepEqual(result.measurements.failures.map((failure) => failure.selector).sort(), ["#aria", "#live", "#note"]);
  assert.equal(result.measurements.disabled_exempt, 2, "the disabled button's own text and its span descendant are exempt");
});

test("contrast passes when every low-contrast text sits inside a native disabled control", async (t) => {
  const result = await checkInBrowser(
    t,
    `<button disabled style="${LOW}">low<span>0</span></button>`,
  );
  if (result === null) return;
  assert.equal(result.status, "pass", "exempt text is still matched, so the verdict is not skipped");
  assert.equal(result.measurements.disabled_exempt, 2);
});

test("contrast treats controls under a disabled fieldset as disabled, except inside its first legend", async (t) => {
  const result = await checkInBrowser(
    t,
    `<fieldset id="off" disabled style="background:#fff;border:0">` +
      `<legend><button id="in-legend" style="${LOW}">Legend</button></legend>` +
      `<button id="inside" style="${LOW}">Save</button>` +
      `<p id="hint" style="${LOW}">Hint</p>` +
      `</fieldset>`,
  );
  if (result === null) return;
  assert.equal(result.status, "fail");
  assert.deepEqual(result.measurements.failures.map((failure) => failure.selector).sort(), ["#hint", "#in-legend"]);
  assert.equal(result.measurements.disabled_exempt, 1, "only the button inside the fieldset body is exempt");
});

// #595959 on white is about 7:1 at full opacity and about 2.3:1 at half.
const fadeable = (wrapperStyle) =>
  `<div style="background:#fff"><div style="${wrapperStyle}"><p id="note" style="color:#595959">Faded note</p></div></div>`;

test("contrast counts an ancestor's opacity", async (t) => {
  const faded = await checkInBrowser(t, fadeable("opacity:0.5"));
  if (faded === null) return;
  assert.equal(faded.status, "fail");
  assert.deepEqual(faded.measurements.failures.map((failure) => failure.selector), ["#note"]);

  const opaque = await checkInBrowser(t, fadeable(""));
  assert.equal(opaque.status, "pass");
  assert.equal(opaque.measurements.matched, 1);
});

test("contrast composites a faded box and its own background as one group over the backdrop", async (t) => {
  // White on black at half opacity over white: the text stays #fff and the box
  // turns mid-grey, 3.98:1. Fading only the text would report 5.28:1 and pass.
  const result = await checkInBrowser(
    t,
    `<div style="background:#fff"><div style="opacity:0.5;background:#000"><p id="boxed" style="color:#fff">Boxed</p></div></div>`,
  );
  if (result === null) return;
  assert.equal(result.status, "fail");
  assert.deepEqual(result.measurements.failures.map((failure) => [failure.selector, failure.ratio]), [["#boxed", 3.98]]);
});

test("contrast leaves text over a background image unmeasurable, also through a faded opaque box", async (t) => {
  const image = "background-image:linear-gradient(#000,#fff)";
  const result = await checkInBrowser(
    t,
    `<div style="${image}"><p style="${LOW.replace(";background:#fff", "")}">On the image</p>` +
      `<div style="opacity:0.5;background:#fff"><p style="color:#000">Image shows through</p></div>` +
      `<div style="background:#fff"><p id="covered" style="color:#000">Image covered</p></div></div>`,
  );
  if (result === null) return;
  assert.equal(result.status, "pass");
  assert.equal(result.measurements.unmeasurable, 2);
  assert.equal(result.measurements.matched, 1);
});

test("contrast does not measure text faded out completely", async (t) => {
  const result = await checkInBrowser(t, `<div style="opacity:0"><p style="${LOW}">Hidden until hover</p></div>`);
  if (result === null) return;
  assert.equal(result.status, "skipped");
  assert.equal(result.measurements.matched, 0);
});

test("contrast parses color-mix(in srgb, ...) backgrounds and foregrounds over contrasting backdrops", async (t) => {
  // Low-contrast opaque and semi-transparent color-mix backgrounds over dark backdrop:
  // dropping color(srgb ...) would fall through to #0b0d10 and falsely pass.
  const low = await checkInBrowser(
    t,
    `<div style="background:#0b0d10">` +
      `<div style="background:color-mix(in srgb, #e0e0e0 100%, #0b0d10)"><p id="low-opaque" style="color:#fff">Low opaque</p></div>` +
      `<div style="background:color-mix(in srgb, #fff 80%, transparent)"><p id="low-alpha" style="color:#fff">Low alpha</p></div>` +
      `</div>`,
  );
  if (low === null) return;
  assert.equal(low.status, "fail");
  assert.deepEqual(low.measurements.failures.map((failure) => failure.selector).sort(), ["#low-alpha", "#low-opaque"]);

  // High-contrast color-mix background over white backdrop:
  // dropping color(srgb 0 0 0) would measure #fff on #fff (1:1) and falsely fail.
  const high = await checkInBrowser(
    t,
    `<div style="background:#fff"><div style="background:color-mix(in srgb, #000 100%, #fff)"><p id="high-mix" style="color:#fff">High mix</p></div></div>`,
  );
  assert.equal(high.status, "pass");
  assert.equal(high.measurements.matched, 1);

  // Foreground color(srgb ...) and color(srgb ... / a) composite identically to rgb()/rgba().
  const fg = await checkInBrowser(
    t,
    `<div style="background:#fff">` +
      `<p id="fg-low" style="color:color-mix(in srgb, #000 30%, transparent)">Low fg</p>` +
      `<p id="fg-high" style="color:color-mix(in srgb, #000 100%, #fff)">High fg</p>` +
      `</div>`,
  );
  assert.equal(fg.status, "fail");
  assert.equal(fg.measurements.matched, 2);
  assert.equal(fg.measurements.unmeasurable, 0);
  assert.deepEqual(fg.measurements.failures.map((failure) => failure.selector), ["#fg-low"]);
});

test("contrast measures opaque color-mix(in srgb, ...) covering a background image and leaves translucent mixes unmeasurable", async (t) => {
  const image = "background-image:linear-gradient(#000,#fff)";
  const result = await checkInBrowser(
    t,
    `<div style="${image}">` +
      `<div style="background:color-mix(in srgb, #fff 100%, #000)"><p id="covered" style="color:#000">Image covered</p></div>` +
      `<div style="background:color-mix(in srgb, #fff 50%, transparent)"><p style="color:#000">Image shows through</p></div>` +
      `</div>`,
  );
  if (result === null) return;
  assert.equal(result.status, "pass");
  assert.equal(result.measurements.matched, 1);
  assert.equal(result.measurements.unmeasurable, 1);
});

test("contrast composites a faded box with a color-mix(in srgb, ...) background as one group", async (t) => {
  const result = await checkInBrowser(
    t,
    `<div style="background:#fff"><div style="opacity:0.5;background:color-mix(in srgb, #000 100%, #fff)"><p id="boxed" style="color:#fff">Boxed</p></div></div>`,
  );
  if (result === null) return;
  assert.equal(result.status, "fail");
  assert.deepEqual(result.measurements.failures.map((failure) => [failure.selector, failure.ratio]), [["#boxed", 3.98]]);
});

test("contrast counts unsupported non-transparent background color spaces as unmeasurable instead of dropping them", async (t) => {
  const result = await checkInBrowser(
    t,
    `<div style="background:#fff">` +
      `<div style="background:oklch(0.6 0.15 200)"><p style="color:#000">Direct oklch</p></div>` +
      `<div style="background:oklch(0.6 0.15 200)"><div style="opacity:0.5;background:#fff"><p style="color:#000">Faded over oklch</p></div></div>` +
      `<div style="background:oklch(0.6 0.15 200)"><div style="background:color-mix(in srgb, #fff 100%, #000)"><p id="covered" style="color:#000">Covered oklch</p></div></div>` +
      `<div style="background:oklch(0.6 0.15 200 / 0)"><p id="alpha-zero" style="color:#000">Zero-alpha oklch</p></div>` +
      `</div>`,
  );
  if (result === null) return;
  assert.equal(result.status, "pass");
  assert.equal(result.measurements.matched, 2);
  assert.equal(result.measurements.unmeasurable, 2);

  // srgb-linear is not srgb and must also be counted unmeasurable.
  const linear = await checkInBrowser(
    t,
    `<div style="background:color(srgb-linear 0.5 0.5 0.5)"><p style="color:#000">Linear sRGB</p></div>`,
  );
  assert.equal(linear.status, "skipped");
  assert.equal(linear.measurements.matched, 0);
  assert.equal(linear.measurements.unmeasurable, 1);
});
