CREATE TABLE deliveries (
  mode            text        NOT NULL CHECK (mode IN ('dry_run', 'live')),
  chat_id         bigint      NOT NULL,
  idempotency_key text        NOT NULL,
  status          text        NOT NULL CHECK (status IN ('sending', 'delivered', 'unknown')),
  -- State to restore if a forced resend is rejected. NULL for a first attempt.
  prior_status    text        CHECK (prior_status IN ('delivered', 'unknown')),
  message_id      bigint,
  -- Identifies the attempt, so a late result cannot overwrite a newer one.
  claim_id        uuid        NOT NULL,
  claimed_at      timestamptz NOT NULL,
  delivered_at    timestamptz,
  PRIMARY KEY (mode, chat_id, idempotency_key)
);

CREATE TABLE processed_updates (
  update_id   bigint      PRIMARY KEY,
  received_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE inbox (
  update_id         bigint      PRIMARY KEY,
  chat_id           bigint      NOT NULL,
  message_id        bigint      NOT NULL,
  message_thread_id bigint,
  sender_id         bigint,
  sender_name       text,
  text              text        NOT NULL,
  sent_at           timestamptz NOT NULL,
  acked_at          timestamptz
);
