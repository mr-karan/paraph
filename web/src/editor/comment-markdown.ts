export interface MentionToken {
  kind: "user" | "team";
  id: string;
  name: string;
}

const mentionPattern = /@\[([^\]\r\n]+)\]\((user|team):([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\)/gi;

export function commentBodyPreview(body: string): string {
  const text = body.replace(mentionPattern, "@$1");
  return Array.from(text).slice(0, 160).join("");
}

export function commentMentions(body: string): MentionToken[] {
  const mentions = new Map<string, MentionToken>();
  for (const [, name, rawKind, rawId] of body.matchAll(mentionPattern)) {
    if (!name || !rawId) continue;
    const id = rawId.toLowerCase();
    const kind = rawKind?.toLowerCase() === "team" ? "team" : "user";
    mentions.set(`${kind}:${id}`, { kind, id, name });
  }
  return [...mentions.values()];
}

type InlineToken =
  | { kind: "text" | "bold" | "italic" | "code"; text: string }
  | { kind: "mention"; text: string; mentionKind: MentionToken["kind"] }
  | { kind: "link"; text: string; href: string };

const inlinePattern = new RegExp(
  mentionPattern.source + String.raw`|\x60([^\x60\r\n]+)\x60|\*\*([^*\r\n]+)\*\*|__([^_\r\n]+)__|\*([^*\r\n]+)\*|_([^_\r\n]+)_|\[([^\]\r\n]+)\]\((https?://[^\s)]+)\)`,
  "gi",
);

export function inlineCommentMarkdown(body: string): InlineToken[] {
  const tokens: InlineToken[] = [];
  let offset = 0;
  for (const match of body.matchAll(inlinePattern)) {
    const [raw, mention, mentionKind, , code, boldStar, boldUnderscore, italicStar, italicUnderscore, label, url] = match;
    if (match.index > offset) tokens.push({ kind: "text", text: body.slice(offset, match.index) });
    offset = match.index + raw.length;
    if (mention) tokens.push({ kind: "mention", text: `@${mention}`, mentionKind: mentionKind?.toLowerCase() === "team" ? "team" : "user" });
    else if (code) tokens.push({ kind: "code", text: code });
    else if (boldStar || boldUnderscore) tokens.push({ kind: "bold", text: boldStar ?? boldUnderscore ?? raw });
    else if (italicStar || italicUnderscore) tokens.push({ kind: "italic", text: italicStar ?? italicUnderscore ?? raw });
    else if (url && label) {
      const href = URL.canParse(url) ? new URL(url) : null;
      if (href?.protocol === "https:" || href?.protocol === "http:") {
        tokens.push({ kind: "link", text: label, href: href.href });
      } else tokens.push({ kind: "text", text: raw });
    }
  }
  if (offset < body.length) tokens.push({ kind: "text", text: body.slice(offset) });
  return tokens;
}
