//! Remembers whether a chat is registered: in memory, then in Redis.
//!
//! PostgreSQL stays the authority. It is read only when neither level knows.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use tokio::time::Instant;

use crate::config::Secret;

const MEMORY_LIFETIME: Duration = Duration::from_secs(30);
/// Anyone can cause a lookup, so the memory for them is limited.
const MEMORY_CAPACITY: usize = 10_000;
/// With the time in memory, an answer is used for less than 5 minutes.
const REDIS_LIFETIME_SECONDS: u64 = 240;
/// Longer than any entry written before the pause can live.
const REDIS_PAUSE: Duration = Duration::from_secs(250);
const REDIS_LIMIT: Duration = Duration::from_millis(100);
const TURNS: usize = 64;

/// What a finished change means for the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Registered,
    Removed,
    /// The chat was not registered before either.
    NotRegistered,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Registered(bool),
    /// A change may or may not have been committed: ask PostgreSQL each time.
    Unsure,
}

#[derive(Default)]
struct Memory {
    entries: HashMap<i64, (Answer, Instant)>,
    redis_paused_until: Option<Instant>,
}

impl Memory {
    fn get(&self, chat_id: i64) -> Option<Answer> {
        let (answer, expires) = self.entries.get(&chat_id)?;
        (Instant::now() < *expires).then_some(*answer)
    }

    fn has_room(&mut self) -> bool {
        if self.entries.len() >= MEMORY_CAPACITY {
            let now = Instant::now();
            self.entries.retain(|_, (_, expires)| now < *expires);
        }
        self.entries.len() < MEMORY_CAPACITY
    }

    fn put(&mut self, chat_id: i64, answer: Answer) {
        let expires = Instant::now() + MEMORY_LIFETIME;
        self.entries.insert(chat_id, (answer, expires));
    }
}

pub struct Registrations {
    memory: Mutex<Memory>,
    redis: Option<ConnectionManager>,
    /// Changes of one chat hold the same one, so that the last to be committed
    /// is also the last to be remembered.
    turns: [tokio::sync::Mutex<()>; TURNS],
}

impl Registrations {
    /// Connects to Redis in the background. Must be called inside a runtime.
    pub fn new(redis_url: Option<&Secret>) -> Result<Self, redis::RedisError> {
        let redis = match redis_url {
            None => None,
            Some(url) => {
                let config = ConnectionManagerConfig::new().set_max_delay(Duration::from_secs(1));
                let client = redis::Client::open(url.expose())?;
                let manager = ConnectionManager::new_lazy_with_config(client, config)?;
                let mut connecting = manager.clone();
                tokio::spawn(async move {
                    let pong = redis::cmd("PING").query_async::<()>(&mut connecting).await;
                    if let Err(error) = pong {
                        tracing::warn!(%error, "Redis is not reachable");
                    }
                });
                Some(manager)
            }
        };
        Ok(Self {
            memory: Mutex::default(),
            redis,
            turns: std::array::from_fn(|_| tokio::sync::Mutex::default()),
        })
    }

    /// Whether the chat is registered. `read` asks PostgreSQL and runs only if
    /// neither memory nor Redis knows.
    pub async fn lookup<E>(
        &self,
        chat_id: i64,
        read: impl Future<Output = Result<bool, E>>,
    ) -> Result<bool, E> {
        let known = self.memory().get(chat_id);
        match known {
            Some(Answer::Registered(registered)) => return Ok(registered),
            Some(Answer::Unsure) => return read.await,
            None => {}
        }
        if let Some(found) = self.read_redis(chat_id).await {
            match self.remember(chat_id, found) {
                Remembered::Before(Answer::Unsure) => {}
                Remembered::Before(Answer::Registered(registered)) => return Ok(registered),
                Remembered::Now | Remembered::Full => return Ok(found),
            }
        }
        let found = read.await?;
        match self.remember(chat_id, found) {
            Remembered::Before(Answer::Registered(registered)) => Ok(registered),
            Remembered::Now if found => {
                // Loses to an entry that a change wrote in the meantime.
                self.write_redis(chat_id, true, Some("NX")).await;
                Ok(found)
            }
            _ => Ok(found),
        }
    }

    /// Runs `work`, which commits a change, and remembers its `effect`. An error
    /// from `work` leaves open whether the change happened.
    pub async fn change<T, E>(
        &self,
        chat_id: i64,
        work: impl Future<Output = Result<T, E>>,
        effect: impl FnOnce(&T) -> Change,
    ) -> Result<T, E> {
        let _turn = self.turns[chat_id.unsigned_abs() as usize % TURNS]
            .lock()
            .await;
        let result = work.await;
        let (registered, condition) = match result.as_ref().map(effect) {
            Ok(Change::Nothing) => return result,
            Ok(Change::Registered) => (true, None),
            Ok(Change::Removed) => (false, None),
            // Redis has no limit, so a stranger must not add an entry there.
            Ok(Change::NotRegistered) => (false, Some("XX")),
            Err(_) => {
                let mut memory = self.memory();
                memory.put(chat_id, Answer::Unsure);
                memory.redis_paused_until = Some(Instant::now() + REDIS_PAUSE);
                return result;
            }
        };
        {
            let mut memory = self.memory();
            // Nor may a stranger exceed the limit of the memory.
            if condition.is_none() || memory.entries.contains_key(&chat_id) || memory.has_room() {
                memory.put(chat_id, Answer::Registered(registered));
            }
        }
        if !self.write_redis(chat_id, registered, condition).await {
            tracing::warn!("Redis missed a registration change and is ignored until it expires");
            self.memory().redis_paused_until = Some(Instant::now() + REDIS_PAUSE);
        }
        result
    }

    /// Keeps what a change has remembered since the lookup began.
    fn remember(&self, chat_id: i64, registered: bool) -> Remembered {
        let mut memory = self.memory();
        if let Some(answer) = memory.get(chat_id) {
            return Remembered::Before(answer);
        }
        if !memory.entries.contains_key(&chat_id) && !memory.has_room() {
            return Remembered::Full;
        }
        memory.put(chat_id, Answer::Registered(registered));
        Remembered::Now
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        // No code panics halfway through a change of the map.
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn read_redis(&self, chat_id: i64) -> Option<bool> {
        let mut command = redis::cmd("GET");
        command.arg(key(chat_id));
        let value: Option<Vec<u8>> = self.ask_redis(command).await?;
        match value?.as_slice() {
            b"1" => Some(true),
            b"0" => Some(false),
            _ => {
                tracing::warn!(chat_id, "Redis holds an unexpected value for a chat");
                None
            }
        }
    }

    /// Returns `false` only if Redis was asked and did not confirm.
    async fn write_redis(&self, chat_id: i64, registered: bool, condition: Option<&str>) -> bool {
        let mut command = redis::cmd("SET");
        command
            .arg(key(chat_id))
            .arg(i32::from(registered))
            .arg("EX")
            .arg(REDIS_LIFETIME_SECONDS);
        if let Some(condition) = condition {
            command.arg(condition);
        }
        !self.uses_redis() || self.ask_redis::<redis::Value>(command).await.is_some()
    }

    fn uses_redis(&self) -> bool {
        let paused = self.memory().redis_paused_until;
        self.redis.is_some() && paused.is_none_or(|until| until <= Instant::now())
    }

    /// Returns `None` if Redis is not in use or did not answer.
    async fn ask_redis<T: redis::FromRedisValue>(&self, command: redis::Cmd) -> Option<T> {
        let mut redis = self.redis.clone().filter(|_| self.uses_redis())?;
        let answer = tokio::time::timeout(REDIS_LIMIT, command.query_async(&mut redis)).await;
        let error = match answer {
            Ok(Ok(value)) => return Some(value),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "no answer in time".to_owned(),
        };
        tracing::warn!(error, "Redis failed, so the database decides");
        None
    }
}

enum Remembered {
    Now,
    /// The memory already had an answer, which was kept.
    Before(Answer),
    Full,
}

fn key(chat_id: i64) -> String {
    format!("vietcalendar-bot:registered:{chat_id}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use redis::AsyncCommands;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Semaphore;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A disposable server. Tests share it, so each uses its own chat.
    fn redis_url() -> String {
        std::env::var("REDIS_URL").expect("REDIS_URL names a disposable Redis")
    }

    fn some_chat() -> i64 {
        i64::from(uuid::Uuid::new_v4().as_fields().0) + 1
    }

    fn memory_only() -> Registrations {
        Registrations::new(None).unwrap()
    }

    fn with_redis(url: &str) -> Registrations {
        Registrations::new(Some(&Secret::new(url))).unwrap()
    }

    async fn redis() -> redis::aio::MultiplexedConnection {
        let client = redis::Client::open(redis_url()).unwrap();
        client.get_multiplexed_async_connection().await.unwrap()
    }

    /// PostgreSQL with one answer, counting how often it is asked.
    struct Database {
        registered: AtomicBool,
        reads: AtomicU32,
    }

    impl Database {
        fn new(registered: bool) -> Self {
            Self {
                registered: AtomicBool::new(registered),
                reads: AtomicU32::new(0),
            }
        }

        async fn lookup(&self, cache: &Registrations, chat_id: i64) -> bool {
            let read = async {
                self.reads.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(self.registered.load(Ordering::SeqCst))
            };
            cache.lookup(chat_id, read).await.unwrap()
        }

        fn reads(&self) -> u32 {
            self.reads.load(Ordering::SeqCst)
        }
    }

    async fn change(cache: &Registrations, chat_id: i64, change: Change) {
        let done = cache.change(chat_id, async { Ok::<_, ()>(()) }, |()| change);
        done.await.unwrap();
    }

    /// Moves the clock while real sockets are open. With a clock that stays
    /// paused, every timeout would fire at once.
    async fn skip(time: Duration) {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    }

    /// Forwards to Redis. While `deaf`, it swallows requests, and closes their
    /// connections afterwards.
    async fn flaky_redis() -> (String, Arc<AtomicBool>) {
        let url = redis_url();
        let target = url
            .trim_start_matches("redis://")
            .trim_end_matches('/')
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let deaf = Arc::new(AtomicBool::new(false));
        let state = deaf.clone();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let (target, deaf) = (target.clone(), state.clone());
                tokio::spawn(async move {
                    let mut server = TcpStream::connect(target).await.unwrap();
                    let (mut sent, mut answered) = ([0; 4096], [0; 4096]);
                    loop {
                        tokio::select! {
                            read = client.read(&mut sent) => {
                                let Ok(length @ 1..) = read else { return };
                                if deaf.load(Ordering::SeqCst) {
                                    while deaf.load(Ordering::SeqCst) {
                                        tokio::time::sleep(Duration::from_millis(5)).await;
                                    }
                                    return;
                                }
                                server.write_all(&sent[..length]).await.unwrap();
                            }
                            read = server.read(&mut answered) => {
                                let Ok(length @ 1..) = read else { return };
                                if client.write_all(&answered[..length]).await.is_err() { return }
                            }
                        }
                    }
                });
            }
        });
        (url, deaf)
    }

    /// AC-012-1
    #[tokio::test(start_paused = true)]
    async fn memory_reuses_an_answer_for_thirty_seconds() {
        for registered in [true, false] {
            let (cache, database) = (memory_only(), Database::new(registered));
            assert_eq!(database.lookup(&cache, 5).await, registered);
            tokio::time::advance(30 * SECOND - Duration::from_millis(1)).await;
            // The answer is old by now, but still in use.
            database.registered.store(!registered, Ordering::SeqCst);
            assert_eq!(database.lookup(&cache, 5).await, registered);
            assert_eq!(database.reads(), 1);
            assert_eq!(database.lookup(&cache, 6).await, !registered);
            assert_eq!(database.reads(), 2);

            tokio::time::advance(Duration::from_millis(1)).await;
            assert_eq!(database.lookup(&cache, 5).await, !registered);
            assert_eq!(database.reads(), 3);
        }
    }

    /// AC-012-1
    #[tokio::test(start_paused = true)]
    async fn a_change_replaces_the_answer_at_once() {
        let (cache, database) = (memory_only(), Database::new(false));
        assert!(!database.lookup(&cache, 5).await);
        change(&cache, 5, Change::Registered).await;
        assert!(database.lookup(&cache, 5).await);
        change(&cache, 5, Change::Nothing).await;
        assert!(database.lookup(&cache, 5).await);
        for effect in [Change::Removed, Change::Registered, Change::NotRegistered] {
            change(&cache, 5, effect).await;
            assert_eq!(
                database.lookup(&cache, 5).await,
                effect == Change::Registered
            );
        }
        change(&cache, 6, Change::NotRegistered).await;
        assert!(!database.lookup(&cache, 6).await);
        assert_eq!(database.reads(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn strangers_cannot_fill_the_memory_without_limit() {
        let (cache, database) = (memory_only(), Database::new(false));
        for chat_id in 1..=10_000 {
            database.lookup(&cache, chat_id).await;
        }
        assert_eq!(database.reads(), 10_000);
        // The next stranger is looked up every time, whatever they send.
        for reads in [10_001, 10_002] {
            change(&cache, 20_000, Change::NotRegistered).await;
            database.lookup(&cache, 20_000).await;
            assert_eq!(database.reads(), reads);
        }
        // A registration always counts, and known chats are still known.
        change(&cache, 20_001, Change::Registered).await;
        assert!(database.lookup(&cache, 20_001).await);
        change(&cache, 20_001, Change::NotRegistered).await;
        assert!(!database.lookup(&cache, 20_001).await);
        assert!(!database.lookup(&cache, 1).await);
        assert_eq!(database.reads(), 10_002);

        // Expired entries make room.
        tokio::time::advance(30 * SECOND).await;
        for _ in 0..2 {
            database.lookup(&cache, 20_000).await;
            assert_eq!(database.reads(), 10_003);
        }
    }

    /// INV-8
    #[tokio::test]
    async fn a_slow_lookup_cannot_bring_back_the_old_answer() {
        for url in [None, Some(redis_url())] {
            let cache = Arc::new(Registrations::new(url.map(Secret::new).as_ref()).unwrap());
            let chat_id = some_chat();
            let (started, finish) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
            let slow = tokio::spawn({
                let (cache, started, finish) = (cache.clone(), started.clone(), finish.clone());
                async move {
                    let read = async {
                        started.add_permits(1);
                        finish.acquire().await.unwrap().forget();
                        Ok::<_, ()>(true)
                    };
                    cache.lookup(chat_id, read).await
                }
            });
            started.acquire().await.unwrap().forget();
            change(&cache, chat_id, Change::Removed).await;
            finish.add_permits(1);
            assert_eq!(slow.await.unwrap(), Ok(false));

            let database = Database::new(true);
            assert!(!database.lookup(&cache, chat_id).await);
            assert_eq!(database.reads(), 0);
        }
    }

    /// INV-8: the answers of two overlapping changes must not swap.
    #[tokio::test]
    async fn changes_of_one_chat_take_turns() {
        let cache = Arc::new(memory_only());
        let (started, finish) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let first = tokio::spawn({
            let (cache, started, finish) = (cache.clone(), started.clone(), finish.clone());
            async move {
                let work = async {
                    started.add_permits(1);
                    finish.acquire().await.unwrap().forget();
                    Ok::<_, ()>(())
                };
                cache.change(5, work, |()| Change::Registered).await
            }
        });
        started.acquire().await.unwrap().forget();
        let second_ran = Arc::new(AtomicBool::new(false));
        let second = tokio::spawn({
            let (cache, second_ran) = (cache.clone(), second_ran.clone());
            async move {
                let work = async {
                    second_ran.store(true, Ordering::SeqCst);
                    Ok::<_, ()>(())
                };
                cache.change(5, work, |()| Change::Removed).await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!second_ran.load(Ordering::SeqCst));
        finish.add_permits(1);
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert!(!Database::new(true).lookup(&cache, 5).await);
    }

    /// AC-007-4, INV-8: the commit may or may not have happened.
    #[tokio::test]
    async fn an_unsure_chat_is_looked_up_every_time() {
        let (chat_id, mut redis) = (some_chat(), redis().await);
        let () = redis.set_ex(key(chat_id), 1, 240).await.unwrap();
        let (cache, database) = (with_redis(&redis_url()), Database::new(false));
        assert!(database.lookup(&cache, chat_id).await, "from Redis");
        let failed = cache.change(chat_id, async { Err::<(), _>("lost") }, |()| {
            Change::Removed
        });
        assert_eq!(failed.await, Err("lost"));
        for reads in [1, 2] {
            assert!(!database.lookup(&cache, chat_id).await);
            assert_eq!(database.reads(), reads);
        }
        // Then it is remembered again, but the entry in Redis is still ignored.
        skip(30 * SECOND).await;
        for _ in 0..2 {
            assert!(!database.lookup(&cache, chat_id).await);
            assert_eq!(database.reads(), 3);
        }
    }

    /// AC-012-1
    #[tokio::test]
    async fn redis_keeps_registered_chats_for_other_processes() {
        let (chat_id, stranger, mut redis) = (some_chat(), some_chat(), redis().await);
        let (first, database) = (with_redis(&redis_url()), Database::new(true));
        assert!(database.lookup(&first, chat_id).await);
        assert_eq!(database.reads(), 1);
        let value: String = redis.get(key(chat_id)).await.unwrap();
        let expiry: i64 = redis.ttl(key(chat_id)).await.unwrap();
        assert_eq!(value, "1");
        assert!((230..=240).contains(&expiry), "{expiry}");

        // Redis answers a new process, which then uses its own memory.
        let second = with_redis(&redis_url());
        assert!(database.lookup(&second, chat_id).await);
        let () = redis.del(key(chat_id)).await.unwrap();
        assert!(database.lookup(&second, chat_id).await);
        assert_eq!(database.reads(), 1);

        // Changes overwrite the entry, so the next process sees them too.
        for (effect, registered) in [(Change::Registered, true), (Change::Removed, false)] {
            change(&first, chat_id, effect).await;
            let expiry: i64 = redis.ttl(key(chat_id)).await.unwrap();
            assert!((230..=240).contains(&expiry), "{expiry}");
            let answer = database.lookup(&with_redis(&redis_url()), chat_id).await;
            assert_eq!(answer, registered);
        }
        assert_eq!(database.reads(), 1);

        // Strangers leave nothing behind, but a wrong entry is corrected.
        let nobody = Database::new(false);
        assert!(!nobody.lookup(&first, stranger).await);
        change(&first, stranger, Change::NotRegistered).await;
        assert!(!redis.exists::<_, bool>(key(stranger)).await.unwrap());
        let () = redis.set_ex(key(stranger), 1, 240).await.unwrap();
        change(&first, stranger, Change::NotRegistered).await;
        assert!(!nobody.lookup(&with_redis(&redis_url()), stranger).await);
        assert_eq!(nobody.reads(), 1);
    }

    /// AC-012-2
    #[tokio::test]
    async fn a_broken_redis_only_costs_a_database_read() {
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent = format!("redis://{}", silent.local_addr().unwrap());
        for url in ["redis://127.0.0.1:1", &silent] {
            let (cache, database) = (with_redis(url), Database::new(true));
            let started = std::time::Instant::now();
            assert!(database.lookup(&cache, 5).await);
            // One attempt to read and one to write, 100 ms each.
            let elapsed = started.elapsed();
            assert!(elapsed < Duration::from_millis(400), "{url} {elapsed:?}");
            assert!(database.lookup(&cache, 5).await);
            assert_eq!(database.reads(), 1);
        }

        let (chat_id, mut redis) = (some_chat(), redis().await);
        for odd in ["", "2", "true"] {
            let () = redis.set_ex(key(chat_id), odd, 240).await.unwrap();
            let (cache, database) = (with_redis(&redis_url()), Database::new(true));
            assert!(database.lookup(&cache, chat_id).await);
            assert_eq!(database.reads(), 1, "{odd:?}");
        }
    }

    /// AC-012-2, INV-8
    #[tokio::test]
    async fn redis_is_ignored_until_the_old_entry_has_expired() {
        let (chat_id, mut redis) = (some_chat(), redis().await);
        let (url, deaf) = flaky_redis().await;
        let (cache, database) = (with_redis(&url), Database::new(true));
        assert!(database.lookup(&cache, chat_id).await);

        // Redis misses the removal and is back at once with the old entry.
        deaf.store(true, Ordering::SeqCst);
        database.registered.store(false, Ordering::SeqCst);
        let started = std::time::Instant::now();
        change(&cache, chat_id, Change::Removed).await;
        assert!(started.elapsed() < Duration::from_millis(300));
        deaf.store(false, Ordering::SeqCst);
        assert_eq!(redis.get::<_, String>(key(chat_id)).await.unwrap(), "1");

        assert!(!database.lookup(&cache, chat_id).await);
        assert_eq!(database.reads(), 1);
        skip(31 * SECOND).await;
        assert!(!database.lookup(&cache, chat_id).await);
        skip(217 * SECOND).await;
        assert!(!database.lookup(&cache, chat_id).await);
        assert_eq!(database.reads(), 3);
        // Redis does not see the skipped time, so its entry is still there and
        // shows that Redis is in use again, once the connection is reopened.
        for _ in 0..5 {
            skip(31 * SECOND).await;
            if database.lookup(&cache, chat_id).await {
                return;
            }
        }
        panic!("Redis is still ignored");
    }
}
