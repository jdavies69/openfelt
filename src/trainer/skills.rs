//! Skill map: eight subskills with levels 0 to 5 computed from evidence.
//!
//! See `docs/openfelt/LEARNING_PLAN.md` section 6.5. Levels are never
//! self-reported. Pure logic with no wall clock: days are UTC day numbers as
//! produced by `review_queue::day_number`. Persistence lives in `storage.rs`
//! (`skills.json`). Question content is supplied by the UI; this module scores.
//!
//! Level rules (initial values, pending calibration):
//! - Levels 1 to 3: a level rises by one after [`CHECKS_TO_RISE`] correct Drill
//!   or Placement checks with distinct ids since the last level change, at least
//!   one of them on a day strictly later than the last day the player was shown
//!   an answer for that subskill (unprompted recall).
//! - Level 4: the same recall evidence plus table evidence: at least
//!   [`TABLE_MIN_DECISIONS`] graded table decisions in the subskill's recent
//!   window of [`TABLE_WINDOW`], with an Inaccuracy-or-worse rate below
//!   [`TABLE_MAX_MISS_RATE`].
//! - Level 5: level 4 plus [`EDGE_CASES_TO_RISE`] passed EdgeCase checks on
//!   different days since reaching level 4, at least one after the answer was
//!   last shown.
//! - A failed Drill check (a spaced review) resets the progress counter, and if
//!   it falls on a day later than the last level change it also lowers the
//!   level by one (not below 0). Failed Table checks only feed the table miss
//!   rate; failed Placement and EdgeCase checks change nothing.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// Schema version of `skills.json`.
pub const SKILLS_VERSION: u32 = 1;
pub const MAX_LEVEL: u8 = 5;
/// Independent correct checks needed for each rise to levels 1 to 4.
pub const CHECKS_TO_RISE: usize = 2;
/// Table evidence for level 4: minimum graded decisions in the window.
pub const TABLE_MIN_DECISIONS: usize = 50;
/// Table evidence for level 4: Inaccuracy-or-worse share must be below this.
pub const TABLE_MAX_MISS_RATE: f64 = 0.15;
/// Most recent graded table decisions kept per subskill.
pub const TABLE_WINDOW: usize = 100;
/// Passed edge-case checks on distinct days needed for level 5.
pub const EDGE_CASES_TO_RISE: usize = 2;
/// Highest level placement can award.
pub const PLACEMENT_MAX_LEVEL: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subskill {
    RulesAndRankings,
    StartingHands,
    Position,
    PotOddsAndEquity,
    OutsAndDraws,
    ValueAndBluffs,
    BetSizing,
    BoardsAndRanges,
}

impl Subskill {
    /// Teaching order.
    pub const ALL: [Subskill; 8] = [
        Subskill::RulesAndRankings,
        Subskill::StartingHands,
        Subskill::Position,
        Subskill::PotOddsAndEquity,
        Subskill::OutsAndDraws,
        Subskill::ValueAndBluffs,
        Subskill::BetSizing,
        Subskill::BoardsAndRanges,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Subskill::RulesAndRankings => "Rules and hand rankings",
            Subskill::StartingHands => "Starting hands",
            Subskill::Position => "Position",
            Subskill::PotOddsAndEquity => "Pot odds and equity",
            Subskill::OutsAndDraws => "Outs and draws",
            Subskill::ValueAndBluffs => "Value betting and bluffing",
            Subskill::BetSizing => "Bet sizing",
            Subskill::BoardsAndRanges => "Reading the board and ranges",
        }
    }

    /// Position in teaching order, from 0.
    pub fn order(self) -> usize {
        Subskill::ALL
            .iter()
            .position(|s| *s == self)
            .expect("listed")
    }
}

/// What each level means.
pub fn level_meaning(level: u8) -> &'static str {
    match level {
        0 => "Unaware",
        1 => "Heard of it",
        2 => "Can follow along",
        3 => "Can do it with help",
        4 => "Can do it independently",
        _ => "Can teach it and handle edge cases",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// A drill or spaced-review question.
    Drill,
    /// A graded table decision. `correct` means Best or Correct.
    Table,
    /// A placement question.
    Placement,
    /// An edge-case question, used for level 5.
    EdgeCase,
}

/// One piece of evidence. `id` names the question or decision so repeats of the
/// same item do not count as independent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub subskill: Subskill,
    pub id: String,
    pub correct: bool,
    pub day: u32,
    pub kind: CheckKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectCheck {
    pub id: String,
    pub day: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillState {
    pub level: u8,
    pub last_level_change_day: Option<u32>,
    /// Latest day the player was shown an answer for this subskill.
    pub last_shown_day: Option<u32>,
    /// Correct Drill or Placement checks since the last level change.
    pub correct_since_change: Vec<CorrectCheck>,
    /// Passed edge-case checks since the last level change.
    pub edge_case_passes: Vec<CorrectCheck>,
    /// Recent graded table decisions, oldest first; `true` is Inaccuracy or worse.
    pub table_misses: VecDeque<bool>,
}

impl SkillState {
    fn unprompted(&self, day: u32) -> bool {
        self.last_shown_day.is_none_or(|shown| day > shown)
    }

    fn recall_ready(&self) -> bool {
        self.correct_since_change.len() >= CHECKS_TO_RISE
            && self
                .correct_since_change
                .iter()
                .any(|c| self.unprompted(c.day))
    }

    /// True when the table window meets the level-4 bar.
    pub fn table_gate_met(&self) -> bool {
        let total = self.table_misses.len();
        if total < TABLE_MIN_DECISIONS {
            return false;
        }
        let misses = self.table_misses.iter().filter(|m| **m).count();
        (misses as f64) / (total as f64) < TABLE_MAX_MISS_RATE
    }

    fn edge_ready(&self) -> bool {
        let mut days: Vec<u32> = self.edge_case_passes.iter().map(|c| c.day).collect();
        days.sort_unstable();
        days.dedup();
        days.len() >= EDGE_CASES_TO_RISE
            && self.edge_case_passes.iter().any(|c| self.unprompted(c.day))
    }

    fn change_level(&mut self, level: u8, day: u32) {
        self.level = level;
        self.last_level_change_day = Some(day);
        self.correct_since_change.clear();
        self.edge_case_passes.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelChange {
    Unchanged,
    Rose(u8),
    Fell(u8),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillMap {
    pub version: u32,
    /// Whether placement was taken or skipped. Placement is offered once.
    pub placement_done: bool,
    pub skills: BTreeMap<Subskill, SkillState>,
}

impl Default for SkillMap {
    fn default() -> Self {
        Self {
            version: SKILLS_VERSION,
            placement_done: false,
            skills: BTreeMap::new(),
        }
    }
}

impl SkillMap {
    pub fn level(&self, subskill: Subskill) -> u8 {
        self.skills.get(&subskill).map_or(0, |s| s.level)
    }

    pub fn state(&self, subskill: Subskill) -> Option<&SkillState> {
        self.skills.get(&subskill)
    }

    /// Records that the player saw the answer for a subskill on `day`. Checks on
    /// or before this day are not unprompted recall.
    pub fn shown_answer(&mut self, subskill: Subskill, day: u32) {
        let state = self.skills.entry(subskill).or_default();
        state.last_shown_day = Some(state.last_shown_day.map_or(day, |d| d.max(day)));
    }

    /// Records one check and applies the level rules. At most one level change
    /// per check.
    pub fn record(&mut self, check: Check) -> LevelChange {
        let state = self.skills.entry(check.subskill).or_default();
        match (check.kind, check.correct) {
            (CheckKind::Table, miss_free) => {
                state.table_misses.push_back(!miss_free);
                while state.table_misses.len() > TABLE_WINDOW {
                    state.table_misses.pop_front();
                }
            }
            (CheckKind::Drill | CheckKind::Placement, true) => {
                if !state.correct_since_change.iter().any(|c| c.id == check.id) {
                    state.correct_since_change.push(CorrectCheck {
                        id: check.id,
                        day: check.day,
                    });
                }
            }
            (CheckKind::EdgeCase, true) => {
                if state.level >= 4 && !state.edge_case_passes.iter().any(|c| c.id == check.id) {
                    state.edge_case_passes.push(CorrectCheck {
                        id: check.id,
                        day: check.day,
                    });
                }
            }
            (CheckKind::Drill, false) => {
                let spaced = state
                    .last_level_change_day
                    .is_none_or(|changed| check.day > changed);
                if spaced && state.level > 0 {
                    let level = state.level - 1;
                    state.change_level(level, check.day);
                    return LevelChange::Fell(level);
                }
                state.correct_since_change.clear();
                state.edge_case_passes.clear();
                return LevelChange::Unchanged;
            }
            (CheckKind::Placement | CheckKind::EdgeCase, false) => {}
        }
        let ready = match state.level {
            0..=2 => state.recall_ready(),
            3 => state.recall_ready() && state.table_gate_met(),
            4 => state.edge_ready(),
            _ => false,
        };
        if ready {
            let level = state.level + 1;
            state.change_level(level, check.day);
            LevelChange::Rose(level)
        } else {
            LevelChange::Unchanged
        }
    }

    /// Applies placement results, or `None` when placement was skipped (every
    /// level stays at 0). Placement is offered once; later calls do nothing.
    pub fn apply_placement(&mut self, answers: Option<&[PlacementAnswer]>, day: u32) {
        if self.placement_done {
            return;
        }
        self.placement_done = true;
        let Some(answers) = answers else {
            return;
        };
        for (subskill, level) in placement_levels(answers) {
            if level > 0 {
                self.skills
                    .entry(subskill)
                    .or_default()
                    .change_level(level, day);
            }
        }
    }

    /// The lowest-level subskill, earliest in teaching order on ties, among
    /// those whose earlier subskills are all at level 2 or more. `None` when
    /// everything is at level 5. Advisory only; nothing is locked.
    pub fn recommended_focus(&self) -> Option<Subskill> {
        let mut best: Option<(u8, Subskill)> = None;
        for subskill in Subskill::ALL {
            let level = self.level(subskill);
            if level < MAX_LEVEL && best.is_none_or(|(b, _)| level < b) {
                best = Some((level, subskill));
            }
            if level < 2 {
                break;
            }
        }
        best.map(|(_, s)| s)
    }

    /// `sum(levels) / (8 * 5)` as a whole percent, rounded down.
    pub fn overall_percent(&self) -> u32 {
        let sum: u32 = Subskill::ALL
            .iter()
            .map(|s| u32::from(self.level(*s)))
            .sum();
        sum * 100 / (Subskill::ALL.len() as u32 * u32::from(MAX_LEVEL))
    }

    /// The progress map as plain text, at most 80 columns wide. `footer` is an
    /// optional trend line supplied by the caller.
    pub fn render(&self, footer: Option<&str>) -> String {
        const WIDTH: usize = 67;
        const TITLE_WIDTH: usize = 29;
        let rule = format!(" {}", "-".repeat(WIDTH - 1));
        let percent = self.overall_percent();
        let left = " Poker fundamentals";
        let right = format!("overall: {} {percent}%", bar((percent / 10) as usize, 10));
        let gap = WIDTH - left.chars().count() - right.chars().count();
        let mut lines = vec![format!("{left}{}{right}", " ".repeat(gap)), rule.clone()];
        let focus = self.recommended_focus();
        for subskill in Subskill::ALL {
            let level = self.level(subskill);
            let marker = if focus == Some(subskill) {
                "  <- current focus"
            } else {
                ""
            };
            lines.push(format!(
                " {:<TITLE_WIDTH$}[{}]  {level}/{MAX_LEVEL}{marker}",
                subskill.title(),
                bar(usize::from(level) * 2, 10),
            ));
        }
        lines.push(rule);
        if let Some(footer) = footer {
            lines.push(format!(" {footer}"));
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }
}

fn bar(filled: usize, width: usize) -> String {
    let filled = filled.min(width);
    format!(
        "{}{}",
        "\u{2588}".repeat(filled),
        "\u{2591}".repeat(width - filled)
    )
}

/// Difficulty of a placement question. Easy questions can award level 1,
/// hard ones level 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementTier {
    Easy,
    Hard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementAnswer {
    pub subskill: Subskill,
    pub tier: PlacementTier,
    pub correct: bool,
}

/// Number of placement questions, ordered easy to hard by the caller.
pub const PLACEMENT_QUESTIONS: usize = 5;

/// Maps placement answers to starting levels, capped at [`PLACEMENT_MAX_LEVEL`].
/// Per subskill: any missed Easy question gives 0; otherwise a correct Hard
/// question with no missed Hard question gives 2; otherwise a correct Easy
/// question gives 1; otherwise 0. Subskills without questions start at 0.
pub fn placement_levels(answers: &[PlacementAnswer]) -> BTreeMap<Subskill, u8> {
    let mut levels = BTreeMap::new();
    for subskill in Subskill::ALL {
        let mine = || answers.iter().filter(move |a| a.subskill == subskill);
        let has = |tier: PlacementTier, correct: bool| {
            mine().any(|a| a.tier == tier && a.correct == correct)
        };
        let level = if has(PlacementTier::Easy, false) {
            0
        } else if has(PlacementTier::Hard, true) && !has(PlacementTier::Hard, false) {
            PLACEMENT_MAX_LEVEL
        } else if has(PlacementTier::Easy, true) {
            1
        } else {
            0
        };
        levels.insert(subskill, level);
    }
    levels
}

/// The subskill a graded table decision gives evidence for. Shared by the
/// grader (table checks) and Learn mode (drill checks) so both agree.
pub fn subskill_for_decision(
    observation: &crate::trainer::facts::Observation,
    source: crate::trainer::grade::Source,
) -> Subskill {
    use crate::game::multiway::MultiwayPhase;
    use crate::trainer::grade::Source;
    match (observation.phase, source) {
        (MultiwayPhase::Preflop, _) | (_, Source::Chart) => Subskill::StartingHands,
        (_, Source::Estimate) => Subskill::PotOddsAndEquity,
        (MultiwayPhase::River, Source::Solver) => Subskill::ValueAndBluffs,
        (_, Source::Solver) => Subskill::BoardsAndRanges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(subskill: Subskill, id: &str, correct: bool, day: u32, kind: CheckKind) -> Check {
        Check {
            subskill,
            id: id.into(),
            correct,
            day,
            kind,
        }
    }

    fn drill(map: &mut SkillMap, id: &str, correct: bool, day: u32) -> LevelChange {
        map.record(check(
            Subskill::Position,
            id,
            correct,
            day,
            CheckKind::Drill,
        ))
    }

    fn set_level(map: &mut SkillMap, subskill: Subskill, level: u8, day: u32) {
        map.skills
            .entry(subskill)
            .or_default()
            .change_level(level, day);
    }

    #[test]
    fn subskills_are_in_teaching_order_with_titles() {
        assert_eq!(Subskill::ALL.len(), 8);
        assert_eq!(Subskill::ALL[0].title(), "Rules and hand rankings");
        assert_eq!(Subskill::BoardsAndRanges.order(), 7);
        assert_eq!(level_meaning(0), "Unaware");
        assert_eq!(level_meaning(5), "Can teach it and handle edge cases");
    }

    #[test]
    fn rise_needs_two_independent_checks_with_unprompted_recall() {
        let mut map = SkillMap::default();
        map.shown_answer(Subskill::Position, 10);
        // Two correct checks on the day the answer was shown: no rise.
        assert_eq!(drill(&mut map, "q1", true, 10), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "q2", true, 10), LevelChange::Unchanged);
        // The same question again is not independent, even on a later day.
        assert_eq!(drill(&mut map, "q2", true, 11), LevelChange::Unchanged);
        // A new question on a later day is unprompted recall.
        assert_eq!(drill(&mut map, "q3", true, 11), LevelChange::Rose(1));
        assert_eq!(map.level(Subskill::Position), 1);
        // Counter reset: one more check is not enough.
        assert_eq!(drill(&mut map, "q4", true, 12), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "q5", true, 12), LevelChange::Rose(2));
        assert_eq!(drill(&mut map, "q6", true, 13), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "q7", true, 13), LevelChange::Rose(3));
        // Level 4 needs table evidence too.
        assert_eq!(drill(&mut map, "q8", true, 14), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "q9", true, 14), LevelChange::Unchanged);
        assert_eq!(map.level(Subskill::Position), 3);
    }

    #[test]
    fn showing_the_answer_later_requires_fresh_recall() {
        let mut map = SkillMap::default();
        assert_eq!(drill(&mut map, "q1", true, 5), LevelChange::Unchanged);
        map.shown_answer(Subskill::Position, 8);
        // Showing an earlier day does not move the shown day backwards.
        map.shown_answer(Subskill::Position, 3);
        assert_eq!(
            map.state(Subskill::Position).unwrap().last_shown_day,
            Some(8)
        );
        // Neither q1 (day 5) nor q2 (day 8) is after the answer was last shown.
        assert_eq!(drill(&mut map, "q2", true, 8), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "q3", true, 9), LevelChange::Rose(1));

        let mut map = SkillMap::default();
        map.shown_answer(Subskill::Position, 8);
        assert_eq!(drill(&mut map, "a", true, 7), LevelChange::Unchanged);
        assert_eq!(drill(&mut map, "b", true, 8), LevelChange::Unchanged);
        assert_eq!(map.level(Subskill::Position), 0);
    }

    #[test]
    fn level_four_requires_table_evidence() {
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::Position, 3, 1);
        let table = |map: &mut SkillMap, n: usize, good: bool| {
            for i in 0..n {
                map.record(check(
                    Subskill::Position,
                    &format!("t{i}"),
                    good,
                    2,
                    CheckKind::Table,
                ));
            }
        };
        // 49 clean table decisions: not enough volume.
        table(&mut map, 49, true);
        drill(&mut map, "q1", true, 3);
        assert_eq!(drill(&mut map, "q2", true, 3), LevelChange::Unchanged);
        // 50 decisions with 1 miss (2%) passes; the table check itself triggers the rise.
        assert_eq!(
            map.record(check(Subskill::Position, "t49", false, 3, CheckKind::Table)),
            LevelChange::Rose(4)
        );

        // A miss rate of 15% or more fails the gate.
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::Position, 3, 1);
        table(&mut map, 51, true);
        table(&mut map, 9, false);
        assert!(!map.state(Subskill::Position).unwrap().table_gate_met()); // 9/60 = 15%
        drill(&mut map, "q1", true, 3);
        assert_eq!(drill(&mut map, "q2", true, 3), LevelChange::Unchanged);
        table(&mut map, 1, true); // 9/61 < 15%
        assert_eq!(map.level(Subskill::Position), 4);
    }

    #[test]
    fn table_window_keeps_recent_decisions() {
        let mut map = SkillMap::default();
        for i in 0..(TABLE_WINDOW + 30) {
            map.record(check(
                Subskill::BetSizing,
                &format!("t{i}"),
                i >= 30,
                1,
                CheckKind::Table,
            ));
        }
        let state = map.state(Subskill::BetSizing).unwrap();
        assert_eq!(state.table_misses.len(), TABLE_WINDOW);
        assert!(state.table_gate_met());
    }

    #[test]
    fn level_five_requires_edge_cases_on_different_days() {
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::Position, 4, 1);
        let edge = |map: &mut SkillMap, id: &str, day: u32| {
            map.record(check(
                Subskill::Position,
                id,
                true,
                day,
                CheckKind::EdgeCase,
            ))
        };
        // Drill checks do not raise level 4.
        drill(&mut map, "q1", true, 2);
        assert_eq!(drill(&mut map, "q2", true, 3), LevelChange::Unchanged);
        assert_eq!(edge(&mut map, "e1", 2), LevelChange::Unchanged);
        assert_eq!(edge(&mut map, "e2", 2), LevelChange::Unchanged);
        assert_eq!(edge(&mut map, "e3", 4), LevelChange::Rose(5));
        assert_eq!(edge(&mut map, "e4", 9), LevelChange::Unchanged);
        assert_eq!(map.level(Subskill::Position), 5);

        // Edge cases below level 4 do not bank toward level 5.
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::Position, 3, 1);
        edge(&mut map, "e1", 2);
        edge(&mut map, "e2", 3);
        assert!(map
            .state(Subskill::Position)
            .unwrap()
            .edge_case_passes
            .is_empty());
    }

    #[test]
    fn spaced_failure_lowers_level_and_resets_progress() {
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::Position, 2, 10);
        drill(&mut map, "q1", true, 11);
        // A miss on the same day as the level change resets progress only.
        set_level(&mut map, Subskill::Position, 2, 11);
        drill(&mut map, "q2", true, 11);
        assert_eq!(drill(&mut map, "q3", false, 11), LevelChange::Unchanged);
        assert_eq!(map.level(Subskill::Position), 2);
        assert!(map
            .state(Subskill::Position)
            .unwrap()
            .correct_since_change
            .is_empty());
        // A miss on a later day lowers the level.
        drill(&mut map, "q4", true, 12);
        assert_eq!(drill(&mut map, "q5", false, 12), LevelChange::Fell(1));
        let state = map.state(Subskill::Position).unwrap();
        assert_eq!(state.last_level_change_day, Some(12));
        assert!(state.correct_since_change.is_empty());
        assert_eq!(drill(&mut map, "q6", false, 13), LevelChange::Fell(0));
        assert_eq!(drill(&mut map, "q7", false, 14), LevelChange::Unchanged);
        assert_eq!(map.level(Subskill::Position), 0);
        // Failed table, placement and edge-case checks never lower the level.
        set_level(&mut map, Subskill::Position, 4, 14);
        for kind in [CheckKind::Table, CheckKind::Placement, CheckKind::EdgeCase] {
            map.record(check(Subskill::Position, "x", false, 20, kind));
        }
        assert_eq!(map.level(Subskill::Position), 4);
    }

    #[test]
    fn placement_maps_answers_to_starting_levels() {
        use PlacementTier::{Easy, Hard};
        let a = |subskill, tier, correct| PlacementAnswer {
            subskill,
            tier,
            correct,
        };
        let answers = [
            a(Subskill::RulesAndRankings, Easy, true),
            a(Subskill::RulesAndRankings, Hard, true),
            a(Subskill::StartingHands, Easy, true),
            a(Subskill::Position, Easy, false),
            a(Subskill::Position, Hard, true),
            a(Subskill::PotOddsAndEquity, Hard, false),
        ];
        let levels = placement_levels(&answers);
        assert_eq!(levels[&Subskill::RulesAndRankings], 2);
        assert_eq!(levels[&Subskill::StartingHands], 1);
        assert_eq!(levels[&Subskill::Position], 0);
        assert_eq!(levels[&Subskill::PotOddsAndEquity], 0);
        assert_eq!(levels[&Subskill::BoardsAndRanges], 0);
        assert!(levels.values().all(|l| *l <= PLACEMENT_MAX_LEVEL));
        let mixed_hard = [
            a(Subskill::BetSizing, Easy, true),
            a(Subskill::BetSizing, Hard, true),
            a(Subskill::BetSizing, Hard, false),
        ];
        assert_eq!(placement_levels(&mixed_hard)[&Subskill::BetSizing], 1);

        let mut map = SkillMap::default();
        map.apply_placement(Some(&answers), 50);
        assert!(map.placement_done);
        assert_eq!(map.level(Subskill::RulesAndRankings), 2);
        assert_eq!(
            map.state(Subskill::RulesAndRankings)
                .unwrap()
                .last_level_change_day,
            Some(50)
        );
        // Offered once.
        map.apply_placement(None, 51);
        assert_eq!(map.level(Subskill::RulesAndRankings), 2);

        let mut skipped = SkillMap::default();
        skipped.apply_placement(None, 50);
        assert!(skipped.placement_done);
        assert!(Subskill::ALL.iter().all(|s| skipped.level(*s) == 0));
    }

    #[test]
    fn focus_is_lowest_unlocked_by_prerequisites() {
        let mut map = SkillMap::default();
        assert_eq!(map.recommended_focus(), Some(Subskill::RulesAndRankings));
        set_level(&mut map, Subskill::RulesAndRankings, 1, 0);
        set_level(&mut map, Subskill::Position, 0, 0);
        // Rules is below 2, so later subskills are not yet eligible.
        assert_eq!(map.recommended_focus(), Some(Subskill::RulesAndRankings));
        set_level(&mut map, Subskill::RulesAndRankings, 5, 0);
        set_level(&mut map, Subskill::StartingHands, 3, 0);
        set_level(&mut map, Subskill::Position, 2, 0);
        set_level(&mut map, Subskill::PotOddsAndEquity, 1, 0);
        assert_eq!(map.recommended_focus(), Some(Subskill::PotOddsAndEquity));
        set_level(&mut map, Subskill::PotOddsAndEquity, 3, 0);
        // Outs and draws (0) is now unlocked and lowest.
        assert_eq!(map.recommended_focus(), Some(Subskill::OutsAndDraws));
        for s in Subskill::ALL {
            set_level(&mut map, s, 3, 0);
        }
        set_level(&mut map, Subskill::RulesAndRankings, 5, 0);
        assert_eq!(map.recommended_focus(), Some(Subskill::StartingHands));
        for s in Subskill::ALL {
            set_level(&mut map, s, 5, 0);
        }
        assert_eq!(map.recommended_focus(), None);
        assert_eq!(map.overall_percent(), 100);
    }

    #[test]
    fn rendered_map_snapshot() {
        let mut map = SkillMap::default();
        set_level(&mut map, Subskill::RulesAndRankings, 5, 0);
        set_level(&mut map, Subskill::StartingHands, 3, 0);
        set_level(&mut map, Subskill::Position, 2, 0);
        set_level(&mut map, Subskill::PotOddsAndEquity, 1, 0);
        set_level(&mut map, Subskill::OutsAndDraws, 2, 0);
        set_level(&mut map, Subskill::BetSizing, 4, 0);
        assert_eq!(map.overall_percent(), 42);
        let text = map.render(Some("Last 200 decisions: 4.1 blunders per 100 (was 7.8)"));
        let expected = " Poker fundamentals                         overall: ████░░░░░░ 42%
 ------------------------------------------------------------------
 Rules and hand rankings      [██████████]  5/5
 Starting hands               [██████░░░░]  3/5
 Position                     [████░░░░░░]  2/5
 Pot odds and equity          [██░░░░░░░░]  1/5  <- current focus
 Outs and draws               [████░░░░░░]  2/5
 Value betting and bluffing   [░░░░░░░░░░]  0/5
 Bet sizing                   [████████░░]  4/5
 Reading the board and ranges [░░░░░░░░░░]  0/5
 ------------------------------------------------------------------
 Last 200 decisions: 4.1 blunders per 100 (was 7.8)
";
        assert_eq!(text, expected);
        assert!(text.lines().all(|l| l.chars().count() <= 80));
        let empty = SkillMap::default().render(None);
        assert!(empty
            .starts_with(" Poker fundamentals                          overall: ░░░░░░░░░░ 0%\n"));
        assert_eq!(empty.lines().count(), 11);
    }

    #[test]
    fn map_roundtrips_through_json_and_tolerates_missing_fields() {
        let mut map = SkillMap::default();
        map.apply_placement(None, 3);
        map.shown_answer(Subskill::OutsAndDraws, 4);
        drill(&mut map, "q1", true, 5);
        map.record(check(Subskill::BetSizing, "t", false, 5, CheckKind::Table));
        let text = serde_json::to_string_pretty(&map).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"outs_and_draws\""));
        let back: SkillMap = serde_json::from_str(&text).unwrap();
        assert_eq!(back, map);
        assert_eq!(
            serde_json::from_str::<SkillMap>("{}").unwrap(),
            SkillMap::default()
        );
        let partial: SkillMap =
            serde_json::from_str(r#"{"version":1,"skills":{"position":{"level":3}}}"#).unwrap();
        assert_eq!(partial.level(Subskill::Position), 3);
    }
}
