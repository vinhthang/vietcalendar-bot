//! Every SQL statement: the delivery ledger, processed updates, the inbox, and
//! registered users.
//!
//! All times come from the database clock, so replicas and restarts agree.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::Serialize;
use sqlx::Connection;
use sqlx::migrate::{Migrate, MigrateError, Migration, Migrator};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::Secret;
use crate::error::AppError;
use crate::models::{
    DeliveryState, DeliveryStatusResponse, InboxItem, InboxResponse, ListUsersResponse, Mode,
    RegisteredUser,
};

pub const INBOX_CAPACITY: i64 = 100;
/// Covers the pool's 3-second wait for a connection plus the statements.
const OPERATION_LIMIT: Duration = Duration::from_secs(5);
/// Added to the above when a claim fails, so it is kept short.
const UNDO_LIMIT: Duration = Duration::from_secs(2);
const STARTUP_LIMIT: Duration = Duration::from_secs(10);
const MIGRATION_LIMIT: Duration = Duration::from_secs(30);
const STARTUP_RETRY: Duration = Duration::from_millis(250);
/// Advisory lock held while the inbox or the right to write to it changes.
const INBOX_LOCK: i64 = 7_164_928_350;

static MIGRATOR: Migrator = sqlx::migrate!();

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOutcome {
    Stored,
    /// The update was already processed.
    Duplicate,
    /// The chat is neither allowlisted nor registered, so nothing was recorded.
    NotRegistered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUser {
    pub chat_id: i64,
    pub username: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    New,
    /// The chat was registered before. Its names are now current.
    Updated,
    /// The update was already processed.
    Duplicate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    Removed,
    NotRegistered,
    /// The update was already processed.
    Duplicate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Counts {
    /// Unacknowledged inbox messages.
    pub pending: i64,
    pub registered: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MigrationStatus {
    pub version: i64,
    pub description: String,
    pub applied: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "time::serde::rfc3339::option::serialize"
    )]
    pub installed_on: Option<OffsetDateTime>,
    /// `false` if a newer version of the program applied it.
    #[serde(skip_serializing_if = "Clone::clone")]
    pub known: bool,
}

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Opens the database and applies the migrations.
    pub async fn connect(url: &Secret) -> Result<Self, String> {
        let store = Self::open(url).await?;
        store.prepare(MIGRATION_LIMIT).await?;
        Ok(store)
    }

    /// Waits for the database, which may still be starting. Errors name
    /// `DATABASE_URL` but never contain its value.
    pub async fn open(url: &Secret) -> Result<Self, String> {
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
        Ok(Self::new(Self::pool_options().connect_lazy_with(options)))
    }

    async fn prepare(&self, limit: Duration) -> Result<(), String> {
        let migrating = async { self.migrate().await.map_err(|error| error.to_string()) };
        migrating_within(limit, "cannot prepare", migrating).await
    }

    /// The pool settings `serve` uses. Broken connections are replaced on demand.
    pub fn pool_options() -> PgPoolOptions {
        PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(3))
    }

    pub async fn migrate(&self) -> Result<(), MigrateError> {
        MIGRATOR.run(&self.pool).await
    }

    /// Every migration, applied or not. Changes nothing.
    pub async fn migration_status(&self) -> Result<Vec<MigrationStatus>, String> {
        let reading = async {
            let mut connection = self.pool.acquire().await?;
            applied_migrations(&mut connection).await
        };
        let reading = async {
            reading
                .await
                .map_err(|error: sqlx::Error| error.to_string())
        };
        let applied = migrating_within(MIGRATION_LIMIT, "cannot read", reading).await?;

        let mut status: BTreeMap<i64, MigrationStatus> = up_migrations(&MIGRATOR)
            .map(|migration| MigrationStatus {
                version: migration.version,
                description: migration.description.to_string(),
                applied: false,
                installed_on: None,
                known: true,
            })
            .map(|migration| (migration.version, migration))
            .collect();
        for record in applied {
            let known = status.contains_key(&record.version);
            status.insert(
                record.version,
                MigrationStatus {
                    version: record.version,
                    description: record.description,
                    applied: true,
                    installed_on: Some(record.installed_on),
                    known,
                },
            );
        }
        Ok(status.into_values().collect())
    }

    /// Undoes every migration above `target` and returns them, newest first.
    pub async fn undo_migrations(&self, target: i64) -> Result<Vec<i64>, String> {
        self.undo(&MIGRATOR, target).await
    }

    async fn undo(&self, migrator: &Migrator, target: i64) -> Result<Vec<i64>, String> {
        let undoing = async {
            // Closing the connection also gives up its lock.
            let connection = self.pool.acquire().await;
            let mut connection = connection.map_err(|error| error.to_string())?.detach();
            let result = undo_locked(&mut connection, migrator, target).await;
            let _ = connection.close().await;
            result
        };
        migrating_within(MIGRATION_LIMIT, "cannot undo migrations of", undoing).await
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
    pub async fn store_message(
        &self,
        message: &NewMessage,
        allowlist: &BTreeSet<i64>,
    ) -> Result<StoreOutcome, AppError> {
        bounded("store message", self.try_store_message(message, allowlist)).await
    }

    async fn try_store_message(
        &self,
        message: &NewMessage,
        allowlist: &BTreeSet<i64>,
    ) -> Result<StoreOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        // Two transactions could otherwise each count 100 rows and leave 101.
        lock_inbox(&mut tx).await?;
        // The caller's answer can be out of date. Under the lock, this one
        // cannot be overtaken by `unregister_user`.
        if !allowlist.contains(&message.chat_id)
            && !is_registered(&mut *tx, message.chat_id).await?
        {
            return Ok(StoreOutcome::NotRegistered);
        }
        if !insert_update(&mut tx, message.update_id).await? {
            return Ok(StoreOutcome::Duplicate);
        }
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
            // Acknowledged entries go first and unacknowledged ones of
            // allowlisted chats last. In between, the chat with the most
            // waiting entries loses its oldest, so a flood displaces itself.
            "DELETE FROM inbox WHERE update_id IN ( \
               SELECT update_id FROM ( \
                 SELECT update_id, sent_at, acked_at IS NULL AS waiting, \
                   chat_id = ANY($2) AS allowlisted, \
                   count(*) FILTER (WHERE acked_at IS NULL) OVER (PARTITION BY chat_id) \
                     AS chat_waiting \
                 FROM inbox) AS entry \
               ORDER BY waiting, allowlisted AND waiting, \
                 CASE WHEN waiting AND NOT allowlisted THEN chat_waiting END DESC NULLS LAST, \
                 sent_at, update_id \
               LIMIT greatest((SELECT count(*) FROM inbox) - $1, 0))",
        )
        .bind(INBOX_CAPACITY)
        .bind(Vec::from_iter(allowlist))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(StoreOutcome::Stored)
    }

    pub async fn is_registered(&self, chat_id: i64) -> Result<bool, AppError> {
        bounded("look up user", is_registered(&self.pool, chat_id)).await
    }

    /// Records the update and registers the chat, or updates its names. After
    /// an error, the change may or may not have been committed.
    pub async fn register_user(
        &self,
        update_id: i64,
        user: &NewUser,
    ) -> Result<Registration, AppError> {
        bounded("register user", async {
            let mut tx = self.pool.begin().await?;
            if !insert_update(&mut tx, update_id).await? {
                return Ok(Registration::Duplicate);
            }
            let is_new: bool = sqlx::query_scalar(
                "INSERT INTO bot_users (chat_id, username, display_name) VALUES ($1, $2, $3) \
                 ON CONFLICT (chat_id) DO UPDATE \
                   SET username = EXCLUDED.username, display_name = EXCLUDED.display_name \
                 RETURNING old.chat_id IS NULL",
            )
            .bind(user.chat_id)
            .bind(user.username.as_deref().map(without_nul))
            .bind(user.display_name.as_deref().map(without_nul))
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(if is_new {
                Registration::New
            } else {
                Registration::Updated
            })
        })
        .await
    }

    /// Records the update, removes the chat, and unless `keep_inbox` deletes
    /// its messages. After an error, the change may or may not have been committed.
    pub async fn unregister_user(
        &self,
        update_id: i64,
        chat_id: i64,
        keep_inbox: bool,
    ) -> Result<Removal, AppError> {
        bounded("remove user", async {
            let mut tx = self.pool.begin().await?;
            // A message that passed its check must be stored before the
            // deletion below, not after it.
            lock_inbox(&mut tx).await?;
            if !insert_update(&mut tx, update_id).await? {
                return Ok(Removal::Duplicate);
            }
            let removed = sqlx::query("DELETE FROM bot_users WHERE chat_id = $1")
                .bind(chat_id)
                .execute(&mut *tx)
                .await?;
            if !keep_inbox {
                sqlx::query("DELETE FROM inbox WHERE chat_id = $1")
                    .bind(chat_id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            Ok(if removed.rows_affected() == 1 {
                Removal::Removed
            } else {
                Removal::NotRegistered
            })
        })
        .await
    }

    /// One page of users with a greater `chat_id` than `after_chat_id`.
    pub async fn list_users(
        &self,
        after_chat_id: Option<i64>,
        limit: i64,
    ) -> Result<ListUsersResponse, AppError> {
        bounded("list users", async {
            let users = sqlx::query_as::<_, RegisteredUser>(
                "SELECT chat_id, username, display_name, registered_at FROM bot_users \
                 WHERE $1::bigint IS NULL OR chat_id > $1 ORDER BY chat_id LIMIT $2",
            )
            .bind(after_chat_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            let total_registered = sqlx::query_scalar("SELECT count(*) FROM bot_users")
                .fetch_one(&self.pool)
                .await?;
            Ok(ListUsersResponse {
                users,
                total_registered,
            })
        })
        .await
    }

    pub async fn list_inbox(
        &self,
        include_acked: bool,
        limit: i64,
        allowlist: &BTreeSet<i64>,
    ) -> Result<InboxResponse, AppError> {
        bounded("list inbox", async {
            // `update_id` alone is not an order: Telegram can restart the sequence.
            let items = sqlx::query_as::<_, InboxItem>(
                "SELECT update_id, chat_id, message_id, message_thread_id, sender_id, \
                   sender_name, text, sent_at, acked_at IS NOT NULL AS acked, \
                   chat_id = ANY($3) AS allowlisted \
                 FROM inbox WHERE $1 OR acked_at IS NULL ORDER BY sent_at, update_id LIMIT $2",
            )
            .bind(include_acked)
            .bind(limit)
            .bind(Vec::from_iter(allowlist))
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

    pub async fn counts(&self) -> Result<Counts, AppError> {
        let query = sqlx::query_as(
            "SELECT (SELECT count(*) FROM inbox WHERE acked_at IS NULL) AS pending, \
               (SELECT count(*) FROM bot_users) AS registered",
        );
        bounded("count messages and users", query.fetch_one(&self.pool)).await
    }
}

#[derive(sqlx::FromRow)]
struct AppliedMigration {
    version: i64,
    description: String,
    checksum: Vec<u8>,
    installed_on: OffsetDateTime,
}

/// Unlike the functions of `sqlx`, this does not create the table.
async fn applied_migrations(
    connection: &mut PgConnection,
) -> Result<Vec<AppliedMigration>, sqlx::Error> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut *connection)
        .await?;
    if !exists {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT version, description, checksum, installed_on FROM _sqlx_migrations \
         ORDER BY version",
    )
    .fetch_all(connection)
    .await
}

/// Every migration once, without the undo scripts.
fn up_migrations(migrator: &Migrator) -> impl Iterator<Item = &Migration> {
    migrator
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
}

/// Checks everything before the first change. `Migrator::undo` alone would
/// accept an edited migration and skip one without an undo script.
async fn undo_locked(
    connection: &mut PgConnection,
    migrator: &Migrator,
    target: i64,
) -> Result<Vec<i64>, String> {
    if !migrator.version_exists(target) {
        return Err(format!("migration {target} does not exist"));
    }
    connection.lock().await.map_err(|error| error.to_string())?;
    let applied = applied_migrations(connection).await;
    let applied = applied.map_err(|error| error.to_string())?;
    for record in &applied {
        let version = record.version;
        let known = up_migrations(migrator).find(|migration| migration.version == version);
        let Some(known) = known else {
            return Err(MigrateError::VersionMissing(version).to_string());
        };
        if *known.checksum != *record.checksum {
            return Err(MigrateError::VersionMismatch(version).to_string());
        }
    }
    let mut undone: Vec<i64> = applied
        .into_iter()
        .map(|record| record.version)
        .filter(|version| *version > target)
        .collect();
    undone.reverse();
    for version in &undone {
        let has_script = migrator.iter().any(|migration| {
            migration.version == *version && migration.migration_type.is_down_migration()
        });
        if !has_script {
            return Err(format!("migration {version} has no undo script"));
        }
    }
    if !undone.is_empty() {
        let undoing = migrator.undo(connection, target).await;
        undoing.map_err(|error| error.to_string())?;
    }
    Ok(undone)
}

/// Another session can hold a lock that the work needs.
async fn migrating_within<T>(
    limit: Duration,
    failure: &str,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let finished = tokio::time::timeout(limit, work).await;
    let result = finished.unwrap_or_else(|_| Err("it did not finish in time".into()));
    result.map_err(|reason| format!("{failure} the database in DATABASE_URL: {reason}"))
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

async fn is_registered(
    database: impl sqlx::PgExecutor<'_>,
    chat_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM bot_users WHERE chat_id = $1)")
        .bind(chat_id)
        .fetch_one(database)
        .await
}

/// PostgreSQL text cannot hold NUL, and failing on it would make Telegram
/// redeliver the same update for a day.
fn without_nul(value: &str) -> String {
    value.replace('\0', "")
}

async fn lock_inbox(tx: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(INBOX_LOCK)
        .execute(tx)
        .await?;
    Ok(())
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
    use sqlx::SqlSafeStr;
    use sqlx::migrate::MigrationType;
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

    fn allowlist() -> BTreeSet<i64> {
        BTreeSet::from([42])
    }

    async fn stored(store: &Store, message: &NewMessage) -> StoreOutcome {
        store.store_message(message, &allowlist()).await.unwrap()
    }

    async fn inbox_ids(store: &Store) -> Vec<i64> {
        let inbox = store.list_inbox(true, 100, &allowlist()).await.unwrap();
        inbox.items.iter().map(|item| item.update_id).collect()
    }

    async fn fill_inbox(store: &Store, ids: std::ops::RangeInclusive<i64>) {
        for id in ids {
            assert_eq!(stored(store, &message(id)).await, StoreOutcome::Stored);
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
            assert_eq!(stored(&store, &message(id)).await, StoreOutcome::Stored);
        }
        assert_eq!(inbox_ids(&store).await, [1, 2, 3]);
        assert_eq!(store.counts().await.unwrap().pending, 3);

        assert!(store.ack(1).await.unwrap());
        assert!(store.ack(1).await.unwrap());
        assert!(!store.ack(99).await.unwrap());
        assert_eq!(store.counts().await.unwrap().pending, 2);

        let pending = store.list_inbox(false, 1, &allowlist()).await.unwrap();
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
                allowlisted: true,
            }]
        );
        let all = store.list_inbox(true, 100, &allowlist()).await.unwrap();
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
                tokio::spawn(async move { stored(&store, &message(id)).await })
            })
            .collect();
        for insert in inserts {
            assert_eq!(insert.await.unwrap(), StoreOutcome::Stored);
        }
        assert_eq!(inbox_ids(&store).await.len(), 100);
    }

    #[sqlx::test]
    async fn an_update_takes_effect_once(pool: PgPool) {
        let store = Store::new(pool);
        let attempts: Vec<_> = (0..10)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move { stored(&store, &message(5)).await })
            })
            .collect();
        let mut effects = 0;
        for attempt in attempts {
            effects += i32::from(attempt.await.unwrap() == StoreOutcome::Stored);
        }
        assert_eq!(effects, 1);
        assert_eq!(inbox_ids(&store).await, [5]);

        assert!(!store.record_update(5).await.unwrap());
        assert!(store.record_update(6).await.unwrap());
        assert_eq!(stored(&store, &message(6)).await, StoreOutcome::Duplicate);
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
        assert_eq!(stored(&store, &odd).await, StoreOutcome::Stored);
        let inbox = store.list_inbox(true, 1, &allowlist()).await.unwrap();
        assert_eq!(inbox.items[0].text, "ab");
        assert_eq!(inbox.items[0].sender_name.as_deref(), Some("Lan"));
    }

    #[sqlx::test]
    async fn a_closed_database_is_reported_as_unavailable(pool: PgPool) {
        let store = Store::new(pool.clone());
        pool.close().await;
        assert_eq!(store.counts().await, Err(AppError::StorageUnavailable));
        assert_eq!(
            store.claim(live(), false).await,
            Err(AppError::StorageUnavailable)
        );
    }

    // ---- Registered users ----

    fn user(chat_id: i64) -> NewUser {
        NewUser {
            chat_id,
            username: Some(format!("user_{chat_id}")),
            display_name: Some(format!("User {chat_id}")),
        }
    }

    async fn register(store: &Store, update_id: i64, chat_id: i64) {
        let outcome = store.register_user(update_id, &user(chat_id)).await;
        assert_eq!(outcome, Ok(Registration::New));
    }

    fn message_from(chat_id: i64, update_id: i64) -> NewMessage {
        NewMessage {
            chat_id,
            ..message(update_id)
        }
    }

    /// Waits until `count` other sessions wait for an advisory lock.
    async fn until_waiting(pool: &PgPool, count: i64) {
        for _ in 0..200 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting == count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{count} sessions never waited");
    }

    /// AC-007-1
    #[sqlx::test]
    async fn registering_again_updates_the_names_and_keeps_the_time(pool: PgPool) {
        let store = Store::new(pool.clone());
        assert!(!store.is_registered(5).await.unwrap());
        register(&store, 1, 5).await;
        assert!(store.is_registered(5).await.unwrap());
        assert!(!store.is_registered(6).await.unwrap());
        sqlx::query("UPDATE bot_users SET registered_at = '2026-01-02 03:04:05Z'")
            .execute(&pool)
            .await
            .unwrap();

        let renamed = NewUser {
            chat_id: 5,
            username: None,
            display_name: Some("L\0an".into()),
        };
        assert_eq!(
            store.register_user(2, &renamed).await,
            Ok(Registration::Updated)
        );
        // Neither update takes effect twice.
        assert_eq!(
            store.register_user(1, &user(5)).await,
            Ok(Registration::Duplicate)
        );
        assert_eq!(
            store.list_users(None, 10).await.unwrap(),
            ListUsersResponse {
                users: vec![RegisteredUser {
                    chat_id: 5,
                    username: None,
                    display_name: Some("Lan".into()),
                    registered_at: datetime!(2026-01-02 03:04:05 UTC),
                }],
                total_registered: 1,
            }
        );
    }

    /// AC-007-3
    #[sqlx::test]
    async fn removing_a_user_deletes_only_their_messages(pool: PgPool) {
        let store = Store::new(pool);
        register(&store, 1, 5).await;
        register(&store, 2, 6).await;
        for (chat_id, update_id) in [(5, 11), (5, 12), (6, 13), (42, 14)] {
            let message = message_from(chat_id, update_id);
            assert_eq!(stored(&store, &message).await, StoreOutcome::Stored);
        }
        store.ack(11).await.unwrap();

        assert_eq!(
            store.unregister_user(21, 5, false).await,
            Ok(Removal::Removed)
        );
        assert!(!store.is_registered(5).await.unwrap());
        assert!(store.is_registered(6).await.unwrap());
        assert_eq!(inbox_ids(&store).await, [13, 14]);
        assert_eq!(
            store.unregister_user(21, 6, false).await,
            Ok(Removal::Duplicate)
        );
        assert!(store.is_registered(6).await.unwrap());

        // An allowlisted chat keeps its messages, registered or not.
        register(&store, 3, 42).await;
        for (update_id, expected) in [(22, Removal::Removed), (23, Removal::NotRegistered)] {
            let outcome = store.unregister_user(update_id, 42, true).await;
            assert_eq!(outcome, Ok(expected));
            assert_eq!(inbox_ids(&store).await, [13, 14]);
        }
    }

    /// AC-007-3
    #[sqlx::test]
    async fn removal_clears_what_a_user_left_behind(pool: PgPool) {
        let store = Store::new(pool.clone());
        register(&store, 1, 5).await;
        stored(&store, &message_from(5, 11)).await;
        sqlx::query("DELETE FROM bot_users")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            store.unregister_user(2, 5, false).await,
            Ok(Removal::NotRegistered)
        );
        assert!(inbox_ids(&store).await.is_empty());
    }

    /// AC-007-2, INV-6
    #[sqlx::test]
    async fn a_message_from_an_unknown_chat_is_not_recorded(pool: PgPool) {
        let store = Store::new(pool);
        assert_eq!(
            stored(&store, &message_from(5, 11)).await,
            StoreOutcome::NotRegistered
        );
        assert!(inbox_ids(&store).await.is_empty());
        // The update can still take effect once the chat is registered.
        register(&store, 1, 5).await;
        assert_eq!(
            stored(&store, &message_from(5, 11)).await,
            StoreOutcome::Stored
        );
    }

    /// AC-007-4, INV-7: both orders at the lock that `store_message` takes.
    #[sqlx::test]
    async fn no_message_outlives_a_concurrent_removal(pool: PgPool) {
        let store = Store::new(pool.clone());
        for (round, message_first) in [true, false].into_iter().enumerate() {
            let base = 100 * (round as i64 + 1);
            register(&store, base, 5).await;
            let mut holder = pool.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(INBOX_LOCK)
                .execute(&mut *holder)
                .await
                .unwrap();
            let (writer, remover) = (store.clone(), store.clone());
            let write = async move { stored(&writer, &message_from(5, base + 1)).await };
            let remove = async move { remover.unregister_user(base + 2, 5, false).await };
            let (written, removed);
            if message_first {
                let write = tokio::spawn(write);
                until_waiting(&pool, 1).await;
                let remove = tokio::spawn(remove);
                until_waiting(&pool, 2).await;
                holder.commit().await.unwrap();
                (written, removed) = (write.await.unwrap(), remove.await.unwrap());
                assert_eq!(written, StoreOutcome::Stored);
            } else {
                let remove = tokio::spawn(remove);
                until_waiting(&pool, 1).await;
                let write = tokio::spawn(write);
                until_waiting(&pool, 2).await;
                holder.commit().await.unwrap();
                (written, removed) = (write.await.unwrap(), remove.await.unwrap());
                assert_eq!(written, StoreOutcome::NotRegistered);
            }
            assert_eq!(removed, Ok(Removal::Removed));
            assert!(inbox_ids(&store).await.is_empty(), "{message_first}");
        }
    }

    /// AC-009-1
    #[sqlx::test]
    async fn pages_reach_every_user_once(pool: PgPool) {
        let store = Store::new(pool);
        for (update_id, chat_id) in (1..).zip([30, 10, 50, 20, 40]) {
            register(&store, update_id, chat_id).await;
        }
        let ids = async |after, limit| {
            let page = store.list_users(after, limit).await.unwrap();
            let ids: Vec<_> = page.users.iter().map(|user| user.chat_id).collect();
            (ids, page.total_registered)
        };
        assert_eq!(ids(None, 2).await, (vec![10, 20], 5));
        // Removing a user between two pages neither skips nor repeats another.
        store.unregister_user(9, 20, false).await.unwrap();
        assert_eq!(ids(Some(20), 2).await, (vec![30, 40], 4));
        assert_eq!(ids(Some(40), 2).await, (vec![50], 4));
        assert_eq!(ids(Some(50), 2).await, (vec![], 4));
        assert_eq!(store.counts().await.unwrap().registered, 4);
    }

    /// AC-010-1
    #[sqlx::test]
    async fn the_inbox_tells_which_chats_are_allowlisted_now(pool: PgPool) {
        let store = Store::new(pool);
        register(&store, 1, 5).await;
        stored(&store, &message_from(5, 11)).await;
        stored(&store, &message_from(42, 12)).await;
        for (allowlist, expected) in [
            (vec![42], [false, true]),
            (vec![5, 42], [true, true]),
            (vec![], [false, false]),
        ] {
            let allowlist = BTreeSet::from_iter(allowlist);
            let inbox = store.list_inbox(true, 10, &allowlist).await.unwrap();
            let actual: Vec<_> = inbox.items.iter().map(|item| item.allowlisted).collect();
            assert_eq!(actual, expected);
        }
    }

    /// AC-010-2, INV-9: `entries` arrive in this order, then one more.
    #[sqlx::test]
    async fn eviction_protects_allowlisted_chats_and_quiet_users(pool: PgPool) {
        let store = Store::new(pool.clone());
        for (update_id, chat_id) in [(9001, 5), (9002, 6)] {
            register(&store, update_id, chat_id).await;
        }
        let owner = |ids: std::ops::RangeInclusive<i64>| ids.map(|id| (42, id));
        let from =
            |chat_id: i64, ids: std::ops::RangeInclusive<i64>| ids.map(move |id| (chat_id, id));
        type Case<'a> = (&'a str, Vec<(i64, i64)>, Option<i64>, (i64, i64), i64);
        let cases: [Case; 5] = [
            (
                "an acknowledged entry goes first, even of an allowlisted chat",
                from(5, 1..=50).chain(owner(51..=100)).collect(),
                Some(70),
                (5, 101),
                70,
            ),
            (
                "then the oldest entry of the chat that floods",
                owner(1..=1)
                    .chain(from(6, 2..=2))
                    .chain(from(5, 3..=100))
                    .collect(),
                None,
                (42, 101),
                3,
            ),
            (
                "between equal floods, the older entry",
                owner(1..=20)
                    .chain(from(6, 21..=60))
                    .chain(from(5, 61..=100))
                    .collect(),
                None,
                (42, 101),
                21,
            ),
            (
                "with only allowlisted chats, the oldest entry",
                owner(1..=100).collect(),
                None,
                (42, 101),
                1,
            ),
            (
                "a public entry cannot replace an allowlisted one",
                owner(1..=100).collect(),
                None,
                (5, 101),
                101,
            ),
        ];
        for (name, entries, acknowledged, (chat_id, last), evicted) in cases {
            sqlx::query("TRUNCATE inbox, processed_updates")
                .execute(&pool)
                .await
                .unwrap();
            for (chat_id, id) in &entries {
                stored(&store, &message_from(*chat_id, *id)).await;
            }
            if let Some(id) = acknowledged {
                store.ack(id).await.unwrap();
            }
            assert_eq!(inbox_ids(&store).await.len(), 100, "{name}");
            stored(&store, &message_from(chat_id, last)).await;
            let expected: Vec<_> = (1..=101).filter(|id| *id != evicted).collect();
            assert_eq!(inbox_ids(&store).await, expected, "{name}");
        }
    }

    // ---- Migrations ----

    fn migration(version: i64, kind: MigrationType, sql: &'static str) -> Migration {
        Migration::new(version, "test".into(), kind, sql.into_sql_str(), false)
    }

    /// Everything the migrations define, except the record of them.
    async fn schema(pool: &PgPool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT format('%s.%s %s %s %s', table_name, column_name, data_type, is_nullable, \
               column_default) AS line \
             FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name <> '_sqlx_migrations' \
             UNION ALL SELECT format('%s %s', conrelid::regclass, pg_get_constraintdef(oid)) \
             FROM pg_constraint \
             WHERE connamespace = 'public'::regnamespace \
               AND conrelid <> '_sqlx_migrations'::regclass \
             UNION ALL SELECT indexdef FROM pg_indexes \
             WHERE schemaname = 'public' AND tablename <> '_sqlx_migrations' \
             ORDER BY line",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn recorded(pool: &PgPool) -> Vec<i64> {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// AC-011-2: a deployed database refuses a program whose migrations were
    /// edited. Add new ones here, and never change a line of a released one.
    #[test]
    fn released_migrations_are_unchanged() {
        let released = [
            (
                1,
                "e98499d632dd33edcfc40aa28e32991aa1bf70a5f041d421a5767101b4d5226a4de76b985caf8fa6c9d3332cdbecf566",
            ),
            (
                2,
                "22d3ba33c8aed249db6bbc54d35e8e3170d7f4b0609c85085092be56763ee72044ba0dfa147d28c7348ee8c53490a40d",
            ),
        ];
        let actual: Vec<_> = MIGRATOR
            .iter()
            .filter(|migration| !migration.migration_type.is_down_migration())
            .map(|migration| {
                let bytes = migration.checksum.iter();
                let checksum: String = bytes.map(|byte| format!("{byte:02x}")).collect();
                (migration.version, checksum)
            })
            .collect();
        assert_eq!(
            actual,
            released.map(|(version, checksum)| (version, checksum.to_owned()))
        );
    }

    /// AC-011-1
    #[sqlx::test(migrations = false)]
    async fn every_undo_script_restores_the_schema_before_it(pool: PgPool) {
        let store = Store::new(pool.clone());
        let mut undone = 0;
        let mut previous = 0;
        for up in MIGRATOR.iter() {
            if up.migration_type.is_down_migration() {
                continue;
            }
            if up.migration_type == MigrationType::ReversibleUp {
                let before = schema(&pool).await;
                MIGRATOR.run_to(up.version, &pool).await.unwrap();
                assert_ne!(schema(&pool).await, before, "{}", up.version);
                let result = store.undo_migrations(previous).await;
                assert_eq!(result, Ok(vec![up.version]));
                assert_eq!(schema(&pool).await, before, "{}", up.version);
                undone += 1;
            }
            MIGRATOR.run_to(up.version, &pool).await.unwrap();
            previous = up.version;
        }
        assert!(undone > 0);
    }

    /// AC-011-1
    #[sqlx::test(migrations = false)]
    async fn undo_goes_back_newest_first(pool: PgPool) {
        // The scripts work only in this order.
        let migrator = Migrator::with_migrations(vec![
            migration(
                1,
                MigrationType::Simple,
                "CREATE TABLE a (id int PRIMARY KEY)",
            ),
            migration(
                2,
                MigrationType::ReversibleUp,
                "CREATE TABLE b (id int REFERENCES a)",
            ),
            migration(2, MigrationType::ReversibleDown, "DROP TABLE b"),
            migration(
                3,
                MigrationType::ReversibleUp,
                "CREATE VIEW c AS SELECT id FROM b",
            ),
            migration(3, MigrationType::ReversibleDown, "DROP VIEW c"),
        ]);
        let store = Store::new(pool.clone());
        // Nothing is applied yet, so there is nothing to undo.
        assert_eq!(store.undo(&migrator, 1).await, Ok(vec![]));
        migrator.run(&pool).await.unwrap();
        assert_eq!(store.undo(&migrator, 3).await, Ok(vec![]));
        assert_eq!(store.undo(&migrator, 1).await, Ok(vec![3, 2]));
        assert_eq!(recorded(&pool).await, [1]);
        assert_eq!(store.undo(&migrator, 1).await, Ok(vec![]));
        migrator.run(&pool).await.unwrap();
        assert_eq!(recorded(&pool).await, [1, 2, 3]);
    }

    /// AC-011-2
    #[sqlx::test(migrations = false)]
    async fn an_undo_that_cannot_finish_changes_nothing(pool: PgPool) {
        let store = Store::new(pool.clone());
        let migrator = Migrator::with_migrations(vec![
            migration(1, MigrationType::Simple, "CREATE TABLE a (id int)"),
            migration(2, MigrationType::Simple, "CREATE TABLE b (id int)"),
            migration(3, MigrationType::ReversibleUp, "CREATE TABLE c (id int)"),
            migration(
                3,
                MigrationType::ReversibleDown,
                "DROP TABLE c; SELECT 1 / 0",
            ),
        ]);
        migrator.run(&pool).await.unwrap();
        let before = schema(&pool).await;
        for (target, mentions) in [
            (1, "migration 2 has no undo script"),
            (2, "division by zero"),
            (0, "migration 0 does not exist"),
            (4, "migration 4 does not exist"),
        ] {
            let error = store.undo(&migrator, target).await.unwrap_err();
            assert!(error.contains(mentions), "{error}");
            assert_eq!(schema(&pool).await, before);
            assert_eq!(recorded(&pool).await, [1, 2, 3]);
        }
    }

    /// AC-011-2
    #[sqlx::test(migrations = false)]
    async fn a_failing_migration_leaves_nothing_behind(pool: PgPool) {
        let migrator = Migrator::with_migrations(vec![
            migration(1, MigrationType::Simple, "CREATE TABLE a (id int)"),
            migration(
                2,
                MigrationType::Simple,
                "CREATE TABLE b (id int); SELECT 1 / 0",
            ),
        ]);
        assert!(migrator.run(&pool).await.is_err());
        assert_eq!(recorded(&pool).await, [1]);
        assert!(!schema(&pool).await.iter().any(|line| line.starts_with('b')));
    }
}
