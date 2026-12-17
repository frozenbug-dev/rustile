# Grade

An interactive MapLibre GL JS viewer for the optional Rustile street layers. Martin provides vector tiles, styles and sprites. The browser builds the 3D geometry in WebGL 2. Martin's static rendering endpoint still produces the original 2D map.

## Run locally

Use Node.js 22.12 or newer and npm. From the repository root, build the [Romania streets archive](../../README.md#rustile-build) as `data/out/streets.mbtiles`. Start Martin with the full image and the checked-in styles if it is not already running.

```sh
docker run --rm -p 127.0.0.1:3001:3000 -v "$PWD/data/out:/data:ro" -v "$PWD/viewer:/styles:ro" \
  ghcr.io/maplibre/martin:2.1.0-full --config /styles/martin.yaml
```

In another terminal, install the package and start the viewer.

```sh
npm ci --prefix viewer/structures
mise run structures
```

Open [Basarab](http://127.0.0.1:5184/?site=basarab) or [Victoria](http://127.0.0.1:5184/?site=victoria). Use the 2D and 3D buttons to compare views. Inspect switches to the flat map so picking reads the source features. Copy link preserves the site, camera, mode and style. The plain style needs only Martin. Colorful also uses VersaTiles fonts and icons.

The Romanian presets use Martin on port 3001. Frankfurt and Stockholm expect a second Martin instance serving the Europe archive as `streets` on port 3002. Override the endpoint and tile source with [server and source parameters](http://127.0.0.1:5184/?server=http://127.0.0.1:3000&source=streets). The endpoint must expose the same styles, sprites, catalog and TileJSON. Both MLT and MVT are supported.

## What the prototype draws

At zoom 16.5 and closer with a tilted camera, the custom layer triangulates bridge surfaces, undersides, parapets, shaded side bands and markings. Rebuild with `--streets` to include `bridge_profiles`. Rustile estimates deck height from connected road segments, using 5.5 m per level and a nominal approach grade of 15% (50% for stairs). Each span has its own ordered samples. The ends meet the shared junction elevation, which can require a steeper grade on a short trimmed span. Road deck thickness varies from 1.05 to 2.1 m with road width. The [Oradea footbridge](http://127.0.0.1:5184/?site=footbridge) shows a walking deck with a 0.45 m slab and open handrails. Walking paths use their own junctions and steps are shown as slopes. A sidewalk mapped as its own bridge beside a road bridge takes the road deck's heights, easing its own ramp at the ends to meet them, so it doesn't climb as a footbridge beside the road ([Podul Mihai Viteazul, Timișoara](http://127.0.0.1:5184/?site=river&style=colorful-streets&mode=3d#19.68/45.7486358/21.2256108/-26/57)). Parts of a bridge outline away from every deck, such as balconies, take the nearest deck's height. Without profiles the viewer estimates ramps from shared ground edges and omits piers.

The viewer places concrete piers at available samples roughly 27 m apart, skipping low spans and checking footings against lower roads, paths, buildings and rail lines. The piers and elevations are illustrative. Missing map features, tile boundaries and closely spaced ramps can produce gaps or misplaced supports. Never use these dimensions for clearance or routing decisions.

The [Victoria](http://127.0.0.1:5184/?site=victoria), [Unirii](http://127.0.0.1:5184/?site=unirii) and [Oradea](http://127.0.0.1:5184/?site=oradea) presets use the same `tunnel_portals` samples. Rustile follows the surface road or path up to 60 m from each unambiguous tunnel connection. It estimates a depth of up to 5.4 m for roads and 3 m for paths. Grade clips the below-ground mesh to the curved opening, draws retaining walls, sidewalks, lane markings and lights, and shows the first 9 m inside the entrance. The rest of the tunnel stays hidden in 3D. Switching to 2D restores the dashed outlines.

Tram and rail lines come from the Shortbread `streets` layer (`rail`, `light_rail`, `tram`, `narrow_gauge`, `subway`, `funicular`, `monorail`). A track tagged as a bridge that lies on a road deck is laid on that deck as grooved rails, as on the [Oradea river crossing](http://127.0.0.1:5184/?site=footbridge#19.4/47.06425/21.9219/115/64). Any other rail bridge gets its own deck with parapets and piers, as on the [Oradea rail bridge](http://127.0.0.1:5184/?site=rail). It rises over 32 m from where it meets a surface track to 6 m for trams or 7 m for rail, and takes the height of a road deck within 6 m of it, as beside [Basarab](http://127.0.0.1:5184/?site=basarab). Where a tram or rail tunnel meets a surface track, the viewer follows that track outwards and cuts an open ramp for it, 5.6 m deep at 7% for trams and 7 m deep at 3.5% for rail, steepened when less track is mapped, as at the [tram underpass](http://127.0.0.1:5184/?site=tram). Trams that share a road tunnel, as the busway at [Victoria](http://127.0.0.1:5184/?site=victoria), run down the road's ramp instead. Tunnels covering station tracks, such as at Gara de Nord, get no ramp when too little surface track continues them. In 3D the viewer draws grooved tram rails and railway tracks with sleepers directly over the existing surface. Dedicated bridges and tunnels retain their structural decks and floors. Tunnel lines are hidden like road tunnels, so tracks show only where they enter the ground. 2D restores the basemap lines.

The ramps are illustrative. Building passages keep their surface geometry. Branching entrances, approaches shorter than 4 m and incomplete sample groups are skipped. Older archives without `tunnel_portals` keep the flat tunnel style. Rebuild with `--streets` to enable the entrances.

## Reuse the layer

Import `attach` from `src/index.ts` in a Vite app. Call it once the MapLibre style has loaded with a vector source named `streets`. Pass an empty prefix for the streets style or `detail-` for the combined style. Set `hasPortals` from the archive’s `tunnel_portals` layer metadata.

```ts
import { attach } from './src/index'

const structures = attach(map, 'detail-', hasPortals, (text) => {
  statusElement.textContent = text
})
structures.setEnabled(true)
```

Call `structures.dispose()` before replacing the style or removing the map. This restores the original visibility and filters, removes event listeners and releases GPU resources.

## Renderer layout

- `app/style.ts` loads Martin metadata and prepares the demo style. The controls and URL state live in `main.ts`.
- `maplibre/` converts coordinates to local metres, manages flat layers and schedules scene rebuilds when tiles settle.
- `scene.ts` reads each requested source layer once per rebuild through `sources/`. All rail builders share the same projected tracks. It batches clipped openings first, then shadows and solid geometry.
- `structures/` builds decks, piers, railways and tunnels from local geometry. Shared mesh operations live in `geometry/` and surface colors live in `materials.ts`. These modules can run in tests without a map or GPU.
- `rendering/webgl.ts` compiles the GLSL files in `rendering/shaders/`, binds the vertex layout and uniforms, and uploads a new buffer when the scene changes.

## Verify

```sh
cd viewer/structures
npm run build
npx playwright install chromium
npm test
```

The smoke test opens a production build against the local Romania archive. Set `MARTIN_URL` to test another server with the same coverage, and `CHROMIUM_PATH` to use an installed Chromium binary. The test captures the Bucharest and Oradea study sites in `test-results/` and checks switching modes, inspecting features and restoring a shared view at mobile width.
