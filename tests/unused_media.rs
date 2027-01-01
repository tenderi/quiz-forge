//! `quiz-forge unused-media`, on a made-up bank on disk.

mod common;

use common::*;
use quiz_forge::bot::{Chat, From, Offer, on_callback, on_media, on_text};
use quiz_forge::config::Config;
use quiz_forge::domain::model::{Kind, MediaKind, MediaRef, Part};
use quiz_forge::service::{App, media, questions};
use quiz_forge::unused_media::report;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn png(i: u8) -> Vec<u8> {
    [PNG, &[i]].concat()
}

fn image(media_id: i64) -> MediaRef {
    MediaRef {
        media_id,
        kind: MediaKind::Image,
        start_s: None,
        end_s: None,
    }
}

/// Every file under `dir` with its contents.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(snapshot(&p));
        } else {
            out.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
    out
}

/// A bank on disk with files used in every way there is, plus three unused:
/// one from a member, one from someone who isn't, and one without a record.
async fn bank() -> H {
    let mut h = h().await;
    let cfg = Config::for_tests(h.dir.path().join("data"));
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    let db = quiz_forge::db::open(&cfg.db_path()).await.unwrap();
    h.app = App::new(db, cfg, h.tg.clone());
    questions::seed_themes(&h.app, h.now).await.unwrap();
    let a = h.member(1, "Aino").await;
    let b = h.member(2, "Bo").await;
    let mut ids = vec![];
    for i in 0..5 {
        let m = media::store(&h.app, &png(i), a.id, h.now).await.unwrap();
        ids.push(m.id);
    }

    // 0: a question's picture, and still in its history after an edit to 1
    let q = image_q("Kuka on kuvassa?", "Sibelius", "music", ids[0]);
    let qid = h.submitted(&a, q.clone()).await;
    let mut edited = q.clone();
    edited.media = vec![image(ids[1])];
    questions::edit(&h.app, qid, &a, edited.clone(), "", h.now)
        .await
        .unwrap();
    // 2: only in a proposal
    edited.media = vec![image(ids[2])];
    questions::edit(&h.app, qid, &b, edited, "", h.now)
        .await
        .unwrap();
    assert_eq!(h.count("SELECT count(*) FROM proposal").await, 1);
    // 3 and 0: the parts of a set
    let mut set = themed("Nimeä säveltäjät", "", "music", Kind::Image, 3);
    set.parts = [(ids[3], "Merikanto"), (ids[0], "Saariaho")]
        .map(|(id, answer)| Part {
            answer: answer.into(),
            points: 1,
            media: vec![image(id)],
            ..Default::default()
        })
        .into();
    h.submitted(&b, set).await;
    // one more in a form that isn't finished
    let u = From {
        id: 2,
        name: "Bo".into(),
        username: None,
    };
    for t in ["/add", "w:kind:image", "Kuka tämä on?", "Madetoja"] {
        if t.starts_with("w:") {
            on_callback(&h.app, &u, t, h.now).await.unwrap();
        } else {
            on_text(&h.app, Chat::Private, 2, &u, t, "b", h.now)
                .await
                .unwrap();
        }
    }
    let offer = Offer {
        kind: MediaKind::Image,
        bytes: None,
    };
    let r = on_media(&h.app, &u, offer, async { Ok(png(50)) }, h.now).await;
    assert!(r.unwrap()[0].1.html.contains("Got 1"));

    // ids[4] is in no question. Neither is this one, from someone outside.
    sqlx::query("INSERT INTO member (id, telegram_id, display_name, in_group, checked_at, created_at) VALUES (77, 77, 'X' || char(27) || '[2J', 0, '2026-10-01T12:00:00.000000Z', '2026-10-01T12:00:00.000000Z')")
        .execute(&h.app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO media (sha256, mime, kind, bytes, uploaded_by, created_at) VALUES ('feed', 'audio/mpeg', 'audio', 3000000, 77, '2026-10-02T12:00:00.000000Z')")
        .execute(&h.app.db)
        .await
        .unwrap();
    let dir = h.app.cfg.media_dir().join("ab");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".abcd.tmp"), b"half a file").unwrap();
    h
}

#[tokio::test]
async fn lists_only_what_nothing_refers_to() {
    let h = bank().await;
    let r = report(&h.app.db, &h.app.cfg.media_dir()).await.unwrap();
    let who: Vec<_> = r.unused.iter().map(|u| u.uploader.as_deref()).collect();
    assert_eq!(r.unused.len(), 2, "{r}");
    assert_eq!(r.unused[0].id, 5);
    assert_eq!(who[0], Some("Aino"));
    assert_eq!(r.unused[1].sha256, "feed");
    let unknown: Vec<_> = r.unknown.keys().collect();
    assert_eq!(unknown, [&h.app.cfg.media_dir().join("ab/.abcd.tmp")]);
}

#[tokio::test]
async fn the_command_reads_and_changes_nothing() {
    let h = bank().await;
    h.app.db.close().await;
    let data = h.app.cfg.data_dir.clone();
    let before = snapshot(&data);
    let run = |dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_quiz-forge"))
            .arg("unused-media")
            .current_dir(h.dir.path())
            .env("TELEGRAM_GROUP_ID", "-100")
            .env("DATA_DIR", dir)
            .output()
            .unwrap()
    };
    let out = run(&data);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{text}");
    assert!(text.contains("by \"Aino\" (in the group)"), "{text}");
    assert!(text.contains("(not in the group)"), "{text}");
    assert!(!text.contains('\u{1b}'), "names are printed escaped");
    assert!(text.contains("3 unused file(s), 2.9 MB in all. Nothing was changed."));
    let after = snapshot(&data);
    for (path, bytes) in &before {
        assert_eq!(after.get(path), Some(bytes), "{}", path.display());
    }

    // No database there: an error, not a new one.
    let missing = h.dir.path().join("elsewhere");
    assert!(!run(&missing).status.success());
    assert!(!missing.exists());

    let ro = quiz_forge::db::open_read_only(&h.app.cfg.db_path())
        .await
        .unwrap();
    assert!(sqlx::query("DELETE FROM media").execute(&ro).await.is_err());
}
