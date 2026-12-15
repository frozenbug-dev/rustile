import { expect, test } from '@playwright/test'
import { railPortals, surface, tracks } from '../src/renderer/rails'
import { entrance } from '../src/renderer/portal'
import { Mesh, type Frame, type Point } from '../src/renderer/mesh'
import type { profiles } from '../src/renderer/deck'
import type { Map as StreetMap } from 'maplibre-gl'

type Line = { kind: string; bridge?: boolean; tunnel?: boolean; path: Point[] }
const frame = { point: (p: Point) => p } as Frame
function mapOf(lines: Line[]) {
  const features = lines.map(({ kind, bridge, tunnel, path }) => ({
    properties: { kind, bridge, tunnel },
    geometry: { type: 'LineString', coordinates: path },
  }))
  return { querySourceFeatures: () => features } as unknown as StreetMap
}
const heights = (mesh: Mesh) => mesh.data.filter((_, i) => i % 7 === 2)

test('tram ramps follow the surface track across tile copies and share road ramps', () => {
  // The surface track is split by a tile edge, with both copies overlapping in the buffer.
  const lines: Line[] = [
    {
      kind: 'tram',
      tunnel: true,
      path: [
        [0, 0],
        [0, 100],
      ],
    },
    {
      kind: 'tram',
      path: [
        [0, 0],
        [0, -60],
      ],
    },
    {
      kind: 'tram',
      path: [
        [0, -50],
        [0, -120],
      ],
    },
    {
      kind: 'subway',
      tunnel: true,
      path: [
        [30, 0],
        [30, 100],
      ],
    },
    // A subway that never reaches the surface has no ramp.
    {
      kind: 'subway',
      tunnel: true,
      path: [
        [30, 0],
        [30, -100],
      ],
    },
  ]
  const [ramp, ...rest] = railPortals(mapOf(lines), frame, [])
  expect(rest).toHaveLength(0)
  // 5.6 m deep at 7% gives an 80 m ramp, longer than the first copy.
  expect(ramp.cuts).toHaveLength(15 * 4)
  expect(ramp.cuts.at(-3)).toBeCloseTo(-80)
  expect(ramp.mesh.data.every(Number.isFinite)).toBe(true)
  expect(Math.min(...heights(ramp.mesh))).toBeCloseTo(-5.6)

  // The surface track is drawn at grade except where the ramp draws its own rails.
  const all = surface(mapOf(lines), new Mesh(frame), [])
  const outside = surface(mapOf(lines), new Mesh(frame), [ramp])
  expect(outside).toBeGreaterThan(0)
  expect(outside).toBeLessThan(all - 30)

  const road = entrance(
    frame,
    [
      [0, 0],
      [0, -30],
      [0, -60],
    ],
    {
      strips: [{ kind: 'bus', width: 7, mark: '' }],
      depth: 5,
      run: 60,
    },
  )
  const before = road.mesh.data.length
  expect(railPortals(mapOf(lines), frame, [road])).toHaveLength(0)
  expect(road.mesh.data.length).toBeGreaterThan(before)
})

test('rail bridges get their own deck rising from the abutments', () => {
  const lines: Line[] = [
    {
      kind: 'rail',
      path: [
        [0, -40],
        [0, 0],
      ],
    },
    {
      kind: 'rail',
      bridge: true,
      path: [
        [0, 0],
        [0, 100],
      ],
    },
    {
      kind: 'rail',
      path: [
        [0, 100],
        [0, 140],
      ],
    },
  ]
  const none = { deckAt: () => undefined } as unknown as ReturnType<typeof profiles>
  const mesh = new Mesh(frame),
    shade = new Mesh(frame)
  const { decks, samples } = tracks(mapOf(lines), mesh, shade, none)
  expect(decks).toBe(1)
  expect(mesh.data.every(Number.isFinite)).toBe(true)
  const z = heights(mesh)
  // The 7 m deck plus rails on sleepers, back to grade at both abutments.
  expect(Math.max(...z)).toBeCloseTo(7.6)
  expect(Math.min(...z)).toBeCloseTo(0)
  expect(samples.length).toBeGreaterThan(10)
  expect(samples.every((s) => s.height <= 7 && s.level === 1)).toBe(true)
})
