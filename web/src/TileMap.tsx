import {
  type Dispatch,
  type KeyboardEvent,
  type PointerEvent,
  type SetStateAction,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { Agents } from './Agents'
import type { Area, PersonAt, Row, TileId, TileState } from './api'
import { colourOf } from './colours'
import {
  type Kind,
  type Size,
  type View,
  describe,
  fit,
  idOf,
  kindOf,
  pan,
  pictures,
  rowsOf,
  shortOf,
  show,
  squareOf,
  timeLeft,
  zoom,
} from './logic'

interface Props {
  area: Area
  rows: Row[]
  tiles: TileState[]
  byId: ReadonlyMap<TileId, TileState>
  now: number
  me: string
  people: PersonAt[]
  /** Where somebody moved the map to. Until then it shows the whole area. */
  moved: View | null
  onMove: Dispatch<SetStateAction<View | null>>
  chosen: TileId | null
  onChoose: (id: TileId) => void
}

const STEPS: Record<string, [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
}

export function TileMap(props: Props) {
  const { area, tiles, byId, now, me, people, moved, onMove, chosen, onChoose } = props
  const box = useRef<HTMLDivElement>(null)
  const [size, setSize] = useState<Size>({ width: 0, height: 0 })
  const view = moved ?? fit(area, size)
  const rows = useMemo(() => rowsOf(props.rows, tiles), [props.rows, tiles])

  const change = useCallback(
    (next: (view: View) => View) => onMove((view) => next(view ?? fit(area, size))),
    [area, size, onMove],
  )

  // Before the first paint, or the map is empty for a moment.
  useLayoutEffect(() => {
    const element = box.current
    if (!element) return
    const measure = () => setSize({ width: element.clientWidth, height: element.clientHeight })
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    const element = box.current
    // React listens to the wheel in a way that cannot keep the page from scrolling.
    const wheel = (event: WheelEvent) => {
      event.preventDefault()
      const frame = element?.getBoundingClientRect()
      if (!frame) return
      const x = event.clientX - frame.left - frame.width / 2
      const y = event.clientY - frame.top - frame.height / 2
      const lines = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? 30 : 1
      const speed = event.ctrlKey ? 0.01 : 0.002
      change((view) => zoom(view, Math.exp(-event.deltaY * lines * speed), { x, y }))
    }
    element?.addEventListener('wheel', wheel, { passive: false })
    return () => element?.removeEventListener('wheel', wheel)
  }, [change])

  const pointers = useRef(new Map<number, { x: number; y: number }>())
  const travelled = useRef(0)
  const down = (event: PointerEvent) => {
    if (event.pointerType === 'mouse' && event.button !== 0) return
    if (pointers.current.size === 0) travelled.current = 0
    pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY })
  }
  const move = (event: PointerEvent<HTMLDivElement>) => {
    // Let go outside the window.
    if (event.buttons === 0) pointers.current.delete(event.pointerId)
    const before = pointers.current.get(event.pointerId)
    if (!before) return
    const after = { x: event.clientX, y: event.clientY }
    const other = [...pointers.current].find(([id]) => id !== event.pointerId)?.[1]
    travelled.current += Math.hypot(after.x - before.x, after.y - before.y)
    // Not before it is clear that this is no click: a click must arrive at its square.
    if (travelled.current < 6) return
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.setPointerCapture(event.pointerId)
    }
    pointers.current.set(event.pointerId, after)
    if (!other) {
      change((view) => pan(view, after.x - before.x, after.y - before.y))
      return
    }
    const frame = event.currentTarget.getBoundingClientRect()
    const length = (p: { x: number; y: number }) => Math.max(Math.hypot(p.x - other.x, p.y - other.y), 1)
    const middle = {
      x: (after.x + other.x) / 2 - frame.left - frame.width / 2,
      y: (after.y + other.y) / 2 - frame.top - frame.height / 2,
    }
    change((view) =>
      zoom(
        pan(view, (after.x - before.x) / 2, (after.y - before.y) / 2),
        length(after) / length(before),
        middle,
      ),
    )
  }
  const up = (event: PointerEvent) => void pointers.current.delete(event.pointerId)

  // The one square that the Tab key reaches.
  const [focused, setFocused] = useState<TileId | null>(null)
  const exists = (id: TileId | null) => {
    const square = id === null ? null : squareOf(id)
    return square !== null && (rows.get(square.y)?.includes(square.x) ?? false)
  }
  const middle = idOf({
    x: Math.floor((area.x[0] + area.x[1]) / 2),
    y: Math.floor((area.y[0] + area.y[1]) / 2),
  })
  const reachable = focused !== null && exists(focused) ? focused : middle

  const choose = useCallback(
    (id: TileId) => {
      if (travelled.current >= 6) return
      setFocused(id)
      onChoose(id)
    },
    [onChoose],
  )

  const key = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = STEPS[event.key]
    const from = squareOf(reachable)
    travelled.current = 0
    if (step && from) {
      const to = { x: from.x + step[0], y: from.y + step[1] }
      if (exists(idOf(to))) {
        setFocused(idOf(to))
        change((view) => show(view, to, size))
        // It is in the page already: squares outside the view are only left out when they are far away.
        const next = event.currentTarget.querySelector<HTMLElement>(`[data-id="${idOf(to)}"]`)
        next?.focus({ preventScroll: true })
      }
    } else if (event.key === ' ' || event.key === 'Enter') choose(reachable)
    else if (event.key === '+' || event.key === '=') change((view) => zoom(view, 1.5))
    else if (event.key === '-') change((view) => zoom(view, 1 / 1.5))
    else if (event.key === '0') onMove(null)
    else return
    event.preventDefault()
  }

  const [halfWidth, halfHeight] = [size.width / 2 / view.scale + 2, size.height / 2 / view.scale + 2]
  const near = (value: number, middle: number, half: number) =>
    middle - half <= value + 1 && value <= middle + half
  const seen = [...rows]
    .filter(([y]) => near(y, view.y, halfHeight) || y === squareOf(reachable)?.y)
    .map(([y, all]): [number, number[]] => [
      y,
      all.filter(
        (x) =>
          (near(x, view.x, halfWidth) && near(y, view.y, halfHeight)) || idOf({ x, y }) === reachable,
      ),
    ])
  const detail = view.scale >= 88 ? 'full' : view.scale >= 18 ? 'sign' : 'none'

  return (
    <div className="map">
      <div
        className="ground"
        ref={box}
        onPointerDown={down}
        onPointerMove={move}
        onPointerUp={up}
        onPointerCancel={up}
      >
        <div className="pictures" aria-hidden="true">
          {pictures(view, size, window.devicePixelRatio).map((p) => (
            <img
              key={p.key}
              src={p.url}
              alt=""
              draggable={false}
              style={{ left: p.left, top: p.top, width: p.width, height: p.height }}
            />
          ))}
        </div>
        <div
          className="squares"
          data-detail={detail}
          role="grid"
          tabIndex={-1}
          aria-label="Tiles of the map. Arrow keys move, enter selects."
          onKeyDown={key}
          style={{
            transform: `translate(${size.width / 2 - (view.x - area.x[0]) * view.scale}px, ${
              size.height / 2 - (view.y - area.y[0]) * view.scale
            }px)`,
            width: (area.x[1] - area.x[0] + 1) * view.scale,
            height: (area.y[1] - area.y[0] + 1) * view.scale,
            ['--side' as string]: `${view.scale}px`,
          }}
        >
          {size.width > 0 &&
            seen.map(([y, all]) => (
              <div role="row" key={y}>
                {all.map((x) => {
                  const id = idOf({ x, y })
                  const tile = byId.get(id)
                  return (
                    <Square
                      key={id}
                      id={id}
                      column={x - area.x[0]}
                      row={y - area.y[0]}
                      kind={kindOf(tile, me)}
                      words={describe(tile, me, now)}
                      version={tile?.version ?? 0}
                      by={tile?.claim?.by ?? ''}
                      left={tile?.claim ? timeLeft(tile.claim.until - now) : ''}
                      chosen={id === chosen}
                      reachable={id === reachable}
                      bare={detail === 'none'}
                      onChoose={choose}
                    />
                  )
                })}
              </div>
            ))}
        </div>
        <Agents people={people} view={view} size={size} onChoose={choose} />
      </div>
      <div className="controls">
        <button type="button" aria-label="Zoom in" onClick={() => change((v) => zoom(v, 1.6))}>
          +
        </button>
        <button type="button" aria-label="Zoom out" onClick={() => change((v) => zoom(v, 1 / 1.6))}>
          −
        </button>
        <button type="button" onClick={() => onMove(null)}>
          Show all
        </button>
      </div>
      <a
        className="attribution"
        href="https://www.openstreetmap.org/copyright"
        target="_blank"
        rel="noreferrer"
      >
        © OpenStreetMap contributors
      </a>
    </div>
  )
}

interface SquareProps {
  id: TileId
  column: number
  row: number
  kind: Kind
  words: string
  version: number
  by: string
  left: string
  chosen: boolean
  reachable: boolean
  /** Too small for anything in it. */
  bare: boolean
  onChoose: (id: TileId) => void
}

const Square = memo(function Square(props: SquareProps) {
  const { id, column, row, kind, words, version, by, left, chosen, reachable, bare, onChoose } =
    props
  return (
    // The grid around it listens to the keys.
    // oxlint-disable-next-line jsx-a11y/click-events-have-key-events
    <div
      role="gridcell"
      className={`square ${kind}`}
      data-id={id}
      tabIndex={reachable ? 0 : -1}
      aria-selected={chosen}
      aria-label={`${shortOf(id)}: ${words}`}
      title={`${shortOf(id)}: ${words}`}
      style={{
        ...(by && colourOf(by)),
        left: `calc(var(--side) * ${column})`,
        top: `calc(var(--side) * ${row})`,
      }}
      onClick={() => onChoose(id)}
    >
      {!bare && (
        <>
          <Sign kind={kind} />
          <span className="words">
            {kind === 'yours' && <b>Yours</b>}
            {kind === 'taken' && <b>{by}</b>}
            {kind === 'free' && <b>Free</b>}
            {kind === 'waiting' && <b>Waits</b>}
            {kind === 'empty' && <b>Empty</b>}
            {left && <span>{left}</span>}
            {version > 0 && <span>version {version}</span>}
          </span>
        </>
      )}
    </div>
  )
})

/** So that nobody has to tell the squares apart by colour. */
export function Sign({ kind }: { kind: Kind }) {
  const paths: Record<Kind, string> = {
    empty: '',
    free: 'M8 5.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5z',
    waiting: 'M4 3h8M4 13h8M5 3c0 4 6 6 6 10M11 3c0 4-6 6-6 10',
    yours: 'M3 8.5l3.2 3.2L13 5',
    taken: 'M4 7.5h8v6H4zM5.5 7.5V5a2.5 2.5 0 0 1 5 0v2.5',
  }
  if (kind === 'empty') return null
  return (
    <svg className="sign" viewBox="0 0 16 16" aria-hidden="true">
      <path d={paths[kind]} />
    </svg>
  )
}
