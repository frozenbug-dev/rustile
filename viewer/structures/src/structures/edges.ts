import type { DeckFootprints } from './walls'
import { material } from '../materials'
import type { Point, Height } from '../core/types'
import type { Mesh } from '../geometry/mesh'
import { strip } from '../geometry/primitives'
import { densify } from '../geometry/polyline'
import type { Position } from 'geojson'

export function line(
  mesh: Mesh,
  path: Position[],
  height: Height,
  kind: string,
  edge: { footprints: DeckFootprints; level: number; profile?: string } | undefined,
  bottom: Height,
  pathEdge: boolean,
) {
  const points = densify(path.map(mesh.frame.point), 4)
  let distance = 0
  for (let i = 1; i < points.length; i++) {
    const a = points[i - 1],
      b = points[i]
    const length = Math.hypot(b[0] - a[0], b[1] - a[1])
    if (edge) {
      for (const [from, to] of edge.footprints.exposed(edge.level, a, b, height, edge.profile))
        wall(mesh, from, to, height, bottom, pathEdge)
    } else if (kind === 'lane' || kind === 'crossing' || kind === 'cycle_crossing') {
      const cycle = kind === 'cycle_crossing'
      const period = cycle ? 1.2 : kind === 'lane' ? 5.2 : 0.95
      const at = (d: number): Point => [
        a[0] + ((b[0] - a[0]) * d) / length,
        a[1] + ((b[1] - a[1]) * d) / length,
      ]
      for (let start = -(distance % period); start < length; start += period) {
        const end = Math.min(length, start + period * (cycle ? 0.5 : 0.45))
        if (end > 0)
          strip(
            mesh,
            at(Math.max(0, start)),
            at(end),
            height,
            cycle ? 0.2 : kind === 'lane' ? 0.15 : 3,
            material.paint,
            0.09,
            kind === 'crossing' ? 0.5 : 1,
          )
      }
    } else if (kind === 'step') strip(mesh, a, b, height, 0.06, material.tread, 0.09)
    else strip(mesh, a, b, height, kind === 'stop' ? 0.45 : 0.15, material.paint, 0.09)
    distance += length
  }
}

function wall(mesh: Mesh, a: Point, b: Point, height: Height, bottom: Height, pathEdge: boolean) {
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
    const length = Math.hypot(b[0] - a[0], b[1] - a[1])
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
    return
  }
  band(z + 0.53, w + 0.53, z, w, material.parapet)
  band(z, w, Math.max(baseA, z - 0.32), Math.max(baseB, w - 0.32), 0xc0cac8)
  band(Math.max(baseA, z - 0.32), Math.max(baseB, w - 0.32), baseA, baseB, 0x506671)
  band(baseA, baseB, Math.min(z, baseA + 0.18), Math.min(w, baseB + 0.18), 0x293f4c)
  strip(mesh, a, b, height, 0.36, 0xe3e6dc, 0.54)
  strip(mesh, a, b, bottom, 0.4, 0x293f4c, 0)
}
