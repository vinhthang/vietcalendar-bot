//! Every SQL statement: the delivery ledger, processed updates, and the inbox.
//!
//! All times come from the database clock, so replicas and restarts agree.

use std::time::Duration;

use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::Secret;
use crate::error::AppError;
use crate::models::{DeliveryState, DeliveryStatusResponse, InboxItem, InboxResponse, Mode};

pub const INBOX_CAPACITY: i64 = 100;
/// Covers the pool's 3-second wait for a connection plus the statements.
const OPERATION_LIMIT: Duration = Duration::from_secs(5);
/// Added to the above when a claim fails, so it is kept short.
const UNDO_LIMIT: Duration = Duration::from_secs(2);
const STARTUP_LIMIT: Duration = Duration::from_secs(10);
/// Another session can hold a lock that the migrations need.
const MIGRATION_LIMIT: Duration = Duration::from_secs(30);
const STARTUP_RETRY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryKey {
    pub mode: Mode,
    pub chat_id: i64,
    pub key: String,
}

/// Permission to make one Telegram request for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    delivery: DeliveryKey,
    id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed(Claim),
    InProgress,
    AlreadyDelivered { message_id: i64 },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub update_id: i64,
    pub chat_id: i64,
    pub message_id: i64,
    pub message_thread_id: Option<i64>,
    pub sender_id: Option<i64>,
    pub sender_name: Option<String>,
    pub text: String,
    pub sent_at: OffsetDateTime,
}

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Waits for the database, which may still be starting, and applies the
    /// migrations. Errors name `DATABASE_URL` but never contain its value.
    pub async fn connect(url: &Secret) -> Result<Self, String> {
        let options: PgConnectOptions = url
            .expose()
            .parse()
            .map_err(|_| "DATABASE_URL is not a valid PostgreSQL URL")?;
        let mut reason = "no answer".to_owned();
        // The pool would hide the cause behind its own timeout.
        let connected = tokio::time::timeout(STARTUP_LIMIT, async {
            while let Err(error) = PgConnection::connect_with(&options).await {
                reason = error.to_string();
                tokio::time::sleep(STARTUP_RETRY).await;
            }
        });
        if connected.await.is_err() {
            return Err(format!(
                "the database in DATABASE_URL is not reachable: {reason}"
            ));
        }
        let store = Self::new(Self::pool_options().connect_lazy_with(options));
        store.prepare(MIGRATION_LIMIT).await?;
        Ok(store)
    }

    async fn prepare(&self, limit: Duration) -> Result<(), String> {
        let reason = match tokio::time::timeout(limit, self.migrate()).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the migrations did not finish in time".to_owned(),
        };
        Err(format!(
            "cannot prepare the database in DATABASE_URL: {reason}"
        ))
    }

    /// The pool settings `serve` uses. Broken connections are replaced on demand.
    pub fn pool_options() -> PgPoolOptions {
        PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(3))
    }

    pub async fn migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        sqlx::migrate!().run(&self.pool).await
    }

    pub async fn claim(
        &self,
        delivery: DeliveryKey,
        force: bool,
    ) -> Result<ClaimOutcome, AppError> {
        let id = Uuid::new_v4();
        let claiming = self.try_claim(delivery.clone(), id, force);
        let outcome = bounded("claim delivery", claiming).await;
        if outcome.is_err() {
            // The claim may be committed with only the answer lost. Nobody will
            // use it, and it would block the key. If this fails too, the key
            // reads as `unknown` after 60 seconds.
            let unused = Claim { delivery, id };
            let undone = tokio::time::timeout(UNDO_LIMIT, self.release(&unused)).await;
            if !matches!(undone, Ok(Ok(_))) {
                tracing::warn!("could not check for an unused claim");
            }
        }
        outcome
    }

    async fn try_claim(
        &self,
        delivery: DeliveryKey,
        id: Uuid,
        force: bool,
    ) -> Result<ClaimOutcome, sqlx::Error> {
        loop {
            let mut tx = self.pool.begin().await?;
            let inserted = sqlx::query(
                "INSERT INTO deliveries \
                   (mode, chat_id, idempotency_key, status, claim_id, claimed_at) \
                 VALUES ($1, $2, $3, 'sending', $4, clock_timestamp()) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(delivery.mode.as_str())
            .bind(delivery.chat_id)
            .bind(&delivery.key)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 1 {
                tx.commit().await?;
                return Ok(ClaimOutcome::Claimed(Claim { delivery, id }));
            }

            let existing: Option<Row> = sqlx::query_as(
                "SELECT status, claimed_at < clock_timestamp() - interval '60 seconds' AS expired, \
                   message_id, delivered_at \
                 FROM deliveries WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3 \
                 FOR UPDATE",
            )
            .bind(delivery.mode.as_str())
            .bind(delivery.chat_id)
            .bind(&delivery.key)
            .fetch_optional(&mut *tx)
            .await?;
            // The row can be released between the two statements. Try again.
            let Some(row) = existing else { continue };

            let prior = match (row.state(), row.message_id) {
                (DeliveryState::Sending, _) => return Ok(ClaimOutcome::InProgress),
                (DeliveryState::Delivered, Some(message_id)) if !force => {
                    return Ok(ClaimOutcome::AlreadyDelivered { message_id });
                }
                _ if !force => return Ok(ClaimOutcome::Unknown),
                (DeliveryState::Delivered, _) => "delivered",
                _ => "unknown",
            };
            sqlx::query(
                "UPDATE deliveries SET status = 'sending', prior_status = $4, \
                   claim_id = $5, claimed_at = clock_timestamp() \
                 WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3",
            )
            .bind(delivery.mode.as_str())
            .bind(delivery.chat_id)
            .bind(&delivery.key)
            .bind(prior)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(ClaimOutcome::Claimed(Claim { delivery, id }));
        }
    }

    /// Records that Telegram accepted the message. Returns `false` if a newer
    /// claim has replaced this one, in which case nothing changes.
    pub async fn confirm(&self, claim: &Claim, message_id: i64) -> Result<bool, AppError> {
        let query = sqlx::query(
            "UPDATE deliveries SET status = 'delivered', prior_status = NULL, message_id = $5, \
               delivered_at = clock_timestamp() \
             WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3 AND claim_id = $4 \
               AND status = 'sending'",
        )
        .bind(claim.delivery.mode.as_str())
        .bind(claim.delivery.chat_id)
        .bind(&claim.delivery.key)
        .bind(claim.id)
        .bind(message_id);
        let done = bounded("confirm delivery", query.execute(&self.pool)).await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records that the outcome is not known.
    pub async fn mark_unknown(&self, claim: &Claim) -> Result<bool, AppError> {
        let query = sqlx::query(
            "UPDATE deliveries SET status = 'unknown', prior_status = NULL \
             WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3 AND claim_id = $4 \
               AND status = 'sending'",
        )
        .bind(claim.delivery.mode.as_str())
        .bind(claim.delivery.chat_id)
        .bind(&claim.delivery.key)
        .bind(claim.id);
        let done = bounded("mark delivery unknown", query.execute(&self.pool)).await?;
        Ok(done.rows_affected() == 1)
    }

    /// Restores the state from before the claim. Only valid when Telegram
    /// certainly did not accept the message.
    pub async fn release(&self, claim: &Claim) -> Result<bool, AppError> {
        // `prior_status` decides which of the two statements matches.
        let query = sqlx::query_scalar::<_, i64>(
            "WITH removed AS ( \
               DELETE FROM deliveries \
               WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3 AND claim_id = $4 \
                 AND status = 'sending' AND prior_status IS NULL RETURNING 1 \
             ), restored AS ( \
               UPDATE deliveries SET status = prior_status, prior_status = NULL \
               WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3 AND claim_id = $4 \
                 AND status = 'sending' AND prior_status IS NOT NULL RETURNING 1 \
             ) SELECT (SELECT count(*) FROM removed) + (SELECT count(*) FROM restored)",
        )
        .bind(claim.delivery.mode.as_str())
        .bind(claim.delivery.chat_id)
        .bind(&claim.delivery.key)
        .bind(claim.id);
        let changed = bounded("release delivery", query.fetch_one(&self.pool)).await?;
        Ok(changed == 1)
    }

    pub async fn delivery(
        &self,
        delivery: &DeliveryKey,
    ) -> Result<DeliveryStatusResponse, AppError> {
        let query = sqlx::query_as::<_, Row>(
            "SELECT status, claimed_at < clock_timestamp() - interval '60 seconds' AS expired, \
               message_id, delivered_at \
             FROM deliveries WHERE mode = $1 AND chat_id = $2 AND idempotency_key = $3",
        )
        .bind(delivery.mode.as_str())
        .bind(delivery.chat_id)
        .bind(&delivery.key);
        let row = bounded("read delivery", query.fetch_optional(&self.pool)).await?;
        let status = row.as_ref().map_or(DeliveryState::NotFound, Row::state);
        // Other states can still hold the values of an earlier delivery.
        let delivered = row.filter(|_| status == DeliveryState::Delivered);
        Ok(DeliveryStatusResponse {
            status,
            message_id: delivered.as_ref().and_then(|row| row.message_id),
            delivered_at: delivered.and_then(|row| row.delivered_at),
        })
    }

    /// Returns `false` if the update was already processed.
    pub async fn record_update(&self, update_id: i64) -> Result<bool, AppError> {
        bounded("record update", async {
            let mut tx = self.pool.begin().await?;
            let first = insert_update(&mut tx, update_id).await?;
            tx.commit().await?;
            Ok(first)
        })
        .await
    }

    /// Records the update and stores its message, evicting above the capacity.
    /// Returns `false` if the update was already processed.
    pub async fn store_message(&self, message: &NewMessage) -> Result<bool, AppError> {
        bounded("store message", self.try_store_message(message)).await
    }

    async fn try_store_message(&self, message: &NewMessage) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        // Two transactions could otherwise each count 100 rows and leave 101.
        sqlx::query("SELECT pg_advisory_xact_lock(7164928350)")
            .execute(&mut *tx)
            .await?;
        if !insert_update(&mut tx, message.update_id).await? {
            return Ok(false);
        }
        // PostgreSQL text cannot hold NUL, and failing here would make Telegram
        // redeliver the same update for a day.
        let without_nul = |value: &str| value.replace('\0', "");
        sqlx::query(
            "INSERT INTO inbox (update_id, chat_id, message_id, message_thread_id, sender_id, \
               sender_name, text, sent_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(message.update_id)
        .bind(message.chat_id)
        .bind(message.message_id)
        .bind(message.message_thread_id)
        .bind(message.sender_id)
        .bind(message.sender_name.as_deref().map(without_nul))
        .bind(without_nul(&message.text))
        .bind(message.sent_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM inbox WHERE update_id IN ( \
               SELECT update_id FROM inbox ORDER BY (acked_at IS NULL), sent_at, update_id \
               LIMIT greatest((SELECT count(*) FROM inbox) - $1, 0))",
        )
        .bind(INBOX_CAPACITY)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn list_inbox(
        &self,
        include_acked: bool,
        limit: i64,
    ) -> Result<InboxResponse, AppError> {
        bounded("list inbox", async {
            // `update_id` alone is not an order: Telegram can restart the sequence.
            let items = sqlx::query_as::<_, InboxItem>(
                "SELECT update_id, chat_id, message_id, message_thread_id, sender_id, \
                   sender_name, text, sent_at, acked_at IS NOT NULL AS acked \
                 FROM inbox WHERE $1 OR acked_at IS NULL ORDER BY sent_at, update_id LIMIT $2",
            )
            .bind(include_acked)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            let total_buffered = sqlx::query_scalar("SELECT count(*) FROM inbox")
                .fetch_one(&self.pool)
                .await?;
            Ok(InboxResponse {
                items,
                total_buffered,
            })
        })
        .await
    }

    /// Returns `false` if there is no such message.
    pub async fn ack(&self, update_id: i64) -> Result<bool, AppError> {
        let query = sqlx::query(
            "UPDATE inbox SET acked_at = COALESCE(acked_at, clock_timestamp()) \
             WHERE update_id = $1",
        )
        .bind(update_id);
        let done = bounded("acknowledge message", query.execute(&self.pool)).await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn pending(&self) -> Result<i64, AppError> {
        let query = sqlx::query_scalar("SELECT count(*) FROM inbox WHERE acked_at IS NULL");
        bounded("count pending messages", query.fetch_one(&self.pool)).await
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    status: String,
    expired: bool,
    message_id: Option<i64>,
    delivered_at: Option<OffsetDateTime>,
}

impl Row {
    fn state(&self) -> DeliveryState {
        match self.status.as_str() {
            "delivered" => DeliveryState::Delivered,
            "sending" if !self.expired => DeliveryState::Sending,
            _ => DeliveryState::Unknown,
        }
    }
}

/// Returns `false` if the update was already recorded. Telegram redelivers for
/// up to 24 hours, so older records are no longer needed.
async fn insert_update(tx: &mut PgConnection, update_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM processed_updates WHERE received_at < now() - interval '7 days'")
        .execute(&mut *tx)
        .await?;
    let done =
        sqlx::query("INSERT INTO processed_updates (update_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(update_id)
            .execute(&mut *tx)
            .await?;
    Ok(done.rows_affected() == 1)
}

/// Limits a whole operation, so a stalled connection cannot hang a request.
async fn bounded<T>(
    operation: &'static str,
    work: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, AppError> {
    let error = match tokio::time::timeout(OPERATION_LIMIT, work).await {
        Ok(Ok(value)) => return Ok(value),
        Ok(Err(error)) => error.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    tracing::error!(operation, error, "database operation failed");
    Err(AppError::StorageUnavailable)
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn delivery(mode: Mode) -> DeliveryKey {
        DeliveryKey {
            mode,
            chat_id: 42,
            key: "daily-poem:2026-12-31".into(),
        }
    }

    fn live() -> DeliveryKey {
        delivery(Mode::Live)
    }

    async fn claimed(store: &Store, force: bool) -> Claim {
        match store.claim(live(), force).await.unwrap() {
            ClaimOutcome::Claimed(claim) => claim,
            other => panic!("expected a claim, got {other:?}"),
        }
    }

    async fn state(store: &Store) -> (DeliveryState, Option<i64>) {
        let status = store.delivery(&live()).await.unwrap();
        (status.status, status.message_id)
    }

    async fn age_claim(pool: &PgPool, seconds: i32) {
        sqlx::query("UPDATE deliveries SET claimed_at = now() - make_interval(secs => $1)")
            .bind(f64::from(seconds))
            .execute(pool)
            .await
            .unwrap();
    }

    fn message(update_id: i64) -> NewMessage {
        NewMessage {
            update_id,
            chat_id: 42,
            message_id: update_id + 1000,
            message_thread_id: None,
            sender_id: Some(7),
            sender_name: Some("Lan".into()),
            text: format!("message {update_id}"),
            sent_at: datetime!(2026-12-31 00:00 UTC) + time::Duration::seconds(update_id),
        }
    }

    async fn inbox_ids(store: &Store) -> Vec<i64> {
        let inbox = store.list_inbox(true, 100).await.unwrap();
        inbox.items.iter().map(|item| item.update_id).collect()
    }

    async fn fill_inbox(store: &Store, ids: std::ops::RangeInclusive<i64>) {
        for id in ids {
            assert!(store.store_message(&message(id)).await.unwrap());
        }
    }

    #[test]
    fn the_pool_gives_up_before_an_operation_does() {
        let options = Store::pool_options();
        assert_eq!(options.get_max_connections(), 5);
        assert_eq!(options.get_acquire_timeout(), Duration::from_secs(3));
    }

    #[sqlx::test(migrations = false)]
    async fn migrations_run_on_an_empty_database_and_again_without_change(pool: PgPool) {
        let store = Store::new(pool);
        store.migrate().await.unwrap();
        let claim = claimed(&store, false).await;
        store.confirm(&claim, 1).await.unwrap();
        store.migrate().await.unwrap();
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(1)));
    }

    #[sqlx::test]
    async fn a_blocked_migration_ends_startup(pool: PgPool) {
        let mut other_session = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE _sqlx_migrations")
            .execute(&mut *other_session)
            .await
            .unwrap();
        let store = Store::new(pool.clone());
        let preparing = store.prepare(Duration::from_millis(200));
        let result = tokio::time::timeout(Duration::from_secs(3), preparing).await;
        let error = result.expect("gives up by itself").unwrap_err();
        assert!(error.contains("DATABASE_URL"), "{error}");
        other_session.rollback().await.unwrap();
        store.prepare(Duration::from_secs(3)).await.unwrap();
    }

    #[sqlx::test]
    async fn a_delivered_key_is_not_claimed_again_without_force(pool: PgPool) {
        let store = Store::new(pool);
        assert_eq!(state(&store).await, (DeliveryState::NotFound, None));

        let first = claimed(&store, false).await;
        assert_eq!(state(&store).await, (DeliveryState::Sending, None));
        assert!(store.confirm(&first, 10).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(10)));
        let status = store.delivery(&live()).await.unwrap();
        assert!(status.delivered_at.is_some());

        assert_eq!(
            store.claim(live(), false).await.unwrap(),
            ClaimOutcome::AlreadyDelivered { message_id: 10 }
        );

        let second = claimed(&store, true).await;
        assert!(store.confirm(&second, 11).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(11)));
    }

    #[sqlx::test]
    async fn a_fresh_claim_blocks_everyone_even_with_force(pool: PgPool) {
        let store = Store::new(pool);
        let claim = claimed(&store, false).await;
        for force in [false, true] {
            let outcome = store.claim(live(), force).await.unwrap();
            assert_eq!(outcome, ClaimOutcome::InProgress, "force={force}");
        }
        assert!(store.confirm(&claim, 1).await.unwrap());
    }

    #[sqlx::test]
    async fn release_restores_the_state_before_the_claim(pool: PgPool) {
        let store = Store::new(pool);

        let first = claimed(&store, false).await;
        assert!(store.release(&first).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::NotFound, None));

        let second = claimed(&store, false).await;
        store.confirm(&second, 20).await.unwrap();
        let before = store.delivery(&live()).await.unwrap();
        let forced = claimed(&store, true).await;
        assert!(store.release(&forced).await.unwrap());
        assert_eq!(store.delivery(&live()).await.unwrap(), before);

        let forced = claimed(&store, true).await;
        store.mark_unknown(&forced).await.unwrap();
        let forced = claimed(&store, true).await;
        assert!(store.release(&forced).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Unknown, None));
    }

    #[sqlx::test]
    async fn an_unknown_key_needs_force(pool: PgPool) {
        let store = Store::new(pool);
        let claim = claimed(&store, false).await;
        assert!(store.mark_unknown(&claim).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Unknown, None));
        assert_eq!(
            store.claim(live(), false).await.unwrap(),
            ClaimOutcome::Unknown
        );
        let forced = claimed(&store, true).await;
        assert!(store.confirm(&forced, 5).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(5)));
    }

    #[sqlx::test]
    async fn a_claim_older_than_sixty_seconds_reads_as_unknown(pool: PgPool) {
        let store = Store::new(pool.clone());
        claimed(&store, false).await;

        age_claim(&pool, 55).await;
        assert_eq!(state(&store).await, (DeliveryState::Sending, None));
        assert_eq!(
            store.claim(live(), true).await.unwrap(),
            ClaimOutcome::InProgress
        );

        age_claim(&pool, 61).await;
        assert_eq!(state(&store).await, (DeliveryState::Unknown, None));
        assert_eq!(
            store.claim(live(), false).await.unwrap(),
            ClaimOutcome::Unknown
        );
    }

    #[sqlx::test]
    async fn a_late_result_from_a_replaced_claim_changes_nothing(pool: PgPool) {
        let store = Store::new(pool.clone());
        let stale = claimed(&store, false).await;
        age_claim(&pool, 61).await;
        let current = claimed(&store, true).await;

        assert!(!store.confirm(&stale, 1).await.unwrap());
        assert!(!store.mark_unknown(&stale).await.unwrap());
        assert!(!store.release(&stale).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Sending, None));

        assert!(store.confirm(&current, 2).await.unwrap());
        assert!(!store.confirm(&stale, 1).await.unwrap());
        assert!(!store.release(&stale).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(2)));
    }

    #[sqlx::test]
    async fn a_late_result_is_kept_when_nothing_replaced_the_claim(pool: PgPool) {
        let store = Store::new(pool.clone());
        let claim = claimed(&store, false).await;
        age_claim(&pool, 61).await;
        assert!(store.confirm(&claim, 3).await.unwrap());
        assert_eq!(state(&store).await, (DeliveryState::Delivered, Some(3)));
    }

    #[sqlx::test]
    async fn dry_run_keys_do_not_block_live_keys(pool: PgPool) {
        let store = Store::new(pool);
        match store.claim(delivery(Mode::DryRun), false).await.unwrap() {
            ClaimOutcome::Claimed(claim) => assert!(store.confirm(&claim, -1).await.unwrap()),
            other => panic!("{other:?}"),
        }
        assert_eq!(state(&store).await, (DeliveryState::NotFound, None));
        claimed(&store, false).await;
    }

    #[sqlx::test]
    async fn keys_are_separate_per_chat(pool: PgPool) {
        let store = Store::new(pool);
        claimed(&store, false).await;
        let other_chat = DeliveryKey {
            chat_id: 43,
            ..live()
        };
        assert!(matches!(
            store.claim(other_chat, false).await.unwrap(),
            ClaimOutcome::Claimed(_)
        ));
    }

    #[sqlx::test]
    async fn only_one_of_many_concurrent_claims_wins(pool: PgPool) {
        let store = Store::new(pool.clone());
        for (round, force) in [false, true].into_iter().enumerate() {
            let attempts: Vec<_> = (0..16)
                .map(|_| {
                    let store = store.clone();
                    tokio::spawn(async move { store.claim(live(), force).await.unwrap() })
                })
                .collect();
            let mut winners = Vec::new();
            for attempt in attempts {
                match attempt.await.unwrap() {
                    ClaimOutcome::Claimed(claim) => winners.push(claim),
                    ClaimOutcome::InProgress => {}
                    other => panic!("round {round}: {other:?}"),
                }
            }
            assert_eq!(winners.len(), 1, "round {round}");
            // The second round then forces its way past an unknown state.
            assert!(store.mark_unknown(&winners[0]).await.unwrap());
        }
    }

    #[sqlx::test]
    async fn inbox_lists_oldest_first_and_acknowledges_repeatably(pool: PgPool) {
        let store = Store::new(pool);
        for id in [3, 1, 2] {
            assert!(store.store_message(&message(id)).await.unwrap());
        }
        assert_eq!(inbox_ids(&store).await, [1, 2, 3]);
        assert_eq!(store.pending().await.unwrap(), 3);

        assert!(store.ack(1).await.unwrap());
        assert!(store.ack(1).await.unwrap());
        assert!(!store.ack(99).await.unwrap());
        assert_eq!(store.pending().await.unwrap(), 2);

        let pending = store.list_inbox(false, 1).await.unwrap();
        assert_eq!(pending.total_buffered, 3);
        let expected = message(2);
        assert_eq!(
            pending.items,
            [InboxItem {
                update_id: 2,
                chat_id: 42,
                message_id: 1002,
                message_thread_id: None,
                sender_id: Some(7),
                sender_name: Some("Lan".into()),
                text: "message 2".into(),
                sent_at: expected.sent_at,
                acked: false,
            }]
        );
        let all = store.list_inbox(true, 100).await.unwrap();
        assert_eq!(
            all.items.iter().map(|item| item.acked).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[sqlx::test]
    async fn a_full_inbox_evicts_acknowledged_entries_first(pool: PgPool) {
        let store = Store::new(pool);
        fill_inbox(&store, 1..=100).await;
        assert_eq!(inbox_ids(&store).await.len(), 100);
        store.ack(50).await.unwrap();
        store.ack(60).await.unwrap();

        fill_inbox(&store, 101..=101).await;
        let ids = inbox_ids(&store).await;
        assert_eq!(ids.len(), 100);
        assert!(!ids.contains(&50) && ids.contains(&60) && ids.contains(&1));

        fill_inbox(&store, 102..=103).await;
        let ids = inbox_ids(&store).await;
        assert_eq!(ids.len(), 100);
        assert!(!ids.contains(&60) && !ids.contains(&1) && ids.contains(&2));
        assert!(ids.contains(&103));
    }

    #[sqlx::test]
    async fn concurrent_messages_never_exceed_the_capacity(pool: PgPool) {
        let store = Store::new(pool);
        fill_inbox(&store, 1..=98).await;
        let inserts: Vec<_> = (99..=118)
            .map(|id| {
                let store = store.clone();
                tokio::spawn(async move { store.store_message(&message(id)).await.unwrap() })
            })
            .collect();
        for insert in inserts {
            assert!(insert.await.unwrap());
        }
        assert_eq!(inbox_ids(&store).await.len(), 100);
    }

    #[sqlx::test]
    async fn an_update_takes_effect_once(pool: PgPool) {
        let store = Store::new(pool);
        let attempts: Vec<_> = (0..10)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move { store.store_message(&message(5)).await.unwrap() })
            })
            .collect();
        let mut effects = 0;
        for attempt in attempts {
            effects += i32::from(attempt.await.unwrap());
        }
        assert_eq!(effects, 1);
        assert_eq!(inbox_ids(&store).await, [5]);

        assert!(!store.record_update(5).await.unwrap());
        assert!(store.record_update(6).await.unwrap());
        assert!(!store.store_message(&message(6)).await.unwrap());
        assert_eq!(inbox_ids(&store).await, [5]);
    }

    #[sqlx::test]
    async fn processed_updates_are_kept_for_seven_days(pool: PgPool) {
        let store = Store::new(pool.clone());
        for id in [1, 2] {
            store.record_update(id).await.unwrap();
        }
        for (id, hours) in [(1, 7 * 24 + 1), (2, 7 * 24 - 1)] {
            sqlx::query(
                "UPDATE processed_updates SET received_at = now() - make_interval(hours => $1) \
                 WHERE update_id = $2",
            )
            .bind(hours)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        store.record_update(3).await.unwrap();
        let ids: Vec<i64> =
            sqlx::query_scalar("SELECT update_id FROM processed_updates ORDER BY update_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(ids, [2, 3]);
    }

    #[sqlx::test]
    async fn text_with_a_nul_character_is_stored(pool: PgPool) {
        let store = Store::new(pool);
        let odd = NewMessage {
            text: "a\0b".into(),
            sender_name: Some("L\0an".into()),
            ..message(1)
        };
        assert!(store.store_message(&odd).await.unwrap());
        let inbox = store.list_inbox(true, 1).await.unwrap();
        assert_eq!(inbox.items[0].text, "ab");
        assert_eq!(inbox.items[0].sender_name.as_deref(), Some("Lan"));
    }

    #[sqlx::test]
    async fn a_closed_database_is_reported_as_unavailable(pool: PgPool) {
        let store = Store::new(pool.clone());
        pool.close().await;
        assert_eq!(store.pending().await, Err(AppError::StorageUnavailable));
        assert_eq!(
            store.claim(live(), false).await,
            Err(AppError::StorageUnavailable)
        );
    }
}
