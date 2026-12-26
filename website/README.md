# Orbit Website

Documentation site for `orbit-cli.com`. Astro + Starlight.

Who the site is for, its navigation, visual system, homepage and writing rules are in
[DESIGN.md](DESIGN.md). Read it before changing how the site looks, reads or is organized.

```bash
npm install
npm run dev      # local dev server
npm run check    # astro check (type-checks content and components)
npm run build    # static build into dist/
npm run preview  # serve the built site
```

## Content

Pages are authored by hand under `src/content/docs/`. Three route groups under `src/pages/` are
the exceptions: `/changelog/` renders the repository's `CHANGELOG.md`, `/tasks/` is the
landing for the task links Orbit mints into pull requests, and `/security/` publishes security
advisories from GitHub's repository security-advisories API alongside `/security/advisories.atom`.
Do not author pages in the reserved `src/content/docs/metrics/` directory.

### Security advisories

`src/lib/securityAdvisories.mjs` fetches published advisories at build time from
`https://api.github.com/repos/constellation-works/orbit/security-advisories?state=published`
(unauthenticated, paginated via `Link` headers), filters out `withdrawn_at` entries, and
generates `/security/`, `/security/<GHSA-id>/`, and `/security/advisories.atom`.

If the GitHub API is unreachable, rate-limited, returns an unexpected payload, or returns zero
advisories while the previous snapshot held advisories, the build falls back to the generated
last-good snapshot at `src/data/security-advisories.json`, which the build bundles, with a
one-line warning that names the snapshot's date, rather than publishing an empty or partial
`/security/` section. If the snapshot is empty or unusable too, the build fails with a one-line
error. Never edit `src/data/security-advisories.json` by hand;
refresh it from the live API with:

```bash
npm run fetch:advisories
npm run test:security-advisories
```

When you remove, merge or move a page, add its old URL to `public/_redirects`. DESIGN.md
lists the URLs and anchors that the repository README, CLI output and pull requests link to.

Styles live in `src/styles/`: `tokens.css` (colours, type and spacing scales), `prose.css`
(page chrome, prose, inline code and tables), `components.css` (shared components) and
`home.css` (the homepage).

Commands and flags shown in these docs must match the CLI that ships. When you change CLI
behavior, check the affected page against `orbit <command> --help` from a current build and
update it in the same pull request.

Internal design records under `docs/design/` and runbooks under `docs/runbooks/` are **not**
published on this site. Link to them on GitHub when a contributor genuinely needs one.

## Generated assets

`public/og-image.*`, the logo SVGs in `src/assets/` and `public/favicon.svg` are generated
outside this repository. Do not edit them by hand. The dashboard screenshots in
`src/assets/dashboard/` are captured by [`scripts/dashboard-shots/`](scripts/dashboard-shots/README.md).

## Validation and publication

Follow the [website validation runbook](../docs/runbooks/RB-22-website-validation.md) before
handing off a website change. It covers the local checks, the rendered-page evidence, the
`security.txt` and response-header policy, and manual publication.
