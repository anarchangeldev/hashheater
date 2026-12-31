// Comparing plain JSON, for saving only what a page edited.

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

export function same(a: unknown, b: unknown): boolean {
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((v, i) => same(v, b[i]))
  if (isObject(a) && isObject(b)) {
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].every((k) => same(a[k], b[k]))
  }
  return a === b
}

/**
 * What `edited` changes in `loaded` (what the page started from): only the
 * fields that differ, nested like the original; `undefined` when nothing
 * does. A list (the walls) counts as one value.
 */
export function edits(loaded: unknown, edited: unknown): unknown {
  if (!isObject(loaded) || !isObject(edited)) return same(loaded, edited) ? undefined : edited
  const out: Record<string, unknown> = {}
  for (const k of Object.keys(edited)) {
    const v = edits(loaded[k], edited[k])
    if (v !== undefined) out[k] = v
  }
  return Object.keys(out).length ? out : undefined
}
