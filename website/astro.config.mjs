import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';

export default defineConfig({
  site: 'https://perch.chat',
  integrations: [
    starlight({
      title: 'Perch',
      favicon: '/favicon.svg',
      customCss: ['./site.css', './docs.css'],
      components: {
        Head: './src/components/Head.astro',
        PageFrame: './src/components/PageFrame.astro',
        Header: './src/components/Header.astro',
        Hero: './src/components/Hero.astro',
        Sidebar: './src/components/Sidebar.astro',
        PageTitle: './src/components/PageTitle.astro',
        Footer: './src/components/Pagination.astro',
      },
      // Article headings are listed inline under the description.
      tableOfContents: false,
      expressiveCode: {
        themes: ['github-dark'],
        defaultProps: { wrap: true, frame: 'none' },
        styleOverrides: {
          borderRadius: '5px',
          borderColor: '#204b3b',
          codeBackground: '#102b22',
          codeFontSize: '0.875rem',
        },
      },
      head: [
        { tag: 'meta', attrs: { name: 'viewport', content: 'width=device-width, initial-scale=1, viewport-fit=cover' } },
        { tag: 'meta', attrs: { property: 'og:image', content: 'https://perch.chat/img/social/index.png' } },
      ],
      sidebar: [
        {
          label: 'Get set up',
          items: ['docs/install', 'docs/authentication', 'docs/remote-engine'],
        },
        {
          label: 'Review a change',
          items: ['docs/first-review', 'docs/inbox', 'docs/code-navigation', 'docs/posting', 'docs/worktree-reviews'],
        },
        {
          label: 'Start work',
          items: ['docs/first-branch', 'docs/starting-work', 'docs/opening-a-pull-request', 'docs/agents', 'docs/agent-context'],
        },
        {
          label: 'Preferences and shortcuts',
          items: ['docs/settings', 'docs/configuration', 'docs/keyboard-shortcuts', 'docs/perchd'],
        },
      ],
    }),
  ],
});
