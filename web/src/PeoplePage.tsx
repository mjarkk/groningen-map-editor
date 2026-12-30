import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { Activity, Legend, Numbers } from './Activity'
import { type Call, type Me, type NewToken, type Person, type PersonAt, type Role, sentence } from './api'
import { colourOf } from './colours'
import { day, moment } from './dates'
import { Confirm, Dialog, type Question } from './Dialog'
import { Icon } from './Icon'
import { timeLeft } from './logic'
import { useAction } from './useAction'

const ROLES: Record<Role, string> = {
  viewer: 'Viewer: looks and downloads',
  member: 'Member: also claims and publishes',
  admin: 'Admin: also manages people and claims',
}
const NAMES = Object.keys(ROLES) as Role[]

interface Props {
  call: Call
  me: Me
  /** Whose editor is open. */
  here: PersonAt[]
  now: number
}

export function PeoplePage({ call, me, here, now }: Props) {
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
  const minute = Math.floor(now / 60)
  useEffect(() => void load(), [load, minute])

  const active = people?.some((person) => person.days.length > 0)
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
      {people && people.length > 0 && (
        <>
          {active && <Legend />}
          <ul className="people">
            {people.map((person) => {
              const { name: who, last_seen: seen } = person
              const open = here.some((p) => p.name === who)
              const ago = seen ? `${timeLeft(Math.max(now - seen, 0))} ago` : 'never seen'
              const dates = `Since ${day(person.since)}. ${seen ? `Last seen ${moment(seen)}.` : 'Never seen.'}`
              return (
                <li key={who} className="person" style={colourOf(who)}>
                  <span className={open ? 'face here' : 'face'} aria-hidden="true">
                    {who.slice(0, 1).toUpperCase()}
                  </span>
                  <div className="name" title={dates}>
                    <b>{who}</b> {who === me.name && <small>you</small>}
                    <br />
                    <small>{open ? 'editor open' : ago}</small>
                  </div>
                  <Activity days={person.days} people={people} />
                  <div className="manage">
                    <select
                      aria-label={`Role of ${who}`}
                      value={person.role}
                      disabled={busy}
                      onChange={(e) => changeRole(person, e.target.value as Role)}
                    >
                      {NAMES.map((r) => (
                        <option key={r}>{r}</option>
                      ))}
                    </select>
                    <button
                      type="button"
                      title="New token"
                      aria-label={`New token for ${who}`}
                      disabled={busy}
                      onClick={() => askForToken(person)}
                    >
                      <Icon name="key" />
                    </button>
                    <button
                      type="button"
                      className="danger"
                      title="Remove"
                      aria-label={`Remove ${who}`}
                      disabled={busy}
                      onClick={() => askToRemove(person)}
                    >
                      <Icon name="bin" />
                    </button>
                  </div>
                </li>
              )
            })}
          </ul>
          {active && <Numbers people={people} />}
        </>
      )}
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
