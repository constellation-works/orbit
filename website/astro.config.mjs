import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { satteri } from '@astrojs/markdown-satteri';
import { defineHastPlugin } from 'satteri';
import { changelogLinks, changelogReleases } from './plugins/changelog.mjs';
import { inlineCodeWrap } from './plugins/inline-code.mjs';
import { pagefindIgnoreFrameChrome } from './plugins/expressive-code-pagefind.mjs';

function findFirstTh(node) {
  for (const child of node.children || []) {
    if (child.tagName === 'th') return child;
    const found = findFirstTh(child);
    if (found) return found;
  }
  return null;
}

function addClasses(node, ctx, ...classNames) {
  const current = node.properties?.className || node.properties?.class || [];
  const list = Array.isArray(current)
    ? [...current]
    : typeof current === 'string'
      ? current.split(/\s+/).filter(Boolean)
      : [];
  for (const name of classNames) {
    if (!list.includes(name)) {
      list.push(name);
    }
  }
  ctx.setProperty(node, 'className', list);
}

function wrapTableCodeTokens(node, ctx, kind) {
  if (node.tagName === 'pre' || node.tagName === 'wbr') return;

  const children = (node.children || []).flatMap((child) => {
    if (child.type === 'text') {
      const delimiters = kind === 'cli' ? /([_|:]|(?<=\w)-)/ : /(_)/;
      return child.value.split(delimiters).filter(Boolean).flatMap((part) => {
        // Explicit wbr nodes provide allowed breaks; tokens themselves stay atomic,
        // including hyphenated config Purpose values. CLI tables also break long
        // flags and environment names at delimiters, keeping the leading -- intact.
        const token = {
          type: 'element',
          tagName: 'span',
          properties: { className: [`orbit-${kind}-token`] },
          children: [{ type: 'text', value: part }],
        };
        return (kind === 'cli' ? /^[_|:-]$/.test(part) : part === '_')
          ? [token, { type: 'element', tagName: 'wbr', properties: {}, children: [] }]
          : [token];
      });
    }
    if (child.type === 'element') wrapTableCodeTokens(child, ctx, kind);
    return [child];
  });
  ctx.setProperty(node, 'children', children);
}

function wrapTableCode(table, ctx, kind) {
  function visit(node) {
    if (node.tagName === 'code') {
      wrapTableCodeTokens(node, ctx, kind);
      return;
    }
    if (node.tagName === 'pre') return;
    for (const child of node.children || []) {
      if (child.type === 'element') visit(child);
    }
  }

  visit(table);
}

const tablePlugin = defineHastPlugin({
  name: 'documentation-tables',
  element: {
    filter: ['table'],
    visit(node, ctx) {
      if (node.tagName === 'table') {
        const firstTh = findFirstTh(node);
        if (firstTh && /^(options?|flags?)$/i.test(ctx.textContent(firstTh).trim())) {
          addClasses(node, ctx, 'sl-table-options', 'orbit-table-options');
        }
        if (ctx.fileURL?.pathname.endsWith('/reference/cli.md')) {
          addClasses(node, ctx, 'orbit-cli-commands');
          wrapTableCode(node, ctx, 'cli');
        }

        const headerRow = node.children
          ?.find((child) => child.tagName === 'thead')
          ?.children?.find((child) => child.tagName === 'tr');
        const headers = headerRow?.children?.filter((child) => child.tagName === 'th') || [];
        if (
          headers.length === 2 &&
          ctx.textContent(headers[0]).trim() === 'Key' &&
          ctx.textContent(headers[1]).trim() === 'Type, default and purpose'
        ) {
          addClasses(node, ctx, 'orbit-config-keys');
          wrapTableCode(node, ctx, 'config');
        }
        if (
          headers.length === 2 &&
          ctx.textContent(headers[0]).trim() === 'Path' &&
          ctx.textContent(headers[1]).trim() === 'Scope'
        ) {
          addClasses(node, ctx, 'orbit-config-paths');
        }
      }
    },
  },
});

export default defineConfig({
  site: 'https://orbit-cli.com',
  markdown: {
    processor: satteri({
      hastPlugins: [inlineCodeWrap, tablePlugin, changelogLinks, changelogReleases],
    }),
  },
  vite: {
    // src/pages/changelog.astro imports the repository's CHANGELOG.md, one
    // directory above the site root; the dev server refuses that path unless
    // it is allow-listed. The build resolves it without this.
    server: { fs: { allow: ['..'] } },
  },
  integrations: [
    starlight({
      title: 'Orbit',
      expressiveCode: {
        plugins: [pagefindIgnoreFrameChrome],
        styleOverrides: {
          borderRadius: '8px',
          codeBackground: 'var(--sl-color-bg-inline-code)',
          frames: {
            editorBackground: 'var(--sl-color-bg-inline-code)',
            terminalBackground: 'var(--sl-color-bg-inline-code)',
          },
        },
      },
      description:
        'Documentation for Orbit, a local-first task queue and delivery pipeline for coding agents.',
      logo: {
        dark: './src/assets/orbit-logo-dark.svg',
        light: './src/assets/orbit-logo-light.svg',
        alt: 'Orbit',
        replacesTitle: true,
      },
      favicon: '/favicon.svg',
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/constellation-works/orbit',
        },
      ],
      tableOfContents: {
        minHeadingLevel: 2,
        maxHeadingLevel: 3,
      },
      customCss: [
        '@fontsource-variable/geist',
        '@fontsource-variable/geist-mono',
        './src/styles/tokens.css',
        './src/styles/prose.css',
        './src/styles/components.css',
        './src/styles/home.css',
      ],
      components: {
        Header: './src/component/Header.astro',
        SiteTitle: './src/component/SiteTitle.astro',
        ThemeProvider: './src/component/ThemeProvider.astro',
        ThemeSelect: './src/component/ThemeSelect.astro',
        Footer: './src/component/Footer.astro',
        PageTitle: './src/component/PageTitle.astro',
      },
      pagefind: true,
      sidebar: [
        {
          label: 'Get started',
          items: [
            { slug: 'getting-started', label: 'Quickstart' },
            { slug: 'getting-started/install', label: 'Install' },
            { slug: 'how-to/mcp-integration', label: 'Connect your agent' },
            { slug: 'getting-started/first-task', label: 'Ship a first task' },
            { slug: 'getting-started/workflows', label: 'Delivery workflows' },
          ],
        },
        {
          label: 'Concepts',
          items: [
            { slug: 'concepts', label: 'Overview' },
            { slug: 'concepts/tasks', label: 'Tasks' },
            { slug: 'concepts/agents', label: 'Agents and crews' },
            { slug: 'concepts/activities-jobs', label: 'Activities and jobs' },
            { slug: 'concepts/scheduling', label: 'Routines and auto-tasks' },
          ],
        },
        {
          label: 'Guides',
          items: [
            { slug: 'how-to', label: 'Overview' },
            {
              label: 'Deliver',
              items: [
                { slug: 'how-to/continuous-delivery', label: 'Run a delivery window' },
                { slug: 'how-to/recover-delivery', label: 'Recover a failed delivery' },
                { slug: 'how-to/standing-drain', label: 'Keep a drain running' },
                { slug: 'how-to/recurring-work', label: 'Schedule recurring work' },
                { slug: 'how-to/attention', label: 'Find what needs attention' },
                { slug: 'how-to/decision-channels', label: 'Decision channels' },
                { slug: 'how-to/fleet-notices', label: 'Fleet notices' },
                { slug: 'how-to/run-a-resident', label: 'Run a resident' },
              ],
            },
            {
              label: 'Interfaces',
              collapsed: true,
              items: [
                { label: 'Dashboard', collapsed: true, items: [
                  { slug: 'how-to/dashboard', label: 'Overview' },
                  { slug: 'how-to/dashboard/access', label: 'Access' },
                  { slug: 'how-to/dashboard/tasks', label: 'Tasks' },
                  { slug: 'how-to/dashboard/runs', label: 'Runs' },
                  { slug: 'how-to/dashboard/analytics', label: 'Analytics' },
                  { slug: 'how-to/dashboard/automation', label: 'Automation' },
                  { slug: 'how-to/dashboard/fleet', label: 'Fleet' },
                ] },
                { slug: 'how-to/claude-code', label: 'Claude Code mod' },
                { slug: 'how-to/desktop', label: 'Desktop app' },
                { slug: 'how-to/mcp-apps', label: 'MCP Apps control center' },
              ],
            },
            {
              label: 'Improve',
              collapsed: true,
              items: [
                { slug: 'how-to/experiments', label: 'Run an experiment' },
                { slug: 'how-to/friction', label: 'Report and triage friction' },
              ],
            },
            {
              label: 'Multiple machines',
              collapsed: true,
              items: [
                { slug: 'how-to/multi-host', label: 'Run Orbit across hosts' },
                { slug: 'how-to/distributed-drain', label: 'Set up a distributed drain' },
              ],
            },
            {
              label: 'Maintain',
              collapsed: true,
              items: [
                { slug: 'how-to/diagnostics', label: 'Investigate failures' },
                { slug: 'how-to/state-and-backup', label: 'Back up and move state' },
                { slug: 'how-to/task-publication', label: 'Publish and restore tasks' },
                { slug: 'how-to/workspace-maintenance', label: 'Maintain workspaces' },
                { slug: 'how-to/github-authentication', label: 'Authenticate with a GitHub App' },
              ],
            },
            {
              label: 'Extend',
              collapsed: true,
              items: [
                { slug: 'how-to/write-activity', label: 'Write an activity' },
                { slug: 'how-to/plugins', label: 'Install and grant plugins' },
              ],
            },
          ],
        },
        {
          label: 'Reference',
          items: [
            { slug: 'reference', label: 'Overview' },
            { slug: 'reference/cli', label: 'CLI commands' },
            { slug: 'reference/config', label: 'Configuration' },
            { slug: 'reference/activity-yaml', label: 'Activity YAML' },
            { slug: 'reference/job-yaml', label: 'Job YAML' },
            { slug: 'reference/job-scripts', label: 'Job scripts' },
            { slug: 'reference/scheduling-yaml', label: 'Scheduling YAML' },
            { slug: 'reference/auto-task-yaml', label: 'Auto-task YAML' },
            { slug: 'reference/routine-yaml', label: 'Routine YAML' },
            { slug: 'reference/policy-format', label: 'Policies' },
            { slug: 'reference/executor-yaml', label: 'Executor YAML' },
            { slug: 'reference/plugin-manifest', label: 'Plugin manifest' },
            { slug: 'reference/scoping', label: 'Where state lives' },
            { slug: 'reference/resident-mandates', label: 'Resident mandates' },
            { slug: 'reference/resident-authority', label: 'Resident authority' },
          ],
        },
        {
          label: 'Project',
          items: [
            { label: 'Changelog', link: '/changelog/' },
            { label: 'Security', link: '/security/' },
            { slug: 'contributing', label: 'Contributing' },
            { slug: 'privacy', label: 'Privacy' },
          ],
        },
      ],
      head: [
        {
          tag: 'meta',
          attrs: {
            name: 'theme-color',
            content: '#FFFFFF',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image',
            content: 'https://orbit-cli.com/og-image.png',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image:type',
            content: 'image/png',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image:width',
            content: '1200',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image:height',
            content: '630',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image:alt',
            content: 'Orbit: a local-first runtime for coding agents, shown as three concentric orbits on a dark background.',
          },
        },
        {
          tag: 'meta',
          attrs: {
            name: 'twitter:card',
            content: 'summary_large_image',
          },
        },
        {
          tag: 'meta',
          attrs: {
            name: 'twitter:image',
            content: 'https://orbit-cli.com/og-image.png',
          },
        },
        {
          tag: 'meta',
          attrs: {
            name: 'twitter:image:alt',
            content: 'Orbit: a local-first runtime for coding agents, shown as three concentric orbits on a dark background.',
          },
        },
      ],
    }),
  ],
});
