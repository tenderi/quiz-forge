//! Printouts for a paper quiz night (DESIGN.md §10), a presenter view and the
//! answer key as CSV. All read the frozen quiz.

use super::layout::stars;
use super::{Viewer, WebResult};
use crate::domain::model::{Content, Kind, MediaKind, MediaRef, part_letter};
use crate::service::quizzes::{self, QuizView, SlotView};
use crate::service::{App, AppError};
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use maud::{DOCTYPE, Markup, html};
use serde::Deserialize;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/quizzes/{id}/print/host", get(host_sheet))
        .route("/quizzes/{id}/print/sheets", get(answer_sheets))
        .route("/quizzes/{id}/print/pictures", get(pictures))
        .route("/quizzes/{id}/present", get(present))
        .route("/quizzes/{id}/answers.csv", get(answers_csv))
}

async fn frozen(app: &App, id: i64) -> Result<QuizView, AppError> {
    let v = quizzes::view(app, id).await?;
    if v.quiz.frozen_at.is_none() {
        return Err(AppError::Conflict(
            "Freeze the quiz first, so the printout matches what you'll read.".into(),
        ));
    }
    Ok(v)
}

fn sheet(title: &str, class: &str, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) }
                link rel="stylesheet" href="/static/app.css";
            }
            body class=(class) { main { (body) } }
        }
    }
}

fn number(v: &QuizView, s: &SlotView) -> String {
    let _ = v;
    format!("{}.{}", s.pos.0 + 1, s.pos.1 + 1)
}

fn choice_row(choices: &[String]) -> Markup {
    html! {
        @if !choices.is_empty() {
            div { @for (i, ch) in choices.iter().enumerate() { (char::from(b'A' + i as u8)) ") " (ch) "   " } }
        }
    }
}

fn host_media(media: &[MediaRef]) -> Markup {
    html! {
        @for m in media {
            @if m.kind == MediaKind::Audio {
                div.small { "🎵 audio #" (m.media_id) @if let Some(st) = m.start_s { " from " (st) " s" } }
            } @else {
                img src={"/media/" (m.media_id)} alt="" style="max-height:30mm";
            }
        }
    }
}

fn host_answers(c: &Content) -> Markup {
    html! {
        @if c.is_set() {
            @for (i, p) in c.parts.iter().enumerate() {
                div.part {
                    b { (part_letter(i)) ") " } @if let Some(pp) = &p.prompt { (pp) " " }
                    (choice_row(&p.choices))
                    (host_media(&p.media))
                    div.answer { "→ " (p.answer) " (" (p.points) " p)" }
                    @if !p.accepted_answers.is_empty() { div.small { "Also accept: " (p.accepted_answers.join(", ")) } }
                }
            }
        } @else if !c.parts.is_empty() {
            div.answer { @for p in &c.parts { (p.answer) @for a in &p.accepted_answers { " / " (a) } " (" (p.points) ") · " } }
        } @else {
            div.answer { "→ " (c.answer) }
        }
    }
}

fn present_media(media: &[MediaRef]) -> Markup {
    html! {
        @for m in media {
            @if m.kind == MediaKind::Image { img src={"/media/" (m.media_id)} alt=""; }
            @else { audio controls src={"/media/" (m.media_id)} {} }
        }
    }
}

async fn host_sheet(State(app): State<App>, _v: Viewer, Path(id): Path<i64>) -> WebResult<Markup> {
    let v = frozen(&app, id).await?;
    Ok(sheet(
        &format!("{} · host sheet", v.quiz.name),
        "print",
        html! {
            p.noprint { a href={"/quizzes/" (id)} { "← Back" } " · Print with your browser (Ctrl/Cmd+P)." }
            @for round in &v.rounds {
                section.round {
                    h1 { (v.quiz.name) " — " (round.title) }
                    @for s in &round.slots {
                        @if let Some(c) = &s.content {
                            div.q {
                                div { b { (number(&v, s)) " " } (c.prompt) " " span.muted.small { "(" (c.theme) ", " (stars(i64::from(c.difficulty))) ", " (c.points) " p)" } }
                                @if c.kind == Kind::MultipleChoice {
                                    (choice_row(&c.choices))
                                }
                                (host_media(&c.media))
                                (host_answers(c))
                                @if !c.accepted_answers.is_empty() { div.small { "Also accept: " (c.accepted_answers.join(", ")) } }
                                @if !c.host_notes.is_empty() { div.small { "Note: " (c.host_notes) } }
                                @if !c.fun_fact.is_empty() { div.small { "💡 " (c.fun_fact) } }
                            }
                        }
                    }
                }
            }
        },
    ))
}

async fn answer_sheets(
    State(app): State<App>,
    _v: Viewer,
    Path(id): Path<i64>,
) -> WebResult<Markup> {
    let v = frozen(&app, id).await?;
    Ok(sheet(
        &format!("{} · answer sheets", v.quiz.name),
        "print",
        html! {
            p.noprint { a href={"/quizzes/" (id)} { "← Back" } " · One page per round. Print as many as there are teams." }
            @for round in &v.rounds {
                section.round {
                    div style="display:flex;justify-content:space-between;align-items:flex-end" {
                        h1 { (round.title) }
                        div { "Team: ______________________   Points: ____ / " (round.slots.iter().filter_map(|s| s.content.as_ref()).map(|c| c.points).sum::<u32>()) }
                    }
                    @for s in &round.slots {
                        @let lines = s.content.as_ref().map(|c| c.parts.len().max(1)).unwrap_or(1);
                        @let is_set = s.content.as_ref().is_some_and(Content::is_set);
                        @for i in 0..lines {
                            div.line { b { @if is_set { (number(&v, s)) (part_letter(i)) } @else if i == 0 { (number(&v, s)) } } }
                        }
                    }
                }
            }
        },
    ))
}

async fn pictures(State(app): State<App>, _v: Viewer, Path(id): Path<i64>) -> WebResult<Markup> {
    let v = frozen(&app, id).await?;
    let pics: Vec<(String, i64)> = v
        .rounds
        .iter()
        .flat_map(|r| r.slots.iter())
        .filter_map(|s| s.content.as_ref().map(|c| (s, c)))
        .flat_map(|(s, c)| {
            let n = number(&v, s);
            c.all_media()
                .filter(|(_, m)| m.kind == MediaKind::Image)
                .map(move |(part, m)| {
                    let letter = part.map(part_letter).unwrap_or_default();
                    (format!("{n}{letter}"), m.media_id)
                })
        })
        .collect();
    Ok(sheet(
        &format!("{} · pictures", v.quiz.name),
        "print",
        html! {
            p.noprint { a href={"/quizzes/" (id)} { "← Back" } " · No answers on this page: hand one to each team." }
            @if pics.is_empty() { p { "This quiz has no picture questions." } }
            h1 { (v.quiz.name) }
            @for (n, media_id) in &pics {
                div.pic { b { (n) } img src={"/media/" (media_id)} alt=""; }
            }
        },
    ))
}

#[derive(Deserialize)]
struct PresentQ {
    i: Option<usize>,
}

async fn present(
    State(app): State<App>,
    _v: Viewer,
    Path(id): Path<i64>,
    Query(q): Query<PresentQ>,
) -> WebResult<Markup> {
    let v = frozen(&app, id).await?;
    let slots: Vec<(&str, &SlotView)> = v
        .rounds
        .iter()
        .flat_map(|r| r.slots.iter().map(move |s| (r.title.as_str(), s)))
        .collect();
    let i = q.i.unwrap_or(0).min(slots.len().saturating_sub(1));
    let Some((round, s)) = slots.get(i) else {
        return Err(AppError::NotFound.into());
    };
    let c = s.content.as_ref().ok_or(AppError::NotFound)?;
    Ok(sheet(
        &format!("{} · present", v.quiz.name),
        "present",
        html! {
            p.muted { (round) " · question " (number(&v, s)) " of " (slots.len()) }
            div.big { (c.prompt) }
            @if c.kind == Kind::MultipleChoice {
                ol type="A" style="font-size:30px" { @for ch in &c.choices { li { (ch) } } }
            }
            div.media { (present_media(&c.media)) }
            @if c.is_set() {
                div.parts {
                    @for (i, p) in c.parts.iter().enumerate() {
                        div {
                            b { (part_letter(i)) ") " } @if let Some(pp) = &p.prompt { (pp) }
                            @if !p.choices.is_empty() { ol type="A" { @for ch in &p.choices { li { (ch) } } } }
                            div.media { (present_media(&p.media)) }
                        }
                    }
                }
            }
            details {
                summary { "Show answer" }
                @if c.is_set() {
                    ol.ans type="a" { @for p in &c.parts { li { (p.answer) } } }
                } @else { div.ans { (c.answer) } }
                @if !c.fun_fact.is_empty() { p style="font-size:22px" { "💡 " (c.fun_fact) } }
            }
            div.nav {
                @if i > 0 { a href={"?i=" (i - 1)} { "← Previous" } }
                @if i + 1 < slots.len() { a href={"?i=" (i + 1)} { "Next →" } }
                a href={"/quizzes/" (id)} { "Exit" }
            }
        },
    ))
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn csv(v: &QuizView) -> String {
    let mut out = String::from("number,round,question,answer,also_accepted,points\n");
    for round in &v.rounds {
        for s in &round.slots {
            if let Some(c) = &s.content {
                let mut push = |number: String, c: &Content, answer: String| {
                    let row = [
                        number,
                        round.title.clone(),
                        c.prompt.clone(),
                        answer,
                        c.accepted_answers.join("; "),
                        c.points.to_string(),
                    ];
                    out.push_str(
                        &row.iter()
                            .map(|f| csv_field(f))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    out.push('\n');
                };
                if c.is_set() {
                    // One row per line of the answer sheet.
                    for i in 0..c.parts.len() {
                        let mut p = c.part_view(i);
                        // Those given for the whole set can be for any part.
                        p.accepted_answers
                            .extend(c.accepted_answers.iter().cloned());
                        let answer = p.answer.clone();
                        push(format!("{}{}", number(v, s), part_letter(i)), &p, answer);
                    }
                } else if !c.parts.is_empty() {
                    let answers: Vec<&str> = c.parts.iter().map(|p| p.answer.as_str()).collect();
                    let mut all = c.clone();
                    all.accepted_answers
                        .extend(c.parts.iter().flat_map(|p| p.accepted_answers.clone()));
                    push(number(v, s), &all, answers.join("; "));
                } else {
                    push(number(v, s), c, c.answer.clone());
                }
            }
        }
    }
    out
}

async fn answers_csv(
    State(app): State<App>,
    _v: Viewer,
    Path(id): Path<i64>,
) -> WebResult<Response> {
    let v = frozen(&app, id).await?;
    let name = format!("attachment; filename=\"quiz-{id}-answers.csv\"");
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, name),
        ],
        csv(&v),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quoting() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
