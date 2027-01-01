//! quiz-forge: serve | migrate | backup | unused-media | check-config. See docs/DESIGN.md.

use anyhow::Context;
use quiz_forge::agent::{ReviewProvider, anthropic::Anthropic};
use quiz_forge::config::Config;
use quiz_forge::service::telegram::FakeTelegram;
use quiz_forge::service::{App, Telegram, questions};
use std::sync::Arc;

const USAGE: &str =
    "usage: quiz-forge [serve | migrate | backup <dir> | unused-media | check-config | --version]

Configuration comes from the environment, or a .env file in the working
directory. See .env.example.";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn,teloxide=warn,hyper=warn,reqwest=warn".into()),
        )
        .init();
    // teloxide and reqwest bring different rustls crypto backends; pick one.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str).unwrap_or("serve") {
        "serve" => serve().await,
        "migrate" => {
            let cfg = Config::from_env()?;
            open(&cfg).await?;
            println!("database at {} is up to date", cfg.db_path().display());
            Ok(())
        }
        "backup" => {
            let dir = args.get(1).context("backup needs a target directory")?;
            let cfg = Config::from_env()?;
            let pool = open(&cfg).await?;
            let out = quiz_forge::backup::run(
                &pool,
                &cfg.media_dir(),
                std::path::Path::new(dir),
                chrono::Utc::now(),
            )
            .await?;
            println!("{out}");
            Ok(())
        }
        "unused-media" => {
            let cfg = Config::from_env()?;
            let pool = quiz_forge::db::open_read_only(&cfg.db_path()).await?;
            let report = quiz_forge::unused_media::report(&pool, &cfg.media_dir()).await?;
            println!("{report}");
            Ok(())
        }
        "check-config" => {
            let cfg = Config::from_env()?;
            println!(
                "group {} · {} · data in {} · agent {}",
                cfg.group_chat_id,
                cfg.public_base_url,
                cfg.data_dir.display(),
                if cfg.agent.enabled { "on" } else { "off" }
            );
            Ok(())
        }
        "--version" | "version" => {
            println!("quiz-forge {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

async fn open(cfg: &Config) -> anyhow::Result<sqlx::SqlitePool> {
    std::fs::create_dir_all(&cfg.data_dir)
        .with_context(|| format!("creating {}", cfg.data_dir.display()))?;
    quiz_forge::db::open(&cfg.db_path()).await
}

async fn serve() -> anyhow::Result<()> {
    let cfg = Config::from_env()?;
    let pool = open(&cfg).await?;
    let bot = cfg.telegram_token.clone().map(teloxide::Bot::new);
    let tg: Arc<dyn Telegram> = match &bot {
        Some(b) => Arc::new(quiz_forge::bot::tg::TeloxideTelegram { bot: b.clone() }),
        None => {
            tracing::warn!(
                "TELEGRAM_BOT_TOKEN is not set: running without Telegram (messages are dropped)"
            );
            Arc::new(FakeTelegram::default())
        }
    };
    let provider: Option<Arc<dyn ReviewProvider>> = cfg
        .agent
        .enabled
        .then(|| Arc::new(Anthropic::new(cfg.agent.clone())) as Arc<dyn ReviewProvider>);
    let app = App::new(pool, cfg, tg);
    questions::seed_themes(&app, app.now()).await?;
    quiz_forge::server::run(app, bot, provider).await
}
