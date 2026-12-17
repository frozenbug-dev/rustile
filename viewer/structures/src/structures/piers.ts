import { material } from '../materials'
import type { Point, Vertex } from '../core/types'
import type { Mesh } from '../geometry/mesh'
import type { Features } from '../sources/features'
import type { Sample } from '../sources/profiles'
import { cast, projectSegment } from '../geometry/polyline'

// Keep the entire footing outside the mapped obstacle, including along curves.
function blocked(point: Point, path: Point[], polygon: boolean) {
  const [x, y] = point
  let inside = false
  for (let i = 1; i < path.length; i++) {
    const [a, b] = path[i - 1],
      [c, d] = path[i]
    if (polygon && b > y !== d > y && x < a + ((c - a) * (y - b)) / (d - b)) inside = !inside
    if (projectSegment(point, path[i - 1], path[i]).d2 < (polygon ? 4 : 9)) return true
  }
  return inside
}

export function supports(features: Features, mesh: Mesh, shade: Mesh, samples: Sample[]) {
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
    for (const f of features(sourceLayer)) {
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
  const shift = ([u, v]: Vertex) => cast([u, v, top])
  shade.quad(a, b, shift(b), shift(a), material.shadow, 0.22)
}
