---
title: Connect Slack or Telegram
description: Send messages to a Team Machine session from Slack or Telegram.
order: 8
---

Run the commands on the machine hosting your session. Use `tm list` to find a live session. To keep the bot connected when the session is replaced, bind it to a configured agent such as `global:research`.

## Telegram

Create a dedicated bot with [BotFather](https://core.telegram.org/bots/features#botfather). Connect each bot on one machine. When moving a bot, remove its account on the previous machine first. Save the token in a private file and start pairing.

```sh
tm setup messenger add-telegram --session work --token-stdin < telegram-token.txt
```

Open the pairing link printed in your terminal and tap **Start** in Telegram, then run the `tm setup messenger confirm-telegram` command it prints. To pair in a private group, send the printed group command there before confirming. Team Machine records the account and chat that sent the pairing message.

Send a message to the bot. In a group, reply to the bot or address it by username. Telegram's [group privacy setting](https://core.telegram.org/bots/faq#what-messages-will-my-bot-get) decides which group messages the bot receives. The agent replies in the same chat by starting its response with `@user`.

## Slack

Create an app from this manifest in your Slack workspace and install it. Copy the bot token from **OAuth & Permissions**. Under **Basic Information**, generate an app-level token with the `connections:write` scope. The bot connects over [Socket Mode](https://docs.slack.dev/apis/events-api/using-socket-mode/).

```yaml
display_information:
  name: Team Machine
features:
  bot_user:
    display_name: Team Machine
oauth_config:
  scopes:
    bot: [chat:write, channels:history, groups:history]
settings:
  event_subscriptions:
    bot_events: [message.channels, message.groups]
  socket_mode_enabled: true
```

Save the two tokens in a private JSON file with the keys `botToken` and `appToken`, then connect the bot.

```sh
tm setup messenger add-slack work --session global:research --tokens-stdin < slack-tokens.json
```

Invite the bot to a channel. It forwards every message there to the bound session, so invite it only where everyone may talk to that agent. The agent replies in the original thread with `tm app messenger post`, using the route included in the delivered message.

For a private Slack bot, add `im:history`, `im:write`, and `files:write` to the bot scopes, and `message.im` to the bot events. Under **App Home**, enable the **Messages Tab** and allow messages there. Under **Interactivity & Shortcuts**, turn on **Interactivity** to receive button clicks over Socket Mode. Reinstall the app if you changed its scopes. Copy your Slack member ID from your profile and add the bot with `--owner`.

```sh
tm setup messenger add-slack my-slack --session work --owner U0123456789 --tokens-stdin < slack-tokens.json
```

Open the app's **Messages** tab to chat with the session. Use a separate bot for partner channels. See [Slack App Home setup](https://docs.slack.dev/surfaces/app-home/).

## Answer questions and open shares

The bot sends new questions and shares from its bound session to your direct message. Tap an option to answer that question, or reply with the number or name of an option on the latest open question in that chat. If the question has no options, start your reply with `Answer:`.

URL shares arrive as links. Files up to 20 MB arrive as attachments. Use Team Machine for folders, larger files, and requests for a secret. In a Slack channel or Telegram group, the bot forwards chat messages and replies only.

## Check or change the connection

```sh
tm app messenger status
tm app messenger list
tm app messenger bind work global:research
tm app messenger remove work
```

`tm app messenger list` shows the account ID Team Machine assigned to a Telegram bot. `tm app messenger status` shows connection errors and how many messages are waiting for retry. If it reports nothing, check `tm daemon status`.
