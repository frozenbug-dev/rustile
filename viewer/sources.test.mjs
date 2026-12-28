import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { classify, configureStyle, selection } from './sources.js';

const streetStyle = JSON.parse(readFileSync(new URL('./streets.json', import.meta.url)));
const base = ['streets', 'street_labels', 'pois'];
const indoor = ['indoor_areas', 'indoor_buildings'];
const streets = ['street_surfaces'];
function archive(id, names, content_type = 'application/vnd.maplibre-tile') {
  return classify(id, { content_type }, { vector_layers: names.map(id => ({ id })) });
}

function style(archives, query) {
  const sources = selection(archives, new URLSearchParams(query));
  const layers = [...base, ...indoor].map(name => ({
    id: name.replaceAll('_', '-'), source: 'sb', 'source-layer': name,
  }));
  return configureStyle({ sources: {}, layers }, sources, streetStyle, 'http://localhost:3000');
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
