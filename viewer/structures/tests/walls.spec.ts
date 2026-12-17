import { expect, test } from '@playwright/test'
import type { Point } from '../src/core/types'
import { DeckFootprints } from '../src/structures/walls'

const rectangle = (x: number, y: number): Point[] => [
  [-x, -y],
  [x, -y],
  [x, y],
  [-x, y],
  [-x, -y],
]
const height = () => 11

test('a ramp wall and junction wall stop at the same corner at a fork', () => {
  const decks = new DeckFootprints()
  decks.add(2, [rectangle(4, 2)], height)
  decks.add(
    2,
    [
      [
        [0, 0],
        [4, 4],
        [5, 3],
        [1, -1],
        [0, 0],
      ],
    ],
    height,
    'ramp',
  )
  expect(decks.exposed(2, [0, 0], [4, 4], height, 'ramp')).toEqual([
    [
      [2, 2],
      [4, 4],
    ],
  ])
  expect(decks.exposed(2, [-4, 2], [4, 2], height)).toEqual([
    [
      [-4, 2],
      [2, 2],
    ],
  ])
  expect(decks.exposed(2, [1, 1], [0, 0], height, 'ramp')).toEqual([])
})

test('retain a wall at a grade separation, on a boundary or beside a duplicate tile edge', () => {
  const decks = new DeckFootprints()
  decks.add(2, [rectangle(4, 2)], height, 'span')
  const edge: [Point, Point] = [
    [0, 1.9],
    [3, 1.9],
  ]
  expect(decks.exposed(1, ...edge, height)).toEqual([edge])
  expect(decks.exposed(2, ...edge, () => 6)).toEqual([edge])
  expect(decks.exposed(2, ...edge, height, 'span')).toEqual([edge])
  expect(decks.exposed(2, [-4, 2], [4, 2], height)).toEqual([
    [
      [-4, 2],
      [4, 2],
    ],
  ])
})

test('keep exposed portions at both ends and inside a deck opening', () => {
  const decks = new DeckFootprints()
  decks.add(2, [rectangle(3, 2), rectangle(1, 1)], height)
  expect(decks.exposed(2, [-4, 0], [4, 0], height)).toEqual([
    [
      [-4, 0],
      [-3, 0],
    ],
    [
      [-1, 0],
      [1, 0],
    ],
    [
      [3, 0],
      [4, 0],
    ],
  ])
})
