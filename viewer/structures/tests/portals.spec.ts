import { expect, test } from '@playwright/test'
import { portals } from '../src/renderer/portal'
import type { Frame, Point } from '../src/renderer/mesh'
import type { Map as StreetMap } from 'maplibre-gl'

test('curved tunnel approaches require all stations and ignore tile duplicates', () => {
  const sample = (station: number) => ({
    properties: {
      portal: '123',
      station,
      count: 3,
      depth: 1,
      run: 6,
      strips: 'driving,3,dash|driving,3,|sidewalk,1.5,',
    },
    geometry: { type: 'Point', coordinates: [station * 3, station === 2 ? 1 : 0] },
  })
  const features = [sample(2), sample(0), sample(2)]
  const map = { querySourceFeatures: () => features } as unknown as StreetMap
  const frame = { point: (p: Point) => p } as Frame
  expect(portals(map, frame)).toHaveLength(0)
  features.push(sample(1))
  const result = portals(map, frame)
  expect(result).toHaveLength(1)
  expect(result[0].half).toBe(3.75)
  expect(result[0].cuts).toHaveLength(12)
  expect(result[0].mesh.data.every(Number.isFinite)).toBe(true)
  expect(Math.min(...result[0].mesh.data.filter((_, i) => i % 7 === 2))).toBe(-1)
})
