import type { Map as StreetMap } from 'maplibre-gl'
import type { Frame, Mesh, Point } from './mesh'
import type { Sample, profiles } from './deck'
import { entrance } from './portal'

type Opening = ReturnType<typeof entrance>

type Profile = ReturnType<typeof profiles>
type Vertex = [number, number, number]
type Piece = { kind: string; path: Point[]; bridge: boolean; tunnel: boolean }

// Every kind the basemap draws as a track line. In 3D they are all drawn here,
// on the ground as on structures, so a line looks the same along its length.
const KINDS = ['rail', 'light_rail', 'tram', 'narrow_gauge', 'subway', 'funicular', 'monorail']
const GAUGE = 1.435
const light = (kind: string) => kind === 'tram' || kind === 'light_rail'
// Trams have grooved rails in a paved bed everywhere; other tracks lie on sleepers.
const grooved = (kind: string) => kind === 'tram'

// Shortbread `streets` lines, in metres around the frame. Tiles repeat a line
// in their buffers, so every rule below must give the same result for both copies.
function pieces(map: StreetMap, frame: Frame): Piece[] {
  const out: Piece[] = []
  for (const f of map.querySourceFeatures('streets', { sourceLayer: 'streets' })) {
    const { kind, bridge, tunnel } = f.properties
    if (!KINDS.includes(kind)) continue
    const g = f.geometry
    const lines =
      g.type === 'LineString' ? [g.coordinates] : g.type === 'MultiLineString' ? g.coordinates : []
    for (const line of lines)
      if (line.length > 1)
        out.push({ kind, path: line.map(frame.point), bridge: bridge === true, tunnel: tunnel === true })
  }
  return out
}

function project([x, y]: Point, path: Point[]) {
  let best = { d2: Infinity, i: 0, t: 0 }
  for (let i = 1; i < path.length; i++) {
    const [a, b] = path[i - 1],
      [c, d] = path[i]
    const u = c - a,
      v = d - b
    const t = Math.max(0, Math.min(1, ((x - a) * u + (y - b) * v) / (u * u + v * v || 1)))
    const d2 = (x - a - t * u) ** 2 + (y - b - t * v) ** 2
    if (d2 < best.d2) best = { d2, i, t }
  }
  return best
}

function densify(path: Point[], step: number) {
  const out: Point[] = [path[0]]
  for (let i = 1; i < path.length; i++) {
    const a = path[i - 1],
      b = path[i]
    const n = Math.max(1, Math.ceil(Math.hypot(b[0] - a[0], b[1] - a[1]) / step))
    for (let k = 1; k <= n; k++)
      out.push([a[0] + ((b[0] - a[0]) * k) / n, a[1] + ((b[1] - a[1]) * k) / n])
  }
  return out
}

// Where a structure meets a surface line of any track kind: an abutment or a portal.
function joins(structures: Piece[], ground: Piece[]) {
  const found: { p: Point; inward: Point; kind: string; piece: Piece }[] = []
  for (const piece of structures)
    for (const [end, next] of [
      [piece.path[0], piece.path[1]],
      [piece.path.at(-1)!, piece.path.at(-2)!],
    ]) {
      const len = Math.hypot(next[0] - end[0], next[1] - end[1]) || 1
      // The surface track must continue the structure. A line crossing the clipped
      // end of a structure at a tile edge is not a join.
      const continues = ground.some((g) => {
        const { d2, i } = project(end, g.path)
        if (d2 >= 0.36) return false
        const { u, v } = frameOf(g.path[i - 1], g.path[i])
        return Math.abs(u * (next[0] - end[0]) + v * (next[1] - end[1])) / len > 0.7
      })
      if (!continues) continue
      if (found.some((j) => (j.p[0] - end[0]) ** 2 + (j.p[1] - end[1]) ** 2 < 4)) continue
      found.push({
        p: end,
        inward: [(next[0] - end[0]) / len, (next[1] - end[1]) / len],
        kind: piece.kind,
        piece,
      })
    }
  return found
}

function smooth(t: number) {
  t = Math.max(0, Math.min(1, t))
  return t * t * (3 - 2 * t)
}

/**
 * Tracks on bridges. A track inside a road deck is laid on that deck; any other
 * rail bridge gets its own ballasted deck, rising from its abutments over 32 m
 * to an illustrative 6 m (trams) or 7 m (rail). Returns pier samples for decks.
 */
export function tracks(map: StreetMap, mesh: Mesh, shade: Mesh, profile: Profile) {
  const all = pieces(map, mesh.frame)
  const ground = all.filter((p) => !p.bridge && !p.tunnel)
  const bridges = all.filter((p) => p.bridge && !p.tunnel)
  const abutments = joins(bridges, ground).map((j) => j.p)
  const samples: Sample[] = []
  let decks = 0,
    distance = Infinity
  for (const piece of bridges) {
    const peak = light(piece.kind) ? 6 : 7
    const own = (p: Point) => {
      let d = Infinity
      for (const a of abutments) d = Math.min(d, Math.hypot(p[0] - a[0], p[1] - a[1]))
      return peak * smooth(d / 32)
    }
    const path = densify(piece.path, 2)
    const decksUnder = path.map((p) => profile.deckAt(p))
    const embedded = decksUnder.filter(Boolean).length * 2 >= path.length
    // A separate track deck beside a road bridge takes the road's height.
    const known = path.map((p, i) => (embedded ? decksUnder[i] : profile.deckAt(p, 6))?.height)
    const heights = fillGaps(path, known, own)
    if (!embedded) for (const [x, y] of path) distance = Math.min(distance, Math.hypot(x, y))
    const width = light(piece.kind) ? 3.8 : 4.6
    if (!embedded) decks++
    for (let i = 1; i < path.length; i++) {
      const a = path[i - 1],
        b = path[i]
      if (!embedded) {
        deck(mesh, shade, a, b, heights[i - 1], heights[i], width)
        // Piers are placed every 6 m along the deck; supports() spaces and checks them.
        const { u, v } = frameOf(a, b)
        if (Math.floor((a[0] * u + a[1] * v) / 6) !== Math.floor((b[0] * u + b[1] * v) / 6))
          samples.push({
            p: b,
            level: 1,
            height: heights[i],
            depth: 1.3,
            width,
            angle: Math.atan2(b[0] - a[0], b[1] - a[1]),
          })
      }
      track(mesh, a, b, heights[i - 1], heights[i], embedded || grooved(piece.kind))
    }
  }
  return { samples, decks, distance }
}

// Points without a road deck nearby are interpolated between the ones that have
// one. Towards an end, the abutment ramp is scaled to meet the last road height,
// so the deck never steps where the road deck beside it ends.
function fillGaps(path: Point[], known: (number | undefined)[], own: (p: Point) => number) {
  const out = path.map(own)
  const found = known.flatMap((h, i) => (h == null ? [] : [i]))
  if (!found.length) return out
  const first = found[0],
    last = found.at(-1)!
  for (let i = 0; i < path.length; i++) {
    const h = known[i]
    if (h != null) out[i] = h
    else if (i < first || i > last) {
      const j = i < first ? first : last
      out[i] = Math.min(known[j]!, (own(path[i]) * known[j]!) / Math.max(0.5, own(path[j])))
    } else {
      let a = i,
        b = i
      while (known[a] == null) a--
      while (known[b] == null) b++
      out[i] = known[a]! + ((known[b]! - known[a]!) * (i - a)) / (b - a)
    }
  }
  return out
}

function frameOf(a: Point, b: Point) {
  const dx = b[0] - a[0],
    dy = b[1] - a[1],
    len = Math.hypot(dx, dy) || 1
  return { u: dx / len, v: dy / len, nx: dy / len, ny: -dx / len, len }
}

function deck(mesh: Mesh, shade: Mesh, a: Point, b: Point, ha: number, hb: number, width: number) {
  const { nx, ny } = frameOf(a, b)
  const at = (p: Point, side: number, z: number): Vertex => [
    p[0] + (nx * side * width) / 2,
    p[1] + (ny * side * width) / 2,
    z,
  ]
  // The slab is 1.3 m deep but stops at grade near the abutments.
  const la = Math.max(0, ha - 1.3),
    lb = Math.max(0, hb - 1.3)
  mesh.quad(at(a, -1, ha), at(a, 1, ha), at(b, 1, hb), at(b, -1, hb), 0x8b8d88)
  mesh.quad(at(a, -1, la), at(a, 1, la), at(b, 1, lb), at(b, -1, lb), 0x344953)
  for (const side of [-1, 1]) {
    mesh.quad(
      at(a, side, ha),
      at(b, side, hb),
      at(b, side, lb),
      at(a, side, la),
      side < 0 ? 0x758993 : 0x9cadb1,
    )
    mesh.quad(at(a, side, ha), at(b, side, hb), at(b, side, hb + 0.6), at(a, side, ha + 0.6), 0x899da4)
    const inner = side * (1 - 0.5 / width)
    mesh.quad(
      at(a, side, ha + 0.6),
      at(b, side, hb + 0.6),
      at(b, inner, hb + 0.6),
      at(a, inner, ha + 0.6),
      0xc3cfce,
    )
  }
  const cast = ([x, y, z]: Vertex): Vertex => [x + z * 0.34, y - z * 0.52, 0.01]
  shade.quad(
    cast(at(a, -1, ha)),
    cast(at(a, 1, ha)),
    cast(at(b, 1, hb)),
    cast(at(b, -1, hb)),
    0x102630,
    0.18,
  )
}

function track(mesh: Mesh, a: Point, b: Point, ha: number, hb: number, embedded: boolean, bed = true) {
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
    if (bed) band(-1.4, 1.4, 0.06, 0x66757a)
    for (const s of [-1, 1]) {
      band((s * GAUGE) / 2 - 0.045, (s * GAUGE) / 2 + 0.045, 0.1, 0xc9d0d3)
      band(s * (GAUGE / 2 - 0.06) - 0.015, s * (GAUGE / 2 - 0.06) + 0.015, 0.105, 0x2b363c)
    }
    return
  }
  band(-1.6, 1.6, 0.03, 0x8b8d88)
  // Sleeper positions come from the position along the segment's direction, so
  // the copies of a line in neighbouring tile buffers put them in the same places.
  const sa = a[0] * u + a[1] * v,
    sb = b[0] * u + b[1] * v
  for (let s = Math.ceil(sa / 0.65) * 0.65; s < sb; s += 0.65) {
    const t0 = (s - sa) / (sb - sa),
      t1 = Math.min(1, (s + 0.24 - sa) / (sb - sa))
    mesh.quad(at(t0, -1.3, 0.1), at(t0, 1.3, 0.1), at(t1, 1.3, 0.1), at(t1, -1.3, 0.1), 0x6b5e52)
  }
  for (const s of [-1, 1]) {
    const c = (s * GAUGE) / 2
    band(c - 0.04, c + 0.04, 0.24, 0xc9d0d3)
    mesh.quad(at(0, c, 0.1), at(1, c, 0.1), at(1, c, 0.24), at(0, c, 0.24), 0x59646a)
  }
}

/**
 * Open ramps down to tram and rail tunnels, built where a tunnel meets a surface
 * track. The ramp follows the surface track outwards at 7% for trams and 3.5% for
 * rail, down to 5.6 m and 7 m; it is steepened when less track is mapped.
 */
export function railPortals(map: StreetMap, frame: Frame, roads: Opening[]) {
  const all = pieces(map, frame)
  const ground = all.filter((p) => !p.bridge && !p.tunnel)
  const tunnels = all.filter((p) => p.tunnel)
  return joins(tunnels, ground).flatMap(({ p, inward, kind }) => {
    const depth = light(kind) ? 5.6 : 7
    const path = follow(p, inward, ground, depth / (light(kind) ? 0.07 : 0.035))
    // Trams sharing a road tunnel run down the road's ramp: lay the rails on its
    // floor, in the same paved bed as on the street, instead of cutting a second
    // trench beside it.
    const steps = densify(path, 2)
    const start = steps.slice(0, 11)
    const road = roads.find(
      (o) => start.filter((q) => o.floorAt(q) != null).length * 3 >= start.length * 2,
    )
    if (road) {
      for (let i = 1; i < steps.length; i++) {
        let a = steps[i - 1],
          b = steps[i]
        const on = (q: Point) => road.floorAt(q) != null
        if (!on(a) && !on(b)) continue
        // The piece crossing the top of the ramp is cut there, to meet the street bed.
        if (!on(a)) a = edge(a, b, on)
        else if (!on(b)) b = edge(b, a, on)
        track(road.mesh, a, b, road.floorAt(a)!, road.floorAt(b)!, true)
      }
      return []
    }
    let length = 0
    for (let i = 1; i < path.length; i++)
      length += Math.hypot(path[i][0] - path[i - 1][0], path[i][1] - path[i - 1][1])
    if (length < 20) return []
    const count = Math.min(21, Math.max(3, Math.ceil(length / 6) + 1))
    const points = resample(path, length, count)
    const opening = entrance(frame, points, {
      strips: [{ kind: grooved(kind) ? 'tramway' : 'track', width: light(kind) ? 3.6 : 4.4, mark: '' }],
      depth,
      run: length,
    })
    return [{ ...opening, distance: Math.min(...points.map(([x, y]) => Math.hypot(x, y))) }]
  })
}

/**
 * Surface tracks, drawn at grade with the same rails as on bridges and ramps.
 * Stretches inside an open ramp are skipped: the ramp draws its own rails there.
 */
export function surface(map: StreetMap, mesh: Mesh, openings: Opening[]) {
  let drawn = 0
  const inside = (p: Point) => openings.some((o) => o.floorAt(p) != null)
  for (const piece of pieces(map, mesh.frame)) {
    if (piece.bridge || piece.tunnel) continue
    const path = densify(piece.path, 2)
    for (let i = 1; i < path.length; i++) {
      let a = path[i - 1],
        b = path[i]
      const ia = inside(a),
        ib = inside(b)
      if (ia && ib) continue
      // A piece crossing the top of a ramp is cut where the ramp begins; dropping
      // it whole left a gap of bare ground before the ramp.
      if (ia) a = edge(b, a, inside)
      else if (ib) b = edge(a, b, inside)
      track(mesh, a, b, 0, 0, grooved(piece.kind))
      drawn++
    }
  }
  return drawn
}

// The point where a segment from `from` (outside) to `to` (inside) crosses into
// `inside`, found by bisection. The point returned is just inside.
function edge(from: Point, to: Point, inside: (p: Point) => boolean): Point {
  let lo = 0,
    hi = 1
  const at = (t: number): Point => [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t]
  for (let k = 0; k < 12; k++) {
    const mid = (lo + hi) / 2
    if (inside(at(mid))) hi = mid
    else lo = mid
  }
  return at(hi)
}

// Walk the surface tracks away from the tunnel, crossing tile copies and way
// splits, until the ramp is long enough.
function follow(start: Point, inward: Point, ground: Piece[], run: number) {
  const path: Point[] = [start]
  let dir: Point = [-inward[0], -inward[1]],
    length = 0
  const used = new Set<Piece>()
  for (let hop = 0; hop < 8 && length < run; hop++) {
    const end = path.at(-1)!
    let best: { piece: Piece; i: number; t: number; forward: boolean } | undefined
    for (const piece of ground) {
      if (used.has(piece)) continue
      const { d2, i, t } = project(end, piece.path)
      if (d2 > 0.36) continue
      const [a, b] = [piece.path[i - 1], piece.path[i]]
      const { u, v } = frameOf(a, b)
      const dot = u * dir[0] + v * dir[1]
      if (Math.abs(dot) < 0.5) continue
      best = { piece, i, t, forward: dot > 0 }
      break
    }
    if (!best) break
    used.add(best.piece)
    const { piece, i, forward } = best
    const rest = forward ? piece.path.slice(i) : piece.path.slice(0, i).reverse()
    for (const q of rest) {
      const last = path.at(-1)!
      const step = Math.hypot(q[0] - last[0], q[1] - last[1])
      if (step < 0.05) continue
      if (length + step >= run) {
        const k = (run - length) / step
        path.push([last[0] + (q[0] - last[0]) * k, last[1] + (q[1] - last[1]) * k])
        length = run
        break
      }
      path.push(q)
      length += step
      dir = [(q[0] - last[0]) / step, (q[1] - last[1]) / step]
    }
  }
  return path
}

function resample(path: Point[], length: number, count: number) {
  const out: Point[] = []
  let i = 1,
    walked = 0
  for (let k = 0; k < count; k++) {
    const target = (length * k) / (count - 1)
    while (i < path.length - 1) {
      const step = Math.hypot(path[i][0] - path[i - 1][0], path[i][1] - path[i - 1][1])
      if (walked + step >= target) break
      walked += step
      i++
    }
    const a = path[i - 1],
      b = path[i]
    const step = Math.hypot(b[0] - a[0], b[1] - a[1]) || 1
    const t = Math.max(0, Math.min(1, (target - walked) / step))
    out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t])
  }
  return out
}
