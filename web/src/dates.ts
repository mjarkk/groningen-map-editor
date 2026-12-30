const long = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium', timeStyle: 'short' })
const short = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium' })

export const moment = (seconds: number): string => long.format(seconds * 1000)
export const day = (seconds: number): string => short.format(seconds * 1000)
