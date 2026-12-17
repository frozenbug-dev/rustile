import { expect, test } from '@playwright/test'
import { buildScene } from '../src/scene'
import { stride } from '../src/geometry/mesh'
import { projectSegment } from '../src/geometry/polyline'
import type { Features } from '../src/sources/features'
import { frame } from './frame'

test('one snapshot per scene, with contiguous portal, shadow and solid batches', () => {
  const reads = new Map<string, number>()
  const read: Features = (layer) => {
    reads.set(layer, (reads.get(layer) ?? 0) + 1)
    switch (layer) {
      // A mapped bridge outline covering the road must not create another deck.
      case 'bridge_areas':
      case 'street_surfaces':
        return [
          {
            properties: { structure: 'bridge', height: 5 },
            geometry: {
              type: 'Polygon',
              coordinates: [
                [
                  [0, 0],
                  [4, 0],
                  [4, 4],
                  [0, 4],
                  [0, 0],
                ],
              ],
            },
          },
        ]
      case 'bridge_profiles':
        return [
          {
            properties: { layer: 1, height: 5, width: 4, depth: 1, bearing: 0 },
            geometry: { type: 'Point', coordinates: [0, 0] },
          },
        ]
      case 'tunnel_portals':
        return [0, 1, 2].map((station) => ({
          properties: { portal: 'a', station, count: 3, run: 6, depth: 1, strips: 'driving,3,' },
          geometry: { type: 'Point' as const, coordinates: [0, station * 3] },
        }))
      default:
        return []
    }
  }
  const { batches, decks } = buildScene(read, frame, true)
  expect(decks).toBe(1)
  expect(batches).toHaveLength(3)
  expect(batches[0].portal?.cuts).toHaveLength(12)
  expect(batches.map((b) => b.shadow)).toEqual([false, true, false])
  let start = 0
  for (const batch of batches) {
    expect(batch.start).toBe(start)
    expect(batch.count % 3).toBe(0)
    expect(batch.mesh.data.length).toBe(batch.count * stride)
    expect(batch.mesh.data.every(Number.isFinite)).toBe(true)
    start += batch.count
  }
  expect([...reads.values()].every((n) => n === 1)).toBe(true)
  expect(buildScene(read, frame, false).batches).toHaveLength(2)
  expect(reads.get('streets')).toBe(2)
  expect(reads.get('tunnel_portals')).toBe(1)
})

test('segment projection handles repeated points and clamps beyond endpoints', () => {
  expect(projectSegment([3, 4], [0, 0], [0, 0])).toEqual({ t: 0, d2: 25 })
  expect(projectSegment([3, 4], [0, 0], [2, 0])).toEqual({ t: 1, d2: 17 })
})

test('bridge zebra polygons follow the deck as paint without adding a slab', () => {
  const scene = buildScene(
    (layer) =>
      layer === 'lane_markings'
        ? [
            {
              properties: { kind: 'crossing', structure: 'bridge', height: 5 },
              geometry: {
                type: 'Polygon',
                coordinates: [
                  [
                    [0, 0],
                    [3, 0],
                    [3, 0.5],
                    [0, 0.5],
                    [0, 0],
                  ],
                ],
              },
            },
          ]
        : [],
    frame,
    false,
  )
  expect(scene.decks).toBe(0)
  expect(scene.batches).toHaveLength(1)
  const { mesh, count } = scene.batches[0]
  expect(count).toBe(6)
  for (let i = 0; i < mesh.data.length; i += stride) {
    expect(mesh.data[i + 2]).toBeCloseTo(5.09)
    expect(mesh.data[i + 6]).toBe(0.5)
    expect(mesh.data[i + 3]).toBe(1)
  }
})

test('pedestrian decks use the dotted fill, road and cycle decks do not', () => {
  const cases: [string, string, boolean][] = [
    ['pedestrian_areas', 'footway', true],
    ['pedestrian_areas', 'pedestrian', true],
    ['intersections', 'sidewalk', true],
    ['street_parts', 'sidewalk', true],
    ['intersections', 'carriageway', false],
    ['street_parts', 'cycle_track', false],
  ]
  for (const [source, kind, dotted] of cases) {
    const scene = buildScene(
      (layer) =>
        layer === source
          ? [
              {
                properties: { kind, structure: 'bridge', height: 5 },
                geometry: {
                  type: 'Polygon',
                  coordinates: [
                    [
                      [0, 0],
                      [3, 0],
                      [3, 2],
                      [0, 2],
                      [0, 0],
                    ],
                  ],
                },
              },
            ]
          : [],
      frame,
      false,
    )
    const dots = scene.batches.filter((b) => b.dotted)
    expect(dots.length, `${source} ${kind}`).toBe(dotted ? 1 : 0)
    expect(dots.every((b) => !b.shadow)).toBe(true)
  }
})
