//! teloxide glue: the real [`Telegram`] implementation and the update loop.
//! Kept thin; the logic lives in `bot/mod.rs`.

use super::{Chat, From, Offer, on_callback, on_media, on_text};
use crate::domain::model::MediaKind;
use crate::service::telegram::Attachment;
use crate::service::{App, Button, OutMessage, Telegram, TgError, media};
use async_trait::async_trait;
use futures::TryStreamExt;
use teloxide::net::Download;
use teloxide::prelude::*;
use teloxide::types::{
    BotCommand, ChatId, FileId, FileMeta, InlineKeyboardButton, InlineKeyboardMarkup, InputFile,
    LinkPreviewOptions, Me, MessageId, ParseMode, UserId,
};
use teloxide::{ApiError, RequestError};

pub struct TeloxideTelegram {
    pub bot: Bot,
}

pub fn markup(buttons: &[Vec<Button>]) -> Option<InlineKeyboardMarkup> {
    if buttons.is_empty() {
        return None;
    }
    let rows: Vec<Vec<InlineKeyboardButton>> = buttons
        .iter()
        .map(|row| {
            row.iter()
                .filter_map(|b| match b {
                    Button::Callback { text, data } => {
                        Some(InlineKeyboardButton::callback(text.clone(), data.clone()))
                    }
                    Button::Url { text, url } => url::Url::parse(url)
                        .ok()
                        .map(|u| InlineKeyboardButton::url(text.clone(), u)),
                })
                .collect()
        })
        .collect();
    Some(InlineKeyboardMarkup::new(rows))
}

pub fn map_err(e: RequestError) -> TgError {
    match e {
        RequestError::RetryAfter(s) => TgError::RetryAfter(s.seconds()),
        RequestError::Network(e) => TgError::Transient(e.to_string()),
        RequestError::Io(e) => TgError::Transient(e.to_string()),
        RequestError::MigrateToChatId(id) => TgError::Permanent(format!(
            "the group became a supergroup; set TELEGRAM_GROUP_ID={id}"
        )),
        RequestError::Api(api) => TgError::Permanent(api.to_string()),
        other => TgError::Transient(other.to_string()),
    }
}

fn no_preview() -> LinkPreviewOptions {
    LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    }
}

#[async_trait]
impl Telegram for TeloxideTelegram {
    async fn send(&self, chat_id: i64, msg: &OutMessage) -> Result<i64, TgError> {
        let chat = ChatId(chat_id);
        let kb = markup(&msg.buttons);
        let sent = match &msg.file {
            Some(Attachment { path, audio: true }) => {
                let mut r = self
                    .bot
                    .send_audio(chat, InputFile::file(path.clone()))
                    .caption(msg.html.clone())
                    .parse_mode(ParseMode::Html);
                if let Some(k) = kb {
                    r = r.reply_markup(k);
                }
                r.await
            }
            Some(Attachment { path, audio: false }) => {
                let mut r = self
                    .bot
                    .send_photo(chat, InputFile::file(path.clone()))
                    .caption(msg.html.clone())
                    .parse_mode(ParseMode::Html);
                if let Some(k) = kb {
                    r = r.reply_markup(k);
                }
                r.await
            }
            None => {
                let mut r = self
                    .bot
                    .send_message(chat, msg.html.clone())
                    .parse_mode(ParseMode::Html)
                    .link_preview_options(no_preview());
                if let Some(k) = kb {
                    r = r.reply_markup(k);
                }
                r.await
            }
        };
        sent.map(|m| i64::from(m.id.0)).map_err(map_err)
    }

    async fn edit(&self, chat_id: i64, message_id: i64, msg: &OutMessage) -> Result<(), TgError> {
        let mut r = self
            .bot
            .edit_message_text(
                ChatId(chat_id),
                MessageId(message_id as i32),
                msg.html.clone(),
            )
            .parse_mode(ParseMode::Html)
            .link_preview_options(no_preview());
        // Leaving the markup out removes the buttons, which is what a closed card wants.
        if let Some(k) = markup(&msg.buttons) {
            r = r.reply_markup(k);
        }
        match r.await {
            Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Ok(()),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn is_member(&self, chat_id: i64, user_id: i64) -> Result<bool, TgError> {
        match self
            .bot
            .get_chat_member(ChatId(chat_id), UserId(user_id as u64))
            .await
        {
            Ok(m) => Ok(m.kind.is_present()),
            Err(RequestError::Api(ApiError::UserNotFound)) => Ok(false),
            Err(e) => Err(map_err(e)),
        }
    }
}

#[derive(Clone)]
struct BotName(String);

/// Asks who the bot is, until Telegram answers. Only a refused token is final.
async fn who_am_i(bot: &Bot) -> Result<Me, RequestError> {
    loop {
        match bot.get_me().await {
            Err(e) if !matches!(e, RequestError::Api(ApiError::InvalidToken)) => {
                tracing::warn!("starting the bot failed, trying again in 10 s: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
            answer => return answer,
        }
    }
}

/// Runs the bot. This only returns (or panics) when the bot can't go on, and
/// then the process should end too: see [`crate::server::run`].
pub async fn run(app: App, bot: Bot) -> anyhow::Result<()> {
    let me = who_am_i(&bot).await?;
    let name = BotName(me.user.username.clone().unwrap_or_default());
    tracing::info!("bot @{} started", name.0);
    let commands = super::COMMANDS
        .iter()
        .map(|(c, d)| BotCommand::new(*c, *d))
        .collect::<Vec<_>>();
    // Only the `/` menu depends on this, so a failure doesn't stop the bot.
    if let Err(e) = bot.set_my_commands(commands).await {
        tracing::warn!("registering the command menu failed: {e}");
    }
    let handler = dptree::entry()
        .branch(Update::filter_message().endpoint(handle_message))
        .branch(Update::filter_callback_query().endpoint(handle_callback));
    Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![app, name])
        .default_handler(|_| async {})
        .build()
        .dispatch()
        .await;
    Ok(())
}

fn from_user(u: &teloxide::types::User) -> From {
    From {
        id: u.id.0 as i64,
        name: u.full_name(),
        username: u.username.clone(),
    }
}

async fn send_all(app: &App, sends: super::Sends) {
    for (chat, msg) in sends {
        if let Err(e) = app.tg.send(chat, &msg).await {
            tracing::warn!("reply to {chat} failed: {e}");
        }
    }
}

/// The photo, audio file or voice note in a message.
fn offered(msg: &Message) -> Option<(&FileMeta, MediaKind)> {
    if let Some(p) = msg.photo().and_then(|ps| ps.last()) {
        Some((&p.file, MediaKind::Image))
    } else if let Some(a) = msg.audio() {
        Some((&a.file, MediaKind::Audio))
    } else {
        msg.voice().map(|v| (&v.file, MediaKind::Audio))
    }
}

/// Downloads a file, giving up once it's over `max` bytes.
async fn download(bot: &Bot, file_id: FileId, max: u64) -> anyhow::Result<Vec<u8>> {
    let file = bot.get_file(file_id).await?;
    let mut chunks = bot.download_file_stream(&file.path);
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = chunks.try_next().await? {
        if (buf.len() + chunk.len()) as u64 > max {
            anyhow::bail!("it's larger than {} MB", max / 1024 / 1024);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn handle_message(bot: Bot, msg: Message, app: App, name: BotName) -> ResponseResult<()> {
    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    if user.is_bot {
        return Ok(());
    }
    let from = from_user(user);
    let chat = if msg.chat.is_private() {
        Chat::Private
    } else if msg.chat.id.0 == app.cfg.group_chat_id {
        Chat::Group
    } else {
        Chat::Other
    };
    let now = app.now();
    let result = if let Some(t) = msg.text() {
        on_text(&app, chat, msg.chat.id.0, &from, t, &name.0, now)
            .await
            .map_err(anyhow::Error::from)
    } else if chat == Chat::Private
        && let Some((file, kind)) = offered(&msg)
    {
        let offer = Offer {
            kind,
            // teloxide's stand-in for a size Telegram left out
            bytes: (file.size != u32::MAX).then_some(u64::from(file.size)),
        };
        let fetch = download(&bot, file.id.clone(), media::max_bytes(&app, kind));
        on_media(&app, &from, offer, fetch, now)
            .await
            .map_err(anyhow::Error::from)
    } else {
        Ok(vec![])
    };
    match result {
        Ok(sends) => send_all(&app, sends).await,
        Err(e) => {
            tracing::error!("handling a message failed: {e:#}");
            let _ = bot
                .send_message(
                    msg.chat.id,
                    "Something went wrong on my side. Try again in a moment.",
                )
                .await;
        }
    }
    Ok(())
}

async fn handle_callback(bot: Bot, q: CallbackQuery, app: App) -> ResponseResult<()> {
    let from = from_user(&q.from);
    let data = q.data.clone().unwrap_or_default();
    let reply = on_callback(&app, &from, &data, app.now()).await;
    let toast = match reply {
        Ok(r) => {
            send_all(&app, r.sends).await;
            r.toast
        }
        Err(e) => {
            tracing::error!("handling a button failed: {e:#}");
            "Something went wrong on my side.".to_string()
        }
    };
    let mut ans = bot.answer_callback_query(q.id.clone());
    if !toast.is_empty() {
        ans = ans.text(toast);
    }
    let _ = ans.await;
    app.outbox_wake.notify_one();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_conversion() {
        assert!(markup(&[]).is_none());
        let k = markup(&[vec![
            Button::Callback {
                text: "a".into(),
                data: "x".into(),
            },
            Button::Url {
                text: "u".into(),
                url: "https://example.org".into(),
            },
            Button::Url {
                text: "bad".into(),
                url: "not a url".into(),
            },
        ]])
        .unwrap();
        assert_eq!(k.inline_keyboard[0].len(), 2);
    }

    #[test]
    fn error_mapping() {
        assert_eq!(
            map_err(RequestError::RetryAfter(
                teloxide::types::Seconds::from_seconds(3)
            )),
            TgError::RetryAfter(3)
        );
        assert!(matches!(
            map_err(RequestError::Api(ApiError::BotBlocked)),
            TgError::Permanent(_)
        ));
        assert!(
            matches!(map_err(RequestError::MigrateToChatId(ChatId(-5))), TgError::Permanent(m) if m.contains("-5"))
        );
        assert!(matches!(
            map_err(RequestError::Io(std::sync::Arc::new(
                std::io::Error::other("x")
            ))),
            TgError::Transient(_)
        ));
    }
}
