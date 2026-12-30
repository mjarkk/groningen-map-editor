// From the local frame of the map to squares. The same as in `shared/src/grid.rs`.

import type { Square } from './logic'

const SQUARES = 2 ** 15
const ORIGIN = [235_940, 581_920] as const

/** Degrees to RD New: powers of latitude and longitude, and their factors, for x and for y. */
const X: [number, number, number][] = [
  [0, 1, 190_094.945],
  [1, 1, -11_832.228],
  [2, 1, -114.221],
  [0, 3, -32.391],
  [1, 0, -0.705],
  [3, 1, -2.34],
  [1, 3, -0.608],
  [0, 2, -0.008],
  [2, 3, 0.148],
]
const Y: [number, number, number][] = [
  [1, 0, 309_056.544],
  [0, 2, 3638.893],
  [2, 0, 73.077],
  [1, 2, -157.984],
  [3, 0, 59.788],
  [0, 1, 0.433],
  [2, 2, -6.439],
  [1, 1, -0.032],
  [0, 4, 0.092],
  [1, 4, -0.054],
]

/** Metres in the local frame of a place counted in squares. */
export function metresOf({ x, y }: Square): Square {
  const longitude = (x / SQUARES) * 360 - 180
  const latitude = (Math.atan(Math.sinh(Math.PI * (1 - (2 * y) / SQUARES))) * 180) / Math.PI
  const p = 0.36 * (latitude - 52.1551744)
  const l = 0.36 * (longitude - 5.38720621)
  const sum = (terms: typeof X) => terms.reduce((all, [a, b, k]) => all + k * p ** a * l ** b, 0)
  return { x: 155_000 + sum(X) - ORIGIN[0], y: 463_000 + sum(Y) - ORIGIN[1] }
}

/** The square of a place in the local frame, with the part of it behind the point. Null when it is far away. */
export function squareAt(x: number, y: number): Square | null {
  if (!(Math.hypot(x, y) < 200_000)) return null
  const at = { x: 16984, y: 10641 }
  const [from, east, south] = [metresOf(at), metresOf({ ...at, x: at.x + 1 }), metresOf({ ...at, y: at.y + 1 })]
  const [ax, ay, bx, by] = [east.x - from.x, east.y - from.y, south.x - from.x, south.y - from.y]
  const size = ax * by - ay * bx
  // Squares are nearly the same everywhere here, so each step leaves a small part of the mistake.
  for (let step = 0; step < 12; step++) {
    const is = metresOf(at)
    const [dx, dy] = [x - is.x, y - is.y]
    at.x += (dx * by - dy * bx) / size
    at.y += (dy * ax - dx * ay) / size
  }
  return at
}
