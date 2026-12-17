import type { Position } from 'geojson'

// Local metres, east and north from the scene origin. Heights increase upwards.
export type Point = [number, number]
export type Vertex = [number, number, number]
export type Height = (p: Point) => number
export interface Frame {
  origin: { x: number; y: number }
  unit: number
  point: (position: Position) => Point
}

// Maximum number of sampled cross sections in a tunnel opening.
export const MAX_SECTIONS = 21
