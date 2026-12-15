import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url'
import {
  setWorkerUrl,
  Map as StreetMap,
  NavigationControl,
  Popup,
  type StyleSpecification,
} from 'maplibre-gl'
import 'maplibre-gl/dist/maplibre-gl.css'
import './style.css'
import { sites } from './sites'
import { attach } from './renderer'

setWorkerUrl(workerUrl)
const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T
const params = new URLSearchParams(location.search)
const selector = el<HTMLSelectElement>('sites'),
  theme = el<HTMLSelectElement>('theme')
const pitch = el<HTMLInputElement>('pitch'),
  bearing = el<HTMLInputElement>('bearing')
const status = (text: string) => {
  el('status').textContent = text
}
for (const s of sites) selector.add(new Option(s.name, s.id))
selector.value = sites.find((s) => s.id === params.get('site'))?.id ?? sites[0].id
if (params.get('style') === 'streets') theme.value = 'streets'
let map: StreetMap | undefined,
  renderer: ReturnType<typeof attach> | undefined,
  enabled = params.get('mode') !== '2d',
  inspecting = false
let request = 0
const site = () => sites[selector.selectedIndex]
const camera = () => ({
  center: site().center,
  zoom: site().zoom,
  pitch: enabled ? (site().pitch ?? 58) : 0,
  bearing: site().bearing,
})
function sync() {
  if (!map) return
  pitch.value = String(map.getPitch())
  bearing.value = String(map.getBearing())
  el('tilt').textContent = pitch.value + '°'
  el('angle').textContent = bearing.value + '°'
  el('zoom').textContent = 'z' + map.getZoom().toFixed(1)
  el('flat').setAttribute('aria-pressed', String(!enabled))
  el('raised').setAttribute('aria-pressed', String(enabled))
}
function save() {
  params.set('site', site().id)
  params.set('style', theme.value)
  params.set('mode', enabled ? '3d' : '2d')
  history.replaceState(null, '', '?' + params + location.hash)
}
function inspect() {
  if (!map) return
  map.getCanvas().style.cursor = inspecting ? 'crosshair' : ''
  el('inspect').setAttribute('aria-pressed', String(inspecting))
}
async function load(reset = false) {
  const token = ++request
  const s = site()
  const server = (
    params.get('server') ?? (s.europe ? 'http://127.0.0.1:3002' : 'http://127.0.0.1:3001')
  ).replace(/\/$/, '')
  const source = params.get('source') ?? 'streets'
  const styleName = theme.value
  el('place').textContent = s.place
  el('error').hidden = true
  status('Loading streets…')
  try {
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
    if (token !== request) return
    const detail = metadata.vector_layers?.some((l) => l.id === 'street_surfaces')
    if (!detail && styleName === 'streets') {
      theme.value = 'colorful-streets'
      return load(reset)
    }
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
    const prev =
      map && !reset
        ? {
            center: map.getCenter(),
            zoom: map.getZoom(),
            pitch: map.getPitch(),
            bearing: map.getBearing(),
          }
        : camera()
    renderer?.dispose()
    renderer = undefined
    map?.remove()
    if (reset) history.replaceState(null, '', location.pathname + location.search)
    save()
    const current = (map = new StreetMap({
      container: 'map',
      style,
      hash: true,
      ...prev,
      maxPitch: 75,
      maxZoom: 21,
      canvasContextAttributes: { antialias: true },
    }))
    // The dev server exposes the map for console and browser-test probes.
    if (import.meta.env.DEV) Object.assign(window, { map: current })
    current.addControl(new NavigationControl({ visualizePitch: true }), 'top-right')
    current.on('move', sync)
    current.on('load', () => {
      if (current !== map) return
      if (!detail) {
        status('Standard tiles · missing --streets')
        return
      }
      renderer = attach(
        current,
        styleName === 'streets' ? '' : 'detail-',
        metadata.vector_layers?.some((l) => l.id === 'tunnel_portals') ?? false,
        status,
      )
      renderer.setEnabled(enabled)
    })
    current.on('click', (e) => {
      if (!inspecting) return
      const f = current.queryRenderedFeatures(e.point).find((f) => f.source === 'streets')
      const lines = f
        ? [
            f.sourceLayer,
            ...['kind', 'structure', 'structure_type', 'layer', 'surface']
              .filter((k) => f.properties[k] != null)
              .map((k) => k + ' · ' + f.properties[k]),
          ]
        : ['No visible feature']
      new Popup().setLngLat(e.lngLat).setText(lines.join('\n')).addTo(current)
    })
    sync()
    inspect()
  } catch (err) {
    if (token !== request) return
    status('Source unavailable')
    el('error').hidden = false
    el('error').textContent =
      'Cannot load ' +
      source +
      ' from ' +
      server +
      '. Check Martin and the street styles. ' +
      String(err)
  }
}
selector.onchange = () => load(true)
for (const [id, delta] of [
  ['prev', -1],
  ['next', 1],
] as const)
  el(id).onclick = () => {
    selector.selectedIndex = (selector.selectedIndex + delta + sites.length) % sites.length
    void load(true)
  }
theme.onchange = () => load()
el('reset').onclick = () => map?.easeTo(camera())
pitch.oninput = () => map?.setPitch(+pitch.value)
bearing.oninput = () => map?.setBearing(+bearing.value)
for (const mode of ['flat', 'raised'])
  el(mode).onclick = () => {
    enabled = mode === 'raised'
    if (enabled) {
      inspecting = false
      inspect()
    }
    renderer?.setEnabled(enabled)
    map?.easeTo({ pitch: camera().pitch, duration: 450 })
    sync()
    save()
  }
el('inspect').onclick = () => {
  inspecting = !inspecting
  if (inspecting && enabled) el('flat').click()
  inspect()
}
el('share').onclick = async () => {
  save()
  try {
    await navigator.clipboard.writeText(location.href)
    el('share').textContent = 'Copied'
    setTimeout(() => {
      el('share').textContent = 'Copy link'
    }, 1700)
  } catch {
    prompt('Map link', location.href)
  }
}
el('collapse').onclick = () => {
  const panel = document.querySelector('section')!
  panel.hidden = !panel.hidden
  el('collapse').textContent = panel.hidden ? '+' : '−'
  el('collapse').setAttribute('aria-expanded', String(!panel.hidden))
}
if (matchMedia('(max-width:680px)').matches) el('collapse').click()
void load()
