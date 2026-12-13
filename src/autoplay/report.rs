//! What the player tells a person: `<reports>/<game>/ХОД.md` (Russian, for
//! the owner) and `ход.json` (the same for machines), and the coverage report
//! of a port (`покрытие.md`, `coverage.json`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::json;

use super::cells::Names;
use super::explore::{CompiledHints, State};
use super::probe::Site;

/// Extra facts of a turn for the report.
#[derive(Default)]
pub struct Turn {
    pub status: String,
    pub turn_secs: f64,
    pub turn_rounds: u64,
    pub turn_new_cells: usize,
    pub chapters: Vec<String>,
    pub check: Option<String>,
    pub stuck_minutes: u64,
}

fn hms(s: f64) -> String {
    let s = s as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The readable values of a cell (`[cells] show`), as "name = value" lines.
pub fn show_values(show: &[[String; 2]], names: &Names, values: &[i64]) -> Vec<String> {
    show.iter()
        .map(|[label, e]| match super::cells::parse(e, names) {
            Ok(x) => {
                let v = x.eval(values);
                let s = if v.len() == 1 {
                    v[0].to_string()
                } else {
                    v.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                format!("{label} = {s}")
            }
            Err(err) => format!("{label}: {err}"),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn write_progress(
    dir: &Path,
    game: &super::config::Game,
    st: &State,
    names: &Names,
    hints: &CompiledHints,
    sites: &[Site],
    turn: &Turn,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let best = st.best_key.as_ref().and_then(|k| st.cells.get(k));
    let mut md = String::new();
    let _ = writeln!(md, "# Автоигрок: {}\n", game.name);
    let _ = writeln!(
        md,
        "Обновлено: {} (UNIX {}). Режим: {} ({}), цель: {}.\n",
        chrono_like(super::explore::now_unix()),
        super::explore::now_unix(),
        match game.mode.as_str() {
            "port" => "порт на Rust",
            "palm" => "оригинал Palm OS в cp-uarm --deterministic",
            _ => "оригинал в midp-rt",
        },
        game.mode,
        if game.goal == "finale" {
            "дойти до финала"
        } else {
            "новый код (покрытие)"
        }
    );
    let _ = writeln!(md, "## Где сейчас\n");
    let _ = writeln!(md, "- Состояние: **{}**", turn.status);
    match &st.finale {
        Some(k) => {
            let c = &st.cells[k];
            let _ = writeln!(
                md,
                "- **ФИНАЛ НАЙДЕН** на тике {} от начала главы (раунд {}).",
                c.tick, c.found_round
            );
        }
        None => {
            let _ = writeln!(md, "- Финал ещё не найден.");
        }
    }
    let _ = writeln!(
        md,
        "- Ячеек в архиве: {} (прорывов, путь которых больше не повторяется: {}).",
        st.cells.len(),
        st.broken
    );
    let _ = writeln!(
        md,
        "- Раундов: {}, ветвей: {}, тиков сыграно в ветвях: {}, время поиска: {}.",
        st.rounds,
        st.branches,
        st.ticks_run,
        hms(st.secs)
    );
    if st.secs > 0.0 {
        let _ = writeln!(
            md,
            "- Скорость: {:.0} тиков игры в секунду.",
            st.ticks_run as f64 / st.secs
        );
    }
    if turn.turn_rounds > 0 {
        let _ = writeln!(
            md,
            "- Этот заход: {} раундов за {}, новых ячеек {}.",
            turn.turn_rounds,
            hms(turn.turn_secs),
            turn.turn_new_cells
        );
    }
    let _ = writeln!(
        md,
        "- Последняя новая ячейка: раунд {} ({} мин назад).",
        st.last_new_round, turn.stuck_minutes
    );
    if let Some(b) = best {
        let _ = writeln!(md, "\n## Лучшая ячейка (счёт {:.0})\n", b.score);
        let _ = writeln!(
            md,
            "- Тик от начала главы: {}; найдена в раунде {}; выбиралась {} раз.",
            b.tick, b.found_round, b.chosen
        );
        for l in show_values(&game.cells.show, names, &b.values) {
            let _ = writeln!(md, "- {l}");
        }
    }
    if !turn.chapters.is_empty() {
        let _ = writeln!(md, "\n## Главы, найденные автоигроком\n");
        for c in &turn.chapters {
            let _ = writeln!(md, "- {c}");
        }
    }
    if let Some(c) = &turn.check {
        let _ = writeln!(
            md,
            "\n## Сверка с оригиналом (arlecchino check-chapters)\n\n{c}"
        );
    }
    // the score over time
    if st.history.len() > 1 {
        let _ = writeln!(
            md,
            "\n## Рост\n\n| раунд | ячеек | лучший счёт | покрытие |\n|---|---|---|---|"
        );
        let step = (st.history.len() / 12).max(1);
        for (i, h) in st.history.iter().enumerate() {
            if i % step == 0 || i + 1 == st.history.len() {
                let _ = writeln!(md, "| {} | {} | {:.0} | {} |", h.0, h.1, h.2, h.3);
            }
        }
    }
    if !sites.is_empty() {
        let methods = sites.iter().filter(|s| s.kind == "method").count();
        let hit_m = sites
            .iter()
            .filter(|s| s.kind == "method" && st.coverage.contains_key(&s.id))
            .count();
        let _ = writeln!(
            md,
            "\n## Покрытие кода порта\n\n- Исполнено мест: {} из {} (методов: {} из {}). Подробно: `покрытие.md`.",
            st.coverage.len(),
            sites.len(),
            hit_m,
            methods
        );
    }
    let _ = writeln!(md, "\n## Подсказки\n");
    match &game.hints {
        Some(p) => {
            let _ = writeln!(md, "Файл: `{p}` (перечитывается каждый раунд).");
        }
        None => {
            let _ = writeln!(md, "Файла подсказок нет (`hints = …` в файле игры).");
        }
    }
    let _ = writeln!(
        md,
        "Действуют: предпочитать {}, избегать {}, приёмов {}.",
        hints.prefer.len(),
        hints.avoid.len(),
        hints.macros.len()
    );
    for e in &hints.errors {
        let _ = writeln!(md, "- ⚠ не понята строка: {e}");
    }
    for n in &hints.raw.notes {
        let _ = writeln!(md, "- заметка: {n}");
    }
    let _ = writeln!(md, "\n## Что помогло бы\n");
    for l in advice(st, turn, game) {
        let _ = writeln!(md, "- {l}");
    }
    std::fs::write(dir.join("ХОД.md"), md).map_err(|e| e.to_string())?;
    let j = json!({
        "game": game.name,
        "mode": game.mode,
        "goal": game.goal,
        "status": turn.status,
        "updated_unix": super::explore::now_unix(),
        "finale": st.finale.as_ref().map(|k| json!({"tick": st.cells[k].tick, "round": st.cells[k].found_round})),
        "cells": st.cells.len(),
        "rounds": st.rounds,
        "branches": st.branches,
        "ticks_run": st.ticks_run,
        "secs": st.secs,
        "best": best.map(|b| json!({"score": b.score, "tick": b.tick, "fields": b.fields,
            "show": show_values(&game.cells.show, names, &b.values)})),
        "last_new_round": st.last_new_round,
        "stuck_minutes": turn.stuck_minutes,
        "coverage": st.coverage.len(),
        "sites": sites.len(),
        "chapters": turn.chapters,
        "check": turn.check,
        "history": st.history.iter().rev().take(50).collect::<Vec<_>>(),
    });
    std::fs::write(
        dir.join("ход.json"),
        serde_json::to_string_pretty(&j).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())
}

fn advice(st: &State, turn: &Turn, game: &super::config::Game) -> Vec<String> {
    let mut v = vec![];
    if st.finale.is_some() {
        v.push("Финал найден: глава записана, осталось сверить её с оригиналом (см. выше).".into());
        return v;
    }
    if turn.stuck_minutes > 60 {
        v.push(format!(
            "Поиск {} мин не находит новых ячеек. Подсказка цели (`prefer: …`) или приём (`macro W: клавиши`) — например, как открыть нужное меню, — сдвинет его.",
            turn.stuck_minutes
        ));
    }
    if st.broken > 0 {
        v.push("Есть ячейки, путь к которым больше не повторяется: порт пересобран иначе? Пересоберите explore (`brighella autoplay build`).".into());
    }
    if game.cells.show.is_empty() {
        v.push("В файле игры нет `[cells] show`: в отчёте не видно, что значат поля.".into());
    }
    if v.is_empty() {
        v.push("Пока ничего: поиск идёт, ячейки растут.".into());
    }
    v
}

/// YYYY-MM-DD hh:mm (UTC) without a date library.
pub fn chrono_like(unix: u64) -> String {
    let days = unix / 86400;
    let (mut y, mut d) = (1970i64, days as i64);
    loop {
        let len = if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
            366
        } else {
            365
        };
        if d < len {
            break;
        }
        d -= len;
        y += 1;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let ml = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 0;
    while d >= ml[m] {
        d -= ml[m];
        m += 1;
    }
    format!(
        "{y}-{:02}-{:02} {:02}:{:02} UTC",
        m + 1,
        d + 1,
        unix / 3600 % 24,
        unix / 60 % 60
    )
}

/// The coverage report: which methods ran, which never did, which places
/// with an untranslated construct the game really reached (and the path).
pub fn write_coverage(
    dir: &Path,
    game: &str,
    st: &State,
    sites: &[Site],
) -> Result<(usize, usize), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut by_method: BTreeMap<&str, (usize, usize, Option<u32>)> = BTreeMap::new();
    for s in sites {
        let e = by_method.entry(&s.method).or_insert((0, 0, s.java_line));
        e.0 += 1;
        if st.coverage.contains_key(&s.id) {
            e.1 += 1;
        }
    }
    let methods_run = sites
        .iter()
        .filter(|s| s.kind == "method" && st.coverage.contains_key(&s.id))
        .count();
    let methods = sites.iter().filter(|s| s.kind == "method").count();
    let mut md = String::new();
    let _ = writeln!(md, "# Покрытие порта: {game}\n");
    let _ = writeln!(
        md,
        "Мест со счётчиком: {} (методов {}, ветвей {}). Исполнено: {} мест, {} методов из {}.\n",
        sites.len(),
        methods,
        sites.len() - methods,
        st.coverage.len(),
        methods_run,
        methods
    );
    let todo: Vec<&Site> = sites.iter().filter(|s| s.todo).collect();
    let _ = writeln!(
        md,
        "## Места с непереведённым (`todo_ai!`): {}\n",
        todo.len()
    );
    for s in &todo {
        let w = st.coverage.get(&s.id);
        let _ = writeln!(
            md,
            "- {} (Java строка {:?}): {}",
            s.method,
            s.java_line,
            match w {
                Some(w) => format!(
                    "ДОСТИГНУТО на тике {} (запись: `autoplay witness --site {}`)",
                    w.tick, s.id
                ),
                None => "не достигнуто".into(),
            }
        );
    }
    let _ = writeln!(md, "\n## Методы, ни разу не исполненные\n");
    for (m, (n, hit, line)) in &by_method {
        if *hit == 0 {
            let _ = writeln!(md, "- {m} (Java строка {line:?}, мест {n})");
        }
    }
    let _ = writeln!(md, "\n## Методы, исполненные частично (ветви)\n");
    for (m, (n, hit, _)) in &by_method {
        if *hit > 0 && hit < n {
            let _ = writeln!(md, "- {m}: {hit} из {n}");
        }
    }
    std::fs::write(dir.join("покрытие.md"), md).map_err(|e| e.to_string())?;
    let j = json!({
        "game": game,
        "sites": sites.len(),
        "methods": methods,
        "covered_sites": st.coverage.len(),
        "covered_methods": methods_run,
        "never_run": by_method.iter().filter(|(_, v)| v.1 == 0).map(|(k, _)| k).collect::<Vec<_>>(),
        "todo_reached": todo.iter().filter(|s| st.coverage.contains_key(&s.id)).map(|s| json!({"site": s.id, "method": s.method})).collect::<Vec<_>>(),
    });
    std::fs::write(
        dir.join("coverage.json"),
        serde_json::to_string_pretty(&j).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    Ok((methods_run, methods))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_without_a_library() {
        assert_eq!(chrono_like(0), "1970-01-01 00:00 UTC");
        assert_eq!(chrono_like(1_199_145_600), "2008-01-01 00:00 UTC");
        assert_eq!(chrono_like(1_802_000_000), "2027-02-07 11:33 UTC");
    }
}
