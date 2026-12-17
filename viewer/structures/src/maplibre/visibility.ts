import type { Map as MapLibreMap, ExpressionSpecification } from 'maplibre-gl'

export function flatLayers(map: MapLibreMap, prefix: string, hasPortals: boolean) {
  const layers = map.getStyle().layers
  function group(matches: (id: string) => boolean) {
    const originals = layers
      .filter((l) => matches(l.id))
      .map(({ id }) => ({ id, visibility: map.getLayoutProperty(id, 'visibility') }))
    let hidden = false
    return (hide: boolean) => {
      if (hidden === hide) return
      hidden = hide
      for (const { id, visibility } of originals)
        if (map.getLayer(id)) map.setLayoutProperty(id, 'visibility', hide ? 'none' : visibility)
    }
  }
  const bridges = group((id) => id.startsWith(prefix + 'bridge-') || id.startsWith('bridge-transport-'))
  const rails = group(
    (id) =>
      id.startsWith('tunnel-transport-') ||
      /^transport-(rail|rail-service|minorrail|subway)(:outline)?$/.test(id),
  )
  const tunnelLayers = layers
    .filter((l) => l.id.startsWith(prefix + 'tunnel-'))
    .map(({ id }) => ({ id, filter: map.getFilter(id) ?? null }))
  let hidden = false
  const tunnels = (on: boolean) => {
    if (!hasPortals || hidden === on) return
    hidden = on
    for (const { id, filter } of tunnelLayers) {
      if (!map.getLayer(id)) continue
      // Surface passages through buildings stay visible underneath their roofs.
      map.setFilter(
        id,
        on
          ? [
              'all',
              (filter ?? true) as ExpressionSpecification,
              ['==', ['get', 'structure_type'], 'building_passage'],
            ]
          : filter,
      )
    }
  }

  return (active: boolean, hasDecks = false) => {
    tunnels(active)
    rails(active)
    bridges(active && hasDecks)
  }
}
