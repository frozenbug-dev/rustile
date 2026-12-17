import type { StyleSpecification } from 'maplibre-gl'

export async function loadStyle(server: string, source: string, styleName: string) {
  const get = async (path: string) => {
    const response = await fetch(server + path)
    if (!response.ok) throw Error(response.statusText)
    return response.json()
  }
  const [catalog, metadata, style] = (await Promise.all([
    get('/catalog'),
    get('/' + encodeURIComponent(source)),
    get('/style/' + styleName),
  ])) as [
    { tiles: Record<string, { content_type: string }> },
    { vector_layers?: { id: string }[] },
    StyleSpecification,
  ]

  const detail = metadata.vector_layers?.some((l) => l.id === 'street_surfaces')
  const mlt = catalog.tiles[source]?.content_type === 'application/vnd.maplibre-tile'
  style.sources.streets = {
    type: 'vector',
    url: server + '/' + encodeURIComponent(source),
    encoding: mlt ? 'mlt' : 'mvt',
    attribution: '© OpenStreetMap contributors',
  }
  if (detail) {
    style.layers = style.layers.filter(
      (l) => !/^(label-address-|symbol-transit-|poi-|label-street-)/.test(l.id),
    )
  } else {
    // The combined style fades centerlines out when detailed streets take over.
    style.layers = style.layers.filter((l) => !l.id.startsWith('detail-'))
    for (const layer of style.layers) {
      if (layer.type !== 'line' || layer.maxzoom !== 16.5) continue
      delete layer.maxzoom
      if (layer.paint) delete layer.paint['line-opacity']
    }
  }
  return {
    style,
    detail,
    hasPortals: metadata.vector_layers?.some((l) => l.id === 'tunnel_portals') ?? false,
  }
}
