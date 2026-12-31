//! Environment configuration. Empty and whitespace-only values count as unset.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use crate::models::Mode;

pub const DEFAULT_TELEGRAM_API_URL: &str = "https://api.telegram.org";
pub const DEFAULT_VIETCALENDAR_URL: &str = "https://vietcalendar.vinhthang.dev";
pub const DEFAULT_BOT_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_PORT: u16 = 8080;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    Invalid { name: &'static str, reason: String },
    MissingTelegramToken,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{name} is required but is unset or empty"),
            Self::Invalid { name, reason } => write!(f, "{name} is invalid: {reason}"),
            Self::MissingTelegramToken => write!(
                f,
                "TELEGRAM_BOT_TOKEN is required but is unset or empty; see docs/botfather_setup.md"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// A value that must not reach logs, so `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

pub struct Env(HashMap<String, String>);

impl Env {
    pub fn from_process() -> Self {
        Self(
            std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        )
    }

    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self(
            pairs
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
        )
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    fn require(&self, name: &'static str) -> Result<&str, ConfigError> {
        self.get(name).ok_or(ConfigError::Missing(name))
    }

    /// Comma-separated values. An empty entry is an error, since it usually
    /// means a value was lost.
    fn list<T>(
        &self,
        name: &'static str,
        parse: impl Fn(&str) -> Option<T>,
    ) -> Result<Vec<T>, ConfigError> {
        let Some(value) = self.get(name) else {
            return Ok(Vec::new());
        };
        value
            .split(',')
            .map(|entry| {
                let entry = entry.trim();
                parse(entry).ok_or_else(|| invalid(name, format!("unexpected entry {entry:?}")))
            })
            .collect()
    }

    fn base_url(&self, name: &'static str, default: &str) -> Result<String, ConfigError> {
        let value = self.get(name).unwrap_or(default);
        match reqwest::Url::parse(value) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => {
                Ok(value.trim_end_matches('/').to_owned())
            }
            _ => Err(invalid(name, "expected an http:// or https:// URL")),
        }
    }

    fn redis_url(&self) -> Result<Option<Secret>, ConfigError> {
        let name = "REDIS_URL";
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        // The client also accepts Unix sockets, and TLS is not compiled in.
        if value.starts_with("redis://") && redis::Client::open(value).is_ok() {
            Ok(Some(Secret::new(value)))
        } else {
            Err(invalid(name, "expected a redis:// URL"))
        }
    }

    /// The token has to survive a round trip through an HTTP header.
    fn auth_token(&self) -> Result<Secret, ConfigError> {
        let name = "MCP_AUTH_TOKEN";
        let value = self.require(name)?;
        if value.bytes().all(|byte| byte.is_ascii_graphic()) {
            Ok(Secret::new(value))
        } else {
            Err(invalid(name, "use printable ASCII without spaces"))
        }
    }
}

fn invalid(name: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        name,
        reason: reason.into(),
    }
}

#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub mode: Mode,
    pub telegram_token: Option<Secret>,
    pub telegram_api_url: String,
    pub webhook_secret: Option<Secret>,
    pub default_chat_id: Option<i64>,
    pub allowed_chat_ids: BTreeSet<i64>,
    pub auth_token: Secret,
    pub database_url: Secret,
    /// Absent when registrations are cached in memory only.
    pub redis_url: Option<Secret>,
    pub public_hosts: Vec<String>,
    pub vietcalendar_url: String,
    pub port: u16,
}

impl ServeConfig {
    pub fn from_env(env: &Env) -> Result<Self, ConfigError> {
        let telegram_token = env.get("TELEGRAM_BOT_TOKEN").map(Secret::new);
        let mode = match (env.get("DRY_RUN"), &telegram_token) {
            (Some("true"), _) | (None, None) => Mode::DryRun,
            (Some("false") | None, Some(_)) => Mode::Live,
            (Some("false"), None) => return Err(ConfigError::MissingTelegramToken),
            (Some(_), _) => return Err(invalid("DRY_RUN", "expected true or false")),
        };
        let default_chat_id = env
            .get("TELEGRAM_CHAT_ID")
            .map(|value| {
                value
                    .parse()
                    .map_err(|_| invalid("TELEGRAM_CHAT_ID", "expected an integer chat ID"))
            })
            .transpose()?;
        let port = env.get("PORT").map_or(Ok(DEFAULT_PORT), |value| {
            value
                .parse()
                .map_err(|_| invalid("PORT", "expected a port number"))
        })?;
        Ok(Self {
            mode,
            telegram_token,
            telegram_api_url: env.base_url("TELEGRAM_API_URL", DEFAULT_TELEGRAM_API_URL)?,
            webhook_secret: env.get("TELEGRAM_WEBHOOK_SECRET").map(Secret::new),
            default_chat_id,
            allowed_chat_ids: env
                .list("TELEGRAM_ALLOWED_CHAT_IDS", |entry| entry.parse().ok())?
                .into_iter()
                .collect(),
            auth_token: env.auth_token()?,
            database_url: database_url(env)?,
            redis_url: env.redis_url()?,
            public_hosts: env.list("PUBLIC_HOSTS", host_entry)?,
            vietcalendar_url: env.base_url("VIETCALENDAR_URL", DEFAULT_VIETCALENDAR_URL)?,
            port,
        })
    }
}

fn host_entry(entry: &str) -> Option<String> {
    let is_host = !entry.is_empty() && !entry.contains(['/', ' ']);
    is_host.then(|| entry.to_owned())
}

/// The only setting of `migrate`.
pub fn database_url(env: &Env) -> Result<Secret, ConfigError> {
    env.require("DATABASE_URL").map(Secret::new)
}

/// Settings for `check` and `webhook`, which ignore `DRY_RUN`.
#[derive(Debug, Clone)]
pub struct TelegramConfig {
    pub token: Secret,
    pub api_url: String,
}

impl TelegramConfig {
    pub fn from_env(env: &Env) -> Result<Self, ConfigError> {
        let token = env
            .get("TELEGRAM_BOT_TOKEN")
            .ok_or(ConfigError::MissingTelegramToken)?;
        Ok(Self {
            token: Secret::new(token),
            api_url: env.base_url("TELEGRAM_API_URL", DEFAULT_TELEGRAM_API_URL)?,
        })
    }
}

/// Settings for `mcp`, which never opens a database connection.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub auth_token: Secret,
    pub bot_url: String,
}

impl RemoteConfig {
    pub fn from_env(env: &Env) -> Result<Self, ConfigError> {
        Ok(Self {
            auth_token: env.auth_token()?,
            bot_url: env.base_url("BOT_URL", DEFAULT_BOT_URL)?,
        })
    }
}

/// The secret sent by `webhook set`, in the format Telegram accepts.
pub fn webhook_secret(env: &Env) -> Result<Secret, ConfigError> {
    let name = "TELEGRAM_WEBHOOK_SECRET";
    let value = env.require(name)?;
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    if value.len() <= 256 && value.bytes().all(allowed) {
        Ok(Secret::new(value))
    } else {
        Err(invalid(name, "use 1 to 256 of A-Z, a-z, 0-9, _ and -"))
    }
}

/// The URL given to `webhook set`. Telegram only delivers to HTTPS.
pub fn webhook_url(value: &str) -> Result<String, ConfigError> {
    match reqwest::Url::parse(value) {
        Ok(url) if url.scheme() == "https" => Ok(value.to_owned()),
        _ => Err(invalid("webhook URL", "expected an https:// URL")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUIRED: [(&str, &str); 2] = [
        ("MCP_AUTH_TOKEN", "auth"),
        ("DATABASE_URL", "postgres://u:p@db/bot"),
    ];

    fn serve(extra: &[(&str, &str)]) -> Result<ServeConfig, ConfigError> {
        let pairs = REQUIRED.iter().chain(extra).copied();
        ServeConfig::from_env(&Env::from_pairs(pairs))
    }

    fn invalid_name(result: Result<ServeConfig, ConfigError>) -> &'static str {
        match result {
            Err(ConfigError::Invalid { name, .. }) => name,
            other => panic!("expected an invalid value, got {other:?}"),
        }
    }

    #[test]
    fn mode_for_every_token_and_dry_run_combination() {
        let token = |value| ("TELEGRAM_BOT_TOKEN", value);
        let dry_run = |value| ("DRY_RUN", value);
        let dry = Ok((Mode::DryRun, false));
        let missing = Err(ConfigError::MissingTelegramToken);
        type Case<'a> = (&'a [(&'a str, &'a str)], Result<(Mode, bool), ConfigError>);
        let cases: [Case; 9] = [
            (&[], dry.clone()),
            (&[dry_run("true")], dry.clone()),
            (&[dry_run("false")], missing.clone()),
            (&[token("")], dry.clone()),
            (&[token(" "), dry_run("true")], dry),
            (&[token(""), dry_run("false")], missing),
            (&[token("1:a")], Ok((Mode::Live, true))),
            (&[token("1:a"), dry_run("true")], Ok((Mode::DryRun, true))),
            (&[token("1:a"), dry_run("false")], Ok((Mode::Live, true))),
        ];
        for (extra, expected) in cases {
            let actual = serve(extra).map(|c| (c.mode, c.telegram_token.is_some()));
            assert_eq!(actual, expected, "{extra:?}");
        }
    }

    #[test]
    fn dry_run_accepts_only_true_and_false() {
        for value in ["1", "yes", "TRUE", "falsee"] {
            assert_eq!(invalid_name(serve(&[("DRY_RUN", value)])), "DRY_RUN");
        }
    }

    #[test]
    fn required_values_must_be_set_and_not_empty() {
        for name in ["MCP_AUTH_TOKEN", "DATABASE_URL"] {
            let others = REQUIRED.iter().copied().filter(|(n, _)| *n != name);
            let unset = ServeConfig::from_env(&Env::from_pairs(others));
            assert_eq!(unset.unwrap_err(), ConfigError::Missing(name));
            for empty in ["", "  "] {
                assert_eq!(
                    serve(&[(name, empty)]).unwrap_err(),
                    ConfigError::Missing(name)
                );
            }
        }
    }

    #[test]
    fn auth_token_must_fit_in_a_header() {
        for value in ["two words", "mật-khẩu"] {
            assert_eq!(
                invalid_name(serve(&[("MCP_AUTH_TOKEN", value)])),
                "MCP_AUTH_TOKEN"
            );
        }
        let trailing_newline = serve(&[("MCP_AUTH_TOKEN", "auth\n")]).unwrap();
        assert_eq!(trailing_newline.auth_token.expose(), "auth");
    }

    #[test]
    fn chat_ids_are_comma_separated_integers() {
        let config = serve(&[
            ("TELEGRAM_ALLOWED_CHAT_IDS", "42, -1001234567890"),
            ("TELEGRAM_CHAT_ID", "42"),
        ])
        .unwrap();
        assert_eq!(
            config.allowed_chat_ids,
            BTreeSet::from([42, -1001234567890])
        );
        assert_eq!(config.default_chat_id, Some(42));

        let defaults = serve(&[]).unwrap();
        assert!(defaults.allowed_chat_ids.is_empty());
        assert_eq!(defaults.default_chat_id, None);

        for value in ["42,", "42,abc", "4.2", "@channel"] {
            let name = "TELEGRAM_ALLOWED_CHAT_IDS";
            assert_eq!(invalid_name(serve(&[(name, value)])), name, "{value}");
        }
        assert_eq!(
            invalid_name(serve(&[("TELEGRAM_CHAT_ID", "abc")])),
            "TELEGRAM_CHAT_ID"
        );
    }

    #[test]
    fn public_hosts_are_hosts_not_urls() {
        let config = serve(&[("PUBLIC_HOSTS", "bot.example.com, bot.example.com:8443")]).unwrap();
        assert_eq!(
            config.public_hosts,
            ["bot.example.com", "bot.example.com:8443"]
        );
        assert!(serve(&[]).unwrap().public_hosts.is_empty());
        for value in ["https://bot.example.com", "a.example/mcp", "a.example,,"] {
            assert_eq!(
                invalid_name(serve(&[("PUBLIC_HOSTS", value)])),
                "PUBLIC_HOSTS"
            );
        }
    }

    #[test]
    fn urls_and_port_have_defaults_and_are_checked() {
        let defaults = serve(&[]).unwrap();
        assert_eq!(defaults.vietcalendar_url, DEFAULT_VIETCALENDAR_URL);
        assert_eq!(defaults.telegram_api_url, DEFAULT_TELEGRAM_API_URL);
        assert_eq!(defaults.port, 8080);

        let config = serve(&[
            ("VIETCALENDAR_URL", "http://vietcalendar.apps.svc:8087/"),
            ("PORT", "9000"),
        ])
        .unwrap();
        assert_eq!(config.vietcalendar_url, "http://vietcalendar.apps.svc:8087");
        assert_eq!(config.port, 9000);

        for (name, value) in [
            ("VIETCALENDAR_URL", "vietcalendar"),
            ("VIETCALENDAR_URL", "ftp://calendar"),
            ("TELEGRAM_API_URL", "telegram"),
            ("PORT", "70000"),
        ] {
            assert_eq!(invalid_name(serve(&[(name, value)])), name, "{value}");
        }
    }

    /// AC-012-2
    #[test]
    fn redis_url_is_optional_and_checked_without_showing_it() {
        for extra in [&[][..], &[("REDIS_URL", " ")][..]] {
            assert!(serve(extra).unwrap().redis_url.is_none());
        }
        for value in ["redis://redis:6379", "redis://:hidden@redis/2"] {
            let config = serve(&[("REDIS_URL", value)]).unwrap();
            assert_eq!(config.redis_url.unwrap().expose(), value);
        }
        for value in [
            "http://:hidden@redis",
            "redis:6379",
            "redis://",
            "redis://:hidden@redis/first",
            "rediss://:hidden@redis",
            "unix:///hidden.sock",
        ] {
            let error = serve(&[("REDIS_URL", value)]).unwrap_err().to_string();
            assert!(error.contains("REDIS_URL"), "{error}");
            assert!(!error.contains("hidden"), "{error}");
        }
    }

    #[test]
    fn webhook_secret_unset_or_empty_is_none() {
        for extra in [&[][..], &[("TELEGRAM_WEBHOOK_SECRET", "")][..]] {
            assert!(serve(extra).unwrap().webhook_secret.is_none());
        }
    }

    #[test]
    fn debug_output_hides_secrets() {
        let config = serve(&[
            ("MCP_AUTH_TOKEN", "hidden-auth"),
            ("DATABASE_URL", "postgres://u:hidden-db@db/bot"),
            ("TELEGRAM_BOT_TOKEN", "1:hidden-bot"),
            ("TELEGRAM_WEBHOOK_SECRET", "hidden-hook"),
            ("REDIS_URL", "redis://:hidden-redis@redis"),
        ])
        .unwrap();
        let printed = format!("{config:?}");
        assert!(!printed.contains("hidden"), "{printed}");
        assert!(printed.contains("redacted"), "{printed}");
    }

    #[test]
    fn telegram_config_needs_a_token_whatever_dry_run_says() {
        for pairs in [
            &[][..],
            &[("TELEGRAM_BOT_TOKEN", "")][..],
            &[("DRY_RUN", "true")][..],
        ] {
            let error = TelegramConfig::from_env(&Env::from_pairs(pairs.iter().copied()));
            let message = error.unwrap_err().to_string();
            assert!(message.contains("TELEGRAM_BOT_TOKEN"), "{message}");
            assert!(message.contains("docs/botfather_setup.md"), "{message}");
        }
        let env = Env::from_pairs([("TELEGRAM_BOT_TOKEN", "1:a"), ("DRY_RUN", "true")]);
        assert_eq!(
            TelegramConfig::from_env(&env).unwrap().token.expose(),
            "1:a"
        );
    }

    #[test]
    fn remote_config_needs_only_the_auth_token() {
        let config = RemoteConfig::from_env(&Env::from_pairs([("MCP_AUTH_TOKEN", "a")])).unwrap();
        assert_eq!(config.bot_url, DEFAULT_BOT_URL);
        assert_eq!(
            RemoteConfig::from_env(&Env::from_pairs([])).unwrap_err(),
            ConfigError::Missing("MCP_AUTH_TOKEN")
        );
    }

    #[test]
    fn webhook_secret_format() {
        let secret =
            |value: &str| webhook_secret(&Env::from_pairs([("TELEGRAM_WEBHOOK_SECRET", value)]));
        assert_eq!(secret("Az09_-").unwrap().expose(), "Az09_-");
        assert!(secret(&"a".repeat(256)).is_ok());
        for value in [&"a".repeat(257), "a b", "a+b", "é"] {
            let message = secret(value).unwrap_err().to_string();
            assert!(message.contains("TELEGRAM_WEBHOOK_SECRET"), "{message}");
        }
        assert_eq!(
            secret("").unwrap_err(),
            ConfigError::Missing("TELEGRAM_WEBHOOK_SECRET")
        );
    }

    #[test]
    fn webhook_url_must_be_https() {
        let url = "https://bot.example.com/telegram/webhook";
        assert_eq!(webhook_url(url).unwrap(), url);
        for value in ["http://bot.example.com/hook", "bot.example.com", ""] {
            let message = webhook_url(value).unwrap_err().to_string();
            assert!(message.contains("webhook URL"), "{message}");
        }
    }
}
