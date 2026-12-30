import { expect, test } from 'vitest'
import { Colours } from './colours'

test('everybody keeps a colour of their own', () => {
  const colours = new Colours()
  const names = Array.from({ length: 12 }, (_, i) => `person-${i}`)
  const hues = names.map((name) => colours.hueOf(name))
  expect(new Set(hues).size).toBe(12)
  expect(names.map((name) => colours.hueOf(name))).toEqual(hues)
  expect(hues).toContain(colours.hueOf('one too many'))
})

test('a colour follows from the name', () => {
  expect(new Colours().hueOf('kim')).toBe(new Colours().hueOf('kim'))
})
