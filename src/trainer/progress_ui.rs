//! Progress screen: the skill map plus short, honest summary lines.
//!
//! See `docs/openfelt/LEARNING_PLAN.md` section 4.5. Every number here comes
//! from stored evidence: graded table checks kept in the skill map, drill
//! totals in `progress.json`, and the Learn review queue. Nothing is estimated.
use super::{
    review_queue::{self, ReviewQueue},
    skills::{level_meaning, SkillMap},
    storage::{Progress, Store},
};
use crossterm::event::KeyCode;
use ratatui::{
    layout::Margin,
    style::{Color, Style},
    widgets::{Block, Borders, Paragraph, Wrap},
};

/// Graded table decisions needed before a rate is shown.
pub const MIN_TREND_DECISIONS: usize = 20;

/// The footer line under the skill map: the share of recent graded table
/// decisions that were Inaccuracy or worse, or a plain "not enough data" note.
pub fn table_trend(skills: &SkillMap) -> String {
    let (total, misses) =
        skills
            .skills
            .values()
            .fold((0usize, 0usize), |(total, misses), state| {
                (
                    total + state.table_misses.len(),
                    misses + state.table_misses.iter().filter(|m| **m).count(),
                )
            });
    if total < MIN_TREND_DECISIONS {
        return format!(
            "Not enough graded decisions yet ({total} of {MIN_TREND_DECISIONS} for a rate)"
        );
    }
    let per_100 = misses as f64 * 100.0 / total as f64;
    format!("Last {total} graded decisions: {per_100:.1} inaccuracies or worse per 100")
}

fn focus_line(skills: &SkillMap) -> String {
    match skills.recommended_focus() {
        Some(focus) => {
            let level = skills.level(focus);
            format!(
                "Suggested focus: {} (level {level}, {}). Nothing is locked.",
                focus.title(),
                level_meaning(level).to_ascii_lowercase()
            )
        }
        None => "Every fundamental is at the top level.".into(),
    }
}

fn drill_line(progress: &Progress) -> String {
    let (correct, attempts, sets) = progress.drills.values().fold((0, 0, 0), |(c, a, s), d| {
        (c + d.correct, a + d.attempts, s + d.completed_sets)
    });
    if attempts == 0 {
        "Drills: none answered yet".into()
    } else {
        format!("Drills: {correct}/{attempts} answers accepted across {sets} sets")
    }
}

fn learn_line(queue: &ReviewQueue, today: u32) -> String {
    if queue.items.is_empty() && queue.graduated == 0 {
        return "Learn: no saved mistakes yet".into();
    }
    format!(
        "Learn: {} spots saved, {} due now, {} mastered and retired",
        queue.items.len(),
        queue.due_count(today),
        queue.graduated
    )
}

/// The full progress text: the skill map with its trend footer, the focus,
/// and drill and Learn summaries when they could be loaded.
pub fn text(
    skills: &SkillMap,
    queue: Option<&ReviewQueue>,
    progress: Option<&Progress>,
    today: u32,
) -> String {
    let mut out = skills.render(Some(&table_trend(skills)));
    let mut extra = vec![focus_line(skills)];
    if let Some(progress) = progress {
        extra.push(drill_line(progress));
    }
    if let Some(queue) = queue {
        extra.push(learn_line(queue, today));
    }
    for line in extra {
        out.push(' ');
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Progress text for `openfelt --stats`. A skill map or queue that cannot be
/// loaded is reported in place of its lines and never stops the stats output.
pub fn stats_text(store: &Store, progress: &Progress) -> String {
    load_text(store, Some(progress))
}

fn load_text(store: &Store, progress: Option<&Progress>) -> String {
    let queue = store.review_queue();
    match store.skills() {
        Ok(skills) => {
            let mut out = text(
                &skills,
                queue.as_ref().ok(),
                progress,
                review_queue::today(),
            );
            if let Err(e) = queue {
                out.push_str(&format!(" Learn queue unavailable: {e}\n"));
            }
            out
        }
        Err(e) => format!("Skill map unavailable: {e}\n"),
    }
}

pub struct ProgressUi {
    text: String,
}

impl ProgressUi {
    pub fn new(
        skills: &SkillMap,
        queue: Option<&ReviewQueue>,
        progress: Option<&Progress>,
        today: u32,
    ) -> Self {
        Self {
            text: text(skills, queue, progress, today),
        }
    }

    /// Loads everything from the store. Load errors become visible lines.
    pub fn open(store: &Store) -> Self {
        Self {
            text: load_text(store, store.progress().ok().as_ref()),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns true when the screen should close.
    pub fn key(&self, key: KeyCode) -> bool {
        matches!(
            key,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('p' | 'P')
        )
    }

    pub fn draw(&self, frame: &mut ratatui::Frame) {
        let area = frame.area();
        let base = Style::default()
            .fg(Color::Rgb(224, 232, 224))
            .bg(Color::Rgb(12, 25, 25));
        frame.render_widget(Block::default().style(base), area);
        let inner = area.inner(Margin {
            horizontal: 2,
            vertical: 1,
        });
        let body = format!(
            "{}\nLevels rise only after correct answers on separate days.\n[Esc] back",
            self.text
        );
        frame.render_widget(
            Paragraph::new(body)
                .style(base)
                // Long summary lines (the suggested focus) wrap, never clip.
                .wrap(Wrap { trim: false })
                .block(Block::default().borders(Borders::ALL).title(" PROGRESS ")),
            inner,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trainer::{
        skills::{Check, CheckKind, Subskill},
        storage::DrillProgress,
    };
    use ratatui::{backend::TestBackend, Terminal};

    fn rendered(ui: &ProgressUi, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| ui.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn empty_progress_is_honest_and_fits_80_by_30() {
        let ui = ProgressUi::new(
            &SkillMap::default(),
            Some(&ReviewQueue::default()),
            Some(&Progress::default()),
            100,
        );
        let text = ui.text();
        assert!(text.contains("Not enough graded decisions yet (0 of 20"));
        assert!(text.contains("Drills: none answered yet"));
        assert!(text.contains("Learn: no saved mistakes yet"));
        assert!(text.contains("Suggested focus: Rules and hand rankings (level 0"));
        let screen = rendered(&ui, 80, 30).join("\n");
        assert!(screen.contains("Poker fundamentals"));
        assert!(screen.contains("Reading the board and ranges"));
        assert!(screen.contains("[Esc] back"));
        // The focus line is longer than the box; it wraps instead of clipping.
        let flat = screen
            .split_whitespace()
            .map(|word| word.trim_matches('│'))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(flat.contains("Nothing is locked."), "{screen}");
        assert!(!text.contains('\u{2014}'));
        assert!(ui.key(KeyCode::Esc));
        assert!(!ui.key(KeyCode::Char('x')));
    }

    #[test]
    fn progress_with_data_reports_rates_from_stored_evidence() {
        let mut skills = SkillMap::default();
        for i in 0..40 {
            skills.record(Check {
                subskill: if i % 2 == 0 {
                    Subskill::StartingHands
                } else {
                    Subskill::ValueAndBluffs
                },
                id: format!("t{i}"),
                correct: i % 10 != 0,
                day: 10,
                kind: CheckKind::Table,
            });
        }
        skills
            .skills
            .entry(Subskill::RulesAndRankings)
            .or_default()
            .level = 3;
        let mut progress = Progress::default();
        progress.drills.insert(
            "handchart".into(),
            DrillProgress {
                attempts: 10,
                correct: 7,
                completed_sets: 1,
            },
        );
        let queue = ReviewQueue {
            graduated: 2,
            ..Default::default()
        };
        let ui = ProgressUi::new(&skills, Some(&queue), Some(&progress), 100);
        let text = ui.text();
        assert!(text.contains("Last 40 graded decisions: 10.0 inaccuracies or worse per 100"));
        assert!(text.contains("Drills: 7/10 answers accepted across 1 sets"));
        assert!(text.contains("Learn: 0 spots saved, 0 due now, 2 mastered and retired"));
        assert!(text.contains("Suggested focus: Starting hands"));
        let lines = rendered(&ui, 80, 30);
        assert!(lines.iter().any(|l| l.contains("overall:")));
        assert!(lines.iter().any(|l| l.contains("[Esc] back")));
    }

    #[test]
    fn stats_text_reports_unreadable_skill_map_without_failing() {
        let root = std::env::temp_dir().join(format!(
            "openfelt-progress-ui-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store { root: root.clone() };
        let ok = stats_text(&store, &Progress::default());
        assert!(ok.contains("Poker fundamentals"));
        std::fs::write(root.join("skills.json"), "not json").unwrap();
        let bad = stats_text(&store, &Progress::default());
        assert!(bad.starts_with("Skill map unavailable:"), "{bad}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
