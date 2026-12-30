import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { type Call, type Me, type NewToken, type Person, type Role, sentence } from './api'
import { day, moment } from './dates'
import { Confirm, Dialog, type Question } from './Dialog'
import { useAction } from './useAction'

const ROLES: Record<Role, string> = {
  viewer: 'Viewer: looks and downloads',
  member: 'Member: also claims and publishes',
  admin: 'Admin: also manages people, claims and the area',
}
const NAMES = Object.keys(ROLES) as Role[]

export function PeoplePage({ call, me }: { call: Call; me: Me }) {
  const [people, setPeople] = useState<Person[] | null>(null)
  const [missing, setMissing] = useState('')
  const [fresh, setFresh] = useState<NewToken | null>(null)
  const [question, setQuestion] = useState<Question | null>(null)
  const [name, setName] = useState('')
  const [role, setRole] = useState<Role>('member')
  const { busy, done, problem, act } = useAction()

  const load = useCallback(
    () =>
      call<{ people: Person[] }>('GET', '/people').then(
        (answer) => {
          setPeople(answer.people)
          setMissing('')
        },
        (e: unknown) => setMissing(sentence(e)),
      ),
    [call],
  )
  useEffect(() => void load(), [load])

  const at = (person: Person) => `/people/${encodeURIComponent(person.name)}`
  const add = (event: FormEvent) => {
    event.preventDefault()
    void act(async () => {
      setFresh(await call<NewToken>('POST', '/people', { name: name.trim(), role }))
      setName('')
      await load()
      return `Added ${name.trim()}.`
    })
  }
  const changeRole = (person: Person, next: Role) =>
    void act(async () => {
      await call('PUT', at(person), { role: next })
      await load()
      return `${person.name} is ${next} now.`
    })
  const askForToken = (person: Person) =>
    setQuestion({
      title: `Make a new token for ${person.name}?`,
      text: 'The one they have now stops working at once. Their claims stay.',
      yes: 'Make new token',
      run: () =>
        void act(async () => {
          setFresh(await call<NewToken>('POST', `${at(person)}/token`))
          return `${person.name} has a new token.`
        }),
    })
  const askToRemove = (person: Person) =>
    setQuestion({
      title: `Remove ${person.name}?`,
      text: 'Their token stops working and their claims end. What they published stays.',
      yes: 'Remove',
      run: () =>
        void act(async () => {
          await call('DELETE', at(person))
          await load()
          return `Removed ${person.name}.`
        }),
    })

  return (
    <main className="page">
      <h2>People</h2>
      <div role="status">{done && <p className="done">{done}</p>}</div>
      {(problem || missing) && <p role="alert">{problem || missing}</p>}

      <form onSubmit={add} className="row">
        <div>
          <label htmlFor="name">Name</label>
          <input
            id="name"
            required
            maxLength={32}
            pattern="[A-Za-z0-9._\-]+"
            title="Letters, digits, - _ and dots"
            autoComplete="off"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </div>
        <div>
          <label htmlFor="role">Role</label>
          <select id="role" value={role} onChange={(e) => setRole(e.target.value as Role)}>
            {NAMES.map((r) => (
              <option key={r} value={r}>
                {ROLES[r]}
              </option>
            ))}
          </select>
        </div>
        <button type="submit" className="main" disabled={busy}>
          Add person
        </button>
      </form>

      {people?.length === 0 && <p>Nobody has access yet except the owner.</p>}
      <ul className="people">
        {people?.map((person) => (
          <li key={person.name}>
            <div className="name">
              <b>{person.name}</b> {person.name === me.name && <small>you</small>}
              <div>
                Since {day(person.since)}.{' '}
                {person.last_seen ? `Last seen ${moment(person.last_seen)}.` : 'Never seen.'}
              </div>
            </div>
            <select
              aria-label={`Role of ${person.name}`}
              value={person.role}
              disabled={busy}
              onChange={(e) => changeRole(person, e.target.value as Role)}
            >
              {NAMES.map((r) => (
                <option key={r}>{r}</option>
              ))}
            </select>
            <button type="button" disabled={busy} onClick={() => askForToken(person)}>
              New token<span className="hidden"> for {person.name}</span>
            </button>
            <button type="button" className="danger" disabled={busy} onClick={() => askToRemove(person)}>
              Remove<span className="hidden"> {person.name}</span>
            </button>
          </li>
        ))}
      </ul>
      {fresh && <Fresh token={fresh} onClose={() => setFresh(null)} />}
      {question && <Confirm question={question} onClose={() => setQuestion(null)} />}
    </main>
  )
}

function Fresh({ token: { name, token }, onClose }: { token: NewToken; onClose: () => void }) {
  const [copied, setCopied] = useState('')
  const copy = () =>
    navigator.clipboard.writeText(token).then(
      () => setCopied('Copied.'),
      () => setCopied('This browser does not allow it. Select the token and copy it.'),
    )
  return (
    <Dialog title={`The token of ${name}`} onClose={onClose}>
      <p>Send it to {name} in private. It is shown only now; if it gets lost, make a new one.</p>
      <p>
        <code className="token">{token}</code>
      </p>
      <p role="status">{copied}</p>
      <p className="actions">
        <button type="button" className="main" onClick={() => void copy()}>
          Copy
        </button>
        <button type="button" onClick={onClose}>
          Close
        </button>
      </p>
    </Dialog>
  )
}
