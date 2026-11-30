//! Learn screen: drill the player's own saved mistakes, spaced out over days.
//!
//! See `docs/openfelt/LEARNING_PLAN.md` sections 4.4, 6.4 and 6.5. Each spot is
//! rebuilt from the frozen pre-decision `Observation` stored in the review
//! queue, which never holds opponents' cards or the deck. Answers are graded
//! against the stored evidence by `ReviewQueue::answer`; nothing is re-solved.
//!
//! On the first visit, before any spot, the player is offered five placement
//! questions (or can skip them). No answer is revealed until all five are done.
use super::{
    coaching,
    facts::Observation,
    grade::{Source, CHART_CHOICES},
    progress_ui::ProgressUi,
    review_queue::{self, AnswerResult, ReviewItem, ReviewQueue, Schedule, DAILY_CAP},
    skills::{
        subskill_for_decision, Check, CheckKind, PlacementAnswer, PlacementTier, SkillMap,
        Subskill, PLACEMENT_QUESTIONS,
    },
    storage::Store,
    vs_open,
};
use crate::game::{actions::Action, deck::Card, seat::SeatId, table::HandParticipation};
use crossterm::event::KeyCode;
use ratatui::{
    layout::Margin,
    style::{Color, Style},
    widgets::{Block, Borders, Paragraph, Wrap},
};

/// One placement question. Answers are categorical; the explanation is shown
/// only after all five questions are answered.
#[derive(Debug, Clone, Copy)]
pub struct PlacementQuestion {
    pub subskill: Subskill,
    pub tier: PlacementTier,
    pub prompt: &'static str,
    pub choices: &'static [&'static str],
    pub answer: usize,
    pub explanation: &'static str,
}

/// Placement questions, ordered easy to hard.
pub const PLACEMENT: [PlacementQuestion; PLACEMENT_QUESTIONS] = [
    PlacementQuestion {
        subskill: Subskill::RulesAndRankings,
        tier: PlacementTier::Easy,
        prompt: "Which hand wins at showdown?",
        choices: &["A straight", "A flush", "Three of a kind"],
        answer: 1,
        explanation: "A flush beats a straight, and a straight beats three of a kind.",
    },
    PlacementQuestion {
        subskill: Subskill::StartingHands,
        tier: PlacementTier::Easy,
        prompt: "Before the flop, which starting hand is strongest?",
        choices: &["Ace and king of the same suit", "Seven and two of different suits", "A pair of aces"],
        answer: 2,
        explanation: "A pair of aces is the strongest starting hand; seven and two offsuit is among the weakest.",
    },
    PlacementQuestion {
        subskill: Subskill::Position,
        tier: PlacementTier::Easy,
        prompt: "After the flop, which seat acts last when everyone is still in?",
        choices: &["The small blind", "The button", "The big blind"],
        answer: 1,
        explanation: "The button acts last on every street after the flop, so it sees the others act first.",
    },
    PlacementQuestion {
        subskill: Subskill::PotOddsAndEquity,
        tier: PlacementTier::Hard,
        prompt: "The pot is 30 and your opponent bets 10. What share of the time must your call win to break even?",
        choices: &["33%", "25%", "20%"],
        answer: 2,
        explanation: "You pay 10 to win a final pot of 50 (30 + 10 + your 10), so you need 10 / 50 = 20%.",
    },
    PlacementQuestion {
        subskill: Subskill::OutsAndDraws,
        tier: PlacementTier::Hard,
        prompt: "On the turn you have an open-ended straight draw (8 outs). About how often does the river complete it?",
        choices: &["About 17%", "About 31%", "About 50%"],
        answer: 0,
        explanation: "8 outs among 46 unseen cards is 8 / 46, about 17%. About 31% is the chance from the flop with two cards to come.",
    },
];

/// Choices offered for a stored spot: the stored per-action labels for Solver
/// and Estimate items, the chart choices for Chart items, at most nine so each
/// is one keypress. Empty when the item cannot be drilled.
pub fn choices_for(item: &ReviewItem) -> Vec<String> {
    let mut choices: Vec<String> = if !item.graded.per_action_ev.is_empty() {
        item.graded
            .per_action_ev
            .iter()
            .map(|a| a.action.clone())
            .collect()
    } else if item.graded.source == Source::Chart {
        CHART_CHOICES.iter().map(|c| (*c).to_string()).collect()
    } else {
        Vec::new()
    };
    choices.truncate(9);
    choices
}

/// The best action recorded for an item: the top-EV label, or the stored
/// chart answer.
pub fn best_action(item: &ReviewItem) -> Option<String> {
    item.graded
        .per_action_ev
        .iter()
        .max_by(|a, b| a.ev_chips.total_cmp(&b.ev_chips))
        .map(|a| a.action.clone())
        .or_else(|| item.best_action.clone())
        .or_else(|| item.graded.better_action.clone())
}

struct Reveal {
    item: ReviewItem,
    chosen: String,
    result: AnswerResult,
}

enum Stage {
    /// First visit: offer placement or skip.
    Offer,
    Placement {
        answers: Vec<usize>,
    },
    PlacementDone {
        answers: Vec<usize>,
    },
    Home,
    Spot {
        id: String,
        choices: Vec<String>,
    },
    Feedback(Box<Reveal>),
    Progress(ProgressUi),
}

pub struct LearnUi {
    queue: ReviewQueue,
    skills: SkillMap,
    today: u32,
    stage: Stage,
    details: bool,
    status: Option<String>,
    /// Items that failed to grade this visit, so they are not offered again.
    skipped: Vec<String>,
    done_this_visit: usize,
}

impl LearnUi {
    pub fn open(store: &Store) -> Result<Self, String> {
        Ok(Self::with(
            store.review_queue()?,
            store.skills()?,
            review_queue::today(),
        ))
    }

    pub fn with(queue: ReviewQueue, skills: SkillMap, today: u32) -> Self {
        let stage = if skills.placement_done {
            Stage::Home
        } else {
            Stage::Offer
        };
        Self {
            queue,
            skills,
            today,
            stage,
            details: false,
            status: None,
            skipped: Vec::new(),
            done_this_visit: 0,
        }
    }

    pub fn queue(&self) -> &ReviewQueue {
        &self.queue
    }

    pub fn skills(&self) -> &SkillMap {
        &self.skills
    }

    fn save(&mut self, store: &Store) {
        let mut errors = Vec::new();
        if let Err(e) = store.save_review_queue(&self.queue) {
            errors.push(format!("Learn queue not saved: {e}"));
        }
        if let Err(e) = store.save_skills(&self.skills) {
            errors.push(format!("Skill map not saved: {e}"));
        }
        self.status = (!errors.is_empty()).then(|| errors.join(" · "));
    }

    fn next_spot(&self) -> Option<(String, Vec<String>)> {
        self.queue
            .due(self.today, DAILY_CAP)
            .into_iter()
            .filter(|item| !self.skipped.contains(&item.id))
            .find_map(|item| {
                let choices = choices_for(item);
                (!choices.is_empty()).then(|| (item.id.clone(), choices))
            })
    }

    fn start_next(&mut self) {
        self.details = false;
        self.stage = match self.next_spot() {
            Some((id, choices)) => Stage::Spot { id, choices },
            None => Stage::Home,
        };
    }

    fn open_progress(&mut self, store: &Store) {
        let progress = store.progress().ok();
        self.stage = Stage::Progress(ProgressUi::new(
            &self.skills,
            Some(&self.queue),
            progress.as_ref(),
            self.today,
        ));
    }

    /// Returns true when the Learn screen should close.
    pub fn key(&mut self, key: KeyCode, store: &Store) -> bool {
        let key = match key {
            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
            other => other,
        };
        match &mut self.stage {
            Stage::Offer => match key {
                KeyCode::Enter => {
                    self.stage = Stage::Placement {
                        answers: Vec::new(),
                    }
                }
                KeyCode::Char('s') => {
                    self.skills.apply_placement(None, self.today);
                    self.save(store);
                    self.stage = Stage::Home;
                }
                KeyCode::Esc => return true,
                _ => {}
            },
            Stage::Placement { answers } => match key {
                KeyCode::Esc => return true,
                KeyCode::Char(c @ '1'..='9') => {
                    let question = &PLACEMENT[answers.len()];
                    let index = c as usize - '1' as usize;
                    if index < question.choices.len() {
                        answers.push(index);
                    }
                    if answers.len() == PLACEMENT.len() {
                        let answers = std::mem::take(answers);
                        self.finish_placement(&answers, store);
                        self.stage = Stage::PlacementDone { answers };
                    }
                }
                _ => {}
            },
            Stage::PlacementDone { .. } => match key {
                KeyCode::Enter => self.open_progress(store),
                KeyCode::Esc => self.stage = Stage::Home,
                _ => {}
            },
            Stage::Home => match key {
                KeyCode::Esc => return true,
                KeyCode::Enter => self.start_next(),
                KeyCode::Char('p') => self.open_progress(store),
                _ => {}
            },
            Stage::Spot { id, choices } => match key {
                KeyCode::Esc => self.stage = Stage::Home,
                KeyCode::Char(c @ '1'..='9') => {
                    let index = c as usize - '1' as usize;
                    if let Some(chosen) = choices.get(index).cloned() {
                        let id = id.clone();
                        self.answer(&id, chosen, store);
                    }
                }
                _ => {}
            },
            Stage::Feedback(_) => match key {
                KeyCode::Char('?') => self.details = !self.details,
                KeyCode::Enter => self.start_next(),
                KeyCode::Esc => {
                    self.details = false;
                    self.stage = Stage::Home;
                }
                _ => {}
            },
            Stage::Progress(progress) => {
                if progress.key(key) {
                    self.stage = Stage::Home;
                }
            }
        }
        false
    }

    fn finish_placement(&mut self, answers: &[usize], store: &Store) {
        let graded: Vec<PlacementAnswer> = PLACEMENT
            .iter()
            .zip(answers)
            .map(|(q, chosen)| PlacementAnswer {
                subskill: q.subskill,
                tier: q.tier,
                correct: *chosen == q.answer,
            })
            .collect();
        self.skills.apply_placement(Some(&graded), self.today);
        for q in &PLACEMENT {
            self.skills.shown_answer(q.subskill, self.today);
        }
        self.save(store);
    }

    fn answer(&mut self, id: &str, chosen: String, store: &Store) {
        let Some(item) = self.queue.get(id).cloned() else {
            self.start_next();
            return;
        };
        match self.queue.answer(id, &chosen, self.today) {
            Ok(result) => {
                let subskill = subskill_for_decision(&item.observation, item.graded.source);
                self.skills.record(Check {
                    subskill,
                    id: item.id.clone(),
                    correct: result.correct,
                    day: self.today,
                    kind: CheckKind::Drill,
                });
                self.skills.shown_answer(subskill, self.today);
                self.done_this_visit += 1;
                self.save(store);
                self.details = false;
                self.stage = Stage::Feedback(Box::new(Reveal {
                    item,
                    chosen,
                    result,
                }));
            }
            Err(e) => {
                self.skipped.push(id.to_string());
                self.status = Some(format!("This spot could not be graded ({e:?}); skipped."));
                self.start_next();
            }
        }
    }

    pub fn draw(&self, frame: &mut ratatui::Frame) {
        let area = frame.area();
        let base = Style::default()
            .fg(Color::Rgb(224, 232, 224))
            .bg(Color::Rgb(12, 25, 25));
        frame.render_widget(Block::default().style(base), area);
        if let Stage::Progress(progress) = &self.stage {
            progress.draw(frame);
            return;
        }
        let inner = area.inner(Margin {
            horizontal: 2,
            vertical: 1,
        });
        let (title, mut lines) = self.body();
        if let Some(status) = &self.status {
            lines.push(String::new());
            lines.push(status.clone());
        }
        frame.render_widget(
            Paragraph::new(lines.join("\n"))
                .style(base)
                .wrap(Wrap { trim: false })
                .block(Block::default().borders(Borders::ALL).title(title)),
            inner,
        );
    }

    fn body(&self) -> (&'static str, Vec<String>) {
        match &self.stage {
            Stage::Offer => (
                " LEARN ",
                vec![
                    "Welcome to Learn.".into(),
                    String::new(),
                    "Five quick questions to find your level.".into(),
                    "Answers are shown after all five. Nothing is locked either way.".into(),
                    String::new(),
                    "[Enter] start  [S] skip  [Esc] back".into(),
                ],
            ),
            Stage::Placement { answers } => {
                let q = &PLACEMENT[answers.len()];
                let mut lines = vec![
                    format!("Question {} of {}", answers.len() + 1, PLACEMENT.len()),
                    String::new(),
                    q.prompt.into(),
                    String::new(),
                ];
                for (i, choice) in q.choices.iter().enumerate() {
                    lines.push(format!("[{}] {choice}", i + 1));
                }
                lines.push(String::new());
                lines.push("Press a number to answer.  [Esc] back".into());
                (" PLACEMENT ", lines)
            }
            Stage::PlacementDone { answers } => {
                let right = PLACEMENT
                    .iter()
                    .zip(answers)
                    .filter(|(q, a)| q.answer == **a)
                    .count();
                let mut lines = vec![
                    format!("{right} of {} correct.", PLACEMENT.len()),
                    String::new(),
                ];
                for (i, (q, chosen)) in PLACEMENT.iter().zip(answers).enumerate() {
                    let mark = if q.answer == *chosen { "✓" } else { "✗" };
                    lines.push(format!(
                        "{mark} {}. {}: {}",
                        i + 1,
                        q.subskill.title(),
                        q.choices[q.answer]
                    ));
                    lines.push(format!("   {}", q.explanation));
                }
                lines.push(String::new());
                lines.push("[Enter] see your skill map  [Esc] Learn".into());
                (" PLACEMENT RESULTS ", lines)
            }
            Stage::Home => (" LEARN ", self.home_lines()),
            Stage::Spot { id, choices } => {
                let Some(item) = self.queue.get(id) else {
                    return (" LEARN ", self.home_lines());
                };
                let mut lines = spot_lines(&item.observation);
                lines.push(String::new());
                lines.push("What do you do?".into());
                for (i, choice) in choices.iter().enumerate() {
                    lines.push(format!("[{}] {}", i + 1, display_label(item, choice)));
                }
                lines.push(String::new());
                lines.push("Press a number to answer.  [Esc] back".into());
                (" LEARN · YOUR SPOT ", lines)
            }
            Stage::Feedback(reveal) => (" LEARN · RESULT ", self.feedback_lines(reveal)),
            Stage::Progress(_) => (" PROGRESS ", Vec::new()),
        }
    }

    fn home_lines(&self) -> Vec<String> {
        let due = self.queue.due_count(self.today);
        let remaining = self.queue.remaining_today(self.today);
        let mut lines = Vec::new();
        if self.queue.items.is_empty() {
            lines.push("No spots saved yet.".into());
            lines.push(String::new());
            lines.push(
                "Spots appear here after decisions graded Inaccuracy or worse at the table.".into(),
            );
            lines.push("Each one comes back the next day, so play a few hands first.".into());
        } else if remaining == 0 {
            lines.push(format!(
                "Daily limit of {DAILY_CAP} reached. {due} spots wait until tomorrow."
            ));
        } else if due == 0 {
            let next = self.queue.items.iter().map(|i| i.due_day).min();
            let days = next.map_or(1, |d| d.saturating_sub(self.today).max(1));
            lines.push(format!(
                "No spots due. Next one comes back in {days} day{}.",
                if days == 1 { "" } else { "s" }
            ));
        } else {
            lines.push(format!("{due} spot{} due", if due == 1 { "" } else { "s" }));
            lines.push(format!("{remaining} of {DAILY_CAP} answers left today"));
        }
        if self.done_this_visit > 0 {
            lines.push(String::new());
            lines.push(format!("Answered this visit: {}", self.done_this_visit));
        }
        lines.push(String::new());
        let start = if self.next_spot().is_some() {
            "[Enter] start  "
        } else {
            ""
        };
        lines.push(format!("{start}[P] progress  [Esc] back to the table"));
        lines
    }

    fn feedback_lines(&self, reveal: &Reveal) -> Vec<String> {
        let item = &reveal.item;
        let bb = item.observation.big_blind_chips;
        let result = &reveal.result;
        let mut lines = vec![result.graded.headline(bb), String::new()];
        let best = best_action(item);
        let chosen = display_label(item, &reveal.chosen);
        lines.push(match &best {
            Some(best) if *best == reveal.chosen => format!("You chose {chosen}, the best action."),
            Some(best) => format!("You chose {chosen}. Best: {}.", display_label(item, best)),
            None => format!("You chose {chosen}."),
        });
        let reasons = &item.graded.reasons;
        let key = key_reason(reasons);
        if let Some(key) = key {
            lines.push(key.clone());
        }
        lines.push(match result.schedule {
            Schedule::Graduated => "Mastered: this spot leaves the queue.".into(),
            Schedule::Due {
                box_number,
                due_day,
            } => {
                let days = due_day.saturating_sub(self.today);
                format!(
                    "Comes back in {days} day{} (box {box_number} of {}).",
                    if days == 1 { "" } else { "s" },
                    review_queue::MAX_BOX
                )
            }
        });
        if self.details {
            lines.push(String::new());
            // The stored reasons after the first are about the table decision
            // ("Better: ..."), so this line comes first to frame them. The
            // first stored reason describes the table action and is replaced
            // by this line.
            lines.push(format!(
                "At the table you played {}: {}",
                super::grade::action_label(&item.taken),
                compact(&item.graded.headline(bb))
            ));
            for reason in reasons.iter().skip(1).filter(|r| Some(*r) != key) {
                lines.push(reason.clone());
            }
            if !item.graded.per_action_ev.is_empty() && bb > 0 {
                let evs = item
                    .graded
                    .per_action_ev
                    .iter()
                    .map(|a| format!("{} {:+.1} bb", a.action, a.ev_chips / f64::from(bb)))
                    .collect::<Vec<_>>()
                    .join(" · ");
                lines.push(format!("EV by action: {evs}"));
            }
            lines.push(
                "You are re-asked the identical spot, so you may remember the answer.".into(),
            );
        }
        lines.push(String::new());
        let why = if self.details { "hide" } else { "why" };
        lines.push(format!("[?] {why}  [Enter] next  [Esc] back"));
        lines
    }
}

/// How a stored choice label is shown. Facing one open raise, the chart's
/// "Raise" means a re-raise, so it says so; the stored label passed to
/// `ReviewQueue::answer` stays "Raise".
pub fn display_label(item: &ReviewItem, label: &str) -> String {
    if item.graded.source == Source::Chart
        && label == CHART_CHOICES[2]
        && vs_open::facing_open(&item.observation).is_ok()
    {
        format!("{label} (re-raise)")
    } else {
        label.to_string()
    }
}

/// The reason shown under a Learn answer. Stored reasons start with what was
/// done at the table and its cost, then the better action; both describe the
/// table decision rather than the answer just given, so the first reason
/// after them is shown.
fn key_reason(reasons: &[String]) -> Option<&String> {
    reasons.iter().skip(1).find(|r| !r.starts_with("Better:"))
}

/// Collapses runs of spaces, for headlines laid out in columns.
fn compact(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cards(cards: &[Card]) -> String {
    if cards.is_empty() {
        "none yet".into()
    } else {
        cards
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn seat_label(seat: SeatId, actor: SeatId) -> String {
    if seat == actor {
        "You".into()
    } else {
        format!("Bot {}", seat.as_u8())
    }
}

fn position_name(o: &Observation) -> &'static str {
    if o.actor == o.big_blind {
        return "Big blind";
    }
    // Heads-up, the button also posts the small blind, as the table shows.
    if o.actor == o.button && o.actor == o.small_blind {
        return "Button (small blind)";
    }
    coaching::chart_position(o).map_or("Big blind", |p| p.name())
}

fn act(action: &Action, you: bool) -> String {
    let verb = |base: &str, third: &str| {
        if you {
            base.to_string()
        } else {
            third.to_string()
        }
    };
    match action {
        Action::Fold => verb("fold", "folds"),
        Action::Check => verb("check", "checks"),
        Action::Call(v) => format!("{} {v}", verb("call", "calls")),
        Action::Bet(v) => format!("{} {v}", verb("bet", "bets")),
        Action::Raise(v) => format!("{} to {v}", verb("raise", "raises")),
        Action::AllIn(v) => format!("{} all-in to {v}", verb("go", "goes")),
    }
}

/// A compact text view of the frozen table. Only public information and the
/// player's own cards appear; the observation holds nothing else.
pub fn spot_lines(o: &Observation) -> Vec<String> {
    let own = o.own();
    let mut lines = vec![
        format!(
            "Hand {} · {} · you are {}",
            o.hand_id,
            o.phase.name(),
            position_name(o)
        ),
        format!(
            "Your cards: {}     Board: {}",
            cards(&o.hole_cards),
            cards(&o.board)
        ),
        format!(
            "Pot {} · to call {} · your stack {} · big blind {}",
            o.pot,
            o.call_cost(),
            own.stack,
            o.big_blind_chips
        ),
    ];
    let others = o
        .seats
        .iter()
        .filter(|s| s.seat != o.actor && s.participation != HandParticipation::NotDealt)
        .map(|s| {
            let state = match s.participation {
                HandParticipation::Folded => "folded".to_string(),
                HandParticipation::AllIn => "all-in".to_string(),
                _ => format!("{} chips", s.stack),
            };
            format!("{} {state}", seat_label(s.seat, o.actor))
        })
        .collect::<Vec<_>>();
    lines.push(format!("Opponents: {}", others.join(" · ")));
    lines.push("Action so far:".into());
    if !o.public_history.is_empty() {
        let mut street: Option<crate::game::multiway::MultiwayPhase> = None;
        let mut current: Vec<String> = Vec::new();
        for entry in &o.public_history {
            if street != Some(entry.phase) {
                if let Some(phase) = street {
                    lines.push(format!("  {}: {}", phase.name(), current.join(", ")));
                }
                street = Some(entry.phase);
                current.clear();
            }
            current.push(format!(
                "{} {}",
                seat_label(entry.seat, o.actor),
                act(&entry.action, entry.seat == o.actor)
            ));
        }
        if let Some(phase) = street {
            lines.push(format!("  {}: {}", phase.name(), current.join(", ")));
        }
    } else if !o.history.is_empty() {
        let all = o
            .history
            .iter()
            .map(|(seat, action)| {
                format!(
                    "{} {}",
                    seat_label(*seat, o.actor),
                    act(action, *seat == o.actor)
                )
            })
            .collect::<Vec<_>>();
        lines.push(format!("  {}", all.join(", ")));
    } else if o.phase == crate::game::multiway::MultiwayPhase::Preflop {
        lines.push("  only the blinds so far".into());
    } else {
        lines.push("  none yet".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{
        deck::{Rank, Suit},
        multiway::MultiwayPhase,
    };
    use crate::trainer::{
        facts::PublicAction,
        grade::{ActionEv, Grade, GradedDecision},
        review_queue::{tests::observation, InsertOutcome},
    };
    use ratatui::{backend::TestBackend, Terminal};

    const DAY: u32 = 20_000;

    fn temp_store(label: &str) -> Store {
        let root = std::env::temp_dir().join(format!(
            "openfelt-learn-ui-{label}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        Store { root }
    }

    fn solver_item(queue: &mut ReviewQueue, hand: u64) -> String {
        let mut graded = GradedDecision::from_ev_loss(Source::Solver, 12.0, 40).unwrap();
        graded.per_action_ev = vec![
            ActionEv {
                action: "Check".into(),
                ev_chips: 10.0,
            },
            ActionEv {
                action: "Bet 20".into(),
                ev_chips: -2.0,
            },
            ActionEv {
                action: "Bet 30".into(),
                ev_chips: 9.6,
            },
        ];
        graded.better_action = Some("Check".into());
        // The grader's order: the table action and cost, the better action,
        // then the driving reasons.
        graded.reasons = vec![
            "Bet 20. Cost 6.0 bb.".into(),
            "Better: Check, worth 6.0 bb more (Solver).".into(),
            "Betting here gets called only by better hands.".into(),
            "Checking keeps their bluffs in.".into(),
        ];
        graded.range_model_version = Some("public-action-heuristic-v1".into());
        let mut o = observation(hand, 1);
        o.public_history = vec![
            PublicAction {
                phase: MultiwayPhase::Preflop,
                seat: SeatId::new(1).unwrap(),
                action: Action::Raise(6),
                wager_after: 6,
            },
            PublicAction {
                phase: MultiwayPhase::Preflop,
                seat: SeatId::new(0).unwrap(),
                action: Action::Call(4),
                wager_after: 6,
            },
            PublicAction {
                phase: MultiwayPhase::Flop,
                seat: SeatId::new(0).unwrap(),
                action: Action::Check,
                wager_after: 0,
            },
        ];
        match queue.insert(o, Action::Bet(20), graded, None, DAY - 1) {
            InsertOutcome::Added(id) => id,
            other => panic!("{other:?}"),
        }
    }

    fn chart_item(queue: &mut ReviewQueue, hand: u64) -> String {
        let mut o = observation(hand, 2);
        o.phase = MultiwayPhase::Preflop;
        o.board.clear();
        o.hole_cards = vec![
            Card::new(Rank::Ten, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
        ];
        let mut graded = GradedDecision::from_chart(Grade::Wrong);
        graded.better_action = Some("Fold".into());
        graded.reasons = vec![
            "Called.".into(),
            "Better: Fold, the chart's choice from the big blind.".into(),
            "This hand rarely makes a strong pair, so fold.".into(),
        ];
        match queue.insert(o, Action::Call(2), graded, None, DAY - 1) {
            InsertOutcome::Added(id) => id,
            other => panic!("{other:?}"),
        }
    }

    fn placed() -> SkillMap {
        let mut skills = SkillMap::default();
        skills.apply_placement(None, DAY);
        skills
    }

    fn screen(ui: &LearnUi, width: u16, height: u16) -> Vec<String> {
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

    fn text(ui: &LearnUi) -> String {
        screen(ui, 80, 30).join("\n")
    }

    /// Everything fits inside the bordered box at 80 x 30: the bottom border
    /// row is intact, so nothing was cut off below it.
    fn assert_fits(ui: &LearnUi) {
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal.draw(|frame| ui.draw(frame)).unwrap();
        let (_, lines) = ui.body();
        let rows: usize = lines
            .iter()
            .map(|l| l.chars().count().max(1).div_ceil(74))
            .sum::<usize>()
            + ui.status.as_ref().map_or(0, |_| 2);
        assert!(rows <= 26, "{rows} rows: {lines:#?}");
    }

    #[test]
    fn empty_queue_explains_where_spots_come_from_and_esc_returns() {
        let store = temp_store("empty");
        let mut ui = LearnUi::with(ReviewQueue::default(), placed(), DAY);
        let shown = text(&ui);
        assert!(shown.contains("No spots saved yet"));
        assert!(shown.contains("graded Inaccuracy or worse at the table"));
        assert!(!shown.contains("[Enter] start"));
        assert!(!ui.key(KeyCode::Enter, &store));
        assert!(text(&ui).contains("No spots saved yet"));
        assert!(ui.key(KeyCode::Esc, &store));
        assert!(!shown.contains('\u{2014}'));
    }

    #[test]
    fn ev_spot_offers_stored_labels_and_answer_updates_schedule_and_skills() {
        let store = temp_store("ev");
        let mut queue = ReviewQueue::default();
        let id = solver_item(&mut queue, 7);
        let mut ui = LearnUi::with(queue, placed(), DAY);
        let home = text(&ui);
        assert!(home.contains("1 spot due"), "{home}");
        assert!(home.contains("20 of 20 answers left today"));
        assert!(!ui.key(KeyCode::Enter, &store));
        let spot = text(&ui);
        assert!(spot.contains("What do you do?"));
        assert!(spot.contains("[1] Check"));
        assert!(spot.contains("[2] Bet 20"));
        assert!(spot.contains("[3] Bet 30"));
        assert!(spot.contains("you are Big blind"));
        assert!(spot.contains("Preflop: Bot 1 raises to 6, You call 4"));
        assert!(spot.contains("Flop: You check"));
        assert!(spot.contains("Pot 40"));
        assert_fits(&ui);

        // Wrong answer: back to box 1, a failed drill check, answer shown.
        assert!(!ui.key(KeyCode::Char('2'), &store));
        let reveal = text(&ui);
        assert!(
            reveal.contains("▲ Blunder   -6.0 bb   Solver · modeled ranges"),
            "{reveal}"
        );
        assert!(reveal.contains("You chose Bet 20. Best: Check."));
        assert!(reveal.contains("Betting here gets called only by better hands."));
        assert!(!reveal.contains("Checking keeps their bluffs in."));
        // The table action and its cost are about the table decision, not
        // this answer, so they stay out of the one-line reply.
        assert!(!reveal.contains("Cost 6.0 bb"), "{reveal}");
        assert!(!reveal.contains("Better:"), "{reveal}");
        assert!(reveal.contains("Comes back in 1 day (box 1 of 5)."));
        assert_fits(&ui);
        ui.key(KeyCode::Char('?'), &store);
        let details = text(&ui);
        assert!(details.contains("Checking keeps their bluffs in."));
        assert!(details.contains("Better: Check, worth 6.0 bb more (Solver)."));
        assert_eq!(
            details.matches("Betting here gets called").count(),
            1,
            "{details}"
        );
        assert!(
            details.contains("At the table you played Bet 20: ▲ Blunder -6.0 bb Solver"),
            "{details}"
        );
        assert!(details.contains("EV by action: Check +5.0 bb"));
        assert!(details.contains("identical spot"));
        assert_fits(&ui);

        let item = ui.queue().get(&id).unwrap();
        assert_eq!(
            (item.box_number, item.due_day, item.attempts),
            (1, DAY + 1, 1)
        );
        let subskill = Subskill::ValueAndBluffs;
        let state = ui.skills().state(subskill).unwrap();
        assert_eq!(state.last_shown_day, Some(DAY));
        assert!(state.correct_since_change.is_empty());
        // Saved to disk.
        assert_eq!(store.review_queue().unwrap(), *ui.queue());
        assert_eq!(store.skills().unwrap(), *ui.skills());

        // Next: nothing else due today.
        ui.key(KeyCode::Enter, &store);
        let home = text(&ui);
        assert!(home.contains("Next one comes back in 1 day"), "{home}");
        assert!(home.contains("Answered this visit: 1"));

        // Next day, a correct answer moves it up a box and counts as recall.
        let mut ui = LearnUi::with(
            store.review_queue().unwrap(),
            store.skills().unwrap(),
            DAY + 1,
        );
        ui.key(KeyCode::Enter, &store);
        ui.key(KeyCode::Char('1'), &store);
        assert!(text(&ui).contains("You chose Check, the best action."));
        assert!(text(&ui).contains("Comes back in 3 days (box 2 of 5)."));
        let state = ui.skills().state(subskill).unwrap();
        assert_eq!(state.correct_since_change.len(), 1);
        assert_eq!(state.correct_since_change[0].id, id);
        assert!(!ui.key(KeyCode::Esc, &store));
        assert!(ui.key(KeyCode::Esc, &store));
        std::fs::remove_dir_all(&store.root).unwrap();
    }

    #[test]
    fn chart_spot_offers_chart_choices_and_records_starting_hands() {
        let store = temp_store("chart");
        let mut queue = ReviewQueue::default();
        let id = chart_item(&mut queue, 9);
        let mut ui = LearnUi::with(queue, placed(), DAY);
        ui.key(KeyCode::Enter, &store);
        let spot = text(&ui);
        for (i, label) in CHART_CHOICES.iter().enumerate() {
            assert!(spot.contains(&format!("[{}] {label}", i + 1)), "{spot}");
        }
        assert!(spot.contains("Board: none yet"));
        assert!(spot.contains("Your cards: 10♠"));
        assert!(spot.contains("Preflop"));
        assert!(spot.contains("  only the blinds so far"), "{spot}");
        ui.key(KeyCode::Char('1'), &store);
        let reveal = text(&ui);
        assert!(!reveal.contains("Called."), "{reveal}");
        assert!(
            reveal.contains("✓✓ Best move   Chart · OpenFelt baseline"),
            "{reveal}"
        );
        assert!(reveal.contains("You chose Fold, the best action."));
        assert!(reveal.contains("This hand rarely makes a strong pair"));
        assert_eq!(ui.queue().get(&id).unwrap().box_number, 2);
        let state = ui.skills().state(Subskill::StartingHands).unwrap();
        assert_eq!(state.correct_since_change[0].id, id);
        assert_eq!(state.last_shown_day, Some(DAY));
        std::fs::remove_dir_all(&store.root).unwrap();
    }

    #[test]
    fn spots_never_show_anything_but_public_data_and_own_cards() {
        let mut queue = ReviewQueue::default();
        solver_item(&mut queue, 7);
        let item = queue.items[0].clone();
        let lines = spot_lines(&item.observation).join("\n");
        // Only the hero's two cards and the five board cards are displayed.
        let shown_cards = lines.matches('\u{FE0E}').count();
        assert_eq!(shown_cards, 7, "{lines}");
    }

    #[test]
    fn facing_an_open_raise_the_chart_raise_reads_as_a_re_raise() {
        let store = temp_store("reraise");
        let mut o = observation(11, 2);
        o.phase = MultiwayPhase::Preflop;
        o.board.clear();
        o.history = vec![(SeatId::new(1).unwrap(), Action::Raise(6))];
        assert!(
            vs_open::facing_open(&o).is_ok(),
            "{:?}",
            vs_open::facing_open(&o)
        );
        let mut graded = GradedDecision::from_chart(Grade::Wrong);
        graded.better_action = Some("Raise".into());
        graded.reasons = vec![
            "Called.".into(),
            "Better: Raise.".into(),
            "Big hands re-raise.".into(),
        ];
        let mut queue = ReviewQueue::default();
        let id = match queue.insert(o, Action::Call(4), graded, None, DAY - 1) {
            InsertOutcome::Added(id) => id,
            other => panic!("{other:?}"),
        };
        let mut ui = LearnUi::with(queue, placed(), DAY);
        ui.key(KeyCode::Enter, &store);
        let spot = text(&ui);
        assert!(spot.contains("[1] Fold"), "{spot}");
        assert!(spot.contains("[2] Call"), "{spot}");
        assert!(spot.contains("[3] Raise (re-raise)"), "{spot}");
        // The answer is graded against the stored label "Raise".
        ui.key(KeyCode::Char('3'), &store);
        let reveal = text(&ui);
        assert!(
            reveal.contains("You chose Raise (re-raise), the best action."),
            "{reveal}"
        );
        assert_eq!(ui.queue().get(&id).unwrap().correct, 1);

        // An unopened-pot chart spot keeps the plain label.
        let mut queue = ReviewQueue::default();
        chart_item(&mut queue, 12);
        let mut ui = LearnUi::with(queue, placed(), DAY);
        ui.key(KeyCode::Enter, &store);
        let spot = text(&ui);
        assert!(
            spot.contains("[3] Raise\n") || spot.contains("[3] Raise "),
            "{spot}"
        );
        assert!(!spot.contains("re-raise"), "{spot}");
        let _ = std::fs::remove_dir_all(&store.root);
    }

    #[test]
    fn heads_up_button_is_also_named_the_small_blind() {
        let mut o = observation(1, 1);
        o.actor = SeatId::new(1).unwrap();
        let lines = spot_lines(&o);
        assert!(
            lines[0].contains("you are Button (small blind)"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l == "  none yet"), "{lines:?}");
    }

    #[test]
    fn save_failure_shows_a_status_line_and_keeps_going() {
        let file = std::env::temp_dir().join(format!(
            "openfelt-learn-ui-file-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::write(&file, "not a directory").unwrap();
        let store = Store { root: file.clone() };
        let mut queue = ReviewQueue::default();
        solver_item(&mut queue, 7);
        let mut ui = LearnUi::with(queue, placed(), DAY);
        ui.key(KeyCode::Enter, &store);
        assert!(!ui.key(KeyCode::Char('1'), &store));
        let shown = text(&ui);
        assert!(shown.contains("Learn queue not saved"), "{shown}");
        assert!(shown.contains("Comes back in 3 days"));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn daily_cap_and_ungradable_items_are_handled() {
        let store = temp_store("cap");
        let mut queue = ReviewQueue::default();
        solver_item(&mut queue, 7);
        queue.answered = review_queue::DayCount {
            day: DAY,
            count: DAILY_CAP as u32,
        };
        let ui = LearnUi::with(queue, placed(), DAY);
        assert!(text(&ui).contains("Daily limit of 20 reached"));

        // A solver item without EVs cannot be drilled and is never offered.
        let mut queue = ReviewQueue::default();
        let id = solver_item(&mut queue, 8);
        queue.items[0].graded.per_action_ev.clear();
        let mut ui = LearnUi::with(queue, placed(), DAY);
        assert!(choices_for(ui.queue().get(&id).unwrap()).is_empty());
        ui.key(KeyCode::Enter, &store);
        assert!(text(&ui).contains("1 spot due"));
        assert!(!text(&ui).contains("[Enter] start"));
    }

    #[test]
    fn placement_offer_runs_five_questions_then_shows_answers_and_skill_map() {
        let store = temp_store("placement");
        let mut ui = LearnUi::with(ReviewQueue::default(), SkillMap::default(), DAY);
        let offer = text(&ui);
        assert!(offer.contains("Five quick questions to find your level."));
        assert!(offer.contains("[Enter] start  [S] skip"));
        assert_fits(&ui);
        ui.key(KeyCode::Enter, &store);
        // Correct on the three easy ones, wrong on both hard ones.
        for (i, key) in ['2', '3', '2', '1', '3'].into_iter().enumerate() {
            let shown = text(&ui);
            assert!(
                shown.contains(&format!("Question {} of 5", i + 1)),
                "{shown}"
            );
            assert!(shown.contains(PLACEMENT[i].prompt.split(' ').next().unwrap()));
            assert!(!shown.contains(PLACEMENT[i].explanation));
            assert_fits(&ui);
            ui.key(KeyCode::Char(key), &store);
        }
        let results = text(&ui);
        assert!(results.contains("3 of 5 correct."), "{results}");
        assert!(ui.body().1.iter().any(|l| l.contains("10 / 50 = 20%")));
        assert_fits(&ui);
        let skills = ui.skills().clone();
        assert!(skills.placement_done);
        assert_eq!(skills.level(Subskill::RulesAndRankings), 1);
        assert_eq!(skills.level(Subskill::StartingHands), 1);
        assert_eq!(skills.level(Subskill::Position), 1);
        assert_eq!(skills.level(Subskill::PotOddsAndEquity), 0);
        assert_eq!(skills.level(Subskill::OutsAndDraws), 0);
        assert_eq!(store.skills().unwrap(), skills);
        ui.key(KeyCode::Enter, &store);
        let map = text(&ui);
        assert!(map.contains("Poker fundamentals"), "{map}");
        assert!(map.contains("Pot odds and equity"));
        ui.key(KeyCode::Esc, &store);
        assert!(text(&ui).contains("No spots saved yet"));
        // Reopening does not offer placement again.
        let again = LearnUi::open(&store).unwrap();
        assert!(!text(&again).contains("Five quick questions"));
        std::fs::remove_dir_all(&store.root).unwrap();
    }

    #[test]
    fn placement_can_be_skipped_or_left_for_later() {
        let store = temp_store("skip");
        let mut ui = LearnUi::with(ReviewQueue::default(), SkillMap::default(), DAY);
        ui.key(KeyCode::Enter, &store);
        ui.key(KeyCode::Char('1'), &store);
        // Esc mid-placement closes and leaves it on offer.
        assert!(ui.key(KeyCode::Esc, &store));
        assert!(!ui.skills().placement_done);
        let mut ui = LearnUi::with(ReviewQueue::default(), SkillMap::default(), DAY);
        ui.key(KeyCode::Char('S'), &store);
        assert!(ui.skills().placement_done);
        assert_eq!(ui.skills().overall_percent(), 0);
        assert!(store.skills().unwrap().placement_done);
        assert!(text(&ui).contains("No spots saved yet"));
        ui.key(KeyCode::Char('p'), &store);
        assert!(text(&ui).contains("Not enough graded decisions yet"));
        ui.key(KeyCode::Esc, &store);
        assert!(text(&ui).contains("No spots saved yet"));
        std::fs::remove_dir_all(&store.root).unwrap();
    }

    #[test]
    fn placement_content_is_well_formed() {
        assert_eq!(PLACEMENT[0].tier, PlacementTier::Easy);
        assert_eq!(PLACEMENT[4].tier, PlacementTier::Hard);
        // The right answer is not always the same key, so pressing 1 five
        // times does not place a beginner at the top.
        let keys = PLACEMENT.iter().map(|q| q.answer).collect::<Vec<_>>();
        assert!(keys.iter().any(|a| *a != keys[0]), "{keys:?}");
        for q in &PLACEMENT {
            assert!(q.answer < q.choices.len());
            assert!(q.choices.len() <= 9);
            for text in [q.prompt, q.explanation]
                .into_iter()
                .chain(q.choices.iter().copied())
            {
                assert!(!text.contains('\u{2014}'));
            }
        }
        // The arithmetic in the explanations is right.
        assert_eq!(10 * 100 / (30 + 10 + 10), 20);
        assert_eq!((8.0_f64 / 46.0 * 100.0).round(), 17.0);
        assert_eq!(
            ((1.0 - (39.0 / 47.0) * (38.0 / 46.0)) * 100.0_f64).round(),
            31.0
        );
    }
}
