import type { Frame } from '../src/core/types'

// Test fixtures already use local metres.
export const frame: Frame = { origin: { x: 0, y: 0 }, unit: 1, point: ([x, y]) => [x, y] }
