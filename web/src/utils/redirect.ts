/**
 * Validates and normalizes an internal post-login / post-unlock redirect path.
 *
 * Rejects control characters (`[\x00-\x1f\x7f]`), non-ASCII characters (`> 0x7e`),
 * backslashes (`\\`), protocol-relative or double slashes (`//`), and scheme
 * separators (`://`), falling back to `"/"`.
 */
export function sanitizeSafeNextPath(raw: unknown): string {
  if (typeof raw !== "string") {
    return "/";
  }
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code < 0x20 || code >= 0x7f) {
      return "/";
    }
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0 || trimmed.length > 512) {
    return "/";
  }
  if (!trimmed.startsWith("/") || trimmed.includes("//") || trimmed.includes("\\")) {
    return "/";
  }
  if (trimmed.includes("://")) {
    return "/";
  }
  return trimmed;
}
