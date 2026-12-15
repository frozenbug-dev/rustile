import type { ExpressionSpecification, Map as MapLibreMap, CustomLayerInterface } from 'maplibre-gl'
import { mat3 } from 'gl-matrix'
import { bridges, type Mesh } from './mesh'
import { portals } from './portal'
import { railPortals, surface } from './rails'

const vertex = `#version 300 es
layout(location=0) in vec3 position;
layout(location=1) in vec4 color;
uniform mat4 matrix;
out vec4 tint;
void main(){ gl_Position=matrix*vec4(position,1.); tint=vec4(color.rgb*color.a,color.a); }`
const fragment = `#version 300 es
precision highp float;
in vec4 tint;
uniform mat3 toGround;
uniform vec2 viewport;
uniform int sections;
uniform vec4 cuts[21];
uniform float halfWidth;
out vec4 result;
void main(){
 if(sections>0){
   vec3 g=toGround*vec3(gl_FragCoord.xy/viewport*2.-1.,1.);
   vec2 p=g.xy/g.z;
   bool inside=false;
   for(int i=1;i<sections;i++){
     vec4 a=cuts[i-1],b=cuts[i];
     float u=dot(p-a.xy,vec2(-a.w,a.z));
     float v=dot(p-b.xy,vec2(-b.w,b.z));
     if(u<-.26||v>.02)continue;
     float t=clamp(u/max(.001,u-v),0.,1.);
     vec4 c=mix(a,b,t);
     if(abs(dot(p-c.xy,c.zw))<=halfWidth+.15){inside=true;break;}
   }
   if(!inside)discard;
 }
 result=tint;
}`
function createProgram(gl: WebGL2RenderingContext) {
  const program = gl.createProgram()!
  for (const [type, src] of [
    [gl.VERTEX_SHADER, vertex],
    [gl.FRAGMENT_SHADER, fragment],
  ] as const) {
    const shader = gl.createShader(type)!
    gl.shaderSource(shader, src)
    gl.compileShader(shader)
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS))
      throw Error(gl.getShaderInfoLog(shader) ?? 'Shader compilation failed')
    gl.attachShader(program, shader)
    gl.deleteShader(shader)
  }
  gl.linkProgram(program)
  if (!gl.getProgramParameter(program, gl.LINK_STATUS))
    throw Error(gl.getProgramInfoLog(program) ?? 'Link failed')
  return program
}

// Compose in double precision before converting to the GPU's float matrix.
function projection(mesh: Mesh, m: ArrayLike<number>) {
  const { origin, unit } = mesh.frame
  const out = new Float32Array(16)
  for (let row = 0; row < 4; row++) {
    out[row] = m[row] * unit
    out[row + 4] = -m[row + 4] * unit
    out[row + 8] = m[row + 8] * unit
    out[row + 12] = m[row] * origin.x + m[row + 4] * origin.y + m[row + 12]
  }
  return out
}
export function attach(
  map: MapLibreMap,
  prefix: string,
  hasPortals: boolean,
  report: (text: string) => void,
) {
  let enabled = true,
    active = false,
    dirty = true,
    portalVisible = false,
    tracksVisible = false,
    // A rebuild that ran while tiles were still arriving would otherwise stay
    // partial, since the last tile can land without another content event.
    stale = false
  const original = map
    .getStyle()
    // Flat rail bridges are replaced by the raised decks and tracks.
    .layers.filter((l) => l.id.startsWith(prefix + 'bridge-') || l.id.startsWith('bridge-transport-'))
    .map((l) => l.id)
  const tunnelLayers = map
    .getStyle()
    .layers.filter((l) => l.id.startsWith(prefix + 'tunnel-'))
    .map(({ id }) => ({ id, filter: map.getFilter(id) ?? null }))
  // The basemap draws tracks as flat lines, and tunnels as lines on the ground.
  // In 3D the custom layer draws every track instead, at grade, on bridges and
  // in ramps, and tunnels stay hidden like road tunnels.
  const railTunnels = map
    .getStyle()
    .layers.filter(
      (l) =>
        l.id.startsWith('tunnel-transport-') ||
        /^transport-(rail|rail-service|minorrail|subway)(:outline)?$/.test(l.id),
    )
    .map((l) => l.id)
  let railHidden = false
  const rails = (on: boolean) => {
    if (railHidden === on) return
    railHidden = on
    for (const id of railTunnels)
      if (map.getLayer(id)) map.setLayoutProperty(id, 'visibility', on ? 'none' : 'visible')
  }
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
  const visibility = (on: boolean) => {
    if (active === on) return
    active = on
    for (const id of original)
      if (map.getLayer(id)) map.setLayoutProperty(id, 'visibility', on ? 'none' : 'visible')
  }
  const canShow = () => enabled && map.getZoom() >= 16.5 && map.getPitch() > 4
  let program: WebGLProgram, vao: WebGLVertexArrayObject, buffer: WebGLBuffer
  type Opening = { cuts: Float32Array; half: number }
  let batches: { mesh: Mesh; start: number; count: number; portal?: Opening; shadow: boolean }[] = []
  const refresh = () => {
    if (!canShow()) {
      tunnels(false)
      rails(false)
      portalVisible = false
      tracksVisible = false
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
    const { mesh, shade, decks, piers, deckDistance } = bridges(map)
    batches = []
    let start = 0
    const add = (m: Mesh, portal?: Opening, shadow = false) => {
      if (!m.data.length) return
      const count = m.data.length / 7
      batches.push({ mesh: m, start, count, portal, shadow })
      start += count
    }
    const roads = hasPortals ? portals(map, mesh.frame) : []
    const openings = [...roads, ...railPortals(map, mesh.frame, roads)]
    portalVisible = openings.length > 0
    for (const opening of openings) add(opening.mesh, opening)
    tracksVisible = surface(map, mesh, openings) > 0
    tunnels(true)
    rails(true)
    add(shade, undefined, true)
    add(mesh)
    dirty = true
    visibility(decks > 0)
    report(
      openings.some((o) => o.distance < deckDistance)
        ? 'Portal study · illustrative depth'
        : decks
          ? piers
            ? 'Deck study · estimated piers'
            : 'Deck study · illustrative height'
          : portalVisible
            ? 'Portal study · illustrative depth'
            : '2D fallback',
    )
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
      program = createProgram(gl)
      vao = gl.createVertexArray()!
      buffer = gl.createBuffer()!
      gl.bindVertexArray(vao)
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer)
      gl.enableVertexAttribArray(0)
      gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 28, 0)
      gl.enableVertexAttribArray(1)
      gl.vertexAttribPointer(1, 4, gl.FLOAT, false, 28, 12)
      gl.bindVertexArray(null)
      dirty = true
    },
    render(gl, args) {
      if (!enabled || (!active && !portalVisible && !tracksVisible) || !batches.length) return
      gl.useProgram(program)
      gl.bindVertexArray(vao)
      if (dirty) {
        gl.bindBuffer(gl.ARRAY_BUFFER, buffer)
        gl.bufferData(
          gl.ARRAY_BUFFER,
          new Float32Array(batches.flatMap((b) => b.mesh.data)),
          gl.STATIC_DRAW,
        )
        dirty = false
      }
      gl.disable(gl.CULL_FACE)
      gl.enable(gl.BLEND)
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA)
      gl.uniform2f(
        gl.getUniformLocation(program, 'viewport'),
        gl.drawingBufferWidth,
        gl.drawingBufferHeight,
      )
      for (const { mesh, start, count, portal, shadow } of batches) {
        const m = projection(mesh, args.defaultProjectionData.mainMatrix)
        gl.uniformMatrix4fv(gl.getUniformLocation(program, 'matrix'), false, m)
        gl.uniform1i(gl.getUniformLocation(program, 'sections'), portal ? portal.cuts.length / 4 : 0)
        if (portal) {
          gl.uniform4fv(gl.getUniformLocation(program, 'cuts[0]'), portal.cuts)
          gl.uniform1f(gl.getUniformLocation(program, 'halfWidth'), portal.half)
          const ground = mat3.fromValues(m[0], m[1], m[3], m[4], m[5], m[7], m[12], m[13], m[15])
          gl.uniformMatrix3fv(
            gl.getUniformLocation(program, 'toGround'),
            false,
            mat3.invert(ground, ground) as Float32Array,
          )
        }
        gl.enable(gl.DEPTH_TEST)
        gl.depthFunc(gl.LEQUAL)
        gl.depthMask(!shadow)
        gl.drawArrays(gl.TRIANGLES, start, count)
      }
      gl.depthMask(true)
      gl.bindVertexArray(null)
    },
    onRemove(_, gl) {
      gl.deleteBuffer(buffer)
      gl.deleteVertexArray(vao)
      gl.deleteProgram(program)
    },
  }
  map.addLayer(layer, prefix ? 'slot-below-symbols' : undefined)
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
      tunnels(false)
      rails(false)
      visibility(false)
      if (map.getLayer(id)) map.removeLayer(id)
    },
  }
}
