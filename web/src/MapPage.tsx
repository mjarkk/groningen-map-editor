import { useMemo, useState } from 'react'
import { AgentLine, Everybody, tileOf } from './Agents'
import type { AgentAt, Call, Me, PersonAt, TileId, TileState, Tiles, Version } from './api'
import { colourOf } from './colours'
import { moment } from './dates'
import { Confirm, type Question } from './Dialog'
import { History } from './History'
import { BASE, type View, count, kindOf, shortOf, squareOf, timeLeft } from './logic'
import { squareAt } from './place'
import { Sign, TileMap } from './TileMap'
import { useAction } from './useAction'

const RELEASES = 'https://github.com/mjarkk/groningen-map-editor/releases'

interface Props {
  call: Call
  me: Me
  tiles: Tiles
  byId: ReadonlyMap<TileId, TileState>
  people: PersonAt[]
  refresh: () => Promise<void>
}

/** Who works where. Claiming, publishing and letting go is done by agents in the editor, not here. */
export function MapPage({ call, me, tiles, byId, people, refresh }: Props) {
  const [moved, setMoved] = useState<View | null>(null)
  const [chosen, setChosen] = useState<TileId | null>(null)
  const [question, setQuestion] = useState<Question | null>(null)
  const { busy, done, problem, act } = useAction()
  const { area, rows, now } = tiles
  const admin = me.role === 'admin'

  const claims = useMemo(() => {
    const all = new Map<string, { tiles: TileId[]; left: number }>()
    for (const { id, claim } of tiles.tiles) {
      if (!claim) continue
      const known = all.get(claim.by)
      if (known) known.tiles.push(id)
      else all.set(claim.by, { tiles: [id], left: claim.until - now })
    }
    return all
  }, [tiles.tiles, now])

  const show = (agent: AgentAt) => {
    const square = squareAt(agent.at[0], agent.at[1])
    if (square) setMoved((view) => ({ ...square, scale: Math.max(view?.scale ?? 0, 200) }))
  }

  const askToEnd = (id: TileId, by: string) =>
    setQuestion({
      title: `End the claim of ${by} on ${shortOf(id)}?`,
      text: `Agents of ${by} can then no longer publish their work on it, unless they claim it again. Ask ${by} first.`,
      yes: 'End claim',
      run: () =>
        void act(async () => {
          await call('POST', '/claims/release', { tiles: [id] })
          await refresh()
          return `Ended the claim of ${by} on ${shortOf(id)}.`
        }),
    })
  const askToRestore = (tile: TileState, { version }: Version) =>
    setQuestion({
      title: `Go back to version ${version}?`,
      text: `${shortOf(tile.id)} then gets version ${tile.version + 1}, with the content of version ${version}. Nothing is lost.`,
      yes: 'Restore',
      run: () =>
        void act(async () => {
          await call('POST', '/restore', { tile: tile.id, version })
          await refresh()
          return `${shortOf(tile.id)} is back to version ${version}.`
        }),
    })

  const tile = chosen === null ? undefined : byId.get(chosen)
  const claim = tile?.claim
  const visitors = people.flatMap(({ name, agents, totals }) =>
    agents
      .map((agent, i) => ({ name, agent, totals: totals?.[i] }))
      .filter(({ agent }) => tileOf(agent) === chosen),
  )

  return (
    <main className="split">
      <TileMap
        {...{ area, rows, now, byId, people, moved, chosen }}
        tiles={tiles.tiles}
        me={me.name}
        onMove={setMoved}
        onChoose={(id) => setChosen(id === chosen ? null : id)}
      />
      <aside aria-label="Details">
        <div role="status">{done && <p className="done">{done}</p>}</div>
        {problem && <p role="alert">{problem}</p>}

        {chosen === null ? (
          <>
            <section>
              <h2>Work on the map</h2>
              <p>You need the latest release of the editor. It asks for the same token as this page.</p>
              <a className="download" href={RELEASES} target="_blank" rel="noreferrer">
                Download the app
              </a>
            </section>
            <Overview me={me} waiting={tiles.tiles.filter((t) => t.unconverted).length} />
          </>
        ) : (
          <section>
            <div className="title">
              <h2>
                {chosen === BASE ? 'Base' : shortOf(chosen)}{' '}
                {shortOf(chosen) !== chosen && <small>{chosen}</small>}
              </h2>
              <button type="button" className="quiet" onClick={() => setChosen(null)}>
                Close
              </button>
            </div>
            {chosen === BASE && <p>What belongs to the whole map: sky, sun and settings.</p>}
            <div className="state" style={claim ? colourOf(claim.by) : undefined}>
              <Sign kind={kindOf(tile, me.name)} />
              {claim ? (
                <div>
                  Claimed by <b>{claim.by === me.name ? 'you' : claim.by}</b> since {moment(claim.since)}. It
                  ends in {timeLeft(claim.until - now)}, or later while{' '}
                  {claim.by === me.name ? 'your' : 'their'} agents work.
                </div>
              ) : (
                <div>
                  {!tile?.version && 'Empty: nothing was published here yet.'}
                  {tile?.version && (tile.unconverted ? 'Nobody can claim it yet.' : 'Free.')}
                </div>
              )}
            </div>
            {tile?.unconverted && !tile.problem && (
              <p>
                It is still in the format of before. The server converts it by itself; until then nobody can work
                on it.
              </p>
            )}
            {tile?.problem && (
              <p role="alert">The server cannot convert it, so nobody can work on it: {tile.problem}</p>
            )}
            {claim?.note && <p className="note">{claim.note}</p>}
            {visitors.length > 0 && (
              <ul className="list" aria-label="Agents in this tile">
                {visitors.map(({ name, agent, totals }, i) => (
                  // Two agents of one person may have the same name.
                  // oxlint-disable-next-line react/no-array-index-key
                  <li key={i}>
                    {name}: <AgentLine agent={agent} totals={totals} onShow={show} />
                  </li>
                ))}
              </ul>
            )}
            {admin && claim && claim.by !== me.name && (
              <div className="actions">
                <button
                  type="button"
                  className="danger"
                  disabled={busy}
                  onClick={() => askToEnd(chosen, claim.by)}
                >
                  End claim
                </button>
              </div>
            )}
            {squareOf(chosen) && (
              <p>
                <a href={place(chosen)} target="_blank" rel="noreferrer">
                  Show this place on OpenStreetMap
                </a>
              </p>
            )}
            {tile && tile.version > 0 && (
              <History
                key={`${tile.id} ${tile.version}`}
                call={call}
                tile={tile}
                onRestore={admin ? (version) => askToRestore(tile, version) : undefined}
              />
            )}
          </section>
        )}
        <Everybody {...{ people, claims }} me={me.name} onChoose={setChosen} onShow={show} />
      </aside>
      {question && <Confirm question={question} onClose={() => setQuestion(null)} />}
    </main>
  )
}

function Overview({ me, waiting }: { me: Me; waiting: number }) {
  return (
    <section>
      <h2>All tiles</h2>
      {waiting > 0 && (
        <p>
          {count(waiting, 'tile')} {waiting === 1 ? 'is' : 'are'} still in the format of before. The server converts all
          tiles one by one; until then nobody can work on them.
        </p>
      )}
      <ul className="legend" aria-label="What the squares mean">
        <li>
          <i className="square free">
            <Sign kind="free" />
          </i>
          Free
        </li>
        {waiting > 0 && (
          <li>
            <i className="square waiting">
              <Sign kind="waiting" />
            </i>
            Waits for its conversion
          </li>
        )}
        <li>
          <i className="square yours" style={colourOf(me.name)}>
            <Sign kind="yours" />
          </i>
          Yours
        </li>
        <li>
          <i className="square taken">
            <Sign kind="taken" />
          </i>
          Somebody else’s, in their colour
        </li>
        <li>
          <i className="square empty" />
          Empty: no version yet
        </li>
        <li>
          <i className="square agents-sign">
            <i className="dot" />
          </i>
          An agent at work
        </li>
      </ul>
    </section>
  )
}

/** The middle of the tile on openstreetmap.org. */
function place(id: TileId): string {
  const { x, y } = squareOf(id) ?? { x: 0, y: 0 }
  const side = 2 ** 15
  const longitude = ((x + 0.5) / side) * 360 - 180
  const latitude = (Math.atan(Math.sinh(Math.PI * (1 - (2 * (y + 0.5)) / side))) * 180) / Math.PI
  return `https://www.openstreetmap.org/#map=16/${latitude.toFixed(5)}/${longitude.toFixed(5)}`
}
