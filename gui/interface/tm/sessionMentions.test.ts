import { strict as assert } from 'node:assert'
import { test } from 'bun:test'
import { linkifyMentions, sessionMentionLink } from './sessionMentions'

const sessions = [{ id: 's-alice', slug: 'alice', live: true }]
const aliceLink = `[@alice](${sessionMentionLink}s-alice)`

test('linkifyMentions strips unescaped bold delimiters around @mentions', () => {
  assert.equal(linkifyMentions('ping **@alice** now', sessions), `ping ${aliceLink} now`)
  assert.equal(linkifyMentions('ping \\\\**@alice** now', sessions), `ping \\\\${aliceLink} now`)
  assert.equal(linkifyMentions('ping ***@alice*** now', sessions), `ping *${aliceLink}* now`)
})

test('linkifyMentions keeps escaped opening bold delimiters intact so backslash does not escape [', () => {
  assert.equal(linkifyMentions('\\**@alice**', sessions), `\\**${aliceLink}**`)
  assert.equal(linkifyMentions('\\\\\\**@alice**', sessions), `\\\\\\**${aliceLink}**`)
  assert.equal(linkifyMentions('code `**@alice**` stays literal', sessions), 'code `**@alice**` stays literal')
})
