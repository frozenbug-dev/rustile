import type { Height, Point } from '../core/types'
import { projectSegment } from '../geometry/polyline'

type Deck = {
  profile?: string
  rings: Point[][]
  height: Height
  left: number
  right: number
  top: number
  bottom: number
}

// Boundaries are exposed. A wall often coincides with its own deck, including
// slightly different copies of the same line in adjacent tile buffers.
function interior([x, y]: Point, rings: Point[][]) {
  let inside = false
  for (const ring of rings) {
    for (let i = 1; i < ring.length; i++) {
      const a = ring[i - 1],
        b = ring[i]
      if (projectSegment([x, y], a, b).d2 < 0.02 ** 2) return false
      if (a[1] > y !== b[1] > y && x < a[0] + ((y - a[1]) * (b[0] - a[0])) / (b[1] - a[1]))
        inside = !inside
    }
  }
  return inside
}

// Split a wall exactly where it enters or leaves another deck, including holes.
function crossings(a: Point, b: Point, rings: Point[][], cuts: number[]) {
  const dx = b[0] - a[0],
    dy = b[1] - a[1]
  for (const ring of rings) {
    for (let i = 1; i < ring.length; i++) {
      const c = ring[i - 1],
        d = ring[i]
      const u = d[0] - c[0],
        v = d[1] - c[1]
      const det = dx * v - dy * u
      if (Math.abs(det) < 1e-9) continue
      const x = c[0] - a[0],
        y = c[1] - a[1]
      const t = (x * v - y * u) / det,
        s = (x * dy - y * dx) / det
      if (t > 0 && t < 1 && s >= 0 && s <= 1) cuts.push(t)
    }
  }
}

export class DeckFootprints {
  private levels = new Map<number, Deck[]>()
  add(level: number, rings: Point[][], height: Height, profile?: string) {
    const decks = this.levels.get(level) ?? []
    const deck = {
      profile,
      rings,
      height,
      left: Infinity,
      right: -Infinity,
      top: -Infinity,
      bottom: Infinity,
    }
    for (const [x, y] of rings[0]) {
      deck.left = Math.min(deck.left, x)
      deck.right = Math.max(deck.right, x)
      deck.bottom = Math.min(deck.bottom, y)
      deck.top = Math.max(deck.top, y)
    }
    decks.push(deck)
    this.levels.set(level, decks)
  }

  exposed(level: number, a: Point, b: Point, height: Height, profile?: string): [Point, Point][] {
    // Tile clipping can move a span’s own edge slightly inside a buffered copy.
    const candidates = this.levels
      .get(level)
      ?.filter(
        (d) =>
          (profile == null || profile !== d.profile) &&
          d.left <= Math.max(a[0], b[0]) &&
          d.right >= Math.min(a[0], b[0]) &&
          d.bottom <= Math.max(a[1], b[1]) &&
          d.top >= Math.min(a[1], b[1]),
      )
    if (!candidates?.length) return [[a, b]]
    const cuts = [0, 1]
    for (const deck of candidates) crossings(a, b, deck.rings, cuts)
    cuts.sort((x, y) => x - y)
    const at = (t: number): Point => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    const result: [Point, Point][] = []
    let start = 0
    for (let i = 1; i < cuts.length; i++) {
      const lo = cuts[i - 1],
        hi = cuts[i]
      if (hi - lo < 1e-8) continue
      const p = at((lo + hi) / 2)
      // Separate ramps may share an OSM layer. Only join surfaces within
      // half a metre of each other at the overlap.
      if (!candidates.some((d) => interior(p, d.rings) && Math.abs(d.height(p) - height(p)) < 0.5))
        continue
      if (lo - start > 1e-8) result.push([at(start), at(lo)])
      start = hi
    }
    if (1 - start > 1e-8) result.push([at(start), b])
    return result
  }
}
