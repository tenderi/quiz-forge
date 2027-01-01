//! `quiz-forge unused-media`: lists stored files that no question version,
//! proposal or open form refers to. It only reads; what to do with the files is
//! for whoever runs the instance to decide.

use anyhow::Context;
use sqlx::SqlitePool;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Unused {
    pub id: i64,
    pub kind: String,
    pub bytes: i64,
    pub sha256: String,
    pub created_at: String,
    pub uploader: Option<String>,
    pub in_group: Option<bool>,
    pub checked_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// In the database, but nothing uses them.
    pub unused: Vec<Unused>,
    /// On disk without a database row, such as an upload cut short.
    pub unknown: BTreeMap<PathBuf, u64>,
}

/// Every `media_id` anywhere in a JSON document.
fn media_ids(v: &serde_json::Value, out: &mut HashSet<i64>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, v) in m {
                match v.as_i64() {
                    Some(id) if k == "media_id" => {
                        out.insert(id);
                    }
                    _ => media_ids(v, out),
                }
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|v| media_ids(v, out)),
        _ => {}
    }
}

fn files(dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> anyhow::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files(&entry.path(), out)?;
        } else {
            out.push((entry.path(), entry.metadata()?.len()));
        }
    }
    Ok(())
}

pub async fn report(pool: &SqlitePool, media_dir: &Path) -> anyhow::Result<Report> {
    // Files first: one stored after this only shows up in the database, and
    // the other way round it would look like a file nobody knows.
    let mut on_disk = Vec::new();
    files(media_dir, &mut on_disk).with_context(|| format!("reading {}", media_dir.display()))?;
    let mut tx = pool.begin().await?;
    let rows: Vec<Unused> = sqlx::query_as(
        "SELECT m.id, m.kind, m.bytes, m.sha256, m.created_at,
                u.display_name AS uploader, u.in_group, u.checked_at
         FROM media m LEFT JOIN member u ON u.id = m.uploaded_by ORDER BY m.id",
    )
    .fetch_all(&mut *tx)
    .await?;
    let documents: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM question_version
         UNION ALL SELECT patch FROM proposal
         UNION ALL SELECT state FROM wizard_state",
    )
    .fetch_all(&mut *tx)
    .await?;
    drop(tx);
    let mut used = HashSet::new();
    for d in &documents {
        // One that can't be read might hold a reference, so don't guess.
        let v = serde_json::from_str(d).context("reading a stored question")?;
        media_ids(&v, &mut used);
    }
    let known: HashSet<&str> = rows.iter().map(|r| r.sha256.as_str()).collect();
    let unknown = on_disk
        .into_iter()
        .filter(|(p, _)| {
            p.file_name()
                .is_none_or(|n| !known.contains(n.to_string_lossy().as_ref()))
        })
        .collect();
    Ok(Report {
        unused: rows.into_iter().filter(|r| !used.contains(&r.id)).collect(),
        unknown,
    })
}

fn size(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{} kB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for u in &self.unused {
            let who = match (u.in_group, &u.checked_at) {
                (_, None) => "membership never checked",
                (Some(true), _) => "in the group",
                _ => "not in the group",
            };
            writeln!(
                f,
                "#{}  {}  {}  {}  by {:?} ({who})  {}",
                u.id,
                u.created_at.get(..10).unwrap_or(&u.created_at),
                u.kind,
                size(u.bytes as u64),
                u.uploader.as_deref().unwrap_or("nobody"),
                u.sha256,
            )?;
        }
        for (path, bytes) in &self.unknown {
            writeln!(
                f,
                "not in the database  {}  {}",
                size(*bytes),
                path.display()
            )?;
        }
        let total = self.unused.iter().map(|u| u.bytes as u64).sum::<u64>()
            + self.unknown.values().sum::<u64>();
        write!(
            f,
            "{} unused file(s), {} in all. Nothing was changed.",
            self.unused.len() + self.unknown.len(),
            size(total)
        )
    }
}
