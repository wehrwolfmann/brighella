//! What the player tells a person: `<reports>/<game>/PROGRESS.md` and
//! `progress.json` (the same for machines), and the coverage report of a port
//! (`coverage.md`, `coverage.json`). The language follows `[service] language`
//! (`super::lang`); with `ru` the files keep their Russian names.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::json;

use super::cells::Names;
use super::explore::{CompiledHints, State};
use super::lang::t;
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
    let _ = writeln!(
        md,
        "{}",
        t!("# Autoplay: {}\n", "# Автоигрок: {}\n", game.name)
    );
    let mode = match game.mode.as_str() {
        "port" => t!("the Rust port", "порт на Rust"),
        "palm" => t!(
            "the Palm OS original in cp-uarm --deterministic",
            "оригинал Palm OS в cp-uarm --deterministic"
        ),
        _ => t!("the original in midp-rt", "оригинал в midp-rt"),
    };
    let goal = if game.goal == "finale" {
        t!("reach the finale", "дойти до финала")
    } else {
        t!("new code (coverage)", "новый код (покрытие)")
    };
    let now = super::explore::now_unix();
    let _ = writeln!(
        md,
        "{}",
        t!(
            "Updated: {} (UNIX {}). Mode: {} ({}), goal: {}.\n",
            "Обновлено: {} (UNIX {}). Режим: {} ({}), цель: {}.\n",
            chrono_like(now),
            now,
            mode,
            game.mode,
            goal
        )
    );
    let _ = writeln!(md, "{}", t!("## Where it is\n", "## Где сейчас\n"));
    let _ = writeln!(
        md,
        "{}",
        t!("- State: **{}**", "- Состояние: **{}**", turn.status)
    );
    match &st.finale {
        Some(k) => {
            let c = &st.cells[k];
            let _ = writeln!(
                md,
                "{}",
                t!(
                    "- **FINALE FOUND** at tick {} of the chapter (round {}).",
                    "- **ФИНАЛ НАЙДЕН** на тике {} от начала главы (раунд {}).",
                    c.tick,
                    c.found_round
                )
            );
        }
        None => {
            let _ = writeln!(md, "{}", t!("- No finale yet.", "- Финал ещё не найден."));
        }
    }
    let _ = writeln!(
        md,
        "{}",
        t!(
            "- Cells in the archive: {} (breakthroughs whose path no longer repeats: {}).",
            "- Ячеек в архиве: {} (прорывов, путь которых больше не повторяется: {}).",
            st.cells.len(),
            st.broken
        )
    );
    let _ = writeln!(
        md,
        "{}",
        t!(
            "- Rounds: {}, branches: {}, ticks played in branches: {}, search time: {}.",
            "- Раундов: {}, ветвей: {}, тиков сыграно в ветвях: {}, время поиска: {}.",
            st.rounds,
            st.branches,
            st.ticks_run,
            hms(st.secs)
        )
    );
    if st.secs > 0.0 {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "- Speed: {:.0} game ticks a second.",
                "- Скорость: {:.0} тиков игры в секунду.",
                st.ticks_run as f64 / st.secs
            )
        );
    }
    if turn.turn_rounds > 0 {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "- This turn: {} rounds in {}, {} new cells.",
                "- Этот заход: {} раундов за {}, новых ячеек {}.",
                turn.turn_rounds,
                hms(turn.turn_secs),
                turn.turn_new_cells
            )
        );
    }
    let _ = writeln!(
        md,
        "{}",
        t!(
            "- Last new cell: round {} ({} min ago).",
            "- Последняя новая ячейка: раунд {} ({} мин назад).",
            st.last_new_round,
            turn.stuck_minutes
        )
    );
    if let Some(b) = best {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "\n## Best cell (score {:.0})\n",
                "\n## Лучшая ячейка (счёт {:.0})\n",
                b.score
            )
        );
        let _ = writeln!(
            md,
            "{}",
            t!(
                "- Tick of the chapter: {}; found in round {}; chosen {} times.",
                "- Тик от начала главы: {}; найдена в раунде {}; выбиралась {} раз.",
                b.tick,
                b.found_round,
                b.chosen
            )
        );
        for l in show_values(&game.cells.show, names, &b.values) {
            let _ = writeln!(md, "- {l}");
        }
    }
    if !turn.chapters.is_empty() {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "\n## Chapters the player found\n",
                "\n## Главы, найденные автоигроком\n"
            )
        );
        for c in &turn.chapters {
            let _ = writeln!(md, "- {c}");
        }
    }
    if let Some(c) = &turn.check {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "\n## Against the original (arlecchino check-chapters)\n\n{c}",
                "\n## Сверка с оригиналом (arlecchino check-chapters)\n\n{c}"
            )
        );
    }
    // the score over time
    if st.history.len() > 1 {
        let _ = writeln!(
            md,
            "{}",
            t!(
                "\n## Growth\n\n| round | cells | best score | coverage |\n|---|---|---|---|",
                "\n## Рост\n\n| раунд | ячеек | лучший счёт | покрытие |\n|---|---|---|---|"
            )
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
            "{}",
            t!(
                "\n## Coverage of the port's code\n\n- Sites run: {} of {} (methods: {} of {}). In detail: `{}`.",
                "\n## Покрытие кода порта\n\n- Исполнено мест: {} из {} (методов: {} из {}). Подробно: `{}`.",
                st.coverage.len(),
                sites.len(),
                hit_m,
                methods,
                super::lang::coverage_md()
            )
        );
    }
    let _ = writeln!(md, "{}", t!("\n## Hints\n", "\n## Подсказки\n"));
    match &game.hints {
        Some(p) => {
            let _ = writeln!(
                md,
                "{}",
                t!(
                    "File: `{p}` (read again every round).",
                    "Файл: `{p}` (перечитывается каждый раунд)."
                )
            );
        }
        None => {
            let _ = writeln!(
                md,
                "{}",
                t!(
                    "No hints file (`hints = …` in the game's file).",
                    "Файла подсказок нет (`hints = …` в файле игры)."
                )
            );
        }
    }
    let _ = writeln!(
        md,
        "{}",
        t!(
            "In force: prefer {}, avoid {}, macros {}.",
            "Действуют: предпочитать {}, избегать {}, приёмов {}.",
            hints.prefer.len(),
            hints.avoid.len(),
            hints.macros.len()
        )
    );
    for e in &hints.errors {
        let _ = writeln!(
            md,
            "{}",
            t!("- ⚠ line not understood: {e}", "- ⚠ не понята строка: {e}")
        );
    }
    for n in &hints.raw.notes {
        let _ = writeln!(md, "{}", t!("- note: {n}", "- заметка: {n}"));
    }
    let _ = writeln!(
        md,
        "{}",
        t!("\n## What would help\n", "\n## Что помогло бы\n")
    );
    for l in advice(st, turn, game) {
        let _ = writeln!(md, "- {l}");
    }
    std::fs::write(dir.join(super::lang::progress_md()), md).map_err(|e| e.to_string())?;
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
        dir.join(super::lang::progress_json()),
        serde_json::to_string_pretty(&j).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())
}

fn advice(st: &State, turn: &Turn, game: &super::config::Game) -> Vec<String> {
    let mut v = vec![];
    if st.finale.is_some() {
        v.push(t!(
            "Finale found: the chapter is recorded; what is left is to check it against the original (see above).",
            "Финал найден: глава записана, осталось сверить её с оригиналом (см. выше)."
        ));
        return v;
    }
    if turn.stuck_minutes > 60 {
        v.push(t!(
            "The search has found no new cell for {} min. A goal hint (`prefer: …`) or a macro (`macro W: keys`), such as how to open the menu it needs, will move it on.",
            "Поиск {} мин не находит новых ячеек. Подсказка цели (`prefer: …`) или приём (`macro W: клавиши`) — например, как открыть нужное меню, — сдвинет его.",
            turn.stuck_minutes
        ));
    }
    if st.broken > 0 {
        v.push(t!(
            "Some cells have a path that no longer repeats: was the port rebuilt differently? Rebuild explore (`brighella autoplay build`).",
            "Есть ячейки, путь к которым больше не повторяется: порт пересобран иначе? Пересоберите explore (`brighella autoplay build`)."
        ));
    }
    if game.cells.show.is_empty() {
        v.push(t!(
            "The game's file has no `[cells] show`: the report cannot tell what the fields mean.",
            "В файле игры нет `[cells] show`: в отчёте не видно, что значат поля."
        ));
    }
    if v.is_empty() {
        v.push(t!(
            "Nothing yet: the search goes on, the cells grow.",
            "Пока ничего: поиск идёт, ячейки растут."
        ));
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
    let _ = writeln!(
        md,
        "{}",
        t!(
            "# Coverage of the port: {game}\n",
            "# Покрытие порта: {game}\n"
        )
    );
    let _ = writeln!(
        md,
        "{}",
        t!(
            "Sites with a counter: {} (methods {}, branches {}). Run: {} sites, {} methods of {}.\n",
            "Мест со счётчиком: {} (методов {}, ветвей {}). Исполнено: {} мест, {} методов из {}.\n",
            sites.len(),
            methods,
            sites.len() - methods,
            st.coverage.len(),
            methods_run,
            methods
        )
    );
    let todo: Vec<&Site> = sites.iter().filter(|s| s.todo).collect();
    let _ = writeln!(
        md,
        "{}",
        t!(
            "## Sites with untranslated code (`todo_ai!`): {}\n",
            "## Места с непереведённым (`todo_ai!`): {}\n",
            todo.len()
        )
    );
    for s in &todo {
        let w = st.coverage.get(&s.id);
        let reached = match w {
            Some(w) => t!(
                "REACHED at tick {} (recording: `autoplay witness --site {}`)",
                "ДОСТИГНУТО на тике {} (запись: `autoplay witness --site {}`)",
                w.tick,
                s.id
            ),
            None => t!("not reached", "не достигнуто"),
        };
        let _ = writeln!(
            md,
            "{}",
            t!(
                "- {} (Java line {:?}): {}",
                "- {} (Java строка {:?}): {}",
                s.method,
                s.java_line,
                reached
            )
        );
    }
    let _ = writeln!(
        md,
        "{}",
        t!(
            "\n## Methods never run\n",
            "\n## Методы, ни разу не исполненные\n"
        )
    );
    for (m, (n, hit, line)) in &by_method {
        if *hit == 0 {
            let _ = writeln!(
                md,
                "{}",
                t!(
                    "- {m} (Java line {line:?}, sites {n})",
                    "- {m} (Java строка {line:?}, мест {n})"
                )
            );
        }
    }
    let _ = writeln!(
        md,
        "{}",
        t!(
            "\n## Methods run in part (branches)\n",
            "\n## Методы, исполненные частично (ветви)\n"
        )
    );
    for (m, (n, hit, _)) in &by_method {
        if *hit > 0 && hit < n {
            let _ = writeln!(md, "{}", t!("- {m}: {hit} of {n}", "- {m}: {hit} из {n}"));
        }
    }
    std::fs::write(dir.join(super::lang::coverage_md()), md).map_err(|e| e.to_string())?;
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
