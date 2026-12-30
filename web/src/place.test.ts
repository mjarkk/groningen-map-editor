import { expect, test } from 'vitest'
import { metresOf, squareAt } from './place'

// The corners of tile 16984-10641 in `docs/server.md`.
const CORNERS = [
  [-468.091, -581.959, 16984, 10642],
  [265.795, -569.629, 16985, 10642],
  [253.439, 162.432, 16985, 10641],
  [-480.336, 150.103, 16984, 10641],
] as const

test('the corners of a tile lie where the server says', () => {
  for (const [x, y, column, row] of CORNERS) {
    const metres = metresOf({ x: column, y: row })
    expect(Math.hypot(metres.x - x, metres.y - y)).toBeLessThan(0.35)
    const square = squareAt(x, y)
    // Half a thousandth of a square is 0.37 m.
    expect(Math.abs((square?.x ?? 0) - column)).toBeLessThan(0.0005)
    expect(Math.abs((square?.y ?? 0) - row)).toBeLessThan(0.0005)
  }
})

test('there and back again is the same place', () => {
  for (const [x, y] of [[0, 0], [12_345.6, -9876.5], [-30_000, 25_000], [100_000, 100_000]] as const) {
    const square = squareAt(x, y)
    if (!square) throw new Error('no square')
    const metres = metresOf(square)
    expect(Math.hypot(metres.x - x, metres.y - y)).toBeLessThan(0.01)
  }
})

test('what is far away or no place at all is left out', () => {
  expect(squareAt(1e38, 0)).toBeNull()
  expect(squareAt(Number.NaN, 0)).toBeNull()
})
