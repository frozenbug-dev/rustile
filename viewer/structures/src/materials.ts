export const material = {
  asphalt: 0x475d66,
  sidewalk: 0xa6b6bc,
  paint: 0xfffdf1,
  shadow: 0x102630,
  underside: 0x344953,
  parapet: 0x899da4,
  ballast: 0x8b8d88,
  tramBed: 0x66757a,
  steel: 0xc9d0d3,
  groove: 0x2b363c,
  sleeper: 0x6b5e52,
} as const
export const colors: Record<string, number> = {
  sidewalk: material.sidewalk,
  cycle_track: 0x49ae9b,
  cycle_lane: 0x49ae9b,
  bus: 0xb56155,
  parking: 0x819298,
  shoulder: 0x92a4a6,
}

export function surfaceColor(layer: string, kind: string, surface: string) {
  if (layer === 'bridge_areas') return 0xa2adae
  if (layer === 'pedestrian_areas')
    return ['unpaved', 'dirt', 'earth', 'ground', 'sand', 'gravel', 'fine_gravel', 'compacted'].includes(
      surface,
    )
      ? 0xcbbd9f
      : material.sidewalk
  return (
    colors[kind] ??
    (['sett', 'paving_stones', 'cobblestone'].includes(surface) ? 0x5d6e75 : material.asphalt)
  )
}
