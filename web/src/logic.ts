import type { Area, TileId, TileState } from './api'

export const BASE: TileId = 'base'
const ZOOM = 15

/** Nothing published yet, free to claim, claimed by this person, claimed by somebody else. */
export type Kind = 'empty' | 'free' | 'yours' | 'taken'

export function kindOf(tile: TileState | undefined, me: string): Kind {
  if (tile?.claim) return tile.claim.by === me ? 'yours' : 'taken'
  return tile?.version ? 'free' : 'empty'
}

function count(n: number, one: string): string {
  return `${n} ${one}${n === 1 ? '' : 's'}`
}

export const tilesText = (n: number): string => count(n, 'tile')

export function timeLeft(seconds: number): string {
  if (seconds < 60) return 'less than a minute'
  if (seconds < 3600) return count(Math.floor(seconds / 60), 'minute')
  if (seconds < 2 * 86400) return count(Math.floor(seconds / 3600), 'hour')
  return count(Math.floor(seconds / 86400), 'day')
}

/** What a square says about itself, in words. */
export function describe(tile: TileState | undefined, me: string, now: number): string {
  const version = tile?.version ? `version ${tile.version}` : 'empty, no version yet'
  if (!tile?.claim) return tile?.version ? `free, ${version}` : version
  const { by, until } = tile.claim
  const who = by === me ? 'claimed by you' : `claimed by ${by}`
  return `${who}, ${timeLeft(until - now)} left, ${version}`
}

export interface Square {
  x: number
  y: number
}

export const idOf = ({ x, y }: Square): TileId => `${x}-${y}`

export function squareOf(id: TileId): Square | null {
  const parts = /^(\d+)-(\d+)$/.exec(id)
  return parts ? { x: Number(parts[1]), y: Number(parts[2]) } : null
}

export function within(area: Area, id: TileId): boolean {
  const square = squareOf(id)
  if (!square) return id === BASE
  const { x, y } = square
  return area.x[0] <= x && x <= area.x[1] && area.y[0] <= y && y <= area.y[1]
}

export const sizeOf = ({ x, y }: Area): number => (x[1] - x[0] + 1) * (y[1] - y[0] + 1)

/** All squares of the area, and those outside it that have a version or a claim. By row. */
export function rowsOf(area: Area, tiles: TileState[]): Map<number, number[]> {
  const rows = new Map<number, Set<number>>()
  const add = ({ x, y }: Square) => rows.set(y, (rows.get(y) ?? new Set()).add(x))
  for (let y = area.y[0]; y <= area.y[1]; y++) {
    for (let x = area.x[0]; x <= area.x[1]; x++) add({ x, y })
  }
  for (const { id } of tiles) {
    const square = squareOf(id)
    if (square) add(square)
  }
  const sorted = (list: Iterable<number>) => [...list].toSorted((a, b) => a - b)
  return new Map(sorted(rows.keys()).map((y) => [y, sorted(rows.get(y) ?? [])]))
}

/** The tiles with the time at which their claims end now: that moves on while people work. */
export function withEnds(tiles: TileState[], until: Record<string, number>): TileState[] {
  return tiles.map((tile) => {
    const { claim } = tile
    const end = claim && until[claim.by]
    return end ? { ...tile, claim: { ...claim, until: end } } : tile
  })
}

/** The middle of what is seen, in squares, and how many pixels a square has. */
export interface View {
  x: number
  y: number
  scale: number
}

export interface Size {
  width: number
  height: number
}

const SMALLEST = 12
const LARGEST = 512

const limited = (scale: number) => Math.min(LARGEST, Math.max(SMALLEST, scale))

export function fit(area: Area, { width, height }: Size): View {
  const [columns, rows] = [area.x[1] - area.x[0] + 1, area.y[1] - area.y[0] + 1]
  return {
    x: area.x[0] + columns / 2,
    y: area.y[0] + rows / 2,
    scale: limited(Math.min(width / (columns + 0.4), height / (rows + 0.4))),
  }
}

/** Zooms so that what is at this pixel, counted from the middle, stays there. */
export function zoom(view: View, factor: number, at: Square = { x: 0, y: 0 }): View {
  const scale = limited(view.scale * factor)
  const moved = 1 / view.scale - 1 / scale
  return { x: view.x + at.x * moved, y: view.y + at.y * moved, scale }
}

export const pan = (view: View, dx: number, dy: number): View => ({
  ...view,
  x: view.x - dx / view.scale,
  y: view.y - dy / view.scale,
})

/** Moves no further than needed to see a whole square. */
export function show(view: View, { x, y }: Square, { width, height }: Size): View {
  const near = (middle: number, at: number, length: number) => {
    const half = Math.max(length / view.scale / 2 - 0.2, 0.5)
    return Math.min(Math.max(middle, at + 1 - half), at + half)
  }
  return { ...view, x: near(view.x, x, width), y: near(view.y, y, height) }
}

export interface Spot {
  left: number
  top: number
}

export const spotOf = (view: View, { width, height }: Size, { x, y }: Square): Spot => ({
  left: (x - view.x) * view.scale + width / 2,
  top: (y - view.y) * view.scale + height / 2,
})

/** What is seen from an eye, as a triangle that ends at `at`. Never so small that nobody can tell where it looks. */
export function wedge(eye: Spot, at: Spot, fov: number, smallest: number): [Spot, Spot, Spot] | null {
  const [dx, dy] = [at.left - eye.left, at.top - eye.top]
  const length = Math.hypot(dx, dy)
  if (length < 0.05) return null
  const longer = Math.max(length, smallest) / length
  const [ax, ay] = [dx * longer, dy * longer]
  // Pictures are about 16 : 9, and `fov` goes from bottom to top.
  const half = Math.min((Math.tan((Math.min(Math.max(fov, 1), 120) * Math.PI) / 360) * 16) / 9, 1)
  return [
    { left: at.left - ax, top: at.top - ay },
    { left: at.left - ay * half, top: at.top + ax * half },
    { left: at.left + ay * half, top: at.top - ax * half },
  ]
}

export interface Picture {
  key: string
  url: string
  left: number
  top: number
  width: number
  height: number
}

/** The pictures of OpenStreetMap under the squares, of the zoom level that is about as sharp as the screen. */
export function pictures(view: View, { width, height }: Size, sharpness: number): Picture[] {
  if (!width || !height) return []
  const level = ZOOM + Math.round(Math.log2((view.scale * Math.min(sharpness, 2)) / 256))
  const z = Math.min(17, Math.max(10, level))
  const squares = 2 ** (ZOOM - z)
  const range = (middle: number, length: number) => {
    const first = Math.floor((middle - length / 2 / view.scale) / squares)
    const last = Math.floor((middle + length / 2 / view.scale) / squares)
    return Array.from({ length: last - first + 1 }, (_, i) => first + i)
  }
  const edge = (n: number, middle: number, length: number) =>
    Math.round((n * squares - middle) * view.scale + length / 2)
  return range(view.y, height).flatMap((y) =>
    range(view.x, width).map((x) => {
      const [left, top] = [edge(x, view.x, width), edge(y, view.y, height)]
      return {
        key: `${z}/${x}/${y}`,
        url: `https://tile.openstreetmap.org/${z}/${x}/${y}.png`,
        left,
        top,
        width: edge(x + 1, view.x, width) - left,
        height: edge(y + 1, view.y, height) - top,
      }
    }),
  )
}
