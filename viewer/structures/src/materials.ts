export const material = {
  asphalt: 0x838f93,
  sidewalk: 0xcbdadf,
  paint: 0xfffdf1,
  // Stair tread edges, as in the 2D styles.
  tread: 0x8a9ca3,
  shadow: 0x102630,
  underside: 0x344953,
  parapet: 0x899da4,
  railDeck: 0x8b8d88,
  steel: 0xc9d0d3,
  groove: 0x2b363c,
  sleeper: 0x6b5e52,
} as const
// Pedestrian surface kinds, drawn with the dot pattern like the 2D styles.
export const WALKING = ['sidewalk', 'footway', 'path', 'pedestrian', 'steps']
export const colors: Record<string, number> = {
  sidewalk: material.sidewalk,
  cycle_track: 0x86d2c0,
  cycle_lane: 0x86d2c0,
  bus: 0xe19d91,
  parking: 0x819298,
  shoulder: 0x92a4a6,
}

export function surfaceColor(layer: string, kind: string, surface: string) {
  if (layer === 'pedestrian_areas')
    return ['unpaved', 'dirt', 'earth', 'ground', 'sand', 'gravel', 'fine_gravel', 'compacted'].includes(
      surface,
    )
      ? 0xcbbd9f
      : material.sidewalk
  return colors[kind] ?? material.asphalt
}
