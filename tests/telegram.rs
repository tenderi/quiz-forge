//! The teloxide glue against a stand-in for the Bot API on localhost.

mod common;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::any};
use common::*;
use quiz_forge::bot::tg::{self, TeloxideTelegram};
use quiz_forge::bot::{Chat, From, on_callback, on_text};
use quiz_forge::server;
use quiz_forge::service::{App, OutMessage, Telegram, TgError};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MEMBER: i64 = 1;
const OUTSIDER: i64 = 9;
const SONG: usize = 4096;

#[derive(Default)]
struct Api {
    /// Updates not handed out yet.
    updates: VecDeque<Value>,
    /// What the bot called, in order, without the polling.
    calls: Vec<String>,
    /// Size of every file the bot downloads, whatever was announced.
    file_bytes: usize,
    refuse_token: bool,
}

type Shared = Arc<Mutex<Api>>;

async fn answer(State(api): State<Shared>, Path(path): Path<String>, body: String) -> Response {
    if path.starts_with("file/") {
        let n = {
            let mut a = api.lock().unwrap();
            a.calls.push("download".into());
            a.file_bytes
        };
        let mut song = b"ID3\x04".to_vec();
        song.resize(n, 7);
        let chunks: Vec<std::io::Result<Vec<u8>>> =
            song.chunks(1024).map(|c| Ok(c.to_vec())).collect();
        return Body::from_stream(futures::stream::iter(chunks)).into_response();
    }
    let method = path.rsplit('/').next().unwrap().to_lowercase();
    let args: Value = serde_json::from_str(&body).unwrap_or_default();
    if method != "getupdates" {
        let text = args["text"].as_str().unwrap_or_default();
        api.lock().unwrap().calls.push(format!("{method} {text}"));
    }
    if api.lock().unwrap().refuse_token {
        let no = json!({"ok": false, "error_code": 401, "description": "Unauthorized"});
        return (StatusCode::UNAUTHORIZED, Json(no)).into_response();
    }
    let user = |id: &Value| json!({"id": id, "is_bot": false, "first_name": "U"});
    let result = match method.as_str() {
        "getme" => json!({
            "id": 42, "is_bot": true, "first_name": "b", "username": "quizbot",
            "can_join_groups": true, "can_read_all_group_messages": true,
            "supports_inline_queries": false, "can_connect_to_business": false,
            "has_main_web_app": false
        }),
        "getupdates" => {
            let next = api.lock().unwrap().updates.pop_front();
            if next.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            json!(next.into_iter().collect::<Vec<_>>())
        }
        "getchatmember" => {
            let here = args["user_id"] == json!(MEMBER);
            json!({"status": if here { "member" } else { "left" }, "user": user(&args["user_id"])})
        }
        "getfile" => json!({
            "file_id": "f", "file_unique_id": "u", "file_size": SONG, "file_path": "music/a.mp3"
        }),
        "sendmessage" => json!({
            "message_id": 9, "date": 1, "text": "x",
            "chat": {"id": args["chat_id"], "type": "private", "first_name": "U"}
        }),
        _ => json!(true),
    };
    Json(json!({"ok": true, "result": result})).into_response()
}

fn message(n: i64, from: i64, what: Value) -> Value {
    let mut m = json!({
        "message_id": n, "date": 1,
        "chat": {"id": from, "type": "private", "first_name": "U"},
        "from": {"id": from, "is_bot": false, "first_name": "U"},
    });
    m.as_object_mut()
        .unwrap()
        .extend(what.as_object().unwrap().clone());
    json!({"update_id": n, "message": m})
}

fn audio(n: i64, from: i64, announced: usize) -> Value {
    message(
        n,
        from,
        json!({"audio": {
            "file_id": "f", "file_unique_id": "u", "duration": 1,
            "file_size": announced, "mime_type": "audio/mpeg"
        }}),
    )
}

/// Serves the stand-in and returns a bot that talks to it.
async fn serve(api: Api) -> (Shared, teloxide::Bot) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let api: Shared = Arc::new(Mutex::new(api));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/{*path}", any(answer))
        .with_state(api.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let bot = teloxide::Bot::new("1:fake").set_api_url(url.parse().unwrap());
    (api, bot)
}

/// Runs the real bot loop against the stand-in until it has sent `replies`
/// messages, and returns what it called.
async fn run(h: &H, file_bytes: usize, updates: Vec<Value>, replies: usize) -> Vec<String> {
    let (api, bot) = serve(Api {
        updates: updates.into(),
        file_bytes,
        ..Default::default()
    })
    .await;
    let mut app: App = h.app.clone();
    app.tg = Arc::new(TeloxideTelegram { bot: bot.clone() });
    let now = h.now;
    app.clock = Arc::new(move || now);
    let task = tokio::spawn(tg::run(app, bot));
    let sent = || {
        let calls = &api.lock().unwrap().calls;
        calls
            .iter()
            .filter(|c| c.starts_with("sendmessage"))
            .count()
    };
    for _ in 0..400 {
        if sent() >= replies {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    task.abort();
    let calls = api.lock().unwrap().calls.clone();
    assert!(sent() >= replies, "too few replies: {calls:?}");
    calls
}

fn count(calls: &[String], what: &str) -> usize {
    calls.iter().filter(|c| c.starts_with(what)).count()
}

/// Leaves the member's /add form waiting for an audio file.
async fn waiting_for_audio(h: &H) {
    let u = From {
        id: MEMBER,
        name: "U".into(),
        username: None,
    };
    let say = |t: &'static str| on_text(&h.app, Chat::Private, MEMBER, &u, t, "quizbot", h.now);
    say("/add").await.unwrap();
    on_callback(&h.app, &u, "w:kind:audio", h.now)
        .await
        .unwrap();
    say("Mikä kappale?").await.unwrap();
    say("Finlandia").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_from_outside_the_group_is_not_fetched() {
    let h = h().await;
    let calls = run(&h, SONG, vec![audio(1, OUTSIDER, SONG)], 1).await;
    assert!(calls.iter().any(|c| c.contains("not in it")), "{calls:?}");
    assert_eq!(count(&calls, "getfile") + count(&calls, "download"), 0);
    assert_eq!(h.count("SELECT count(*) FROM media").await, 0);
    assert!(!h.app.cfg.media_dir().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_members_file_is_fetched_once_and_stored() {
    let h = h().await;
    waiting_for_audio(&h).await;
    let calls = run(&h, SONG, vec![audio(1, MEMBER, SONG)], 1).await;
    assert!(calls.iter().any(|c| c.contains("Got 1")), "{calls:?}");
    assert_eq!(count(&calls, "download"), 1);
    assert_eq!(h.count("SELECT bytes FROM media").await, SONG as i64);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_over_the_size_limit_are_not_kept() {
    let h = h_with(|c| c.media_max_audio_bytes = SONG as u64).await;
    waiting_for_audio(&h).await;
    // Announced as too big: not even looked up.
    let calls = run(&h, SONG, vec![audio(1, MEMBER, SONG + 1)], 1).await;
    assert!(calls.iter().any(|c| c.contains("too large")), "{calls:?}");
    assert_eq!(count(&calls, "getfile"), 0);
    // Bigger than announced: the download stops.
    let calls = run(&h, 50 * SONG, vec![audio(1, MEMBER, SONG)], 1).await;
    assert!(calls.iter().any(|c| c.contains("larger than")), "{calls:?}");
    assert_eq!(h.count("SELECT count(*) FROM media").await, 0);
}

/// A bug that only shows when a message goes out.
struct Broken;

#[async_trait::async_trait]
impl Telegram for Broken {
    async fn send(&self, _: i64, _: &OutMessage) -> Result<i64, TgError> {
        panic!("a bug in the bot")
    }
    async fn edit(&self, _: i64, _: i64, _: &OutMessage) -> Result<(), TgError> {
        Ok(())
    }
    async fn is_member(&self, _: i64, _: i64) -> Result<bool, TgError> {
        Ok(true)
    }
}

async fn healthz(socket: &std::path::Path) -> std::io::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::UnixStream::connect(socket).await?;
    s.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await?;
    let mut out = String::new();
    s.read_to_string(&mut out).await?;
    Ok(out)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_ends_when_the_bot_does() {
    let h = h().await;
    let socket = h.dir.path().join("web.sock");
    let (api, bot) = serve(Api::default()).await;
    let mut cfg = (*h.app.cfg).clone();
    cfg.listen = format!("unix:{}", socket.display());
    let app = App::new(h.app.db.clone(), cfg, Arc::new(Broken));
    let task = tokio::spawn(server::run(app, Some(bot), None));
    let mut up = String::new();
    for _ in 0..400 {
        if let Ok(r) = healthz(&socket).await {
            up = r;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(up.starts_with("HTTP/1.1 200"), "{up}");
    assert!(!task.is_finished());

    let help = |n| message(n, MEMBER, json!({"text": "/help"}));
    api.lock().unwrap().updates.extend([help(1), help(2)]);
    let ended = tokio::time::timeout(Duration::from_secs(30), task).await;
    let e = ended.expect("still running").unwrap().unwrap_err();
    assert!(e.to_string().contains("the bot stopped"), "{e:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_token_is_an_error_at_start() {
    let h = h().await;
    let (_, bot) = serve(Api {
        refuse_token: true,
        ..Default::default()
    })
    .await;
    let started = server::run(h.app.clone(), Some(bot), None);
    let e = tokio::time::timeout(Duration::from_secs(30), started)
        .await
        .expect("still trying")
        .unwrap_err();
    assert!(format!("{e:#}").contains("Invalid bot token"), "{e:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_button_data_gets_an_answer() {
    let h = h().await;
    let press = |n: i64, data: &str| {
        json!({"update_id": n, "callback_query": {
            "id": n.to_string(), "chat_instance": "1", "data": data,
            "from": {"id": MEMBER, "is_bot": false, "first_name": "U"}
        }})
    };
    let help = message(9, MEMBER, json!({"text": "/help"}));
    let updates = vec![press(1, "w"), press(2, ""), press(3, "wä"), help];
    let calls = run(&h, 0, updates, 1).await;
    assert_eq!(count(&calls, "answercallbackquery"), 3, "{calls:?}");
}
