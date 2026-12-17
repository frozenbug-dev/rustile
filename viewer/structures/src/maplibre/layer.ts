import type { Map as MapLibreMap, CustomLayerInterface } from 'maplibre-gl'
import { createRenderer } from '../rendering/webgl'
import { buildScene, type Scene } from '../scene'
import { MercatorFrame } from './frame'
import { flatLayers } from './visibility'

function describe({ nearestPortal, decks, piers }: Scene) {
  if (nearestPortal) return 'Portal study · illustrative depth'
  if (!decks) return '2D fallback'
  return piers ? 'Deck study · estimated piers' : 'Deck study · illustrative height'
}
export function attach(
  map: MapLibreMap,
  prefix: string,
  hasPortals: boolean,
  report: (text: string) => void,
) {
  let enabled = true,
    stale = false
  let renderer: ReturnType<typeof createRenderer>
  let scene: Scene | undefined
  const visibility = flatLayers(map, prefix, hasPortals)
  const canShow = () => enabled && map.getZoom() >= 16.5 && map.getPitch() > 4

  const refresh = () => {
    if (!canShow()) {
      scene = undefined
      stale = false
      visibility(false)
      report(enabled ? 'Flat detail · zoom in or tilt' : '2D streets')
      return
    }
    // Tiles still loading: the idle handler rebuilds once they have all arrived.
    if (!map.isSourceLoaded('streets')) {
      stale = true
      return
    }
    stale = false

    const { lng, lat } = map.getCenter()
    scene = buildScene(
      (sourceLayer) => map.querySourceFeatures('streets', { sourceLayer }),
      new MercatorFrame(lng, lat),
      hasPortals,
    )
    visibility(true, scene.decks > 0)
    report(describe(scene))
    map.triggerRepaint()
  }
  let timer = 0
  const schedule = () => {
    clearTimeout(timer)
    timer = window.setTimeout(refresh, 70)
  }
  // Tile loads after a jump carry a tile but no content type; they only mark the
  // mesh stale, so a burst of tiles leads to one rebuild when the map is idle.
  const data = (e: { sourceId?: string; sourceDataType?: string; tile?: unknown }) => {
    if (e.sourceId !== 'streets') return
    if (e.tile) stale = true
    if (e.sourceDataType === 'content') schedule()
  }
  const idle = () => {
    if (stale) schedule()
  }
  const id = 'structure-mesh'
  const layer: CustomLayerInterface = {
    id,
    type: 'custom',
    renderingMode: '3d',
    onAdd(_, gl) {
      renderer = createRenderer(gl)
    },
    render(_, args) {
      if (enabled && scene?.batches.length)
        renderer.draw(scene.batches, args.defaultProjectionData.mainMatrix)
    },
    onRemove() {
      renderer.dispose()
    },
  }
  const labels = prefix ? 'slot-below-symbols' : 'label-street-names'
  map.addLayer(layer, map.getLayer(labels) ? labels : undefined)
  map.on('moveend', schedule)
  map.on('webglcontextrestored', schedule)
  map.on('sourcedata', data)
  map.on('idle', idle)
  schedule()
  return {
    setEnabled(value: boolean) {
      enabled = value
      refresh()
    },
    dispose() {
      clearTimeout(timer)
      map.off('moveend', schedule)
      map.off('webglcontextrestored', schedule)
      map.off('sourcedata', data)
      map.off('idle', idle)
      visibility(false)
      if (map.getLayer(id)) map.removeLayer(id)
    },
  }
}
