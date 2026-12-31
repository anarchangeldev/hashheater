// Three-way merge of plain JSON, for saving a page that may show old values.

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

export function same(a: unknown, b: unknown): boolean {
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((v, i) => same(v, b[i]))
  if (isObject(a) && isObject(b)) {
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].every((k) => same(a[k], b[k]))
  }
  return a === b
}

/**
 * `now` with only what was edited: the differences between `loaded` (what the
 * page started from) and `edited`. Whatever changed elsewhere meanwhile
 * stays. A list (the walls) counts as one value.
 */
export function mergeEdits<T>(loaded: T, edited: T, now: T): T {
  if (isObject(loaded) && isObject(edited) && isObject(now)) {
    const out: Record<string, unknown> = { ...now }
    for (const k of new Set([...Object.keys(loaded), ...Object.keys(edited)])) {
      const v = mergeEdits<unknown>(loaded[k], edited[k], now[k])
      if (v === undefined) delete out[k]
      else out[k] = v
    }
    return out as T
  }
  return same(loaded, edited) ? now : edited
}
