# Register the Telegram bot

The service runs in `dry_run` mode until it has a token, so do this only when you want to post for real.

## Create the bot

1. In Telegram, open [@BotFather](https://t.me/BotFather) and send `/newbot`. Choose a display name and a username that ends in `bot`.
2. BotFather replies with a token such as `123456789:AA...`. Anyone who has it controls the bot, so store it only as `TELEGRAM_BOT_TOKEN` in the deployment's Secret. If it is ever exposed, for example in a chat or a commit, send `/revoke` to BotFather and use the new token.

Do not use `/setcommands`. The service sets the command menu at every start in `live` mode, and `webhook set` does too, so anything entered there is replaced.

## Find the chat ID

Users can `/register` by themselves in a private chat with the bot. `TELEGRAM_ALLOWED_CHAT_IDS` is for the owner's chats, which need no registration and whose messages the agent sees as `allowlisted`, and for groups and channels, which cannot register.

1. Send the bot a message, or add it to the group or channel. In a channel it must be an administrator that can post messages.
2. Before the webhook is set, read the chat ID from `getUpdates`. This prompts for the token, so it stays out of your shell history:

   ```bash
   read -rs TOKEN
   curl -s "https://api.telegram.org/bot$TOKEN/getUpdates" | jq '.result[] | (.message // .channel_post // .my_chat_member).chat | {id, title, username}'
   unset TOKEN
   ```

   Group and channel IDs are negative, for example `-1001234567890`.

## Configure and check

1. Generate the webhook secret with `openssl rand -hex 32` and store it as `TELEGRAM_WEBHOOK_SECRET`.
2. Set `TELEGRAM_BOT_TOKEN`, and optionally `TELEGRAM_ALLOWED_CHAT_IDS` and `TELEGRAM_CHAT_ID`. The service switches to `live` mode when the token is set, unless `DRY_RUN=true`.
3. With the same environment, run:

   ```bash
   vietcalendar-bot check
   vietcalendar-bot webhook set https://<public-host>/telegram/webhook
   vietcalendar-bot webhook info
   ```

`webhook info` shows `pending_update_count` and `last_error_message`, which explain most delivery problems. `vietcalendar-bot webhook delete` stops updates, and `getUpdates` works again only after that.

Send `/start` to the bot to see its commands. An open chat can take a while to show a changed menu.

## Groups

By default a bot in a group sees only commands and replies to its own messages. To collect every message in the inbox, send `/setprivacy` to BotFather, choose `Disable`, and add the bot to the group again.
