import type { Point, Vertex } from '../core/types'

export function cast([x, y, z]: Vertex): Vertex {
  return [x + z * 0.34, y - z * 0.52, 0.01]
}
// Clamped projection includes degenerate segments at duplicated tile endpoints.
export function projectSegment([x, y]: Point, a: Point, b: Point) {
  const u = b[0] - a[0],
    v = b[1] - a[1]
  const dx = x - a[0],
    dy = y - a[1]
  const t = Math.max(0, Math.min(1, (dx * u + dy * v) / (u * u + v * v || 1)))
  return { t, d2: (dx - t * u) ** 2 + (dy - t * v) ** 2 }
}
export function project(p: Point, path: Point[]) {
  let best = { d2: Infinity, i: 0, t: 0 }
  for (let i = 1; i < path.length; i++) {
    const { d2, t } = projectSegment(p, path[i - 1], path[i])
    if (d2 < best.d2) best = { d2, i, t }
  }
  return best
}

export function densify(path: Point[], step: number) {
  if (!path.length) return []
  const out: Point[] = [path[0]]
  for (let i = 1; i < path.length; i++) {
    const a = path[i - 1],
      b = path[i]
    const n = Math.max(1, Math.ceil(Math.hypot(b[0] - a[0], b[1] - a[1]) / step))
    for (let k = 1; k <= n; k++)
      out.push([a[0] + ((b[0] - a[0]) * k) / n, a[1] + ((b[1] - a[1]) * k) / n])
  }
  return out
}

export function frameOf(a: Point, b: Point) {
  const dx = b[0] - a[0],
    dy = b[1] - a[1],
    len = Math.hypot(dx, dy) || 1
  return { u: dx / len, v: dy / len, nx: dy / len, ny: -dx / len, len }
}

export function length2(a: Point, b: Point) {
  return (a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2
}

// Heights where a neighbouring deck is known replace a structure's own; points
// between known ones are interpolated. Towards an end, the structure's own ramp
// is scaled to meet the last known height, so it never steps where the deck
// beside it ends. Used for tracks and sidewalks beside road bridges.
export function fillGaps(own: number[], known: (number | undefined)[]) {
  const out = [...own]
  const found = known.flatMap((h, i) => (h == null ? [] : [i]))
  if (!found.length) return out
  const first = found[0],
    last = found.at(-1)!
  for (let i = 0; i < own.length; i++) {
    const h = known[i]
    if (h != null) out[i] = h
    else if (i < first || i > last) {
      const j = i < first ? first : last
      out[i] = Math.min(known[j]!, (own[i] * known[j]!) / Math.max(0.5, own[j]))
    } else {
      let a = i,
        b = i
      while (known[a] == null) a--
      while (known[b] == null) b++
      out[i] = known[a]! + ((known[b]! - known[a]!) * (i - a)) / (b - a)
    }
  }
  return out
}
