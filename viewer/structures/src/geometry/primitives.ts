import type { Point, Vertex, Height } from '../core/types'
import type { Mesh } from '../geometry/mesh'
import earcut, { flatten } from 'earcut'
import type { Position } from 'geojson'
import { length2, cast } from './polyline'

export function fill(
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
    return shadow ? cast([...p, z]) : [...p, z + offset]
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
export function strip(
  mesh: Mesh,
  a: Point,
  b: Point,
  h: Height,
  width: number,
  color: number,
  offset: number,
) {
  const dx = b[0] - a[0],
    dy = b[1] - a[1],
    length = Math.hypot(dx, dy)
  if (length < 0.001) return
  const x = ((dy / length) * width) / 2,
    y = ((-dx / length) * width) / 2
  const point = ([u, v]: Point, k: number): Vertex => [u + k * x, v + k * y, h([u, v]) + offset]
  mesh.quad(point(a, -1), point(a, 1), point(b, 1), point(b, -1), color)
}
