import { useEffect, useState } from 'react'
import { type Call, type TileState, type Version, sentence } from './api'
import { moment } from './dates'

interface Props {
  call: Call
  tile: TileState
  onRestore?: ((version: Version) => void) | undefined
}

/** Of one version of a tile: mount it again when there is a newer one. */
export function History({ call, tile: { id, version }, onRestore }: Props) {
  const [versions, setVersions] = useState<Version[] | null>(null)
  const [problem, setProblem] = useState('')

  useEffect(() => {
    let current = true
    call<{ versions: Version[] }>('GET', `/tiles/${id}/versions`).then(
      (answer) => {
        if (!current) return
        setVersions(answer.versions)
        setProblem('')
      },
      (e: unknown) => current && setProblem(sentence(e)),
    )
    return () => {
      current = false
    }
  }, [call, id])

  return (
    <section>
      <h3>History</h3>
      {problem && <p role="alert">{problem}</p>}
      {!versions && !problem && <p>Loading…</p>}
      <ol className="history">
        {versions?.map((v) => (
          <li key={v.version}>
            <div>
              <b>Version {v.version}</b> {v.version === version && <small>current</small>}
            </div>
            <div>
              {v.by}, {moment(v.at)}
            </div>
            {v.converted_from !== undefined && (
              <small>The same as version {v.converted_from}, in the current format</small>
            )}
            {v.note && <p className="note">{v.note}</p>}
            {onRestore && v.version !== version && (
              <button
                type="button"
                aria-label={`Restore version ${v.version}`}
                onClick={() => onRestore(v)}
              >
                Restore
              </button>
            )}
          </li>
        ))}
      </ol>
    </section>
  )
}
