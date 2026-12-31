use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use vietcalendar_bot::config::{
    Env, RemoteConfig, ServeConfig, TelegramConfig, database_url, webhook_secret, webhook_url,
};
use vietcalendar_bot::handlers;
use vietcalendar_bot::mcp::BotServer;
use vietcalendar_bot::remote::Remote;
use vietcalendar_bot::service::Service;
use vietcalendar_bot::store::Store;
use vietcalendar_bot::telegram::Telegram;

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(15);

type Failure = Box<dyn std::error::Error>;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP service (default)
    Serve,
    /// Offer the MCP tools on standard input and output, using the service at BOT_URL
    Mcp,
    /// Check the bot token with Telegram
    Check,
    /// Manage the Telegram webhook
    #[command(subcommand)]
    Webhook(Webhook),
    /// Inspect or undo changes to the database schema, which `serve` applies
    #[command(subcommand)]
    Migrate(Migrate),
}

#[derive(Subcommand)]
enum Webhook {
    /// Send updates to this HTTPS URL, ending in /telegram/webhook
    Set { url: String },
    /// Show the current webhook and its last error
    Info,
    /// Stop sending updates
    Delete,
}

#[derive(Subcommand)]
enum Migrate {
    /// List every migration and whether it is applied
    Status,
    /// Undo every migration above this version, deleting the data it added
    Undo { version: i64 },
}

#[tokio::main]
async fn main() -> ExitCode {
    // Standard output belongs to command results and the MCP protocol.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let env = Env::from_process();
    let result = match Cli::parse().command.unwrap_or(Command::Serve) {
        Command::Serve => serve(&env).await,
        Command::Mcp => mcp(&env).await,
        Command::Check => check(&env).await,
        Command::Webhook(action) => webhook(&env, action).await,
        Command::Migrate(action) => migrate(&env, action).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(env: &Env) -> Result<(), Failure> {
    let config = ServeConfig::from_env(env)?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let store = Store::connect(&config.database_url).await?;
    let service = Service::new(&config, store)?;
    let app = handlers::router(&config, service.clone());
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, config.port)).await?;
    tracing::info!(
        address = %listener.local_addr()?,
        mode = config.mode.as_str(),
        allowed_chats = config.allowed_chat_ids.len(),
        webhook = config.webhook_secret.is_some(),
        "listening"
    );

    // Not awaited: the bot works without the menu, also while Telegram does not.
    let menu = service.clone();
    tokio::spawn(async move { menu.update_menu().await });

    let (stopping, stopped) = oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("shutting down");
        let _ = stopping.send(());
    });
    let finished = async {
        server.await?;
        service.finish_work().await;
        std::io::Result::Ok(())
    };
    let limit = async {
        let _ = stopped.await;
        tokio::time::sleep(SHUTDOWN_LIMIT).await;
    };
    tokio::select! {
        result = finished => result?,
        () = limit => tracing::warn!("requests still running at the shutdown limit were cut off"),
    }
    Ok(())
}

async fn mcp(env: &Env) -> Result<(), Failure> {
    let remote = Remote::new(&RemoteConfig::from_env(env)?)?;
    let server = BotServer::remote(remote)
        .serve(rmcp::transport::stdio())
        .await?;
    server.waiting().await?;
    Ok(())
}

async fn check(env: &Env) -> Result<(), Failure> {
    print_result(telegram(env)?.get_me().await?)
}

async fn webhook(env: &Env, action: Webhook) -> Result<(), Failure> {
    let telegram = telegram(env)?;
    match action {
        Webhook::Set { url } => {
            let result = telegram
                .set_webhook(&webhook_url(&url)?, &webhook_secret(env)?)
                .await?;
            print_result(result)?;
            telegram.update_menu().await;
            Ok(())
        }
        Webhook::Info => print_result(telegram.get_webhook_info().await?),
        Webhook::Delete => print_result(telegram.delete_webhook().await?),
    }
}

async fn migrate(env: &Env, action: Migrate) -> Result<(), Failure> {
    let store = Store::open(&database_url(env)?).await?;
    print_result(match action {
        Migrate::Status => json!(store.migration_status().await?),
        Migrate::Undo { version } => json!({ "undone": store.undo_migrations(version).await? }),
    })
}

fn telegram(env: &Env) -> Result<Telegram, Failure> {
    let config = TelegramConfig::from_env(env)?;
    Ok(Telegram::new(&config.api_url, &config.token)?)
}

fn print_result(result: Value) -> Result<(), Failure> {
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
