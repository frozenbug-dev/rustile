import { profiles, supports } from './deck'
import { tracks } from './rails'
import { MercatorCoordinate, type Map as MapLibreMap } from 'maplibre-gl'
import earcut, { flatten } from 'earcut'
import type { Position } from 'geojson'
export type Point = [number, number]
type Vertex = [number, number, number]
export class Frame {
  origin: MercatorCoordinate
  unit: number
  constructor(lng: number, lat: number) {
    this.origin = MercatorCoordinate.fromLngLat([lng, lat])
    this.unit = this.origin.meterInMercatorCoordinateUnits()
  }
  point = ([lng, lat]: Position): Point => {
    const p = MercatorCoordinate.fromLngLat([lng, lat])
    return [(p.x - this.origin.x) / this.unit, (this.origin.y - p.y) / this.unit]
  }
}
export class Mesh {
  data: number[] = []
  constructor(public frame: Frame) {}
  private vertex([x, y, z]: Vertex, color: number, opacity: number) {
    this.data.push(
      x,
      y,
      z,
      (color >> 16) / 255,
      ((color >> 8) & 255) / 255,
      (color & 255) / 255,
      opacity,
    )
  }
  tri(a: Vertex, b: Vertex, c: Vertex, color: number, opacity = 1) {
    this.vertex(a, color, opacity)
    this.vertex(b, color, opacity)
    this.vertex(c, color, opacity)
  }
  gradient(a: Vertex, b: Vertex, c: Vertex, d: Vertex, start: number, end: number) {
    this.vertex(a, start, 1)
    this.vertex(b, start, 1)
    this.vertex(c, end, 1)
    this.vertex(a, start, 1)
    this.vertex(c, end, 1)
    this.vertex(d, end, 1)
  }
  quad(a: Vertex, b: Vertex, c: Vertex, d: Vertex, color: number, opacity = 1) {
    this.tri(a, b, c, color, opacity)
    this.tri(a, c, d, color, opacity)
  }
}
type Height = (p: Point) => number
function fill(
  mesh: Mesh,
  rings: Position[][],
  height: Height,
  color: number,
  offset = 0,
  shadow = false,
) {
  const coords = rings.map((r) => r.map(mesh.frame.point))
  const { vertices, holes } = flatten(coords)
  const indices = earcut(vertices, holes)
  const points = coords.flat()
  function raised(p: Point): Vertex {
    const z = height(p)
    return shadow ? [p[0] + z * 0.34, p[1] - z * 0.52, 0.01] : [...p, z + offset]
  }
  // Bisect the longest side until lane paint and the triangulated deck follow
  // the same ramp. A single triangle can otherwise span an entire interchange.
  function triangle(a: Point, b: Point, c: Point) {
    const ab = length2(a, b),
      bc = length2(b, c),
      ca = length2(c, a)
    if (Math.max(ab, bc, ca) <= 36) {
      mesh.tri(raised(a), raised(b), raised(c), color, shadow ? 0.18 : 1)
      return
    }
    if (bc >= ab && bc >= ca) [a, b, c] = [b, c, a]
    else if (ca >= ab) [a, b, c] = [c, a, b]
    const mid: Point = [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2]
    triangle(a, mid, c)
    triangle(mid, b, c)
  }
  for (let i = 0; i < indices.length; i += 3)
    triangle(points[indices[i]], points[indices[i + 1]], points[indices[i + 2]])
}
function length2(a: Point, b: Point) {
  return (a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2
}
function strip(mesh: Mesh, a: Point, b: Point, h: Height, width: number, color: number, offset: number) {
  const dx = b[0] - a[0],
    dy = b[1] - a[1],
    length = Math.hypot(dx, dy)
  if (length < 0.001) return
  const x = ((dy / length) * width) / 2,
    y = ((-dx / length) * width) / 2
  const point = ([u, v]: Point, k: number): Vertex => [u + k * x, v + k * y, h([u, v]) + offset]
  mesh.quad(point(a, -1), point(a, 1), point(b, 1), point(b, -1), color)
}
function line(
  mesh: Mesh,
  path: Position[],
  height: Height,
  kind: string,
  edge: boolean,
  bottom: Height,
  pathEdge: boolean,
) {
  const points: Point[] = []
  for (const p of path.map(mesh.frame.point)) {
    const a = points.at(-1)
    if (a) {
      const n = Math.ceil(Math.sqrt(length2(a, p)) / 4)
      for (let i = 1; i < n; i++)
        points.push([a[0] + ((p[0] - a[0]) * i) / n, a[1] + ((p[1] - a[1]) * i) / n])
    }
    points.push(p)
  }
  let distance = 0
  for (let i = 1; i < points.length; i++) {
    const a = points[i - 1],
      b = points[i]
    const length = Math.hypot(b[0] - a[0], b[1] - a[1])
    if (edge) {
      const z = height(a),
        w = height(b)
      const baseA = bottom(a),
        baseB = bottom(b)
      const band = (a0: number, b0: number, a1: number, b1: number, color: number) => {
        mesh.quad([...a, a0], [...b, b0], [...b, b1], [...a, a1], color)
      }
      if (pathEdge) {
        band(z + 0.12, w + 0.12, baseA, baseB, 0x617680)
        // Slender open handrails keep the walking surface visible on narrow spans.
        for (const z0 of [0.5, 0.95]) {
          band(z + z0, w + z0, z + z0 - 0.07, w + z0 - 0.07, 0x405761)
          strip(mesh, a, b, height, 0.08, 0xb6c4c6, z0)
        }
        const posts = Math.ceil(length / 1.8)
        for (let j = 0; j < posts; j++) {
          const post = (offset: number): Point => [
            a[0] + (b[0] - a[0]) * offset,
            a[1] + (b[1] - a[1]) * offset,
          ]
          const p = post(j / posts),
            q = post(Math.min(1, j / posts + 0.075 / length))
          const h = height(p)
          mesh.quad([...p, h], [...q, h], [...q, h + 0.95], [...p, h + 0.95], 0x526771)
        }
        continue
      }
      band(z + 0.53, w + 0.53, z, w, 0x899da4)
      band(z, w, Math.max(baseA, z - 0.32), Math.max(baseB, w - 0.32), 0xc0cac8)
      band(Math.max(baseA, z - 0.32), Math.max(baseB, w - 0.32), baseA, baseB, 0x506671)
      band(baseA, baseB, Math.min(z, baseA + 0.18), Math.min(w, baseB + 0.18), 0x293f4c)
      strip(mesh, a, b, height, 0.36, 0xe3e6dc, 0.54)
      strip(mesh, a, b, bottom, 0.4, 0x293f4c, 0)
    } else if (kind === 'lane' || kind === 'crossing') {
      const period = kind === 'lane' ? 5.2 : 0.95
      const at = (d: number): Point => [
        a[0] + ((b[0] - a[0]) * d) / length,
        a[1] + ((b[1] - a[1]) * d) / length,
      ]
      for (let start = -(distance % period); start < length; start += period) {
        const end = Math.min(length, start + period * 0.45)
        if (end > 0)
          strip(
            mesh,
            at(Math.max(0, start)),
            at(end),
            height,
            kind === 'lane' ? 0.15 : 3,
            0xfffdf1,
            0.09,
          )
      }
    } else strip(mesh, a, b, height, kind === 'stop' ? 0.45 : 0.15, 0xfffdf1, 0.09)
    distance += length
  }
}
export const colors: Record<string, number> = {
  sidewalk: 0xa6b6bc,
  cycle_track: 0x49ae9b,
  cycle_lane: 0x49ae9b,
  bus: 0xb56155,
  parking: 0x819298,
  shoulder: 0x92a4a6,
}
const sources = [
  'bridge_areas',
  'street_surfaces',
  'intersections',
  'pedestrian_areas',
  'street_parts',
  'lane_markings',
  'structure_edges',
  'lane_arrows',
  'signals',
]
export function bridges(map: MapLibreMap) {
  const { lng, lat } = map.getCenter()
  const frame = new Frame(lng, lat),
    mesh = new Mesh(frame),
    shade = new Mesh(frame)
  const profile = profiles(map, frame)
  const rails = tracks(map, mesh, shade, profile)
  const piers = supports(map, mesh, shade, [...profile.samples, ...rails.samples])
  const data = sources.map((sourceLayer) => ({
    sourceLayer,
    features: map.querySourceFeatures('streets', { sourceLayer }),
  }))
  const elevated = (p: Record<string, unknown>) =>
    p.structure === 'bridge' || (Number(p.layer) > 0 && p.structure !== 'tunnel')
  // The z15 grid and separate road offsets can move an abutment a few
  // decimetres. Match both endpoints in metres, never just a crossing point.
  const ground = new Map<string, [Point, Point][]>()
  const ends = new Map<number, [Point, Point][]>()
  const key = ([x, y]: Point) => Math.floor(x) + ',' + Math.floor(y)
  function connected(a: Point, b: Point) {
    for (const dx of [-1, 0, 1])
      for (const dy of [-1, 0, 1]) {
        const near = ground.get(key([a[0] + dx, a[1] + dy]))
        if (near?.some(([p, q]) => length2(p, a) < 0.36 && length2(q, b) < 0.36)) return true
      }
    return false
  }
  for (const raised of [false, true]) {
    for (const { sourceLayer, features } of data) {
      if (!['street_surfaces', 'intersections', 'pedestrian_areas'].includes(sourceLayer)) continue
      for (const f of features) {
        const g = f.geometry
        if (elevated(f.properties) !== raised || f.properties.structure === 'tunnel') continue
        for (const rings of g.type === 'Polygon'
          ? [g.coordinates]
          : g.type === 'MultiPolygon'
            ? g.coordinates
            : []) {
          const ring = rings[0].map(frame.point)
          for (let i = 1; i < ring.length; i++) {
            const a = ring[i - 1],
              b = ring[i]
            if (length2(a, b) < 1) continue
            if (!raised) {
              const list = ground.get(key(b)) ?? []
              list.push([b, a])
              ground.set(key(b), list)
            } else if (connected(a, b)) {
              const level = Math.max(1, Number(f.properties.layer) || 1)
              const list = ends.get(level) ?? []
              list.push([a, b])
              ends.set(level, list)
            }
          }
        }
      }
    }
  }
  let decks = rails.decks
  for (const { sourceLayer, features } of data) {
    for (const f of features) {
      const { layer, kind, surface } = f.properties
      if (sourceLayer !== 'bridge_areas' && !elevated(f.properties)) continue
      const level = Math.max(1, Number(layer) || 1)
      const approaches = ends.get(level) ?? []
      const { profile: id, height: fixed } = f.properties
      const lookup = (p: Point) =>
        fixed != null
          ? { height: Number(fixed), depth: 1.4 }
          : id != null
            ? profile.spanAt(id, p)
            : profile.at(level, p)
      const height: Height = ([x, y]) => {
        const sample = lookup([x, y])
        if (sample) return sample.height
        const peak = level * 5.5,
          run = peak * 7
        let nearest = run * run
        for (const [a, b] of approaches) {
          const u = b[0] - a[0],
            v = b[1] - a[1]
          const t = Math.min(1, Math.max(0, ((x - a[0]) * u + (y - a[1]) * v) / (u * u + v * v || 1)))
          nearest = Math.min(nearest, (x - a[0] - u * t) ** 2 + (y - a[1] - v * t) ** 2)
        }
        const t = Math.sqrt(nearest) / run
        return peak * t * t * (3 - 2 * t)
      }
      const bottom: Height = (p) => {
        const sample = lookup(p)
        return Math.max(0, sample ? sample.height - sample.depth : height(p) - 1.4)
      }
      const g = f.geometry
      if (g.type === 'Polygon' || g.type === 'MultiPolygon') {
        for (const rings of g.type === 'Polygon' ? [g.coordinates] : g.coordinates) {
          const base =
            sourceLayer === 'street_surfaces' ||
            sourceLayer === 'bridge_areas' ||
            sourceLayer === 'intersections' ||
            sourceLayer === 'pedestrian_areas'
          if (base) {
            decks++
            fill(mesh, rings, bottom, 0x344953)
            fill(shade, rings, height, 0x102630, 0, true)
          }
          const stone = ['sett', 'paving_stones', 'cobblestone'].includes(surface)
          const color =
            sourceLayer === 'bridge_areas'
              ? 0xa2adae
              : sourceLayer === 'pedestrian_areas'
                ? [
                    'unpaved',
                    'dirt',
                    'earth',
                    'ground',
                    'sand',
                    'gravel',
                    'fine_gravel',
                    'compacted',
                  ].includes(surface)
                  ? 0xcbbd9f
                  : 0xa6b6bc
                : (colors[kind] ?? (stone ? 0x5d6e75 : 0x475d66))
          fill(
            mesh,
            rings,
            height,
            color,
            sourceLayer === 'bridge_areas'
              ? -0.14
              : sourceLayer === 'pedestrian_areas'
                ? 0.055
                : base
                  ? 0
                  : 0.04,
          )
        }
      } else if (g.type === 'LineString' || g.type === 'MultiLineString') {
        for (const path of g.type === 'LineString' ? [g.coordinates] : g.coordinates)
          line(
            mesh,
            path,
            height,
            kind,
            sourceLayer === 'structure_edges',
            bottom,
            profile.paths.has(id),
          )
      } else if (g.type === 'Point') {
        const p = frame.point(g.coordinates)
        if (sourceLayer === 'signals') {
          for (let i = 0; i < 12; i++) {
            const rim = (angle: number): Vertex => [
              p[0] + 0.48 * Math.sin(angle),
              p[1] + 0.48 * Math.cos(angle),
              height(p) + 0.13,
            ]
            mesh.tri(
              [...p, height(p) + 0.13],
              rim((i * Math.PI) / 6),
              rim(((i + 1) * Math.PI) / 6),
              0xff775d,
            )
          }
        } else {
          const angle = (Number(f.properties.bearing) * Math.PI) / 180
          const at = (x: number, y: number): Point => [
            p[0] + Math.cos(angle) * x + Math.sin(angle) * y,
            p[1] - Math.sin(angle) * x + Math.cos(angle) * y,
          ]
          for (const turn of String(f.properties.turn).split(';')) {
            const side = turn.includes('left') ? -1 : turn.includes('right') ? 1 : 0
            const tail = at(0, -1.7),
              tip = at(side, 1.4)
            strip(mesh, tail, p, height, 0.22, 0xfffdf1, 0.13)
            strip(mesh, p, tip, height, 0.22, 0xfffdf1, 0.13)
            for (const dir of [-1, 1])
              strip(
                mesh,
                tip,
                at(side * 0.53 + dir * 0.38, 0.75 - dir * side * 0.28),
                height,
                0.2,
                0xfffdf1,
                0.13,
              )
          }
        }
      }
    }
  }
  return { mesh, shade, decks, piers, deckDistance: Math.min(profile.distance, rails.distance) }
}
