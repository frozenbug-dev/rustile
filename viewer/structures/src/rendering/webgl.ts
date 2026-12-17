import { MAX_SECTIONS } from '../core/types'
import { mat3 } from 'gl-matrix'
import { layout, stride, type Mesh } from '../geometry/mesh'
import type { Batch } from '../scene'
import vertex from './shaders/vertex.glsl?raw'
import fragment from './shaders/fragment.glsl?raw'

function createProgram(gl: WebGL2RenderingContext) {
  const program = gl.createProgram()!
  try {
    for (const [type, src] of [
      [gl.VERTEX_SHADER, vertex],
      [gl.FRAGMENT_SHADER, fragment.replace('MAX_SECTIONS', String(MAX_SECTIONS))],
    ] as const) {
      const shader = gl.createShader(type)!
      try {
        gl.shaderSource(shader, src)
        gl.compileShader(shader)
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS))
          throw Error(gl.getShaderInfoLog(shader) ?? 'Shader compilation failed')
        gl.attachShader(program, shader)
      } finally {
        gl.deleteShader(shader)
      }
    }
    for (const [name, attribute] of Object.entries(layout))
      gl.bindAttribLocation(program, attribute.location, name)
    gl.linkProgram(program)
    if (!gl.getProgramParameter(program, gl.LINK_STATUS))
      throw Error(gl.getProgramInfoLog(program) ?? 'Link failed')
    return { program, uniforms: locate(gl, program) }
  } catch (error) {
    gl.deleteProgram(program)
    throw error
  }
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

function pack(batches: readonly Batch[]) {
  const data = new Float32Array(batches.reduce((n, b) => n + b.mesh.data.length, 0))
  for (const batch of batches) data.set(batch.mesh.data, batch.start * stride)
  return data
}
function locate(gl: WebGL2RenderingContext, program: WebGLProgram) {
  const uniform = (name: string) => {
    const location = gl.getUniformLocation(program, name)
    if (location === null) throw Error('Missing uniform ' + name)
    return location
  }
  return {
    matrix: uniform('matrix'),
    viewport: uniform('viewport'),
    pattern: uniform('pattern'),
    sections: uniform('sections'),
    cuts: uniform('cuts[0]'),
    halfWidth: uniform('halfWidth'),
    toGround: uniform('toGround'),
  }
}
export function createRenderer(gl: WebGL2RenderingContext) {
  const { program, uniforms } = createProgram(gl)
  const vao = gl.createVertexArray()!
  const buffer = gl.createBuffer()!
  gl.bindVertexArray(vao)
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer)
  const bytes = Float32Array.BYTES_PER_ELEMENT
  for (const { location, size, offset } of Object.values(layout)) {
    gl.enableVertexAttribArray(location)
    gl.vertexAttribPointer(location, size, gl.FLOAT, false, stride * bytes, offset * bytes)
  }
  gl.bindVertexArray(null)
  let uploaded: WeakRef<readonly Batch[]> | undefined
  return {
    draw(batches: readonly Batch[], matrix: ArrayLike<number>) {
      gl.useProgram(program)
      gl.bindVertexArray(vao)
      if (uploaded?.deref() !== batches) {
        gl.bindBuffer(gl.ARRAY_BUFFER, buffer)
        gl.bufferData(gl.ARRAY_BUFFER, pack(batches), gl.STATIC_DRAW)
        uploaded = new WeakRef(batches)
      }
      gl.disable(gl.CULL_FACE)
      gl.enable(gl.BLEND)
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA)
      gl.uniform2f(uniforms.viewport, gl.drawingBufferWidth, gl.drawingBufferHeight)
      for (const { mesh, start, count, portal, shadow, dotted } of batches) {
        // Match the 4 px path sprite at z19. Reduce the world origin to
        // a single repeat before uploading so dots stay fixed when panning.
        const { origin, unit } = mesh.frame
        const repeats = dotted ? (512 * 2 ** 19) / 4 : 0
        gl.uniform3f(
          uniforms.pattern,
          (origin.x * repeats) % 1,
          (origin.y * repeats) % 1,
          unit * repeats,
        )
        const m = projection(mesh, matrix)
        gl.uniformMatrix4fv(uniforms.matrix, false, m)
        gl.uniform1i(uniforms.sections, portal ? portal.cuts.length / 4 : 0)
        if (portal) {
          gl.uniform4fv(uniforms.cuts, portal.cuts)
          gl.uniform1f(uniforms.halfWidth, portal.half)
          const ground = mat3.fromValues(m[0], m[1], m[3], m[4], m[5], m[7], m[12], m[13], m[15])
          gl.uniformMatrix3fv(uniforms.toGround, false, mat3.invert(ground, ground) as Float32Array)
        }
        gl.enable(gl.DEPTH_TEST)
        gl.depthFunc(gl.LEQUAL)
        gl.depthMask(!shadow)
        gl.drawArrays(gl.TRIANGLES, start, count)
      }
      gl.depthMask(true)
      gl.bindVertexArray(null)
    },
    dispose() {
      gl.deleteBuffer(buffer)
      gl.deleteVertexArray(vao)
      gl.deleteProgram(program)
    },
  }
}
