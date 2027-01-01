//! `quiz-forge serve`: the web app, the bot and the scheduler in one process.

use crate::agent::ReviewProvider;
use crate::service::App;
use anyhow::Context;
use std::sync::Arc;
use teloxide::Bot;

/// Runs until Ctrl-C, or until the bot stops. Without the bot nobody can vote
/// or sign in, so that's an error, and the service manager starts a fresh
/// process.
pub async fn run(
    app: App,
    bot: Option<Bot>,
    provider: Option<Arc<dyn ReviewProvider>>,
) -> anyhow::Result<()> {
    tokio::spawn(crate::scheduler::run(app.clone(), provider));
    tokio::select! {
        r = serve_web(app.clone()) => r,
        e = bot_end(app, bot) => Err(e),
    }
}

/// Why the bot stopped. Waits for ever if there is none.
async fn bot_end(app: App, bot: Option<Bot>) -> anyhow::Error {
    let Some(bot) = bot else {
        return std::future::pending().await;
    };
    // In a task of its own, so that a panic ends up here.
    let why = match tokio::spawn(crate::bot::tg::run(app, bot)).await {
        Ok(Ok(())) => anyhow::anyhow!("it finished"),
        Ok(Err(e)) => e,
        Err(e) => e.into(),
    };
    why.context("the bot stopped")
}

async fn serve_web(app: App) -> anyhow::Result<()> {
    let listen = app.cfg.listen.clone();
    let router = crate::web::router(app);
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    if let Some(path) = listen.strip_prefix("unix:") {
        let _ = std::fs::remove_file(path);
        let listener =
            tokio::net::UnixListener::bind(path).with_context(|| format!("binding {path}"))?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
        }
        tracing::info!("web app on unix:{path}");
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
    } else {
        let listener = tokio::net::TcpListener::bind(&listen)
            .await
            .with_context(|| format!("binding {listen}"))?;
        tracing::info!("web app on http://{}", listener.local_addr()?);
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
    }
    Ok(())
}
