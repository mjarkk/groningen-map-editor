import { type FormEvent, useMemo, useState } from 'react'
import type { Area } from './api'
import { type View, sizeOf, tilesText } from './logic'
import type { PageProps } from './MapPage'
import { TileMap } from './TileMap'
import { useAction } from './useAction'

const FIELDS = [
  ['x', 0, 'First column (west)'],
  ['x', 1, 'Last column (east)'],
  ['y', 0, 'First row (north)'],
  ['y', 1, 'Last row (south)'],
] as const

/** Of one tile, in kilometres. */
const SIDE = 0.733

export function AreaPage({ call, me, tiles, byId, people, refresh }: PageProps) {
  const [moved, setMoved] = useState<View | null>(null)
  const [draft, setDraft] = useState(tiles.area)
  const { busy, done, problem, act } = useAction()
  const good =
    draft.x[0] <= draft.x[1] && draft.y[0] <= draft.y[1] && sizeOf(draft) <= 4096 && sizeOf(draft) > 0
  const drawn = useMemo(() => (good ? draft : tiles.area), [good, draft, tiles.area])

  const change = (axis: 'x' | 'y', end: 0 | 1, value: number) => {
    const next: Area = { x: [...draft.x], y: [...draft.y] }
    next[axis][end] = value
    setDraft(next)
  }
  const save = (event: FormEvent) => {
    event.preventDefault()
    void act(async () => {
      await call('PUT', '/area', draft)
      await refresh()
      return 'Saved.'
    })
  }
  const kilometres = (from: number, to: number) => ((to - from + 1) * SIDE).toFixed(1)

  return (
    <main className="split">
      <TileMap
        {...{ byId, people, moved }}
        area={drawn}
        tiles={tiles.tiles}
        now={tiles.now}
        me={me.name}
        chosen={null}
        onMove={setMoved}
      />
      <aside>
        <h2>Area</h2>
        <p>
          Tiles in this area may be claimed. Making it smaller ends no claims and deletes nothing. The map
          shows the area as you change it.
        </p>
        <form onSubmit={save}>
          {FIELDS.map(([axis, end, label]) => (
            <div key={label}>
              <label htmlFor={`${axis}${end}`}>{label}</label>
              <input
                id={`${axis}${end}`}
                type="number"
                min={0}
                max={32767}
                required
                value={Number.isNaN(draft[axis][end]) ? '' : draft[axis][end]}
                onChange={(e) => change(axis, end, e.target.valueAsNumber)}
              />
            </div>
          ))}
          <p>
            {good
              ? `${tilesText(sizeOf(draft))}, ${kilometres(...draft.x)} x ${kilometres(...draft.y)} km`
              : 'The first must not come after the last, and 4096 tiles is the most.'}
          </p>
          <div role="status">{done && <p className="done">{done}</p>}</div>
          {problem && <p role="alert">{problem}</p>}
          <div className="actions">
            <button type="submit" className="main" disabled={busy}>
              Save area
            </button>
            <button type="button" onClick={() => setDraft(tiles.area)}>
              Undo changes
            </button>
          </div>
        </form>
      </aside>
    </main>
  )
}
