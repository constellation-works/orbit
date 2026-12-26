import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  deriveAffectedComponent,
  fetchPublishedAdvisoriesFromGitHub,
  formatIsoDate,
  loadSecurityAdvisories,
  normalizeAdvisory,
  normalizeAndSortAdvisories,
  parseNextLink,
  renderAdvisoryMarkdown,
  renderAtomFeed,
} from '../src/lib/securityAdvisories.mjs';

function makeAdvisory(overrides = {}) {
  return {
    ghsa_id: 'GHSA-aaaa-bbbb-cccc',
    cve_id: null,
    html_url: 'https://github.com/constellation-works/orbit/security/advisories/GHSA-aaaa-bbbb-cccc',
    summary: 'Orbit dashboard: example advisory summary',
    description: '### Impact\n\nExample `code/path` impact with <link to release>.',
    severity: 'low',
    state: 'published',
    created_at: null,
    published_at: '2026-12-07T09:22:06Z',
    updated_at: '2026-12-07T09:22:06Z',
    withdrawn_at: null,
    vulnerabilities: [
      {
        package: { ecosystem: 'npm', name: '@orbit-tools/cli' },
        vulnerable_version_range: '>= 0.28.1, <= 0.58.0',
        patched_versions: '0.58.1',
      },
    ],
    cvss: { vector_string: null, score: null },
    cvss_severities: {
      cvss_v3: { vector_string: null, score: null },
      cvss_v4: { vector_string: null, score: null },
    },
    cwes: [],
    cwe_ids: [],
    credits: [],
    credits_detailed: [],
    ...overrides,
  };
}

function makeResponse(body, { status = 200, statusText = 'OK', link = null } = {}) {
  const headers = new Map();
  if (link) headers.set('link', link);
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText,
    headers: {
      get: (name) => headers.get(name.toLowerCase()) ?? null,
    },
    async json() {
      if (typeof body === 'string') {
        return JSON.parse(body);
      }
      return body;
    },
  };
}

// 1. Pagination and withdrawn filtering
{
  const page1Url = 'https://api.example.test/advisories?state=published&per_page=100';
  const page2Url = 'https://api.example.test/advisories?state=published&per_page=100&page=2';

  const calls = [];
  const fetchFn = async (url) => {
    calls.push(url);
    if (url === page1Url) {
      return makeResponse(
        [
          makeAdvisory({
            ghsa_id: 'GHSA-1111-1111-1111',
            published_at: '2026-12-01T00:00:00Z',
          }),
          makeAdvisory({
            ghsa_id: 'GHSA-2222-2222-2222',
            published_at: '2026-12-02T00:00:00Z',
            withdrawn_at: '2026-12-03T00:00:00Z',
          }),
        ],
        { link: `<${page2Url}>; rel="next", <${page2Url}>; rel="last"` },
      );
    }
    if (url === page2Url) {
      return makeResponse([
        makeAdvisory({
          ghsa_id: 'GHSA-3333-3333-3333',
          published_at: '2026-12-05T00:00:00Z',
        }),
        makeAdvisory({
          ghsa_id: 'GHSA-4444-4444-4444',
          state: 'draft',
        }),
      ]);
    }
    throw new Error(`Unexpected URL: ${url}`);
  };

  assert.equal(parseNextLink(`<${page2Url}>; rel="next"`), page2Url);
  assert.equal(parseNextLink(`<${page2Url}>; rel="prev"`), null);

  const raw = await fetchPublishedAdvisoriesFromGitHub({ apiUrl: page1Url, fetchFn });
  assert.deepEqual(calls, [page1Url, page2Url]);
  assert.deepEqual(
    raw.map((a) => a.ghsa_id),
    ['GHSA-1111-1111-1111', 'GHSA-3333-3333-3333'],
    'Pagination must collect active published items and filter out withdrawn/non-published entries',
  );

  const sorted = await normalizeAndSortAdvisories(raw);
  assert.deepEqual(
    sorted.map((a) => a.ghsaId),
    ['GHSA-3333-3333-3333', 'GHSA-1111-1111-1111'],
    'Advisories must sort newest published_at first',
  );
}

// 2. Field extraction, omission of empty fields, component derivation, Markdown sanitization
{
  const minimal = await normalizeAdvisory(makeAdvisory());
  assert.equal(minimal.cveId, null);
  assert.equal(minimal.createdDate, null);
  assert.equal(minimal.publishedDate, '2026-12-07');
  assert.equal(minimal.affectedComponent, 'Orbit dashboard');
  assert.equal(minimal.severity, 'Low');
  assert.equal(minimal.cvss, null);
  assert.deepEqual(minimal.credits, []);
  assert.deepEqual(minimal.references, [
    {
      url: 'https://github.com/constellation-works/orbit/security/advisories/GHSA-aaaa-bbbb-cccc',
      label: 'https://github.com/constellation-works/orbit/security/advisories/GHSA-aaaa-bbbb-cccc',
    },
  ]);
  assert.match(minimal.descriptionHtml, /&lt;link to release&gt;/u);

  const rich = await normalizeAdvisory(
    makeAdvisory({
      ghsa_id: 'GHSA-9999-8888-7777',
      cve_id: 'CVE-2026-99999',
      summary: 'Sandbox path escape',
      description:
        'Component: `orbit-exec`.\n\nDetails with <script>alert(1)</script> and [bad](javascript:alert(1)).',
      severity: 'high',
      created_at: '2026-12-01T10:00:00Z',
      cvss_severities: {
        cvss_v3: { score: 8.2, vector_string: 'CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:C/C:H/I:H/A:N' },
      },
      cwes: [{ cwe_id: 'CWE-59', name: 'Improper Link Resolution Before File Access' }],
      references: ['https://orbit-cli.com/changelog/'],
      credits_detailed: [
        { user: { login: 'researcher', html_url: 'https://github.com/researcher' }, type: 'finder' },
      ],
    }),
  );
  assert.equal(rich.cveId, 'CVE-2026-99999');
  assert.equal(rich.createdDate, '2026-12-01');
  assert.equal(rich.affectedComponent, 'orbit-exec');
  assert.equal(rich.severity, 'High');
  assert.deepEqual(rich.cvss, {
    score: 8.2,
    vectorString: 'CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:C/C:H/I:H/A:N',
    version: '3.x',
  });
  assert.equal(rich.cwes.length, 1);
  assert.equal(rich.references.length, 2);
  assert.deepEqual(rich.credits, [
    { name: 'researcher', url: 'https://github.com/researcher', type: 'finder' },
  ]);
  assert.ok(!rich.descriptionHtml.includes('<script>'));
  assert.ok(!rich.descriptionHtml.includes('javascript:'));

  // Package fallback when no component line or Orbit <area>: prefix exists
  const fallbackComponent = deriveAffectedComponent(
    { summary: 'Unprefixed vulnerability', description: 'Something happened.' },
    [{ packageName: '@orbit-tools/cli', ecosystem: 'npm', vulnerableVersionRange: '< 1.0.0', patchedVersions: '1.0.0' }],
    [],
  );
  assert.equal(fallbackComponent, '@orbit-tools/cli');

  // Markdown rendering wraps inline code and escapes raw HTML
  const rendered = await renderAdvisoryMarkdown('Use `orbit run/ship` safely <img src="x" onerror="alert(1)">');
  assert.match(rendered, /orbit-code-box/u);
  assert.ok(!rendered.includes('<img'), 'raw HTML img tag must not pass through unescaped');
  assert.match(rendered, /&lt;img\b/u, 'raw HTML must be escaped as literal text');
}

// 3. Degrade safely rules with fixtures
const tempDir = await mkdtemp(join(tmpdir(), 'orbit-advisories-test-'));
try {
  const snapshotPath = join(tempDir, 'snapshot.json');
  const snapshotPayload = {
    source: 'https://api.example.test/advisories',
    fetchedAt: '2026-12-07T10:00:00Z',
    advisories: [makeAdvisory({ ghsa_id: 'GHSA-5555-6666-7777' })],
  };
  await writeFile(snapshotPath, JSON.stringify(snapshotPayload), 'utf8');

  const warnings = [];
  const logger = { warn: (msg) => warnings.push(msg) };

  // Network error -> falls back to last-good snapshot
  const netFallback = await loadSecurityAdvisories({
    snapshotPath,
    logger,
    fetchFn: async () => {
      throw new Error('ECONNREFUSED');
    },
  });
  assert.equal(netFallback.length, 1);
  assert.equal(netFallback[0].ghsaId, 'GHSA-5555-6666-7777');
  assert.match(warnings.at(-1), /ECONNREFUSED/u);
  assert.match(warnings.at(-1), /using last-good generated snapshot fetched 2026-12-07\.$/u);

  // HTTP 403 rate limit -> falls back to last-good snapshot
  const rateFallback = await loadSecurityAdvisories({
    snapshotPath,
    logger,
    fetchFn: async () => makeResponse({ message: 'API rate limit exceeded' }, { status: 403, statusText: 'Forbidden' }),
  });
  assert.equal(rateFallback[0].ghsaId, 'GHSA-5555-6666-7777');

  // Unexpected JSON shape (object instead of array) -> falls back
  const shapeFallback = await loadSecurityAdvisories({
    snapshotPath,
    logger,
    fetchFn: async () => makeResponse({ unexpected: true }),
  });
  assert.equal(shapeFallback[0].ghsaId, 'GHSA-5555-6666-7777');

  // Successful fetch returning zero advisories when previous snapshot had some -> treated as failure & falls back
  const emptyFallback = await loadSecurityAdvisories({
    snapshotPath,
    logger,
    fetchFn: async () => makeResponse([]),
  });
  assert.equal(emptyFallback.length, 1);
  assert.match(warnings.at(-1), /0 published advisories/u);

  // An empty snapshot is not a last-good fallback for an empty live result.
  const emptySnapshotPath = join(tempDir, 'empty-snapshot.json');
  await writeFile(emptySnapshotPath, JSON.stringify({ advisories: [] }), 'utf8');
  await assert.rejects(
    () =>
      loadSecurityAdvisories({
        snapshotPath: emptySnapshotPath,
        fetchFn: async () => makeResponse([]),
      }),
    /no non-empty fallback snapshot exists/u,
  );

  // Without a snapshot (or fallback disabled), failure throws a clear one-line error
  await assert.rejects(
    () =>
      loadSecurityAdvisories({
        snapshotPath: join(tempDir, 'missing.json'),
        fetchFn: async () => makeResponse([], { status: 503, statusText: 'Service Unavailable' }),
      }),
    /Failed to load Orbit security advisories: GitHub advisories API returned HTTP 503/u,
  );

  await assert.rejects(
    () =>
      loadSecurityAdvisories({
        snapshotPath,
        fallbackToSnapshot: false,
        fetchFn: async () => makeResponse([]),
      }),
    /0 published advisories while previous snapshot held 1/u,
  );

  // No snapshot at all (snapshotPath: null) -> the same one-line error, not a crash
  await assert.rejects(
    () =>
      loadSecurityAdvisories({
        snapshotPath: null,
        fetchFn: async () => makeResponse([], { status: 403, statusText: 'Forbidden' }),
      }),
    /Failed to load Orbit security advisories: GitHub advisories API returned HTTP 403 Forbidden$/u,
  );
} finally {
  await rm(tempDir, { recursive: true, force: true });
}

// 3b. No snapshotPath given: the tracked list is found without a path. The build bundles it into
// the module chunk, so this must not depend on where the module file sits.
{
  const tracked = JSON.parse(
    await readFile(new URL('../src/data/security-advisories.json', import.meta.url), 'utf8'),
  );
  const warnings = [];
  const bundled = await loadSecurityAdvisories({
    logger: { warn: (msg) => warnings.push(msg) },
    fetchFn: async () => {
      throw new Error('GitHub advisories API returned HTTP 403 rate limit exceeded');
    },
  });
  assert.ok(bundled.length > 0, 'The tracked list must hold advisories for the fallback');
  assert.deepEqual(
    bundled.map((a) => a.ghsaId).sort(),
    tracked.advisories.map((a) => a.ghsa_id).sort(),
    'With no path given, the fallback must be the tracked list',
  );
  assert.equal(
    warnings.at(-1),
    `[security-advisories] Live fetch failed (GitHub advisories API returned HTTP 403 rate limit exceeded); using last-good generated snapshot fetched ${formatIsoDate(tracked.fetchedAt)}.`,
  );
}

// 4. Atom feed rendering & XML escaping
{
  const advisories = await normalizeAndSortAdvisories([
    makeAdvisory({
      ghsa_id: 'GHSA-aaaa-bbbb-cccc',
      summary: 'XSS & injection <test> "quotes"',
      description: 'Impact with `&` and <tag>.',
    }),
  ]);
  const xml = renderAtomFeed(advisories);
  assert.match(xml, /^<\?xml version="1\.0" encoding="utf-8"\?>/u);
  assert.match(xml, /<feed xmlns="http:\/\/www\.w3\.org\/2005\/Atom">/u);
  assert.match(xml, /https:\/\/orbit-cli\.com\/security\/advisories\.atom/u);
  assert.match(xml, /https:\/\/orbit-cli\.com\/security\/GHSA-aaaa-bbbb-cccc\//u);
  assert.match(xml, /&amp;amp;|&amp;/u);
  assert.ok(!xml.includes('<tag>'));
}

console.log('All security advisory data-layer tests passed.');
