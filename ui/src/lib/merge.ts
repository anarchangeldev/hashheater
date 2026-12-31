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

/**
 * `typed` with every emptied number put back from `saved` (the same place
 * in it): an empty or unreadable number field is not a change. Lists are
 * matched item by item.
 */
export function refill<T>(typed: T, saved: unknown): T {
  const empty = typed == null || (typeof typed === 'number' && Number.isNaN(typed))
  if (typeof saved === 'number') return (empty ? saved : typed) as T
  if (Array.isArray(typed)) return typed.map((v, i) => refill(v, Array.isArray(saved) ? saved[i] : undefined)) as T
  if (!isObject(typed)) return typed
  const from = isObject(saved) ? saved : {}
  return Object.fromEntries(Object.entries(typed).map(([k, v]) => [k, refill(v, from[k])])) as T
}

/**
 * `typed` with what was `sent` replaced by what is `saved` now; whatever was
 * typed since stays. Lists of one length go item by item, others are one value.
 */
export function rebase<T>(typed: T, sent: unknown, saved: unknown): T {
  if (Array.isArray(typed) && Array.isArray(sent) && Array.isArray(saved) && typed.length === sent.length && sent.length === saved.length) {
    return typed.map((v, i) => rebase(v, sent[i], saved[i])) as T
  }
  if (isObject(typed) && isObject(sent) && isObject(saved)) {
    const keys = [...new Set([...Object.keys(typed), ...Object.keys(saved)])]
    return Object.fromEntries(keys.map((k) => [k, rebase(typed[k], sent[k], saved[k])])) as T
  }
  return (same(typed, sent) ? saved : typed) as T
}
