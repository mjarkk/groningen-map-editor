// What agents say was written by other people: here it is only ever text.

import type { AgentAt, PersonAt, TileId, Totals } from './api'
import { colourOf } from './colours'
import { BASE, type Size, type Spot, type View, count, idOf, spotOf, timeLeft, wedge } from './logic'
import { metresOf, squareAt } from './place'

/** Pixels: a shorter look would not show its direction. */
const SHORTEST = 24
/** Of the side of a tile. */
const METRES = metresOf({ x: 16984, y: 10641 }).y - metresOf({ x: 16984, y: 10642 }).y
/** Seconds after which an agent is shown as idle. */
const IDLE = 60

export function tileOf(agent: AgentAt): TileId | null {
  const square = squareAt(agent.at[0], agent.at[1])
  return square && idOf({ x: Math.floor(square.x), y: Math.floor(square.y) })
}

interface Props {
  people: PersonAt[]
  view: View
  size: Size
  onChoose: (id: TileId) => void
}

const points = (spots: Spot[]) => spots.map(({ left, top }) => `${left},${top}`).join(' ')

/** Over the squares: a dot where each agent looks at, and from where. The list beside the map says it in words. */
export function Agents({ people, view, size, onChoose }: Props) {
  const agents = people.flatMap(({ name: person, agents: all }) =>
    all.flatMap((agent, i) => {
      const square = squareAt(agent.at[0], agent.at[1])
      const eye = agent.eye && squareAt(agent.eye[0], agent.eye[1])
      if (!square) return []
      const at = spotOf(view, size, square)
      const seen = eye ? wedge(spotOf(view, size, eye), at, agent.fov ?? 60, SHORTEST) : null
      const high = Math.min(((agent.above ?? 0) / METRES) * view.scale, 4000)
      return [{ key: `${person}/${i}`, person, agent, at, seen, high }]
    }),
  )
  return (
    <div className="agents" aria-hidden="true">
      <svg>
        {agents.map(({ key, person, at, seen, high }) => (
          <g key={key} className="person" style={colourOf(person)}>
            {seen && (
              <>
                <polygon points={points(seen)} />
                <line x1={seen[0].left} y1={seen[0].top} x2={at.left} y2={at.top} />
              </>
            )}
            {high > 0 && (
              <rect x={at.left - (high * 8) / 9} y={at.top - high / 2} width={(high * 16) / 9} height={high} />
            )}
          </g>
        ))}
      </svg>
      {agents.map(({ key, person, agent, at }) => (
        // The square under it does the same, and the keyboard reaches that one.
        // oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions
        <div
          key={key}
          className="agent person"
          style={{ ...colourOf(person), ...at }}
          onClick={() => {
            const tile = tileOf(agent)
            if (tile) onChoose(tile)
          }}
        >
          <i className={agent.idle >= IDLE ? 'dot idle' : 'dot'} />
          <span className="label">
            <b>
              <bdi>{agent.name || 'agent'}</bdi>
            </b>{' '}
            of <bdi>{person}</bdi>
            {agent.doing && <bdi className="doing">{agent.doing}</bdi>}
          </span>
        </div>
      ))}
    </div>
  )
}

interface LineProps {
  agent: AgentAt
  totals: Totals | undefined
  onShow: (agent: AgentAt) => void
}

/** An agent in a list: what it does and where, and how much it did. */
export function AgentLine({ agent, totals, onShow }: LineProps) {
  return (
    <>
      <button type="button" className="link" onClick={() => onShow(agent)}>
        <bdi>{agent.name || 'agent'}</bdi>
      </button>{' '}
      in {tileOf(agent) ?? 'no tile'}
      {agent.idle >= IDLE && `, idle for ${timeLeft(agent.idle)}`}
      {totals && `, ${count(totals.looks, 'look')} and ${count(totals.edits, 'edit')} in total`}
      {agent.doing && <bdi className="note">{agent.doing}</bdi>}
    </>
  )
}

interface ListProps {
  people: PersonAt[]
  /** Of everybody who has a claim: their tiles, and the seconds that these still last. */
  claims: ReadonlyMap<string, { tiles: TileId[]; left: number }>
  me: string
  onChoose: (id: TileId) => void
  onShow: (agent: AgentAt) => void
}

/** Everybody who is here or has a claim. */
export function Everybody({ people, claims, me, onChoose, onShow }: ListProps) {
  const here = new Map(people.map((p) => [p.name, p]))
  const names = [...new Set([...here.keys(), ...claims.keys()])].toSorted((a, b) => a.localeCompare(b))
  return (
    <section>
      <h2>Who works where</h2>
      {names.length === 0 && <p>Nobody has a claim or an open editor.</p>}
      <ul className="everybody">
        {names.map((name) => {
          const [person, claim] = [here.get(name), claims.get(name)]
          const agents = person?.agents
          return (
            <li key={name} className="person" style={colourOf(name)}>
              <div>
                <i className={agents ? 'dot' : 'dot idle'} /> <b>{name}</b>{' '}
                <small>
                  {name === me && 'you, '}
                  {agents ? 'editor open' : 'no editor open'}
                </small>
              </div>
              {claim && (
                <div>
                  Has{' '}
                  {claim.tiles.map((id, i) => (
                    <span key={id}>
                      {i > 0 && ', '}
                      <button type="button" className="link" onClick={() => onChoose(id)}>
                        {id === BASE ? 'base' : id}
                      </button>
                    </span>
                  ))}
                  , {timeLeft(claim.left)} left
                </div>
              )}
              {agents && agents.length > 0 && (
                <ul>
                  {agents.map((agent, i) => (
                    // Two agents of one person may have the same name.
                    // oxlint-disable-next-line react/no-array-index-key
                    <li key={i}>
                      <AgentLine agent={agent} totals={person?.totals?.[i]} onShow={onShow} />
                    </li>
                  ))}
                </ul>
              )}
            </li>
          )
        })}
      </ul>
    </section>
  )
}
