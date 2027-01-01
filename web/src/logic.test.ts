import { describe as about, expect, test } from 'vitest'
import type { Area, TileState } from './api'
import {
  amount,
  describe,
  fit,
  kindOf,
  pan,
  pictures,
  rowsOf,
  shortOf,
  show,
  spotOf,
  timeLeft,
  wedge,
  withEnds,
  zoom,
} from './logic'

const area: Area = { x: [10, 12], y: [20, 21] }

function tile(id: string, version: number, by?: string): TileState {
  const claim = by === undefined ? null : { tile: id, by, since: 0, until: 90_000 }
  return { id, version, manifest: null, claim }
}

about('the state of a tile', () => {
  test('has five kinds', () => {
    expect(kindOf(undefined, 'kim')).toBe('empty')
    expect(kindOf(tile('10-20', 0), 'kim')).toBe('empty')
    expect(kindOf(tile('10-20', 3), 'kim')).toBe('free')
    expect(kindOf(tile('10-20', 0, 'kim'), 'kim')).toBe('yours')
    expect(kindOf(tile('10-20', 3, 'noor'), 'kim')).toBe('taken')
    expect(kindOf({ ...tile('10-20', 3), unconverted: true }, 'kim')).toBe('waiting')
  })

  test('is said in words', () => {
    expect(describe(undefined, 'kim', 0)).toBe('empty, no version yet')
    expect(describe(tile('10-20', 3), 'kim', 0)).toBe('free, version 3')
    expect(describe(tile('10-20', 3, 'noor'), 'kim', 0)).toBe(
      'claimed by noor, 25 hours left, version 3',
    )
    expect(describe(tile('10-20', 0, 'kim'), 'kim', 89_990)).toBe(
      'claimed by you, less than a minute left, empty, no version yet',
    )
    expect(describe({ ...tile('10-20', 3), unconverted: true }, 'kim', 0)).toBe(
      'version 3, waits for its conversion',
    )
    expect(describe({ ...tile('10-20', 3, 'kim'), unconverted: true }, 'kim', 89_990)).toBe(
      'claimed by you, less than a minute left, version 3, waits for its conversion',
    )
  })
})

test('short names are those of the editor', () => {
  // The same as in `shared/src/grid.rs`.
  const cases = [
    ['16984-10641', 'MM61'],
    ['16981-10637', 'MJ57'],
    ['16660-10581', 'AA1'],
    ['17335-11579', 'ZZ999'],
  ] as const
  for (const [id, short] of cases) expect(shortOf(id)).toBe(short)
  for (const id of ['base', '16659-10641', '17336-10641', '16984-10580', '16984-11580']) {
    expect(shortOf(id)).toBe(id)
  }
})

test('time left is rounded down to one unit', () => {
  const cases: [number, string][] = [
    [-5, 'less than a minute'],
    [59, 'less than a minute'],
    [60, '1 minute'],
    [3599, '59 minutes'],
    [3600, '1 hour'],
    [2 * 86400 - 1, '47 hours'],
    [2 * 86400, '2 days'],
    [7 * 86400 - 1, '6 days'],
  ]
  for (const [seconds, text] of cases) expect(timeLeft(seconds)).toBe(text)
})

test('claims end when presence says so', () => {
  const tiles = [tile('10-20', 1, 'kim'), tile('11-20', 1, 'noor'), tile('12-20', 1)]
  const ends = withEnds(tiles, { kim: 95_000 }).map((t) => t.claim?.until)
  expect(ends).toEqual([95_000, 90_000, undefined])
  expect(tiles[0]?.claim?.until).toBe(90_000)
})

test('the grid holds what may be claimed and other tiles that have something', () => {
  const rows = rowsOf([[20, 10, 12], [21, 10, 10], [21, 12, 12]], [tile('5-21', 1), tile('10-19', 1), tile('base', 1)])
  expect([...rows]).toEqual([
    [19, [10]],
    [20, [10, 11, 12]],
    [21, [5, 10, 12]],
  ])
})

about('the view', () => {
  const size = { width: 800, height: 600 }

  test('fits the area', () => {
    const view = fit(area, size)
    expect([view.x, view.y]).toEqual([11.5, 21])
    expect(view.scale * 3).toBeLessThanOrEqual(800)
    expect(view.scale * 2).toBeLessThanOrEqual(600)
  })

  test('zooming keeps the place under the pointer', () => {
    const view = { x: 11, y: 21, scale: 100 }
    const at = { x: 250, y: -100 }
    const place = (v: typeof view) => [v.x + at.x / v.scale, v.y + at.y / v.scale]
    const closer = zoom(view, 1.7, at)
    expect(closer.scale).toBeCloseTo(170)
    place(closer).forEach((v, i) => expect(v).toBeCloseTo(place(view)[i] ?? NaN))
    expect(zoom(view, 1000).scale).toBe(512)
  })

  test('moves with the pointer, and no further than needed for the keyboard', () => {
    const view = { x: 11, y: 21, scale: 100 }
    expect(pan(view, 50, -100)).toEqual({ x: 10.5, y: 22, scale: 100 })
    expect(show(view, { x: 11, y: 21 }, size)).toEqual(view)
    const moved = show(view, { x: 20, y: 21 }, size)
    expect(moved.x + 4).toBeCloseTo(21.2)
    expect(moved.y).toBe(21)
  })

  test('puts a place on the screen, and what is seen from there', () => {
    const view = { x: 11, y: 21, scale: 100 }
    expect(spotOf(view, size, { x: 12, y: 20.5 })).toEqual({ left: 500, top: 250 })
    const [eye, at] = [
      { left: 100, top: 100 },
      { left: 200, top: 100 },
    ]
    const seen = wedge(eye, at, 58.72, 20)?.map(({ left, top }) => [Math.round(left), Math.round(top)])
    expect(seen).toEqual([
      [100, 100],
      [200, 200],
      [200, 0],
    ])
    expect(wedge({ left: 199, top: 100 }, at, 10, 20)?.[0]).toEqual({ left: 180, top: 100 })
    expect(wedge(at, at, 60, 20)).toBeNull()
  })

  test('is filled with pictures without gaps', () => {
    for (const scale of [3, 7.4, 12, 37.7, 100, 256, 512]) {
      const list = pictures({ x: 16984.3, y: 10641.8, scale }, size, 1)
      const [first, last] = [list[0], list.at(-1)]
      if (!first || !last) throw new Error('no pictures')
      expect(first.left).toBeLessThanOrEqual(0)
      expect(first.top).toBeLessThanOrEqual(0)
      expect(last.left + last.width).toBeGreaterThanOrEqual(800)
      expect(last.top + last.height).toBeGreaterThanOrEqual(600)
      expect(list.length).toBeLessThan(50)
      for (const p of list) {
        const beside = list.some((q) => q.top === p.top && q.left === p.left + p.width)
        expect(beside || p.left + p.width >= 800).toBe(true)
      }
    }
    const small = { width: 10, height: 10 }
    const [one] = pictures({ x: 16984.5, y: 10641.5, scale: 256 }, small, 1)
    expect(one?.url).toBe('https://tile.openstreetmap.org/15/16984/10641.png')
    expect([one?.left, one?.width]).toEqual([-123, 256])
  })
})

test('an amount is in MB or GB, and never 0 when there was something', () => {
  expect([0, 1, 2 ** 20, 340 * 2 ** 20, 2 ** 30, 1.25 * 2 ** 30].map(amount)).toEqual([
    '0 MB',
    '1 MB',
    '1 MB',
    '340 MB',
    '1.0 GB',
    '1.3 GB',
  ])
})
