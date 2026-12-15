import type { Map as StreetMap } from 'maplibre-gl'
import type { Frame, Mesh, Point } from './mesh'

export type Sample = {
  p: Point
  level: number
  height: number
  depth: number
  width: number
  angle: number
  id?: string
}
type Vertex = [number, number, number]
const bucket = (level: number, x: number, y: number) =>
  [level, Math.floor(x / 24), Math.floor(y / 24)].join('/')

export function profiles(map: StreetMap, frame: Frame) {
  let distance = Infinity
  const paths = new Set<string>()
  const spans = new Map<string, Map<number, Sample>>()
  const bins = new Map<string, Sample[]>()
  const samples: Sample[] = []
  for (const f of map.querySourceFeatures('streets', { sourceLayer: 'bridge_profiles' })) {
    if (f.geometry.type !== 'Point') continue
    const { layer, height, depth, width, bearing, profile, station, path } = f.properties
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
  function spanAt(id: string, [x, y]: Point) {
    const span = spans.get(id)
    if (!span) return
    let best = Infinity,
      height = 0,
      depth = 0
    for (const [i, a] of span) {
      const b = span.get(i + 1) ?? a
      const u = b.p[0] - a.p[0],
        v = b.p[1] - a.p[1]
      const dx = x - a.p[0],
        dy = y - a.p[1]
      const t = Math.max(0, Math.min(1, (dx * u + dy * v) / (u * u + v * v || 1)))
      const distance = (dx - t * u) ** 2 + (dy - t * v) ** 2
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
      z = 0
    for (let i = -1; i <= 1; i++)
      for (let j = -1; j <= 1; j++) {
        const list = bins.get(bucket(level, x + i * 24, y + j * 24))
        if (!list) continue
        for (const s of list) {
          const dx = x - s.p[0],
            dy = y - s.p[1]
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
  return { samples, at, spanAt, deckAt, paths, distance }
}

// Keep the entire footing outside the mapped obstacle, including along curves.
function blocked([x, y]: Point, path: Point[], polygon: boolean) {
  let inside = false
  for (let i = 1; i < path.length; i++) {
    const [a, b] = path[i - 1],
      [c, d] = path[i]
    if (polygon && b > y !== d > y && x < a + ((c - a) * (y - b)) / (d - b)) inside = !inside
    const u = c - a,
      v = d - b
    const t = Math.max(0, Math.min(1, ((x - a) * u + (y - b) * v) / (u * u + v * v || 1)))
    if ((x - a - t * u) ** 2 + (y - b - t * v) ** 2 < (polygon ? 4 : 9)) return true
  }
  return inside
}

export function supports(map: StreetMap, mesh: Mesh, shade: Mesh, samples: Sample[]) {
  if (!samples.length) return 0
  const obstacles: { level: number; path: Point[]; polygon: boolean; bounds: number[] }[] = []
  for (const sourceLayer of [
    'street_surfaces',
    'bridge_areas',
    'intersections',
    'pedestrian_areas',
    'buildings',
    'streets',
  ]) {
    for (const f of map.querySourceFeatures('streets', { sourceLayer })) {
      const { kind, structure, layer, bridge, tunnel } = f.properties
      if (
        structure === 'tunnel' ||
        tunnel === true ||
        (sourceLayer === 'streets' && !['rail', 'light_rail', 'tram', 'narrow_gauge'].includes(kind))
      )
        continue
      const level =
        structure === 'bridge' || bridge === true || sourceLayer === 'bridge_areas'
          ? Math.max(1, Number(layer) || 1)
          : Number(layer) || 0
      const g = f.geometry
      const polygon = g.type === 'Polygon' || g.type === 'MultiPolygon'
      const paths =
        g.type === 'Polygon'
          ? [g.coordinates[0]]
          : g.type === 'MultiPolygon'
            ? g.coordinates.map((r) => r[0])
            : g.type === 'LineString'
              ? [g.coordinates]
              : g.type === 'MultiLineString'
                ? g.coordinates
                : []
      for (const coords of paths) {
        const path = coords.map(mesh.frame.point)
        const bounds = [Infinity, Infinity, -Infinity, -Infinity]
        for (const [x, y] of path) {
          bounds[0] = Math.min(bounds[0], x - 3)
          bounds[1] = Math.min(bounds[1], y - 3)
          bounds[2] = Math.max(bounds[2], x + 3)
          bounds[3] = Math.max(bounds[3], y + 3)
        }
        obstacles.push({ level, path, polygon, bounds })
      }
    }
  }
  const placed: Sample[] = []
  // Geographic order makes the choice independent of tile arrival and camera rotation.
  samples.sort((a, b) => a.p[1] - b.p[1] || a.p[0] - b.p[0] || a.level - b.level)
  for (const s of samples) {
    const [x, y] = s.p
    if (s.height - s.depth < 2.8 || s.width < 3) continue
    if (
      placed.some((q) => {
        const dx = x - q.p[0],
          dy = y - q.p[1]
        return (
          dx * dx + dy * dy < 27 ** 2 &&
          Math.abs(dx * Math.cos(s.angle) - dy * Math.sin(s.angle)) < Math.max(5, s.width * 0.55)
        )
      })
    )
      continue
    if (
      obstacles.some(
        ({ level, path, polygon, bounds: b }) =>
          level < s.level &&
          x >= b[0] &&
          y >= b[1] &&
          x <= b[2] &&
          y <= b[3] &&
          blocked(s.p, path, polygon),
      )
    )
      continue
    pier(mesh, shade, s)
    placed.push(s)
  }
  return placed.length
}

function pier(mesh: Mesh, shade: Mesh, s: Sample) {
  const [x, y] = s.p,
    c = Math.cos(s.angle),
    d = Math.sin(s.angle)
  const top = s.height - s.depth
  const cap = Math.min(5, s.width * 0.39)
  const vertex = (u: number, v: number, z: number): Vertex => [x + c * u + d * v, y - d * u + c * v, z]
  const ring = (w: number, r: number, z: number) => [
    vertex(-w + 0.23, -r, z),
    vertex(w - 0.23, -r, z),
    vertex(w, -r + 0.23, z),
    vertex(w, r - 0.23, z),
    vertex(w - 0.23, r, z),
    vertex(-w + 0.23, r, z),
    vertex(-w, r - 0.23, z),
    vertex(-w, -r + 0.23, z),
  ]
  function band(low: Vertex[], high: Vertex[], colors: number[]) {
    for (let i = 0; i < 8; i++) {
      const j = (i + 1) % 8
      mesh.quad(low[i], low[j], high[j], high[i], colors[i % 4])
      mesh.tri(high[i], high[j], vertex(0, 0, high[i][2]), colors[1])
    }
  }
  const concrete = [0x98a4a5, 0xbcc5c3, 0x697d83, 0x819296]
  const dark = [0x52636c, 0x75868c, 0x394d58, 0x485d66]
  band(ring(1.35, 1, 0), ring(1.35, 1, 0.32), dark)
  band(ring(1, 0.74, 0.32), ring(1, 0.74, top - 1.3), concrete)
  band(ring(1, 0.74, top - 1.3), ring(cap, 0.95, top - 0.58), concrete)
  band(ring(cap, 0.95, top - 0.58), ring(cap, 0.95, top - 0.2), dark)
  band(ring(cap * 0.8, 0.72, top - 0.2), ring(cap * 0.8, 0.72, top + 0.15), dark)
  const a = vertex(-1, -0.75, 0.01),
    b = vertex(1, 0.75, 0.01)
  const shift = ([u, v, z]: Vertex): Vertex => [u + top * 0.34, v - top * 0.52, z]
  shade.quad(a, b, shift(b), shift(a), 0x102630, 0.22)
}
