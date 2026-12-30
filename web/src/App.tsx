import { useCallback, useEffect, useMemo, useState } from 'react'
import { type Call, type Me, type Presence, Refused, type Tiles, caller, sentence } from './api'
import { AreaPage } from './AreaPage'
import { Login } from './Login'
import { withEnds } from './logic'
import { MapPage } from './MapPage'
import { PeoplePage } from './PeoplePage'

const KEPT = 'groningen-map-token'
const EVERY = 3_000
/** After something went wrong. */
const LATER = 10_000

export function App() {
  const [token, setToken] = useState(() => localStorage.getItem(KEPT))
  const [why, setWhy] = useState('')

  if (token === null) {
    const enter = (next: string) => {
      localStorage.setItem(KEPT, next)
      setWhy('')
      setToken(next)
    }
    return <Login problem={why} onToken={enter} />
  }
  const leave = (reason: string) => {
    localStorage.removeItem(KEPT)
    setWhy(reason)
    setToken(null)
  }
  return <Inside token={token} onLeave={leave} />
}

const PAGES = { map: 'Map', people: 'People', area: 'Area' }
type Page = keyof typeof PAGES

function Inside({ token, onLeave }: { token: string; onLeave: (reason: string) => void }) {
  const [me, setMe] = useState<Me | null>(null)
  const [loaded, setLoaded] = useState<Tiles | null>(null)
  const [presence, setPresence] = useState<Presence | null>(null)
  const [problem, setProblem] = useState('')
  const [page, setPage] = useState<Page>('map')

  const [call] = useState<Call>(() => {
    const send = caller(token)
    return async <T,>(method: string, path: string, body?: unknown) => {
      try {
        return await send<T>(method, path, body)
      } catch (e) {
        if (e instanceof Refused && e.code === 'no_access') onLeave(e.message)
        throw e
      }
    }
  })

  const load = useCallback(async () => {
    const [who, all] = await Promise.all([call<Me>('GET', '/me'), call<Tiles>('GET', '/tiles')])
    setMe(who)
    setLoaded(all)
  }, [call])
  const refresh = useCallback(() => load().catch((e: unknown) => setProblem(sentence(e))), [load])

  // Asks who is where. That also tells whether something about the tiles changed.
  const [round, setRound] = useState(0)
  useEffect(() => {
    let timer = 0
    let known: number | null = null
    let asking = false
    let over = false
    const ask = async () => {
      if (asking || over || document.visibilityState !== 'visible') return
      asking = true
      clearTimeout(timer)
      let pause = EVERY
      try {
        const answer = await call<Presence>('GET', '/presence')
        if (over) return
        setPresence(answer)
        if (answer.changed !== known) await load()
        known = answer.changed
        setProblem('')
      } catch (e) {
        setProblem(sentence(e))
        pause = LATER
      } finally {
        asking = false
      }
      if (!over) timer = window.setTimeout(() => void ask(), pause)
    }
    const look = () => void ask()
    look()
    document.addEventListener('visibilitychange', look)
    return () => {
      over = true
      clearTimeout(timer)
      document.removeEventListener('visibilitychange', look)
    }
  }, [call, load, round])

  const tiles = useMemo(
    () =>
      loaded && presence
        ? { ...loaded, now: presence.now, tiles: withEnds(loaded.tiles, presence.until) }
        : null,
    [loaded, presence],
  )
  const byId = useMemo(() => new Map(tiles?.tiles.map((t) => [t.id, t])), [tiles])

  if (!me || !tiles || !presence) {
    return (
      <main className="alone">
        <h1>Groningen map</h1>
        {problem ? (
          <>
            <p role="alert">{problem}</p>
            <p className="actions">
              <button type="button" onClick={() => setRound(round + 1)}>
                Try again
              </button>
              <button type="button" onClick={() => onLeave('')}>
                Log out
              </button>
            </p>
          </>
        ) : (
          <p role="status">Loading…</p>
        )}
      </main>
    )
  }

  // Who is no admin any more does not stay on their pages.
  const shown = me.role === 'admin' ? page : 'map'
  const common = { call, me, tiles, byId, people: presence.people, refresh }
  return (
    <>
      <header>
        <h1>Groningen map</h1>
        {me.role === 'admin' && (
          <nav aria-label="Pages">
            {(Object.keys(PAGES) as Page[]).map((name) => (
              <button
                type="button"
                key={name}
                aria-current={shown === name ? 'page' : undefined}
                onClick={() => setPage(name)}
              >
                {PAGES[name]}
              </button>
            ))}
          </nav>
        )}
        <span className="who">
          {me.name} <small>{me.role}</small>
        </span>
        <button type="button" className="quiet" onClick={() => onLeave('')}>
          Log out
        </button>
      </header>
      {problem && (
        <p role="alert" className="banner">
          {problem} What you see may be old.
        </p>
      )}
      {shown === 'map' && <MapPage {...common} />}
      {shown === 'people' && <PeoplePage call={call} me={me} />}
      {shown === 'area' && <AreaPage {...common} />}
    </>
  )
}
