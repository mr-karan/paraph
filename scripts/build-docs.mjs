#!/usr/bin/env bun
// Renders docs/*.md to site/docs/ for paraph.page/docs. Run: bun scripts/build-docs.mjs
import { mkdir, rm } from "node:fs/promises";
import { posix } from "node:path";

const SOURCE = "https://github.com/mr-karan/paraph/blob/main/";
const SITE = "https://paraph.page";
const root = new URL("..", import.meta.url).pathname;
const pages = [
  { file: "README", path: "/docs/", label: "Overview",
    description: "Set up and run Paraph, a collaborative Markdown editor for your own server." },
  { file: "self-hosting", description: "Install Paraph with Docker Compose or systemd, then configure, back up and upgrade it." },
  { file: "authentication", description: "Set up single sign-on, the local administrator, sessions and share links in Paraph." },
  { file: "mcp-agents", description: "Connect AI agents to Paraph over MCP and choose what each one may do." },
  { file: "git-sync", description: "Keep Paraph documents and Markdown files in a Git repository in step." },
  { file: "architecture", description: "How the Paraph server, editor, real-time sync and storage fit together." },
];
for (const page of pages) page.path ??= `/docs/${page.file}/`;
const byFile = new Map(pages.map(page => [`docs/${page.file}.md`, page]));

// The header, footer and icons come from the home page, so the two never drift apart.
const home = await Bun.file(`${root}site/index.html`).text();
const part = (pattern) => home.match(pattern)?.[0] ?? (() => { throw new Error(`site/index.html has no ${pattern}`); })();
const sprite = part(/<svg class="sprite"[\s\S]*?<\/svg>/);
const header = part(/<header class="site-head wrap">[\s\S]*?<\/header>/)
  .replace('href="#self-host"', 'href="/#self-host"').replace('href="/docs/"', 'href="/docs/" aria-current="true"');
const footer = part(/<footer class="wrap">[\s\S]*?<\/footer>/);

function link(href, from) {
  if (/^(https?:|mailto:|#)/.test(href)) return href;
  const [target, hash = ""] = href.split("#");
  const file = posix.join("docs", target);
  const page = byFile.get(file);
  if (page) return page.path + (hash && `#${hash}`);
  if (file.startsWith("..")) throw new Error(`docs/${from}.md links outside the repository: ${href}`);
  return SOURCE + file + (hash && `#${hash}`);
}

for (const page of pages) {
  const markdown = await Bun.file(`${root}docs/${page.file}.md`).text();
  const headings = [];
  page.html = Bun.markdown.html(markdown, { tables: true, headings: { ids: true } })
    .replace(/<a href="([^"]*)"/g, (_, href) => `<a href="${link(href, page.file)}"`)
    .replace(/<table>[\s\S]*?<\/table>/g, '<div class="table" tabindex="0">$&</div>')
    .replace(/<h([23]) id="([^"]+)">([\s\S]*?)<\/h\1>/g, (_, level, id, text) => {
      if (level === "2") headings.push(`<li><a href="#${id}">${text.replace(/<[^>]+>/g, "")}</a></li>`);
      return `<h${level} id="${id}"><a href="#${id}">${text}</a></h${level}>`;
    });
  page.title = page.html.match(/<h1[^>]*>([\s\S]*?)<\/h1>/)[1].replace(/<[^>]+>/g, "");
  page.label ??= page.title;
  page.ids = new Set([...page.html.matchAll(/ id="([^"]+)"/g)].map(match => match[1]));
  page.headings = headings;
}

for (const page of pages) {
  for (const [, href] of page.html.matchAll(/<a href="((?:\/docs\/|#)[^"]*)"/g)) {
    const [path, hash] = href.split("#");
    const target = path ? pages.find(other => other.path === path) : page;
    if (!target || (hash && !target.ids.has(hash))) throw new Error(`docs/${page.file}.md has a broken link: ${href}`);
  }
}

await rm(`${root}site/docs`, { recursive: true, force: true });
for (const [index, page] of pages.entries()) {
  const nav = pages.map(other => other === page
    ? `<li><a href="${other.path}" aria-current="page">${other.label}</a></li>`
    : `<li><a href="${other.path}">${other.label}</a></li>`).join("\n            ");
  const next = pages[index + 1];
  const title = index ? `${page.title} | Paraph docs` : "Paraph docs";
  const html = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
    <title>${title}</title>
    <meta name="description" content="${page.description}" />
    <link rel="canonical" href="${SITE}${page.path}" />
    <meta name="color-scheme" content="light dark" />
    <meta name="theme-color" content="#faf9f6" media="(prefers-color-scheme: light)" />
    <meta name="theme-color" content="#101315" media="(prefers-color-scheme: dark)" />
    <meta property="og:type" content="article" />
    <meta property="og:site_name" content="Paraph" />
    <meta property="og:url" content="${SITE}${page.path}" />
    <meta property="og:title" content="${title}" />
    <meta property="og:description" content="${page.description}" />
    <meta property="og:image" content="${SITE}/assets/og-card.png" />
    <meta name="twitter:card" content="summary_large_image" />
    <link rel="icon" href="/assets/favicon.svg" type="image/svg+xml" />
    <link rel="preload" href="/assets/fonts/plus-jakarta-sans-normal.woff2" as="font" type="font/woff2" crossorigin />
    <link rel="stylesheet" href="/styles.css" />
    <link rel="stylesheet" href="/docs.css" />
    <script src="/theme.js"></script>
    <script defer src="https://um.mrkaran.dev/script.js" data-website-id="b06bd9b7-9ec8-4c8d-a24a-cbf4fbcfff49" data-domains="paraph.page"></script>
    <script src="/docs.js" defer></script>
  </head>
  <body>
    ${sprite}

    <a class="skip" href="#main">Skip to content</a>

    ${header}

    <div class="wrap docs">
      <nav class="docs-nav" aria-label="Documentation">
        <ul>
            ${nav}
        </ul>
      </nav>
      <main id="main">
        <article>
${page.html}
        </article>
        <p class="docs-end">
          <a href="${SOURCE}docs/${page.file}.md">Edit this page on GitHub</a>
          ${next ? `<a href="${next.path}">Next: ${next.label}</a>` : ""}
        </p>
      </main>
      ${page.headings.length > 2 ? `<nav class="docs-toc" aria-labelledby="toc-title">
        <h2 id="toc-title">On this page</h2>
        <ul>
          ${page.headings.join("\n          ")}
        </ul>
      </nav>` : ""}
    </div>

    ${footer}
  </body>
</html>
`;
  await mkdir(`${root}site${page.path}`, { recursive: true });
  await Bun.write(`${root}site${page.path}index.html`, html);
}

const urls = ["/", ...pages.map(page => page.path)].map(path => `  <url>\n    <loc>${SITE}${path}</loc>\n  </url>`).join("\n");
await Bun.write(`${root}site/sitemap.xml`, `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
${urls}
</urlset>
`);
console.log(`Built ${pages.length} pages in site/docs`);
