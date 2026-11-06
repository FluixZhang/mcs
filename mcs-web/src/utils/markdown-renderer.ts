import DOMPurify from 'dompurify';
import { marked } from 'marked';

/** Unwrap platform redirects without decoding an ordinary destination's query. */
export function cleanLinkoutUrl(rawUrl: string): string {
  let url = rawUrl;
  for (let hop = 0; hop < 10; hop++) {
    try {
      const parsed = new URL(url.replace(/&amp;/gi, '&'), 'https://www.curseforge.com');
      if (!/\/linkout\/?$/i.test(parsed.pathname)) break;
      let target = parsed.searchParams.get('remoteUrl') || parsed.searchParams.get('url');
      if (!target) break;
      // URLSearchParams removes one layer; CF sometimes adds several more.
      // Stop at a real URL so encoded delimiters inside its query stay intact.
      for (let layer = 0; layer < 6 && !/^(?:[a-z][a-z\d+.-]*:|\/|#|\?)/i.test(target); layer++) {
        const decoded = decodeURIComponent(target);
        if (decoded === target) break;
        target = decoded;
      }
      if (target === url) break;
      url = target;
    } catch {
      break;
    }
  }
  return url;
}

// An explicit content-only allowlist excludes embeds, forms, remote scripts,
// SVG and all author-controlled layout (including classes and inline styles).
const contentPolicy = {
  ALLOWED_TAGS: [
    'a', 'abbr', 'b', 'blockquote', 'br', 'caption', 'code', 'col', 'colgroup',
    'dd', 'del', 'details', 'div', 'dl', 'dt', 'em', 'figcaption', 'figure',
    'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'hr', 'i', 'img', 'kbd', 'li',
    'ol', 'p', 'picture', 'pre', 's', 'section', 'small', 'source', 'span',
    'strong', 'sub', 'summary', 'sup', 'table', 'tbody', 'td', 'th', 'thead',
    'tfoot', 'tr', 'ul', 'video',
  ],
  ALLOWED_ATTR: [
    'alt', 'title', 'href', 'src', 'srcset', 'sizes', 'media', 'type',
    'colspan', 'rowspan', 'scope', 'start', 'reversed', 'open', 'controls', 'poster',
  ],
  ALLOW_DATA_ATTR: false,
  ALLOW_ARIA_ATTR: false,
  FORBID_CONTENTS: ['script', 'style', 'iframe', 'object', 'embed', 'form', 'template'],
};

/** Sanitize provider HTML as well as links; never pass provider markup through. */
export function sanitizeHtmlLinks(html: string): string {
  if (!html) return '';
  const fragment = DOMPurify.sanitize(html, { ...contentPolicy, RETURN_DOM_FRAGMENT: true });
  for (const anchor of fragment.querySelectorAll('a[href]')) {
    anchor.setAttribute('href', cleanLinkoutUrl(anchor.getAttribute('href') || ''));
  }
  // Sanitize again AFTER redirect decoding: the destination itself may be javascript:.
  const safe = DOMPurify.sanitize(fragment, { ...contentPolicy, RETURN_DOM_FRAGMENT: true });
  for (const anchor of safe.querySelectorAll('a[href]')) {
    anchor.setAttribute('target', '_blank');
    anchor.setAttribute('rel', 'noopener noreferrer');
  }
  for (const media of safe.querySelectorAll('img, video')) {
    // No width/height or provider CSS: failed/slow images must not reserve a giant box.
    media.setAttribute('style', 'max-width: 100%; height: auto;');
    if (media.tagName === 'VIDEO') media.setAttribute('controls', '');
  }
  // CF descriptions often contain spacer paragraphs or empty iframe wrappers.
  // Traverse inside-out so now-empty ancestors are removed too.
  const wrappers = safe.querySelectorAll('p, div, span, section, figure');
  for (const element of Array.from(wrappers).reverse()) {
    if (!element.textContent?.replace(/[\s\u200b\ufeff]/g, '') &&
        !element.querySelector('img, video, picture, source, hr, table')) {
      element.remove();
    }
  }
  const container = document.createElement('div');
  container.append(safe);
  return container.innerHTML;
}

/** GFM includes full Markdown, tables, images, fenced code and inline HTML. */
export function renderMarkdownToHtml(md: string): string {
  if (!md) return '';
  return sanitizeHtmlLinks(marked.parse(md, { gfm: true, async: false }));
}
