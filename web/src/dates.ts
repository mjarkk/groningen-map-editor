const long = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium', timeStyle: 'short' })
const short = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium' })
const utc = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', timeZone: 'UTC' })

export const moment = (seconds: number): string => long.format(seconds * 1000)
export const day = (seconds: number): string => short.format(seconds * 1000)
/** Of a time that is the start of a day in UTC, which is still the day before in the west. */
export const utcDay = (seconds: number): string => utc.format(seconds * 1000)
