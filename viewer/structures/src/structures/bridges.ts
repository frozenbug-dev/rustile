import { DeckFootprints } from './walls'
import { material, surfaceColor, WALKING } from '../materials'
import type { Frame, Point, Vertex, Height } from '../core/types'
import type { Mesh } from '../geometry/mesh'
import type { Features } from '../sources/features'
import { fill, strip } from '../geometry/primitives'
import { line } from './edges'
import { length2, projectSegment } from '../geometry/polyline'
import type { profiles } from '../sources/profiles'

const sources = [
  'street_surfaces',
  'intersections',
  'pedestrian_areas',
  'street_parts',
  'lane_markings',
  'structure_edges',
  'lane_arrows',
  'signals',
]
export function bridges(
  features: Features,
  mesh: Mesh,
  shade: Mesh,
  paths: Mesh,
  profile: ReturnType<typeof profiles>,
) {
  const frame = mesh.frame
  const data = sources.map((sourceLayer) => ({
    sourceLayer,
    features: features(sourceLayer),
  }))
  const ends = abutments(data, frame)
  // Surface and junction layers precede structure_edges so the walls can be clipped against both.
  const footprints = new DeckFootprints()
  let decks = 0
  for (const { sourceLayer, features } of data) {
    for (const f of features) {
      const { layer, kind, surface } = f.properties
      if (!elevated(f.properties)) continue
      const level = Math.max(1, Number(layer) || 1)
      const approaches = ends.get(level) ?? []
      const { profile: id, height: fixed } = f.properties
      const { height, bottom } = deckHeights(profile, level, id, fixed, approaches)
      const g = f.geometry
      if (g.type === 'Polygon' || g.type === 'MultiPolygon') {
        for (const rings of g.type === 'Polygon' ? [g.coordinates] : g.coordinates) {
          const coords = rings.map((r) => r.map(frame.point))
          if (sourceLayer === 'lane_markings' && kind === 'crossing') {
            fill(mesh, coords, height, material.paint, 0.09, { opacity: 0.5 })
            continue
          }
          const base =
            sourceLayer === 'street_surfaces' ||
            sourceLayer === 'intersections' ||
            sourceLayer === 'pedestrian_areas'
          if (base) {
            decks++
            if (sourceLayer === 'street_surfaces' || sourceLayer === 'intersections')
              footprints.add(level, coords, height, id)
            fill(mesh, coords, bottom, material.underside)
            fill(shade, coords, height, material.shadow, 0, { shadow: true, opacity: 0.18 })
          }
          const color = surfaceColor(sourceLayer, kind, surface)
          const offset =
            sourceLayer === 'pedestrian_areas' ? 0.055 : base ? 0 : kind === 'cycle_track' ? 0.065 : 0.04
          const dotted = sourceLayer === 'pedestrian_areas' || WALKING.includes(kind)
          fill(dotted ? paths : mesh, coords, height, color, offset)
        }
      } else if (g.type === 'LineString' || g.type === 'MultiLineString') {
        for (const path of g.type === 'LineString' ? [g.coordinates] : g.coordinates)
          line(
            mesh,
            path,
            height,
            kind,
            sourceLayer === 'structure_edges' ? { footprints, level, profile: id } : undefined,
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
            strip(mesh, tail, p, height, 0.22, material.paint, 0.13)
            strip(mesh, p, tip, height, 0.22, material.paint, 0.13)
            for (const dir of [-1, 1])
              strip(
                mesh,
                tip,
                at(side * 0.53 + dir * 0.38, 0.75 - dir * side * 0.28),
                height,
                0.2,
                material.paint,
                0.13,
              )
          }
        }
      }
    }
  }
  return decks
}

function abutments(data: { sourceLayer: string; features: ReturnType<Features> }[], frame: Frame) {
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
  return ends
}

const elevated = (p: Record<string, unknown>) =>
  p.structure === 'bridge' || (Number(p.layer) > 0 && p.structure !== 'tunnel')

function deckHeights(
  profile: ReturnType<typeof profiles>,
  level: number,
  id: string | undefined,
  fixed: number | undefined,
  approaches: [Point, Point][],
) {
  const lookup = (p: Point) =>
    fixed != null
      ? { height: Number(fixed), depth: 1.4 }
      : id != null
        ? profile.spanAt(id, p)
        : profile.at(level, p)
  const height: Height = (point) => {
    const sample = lookup(point)
    if (sample) return sample.height
    const peak = level * 5.5,
      run = peak * 7
    let nearest = run * run
    for (const [a, b] of approaches) {
      nearest = Math.min(nearest, projectSegment(point, a, b).d2)
    }
    const t = Math.sqrt(nearest) / run
    return peak * t * t * (3 - 2 * t)
  }
  const bottom: Height = (p) => {
    const sample = lookup(p)
    return Math.max(0, sample ? sample.height - sample.depth : height(p) - 1.4)
  }
  return { height, bottom }
}
