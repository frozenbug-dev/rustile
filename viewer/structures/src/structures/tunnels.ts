import { MAX_SECTIONS } from '../core/types'
import { frameOf } from '../geometry/polyline'
import { material, colors } from '../materials'
import type { Frame, Point, Vertex } from '../core/types'
import { Mesh } from '../geometry/mesh'
import type { Features } from '../sources/features'

import { GAUGE } from './trackGeometry'

type Strip = { kind: string; width: number; mark: string }
type Approach = {
  points: Map<number, Point>
  count: number
  run: number
  depth: number
  strips: Strip[]
}
export function portals(features: Features, frame: Frame) {
  const groups = new Map<string, Approach>()
  for (const f of features('tunnel_portals')) {
    if (f.geometry.type !== 'Point') continue
    const { portal, station, count, run, depth, strips } = f.properties
    if (
      !Number.isInteger(count) ||
      count < 2 ||
      count > MAX_SECTIONS ||
      !(run > 0 && depth > 0) ||
      typeof strips !== 'string'
    )
      continue
    let group = groups.get(portal)
    if (!group) {
      const parts = strips.split('|').map((s) => {
        const [kind, w, mark] = s.split(',')
        return { kind, width: Number(w), mark }
      })
      if (parts.some((s) => !(s.width > 0 && s.width < 100))) continue
      group = { points: new Map(), count, run, depth, strips: parts }
      groups.set(portal, group)
    }
    const [lon, lat] = f.geometry.coordinates
    group.points.set(station, frame.point([lon, lat]))
  }
  return [...groups.values()].flatMap((a) => {
    if (a.points.size !== a.count) return []
    const points = Array.from({ length: a.count }, (_, i) => a.points.get(i)!)
    if (points.some((p) => !p)) return []
    return [
      { ...entrance(frame, points, a), distance: Math.min(...points.map(([x, y]) => Math.hypot(x, y))) },
    ]
  })
}

function tint(color: number, k: number) {
  return [16, 8, 0].reduce((rgb, shift) => rgb | (Math.round(((color >> shift) & 255) * k) << shift), 0)
}

// Lateral coordinates increase to the right when walking out of the tunnel.
// The same cross sections define the mesh and the opening clipped at grade.
export function entrance(
  frame: Frame,
  points: Point[],
  { strips, depth, run }: Pick<Approach, 'strips' | 'depth' | 'run'>,
) {
  const mesh = new Mesh(frame)
  const half = strips.reduce((sum, s) => sum + s.width, 0) / 2
  const step = run / (points.length - 1)
  const sections = points.map(([x, y], i) => {
    const a = points[Math.max(0, i - 1)],
      b = points[Math.min(points.length - 1, i + 1)]
    const { nx, ny } = frameOf(a, b)
    return { x, y, u: nx, v: ny }
  })
  const cuts = new Float32Array(sections.flatMap(({ x, y, u, v }) => [x, y, u, v]))
  const floor = (d: number) => -depth * (1 - Math.min(1, Math.max(0, d / run))) ** 1.45
  function point(d: number, w: number, z: number): Vertex {
    const i = Math.max(0, Math.min(points.length - 2, Math.floor(d / step)))
    const a = sections[i],
      b = sections[i + 1],
      t = d / step - i
    if (d < 0) return [a.x - d * a.v + w * a.u, a.y + d * a.u + w * a.v, z]
    return [
      a.x + (b.x - a.x) * t + w * (a.u + (b.u - a.u) * t),
      a.y + (b.y - a.y) * t + w * (a.v + (b.v - a.v) * t),
      z,
    ]
  }
  const light = (d: number) => (d < 0 ? 0.12 + 0.31 * Math.exp(d / 4) : 1 - 0.57 * Math.exp(-d / 6))
  const face = (a: number, b: number, l: number, r: number, color: number, z = 0) => {
    mesh.gradient(
      point(a, l, floor(a) + z),
      point(a, r, floor(a) + z),
      point(b, r, floor(b) + z),
      point(b, l, floor(b) + z),
      tint(color, light(a)),
      tint(color, light(b)),
    )
  }
  const horizontal = (a: number, b: number, l: number, r: number, z: number, color: number) => {
    mesh.quad(point(a, l, z), point(a, r, z), point(b, r, z), point(b, l, z), color)
  }
  const wall = (d: number, l: number, r: number, low: number, high: number, color: number) => {
    mesh.quad(point(d, l, low), point(d, r, low), point(d, r, high), point(d, l, high), color)
  }
  const roof = -Math.min(0.5, depth * 0.18)
  for (let i = -3; i < points.length - 1; i++) {
    const a = i < 0 ? i * 3 : i * step,
      b = i < 0 ? a + 3 : (i + 1) * step
    let left = -half
    for (const { kind, width, mark } of strips) {
      const right = left + width
      const sidewalk = ['sidewalk', 'footway', 'path', 'pedestrian', 'steps'].includes(kind)
      const tramway = kind === 'tramway'
      const track = kind === 'track'
      const color = sidewalk
        ? material.sidewalk
        : track
          ? material.ballast
          : tramway
            ? material.tramBed
            : (colors[kind] ?? material.asphalt)
      face(a, b, left, right, color, sidewalk ? 0.08 : 0)
      if (tramway) {
        // Grooved rails in a paved bed, as trams have on the surface and on bridges.
        const c = left + width / 2
        for (const s of [-1, 1]) {
          face(a, b, c + s * (GAUGE / 2) - 0.045, c + s * (GAUGE / 2) + 0.045, material.steel, 0.04)
          face(
            a,
            b,
            c + s * (GAUGE / 2 - 0.06) - 0.015,
            c + s * (GAUGE / 2 - 0.06) + 0.015,
            material.groove,
            0.045,
          )
        }
      }
      if (track) {
        // Standard gauge on sleepers, lit like the floor so it darkens into the bore.
        const c = left + width / 2
        for (let d = Math.ceil(a / 0.65) * 0.65; d < b; d += 0.65)
          face(d, Math.min(b, d + 0.24), c - 1.3, c + 1.3, material.sleeper, 0.1)
        for (const s of [-1, 1])
          face(a, b, c + s * (GAUGE / 2) - 0.04, c + s * (GAUGE / 2) + 0.04, material.steel, 0.2)
      }
      if (mark) {
        const paint = material.paint
        if (mark === 'dash') {
          for (let d = Math.floor(a / 5) * 5; d < b; d += 5)
            if (d + 2.25 > a)
              face(Math.max(a, d), Math.min(b, d + 2.25), right - 0.075, right + 0.075, paint, 0.035)
        } else face(a, b, right - 0.075, right + 0.075, paint, 0.035)
      }
      if (sidewalk) {
        for (const y of [left, right])
          mesh.quad(
            point(a, y, floor(a)),
            point(b, y, floor(b)),
            point(b, y, floor(b) + 0.08),
            point(a, y, floor(a) + 0.08),
            0x637681,
          )
      }
      left = right
    }
    for (const sign of [-1, 1]) {
      const y = sign * half
      const side = (lowA: number, lowB: number, top: number, color: number) => {
        mesh.gradient(
          point(a, y, lowA),
          point(a, y, top),
          point(b, y, top),
          point(b, y, lowB),
          tint(color, light(a)),
          tint(color, light(b)),
        )
      }
      side(floor(a), floor(b), 0.1, sign < 0 ? 0x758993 : 0x9cadb1)
      horizontal(a, b, y - 0.14, y + 0.14, 0.105, 0xc3cfce)
      if (a >= 0 && floor(b) < -0.7) side(-0.32, -0.32, -0.23, 0x546a76)
      if (a < 0) {
        horizontal(a, b, y - sign * 0.25, y - sign * 0.62, roof - 0.05, 0xffdfa0)
        const h = roof - 0.32
        mesh.quad(
          point(a + 0.4, y * 0.99, h),
          point(a + 1.5, y * 0.99, h),
          point(a + 1.5, y * 0.99, h + 0.11),
          point(a + 0.4, y * 0.99, h + 0.11),
          0xffe6ae,
        )
      }
    }
  }
  // Recessed fixtures are visible below the soffit when looking into the bore.
  for (let lane = 0; lane < strips.length; lane++) {
    const x = half * ((2 * lane + 1) / strips.length - 1)
    const w = Math.min(0.48, (half / strips.length) * 0.6)
    for (const d of [-0.35, -2.8, -5.25]) {
      wall(d, x - w - 0.08, x + w + 0.08, roof - 0.25, roof, 0x24313a)
      wall(d + 0.02, x - w, x + w, roof - 0.21, roof - 0.055, 0xffe6a3)
    }
  }
  wall(-9, -half, half, -depth, 0, 0x101e29)
  horizontal(-9, 0, -half, half, roof, 0x293f4b)
  wall(0, -half, half, roof, 0.14, 0x627780)
  horizontal(-0.22, 0.25, -half - 0.14, half + 0.14, 0.15, 0xd1dad6)
  for (const sign of [-1, 1]) {
    const y = sign * half
    wall(0.02, y - sign * 0.22, y, -depth, 0, 0x85969a)
    wall(0.04, y - sign * 0.34, y - sign * 0.18, roof - 0.23, roof - 0.06, 0xffe8ae)
  }
  // Floor height under a point of the open ramp, for tracks laid in it. Points
  // inside the bore or beside the opening have none.
  function floorAt([x, y]: Point) {
    let best = Infinity,
      out: number | undefined
    for (let i = 1; i < points.length; i++) {
      const [ax, ay] = points[i - 1],
        [bx, by] = points[i]
      const ux = bx - ax,
        uy = by - ay
      const t = ((x - ax) * ux + (y - ay) * uy) / (ux * ux + uy * uy || 1)
      if (t < (i === 1 ? -0.05 : 0) || t > 1) continue
      const d2 = (x - ax - ux * t) ** 2 + (y - ay - uy * t) ** 2
      if (d2 < best && d2 <= half * half) {
        best = d2
        out = floor(Math.max(0, (i - 1 + t) * step))
      }
    }
    return out
  }
  return { mesh, cuts, half, floorAt }
}
