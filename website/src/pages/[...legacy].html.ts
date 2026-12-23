import type { APIRoute } from 'astro';

// GitHub Pages needs actual .html files for old bookmarks. Most section IDs
// still match. Only the headings that changed need a translation.
const sections = {
  install: { repositories: 'add-a-repository', next: 'next-steps' },
  authentication: {
    authentication: '_top',
    'credential-lookup-order': 'where-perch-looks-for-a-token',
    'desktop-launches-and-login-shells': 'signing-in-from-the-desktop',
  },
  'remote-engine': { 'an-engine-on-another-machine': '_top' },
  'first-review': {
    open: 'open-a-pull-request',
    code: 'read-the-diff',
    symbol: 'follow-a-symbol',
    ask: 'ask-an-agent',
    post: 'post-your-review',
  },
  inbox: { 'github-inbox': '_top', 'polling-and-screen-stability': 'when-the-inbox-refreshes' },
  'code-navigation': { 'code-navigation': 'language-server-navigation' },
  posting: {
    posting: 'choose-who-gets-your-message',
    'composers--mentions-and-destinations': 'choose-who-gets-your-message',
  },
  'worktree-reviews': {
    'worktree-reviews': '_top',
    'the-review-popover': 'choose-your-reviewers',
    'diff-scopes-and-instructions': 'choose-what-to-review',
    'immutable-snapshots-and-reconciling-findings': 'reopen-or-repeat-a-review',
    'publishing-findings-as-github-drafts': 'check-drafts-before-posting',
  },
  'first-branch': {
    cut: 'create-a-worktree',
    sandbox: 'ask-an-agent-to-make-the-change',
    inspect: 'inspect-the-diff',
    'open-pr': 'open-the-pull-request',
  },
  'starting-work': { 'starting-work': '_top', 'new-worktree-composer': 'create-a-worktree' },
  'opening-a-pull-request': {
    'opening-a-pull-request': '_top',
    'filling-the-pull-request-form': 'fill-in-the-pull-request',
    'pushing-and-creating-on-github': 'push-the-branch-and-open-the-pr',
    'pushing-new-commits-to-an-open-pr': 'add-commits-to-an-open-pr',
  },
  agents: {
    agents: '_top',
    overview: '_top',
    'what-the-agent-can-and-cannot-do': 'read-only-sandbox-and-untrusted-text',
    work: 'work-mode',
    approvals: 'approve-commands-and-set-repository-permissions',
    'approvals-and-repository-grants': 'approve-commands-and-set-repository-permissions',
  },
  'agent-context': {
    'what-the-agent-is-told-about-the-discussion': 'what-an-agent-sees-in-the-discussion',
    'discussion-context-in-prompts': 'what-an-agent-sees-in-the-discussion',
  },
  settings: { settings: '_top', 'saving-and-live-reload': 'save-or-reset-a-setting' },
  configuration: {
    configuration: '_top',
    'source-forges-forgeprovidersid': 'source-forges',
    'github-history': 'repository-history',
    'environment-variables-and-remote-split': 'environment-variables-and-settings-on-an-ssh-host',
  },
  'keyboard-shortcuts': { 'keyboard-shortcuts': '_top', 'conversation-code': 'conversation-and-code' },
  perchd: {
    perchd: 'using-perchd-from-a-terminal',
    'headless-perchd-commands': 'using-perchd-from-a-terminal',
  },
};

export function getStaticPaths() {
  return [
    { params: { legacy: 'field-notes' }, props: { path: '/' } },
    { params: { legacy: 'guide/index' }, props: { path: '/docs/' } },
    ...Object.entries(sections).map(([slug, aliases]) => ({
      params: { legacy: `guide/${slug}` },
      props: { path: `/docs/${slug}/`, aliases },
    })),
  ];
}

export const GET: APIRoute = ({ props: { path, aliases = {} }, site }) =>
  new Response(`<!doctype html>
<html lang="en">
<title>Perch documentation</title>
<meta name="robots" content="noindex">
<link rel="canonical" href="${new URL(path, site)}">
<script>
  const aliases = ${JSON.stringify(aliases)};
  const id = location.hash.slice(1);
  const hash = Object.hasOwn(aliases, id) ? '#' + aliases[id] : location.hash;
  location.replace('${path}' + location.search + hash);
</script>
<meta http-equiv="refresh" content="0;url=${path}">
<a href="${path}">Perch documentation</a>
</html>`, { headers: { 'Content-Type': 'text/html; charset=utf-8' } });
