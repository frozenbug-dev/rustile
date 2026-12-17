import type { Geometry, GeoJsonProperties } from 'geojson'

type Feature = { geometry: Geometry; properties: NonNullable<GeoJsonProperties> }
export type Features = (layer: string) => readonly Feature[]

// Each scene sees a single set of tiles. Release the cache after building its meshes.
export function snapshot(read: Features): Features {
  const layers = new Map<string, readonly Feature[]>()
  return (layer) => {
    let features = layers.get(layer)
    if (!features) {
      features = read(layer)
      layers.set(layer, features)
    }
    return features
  }
}
