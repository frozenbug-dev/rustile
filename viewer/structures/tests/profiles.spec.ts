import { expect, test } from '@playwright/test'
import { profiles } from '../src/sources/profiles'
import { frame } from './frame'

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
    geometry: { type: 'Point' as const, coordinates: [station * 5, path ? 1 : 0] },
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
  const read = () => features
  const result = profiles(read, frame)
  expect(result.spanAt('up', [2.5, 1])?.height).toBe(4.5)
  expect(result.spanAt('down', [2.5, 1])?.height).toBe(2.5)
  expect(result.spanAt('stairs', [2.5, 1])?.height).toBe(1)
  expect(result.spanAt('up', [-1, 0])?.height).toBe(4)
  expect(result.spanAt('up', [6, 0])?.height).toBe(5)
  expect(result.samples).toHaveLength(4)
})

test('sidewalk bridges beside a road deck share its heights, footbridges keep their own', () => {
  const road = (station: number, height: number) => ({
    properties: { profile: 'road', station, height, layer: 1, width: 12, bearing: 90, depth: 1.2 },
    geometry: { type: 'Point' as const, coordinates: [station * 5, 0] },
  })
  const walk = (profile: string, station: number, height: number, sidewalk: boolean) => ({
    properties: {
      profile,
      station,
      height,
      path: true,
      sidewalk,
      layer: 1,
      width: 2,
      bearing: 90,
      depth: 0.45,
    },
    geometry: { type: 'Point' as const, coordinates: [station * 5, 7.5] },
  })
  const features = [
    ...[0, 0.7, 0.7, 0.7, 0].map((h, i) => road(i, h)),
    ...[0, 1.5, 3, 1.5, 0].map((h, i) => walk('sidewalk', i, h, true)),
    ...[0, 1.5, 3, 1.5, 0].map((h, i) => walk('footbridge', i, h, false)),
  ]
  const result = profiles(() => features, frame)
  expect(result.spanAt('sidewalk', [10, 7.5])?.height).toBeCloseTo(0.7)
  expect(result.spanAt('footbridge', [10, 7.5])?.height).toBe(3)
})
