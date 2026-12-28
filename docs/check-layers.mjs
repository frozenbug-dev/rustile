import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { validateStyleMin } from '@maplibre/maplibre-gl-style-spec'

const read = path => readFileSync(path, 'utf8')
const types = { Str: 'string', Bool: 'boolean', I32: 'integer', I64: 'integer', F64: 'float' }
const schemas = new Map()

// Read the declarations directly so a docs check doesn't need a Rust build or a PBF.
const profile = read('../crates/rustile-shortbread/src/lib.rs').replace(/\/\/.*$/gm, '')
for (const [, name, columns] of profile.matchAll(/layer!\(\w+,\s*\d+,\s*"(\w+)",\s*\[([^\]]*)\]/g)) {
  const fields = [...columns.matchAll(/"([^"]+)":\s*(\w+)/g)].map(([, key, ty]) => [key, types[ty]])
  schemas.set(name, { fields, source: name.startsWith('indoor_') ? 'indoor' : 'base' })
}

const streets = read('../crates/rustile-cli/src/streets.rs')
const names = streets.split('fn layers()')[1].split('.map(')[0]
const columns = {}
for (const [, name, body] of streets.matchAll(/const (\w+): &\[ColumnDef\] = &\[([^\]]*)\]/g)) {
  columns[name] = [...body.matchAll(/ColumnDef::new\("(.+?)", ColumnType::(\w+)\)/g)]
    .map(([, key, ty]) => [key, types[ty]])
}
const common = columns.COLUMNS.slice(0, Number(streets.match(/&COLUMNS\[\.\.(\d+)\]/)[1]))
const special = { lane_arrows: columns.COLUMNS, bridge_profiles: columns.PROFILE, tunnel_portals: columns.PORTAL }
for (const [, name] of names.matchAll(/"(\w+)"/g)) {
  schemas.set(name, { fields: special[name] ?? common, source: 'streets' })
}

const dir = 'content/layers'
const index = read(dir + '/index.mdx')
const seen = new Set()
const layers = []
for (const file of readdirSync(dir).filter(f => f.endsWith('.mdx') && f !== 'index.mdx')) {
  const route = '/layers/' + file.slice(0, -4)
  for (const section of read(dir + '/' + file).split(/^## /m).slice(1)) {
    const name = section.split('\n')[0]
    assert.ok(!seen.has(name) && schemas.has(name), name)
    seen.add(name)
    assert.ok(index.includes('(' + route + '#' + name + ')'), 'Missing directory link for ' + name)
    const { fields, source } = schemas.get(name)
    const documented = [...section.split('**Fields**')[1].split('**Example properties**')[0].matchAll(/`([\w:]+)` (string|boolean|integer|float)\b/g)]
      .map(([, key, type]) => [key, type])
    assert.deepEqual(documented, fields, name)
    const [sample, ...examples] = [...section.matchAll(/```json\n([\s\S]*?)\n```/g)]
      .map(([, json]) => JSON.parse(json))
    assert.ok(examples.length && (fields.length === 0 || Object.keys(sample).length), name)
    for (const [key, value] of Object.entries(sample)) {
      const type = new Map(fields).get(key)
      assert.ok(type === 'integer' ? Number.isInteger(value) :
        typeof value === (type === 'float' ? 'number' : type), name + '.' + key)
    }
    for (const example of examples) {
      assert.equal(example['source-layer'], name)
      assert.equal(example.source, source)
      layers.push(example)
    }
  }
}
assert.deepEqual(seen, new Set(schemas.keys()))
const sources = Object.fromEntries(['base', 'streets', 'indoor'].map(id =>
  [id, { type: 'vector', url: 'https://example.org/' + id }]))
const errors = validateStyleMin({
  version: 8, glyphs: 'https://example.org/{fontstack}/{range}.pbf', sources, layers,
})
assert.deepEqual(errors.map(e => e.message), [])
console.log('Checked %d layer schemas and %d MapLibre examples', seen.size, layers.length)
