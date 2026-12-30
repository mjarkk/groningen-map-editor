const PATHS = {
  tiles: 'M4 4h7v7H4z M13 4h7v7h-7z M4 13h7v7H4z M13 13h7v7h-7z',
  down: 'M12 4v11 M7 10.5l5 5 5-5 M5 20h14',
  up: 'M12 16V5 M7 9.5l5-5 5 5 M5 20h14',
  key: 'M12 15.5a4 4 0 1 1-8 0 4 4 0 1 1 8 0z M11 12.5L19.5 4 M16 7.5l3 3',
  bin: 'M5 7h14 M10 7V4h4v3 M7 7l1 13h8l1-13',
}

export function Icon({ name }: { name: keyof typeof PATHS }) {
  return (
    <svg className="icon" viewBox="0 0 24 24" aria-hidden="true">
      <path d={PATHS[name]} />
    </svg>
  )
}
