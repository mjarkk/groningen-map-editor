import { useState } from 'react'
import { sentence } from './api'

/** Runs one request at a time and keeps what came of it, to be shown. */
export function useAction() {
  const [busy, setBusy] = useState(false)
  const [done, setDone] = useState('')
  const [problem, setProblem] = useState('')

  const act = async (work: () => Promise<string>) => {
    setBusy(true)
    setDone('')
    setProblem('')
    try {
      setDone(await work())
    } catch (e) {
      setProblem(sentence(e))
    }
    setBusy(false)
  }
  return { busy, done, problem, act }
}
