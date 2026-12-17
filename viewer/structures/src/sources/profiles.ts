import { fillGaps, projectSegment } from '../geometry/polyline'
import type { Features } from './features'
import type { Point, Frame } from '../core/types'

export type Sample = {
  p: Point
  level: number
  height: number
  depth: number
  width: number
  angle: number
  id?: string
}
const bucket = (level: number, x: number, y: number) =>
  [level, Math.floor(x / 24), Math.floor(y / 24)].join('/')

export function profiles(features: Features, frame: Frame) {
  let distance = Infinity
  const paths = new Set<string>(),
    sidewalks = new Set<string>()
  const spans = new Map<string, Map<number, Sample>>()
  const bins = new Map<string, Sample[]>()
  const samples: Sample[] = []
  for (const f of features('bridge_profiles')) {
    if (f.geometry.type !== 'Point') continue
    const { layer, height, depth, width, bearing, profile, station, path, sidewalk } = f.properties
    const p = frame.point(f.geometry.coordinates)
    distance = Math.min(distance, Math.hypot(...p))
    const level = Math.max(1, layer)
    const sample: Sample = {
      p,
      level,
      height,
      depth,
      width,
      angle: (bearing * Math.PI) / 180,
      id: profile,
    }
    if (profile != null) {
      let span = spans.get(profile)
      if (!span) spans.set(profile, (span = new Map()))
      if (span.has(station)) continue
      span.set(station, sample)
    }
    if (path) {
      paths.add(profile)
      if (sidewalk) sidewalks.add(profile)
      continue
    }
    samples.push(sample)
    const key = bucket(level, ...p)
    const list = bins.get(key) ?? []
    list.push(sample)
    bins.set(key, list)
  }
  // Project only onto consecutive stations of this span. Clipped tiles may
  // omit intermediate stations, and parallel ramps can have different grades.
  function spanAt(id: string, point: Point) {
    const span = spans.get(id)
    if (!span) return
    let best = Infinity,
      height = 0,
      depth = 0
    for (const [i, a] of span) {
      const b = span.get(i + 1) ?? a
      const { d2: distance, t } = projectSegment(point, a.p, b.p)
      if (distance >= best) continue
      best = distance
      height = a.height + t * (b.height - a.height)
      depth = a.depth + t * (b.depth - a.depth)
    }
    return { height, depth }
  }
  // Blend along the road axis. Using distance to the centre alone would flatten
  // slopes at the outside of a wide deck.
  function at(level: number, [x, y]: Point) {
    let best = Infinity,
      nearest: Sample | undefined
    let weight = 0,
      z = 0,
      fallback: Sample | undefined,
      closest = 24 * 24
    for (let i = -1; i <= 1; i++)
      for (let j = -1; j <= 1; j++) {
        const list = bins.get(bucket(level, x + i * 24, y + j * 24))
        if (!list) continue
        for (const s of list) {
          const dx = x - s.p[0],
            dy = y - s.p[1]
          if (dx * dx + dy * dy < closest) {
            closest = dx * dx + dy * dy
            fallback = s
          }
          const along = dx * Math.sin(s.angle) + dy * Math.cos(s.angle)
          const across = Math.abs(dx * Math.cos(s.angle) - dy * Math.sin(s.angle))
          if (Math.abs(along) > 6 || across > s.width / 2 + 3) continue
          const score = along * along + across * across
          if (score < best) {
            best = score
            nearest = s
          }
          const w = Math.max(0, 5 - Math.abs(along)) ** 2 / (2 + across * across)
          weight += w
          z += w * s.height
        }
      }
    if (nearest) return { height: weight ? z / weight : nearest.height, depth: nearest.depth }
    // Parts of a mapped bridge outline away from every deck, such as a balcony
    // at mid-span, take the nearest deck's height instead of a generic peak.
    if (fallback) return { height: fallback.height, depth: fallback.depth }
  }
  // The road deck under a point, for tracks laid on a road bridge. The highest
  // deck wins, and the span's own stations give the same surface as its mesh.
  const levels = [...new Set(samples.map((s) => s.level))]
  function deckAt([x, y]: Point, margin = 0.5) {
    let found: Sample | undefined
    for (const level of levels)
      for (let i = -1; i <= 1; i++)
        for (let j = -1; j <= 1; j++)
          for (const s of bins.get(bucket(level, x + i * 24, y + j * 24)) ?? []) {
            const dx = x - s.p[0],
              dy = y - s.p[1]
            const along = dx * Math.sin(s.angle) + dy * Math.cos(s.angle)
            const across = Math.abs(dx * Math.cos(s.angle) - dy * Math.sin(s.angle))
            if (Math.abs(along) > 12 || across > s.width / 2 + margin) continue
            if (!found || s.level > found.level) found = s
          }
    if (!found) return
    return (found.id != null && spanAt(found.id, [x, y])) || { height: found.height, depth: found.depth }
  }
  // A sidewalk mapped as its own bridge beside a road bridge shares the road's
  // deck. Its own profile would climb as a footbridge and float beside the road.
  for (const id of sidewalks) {
    const span = [...spans.get(id)!].sort((a, b) => a[0] - b[0]).map((e) => e[1])
    const known = span.map((s) => beside(s)?.height)
    if (known.filter((h) => h != null).length * 2 < span.length) continue
    const heights = fillGaps(
      span.map((s) => s.height),
      known,
    )
    span.forEach((s, i) => (s.height = heights[i]))
  }
  // A road deck sample on the same level running parallel within a few metres.
  function beside(s: Sample) {
    let best: Sample | undefined,
      score = Infinity
    for (let i = -1; i <= 1; i++)
      for (let j = -1; j <= 1; j++)
        for (const r of bins.get(bucket(s.level, s.p[0] + i * 24, s.p[1] + j * 24)) ?? []) {
          if (Math.abs(Math.cos(r.angle - s.angle)) < 0.9) continue
          const dx = s.p[0] - r.p[0],
            dy = s.p[1] - r.p[1]
          const along = dx * Math.sin(r.angle) + dy * Math.cos(r.angle)
          const across = Math.abs(dx * Math.cos(r.angle) - dy * Math.sin(r.angle))
          if (Math.abs(along) > 6 || across > r.width / 2 + s.width / 2 + 2) continue
          if (along * along < score) {
            score = along * along
            best = r
          }
        }
    return best && ((best.id != null && spanAt(best.id, s.p)) || best)
  }
  return { samples, at, spanAt, deckAt, paths, distance }
}
