// The messages of the server. The same as in `shared/src/api.rs`.

export type Role = 'viewer' | 'member' | 'admin'
/** `16984-10641`, or `base` for what belongs to the whole map. */
export type TileId = string

export interface Me {
  name: string
  role: Role
  protocol: number
}

export interface Stored {
  sha256: string
  size: number
}

export interface Claim {
  tile: TileId
  by: string
  since: number
  until: number
  note?: string
}

export interface TileState {
  id: TileId
  version: number
  manifest: Stored | null
  by?: string
  at?: number
  note?: string
  claim: Claim | null
  /** It is in the format of before. Nobody can work on it until the server has converted it. */
  unconverted?: boolean
  /** Why the server cannot do that. Only admins hear the reason itself. */
  problem?: string
}

/** First and last column and row. */
export interface Area {
  x: [number, number]
  y: [number, number]
}

/** Row, first column, last column. */
export type Row = [number, number, number]

export interface Tiles {
  /** The rectangle around `rows`. */
  area: Area
  /** Which tiles may be claimed. */
  rows: Row[]
  now: number
  tiles: TileState[]
}

export interface Version {
  version: number
  manifest: Stored
  by: string
  at: number
  note: string
  restored_from?: number
  /** It has the content of that version, in the current format. */
  converted_from?: number
}

export interface Person {
  name: string
  role: Role
  since: number
  last_seen?: number
  /** The last 3 on which their agents worked or files went to or from them, newest first. */
  days: ActiveDay[]
}

export interface ActiveDay {
  /** Its start, in UTC. */
  day: number
  /** Versions of tiles, without those that were restored. */
  published: number
  /** Bytes. */
  downloaded: number
  uploaded: number
}

export interface NewToken {
  name: string
  role: Role
  token: string
}

/** Where an agent is at work, in coordinates of the map: x east, y north, metres. */
export interface AgentAt {
  name: string
  at: [number, number, number]
  /** From where it looks at that. */
  eye?: [number, number, number]
  /** Degrees from bottom to top. */
  fov?: number
  /** For a picture from straight above: metres from bottom to top. */
  above?: number
  doing: string
  /** Seconds since it last did something. */
  idle: number
}

/** What an agent did since its editor was started. */
export interface Totals {
  looks: number
  edits: number
}

export interface PersonAt {
  name: string
  agents: AgentAt[]
  /** Of each of `agents`, in the same order. Editors up to 0.1.1 do not tell it. */
  totals?: Totals[]
}

export interface Presence {
  /** Another number than before: time to ask for `/tiles` again. */
  changed: number
  now: number
  /** When the claims of everybody who has any will end. */
  until: Record<string, number>
  people: PersonAt[]
}

interface Failure {
  error: string
  code: string
}

/** The server said no, in a sentence for people. */
export class Refused extends Error {
  readonly code: string

  constructor({ error, code }: Failure) {
    super(error)
    this.code = code
  }
}

export type Call = <T>(method: string, path: string, body?: unknown) => Promise<T>

export function caller(token: string): Call {
  return async <T>(method: string, path: string, body?: unknown) => {
    let answer: Response
    try {
      answer = await fetch(`/api/v1${path}`, {
        method,
        headers: {
          authorization: `Bearer ${token}`,
          ...(body === undefined ? {} : { 'content-type': 'application/json' }),
        },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      })
    } catch {
      throw new Refused({ error: 'The server cannot be reached.', code: 'offline' })
    }
    // Something in between, such as the tunnel, does not answer in JSON.
    const content: unknown = await answer.json().catch(() => null)
    if (answer.ok && content !== null) return content as T
    const failure = content as Failure | null
    if (typeof failure?.error === 'string') throw new Refused(failure)
    throw new Refused({ error: `The server answered with ${answer.status}.`, code: 'failed' })
  }
}

export function sentence(problem: unknown): string {
  return problem instanceof Error ? problem.message : String(problem)
}
