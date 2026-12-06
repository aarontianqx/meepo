// How a bot speaker is named in a transcript.

/** The speaker name of a bot, marked so the model never takes its message for a person's or its own. */
export function botAuthorName(name: string): string {
  return `${name} (bot)`;
}
