export interface AdvisoryCvss {
  score: number | null;
  vectorString: string | null;
  version: string | null;
}

export interface AdvisoryCwe {
  id: string;
  name: string | null;
}

export interface AdvisoryVulnerability {
  packageName: string | null;
  ecosystem: string | null;
  vulnerableVersionRange: string | null;
  patchedVersions: string | null;
}

export interface AdvisoryReference {
  url: string;
  label: string;
}

export interface AdvisoryCredit {
  name: string;
  url: string | null;
  type: string | null;
}

export interface SecurityAdvisory {
  ghsaId: string;
  cveId: string | null;
  summary: string;
  createdAt: string | null;
  createdDate: string | null;
  publishedAt: string | null;
  publishedDate: string | null;
  updatedAt: string | null;
  htmlUrl: string;
  affectedComponent: string | null;
  packageNames: string[];
  vulnerabilities: AdvisoryVulnerability[];
  affectedVersions: string[];
  patchedVersions: string[];
  severity: string | null;
  cvss: AdvisoryCvss | null;
  cwes: AdvisoryCwe[];
  references: AdvisoryReference[];
  credits: AdvisoryCredit[];
  description: string;
  descriptionHtml: string;
}

export interface LoadAdvisoriesOptions {
  apiUrl?: string;
  fetchFn?: typeof globalThis.fetch;
  loadSnapshot?: () => Promise<unknown>;
  fallbackToSnapshot?: boolean;
  logger?: Pick<Console, 'warn'> | null;
}

export const GITHUB_ADVISORIES_API_URL: string;
export const SECURITY_POLICY_REPORT_URL: string;
export const SITE_ORIGIN: string;

export function parseNextLink(linkHeader: string | null): string | null;
export function validateAndFilterRawAdvisories(records: unknown): Record<string, unknown>[];
export function formatIsoDate(iso: string | null | undefined): string | null;
export function deriveAffectedComponent(
  entry: Record<string, unknown>,
  vulnerabilities: AdvisoryVulnerability[],
  cwes: AdvisoryCwe[],
): string | null;
export function renderAdvisoryMarkdown(markdown: string | null | undefined): Promise<string>;
export function normalizeAdvisory(entry: Record<string, unknown>): Promise<SecurityAdvisory>;
export function normalizeAndSortAdvisories(rawRecords: unknown): Promise<SecurityAdvisory[]>;
export function fetchPublishedAdvisoriesFromGitHub(options?: {
  apiUrl?: string;
  fetchFn?: typeof globalThis.fetch;
}): Promise<Record<string, unknown>[]>;
export function loadSecurityAdvisories(options?: LoadAdvisoriesOptions): Promise<SecurityAdvisory[]>;
export function renderAtomFeed(
  advisories: SecurityAdvisory[],
  options?: { siteOrigin?: string },
): string;
