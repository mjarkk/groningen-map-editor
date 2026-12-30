import { type FormEvent, useState } from 'react'

interface Props {
  problem: string
  onToken: (token: string) => void
}

export function Login({ problem, onToken }: Props) {
  const [token, setToken] = useState('')
  const enter = (event: FormEvent) => {
    event.preventDefault()
    if (token.trim()) onToken(token.trim())
  }
  return (
    <main className="alone">
      <h1>Groningen map</h1>
      <p>Who works on which part of the map.</p>
      <form onSubmit={enter}>
        <label htmlFor="token">Your token</label>
        <input
          id="token"
          type="password"
          autoComplete="current-password"
          spellCheck={false}
          required
          value={token}
          onChange={(e) => setToken(e.target.value)}
          aria-describedby="token-help"
        />
        <small id="token-help">
          You get it from an admin. It starts with gme_ and stays in this browser until you log out.
        </small>
        {problem && <p role="alert">{problem}</p>}
        <button type="submit" className="main">
          Log in
        </button>
      </form>
    </main>
  )
}
