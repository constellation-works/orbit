// Text reaches 4.5:1 (3:1 large) against its effective background, as painted
// after background alpha and element opacity.
import { measureInPage, verdict } from "../lib/ui-context.mjs";
export const rule = { id: "ui.contrast", title: "Text contrast meets 4.5:1, 3:1 for large text", severity: "medium", surface: "ui", targets: { views: "*", widths: [1440, 375] } };
export async function check(ctx) {
  const m = await measureInPage(ctx, (H) => {
    const numberToken = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i;
    const parseNumber = (token) => (numberToken.test(token) ? Number.parseFloat(token) : Number.NaN);
    const clamp01 = (v) => Math.min(1, Math.max(0, v));
    const parse = (value) => {
      const str = String(value ?? "").trim();
      const rgb = str.match(/^rgba?\(([^)]+)\)$/i);
      if (rgb) {
        const parts = rgb[1].split(",").map((part) => parseNumber(part.trim()));
        if (parts.length < 3 || parts.length > 4) return null;
        const [r, g, b, a = 1] = parts;
        if (![r, g, b, a].every(Number.isFinite)) return null;
        return { r, g, b, a: clamp01(a) };
      }
      const srgb = str.match(/^color\(\s*srgb\s+([^/)]+?)(?:\s*\/\s*([^)]+))?\s*\)$/i);
      if (srgb) {
        const channels = srgb[1].trim().split(/\s+/);
        if (channels.length !== 3) return null;
        const [r, g, b] = channels.map(parseNumber);
        const a = srgb[2] === undefined ? 1 : parseNumber(srgb[2].trim());
        if (![r, g, b, a].every(Number.isFinite)) return null;
        return { r: clamp01(r) * 255, g: clamp01(g) * 255, b: clamp01(b) * 255, a: clamp01(a) };
      }
      return null;
    };
    const isTransparent = (value) => {
      const str = String(value ?? "").trim().toLowerCase();
      if (str === "" || str === "transparent") return true;
      const alpha = str.match(/\/\s*([^)\s]+)\s*\)$/);
      if (!alpha) return false;
      const token = alpha[1].endsWith("%") ? alpha[1].slice(0, -1) : alpha[1];
      return parseNumber(token) === 0;
    };
    const luminance = (c) => { const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); }; return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b); };
    // Colours are premultiplied by alpha while they are stacked and faded.
    const premultiply = (c) => ({ r: c.r * c.a, g: c.g * c.a, b: c.b * c.a, a: c.a });
    const over = (top, under) => { const k = 1 - top.a; return { r: top.r + under.r * k, g: top.g + under.g * k, b: top.b + under.b * k, a: top.a === 1 || under.a === 1 ? 1 : top.a + under.a * k }; };
    const fade = (c, o) => ({ r: c.r * o, g: c.g * o, b: c.b * o, a: c.a * o });
    const white = { r: 255, g: 255, b: 255, a: 1 };
    // `opacity` fades an element, its own background included, as one group over
    // what is behind it. Walk outwards from the text, carrying the text pixel and
    // the bare background pixel beside it: each element's background goes under
    // both, then its opacity fades both. Null when a background image or an
    // unparseable non-transparent background colour shows through.
    const paintedColors = (el, fg) => {
      let text = premultiply(fg); let bg = { r: 0, g: 0, b: 0, a: 0 };
      for (let node = el; node; node = node.parentElement) {
        const s = getComputedStyle(node);
        if (node !== document.documentElement) {
          if (bg.a < 1 && s.backgroundImage && s.backgroundImage !== "none") return null;
          const color = parse(s.backgroundColor);
          if (color) { const layer = premultiply(color); text = over(text, layer); bg = over(bg, layer); }
          else if (bg.a < 1 && !isTransparent(s.backgroundColor)) return null;
        }
        const opacity = Number.parseFloat(s.opacity);
        text = fade(text, opacity); bg = fade(bg, opacity);
      }
      return { text: over(text, white), bg: over(bg, white) };
    };
    // Text faded out completely is not visible text, so there is nothing to read.
    const fadedOut = (el) => {
      for (let node = el; node; node = node.parentElement) if (Number.parseFloat(getComputedStyle(node).opacity) === 0) return true;
      return false;
    };
    // WCAG 1.4.3 exempts inactive components. Only natively disabled controls count
    // (:disabled also covers controls disabled through a disabled fieldset, except
    // inside its first legend), and their descendants' text. aria-disabled and
    // cosmetic classes or colour tokens do not exempt text.
    const inactiveControl = "button:disabled, input:disabled, select:disabled, textarea:disabled, optgroup:disabled, option:disabled";
    let matched = 0; let unmeasurable = 0; let exempt = 0; const failures = []; const rows = [];
    for (const el of H.all("*")) {
      const ownText = [...el.childNodes].some((node) => node.nodeType === 3 && node.textContent.trim() !== "");
      if (!ownText) continue;
      if (matched >= 300) break;
      const s = getComputedStyle(el);
      if (H.px(s.fontSize) <= 0 || fadedOut(el)) continue;
      const fg = parse(s.color); const painted = fg && paintedColors(el, fg);
      if (!painted) { unmeasurable += 1; continue; }
      matched += 1;
      if (el.closest(inactiveControl)) { exempt += 1; continue; }
      const l1 = luminance(painted.text); const l2 = luminance(painted.bg);
      const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      const size = H.px(s.fontSize); const weight = Number.parseInt(s.fontWeight, 10) || 400;
      const large = size >= 24 || (size >= 18.66 && weight >= 700);
      const needed = large ? 3 : 4.5;
      const row = { ...H.elementFacts(el), ratio: Math.round(ratio * 100) / 100, needed, font_size: s.fontSize, text: (el.textContent ?? "").trim().slice(0, 60) };
      rows.push(row);
      if (ratio < needed) failures.push(row);
      if (failures.length >= 20) break;
    }
    return { matched, unmeasurable, exempt, rows, failures };
  });
  return verdict(ctx, rule, m.matched, m.failures, { unmeasurable: m.unmeasurable, disabled_exempt: m.exempt }, m.rows);
}
