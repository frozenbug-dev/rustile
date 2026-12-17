import type { Frame } from './core/types'
import { Mesh, stride } from './geometry/mesh'
import { snapshot, type Features } from './sources/features'
import { profiles } from './sources/profiles'
import { pieces } from './sources/tracks'
import { bridges } from './structures/bridges'
import { supports } from './structures/piers'
import { portals } from './structures/tunnels'
import { tracks, railPortals, surface } from './structures/rails'

type Clip = { cuts: Float32Array; half: number }
export type Batch = {
  mesh: Mesh
  start: number
  count: number
  portal?: Clip
  shadow: boolean
  dotted: boolean
}
export function buildScene(read: Features, frame: Frame, hasPortals: boolean) {
  const features = snapshot(read)
  const mesh = new Mesh(frame),
    paths = new Mesh(frame),
    shade = new Mesh(frame)
  const profile = profiles(features, frame)
  const lines = pieces(features, frame)
  const rails = tracks(lines, mesh, shade, profile)
  const piers = supports(features, mesh, shade, [...profile.samples, ...rails.samples])
  const decks = rails.decks + bridges(features, mesh, shade, paths, profile)
  const deckDistance = Math.min(profile.distance, rails.distance)
  const roads = hasPortals ? portals(features, frame) : []
  const openings = [...roads, ...railPortals(lines, frame, roads)]
  const groundTracks = surface(lines, mesh, openings)
  const batches: Batch[] = []
  let start = 0
  const add = (m: Mesh, portal?: Clip, shadow = false, dotted = false) => {
    if (!m.data.length) return
    const count = m.data.length / stride
    batches.push({ mesh: m, start, count, portal, shadow, dotted })
    start += count
  }

  for (const opening of openings) {
    add(opening.mesh, opening)
    add(opening.paths, opening, false, true)
  }
  add(shade, undefined, true)
  add(mesh)
  // After the main mesh: a pedestrian top at grade ties with the dark underside
  // drawn beneath it, and the later draw wins.
  add(paths, undefined, false, true)
  return {
    batches,
    decks,
    piers,
    groundTracks,
    nearestPortal: openings.some((o) => o.distance < deckDistance) || (!decks && openings.length > 0),
  }
}
export type Scene = ReturnType<typeof buildScene>
