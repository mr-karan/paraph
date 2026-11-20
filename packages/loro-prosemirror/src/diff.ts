/**
 * Computes a single contiguous UTF-16 diff window turning `oldStr` into `newStr`,
 * preserving surrogate pair boundaries so Astral-plane characters are never split.
 */
export function simpleDiff(
  oldStr: string,
  newStr: string,
): { index: number; remove: number; insert: string } {
  let left = 0;
  let right = 0;
  const minLen = Math.min(oldStr.length, newStr.length);

  while (left < minLen && oldStr.charCodeAt(left) === newStr.charCodeAt(left)) {
    left += 1;
  }

  while (
    right + left < minLen &&
    oldStr.charCodeAt(oldStr.length - 1 - right) ===
      newStr.charCodeAt(newStr.length - 1 - right)
  ) {
    right += 1;
  }

  // Step back if `left` landed between a high surrogate and low surrogate.
  if (left > 0) {
    const prevOld = oldStr.charCodeAt(left - 1);
    const prevNew = newStr.charCodeAt(left - 1);
    if (
      (prevOld >= 0xd800 && prevOld <= 0xdbff) ||
      (prevNew >= 0xd800 && prevNew <= 0xdbff)
    ) {
      left -= 1;
      if (left + right > minLen) {
        right = Math.max(0, minLen - left);
      }
    }
  }

  // Step back if `right` landed between a high surrogate and low surrogate.
  if (right > 0) {
    const nextOld = oldStr.charCodeAt(oldStr.length - right);
    const nextNew = newStr.charCodeAt(newStr.length - right);
    if (
      (nextOld >= 0xdc00 && nextOld <= 0xdfff) ||
      (nextNew >= 0xdc00 && nextNew <= 0xdfff)
    ) {
      right -= 1;
    }
  }

  return {
    index: left,
    remove: oldStr.length - left - right,
    insert: newStr.slice(left, newStr.length - right),
  };
}

/**
 * Deep value equality across JSON-like primitives, Uint8Arrays, arrays, and plain records.
 */
export function equalityDeep(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) {
    return true;
  }
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") {
    return false;
  }

  if (a instanceof Uint8Array && b instanceof Uint8Array) {
    if (a.byteLength !== b.byteLength) {
      return false;
    }
    for (let i = 0; i < a.byteLength; i += 1) {
      if (a[i] !== b[i]) {
        return false;
      }
    }
    return true;
  }

  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) {
      return false;
    }
    for (let i = 0; i < a.length; i += 1) {
      if (!equalityDeep(a[i], b[i])) {
        return false;
      }
    }
    return true;
  }

  const objA = a as Record<string, unknown>;
  const objB = b as Record<string, unknown>;
  const keysA = Object.keys(objA);
  const keysB = Object.keys(objB);
  if (keysA.length !== keysB.length) {
    return false;
  }
  for (const key of keysA) {
    if (!Object.prototype.hasOwnProperty.call(objB, key)) {
      return false;
    }
    if (!equalityDeep(objA[key], objB[key])) {
      return false;
    }
  }
  return true;
}
