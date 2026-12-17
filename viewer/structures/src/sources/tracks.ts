import type { Features } from './features'
import type { Point, Frame } from '../core/types'

export type Piece = { kind: string; path: Point[]; bridge: boolean; tunnel: boolean }

// Every kind the basemap draws as a track line. In 3D they are all drawn here,
// on the ground as on structures, so a line looks the same along its length.
const KINDS = ['rail', 'light_rail', 'tram', 'narrow_gauge', 'subway', 'funicular', 'monorail']
// Shortbread `streets` lines, in metres around the frame. Tiles repeat a line
// in their buffers, so every rule below must give the same result for both copies.
export function pieces(features: Features, frame: Frame): Piece[] {
  const out: Piece[] = []
  for (const f of features('streets')) {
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
