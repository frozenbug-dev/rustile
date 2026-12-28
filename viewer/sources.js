// TileJSON tells us what an archive can draw. Only use filenames to choose defaults.
export function classify(id, entry, metadata) {
  const layers = new Set(metadata.vector_layers?.map(layer => layer.id));
  return {
    id, metadata, layers,
    encoding: entry.content_type === 'application/vnd.maplibre-tile' ? 'mlt' : 'mvt',
    streets: layers.has('street_surfaces'),
    indoor: layers.has('indoor_areas'),
    base: !layers.size || layers.has('streets') || layers.has('buildings'),
  };
}

export function selection(archives, params) {
  const bases = archives.filter(a => a.base);
  const requested = archives.find(a => a.id === params.get('source'));
  const base = requested?.base ? requested
    : bases.find(a => ['streets', 'indoor'].some(kind =>
        requested?.id === a.id + '-' + kind + '-only' || requested?.id === a.id + '-' + kind))
      ?? bases[0];
  if (!base) throw Error('No basemap found. Add a Shortbread archive to data/out/.');
  const overlay = kind => {
    const choices = archives.filter(a => a[kind]);
    const named = id => choices.find(a => a.id === id);
    if (params.has(kind)) return named(params.get(kind));
    if (requested && !requested.base && requested[kind]) return requested;
    if (base[kind]) return base;
    const companion = named(base.id + '-' + kind + '-only') ?? named(base.id + '-' + kind);
    if (companion && !companion.base) return companion;
    // A generic name cannot identify the intended region when several maps are served.
    const generic = named(kind);
    return bases.length === 1 && generic && !generic.base ? generic : undefined;
  };
  return { base, streets: overlay('streets'), indoor: overlay('indoor') };
}

// A work site is a basemap line even when detailed lanes replace open roads.
function constructionLayers() {
  const line = {
    type: 'line', source: 'sb', 'source-layer': 'streets', minzoom: 9,
    filter: ['==', ['get', 'kind'], 'construction'],
    layout: { 'line-join': 'round' },
  };
  const width = extra => ['interpolate', ['linear'], ['zoom'],
    9, 1.5 + extra, 13, 2.5 + extra, 16, 5 + extra, 20, 10 + extra];
  return [
    { ...line, id: 'construction-casing',
      paint: { 'line-color': '#fff3d6', 'line-width': width(2) } },
    { ...line, id: 'construction',
      paint: { 'line-color': '#d75a0b', 'line-width': width(0), 'line-dasharray': [2, 1.5] } },
  ];
}

export function configureStyle(style, selected, streetStyle, server) {
  const { base, streets, indoor } = selected;
  const add = (name, archive) => {
    style.sources[name] = {
      type: 'vector', url: server + '/' + encodeURIComponent(archive.id), encoding: archive.encoding,
    };
  };
  add('sb', base);
  if (indoor && indoor !== base) add('indoor', indoor);
  if (streets && streets !== base) add('streets', streets);
  if (streets) style.sprite = server + streetStyle.sprite;

  const layers = [];
  for (const layer of style.layers) {
    if (layer['source-layer']?.startsWith('indoor_')) {
      if (!indoor) continue;
      if (indoor !== base) layer.source = 'indoor';
      // Split basemaps lack pois.level. Cover their dots inside mapped interiors
      // once the floor-specific points appear, including shops on other floors.
      if (layer.id === 'indoor-buildings' && indoor !== base) {
        layer.paint = { 'fill-color': '#d9d0c9', 'fill-opacity': ['step', ['zoom'], 0, 16, 1] };
      }
    } else if (layer.source === 'sb' && base.layers.size && !base.layers.has(layer['source-layer'])) {
      continue;
    }
    if (layer.id === 'pois' && indoor === base) layer.filter = ['!', ['has', 'level']];
    if (['street-casing', 'streets'].includes(layer.id)) {
      const open = ['!=', ['get', 'kind'], 'construction'];
      layer.filter = layer.filter ? ['all', open, layer.filter] : open;
      if (streets) layer.maxzoom = 16;
    }
    layers.push(layer);
    if (streets && layer.id === 'streets') {
      // Keep railways and roads without lane geometry. Street names stay on the basemap.
      const keep = ['any', ['==', ['get', 'rail'], true],
        ['in', ['get', 'kind'], ['literal', ['track', 'runway', 'taxiway']]]];
      // A regional overlay can sit on a continent or planet basemap.
      if (streets !== base && streets.metadata.bounds) {
        const [w, s, e, n] = streets.metadata.bounds;
        keep.push(['!', ['within', { type: 'Polygon', coordinates: [
          [[w, s], [e, s], [e, n], [w, n], [w, s]],
        ] }]]);
      }
      layers.push({ ...layer, id: 'other-roads', minzoom: 16, maxzoom: 24, filter: ['all', layer.filter, keep] });
      for (const detail of streetStyle.layers) {
        if (!detail.source || detail['source-layer'] === 'street_labels') continue;
        layers.push({ ...detail, id: 'detail-' + detail.id,
          source: streets === base ? 'sb' : 'streets', minzoom: Math.max(16, detail.minzoom ?? 0) });
      }
    }
    if (layer.id === 'streets') layers.push(...constructionLayers());
  }
  style.layers = layers;
  return style;
}
