-- Private chats that used /register. Chats in TELEGRAM_ALLOWED_CHAT_IDS need no row.
CREATE TABLE bot_users (
  chat_id       bigint      PRIMARY KEY,
  username      text,
  display_name  text,
  registered_at timestamptz NOT NULL DEFAULT now()
);
