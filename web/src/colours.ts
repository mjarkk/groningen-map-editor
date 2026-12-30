// Greens are left out: those are for free tiles.
const HUES = [257, 44, 320, 86, 215, 2, 278, 65, 341, 236, 23, 299]

/**
 * Gives everybody a colour. It follows from the name, so that most people have the same one on every screen, but two names get
 * one colour only when all are in use. Who has a colour keeps it.
 */
export class Colours {
  private readonly given = new Map<string, number>()

  hueOf(name: string): number {
    const known = this.given.get(name)
    if (known !== undefined) return known
    let hash = 2166136261
    for (const sign of name) hash = Math.imul(hash ^ (sign.codePointAt(0) ?? 0), 16777619) >>> 0
    const own = hash % HUES.length
    const order = [...HUES.slice(own), ...HUES.slice(0, own)]
    const used = new Set(this.given.values())
    const hue = order.find((h) => !used.has(h)) ?? order[0] ?? 0
    this.given.set(name, hue)
    return hue
  }
}

const colours = new Colours()

/** For `style`: what is inside may use the colour of this person. */
export const colourOf = (name: string) => ({ ['--hue' as string]: colours.hueOf(name) })
