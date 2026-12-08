import type { APIRoute } from 'astro';
import {
  SITE_ORIGIN,
  loadSecurityAdvisories,
  renderAtomFeed,
} from '../../lib/securityAdvisories.mjs';

export const GET: APIRoute = async ({ site }) => {
  const advisories = await loadSecurityAdvisories();
  const xml = renderAtomFeed(advisories, {
    siteOrigin: site?.toString() ?? SITE_ORIGIN,
  });
  return new Response(xml, {
    headers: {
      'Content-Type': 'application/atom+xml; charset=utf-8',
    },
  });
};
