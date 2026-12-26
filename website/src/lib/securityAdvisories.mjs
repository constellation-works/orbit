import { readFile } from 'node:fs/promises';
import { defineHastPlugin, markdownToHtml } from 'satteri';
import { inlineCodeWrap } from '../../plugins/inline-code.mjs';
// Imported, not read by path: the build bundles the module into a chunk elsewhere in dist/,
// where a path relative to import.meta.url points at nothing.
import defaultSnapshot from '../data/security-advisories.json' with { type: 'json' };

export const GITHUB_ADVISORIES_API_URL =
  'https://api.github.com/repos/constellation-works/orbit/security-advisories?state=published&per_page=100';
export const SECURITY_POLICY_REPORT_URL =
  'https://github.com/constellation-works/orbit/security/advisories/new';
export const SITE_ORIGIN = 'https://orbit-cli.com';

const GHSA_RE = /^GHSA-[a-z0-9]{4}-[a-z0-9]{4}-[a-z0-9]{4}$/i;
const SAFE_LINK_SCHEMES = new Set(['https:', 'http:', 'mailto:']);
const SAFE_IMAGE_SCHEMES = new Set(['https:', 'http:']);
const MAX_PAGES = 50;
const FETCH_TIMEOUT_MS = 15_000;

let processCachePromise = null;

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function nonEmptyString(value) {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null;
}

function isSafeHttpUrl(raw) {
  if (typeof raw !== 'string') return false;
  try {
    const parsed = new URL(raw);
    return parsed.protocol === 'https:' || parsed.protocol === 'http:';
  } catch {
    return false;
  }
}

function isSafeLinkHref(raw) {
  if (typeof raw !== 'string') return false;
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith('/') || trimmed.startsWith('#')) {
    return !trimmed.startsWith('//');
  }
  try {
    const parsed = new URL(trimmed);
    return SAFE_LINK_SCHEMES.has(parsed.protocol);
  } catch {
    return false;
  }
}

function isSafeImageSrc(raw) {
  if (typeof raw !== 'string') return false;
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith('/')) {
    return !trimmed.startsWith('//');
  }
  try {
    const parsed = new URL(trimmed);
    return SAFE_IMAGE_SCHEMES.has(parsed.protocol);
  } catch {
    return false;
  }
}

/**
 * Parse a GitHub Link header and return the `rel="next"` URL if present.
 */
export function parseNextLink(linkHeader) {
  if (typeof linkHeader !== 'string' || !linkHeader.trim()) return null;
  for (const part of linkHeader.split(/,(?=\s*<)/)) {
    const match = /^\s*<([^>]+)>\s*;(.*)$/u.exec(part);
    if (!match) continue;
    const [, url, params] = match;
    if (/(?:^|;)\s*rel\s*=\s*(?:"[^"]*\bnext\b[^"]*"|'[^']*\bnext\b[^']*'|\bnext\b)/i.test(params)) {
      return url;
    }
  }
  return null;
}

/**
 * Validate a raw GitHub security-advisories array and filter to active published items.
 */
export function validateAndFilterRawAdvisories(records) {
  if (!Array.isArray(records)) {
    throw new Error('GitHub advisories API returned an unexpected non-array payload');
  }

  const seen = new Set();
  const active = [];

  for (const [index, entry] of records.entries()) {
    if (!isPlainObject(entry)) {
      throw new Error(`Advisory entry ${index} has an unexpected non-object shape`);
    }
    const ghsaId = nonEmptyString(entry.ghsa_id);
    if (!ghsaId || !GHSA_RE.test(ghsaId)) {
      throw new Error(`Advisory entry ${index} is missing a valid ghsa_id`);
    }
    const summary = nonEmptyString(entry.summary);
    if (!summary) {
      throw new Error(`Advisory ${ghsaId} is missing a summary`);
    }
    const htmlUrl = nonEmptyString(entry.html_url);
    if (!htmlUrl || !isSafeHttpUrl(htmlUrl)) {
      throw new Error(`Advisory ${ghsaId} is missing a valid html_url`);
    }
    if (entry.state !== 'published') {
      continue;
    }
    if (nonEmptyString(entry.withdrawn_at)) {
      continue;
    }
    const dedupeKey = ghsaId.toUpperCase();
    if (seen.has(dedupeKey)) continue;
    seen.add(dedupeKey);
    active.push(entry);
  }

  return active;
}

/**
 * Format an ISO timestamp as YYYY-MM-DD (UTC) for compact display.
 */
export function formatIsoDate(iso) {
  const value = nonEmptyString(iso);
  if (!value) return null;
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return null;
  return new Date(timestamp).toISOString().slice(0, 10);
}

function formatSeverity(rawSeverity) {
  const value = nonEmptyString(rawSeverity);
  if (!value) return null;
  const lower = value.toLowerCase();
  if (lower === 'low') return 'Low';
  if (lower === 'moderate') return 'Moderate';
  if (lower === 'medium') return 'Medium';
  if (lower === 'high') return 'High';
  if (lower === 'critical') return 'Critical';
  return value.charAt(0).toUpperCase() + value.slice(1);
}

function extractCvss(entry) {
  const candidates = [
    { version: '4.0', data: entry.cvss_severities?.cvss_v4 },
    { version: '3.x', data: entry.cvss_severities?.cvss_v3 },
    { version: null, data: entry.cvss },
  ];
  for (const candidate of candidates) {
    if (!isPlainObject(candidate.data)) continue;
    const score = typeof candidate.data.score === 'number' && Number.isFinite(candidate.data.score)
      ? candidate.data.score
      : null;
    const vectorString = nonEmptyString(candidate.data.vector_string);
    if (score !== null || vectorString) {
      return {
        score,
        vectorString,
        version: candidate.version,
      };
    }
  }
  return null;
}

function extractCwes(entry) {
  const list = [];
  const seen = new Set();
  if (Array.isArray(entry.cwes)) {
    for (const item of entry.cwes) {
      if (!isPlainObject(item)) continue;
      const id = nonEmptyString(item.cwe_id);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      list.push({ id, name: nonEmptyString(item.name) });
    }
  }
  if (list.length === 0 && Array.isArray(entry.cwe_ids)) {
    for (const rawId of entry.cwe_ids) {
      const id = nonEmptyString(rawId);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      list.push({ id, name: null });
    }
  }
  return list;
}

function extractVulnerabilities(entry) {
  if (!Array.isArray(entry.vulnerabilities)) return [];
  const list = [];
  for (const item of entry.vulnerabilities) {
    if (!isPlainObject(item)) continue;
    const packageName = nonEmptyString(item.package?.name);
    const ecosystem = nonEmptyString(item.package?.ecosystem);
    const vulnerableVersionRange = nonEmptyString(item.vulnerable_version_range);
    const patchedVersions = nonEmptyString(item.patched_versions);
    if (!packageName && !vulnerableVersionRange && !patchedVersions) continue;
    list.push({
      packageName,
      ecosystem,
      vulnerableVersionRange,
      patchedVersions,
    });
  }
  return list;
}

function extractReferences(entry) {
  const refs = [];
  const seen = new Set();
  const pushRef = (url, label) => {
    const cleanUrl = nonEmptyString(url);
    if (!cleanUrl || !isSafeHttpUrl(cleanUrl) || seen.has(cleanUrl)) return;
    seen.add(cleanUrl);
    refs.push({ url: cleanUrl, label: nonEmptyString(label) ?? cleanUrl });
  };

  pushRef(entry.html_url, entry.html_url);
  if (Array.isArray(entry.references)) {
    for (const ref of entry.references) {
      if (typeof ref === 'string') {
        pushRef(ref, ref);
      } else if (isPlainObject(ref)) {
        pushRef(ref.url, ref.label ?? ref.url);
      }
    }
  }
  return refs;
}

function extractCredits(entry) {
  const credits = [];
  const seen = new Set();

  if (Array.isArray(entry.credits_detailed) && entry.credits_detailed.length > 0) {
    for (const item of entry.credits_detailed) {
      if (!isPlainObject(item)) continue;
      const login = nonEmptyString(item.user?.login) ?? nonEmptyString(item.login);
      if (!login) continue;
      const htmlUrl = nonEmptyString(item.user?.html_url);
      const type = nonEmptyString(item.type);
      const key = `${login}|${type ?? ''}`;
      if (seen.has(key)) continue;
      seen.add(key);
      credits.push({
        name: login,
        url: htmlUrl && isSafeHttpUrl(htmlUrl) ? htmlUrl : null,
        type,
      });
    }
  }

  if (credits.length === 0 && Array.isArray(entry.credits)) {
    for (const item of entry.credits) {
      if (typeof item === 'string') {
        const name = nonEmptyString(item);
        if (!name || seen.has(name)) continue;
        seen.add(name);
        credits.push({ name, url: null, type: null });
      } else if (isPlainObject(item)) {
        const name = nonEmptyString(item.login) ?? nonEmptyString(item.name);
        if (!name) continue;
        const type = nonEmptyString(item.type);
        const key = `${name}|${type ?? ''}`;
        if (seen.has(key)) continue;
        seen.add(key);
        const url = nonEmptyString(item.html_url);
        credits.push({
          name,
          url: url && isSafeHttpUrl(url) ? url : null,
          type,
        });
      }
    }
  }

  return credits;
}

/**
 * Derive a concise affected component from the advisory's own data, falling back
 * to the package name when nothing more specific exists.
 */
export function deriveAffectedComponent(entry, vulnerabilities, cwes) {
  const description = typeof entry.description === 'string' ? entry.description : '';
  const explicitMatch = /^(?:[-*]\s*)?(?:Affected\s+component|Component)\s*:\s*(.+)$/im.exec(
    description,
  );
  if (explicitMatch) {
    const cleaned = explicitMatch[1].replace(/`/g, '').replace(/[.\s]+$/u, '').trim();
    if (cleaned) return cleaned;
  }

  const summary = typeof entry.summary === 'string' ? entry.summary.trim() : '';
  const summaryPrefix = /^(Orbit\s+[^:\n]{1,50}):/i.exec(summary);
  if (summaryPrefix) {
    const area = summaryPrefix[1].trim();
    if (area) return area;
  }

  const affectedSentence = /^Affected:\s*([^\n.]+)/im.exec(description);
  if (affectedSentence) {
    const cleaned = affectedSentence[1].replace(/`/g, '').trim();
    if (cleaned && cleaned.length <= 64) return cleaned;
  }

  const packageNames = [...new Set(vulnerabilities.map((v) => v.packageName).filter(Boolean))];
  if (packageNames.length > 0) {
    return packageNames.join(', ');
  }

  if (cwes.length > 0) {
    return cwes.map((c) => (c.name ? `${c.id} (${c.name})` : c.id)).join(', ');
  }

  return null;
}

function summarizeVersionField(vulnerabilities, field) {
  const entries = vulnerabilities
    .map((v) => ({ pkg: v.packageName, value: v[field] }))
    .filter((v) => v.value);
  if (entries.length === 0) return [];
  const distinctPkgs = new Set(entries.map((e) => e.pkg).filter(Boolean));
  if (distinctPkgs.size <= 1) {
    return [...new Set(entries.map((e) => e.value))];
  }
  return entries.map((e) => (e.pkg ? `${e.pkg}: ${e.value}` : e.value));
}

const sanitizeAdvisoryMarkdown = defineHastPlugin({
  name: 'sanitize-advisory-markdown',
  raw(node) {
    // Render literal angle-bracket tokens (such as `<link to the fixed release>`)
    // as escaped text instead of passing raw HTML tags through to the browser.
    return { type: 'text', value: node.value };
  },
  element: [
    {
      filter: ['script', 'style', 'iframe', 'object', 'embed'],
      visit(node, ctx) {
        ctx.removeNode(node);
      },
    },
    {
      filter: ['h1'],
      visit(node) {
        return { ...node, tagName: 'h2' };
      },
    },
    {
      filter: ['a'],
      visit(node) {
        const href = node.properties?.href;
        if (!isSafeLinkHref(href)) {
          return {
            type: 'element',
            tagName: 'span',
            properties: {},
            children: node.children || [],
          };
        }
      },
    },
    {
      filter: ['img'],
      visit(node, ctx) {
        const src = node.properties?.src;
        if (!isSafeImageSrc(src)) {
          ctx.removeNode(node);
        }
      },
    },
  ],
});

/**
 * Render advisory Markdown to sanitized HTML matching the site's inline-code policy.
 */
export async function renderAdvisoryMarkdown(markdown) {
  const source = nonEmptyString(markdown);
  if (!source) return '';
  const result = await markdownToHtml(source, {
    hastPlugins: [sanitizeAdvisoryMarkdown, inlineCodeWrap],
  });
  return result.html.trim();
}

/**
 * Normalize one validated raw GitHub advisory record for display and Atom output.
 */
export async function normalizeAdvisory(entry) {
  const ghsaId = entry.ghsa_id.trim();
  const cveId = nonEmptyString(entry.cve_id);
  const summary = entry.summary.trim();
  const createdAt = nonEmptyString(entry.created_at);
  const publishedAt = nonEmptyString(entry.published_at);
  const updatedAt = nonEmptyString(entry.updated_at) ?? publishedAt ?? createdAt;
  const vulnerabilities = extractVulnerabilities(entry);
  const cwes = extractCwes(entry);
  const affectedComponent = deriveAffectedComponent(entry, vulnerabilities, cwes);
  const affectedVersions = summarizeVersionField(vulnerabilities, 'vulnerableVersionRange');
  const patchedVersions = summarizeVersionField(vulnerabilities, 'patchedVersions');
  const packageNames = [...new Set(vulnerabilities.map((v) => v.packageName).filter(Boolean))];
  const severity = formatSeverity(entry.severity);
  const cvss = extractCvss(entry);
  const references = extractReferences(entry);
  const credits = extractCredits(entry);
  const description = nonEmptyString(entry.description) ?? '';
  const descriptionHtml = await renderAdvisoryMarkdown(description);

  return {
    ghsaId,
    cveId,
    summary,
    createdAt,
    createdDate: formatIsoDate(createdAt),
    publishedAt,
    publishedDate: formatIsoDate(publishedAt),
    updatedAt,
    htmlUrl: entry.html_url.trim(),
    affectedComponent,
    packageNames,
    vulnerabilities,
    affectedVersions,
    patchedVersions,
    severity,
    cvss,
    cwes,
    references,
    credits,
    description,
    descriptionHtml,
  };
}

function advisorySortTimestamp(entry) {
  const candidate = entry.publishedAt ?? entry.createdAt ?? entry.updatedAt;
  if (!candidate) return 0;
  const ms = Date.parse(candidate);
  return Number.isFinite(ms) ? ms : 0;
}

export async function normalizeAndSortAdvisories(rawRecords) {
  const active = validateAndFilterRawAdvisories(rawRecords);
  const normalized = await Promise.all(active.map(normalizeAdvisory));
  normalized.sort((a, b) => {
    const diff = advisorySortTimestamp(b) - advisorySortTimestamp(a);
    if (diff !== 0) return diff;
    return a.ghsaId.localeCompare(b.ghsaId);
  });
  return normalized;
}

/**
 * Fetch all pages of published repository security advisories from GitHub.
 */
export async function fetchPublishedAdvisoriesFromGitHub({
  apiUrl = GITHUB_ADVISORIES_API_URL,
  fetchFn = globalThis.fetch,
} = {}) {
  if (typeof fetchFn !== 'function') {
    throw new Error('No fetch implementation available to query GitHub security advisories');
  }

  const allRecords = [];
  const visitedUrls = new Set();
  let nextUrl = apiUrl;

  while (nextUrl) {
    if (visitedUrls.has(nextUrl)) {
      throw new Error(`Pagination loop detected while fetching advisories: ${nextUrl}`);
    }
    if (visitedUrls.size >= MAX_PAGES) {
      throw new Error(`Exceeded maximum pagination depth (${MAX_PAGES}) fetching advisories`);
    }
    visitedUrls.add(nextUrl);

    const response = await fetchFn(nextUrl, {
      headers: {
        Accept: 'application/vnd.github+json',
        'X-GitHub-Api-Version': '2022-11-28',
        'User-Agent': 'orbit-website-build',
      },
      signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
    });

    if (!response.ok) {
      throw new Error(
        `GitHub advisories API returned HTTP ${response.status}${response.statusText ? ` ${response.statusText}` : ''}`,
      );
    }

    let payload;
    try {
      payload = await response.json();
    } catch (error) {
      throw new Error(`GitHub advisories API returned invalid JSON: ${error.message}`);
    }

    if (!Array.isArray(payload)) {
      throw new Error('GitHub advisories API returned an unexpected non-array JSON payload');
    }

    allRecords.push(...payload);
    nextUrl = parseNextLink(response.headers?.get?.('link') ?? null);
  }

  return validateAndFilterRawAdvisories(allRecords);
}

/**
 * Validate a parsed snapshot document. Returns its advisories and the time it was fetched.
 */
function readSnapshotDocument(parsed, label) {
  const rawList = Array.isArray(parsed)
    ? parsed
    : isPlainObject(parsed) && Array.isArray(parsed.advisories)
      ? parsed.advisories
      : null;
  if (!rawList) {
    throw new Error(`Advisory snapshot ${label} has an unexpected structure`);
  }
  return {
    advisories: validateAndFilterRawAdvisories(rawList),
    fetchedAt: isPlainObject(parsed) ? nonEmptyString(parsed.fetchedAt) : null,
  };
}

/**
 * Read the last-good snapshot. With no path it is the tracked list bundled into the module;
 * a path reads that file instead, and null reads no snapshot at all.
 */
async function readSnapshot(snapshotPath) {
  if (snapshotPath === undefined) {
    return readSnapshotDocument(defaultSnapshot, 'src/data/security-advisories.json');
  }
  if (!snapshotPath) return null;
  let text;
  try {
    text = await readFile(snapshotPath, 'utf8');
  } catch (error) {
    if (error && error.code === 'ENOENT') return null;
    throw new Error(`Unable to read advisory snapshot at ${snapshotPath}: ${error.message}`);
  }
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    throw new Error(`Invalid JSON in advisory snapshot ${snapshotPath}: ${error.message}`);
  }
  return readSnapshotDocument(parsed, snapshotPath);
}

/**
 * Load published security advisories for the website build.
 *
 * Always attempts a live paginated fetch from GitHub first. If the live fetch
 * fails, is rate-limited, returns an unexpected shape, or returns zero
 * advisories when the last-good snapshot had advisories, falls back to the
 * last-good snapshot (the tracked src/data/security-advisories.json unless
 * snapshotPath is given) when it holds advisories, or fails with a clear
 * one-line error if no valid snapshot exists.
 */
export async function loadSecurityAdvisories(options = {}) {
  const useDefaultCache = Object.keys(options).length === 0;
  if (useDefaultCache && processCachePromise) {
    return processCachePromise;
  }

  const run = async () => {
    const {
      apiUrl = GITHUB_ADVISORIES_API_URL,
      fetchFn = globalThis.fetch,
      snapshotPath,
      fallbackToSnapshot = true,
      logger = console,
    } = options;

    let snapshot = null;
    let snapshotError = null;
    try {
      snapshot = await readSnapshot(snapshotPath);
    } catch (error) {
      snapshotError = error;
    }
    const snapshotCount = snapshot ? snapshot.advisories.length : 0;

    try {
      const liveRaw = await fetchPublishedAdvisoriesFromGitHub({ apiUrl, fetchFn });
      if (liveRaw.length === 0 && snapshotCount > 0) {
        throw new Error(
          `GitHub advisories API returned 0 published advisories while previous snapshot held ${snapshotCount}`,
        );
      }
      if (liveRaw.length === 0 && snapshotCount === 0) {
        throw new Error(
          'GitHub advisories API returned 0 published advisories and no non-empty fallback snapshot exists',
        );
      }
      return await normalizeAndSortAdvisories(liveRaw);
    } catch (fetchError) {
      if (fallbackToSnapshot && snapshotCount > 0) {
        const fetchedOn = formatIsoDate(snapshot.fetchedAt);
        logger?.warn?.(
          `[security-advisories] Live fetch failed (${fetchError.message}); using last-good generated snapshot ${fetchedOn ? `fetched ${fetchedOn}` : 'with no fetch date'}.`,
        );
        return await normalizeAndSortAdvisories(snapshot.advisories);
      }
      const detail = snapshotError ? `${fetchError.message}; ${snapshotError.message}` : fetchError.message;
      throw new Error(`Failed to load Orbit security advisories: ${detail}`);
    }
  };

  if (useDefaultCache) {
    processCachePromise = run().catch((error) => {
      processCachePromise = null;
      throw error;
    });
    return processCachePromise;
  }

  return run();
}

function escapeXml(value) {
  return String(value)
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/gu, '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

function toRfc3339(iso) {
  const value = nonEmptyString(iso);
  if (!value) return null;
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return null;
  return new Date(ms).toISOString();
}

/**
 * Render an Atom 1.0 feed for the normalized published advisories.
 */
export function renderAtomFeed(advisories, { siteOrigin = SITE_ORIGIN } = {}) {
  const origin = siteOrigin.replace(/\/+$/u, '');
  const feedUrl = `${origin}/security/advisories.atom`;
  const indexUrl = `${origin}/security/`;

  const updatedTimestamps = advisories
    .map((a) => toRfc3339(a.updatedAt ?? a.publishedAt ?? a.createdAt))
    .filter(Boolean)
    .sort();
  const feedUpdated =
    updatedTimestamps[updatedTimestamps.length - 1] ?? new Date(0).toISOString();

  const entriesXml = advisories
    .map((advisory) => {
      const entryUrl = `${origin}/security/${encodeURIComponent(advisory.ghsaId)}/`;
      const published = toRfc3339(advisory.publishedAt);
      const updated = toRfc3339(advisory.updatedAt ?? advisory.publishedAt ?? advisory.createdAt) ?? feedUpdated;
      const lines = [
        '  <entry>',
        `    <id>${escapeXml(entryUrl)}</id>`,
        `    <title>${escapeXml(`${advisory.ghsaId}: ${advisory.summary}`)}</title>`,
        `    <link href="${escapeXml(entryUrl)}" rel="alternate" type="text/html" />`,
        `    <link href="${escapeXml(advisory.htmlUrl)}" rel="related" type="text/html" />`,
      ];
      if (published) {
        lines.push(`    <published>${escapeXml(published)}</published>`);
      }
      lines.push(`    <updated>${escapeXml(updated)}</updated>`);
      lines.push(`    <summary type="text">${escapeXml(advisory.summary)}</summary>`);
      if (advisory.descriptionHtml) {
        lines.push(`    <content type="html">${escapeXml(advisory.descriptionHtml)}</content>`);
      }
      lines.push('  </entry>');
      return lines.join('\n');
    })
    .join('\n');

  return [
    '<?xml version="1.0" encoding="utf-8"?>',
    '<feed xmlns="http://www.w3.org/2005/Atom">',
    `  <id>${escapeXml(indexUrl)}</id>`,
    '  <title>Orbit Security Advisories</title>',
    '  <subtitle>Published security advisories for Orbit.</subtitle>',
    `  <link href="${escapeXml(feedUrl)}" rel="self" type="application/atom+xml" />`,
    `  <link href="${escapeXml(indexUrl)}" rel="alternate" type="text/html" />`,
    `  <updated>${escapeXml(feedUpdated)}</updated>`,
    '  <author>',
    '    <name>Orbit</name>',
    '  </author>',
    entriesXml,
    '</feed>',
    '',
  ].join('\n');
}
