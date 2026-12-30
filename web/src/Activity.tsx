import type { ActiveDay, Person } from './api'
import { utcDay } from './dates'
import { Icon } from './Icon'
import { amount } from './logic'

const MEASURES = [
  { of: 'published', title: 'Tile updates', icon: 'tiles', say: String },
  { of: 'downloaded', title: 'Downloaded', icon: 'down', say: amount },
  { of: 'uploaded', title: 'Uploaded', icon: 'up', say: amount },
] as const
type Measure = (typeof MEASURES)[number]

export function Legend() {
  return (
    <div className="measures">
      <small>Last 3 active days</small>
      {MEASURES.map(({ of, title, icon }) => (
        <span key={of}>
          <Icon name={icon} /> {title}
        </span>
      ))}
    </div>
  )
}

/** `people` is everybody, so that a column is as high as an equal one of somebody else. */
export function Activity({ days, people }: { days: ActiveDay[]; people: Person[] }) {
  if (days.length === 0) return <small className="charts none">Not active yet</small>
  return (
    <div className="charts">
      {MEASURES.map((measure) => {
        const most = Math.max(...people.flatMap((p) => p.days.map((d) => d[measure.of])))
        return <Columns key={measure.of} measure={measure} days={days.toReversed()} most={most} />
      })}
    </div>
  )
}

function Columns({ measure, days, most }: { measure: Measure; days: ActiveDay[]; most: number }) {
  const { of, title, icon, say } = measure
  const total = say(days.reduce((sum, day) => sum + day[of], 0))
  const each = days.map((day) => `${utcDay(day.day)} ${say(day[of])}`).join(', ')
  return (
    <div className="chart" role="img" aria-label={`${title}: ${total}. ${each}.`}>
      <div className="total">
        <Icon name={icon} /> {total}
      </div>
      <div className="columns">
        {days.map((day) => (
          <div className="column" key={day.day}>
            <div className="plot">
              {day[of] > 0 && <i style={{ height: `${(day[of] / most) * 100}%` }} />}
            </div>
            <small>{utcDay(day.day)}</small>
            <span className="tip">
              <b>{say(day[of])}</b> {utcDay(day.day)}
            </span>
          </div>
        ))}
      </div>
    </div>
  )
}

export function Numbers({ people }: { people: Person[] }) {
  return (
    <details>
      <summary>As a table</summary>
      <table>
        <thead>
          <tr>
            <th scope="col">Name</th>
            <th scope="col">Day</th>
            {MEASURES.map(({ of, title }) => (
              <th scope="col" key={of}>
                {title}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {people.flatMap(({ name, days }) =>
            days.map((day) => (
              <tr key={`${name} ${day.day}`}>
                <th scope="row">{name}</th>
                <td>{utcDay(day.day)}</td>
                {MEASURES.map(({ of, say }) => (
                  <td key={of}>{say(day[of])}</td>
                ))}
              </tr>
            )),
          )}
        </tbody>
      </table>
    </details>
  )
}
