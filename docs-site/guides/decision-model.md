---
title: Set up a decision model
description: Fill in new chats by voice, send channel messages to the right agent, and ask multiple-choice questions from your scripts.
order: 8.5
---

A decision model answers multiple-choice questions in under a second. It gets a situation and a list of choices, picks one and says how sure it is. With one set up, Team Machine uses it in New Chat, in Slack and Telegram channels, and in your own scripts.

## Choose a model

Save the provider's API key in a private file, then name the model in `fleet.ts`.

```ts
// ~/.team-machine/config/fleet.ts
export default defineFleet({
  settings: {
    decision_model: {
      model: 'cloudflare/clef',
      account: '<your Cloudflare account id>',
      key_file: '~/.team-machine/decision-model.key',
    },
  },
})
```

| `model` | Needs |
| --- | --- |
| `cloudflare/clef` | `account` and a Cloudflare API token that can run Workers AI |
| `cloudflare/jev` | `account` and a Cloudflare API token that can run Workers AI |
| `openrouter/jev` | an OpenRouter API key |

The key file stays on each machine and does not sync, so add it on every machine that should use the model. **Settings › Models › Decision model** shows which model is set and asks it a test question.

The questions and the text being decided go to the provider. In New Chat that is what you said and the names of your projects, machines and models. In a channel it is the message.

## Say the options in New Chat

New Chat gets a second microphone, beside the project and machine on Mac and web and at the top of the sheet on iPhone. Tap it, say what you want ("a large model on the studio in a new worktree"), then tap it again. The options you named fill in and the others stay as they were. The chat starts when you send it.

The microphone that writes your message works as before.

## Route a channel's messages

Name the file after the messenger account from [Connect Slack or Telegram](/guides/connect-a-messenger). `session` is who normally hears the channel, and `routes` lists the other agents or sessions with what each one handles.

```ts
// ~/.team-machine/config/channels/work.ts
import { defineChannel } from 'team-machine'

export default defineChannel({
  kind: 'slack',
  session: 'helper',
  routes: {
    'web-bot': 'the website and docs',
    'app-bot': 'the iPhone and Mac apps',
  },
})
```

A message that fits none of the routes goes to `session`, and so does every message while the model is unavailable. Replies in a Slack thread stay with whoever got its first message. In Telegram each message is routed separately. Slack channels bound to their own agent are not routed.

### Decide with your own function

Set `route` instead of `routes` to decide each message yourself. Return the agent, session or slug that hears it, or `null` for nobody.

```ts
// ~/.team-machine/config/channels/work.ts
import { defineChannel } from 'team-machine'

export default defineChannel({
  kind: 'slack',
  session: 'helper',
  route: async (ctx, message) => {
    if (message.holder) return message.holder
    const { ask } = await ctx.decide({
      state: { text: message.text, recent: message.recent },
      questions: { ask: { type: 'yes_no', ask: 'Does this want the agent to do something?' } },
    })
    return ask.yes > 0.4 || message.mentionsBot ? 'web-bot' : null
  },
})
```

`ctx.decide` needs a decision model. A function that does not call it works without one.

| `message` field | What it is |
| --- | --- |
| `channel`, `thread`, `author` | where it was said, and the messenger's id for who said it |
| `text` | what they wrote |
| `files` | names of its attachments |
| `mentionsBot` | it tags the bot, or was sent to it privately |
| `holder` | who was last chosen in this thread |
| `recent` | up to six earlier messages, oldest first, each with `author`, `text` and `secondsBefore`. The bot's own have the author `bot` |

In Slack the chosen agent can be on any of your machines. It gets the message and its files (up to 1 GB each), and can reply only in that thread. Files need the `files:read` bot scope. In Telegram the agent must be on the machine that runs the messenger, messages are text only, and `recent` holds only what reached the bot.

If the function fails, takes longer than 15 seconds, or names someone who is not running, `session` hears the message. It gets no files when the function failed. A paused or stopped agent counts as not running, and an agent that starts on demand is started. Slack channels bound to their own agent do not use the function.

## Ask from a script

Rules, schedules, events and scripts can call `ctx.decide`.

```ts
const { owner, urgent } = await ctx.decide({
  state: { report },
  questions: {
    owner: { type: 'choice', ask: 'Who owns this?', options: { web: 'the website', app: 'the apps' } },
    urgent: { type: 'yes_no', ask: 'Does this need someone today?' },
  },
})
// owner.choice, owner.confidence, urgent.yes
```

`confidence` and `yes` run from 0 to 1. Each model has its own scale, so try a few real examples before choosing a cutoff.

## Answer with your own code

`rules/decision-model.ts` receives every question in the model's place. Use it to call another model or to settle some questions yourself. An answer that is not one of the offered choices is refused.

```ts
// ~/.team-machine/config/rules/decision-model.ts
import { defineRule } from 'team-machine'

export default defineRule<'decision-model'>(async (ctx, { use, state, questions }) => {
  return askMyModel(state, questions)
})
```

`use` says what is asking: `new-chat`, `channel`, `check` for the Settings test, or `script`.
