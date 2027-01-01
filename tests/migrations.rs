//! Upgrading a database that is already in use. Everything in it is made up.

mod common;

use chrono::Duration;
use common::*;
use quiz_forge::db::{self, ts};
use quiz_forge::service::{App, AppError, TgError, auth, members, sha256_hex};
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;

/// A database as the first release left it: one question, and members in every
/// state there is, each with a web session (the cookie is "cookie-<id>").
async fn old_bank(h: &H) -> std::path::PathBuf {
    let only_first = h.dir.path().join("migrations");
    std::fs::create_dir_all(&only_first).unwrap();
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0001_initial.sql"),
        only_first.join("0001_initial.sql"),
    )
    .unwrap();
    let path = h.dir.path().join("quiz.db");
    let opts = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePool::connect_with(opts).await.unwrap();
    Migrator::new(only_first)
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();

    let ago = |d: Duration| Some(ts(h.now - d));
    let rows = [
        (1, "Just checked", true, ago(Duration::minutes(5))),
        (2, "Checked today", true, ago(Duration::hours(3))),
        (3, "Checked long ago", true, ago(Duration::days(40))),
        (4, "Never checked", true, None),
        (5, "Has left", false, ago(Duration::days(2))),
    ];
    for (id, name, in_group, checked) in rows {
        sqlx::query("INSERT INTO member (id, telegram_id, display_name, in_group, checked_at, created_at) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(id)
            .bind(id)
            .bind(name)
            .bind(in_group)
            .bind(checked)
            .bind(ts(h.now - Duration::days(60)))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO session (id_hash, member_id, csrf, created_at, last_seen_at, expires_at, checked_at) VALUES (?, ?, 'c', ?, ?, ?, ?)")
            .bind(sha256_hex(&format!("cookie-{id}")))
            .bind(id)
            .bind(ts(h.now - Duration::days(2)))
            .bind(ts(h.now - Duration::hours(1)))
            .bind(ts(h.now + Duration::days(20)))
            .bind(ts(h.now - Duration::days(2)))
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO member (id, display_name, kind, in_group, created_at) VALUES (6, 'Review agent', 'agent', 1, ?)")
        .bind(ts(h.now))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO question (id, author_id, status, created_at, updated_at) VALUES (1, 1, 'accepted', ?, ?)")
        .bind(ts(h.now))
        .bind(ts(h.now))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    path
}

async fn upgraded() -> H {
    let mut h = h().await;
    let path = old_bank(&h).await;
    let pool = db::open(&path).await.unwrap();
    h.app = App::new(pool, (*h.app.cfg).clone(), h.tg.clone());
    h
}

async fn let_in(h: &H, id: i64) -> Result<bool, AppError> {
    let m = members::get(&h.app, id).await.unwrap();
    members::ensure_in_group(&h.app, &m, h.now).await
}

async fn signed_in(h: &H, id: i64) -> Result<bool, AppError> {
    let s = auth::session(&h.app, &format!("cookie-{id}"), h.now).await;
    s.map(|s| s.is_some())
}

#[tokio::test]
async fn current_members_get_in_at_the_first_start() {
    let h = upgraded().await;
    h.tg.non_members.lock().unwrap().push(5);
    for id in 1..=4 {
        assert!(let_in(&h, id).await.unwrap(), "member {id}");
        assert!(signed_in(&h, id).await.unwrap(), "session of member {id}");
    }
    assert!(!let_in(&h, 5).await.unwrap());
    assert!(let_in(&h, 6).await.unwrap(), "the agent");
    assert_eq!(h.count("SELECT count(*) FROM member").await, 6);
    assert_eq!(h.count("SELECT count(*) FROM question").await, 1);
}

#[tokio::test]
async fn a_first_start_during_an_outage_signs_nobody_out() {
    let mut h = upgraded().await;
    *h.tg.membership_error.lock().unwrap() = Some(TgError::Transient("down".into()));
    for id in [1, 2] {
        assert!(let_in(&h, id).await.unwrap(), "confirmed today: {id}");
        assert!(signed_in(&h, id).await.unwrap());
    }
    for id in [3, 4] {
        let e = signed_in(&h, id).await.unwrap_err();
        assert!(matches!(e, AppError::Unavailable(_)), "member {id}: {e}");
    }
    // Their sessions are still there once Telegram answers.
    *h.tg.membership_error.lock().unwrap() = None;
    h.tick(Duration::minutes(2));
    for id in 1..=4 {
        assert!(signed_in(&h, id).await.unwrap(), "session of member {id}");
    }
}

/// The first release's migration has run on real databases, and sqlx refuses
/// to start on one whose migrations have changed since. Add a file instead.
#[test]
fn the_first_migration_is_never_edited() {
    let sql = include_str!("../migrations/0001_initial.sql");
    assert_eq!(
        sha256_hex(sql),
        "db59764fa768beccd4b9ced3692cb232334ca4e1928eadbc0be105805f4ed771"
    );
}
