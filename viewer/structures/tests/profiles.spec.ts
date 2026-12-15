import { expect, test } from '@playwright/test'
import { profiles } from '../src/renderer/deck'
import type { Frame, Point } from '../src/renderer/mesh'
import type { Map as StreetMap } from 'maplibre-gl'

test('adjacent ramps and walking spans keep their own grades across tile buffers', () => {
  const point = (profile: string, station: number, height: number, path = false) => ({
    properties: {
      profile,
      station,
      height,
      path,
      layer: 1,
      width: 5,
      bearing: 90,
      depth: path ? 0.45 : 1.2,
    },
    geometry: { type: 'Point', coordinates: [station * 5, path ? 1 : 0] },
  })
  const features = [
    point('up', 1, 5),
    point('up', 0, 4),
    point('up', 1, 5),
    point('down', 0, 3),
    point('down', 1, 2),
    point('stairs', 0, 0, true),
    point('stairs', 1, 2, true),
  ]
  const map = { querySourceFeatures: () => features } as unknown as StreetMap
  const result = profiles(map, { point: (p: Point) => p } as Frame)
  expect(result.spanAt('up', [2.5, 1])?.height).toBe(4.5)
  expect(result.spanAt('down', [2.5, 1])?.height).toBe(2.5)
  expect(result.spanAt('stairs', [2.5, 1])?.height).toBe(1)
  expect(result.spanAt('up', [-1, 0])?.height).toBe(4)
  expect(result.spanAt('up', [6, 0])?.height).toBe(5)
  expect(result.samples).toHaveLength(4)
})
