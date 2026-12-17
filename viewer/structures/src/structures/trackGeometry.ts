import { material } from '../materials'
import type { Point, Vertex } from '../core/types'
import type { Mesh } from '../geometry/mesh'
import { frameOf, cast } from '../geometry/polyline'

export const GAUGE = 1.435
export function deck(
  mesh: Mesh,
  shade: Mesh,
  a: Point,
  b: Point,
  ha: number,
  hb: number,
  width: number,
) {
  const { nx, ny } = frameOf(a, b)
  const at = (p: Point, side: number, z: number): Vertex => [
    p[0] + (nx * side * width) / 2,
    p[1] + (ny * side * width) / 2,
    z,
  ]
  // The slab is 1.3 m deep but stops at grade near the abutments.
  const la = Math.max(0, ha - 1.3),
    lb = Math.max(0, hb - 1.3)
  mesh.quad(at(a, -1, ha), at(a, 1, ha), at(b, 1, hb), at(b, -1, hb), material.ballast)
  mesh.quad(at(a, -1, la), at(a, 1, la), at(b, 1, lb), at(b, -1, lb), material.underside)
  for (const side of [-1, 1]) {
    mesh.quad(
      at(a, side, ha),
      at(b, side, hb),
      at(b, side, lb),
      at(a, side, la),
      side < 0 ? 0x758993 : 0x9cadb1,
    )
    mesh.quad(
      at(a, side, ha),
      at(b, side, hb),
      at(b, side, hb + 0.6),
      at(a, side, ha + 0.6),
      material.parapet,
    )
    const inner = side * (1 - 0.5 / width)
    mesh.quad(
      at(a, side, ha + 0.6),
      at(b, side, hb + 0.6),
      at(b, inner, hb + 0.6),
      at(a, inner, ha + 0.6),
      0xc3cfce,
    )
  }

  shade.quad(
    cast(at(a, -1, ha)),
    cast(at(a, 1, ha)),
    cast(at(b, 1, hb)),
    cast(at(b, -1, hb)),
    material.shadow,
    0.18,
  )
}

export function track(
  mesh: Mesh,
  a: Point,
  b: Point,
  ha: number,
  hb: number,
  embedded: boolean,
  bed = true,
) {
  const { u, v, nx, ny } = frameOf(a, b)
  const at = (t: number, side: number, z: number): Vertex => [
    a[0] + (b[0] - a[0]) * t + nx * side,
    a[1] + (b[1] - a[1]) * t + ny * side,
    ha + (hb - ha) * t + z,
  ]
  const band = (l: number, r: number, z: number, color: number) =>
    mesh.quad(at(0, l, z), at(0, r, z), at(1, r, z), at(1, l, z), color)
  if (embedded) {
    // Grooved rails set flush in a paved track bed between the road lanes.
    if (bed) band(-1.4, 1.4, 0.06, material.tramBed)
    for (const s of [-1, 1]) {
      band((s * GAUGE) / 2 - 0.045, (s * GAUGE) / 2 + 0.045, 0.1, material.steel)
      band(s * (GAUGE / 2 - 0.06) - 0.015, s * (GAUGE / 2 - 0.06) + 0.015, 0.105, material.groove)
    }
    return
  }
  band(-1.6, 1.6, 0.03, material.ballast)
  // Sleeper positions come from the position along the segment's direction, so
  // the copies of a line in neighbouring tile buffers put them in the same places.
  const sa = a[0] * u + a[1] * v,
    sb = b[0] * u + b[1] * v
  for (let s = Math.ceil(sa / 0.65) * 0.65; s < sb; s += 0.65) {
    const t0 = (s - sa) / (sb - sa),
      t1 = Math.min(1, (s + 0.24 - sa) / (sb - sa))
    mesh.quad(at(t0, -1.3, 0.1), at(t0, 1.3, 0.1), at(t1, 1.3, 0.1), at(t1, -1.3, 0.1), material.sleeper)
  }
  for (const s of [-1, 1]) {
    const c = (s * GAUGE) / 2
    band(c - 0.04, c + 0.04, 0.24, material.steel)
    mesh.quad(at(0, c, 0.1), at(1, c, 0.1), at(1, c, 0.24), at(0, c, 0.24), 0x59646a)
  }
}
