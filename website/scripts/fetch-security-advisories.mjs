import { readFile, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  GITHUB_ADVISORIES_API_URL,
  fetchPublishedAdvisoriesFromGitHub,
} from '../src/lib/securityAdvisories.mjs';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const snapshotPath = process.argv[2]
  ? process.argv[2]
  : join(scriptDir, '..', 'src', 'data', 'security-advisories.json');

let previousCount = 0;
try {
  const existing = JSON.parse(await readFile(snapshotPath, 'utf8'));
  const existingList = Array.isArray(existing) ? existing : existing?.advisories;
  if (Array.isArray(existingList)) {
    previousCount = existingList.length;
  }
} catch {
  // No prior snapshot.
}

const advisories = await fetchPublishedAdvisoriesFromGitHub({
  apiUrl: GITHUB_ADVISORIES_API_URL,
});

if (advisories.length === 0 && previousCount > 0) {
  throw new Error(
    `Refusing to overwrite ${snapshotPath}: API returned 0 published advisories while previous snapshot held ${previousCount}`,
  );
}

const payload = {
  source: GITHUB_ADVISORIES_API_URL,
  fetchedAt: new Date().toISOString(),
  advisories,
};

await writeFile(snapshotPath, `${JSON.stringify(payload, null, 2)}\n`, 'utf8');
console.log(`Wrote ${advisories.length} published advisories to ${snapshotPath}`);
