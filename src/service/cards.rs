//! Telegram message rendering: vote cards and house-rule reactions.

use super::questions::{self, round_row, round_votes};
use super::{App, Button, OutMessage, Result, esc};
use crate::db::parse_ts;
use crate::domain::dedupe::{Band, Match};
use crate::domain::model::{Content, Kind, part_letter};
use crate::domain::rules::Reaction;
use crate::domain::text::stable_pick;
use crate::domain::voting::Vote;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Reactions {
    boo: String,
    shame: Vec<String>,
}

static REACTIONS: LazyLock<Reactions> = LazyLock::new(|| {
    toml::from_str(include_str!("../../data/reactions.toml")).expect("data/reactions.toml is valid")
});

/// The group message for a house-rule reaction. The shaming line is picked by
/// hash of the prompt, so the same attempt always gets the same one.
pub fn reaction(r: Reaction, name: &str, prompt: &str) -> String {
    let template = match r {
        Reaction::Boo => REACTIONS.boo.as_str(),
        Reaction::Shame => {
            REACTIONS.shame[stable_pick(&["shame", prompt], REACTIONS.shame.len())].as_str()
        }
    };
    template
        .replace("{name}", &esc(name))
        .replace("{prompt}", &esc(prompt))
}

/// "\n<a href=…>Open in the web app</a>", or nothing when the instance has no
/// public https address (Telegram rejects links to localhost).
pub fn web_link(app: &App, path: &str) -> String {
    if app.cfg.https() {
        format!(
            "\n<a href=\"{}\">Open in the web app</a>",
            esc(&app.cfg.url(path))
        )
    } else {
        String::new()
    }
}

#[derive(Debug, Clone)]
pub struct CardData {
    pub question_id: i64,
    pub round: i64,
    pub content: Content,
    pub author_name: String,
    pub votes: Vec<(String, Vote)>,
    pub closes_at: String,
    pub outcome: Option<String>,
    pub duplicates: Vec<Match>,
    pub web_url: Option<String>,
}

fn difficulty_stars(d: u8) -> String {
    "★".repeat(d as usize) + &"☆".repeat(5usize.saturating_sub(d as usize))
}

/// Telegram refuses messages over 4096 characters, counted without markup.
pub const MESSAGE_MAX: usize = 4000;
/// What [`pack`] fills, leaving room to put the question's number on top.
const PACK_MAX: usize = MESSAGE_MAX - 50;
/// A question longer than this is posted in full ahead of the message with the
/// buttons, which then has room for votes, warnings and the outcome.
const BODY_MAX: usize = 2500;
const LINE_MAX: usize = 1000;
const NAMES_MAX: usize = 300;

/// Length as Telegram counts it: UTF-16 units, without tags, entities as one.
pub fn visible_len(html: &str) -> usize {
    let mut n = 0;
    let mut until = None;
    for ch in html.chars() {
        match until {
            Some(end) if ch == end => until = None,
            Some(_) => {}
            None if ch == '<' => until = Some('>'),
            None if ch == '&' => {
                n += 1;
                until = Some(';');
            }
            None => n += ch.len_utf16(),
        }
    }
    n
}

/// Shortens plain text (before escaping) to `max` UTF-16 units.
pub fn clip(s: &str, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s.to_string();
    }
    let mut left = max.saturating_sub(1);
    let mut out: String = s
        .chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left = left.saturating_sub(c.len_utf16());
            fits
        })
        .collect();
    out.push('…');
    out
}

/// Packs blocks of lines into messages, breaking between blocks and only
/// inside one that is too long by itself. Every line must fit on its own.
pub fn pack(blocks: &[Vec<String>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |piece: &str| match out.last_mut() {
        Some(m) if visible_len(m) + 1 + visible_len(piece) <= PACK_MAX => {
            m.push('\n');
            m.push_str(piece);
        }
        _ => out.push(piece.to_string()),
    };
    for b in blocks {
        let whole = b.join("\n");
        if visible_len(&whole) <= PACK_MAX {
            add(&whole);
        } else {
            b.iter().for_each(|l| add(l));
        }
    }
    out
}

/// Cuts plain text into pieces that fit on a line of [`pack`], at spaces when
/// there are any.
fn pieces(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while rest.encode_utf16().count() > LINE_MAX {
        let mut n = 0;
        let end = rest
            .char_indices()
            .find(|(_, c)| {
                n += c.len_utf16();
                n > LINE_MAX
            })
            .map_or(rest.len(), |(i, _)| i);
        let cut = rest[..end]
            .rfind(char::is_whitespace)
            .filter(|i| *i > end / 2)
            .unwrap_or(end);
        out.push(rest[..cut].to_string());
        rest = rest[cut..].trim_start();
    }
    out.push(rest.to_string());
    out
}

/// A labelled text as lines for [`pack`], each wrapped in `tag` if given.
pub fn text_lines(label: &str, text: &str, tag: Option<&str>) -> Vec<String> {
    pieces(text)
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let label = if i == 0 { label } else { "" };
            match tag {
                Some(t) => format!("{label}<{t}>{}</{t}>", esc(p)),
                None => format!("{label}{}", esc(p)),
            }
        })
        .collect()
}

/// The whole question in blocks for [`pack`]: what's shared, then each part
/// with its answer. Answers are spoilered.
pub fn detail_blocks(c: &Content) -> Vec<Vec<String>> {
    let spoiler = |label: &str, text: &str| text_lines(label, text, Some("tg-spoiler"));
    let choices = |v: &[String]| -> Vec<String> {
        v.iter()
            .enumerate()
            .flat_map(|(i, ch)| text_lines(&format!("{}) ", (b'A' + i as u8) as char), ch, None))
            .collect()
    };
    let mut head = text_lines("", &c.prompt, Some("b"));
    if c.kind == Kind::MultipleChoice {
        head.extend(choices(&c.choices));
    }
    if c.parts.is_empty() {
        head.extend(spoiler("Answer: ", &c.answer));
    }
    let mut blocks = vec![head];
    for (i, p) in c.parts.iter().enumerate() {
        let prompt = p.prompt.as_deref().unwrap_or("");
        let mut b = text_lines(&format!("<b>{})</b> ", part_letter(i)), prompt, None);
        b.extend(choices(&p.choices));
        b.extend(spoiler(&format!("Answer ({}p): ", p.points), &p.answer));
        if !p.accepted_answers.is_empty() {
            b.extend(spoiler("Also accepted: ", &p.accepted_answers.join(", ")));
        }
        blocks.push(b);
    }
    let mut rest = Vec::new();
    if !c.accepted_answers.is_empty() {
        rest.extend(spoiler("Also accepted: ", &c.accepted_answers.join(", ")));
    }
    if !c.fun_fact.is_empty() {
        rest.extend(spoiler("💡 ", &c.fun_fact));
    }
    if !rest.is_empty() {
        blocks.push(rest);
    }
    blocks
}

/// The question in short, for a message whose details are posted separately;
/// `place` says where.
fn short_body(c: &Content, place: &str) -> String {
    let mut h = format!("<b>{}</b>\n", esc(&clip(&c.prompt, NAMES_MAX)));
    if !c.parts.is_empty() {
        h.push_str(&format!("{} parts. ", c.parts.len()));
    }
    h.push_str(&format!("The full question and answers are {place}.\n"));
    h
}

fn choice_lines(choices: &[String], indent: &str) -> String {
    choices
        .iter()
        .enumerate()
        .map(|(i, ch)| format!("{indent}{}) {}\n", (b'A' + i as u8) as char, esc(ch)))
        .collect()
}

/// What is asked, under the prompt: choices, and a set's own part prompts.
pub fn question_lines(c: &Content) -> String {
    let mut h = String::new();
    if c.kind == Kind::MultipleChoice {
        h.push_str(&choice_lines(&c.choices, ""));
    }
    if c.is_set() {
        for (i, p) in c.parts.iter().enumerate() {
            if p.prompt.is_some() || !p.choices.is_empty() {
                let prompt = p.prompt.as_deref().unwrap_or("");
                h.push_str(&format!("{}) {}\n", part_letter(i), esc(prompt)));
                h.push_str(&choice_lines(&p.choices, "   "));
            }
        }
    }
    h
}

/// The answer, or every part's answer with its points.
pub fn answer_line(c: &Content) -> String {
    if c.parts.is_empty() {
        return esc(&c.answer);
    }
    let parts: Vec<String> = c
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let pre = if c.is_set() {
                format!("{}) ", part_letter(i))
            } else {
                p.prompt
                    .as_ref()
                    .map(|x| format!("{}: ", esc(x)))
                    .unwrap_or_default()
            };
            let mut answers = vec![esc(&p.answer)];
            answers.extend(p.accepted_answers.iter().map(|a| esc(a)));
            format!("{pre}{} ({}p)", answers.join(" / "), p.points)
        })
        .collect();
    parts.join("; ")
}

/// The question as it stands on a vote card.
fn card_body(c: &Content) -> String {
    let mut h = format!("<b>{}</b>\n", esc(&c.prompt));
    h.push_str(&question_lines(c));
    h.push_str(&format!(
        "\nAnswer: <tg-spoiler>{}</tg-spoiler>\n",
        answer_line(c)
    ));
    if !c.accepted_answers.is_empty() {
        let alts: Vec<String> = c.accepted_answers.iter().map(|a| esc(a)).collect();
        h.push_str(&format!(
            "Also accepted: <tg-spoiler>{}</tg-spoiler>\n",
            alts.join(", ")
        ));
    }
    if !c.fun_fact.is_empty() {
        h.push_str(&format!(
            "💡 <tg-spoiler>{}</tg-spoiler>\n",
            esc(&c.fun_fact)
        ));
    }
    h
}

/// `body` if it leaves room for the rest of its message; otherwise a short one
/// and the messages to post before it.
pub fn fit(
    body: String,
    blocks: &[Vec<String>],
    c: &Content,
    place: &str,
) -> (Vec<String>, String) {
    if visible_len(&body) <= BODY_MAX {
        (vec![], body)
    } else {
        (pack(blocks), short_body(c, place))
    }
}

/// Messages to post along with the vote card when the question doesn't fit on
/// it. Each starts with the question's number, which the card refers to.
pub fn card_details(qid: i64, c: &Content) -> Vec<String> {
    fit(card_body(c), &detail_blocks(c), c, "")
        .0
        .into_iter()
        .map(|m| format!("#{qid}\n{m}"))
        .collect()
}

pub fn vote_card(d: &CardData) -> OutMessage {
    let c = &d.content;
    let mut h = String::new();
    let round = if d.round > 1 {
        format!(" (round {})", d.round)
    } else {
        String::new()
    };
    h.push_str(&format!(
        "🧠 <b>Question #{}</b>{round} · {} · {} · {} · {}\n\n",
        d.question_id,
        c.kind.label(),
        esc(&c.theme),
        difficulty_stars(c.difficulty),
        esc(&c.language)
    ));
    let place = format!("in the messages marked #{}", d.question_id);
    h.push_str(&fit(card_body(c), &[], c, &place).1);
    let media = c.all_media().count();
    if media > 0 {
        h.push_str(&format!("📎 {media} media file(s) above\n"));
    }
    for m in &d.duplicates {
        let icon = if m.band == Band::LikelyDuplicate {
            "⚠️"
        } else {
            "ℹ️"
        };
        h.push_str(&format!(
            "{icon} {} #{} ({})\n",
            m.band.label(),
            m.question_id,
            m.status
        ));
    }
    h.push_str(&format!("\nby {}\n", esc(&d.author_name)));
    let yes: Vec<String> = d
        .votes
        .iter()
        .filter(|(_, v)| *v == Vote::Yes)
        .map(|(n, _)| n.clone())
        .collect();
    let no: Vec<String> = d
        .votes
        .iter()
        .filter(|(_, v)| *v == Vote::No)
        .map(|(n, _)| n.clone())
        .collect();
    let names = |v: &[String]| match v.join(", ") {
        s if s.is_empty() => s,
        s => format!(" ({})", esc(&clip(&s, NAMES_MAX))),
    };
    h.push_str(&format!("✅ {}{}", yes.len(), names(&yes)));
    h.push_str(&format!(" · ❌ {}{}", no.len(), names(&no)));
    h.push('\n');
    let mut buttons = Vec::new();
    match d.outcome.as_deref() {
        Some("accepted") => h.push_str("\n<b>✅ Accepted</b>"),
        Some("rejected") => h.push_str("\n<b>❌ Rejected</b> (no majority before the deadline)"),
        Some("superseded") => h.push_str("\n<i>↻ Changed since; see the newer card.</i>"),
        _ => {
            let closes = parse_ts(&d.closes_at).format("%Y-%m-%d %H:%M UTC");
            h.push_str(&format!("Voting closes {closes}"));
            buttons.push(vec![
                Button::Callback {
                    text: "✅ Add it".into(),
                    data: format!("v:{}:{}:y", d.question_id, d.round),
                },
                Button::Callback {
                    text: "❌ No".into(),
                    data: format!("v:{}:{}:n", d.question_id, d.round),
                },
            ]);
        }
    }
    if let Some(url) = &d.web_url {
        buttons.push(vec![Button::Url {
            text: "Open".into(),
            url: url.clone(),
        }]);
    }
    OutMessage {
        html: h,
        buttons,
        file: None,
    }
}

pub async fn card_data(app: &App, qid: i64, round: i64) -> Result<CardData> {
    let mut conn = app.db.acquire().await?;
    let q = questions::question(&mut conn, qid).await?;
    let r = round_row(&mut conn, qid, round).await?;
    // A superseded card keeps showing the version it was voted on.
    let superseded: Option<i64> = sqlx::query_scalar(
        "SELECT superseded_version_id FROM vote_round WHERE question_id = ? AND round = ?",
    )
    .bind(qid)
    .bind(round)
    .fetch_one(&mut *conn)
    .await?;
    let version = match superseded {
        Some(v) => questions::version(&mut conn, v).await?,
        None => questions::current_version(&mut conn, &q).await?,
    };
    let author_name: String = sqlx::query_scalar("SELECT display_name FROM member WHERE id = ?")
        .bind(q.author_id)
        .fetch_one(&mut *conn)
        .await?;
    let mut votes = Vec::new();
    for (m, v) in round_votes(&mut conn, qid, round).await? {
        let n: String = sqlx::query_scalar("SELECT display_name FROM member WHERE id = ?")
            .bind(m)
            .fetch_one(&mut *conn)
            .await?;
        votes.push((n, v));
    }
    Ok(CardData {
        question_id: qid,
        round,
        content: version.content(),
        author_name,
        votes,
        closes_at: r.closes_at,
        outcome: r.outcome,
        duplicates: version.duplicates(),
        web_url: app
            .cfg
            .https()
            .then(|| app.cfg.url(&format!("/questions/{qid}"))),
    })
}

pub async fn load_vote_card(app: &App, qid: i64, round: i64) -> Result<OutMessage> {
    Ok(vote_card(&card_data(app, qid, round).await?))
}

/// A question for `/random`, in as many messages as it needs.
pub fn question_texts(qid: i64, c: &Content) -> Vec<String> {
    let one = question_text(qid, c);
    if visible_len(&one) <= MESSAGE_MAX {
        return vec![one];
    }
    let mut blocks = detail_blocks(c);
    blocks[0].insert(
        0,
        format!("#{qid} · {} · {}", esc(&c.theme), c.kind.label()),
    );
    pack(&blocks)
}

/// A question as text, for `/random` and DMs; the answer is spoilered.
fn question_text(qid: i64, c: &Content) -> String {
    let mut h = format!(
        "#{qid} · {} · {}\n<b>{}</b>\n",
        esc(&c.theme),
        c.kind.label(),
        esc(&c.prompt)
    );
    h.push_str(&question_lines(c));
    h.push_str(&format!(
        "Answer: <tg-spoiler>{}</tg-spoiler>",
        answer_line(c)
    ));
    if !c.fun_fact.is_empty() {
        h.push_str(&format!(
            "\n💡 <tg-spoiler>{}</tg-spoiler>",
            esc(&c.fun_fact)
        ));
    }
    h
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::domain::model::Part;

    fn data() -> CardData {
        CardData {
            question_id: 7,
            round: 1,
            content: Content::text("Capital of <Finland>?", "Helsinki", "geography", "en"),
            author_name: "Aino".into(),
            votes: vec![("Bo".into(), Vote::Yes), ("Cy".into(), Vote::No)],
            closes_at: "2026-10-28T12:00:00.000000Z".into(),
            outcome: None,
            duplicates: vec![Match {
                question_id: 3,
                status: "accepted".into(),
                band: Band::LikelyDuplicate,
                score: 0.9,
                q_sim: 0.9,
                a_sim: 1.0,
            }],
            web_url: Some("https://q.example/questions/7".into()),
        }
    }

    #[test]
    fn open_card_has_buttons_spoiler_and_escaping() {
        let m = vote_card(&data());
        assert!(m.html.contains("Capital of &lt;Finland&gt;?"));
        assert!(m.html.contains("<tg-spoiler>Helsinki</tg-spoiler>"));
        assert!(m.html.contains("✅ 1 (Bo) · ❌ 1 (Cy)"));
        assert!(m.html.contains("Looks like a duplicate #3"));
        assert!(m.html.contains("Voting closes 2026-10-28 12:00 UTC"));
        assert_eq!(m.buttons[0].len(), 2);
        assert_eq!(
            m.buttons[0][0],
            Button::Callback {
                text: "✅ Add it".into(),
                data: "v:7:1:y".into()
            }
        );
        assert!(matches!(&m.buttons[1][0], Button::Url { .. }));
    }

    #[test]
    fn closed_cards_have_no_vote_buttons() {
        for (o, text) in [
            ("accepted", "Accepted"),
            ("rejected", "Rejected"),
            ("superseded", "Changed since"),
        ] {
            let mut d = data();
            d.outcome = Some(o.into());
            d.web_url = None;
            let m = vote_card(&d);
            assert!(m.html.contains(text), "{o}");
            assert!(m.buttons.is_empty());
        }
    }

    #[test]
    fn kinds_render_their_extras() {
        let mut d = data();
        d.round = 2;
        d.content.kind = Kind::MultipleChoice;
        d.content.choices = vec!["Helsinki".into(), "Turku".into(), "Oulu".into()];
        d.content.accepted_answers = vec!["Hki".into()];
        d.content.fun_fact = "Founded 1550".into();
        let m = vote_card(&d);
        assert!(m.html.contains("(round 2)"));
        assert!(m.html.contains("B) Turku"));
        assert!(m.html.contains("Also accepted"));
        assert!(m.html.contains("💡"));
        d.content.kind = Kind::MultiPart;
        d.content.parts = vec![
            Part {
                prompt: Some("North".into()),
                answer: "Oulu".into(),
                points: 1,
                ..Default::default()
            },
            Part {
                prompt: None,
                answer: "Turku".into(),
                points: 2,
                ..Default::default()
            },
        ];
        let m = vote_card(&d);
        assert!(m.html.contains("North: Oulu (1p); Turku (2p)"));
        let t = question_text(7, &d.content);
        assert!(t.contains("#7") && t.contains("💡"));
    }

    #[test]
    fn sets_letter_their_parts() {
        let mut d = data();
        d.content.kind = Kind::MultipleChoice;
        d.content.parts = vec![
            Part {
                prompt: Some("Norway's <capital>?".into()),
                answer: "Oslo".into(),
                accepted_answers: vec!["Christiania".into()],
                choices: vec!["Oslo".into(), "Bergen".into(), "Moss".into()],
                points: 1,
                ..Default::default()
            },
            Part {
                answer: "Riga".into(),
                points: 2,
                ..Default::default()
            },
        ];
        let m = vote_card(&d);
        assert!(
            m.html
                .contains("a) Norway's &lt;capital&gt;?\n   A) Oslo\n"),
            "{}",
            m.html
        );
        assert!(m.html.contains("a) Oslo / Christiania (1p); b) Riga (2p)"));
    }

    /// Ten parts, each with four choices of `len` characters.
    pub(crate) fn long_set(len: usize) -> Content {
        let mut c = Content::text("Capitals & more", "", "geography", "en");
        c.kind = Kind::MultipleChoice;
        c.parts = (0..10)
            .map(|i| Part {
                prompt: Some(format!("Question {i}?")),
                answer: format!("{i}A{}", "x".repeat(len - 2)),
                choices: ["A", "B", "C", "D"]
                    .iter()
                    .map(|l| format!("{i}{l}{}", "x".repeat(len - 2)))
                    .collect(),
                points: 1,
                ..Default::default()
            })
            .collect();
        c.normalized()
    }

    #[test]
    fn long_sets_split_between_parts_and_keep_the_card_short() {
        let mut d = data();
        assert!(card_details(7, &d.content).is_empty());
        d.content = long_set(80);
        assert!(crate::domain::rules::check(&d.content).ok());
        let details = card_details(7, &d.content);
        assert!(details.len() > 1);
        assert!(details[0].starts_with("#7\n<b>Capitals &amp; more</b>"));
        for m in &details {
            assert!(visible_len(m) <= MESSAGE_MAX);
            // no part is torn: each message has whole parts, tags closed
            assert_eq!(
                m.matches("Answer (1p)").count() * 4,
                m.matches("xx\n").count()
            );
            assert_eq!(
                m.matches("<tg-spoiler>").count(),
                m.matches("</tg-spoiler>").count()
            );
        }
        let all = details.join("\n");
        assert!((0..10).all(|i| all.contains(&format!("Question {i}?"))));

        // Worst case for the card itself: many voters with long names.
        d.votes = (0..40)
            .map(|i| {
                let v = if i % 2 == 0 { Vote::Yes } else { Vote::No };
                ("<ä>".repeat(40), v)
            })
            .collect();
        let m = vote_card(&d);
        assert!(m.html.contains("10 parts") && m.html.contains("✅ 20 ("));
        assert!(visible_len(&m.html) <= MESSAGE_MAX);
        assert_eq!(m.buttons[0].len(), 2);
        let texts = question_texts(7, &d.content);
        assert!(texts.len() > 1 && texts.iter().all(|t| visible_len(t) <= MESSAGE_MAX));

        // A single part too long for one message breaks between its lines.
        let huge = long_set(990);
        assert!(
            card_details(7, &huge)
                .iter()
                .all(|t| visible_len(t) <= MESSAGE_MAX)
        );
    }

    #[test]
    fn long_text_is_split_not_cut() {
        let words = |w: &str, n: usize| vec![w; n].join(" ");
        let mut c = Content::text(&words("prompt", 600), "A", "misc", "en");
        c.fun_fact = words("fact", 400);
        let m = card_details(7, &c);
        assert!(
            m.iter()
                .all(|m| m.starts_with("#7\n") && visible_len(m) <= 4096)
        );
        let all = m.join("\n");
        assert_eq!(all.matches("prompt").count(), 600);
        assert_eq!(all.matches("fact").count(), 400);
        assert!(!all.contains('…'));
        assert_eq!(pieces(&"🧠".repeat(1200)).concat(), "🧠".repeat(1200));
    }

    #[test]
    fn lengths_count_like_telegram() {
        assert_eq!(visible_len("<b>a&amp;b</b> 🧠"), 6);
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "ab…");
        assert_eq!(clip("🧠🧠", 3), "🧠…");
    }

    #[test]
    fn reactions_are_escaped_and_stable() {
        let a = reaction(Reaction::Shame, "<Bo>", "Is it?");
        assert_eq!(a, reaction(Reaction::Shame, "<Bo>", "Is it?"));
        assert!(a.contains("&lt;Bo&gt;"));
        let b = reaction(Reaction::Boo, "Bo", "How many?");
        assert!(b.starts_with("Boo!"));
        assert!(b.contains("How many?"));
        assert_eq!(difficulty_stars(2), "★★☆☆☆");
    }
}
