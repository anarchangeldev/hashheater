// What this browser remembers for the page. The only place that touches
// localStorage: a browser may refuse it (blocked cookies), and then things
// are remembered until the page is closed.

const memory = new Map<string, string>()

export function read(key: string): string | null {
  try {
    return memory.get(key) ?? localStorage.getItem(key)
  } catch {
    return null
  }
}

/** `null` forgets it. */
export function write(key: string, value: string | null) {
  memory.delete(key)
  try {
    if (value === null) localStorage.removeItem(key)
    else localStorage.setItem(key, value)
  } catch {
    if (value !== null) memory.set(key, value)
  }
}
