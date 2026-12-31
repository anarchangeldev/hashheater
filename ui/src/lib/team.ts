// Whose team gets the Folding@home points. The core knows one number:
// none given = the HashHeater team, 0 = no team.

import { HASHHEATER_TEAM } from './api'

export type TeamChoice = 'hashheater' | 'none' | 'other'

export const choiceOf = (team: number | null): TeamChoice =>
  team === 0 ? 'none' : team === null || team === HASHHEATER_TEAM ? 'hashheater' : 'other'

/** The number to save; "another team" without its number yet changes nothing. */
export function teamFor(choice: TeamChoice, typed: number | null, saved: number | null): number | null {
  if (choice === 'other') {
    if (typed !== null && !Number.isInteger(typed)) throw new Error('The team is a whole number.')
    return typed ?? saved
  }
  return choice === 'none' ? 0 : null
}
