import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { classify, configureStyle, selection } from './sources.js';

const streetStyle = JSON.parse(readFileSync(new URL('./streets.json', import.meta.url)));
const base = ['buildings', 'streets', 'street_labels', 'pois'];
const indoor = ['indoor_areas', 'indoor_buildings'];
const streets = ['street_surfaces'];
function archive(id, names, content_type = 'application/vnd.maplibre-tile') {
  return classify(id, { content_type }, { vector_layers: names.map(id => ({ id })) });
}

function style(archives, query, show3d = false) {
  const sources = selection(archives, new URLSearchParams(query));
  const layers = [...base, ...indoor].map(name => ({
    id: name.replaceAll('_', '-'), source: 'sb', 'source-layer': name,
    type: name === 'street_labels' ? 'symbol' : name === 'pois' ? 'circle' : 'fill',
  }));
  return configureStyle({ sources: {}, layers }, sources, streetStyle, 'http://localhost:3000', show3d);
}

const split = [
  archive('region-streets-only', streets, 'application/x-protobuf'),
  archive('region-indoor-only', indoor),
  archive('region', base),
  archive('other', base),
];

test('matching standalone archives draw detail while the basemap keeps road names', () => {
  const { sources, layers } = style(split, 'source=region');
  assert.equal(sources.sb.encoding, 'mlt');
  assert.equal(sources.streets.encoding, 'mvt');
  assert.equal(sources.indoor.url, 'http://localhost:3000/region-indoor-only');
  assert.equal(layers.find(l => l.id === 'streets').maxzoom, 16);
  assert.deepEqual(layers.filter(l => l['source-layer'] === 'street_labels').map(l => l.source), ['sb']);
  assert.ok(layers.some(l => l.source === 'streets' && l['source-layer'] === 'lane_markings'));
  assert.ok(layers.some(l => l.source === 'indoor' && l.id === 'indoor-buildings'));
});

test('disabled and unmatched overlays leave the basemap usable at every zoom', () => {
  for (const query of ['source=region&streets=&indoor=', 'source=other']) {
    const { sources, layers } = style(split, query);
    assert.deepEqual(Object.keys(sources), ['sb']);
    assert.equal(layers.find(l => l.id === 'streets').maxzoom, undefined);
    assert.ok(!layers.some(l => l.id.startsWith('indoor-')));
  }
  const override = style(split, 'source=other&indoor=region-indoor-only');
  assert.deepEqual(Object.keys(override.sources), ['sb', 'indoor']);
});

test('combined archives reuse the basemap source and filter duplicate POIs', () => {
  const { sources, layers } = style([archive('all', [...base, ...indoor, ...streets])], '');
  assert.deepEqual(Object.keys(sources), ['sb']);
  assert.ok(layers.some(l => l.id.startsWith('detail-')));
  assert.ok(layers.every(l => l.source === 'sb'));
  assert.deepEqual(layers.find(l => l.id === 'pois').filter, ['!', ['has', 'level']]);
});

test('construction stays dashed on the basemap above the lane transition', () => {
  for (const query of ['source=region', 'source=region&streets=']) {
    const { layers } = style(split, query);
    const works = layers.find(l => l.id === 'construction');
    assert.equal(works.source, 'sb');
    assert.equal(works.maxzoom, undefined);
    assert.ok(works.paint['line-dasharray']);
    assert.deepEqual(works.filter, ['==', ['get', 'kind'], 'construction']);
    assert.deepEqual(layers.find(l => l.id === 'streets').filter, ['!=', ['get', 'kind'], 'construction']);
  }
});

test('3D uses basemap measurements and hides indoor layers only while enabled', () => {
  for (const fields of [{ height: 'Number' }, { levels: 'Number' }]) {
    const city = classify('city', {}, {
      vector_layers: [...base, ...indoor].map(id => ({ id, fields: id === 'buildings' ? fields : {} })),
    });
    for (const enabled of [false, true]) {
      const { layers } = style([city], '', enabled);
      const extrusion = layers.find(l => l.id === 'buildings-3d');
      assert.equal(extrusion.type, 'fill-extrusion');
      assert.equal(extrusion.source, 'sb');
      assert.equal(extrusion.layout.visibility, enabled ? 'visible' : 'none');
      assert.equal(layers.find(l => l.id === 'indoor-areas').layout?.visibility === 'none', enabled);
      assert.equal(!!layers.find(l => l.id === 'pois').filter, !enabled);
      assert.equal(layers.find(l => l.id === 'buildings').layout?.visibility === 'none', enabled);
      assert.ok(extrusion.layout['fill-extrusion-rounded-corner-distance'] > 0);
      assert.ok(extrusion.paint['fill-extrusion-ambient-occlusion-wall-intensity'] > 0);
      assert.ok(extrusion.paint['fill-extrusion-ambient-occlusion-wall-radius'] > 0);
    }
  }
});

test('footprints without measurements get one storey above their base', () => {
  const { layers } = style(split, 'source=region', true);
  const extrusion = layers.find(l => l.id === 'buildings-3d');
  assert.equal(extrusion.layout.visibility, 'visible');
  assert.equal(extrusion.filter, undefined);
  const height = extrusion.paint['fill-extrusion-height'];
  assert.deepEqual(height[1], ['get', 'height']);
  const top = height[2][1];
  assert.deepEqual(top.slice(0, 3), ['case', ['has', 'levels'], ['*', 3, ['get', 'levels']]]);
  assert.deepEqual(top[3], ['+', extrusion.paint['fill-extrusion-base'][1], 3]);
});

test('maps without a buildings layer keep indoor overlays usable on 3D links', () => {
  const { layers } = style([archive('region', ['streets', ...indoor])], '', true);
  assert.ok(!layers.some(l => l.id === 'buildings-3d'));
  assert.notEqual(layers.find(l => l.id === 'indoor-areas').layout?.visibility, 'none');
});

test('3D buildings cover streets and markings but leave names visible', () => {
  for (const combined of [false, true]) {
    const city = classify('city', {}, {
      vector_layers: [...base, ...(combined ? streets : [])].map(id => ({
        id, fields: id === 'buildings' ? { height: 'Number' } : {},
      })),
    });
    for (const enabled of [false, true]) {
      const { layers } = style([city, split[0]], 'source=city&streets=' +
        (combined ? 'city' : 'region-streets-only'), enabled);
      const ids = layers.map(l => l.id);
      const buildings = ids.indexOf('buildings-3d');
      assert.ok(ids.some(id => id.startsWith('detail-')));
      assert.ok(buildings > ids.lastIndexOf('construction'));
      assert.ok(ids.every((id, i) => !id.startsWith('detail-') || i < buildings));
      assert.ok(buildings < ids.indexOf('street-labels'));
    }
  }
});
