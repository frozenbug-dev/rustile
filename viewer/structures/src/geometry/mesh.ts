import type { Frame, Vertex } from '../core/types'

export const layout = {
  position: { location: 0, size: 3, offset: 0 },
  color: { location: 1, size: 4, offset: 3 },
} as const
export const stride = layout.position.size + layout.color.size
export class Mesh {
  data: number[] = []
  constructor(public frame: Frame) {}
  private vertex([x, y, z]: Vertex, color: number, opacity: number) {
    this.data.push(
      x,
      y,
      z,
      (color >> 16) / 255,
      ((color >> 8) & 255) / 255,
      (color & 255) / 255,
      opacity,
    )
  }
  tri(a: Vertex, b: Vertex, c: Vertex, color: number, opacity = 1) {
    this.vertex(a, color, opacity)
    this.vertex(b, color, opacity)
    this.vertex(c, color, opacity)
  }
  gradient(a: Vertex, b: Vertex, c: Vertex, d: Vertex, start: number, end: number) {
    this.vertex(a, start, 1)
    this.vertex(b, start, 1)
    this.vertex(c, end, 1)
    this.vertex(a, start, 1)
    this.vertex(c, end, 1)
    this.vertex(d, end, 1)
  }
  quad(a: Vertex, b: Vertex, c: Vertex, d: Vertex, color: number, opacity = 1) {
    this.tri(a, b, c, color, opacity)
    this.tri(a, c, d, color, opacity)
  }
}
