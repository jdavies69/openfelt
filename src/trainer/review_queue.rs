//! Learn review queue: a Leitner scheduler over the player's own graded mistakes.
//!
//! See `docs/openfelt/LEARNING_PLAN.md` section 6.4. Pure logic, no wall clock:
//! every function takes `today`, a day number counted from the Unix epoch in UTC
//! (see [`day_number`]). Persistence lives in `storage.rs` (`review_queue.json`).
//!
//! Model choices:
//! - Session floor. A "session" is modeled as one calendar day. An answer on day
//!   `d` always schedules the next due day at `d + gap` with every gap at least 1,
//!   and a new item first becomes due the day after it was played. So an item is
//!   never asked twice in the session it was answered or created in. `answer`
//!   also refuses an item that is not yet due.
//! - Drill grading reuses the stored per-action EVs and the stored observation's
//!   pot through [`GradedDecision::from_ev_loss`], so a drill never re-solves.
//!   Chart items carry no EVs: an exact match with the stored best action label
//!   is graded Best, anything else keeps the item's original grade.
//! - Staleness. An item whose range model or threshold version differs from the
//!   current one is marked stale and left out of `due` until `regrade` supplies a
//!   fresh grade. Nothing is reinterpreted silently.
use super::{
    facts::Observation,
    grade::{Grade, GradedDecision, Source},
};
use crate::game::actions::Action;
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, time::SystemTime};

/// Schema version of `review_queue.json`.
pub const REVIEW_QUEUE_VERSION: u32 = 1;
/// Days until the next review, indexed by box (box 1 is index 0).
pub const BOX_GAP_DAYS: [u32; 5] = [1, 3, 7, 14, 30];
/// Highest box. A correct answer here graduates the item out of the queue.
pub const MAX_BOX: u8 = 5;
/// At most this many items are answered per day so the queue never becomes a wall.
pub const DAILY_CAP: usize = 20;

const SECONDS_PER_DAY: u64 = 86_400;

/// Converts a wall-clock time to whole UTC days since the Unix epoch. Times
/// before the epoch map to day 0.
pub fn day_number(time: SystemTime) -> u32 {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    u32::try_from(seconds / SECONDS_PER_DAY).unwrap_or(u32::MAX)
}

/// Today's day number, for callers. The scheduling logic itself never reads the clock.
pub fn today() -> u32 {
    day_number(SystemTime::now())
}

/// Stable id of a decision: the hand and the table revision it was taken at.
pub fn item_id(hand_id: u64, revision: u64) -> String {
    format!("{hand_id}:{revision}")
}

fn gap_for_box(box_number: u8) -> u32 {
    let index = usize::from(box_number.clamp(1, MAX_BOX) - 1);
    BOX_GAP_DAYS[index]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewItem {
    /// `hand_id:revision`, see [`item_id`].
    pub id: String,
    /// Frozen pre-decision view. Never holds opponents' cards or the deck.
    pub observation: Observation,
    /// The accepted action the player took at the table.
    pub taken: Action,
    /// The table grade with its per-action EVs and versions.
    pub graded: GradedDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concept: Option<String>,
    /// Best action label used to grade chart items (no EVs). Taken from
    /// `graded.better_action` on insert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_action: Option<String>,
    /// Leitner box, 1 to 5.
    pub box_number: u8,
    pub due_day: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_day: Option<u32>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub correct: u32,
    pub created_day: u32,
    /// Set when the item's grade was computed under an older model or threshold.
    #[serde(default)]
    pub stale: bool,
}

/// Answers counted against the daily cap for one day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DayCount {
    pub day: u32,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewQueue {
    pub version: u32,
    pub items: Vec<ReviewItem>,
    /// Items that left the queue after a correct answer in the top box.
    pub graduated: u64,
    pub answered: DayCount,
}

impl Default for ReviewQueue {
    fn default() -> Self {
        Self {
            version: REVIEW_QUEUE_VERSION,
            items: Vec::new(),
            graduated: 0,
            answered: DayCount::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertOutcome {
    Added(String),
    /// Already queued under this id; the existing schedule is kept unchanged.
    Duplicate(String),
    /// Best or Correct decisions do not enter the queue.
    NotEligible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Due { box_number: u8, due_day: u32 },
    Graduated,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnswerResult {
    /// Grade of the drill attempt, computed from the stored evidence.
    pub graded: GradedDecision,
    /// Best or Correct.
    pub correct: bool,
    pub schedule: Schedule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewError {
    UnknownItem,
    /// The item needs `regrade` before it can be drilled.
    Stale,
    NotDue {
        due_day: u32,
    },
    /// The chosen label is not one of the stored actions.
    UnknownAction(String),
    /// The stored evidence cannot grade an attempt (no EVs, no best label, empty pot).
    Ungradable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegradeOutcome {
    Kept,
    /// The fresh grade no longer needs review, so the item left the queue.
    Removed,
}

impl ReviewQueue {
    pub fn get(&self, id: &str) -> Option<&ReviewItem> {
        self.items.iter().find(|item| item.id == id)
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    /// Adds a graded table decision. Only Inaccuracy or worse enters. A new item
    /// starts in box 1 and is first due the next day.
    pub fn insert(
        &mut self,
        observation: Observation,
        taken: Action,
        graded: GradedDecision,
        concept: Option<String>,
        today: u32,
    ) -> InsertOutcome {
        if !graded.grade.needs_review() {
            return InsertOutcome::NotEligible;
        }
        let id = item_id(observation.hand_id, observation.revision);
        if self.get(&id).is_some() {
            return InsertOutcome::Duplicate(id);
        }
        let best_action = graded.better_action.clone();
        self.items.push(ReviewItem {
            id: id.clone(),
            observation,
            taken,
            graded,
            concept,
            best_action,
            box_number: 1,
            due_day: today.saturating_add(gap_for_box(1)),
            last_seen_day: None,
            attempts: 0,
            correct: 0,
            created_day: today,
            stale: false,
        });
        InsertOutcome::Added(id)
    }

    /// Answers still allowed today under [`DAILY_CAP`].
    pub fn remaining_today(&self, today: u32) -> usize {
        let used = if self.answered.day == today {
            self.answered.count as usize
        } else {
            0
        };
        DAILY_CAP.saturating_sub(used)
    }

    /// Every non-stale item due on or before `today`, uncapped. Use for counts
    /// such as "7 spots due".
    pub fn due_count(&self, today: u32) -> usize {
        self.items
            .iter()
            .filter(|item| !item.stale && item.due_day <= today)
            .count()
    }

    /// Items to drill now: Blunder, then Wrong, then Inaccuracy; within a tier
    /// the oldest due day first. Returns at most `limit` items and never more
    /// than the answers left under the daily cap. Stale items are excluded.
    pub fn due(&self, today: u32, limit: usize) -> Vec<&ReviewItem> {
        let mut due: Vec<&ReviewItem> = self
            .items
            .iter()
            .filter(|item| !item.stale && item.due_day <= today)
            .collect();
        due.sort_by_key(|item| {
            (
                Reverse(item.graded.grade),
                item.due_day,
                item.created_day,
                item.id.clone(),
            )
        });
        due.truncate(limit.min(self.remaining_today(today)));
        due
    }

    /// Grades a drill attempt against the stored evidence and reschedules the
    /// item: correct moves it up one box (graduating out of box 5), a miss
    /// sends it back to box 1. `chosen` is an action label as stored in
    /// `per_action_ev`, or the chart's best action label for chart items.
    pub fn answer(
        &mut self,
        id: &str,
        chosen: &str,
        today: u32,
    ) -> Result<AnswerResult, ReviewError> {
        let index = self.index(id).ok_or(ReviewError::UnknownItem)?;
        let item = &self.items[index];
        if item.stale {
            return Err(ReviewError::Stale);
        }
        if item.due_day > today {
            return Err(ReviewError::NotDue {
                due_day: item.due_day,
            });
        }
        let graded = grade_attempt(item, chosen)?;
        let correct = !graded.grade.needs_review();

        if self.answered.day == today {
            self.answered.count = self.answered.count.saturating_add(1);
        } else {
            self.answered = DayCount {
                day: today,
                count: 1,
            };
        }
        let item = &mut self.items[index];
        item.attempts = item.attempts.saturating_add(1);
        item.last_seen_day = Some(today);
        let schedule = if correct {
            item.correct = item.correct.saturating_add(1);
            if item.box_number >= MAX_BOX {
                self.items.remove(index);
                self.graduated = self.graduated.saturating_add(1);
                Schedule::Graduated
            } else {
                item.box_number += 1;
                item.due_day = today.saturating_add(gap_for_box(item.box_number));
                Schedule::Due {
                    box_number: item.box_number,
                    due_day: item.due_day,
                }
            }
        } else {
            item.box_number = 1;
            item.due_day = today.saturating_add(gap_for_box(1));
            Schedule::Due {
                box_number: 1,
                due_day: item.due_day,
            }
        };
        Ok(AnswerResult {
            graded,
            correct,
            schedule,
        })
    }

    /// Marks items graded under a different range model or threshold version as
    /// stale. Items without a range model version are compared on threshold
    /// only. Returns how many items are stale afterwards.
    pub fn mark_stale(&mut self, range_model_version: &str, threshold_version: &str) -> usize {
        for item in &mut self.items {
            let range_changed = item
                .graded
                .range_model_version
                .as_deref()
                .is_some_and(|v| v != range_model_version);
            if range_changed || item.graded.threshold_version != threshold_version {
                item.stale = true;
            }
        }
        self.items.iter().filter(|item| item.stale).count()
    }

    /// Replaces an item's grade with a fresh one and clears `stale`. The box and
    /// due day are kept. If the fresh grade no longer needs review the item
    /// leaves the queue (not counted as graduated).
    pub fn regrade(
        &mut self,
        id: &str,
        graded: GradedDecision,
    ) -> Result<RegradeOutcome, ReviewError> {
        let index = self.index(id).ok_or(ReviewError::UnknownItem)?;
        if !graded.grade.needs_review() {
            self.items.remove(index);
            return Ok(RegradeOutcome::Removed);
        }
        let item = &mut self.items[index];
        if graded.better_action.is_some() {
            item.best_action = graded.better_action.clone();
        }
        item.graded = graded;
        item.stale = false;
        Ok(RegradeOutcome::Kept)
    }
}

fn grade_attempt(item: &ReviewItem, chosen: &str) -> Result<GradedDecision, ReviewError> {
    let stored = &item.graded;
    if !stored.per_action_ev.is_empty() {
        let chosen_ev = stored
            .per_action_ev
            .iter()
            .find(|a| a.action == chosen)
            .ok_or_else(|| ReviewError::UnknownAction(chosen.to_string()))?
            .ev_chips;
        let best = stored
            .per_action_ev
            .iter()
            .max_by(|a, b| a.ev_chips.total_cmp(&b.ev_chips))
            .expect("non-empty");
        let mut graded = GradedDecision::from_ev_loss(
            stored.source,
            best.ev_chips - chosen_ev,
            item.observation.pot,
        )
        .ok_or(ReviewError::Ungradable)?;
        graded.per_action_ev = stored.per_action_ev.clone();
        graded.better_action = (best.action != chosen).then(|| best.action.clone());
        graded.range_model_version = stored.range_model_version.clone();
        return Ok(graded);
    }
    if stored.source != Source::Chart {
        return Err(ReviewError::Ungradable);
    }
    let best = item.best_action.as_deref().ok_or(ReviewError::Ungradable)?;
    if best == chosen {
        Ok(GradedDecision::from_chart(Grade::Best))
    } else {
        let mut graded = GradedDecision::from_chart(stored.grade);
        graded.better_action = Some(best.to_string());
        Ok(graded)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::game::{
        deck::{Card, Rank, Suit},
        multiway::{MultiwayLegalActions, MultiwayPhase},
        seat::SeatId,
        table::HandParticipation,
    };
    use crate::trainer::{
        facts::PublicSeat,
        grade::{ActionEv, THRESHOLD_VERSION},
    };
    use std::time::Duration;

    const RANGE_V1: &str = "public-action-heuristic-v1";

    fn seat(index: u8) -> SeatId {
        SeatId::new(index).unwrap()
    }

    pub(crate) fn observation(hand_id: u64, revision: u64) -> Observation {
        let live = |s: u8| PublicSeat {
            seat: seat(s),
            stack: 100,
            street_contribution: 0,
            hand_contribution: 20,
            participation: HandParticipation::Live,
        };
        Observation {
            hand_id,
            revision,
            actor: seat(0),
            button: seat(1),
            small_blind: seat(1),
            big_blind: seat(0),
            big_blind_chips: 2,
            phase: MultiwayPhase::River,
            hole_cards: vec![
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::King, Suit::Hearts),
            ],
            board: vec![
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Jack, Suit::Spades),
            ],
            seats: vec![live(0), live(1)],
            pot: 40,
            wager: 0,
            legal: MultiwayLegalActions {
                can_fold: false,
                can_check: true,
                call_amount: None,
                min_bet_to: Some(2),
                min_raise_to: None,
                all_in_to: 100,
                raise_reopened: true,
            },
            history: vec![],
            public_history: vec![],
        }
    }

    /// Solver grade where "check" is best (EV 10), "bet 20" loses `loss` chips.
    fn solver_grade(loss: f64) -> GradedDecision {
        let mut g = GradedDecision::from_ev_loss(Source::Solver, loss, 40).unwrap();
        g.per_action_ev = vec![
            ActionEv {
                action: "check".into(),
                ev_chips: 10.0,
            },
            ActionEv {
                action: "bet 20".into(),
                ev_chips: 10.0 - loss,
            },
            ActionEv {
                action: "bet 30".into(),
                ev_chips: 9.6,
            },
        ];
        g.better_action = Some("check".into());
        g.range_model_version = Some(RANGE_V1.into());
        g
    }

    // Pot 40: Inaccuracy needs 0.8..2.4 chips, Wrong 2.4..6, Blunder 6+.
    const INACCURACY: f64 = 1.0;
    const WRONG: f64 = 3.0;
    const BLUNDER: f64 = 12.0;

    fn add(q: &mut ReviewQueue, hand: u64, loss: f64, today: u32) -> String {
        match q.insert(
            observation(hand, 1),
            Action::Bet(20),
            solver_grade(loss),
            Some("value_bet".into()),
            today,
        ) {
            InsertOutcome::Added(id) => id,
            other => panic!("not added: {other:?}"),
        }
    }

    #[test]
    fn day_number_boundaries() {
        let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(day_number(at(0)), 0);
        assert_eq!(day_number(at(86_399)), 0);
        assert_eq!(day_number(at(86_400)), 1);
        assert_eq!(day_number(at(20_000 * 86_400 - 1)), 19_999);
        assert_eq!(day_number(at(20_000 * 86_400)), 20_000);
        assert_eq!(
            day_number(SystemTime::UNIX_EPOCH - Duration::from_secs(5)),
            0
        );
        assert!(today() > 19_000);
    }

    #[test]
    fn only_inaccuracy_or_worse_enters_and_reinsert_is_deduped() {
        let mut q = ReviewQueue::default();
        for loss in [0.0, 0.5] {
            let outcome = q.insert(
                observation(9, 2),
                Action::Check,
                solver_grade(loss),
                None,
                100,
            );
            assert_eq!(outcome, InsertOutcome::NotEligible);
        }
        let id = add(&mut q, 1, INACCURACY, 100);
        assert_eq!(id, "1:1");
        q.answer(&id, "check", 101).unwrap();
        let before = q.get(&id).cloned().unwrap();
        let again = q.insert(
            observation(1, 1),
            Action::Bet(20),
            solver_grade(BLUNDER),
            None,
            102,
        );
        assert_eq!(again, InsertOutcome::Duplicate("1:1".into()));
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.get(&id), Some(&before));
        // Another decision in the same hand is a distinct item.
        assert!(matches!(
            q.insert(
                observation(1, 2),
                Action::Bet(20),
                solver_grade(WRONG),
                None,
                102
            ),
            InsertOutcome::Added(_)
        ));
    }

    #[test]
    fn due_orders_by_severity_then_oldest_due() {
        let mut q = ReviewQueue::default();
        let inacc = add(&mut q, 1, INACCURACY, 10);
        let wrong_new = add(&mut q, 2, WRONG, 12);
        let blunder = add(&mut q, 3, BLUNDER, 14);
        let wrong_old = add(&mut q, 4, WRONG, 11);
        assert!(q.due(10, 20).is_empty(), "new items wait for the next day");
        let ids: Vec<&str> = q.due(20, 20).iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, [&blunder, &wrong_old, &wrong_new, &inacc]);
        assert_eq!(q.due_count(20), 4);
        assert_eq!(q.due(20, 2).len(), 2);
    }

    #[test]
    fn correct_moves_up_boxes_miss_resets_and_box_five_graduates() {
        let mut q = ReviewQueue::default();
        let id = add(&mut q, 1, BLUNDER, 0);
        let mut day = 1;
        for (expected_box, gap) in [(2u8, 3u32), (3, 7), (4, 14), (5, 30)] {
            let r = q.answer(&id, "check", day).unwrap();
            assert!(r.correct);
            assert_eq!(r.graded.grade, Grade::Best);
            assert_eq!(
                r.schedule,
                Schedule::Due {
                    box_number: expected_box,
                    due_day: day + gap
                }
            );
            day += gap;
        }
        // A miss in box 5 goes back to box 1, due the next day.
        let miss = q.answer(&id, "bet 20", day).unwrap();
        assert!(!miss.correct);
        assert_eq!(miss.graded.grade, Grade::Blunder);
        assert_eq!(miss.graded.better_action.as_deref(), Some("check"));
        assert_eq!(
            miss.schedule,
            Schedule::Due {
                box_number: 1,
                due_day: day + 1
            }
        );
        let item = q.get(&id).unwrap();
        assert_eq!((item.attempts, item.correct), (5, 4));
        assert_eq!(item.last_seen_day, Some(day));
        // Climb back to box 5 and graduate.
        day += 1;
        for gap in [3, 7, 14, 30] {
            q.answer(&id, "check", day).unwrap();
            day += gap;
        }
        let done = q.answer(&id, "check", day).unwrap();
        assert_eq!(done.schedule, Schedule::Graduated);
        assert!(q.get(&id).is_none());
        assert_eq!(q.graduated, 1);
    }

    #[test]
    fn near_best_answer_counts_as_correct() {
        let mut q = ReviewQueue::default();
        let id = add(&mut q, 1, WRONG, 0);
        // "bet 30" loses 0.4 of a 40 pot = 1%: Correct, not Best.
        let r = q.answer(&id, "bet 30", 1).unwrap();
        assert_eq!(r.graded.grade, Grade::Correct);
        assert!(r.correct);
        assert_eq!(
            q.answer(&id, "raise 99", 4),
            Err(ReviewError::UnknownAction("raise 99".into()))
        );
    }

    #[test]
    fn answered_item_is_never_due_again_the_same_day() {
        let mut q = ReviewQueue::default();
        let id = add(&mut q, 1, WRONG, 0);
        assert_eq!(
            q.answer(&id, "check", 0),
            Err(ReviewError::NotDue { due_day: 1 })
        );
        q.answer(&id, "bet 20", 5).unwrap();
        assert!(q.due(5, 20).is_empty());
        assert_eq!(
            q.answer(&id, "check", 5),
            Err(ReviewError::NotDue { due_day: 6 })
        );
        assert_eq!(q.due(6, 20).len(), 1);
    }

    #[test]
    fn daily_cap_limits_answers_per_day() {
        let mut q = ReviewQueue::default();
        for hand in 0..30 {
            add(&mut q, hand, WRONG, 0);
        }
        assert_eq!(q.due_count(1), 30);
        let due: Vec<String> = q.due(1, 100).iter().map(|i| i.id.clone()).collect();
        assert_eq!(due.len(), DAILY_CAP);
        for id in due.iter().take(5) {
            q.answer(id, "bet 20", 1).unwrap();
        }
        assert_eq!(q.remaining_today(1), DAILY_CAP - 5);
        assert_eq!(q.due(1, 100).len(), DAILY_CAP - 5);
        // The cap resets on a new day.
        assert_eq!(q.due(2, 100).len(), DAILY_CAP);
    }

    #[test]
    fn stale_items_are_excluded_until_regraded() {
        let mut q = ReviewQueue::default();
        let a = add(&mut q, 1, WRONG, 0);
        let b = add(&mut q, 2, BLUNDER, 0);
        let mut chart = GradedDecision::from_chart(Grade::Wrong);
        chart.better_action = Some("fold".into());
        q.insert(observation(3, 1), Action::Call(2), chart, None, 0);
        assert_eq!(q.mark_stale(RANGE_V1, THRESHOLD_VERSION), 0);
        // Range model changed: solver items go stale, the chart item has no range model.
        assert_eq!(
            q.mark_stale("public-action-heuristic-v2", THRESHOLD_VERSION),
            2
        );
        let ids: Vec<&str> = q.due(1, 20).iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["3:1"]);
        assert_eq!(q.answer(&a, "check", 1), Err(ReviewError::Stale));
        // A threshold change makes everything stale.
        assert_eq!(
            q.mark_stale("public-action-heuristic-v2", "pot-share-v2"),
            3
        );

        let mut fresh = solver_grade(WRONG);
        fresh.range_model_version = Some("public-action-heuristic-v2".into());
        assert_eq!(q.regrade(&a, fresh), Ok(RegradeOutcome::Kept));
        assert!(!q.get(&a).unwrap().stale);
        assert_eq!(q.due(1, 20).len(), 1);
        // A fresh grade that no longer needs review removes the item.
        assert_eq!(
            q.regrade(&b, solver_grade(0.0)),
            Ok(RegradeOutcome::Removed)
        );
        assert!(q.get(&b).is_none());
        assert_eq!(q.graduated, 0);
        assert_eq!(
            q.regrade("nope", solver_grade(WRONG)),
            Err(ReviewError::UnknownItem)
        );
    }

    #[test]
    fn chart_items_grade_by_exact_best_action() {
        let mut q = ReviewQueue::default();
        let mut chart = GradedDecision::from_chart(Grade::Wrong);
        chart.better_action = Some("fold".into());
        let InsertOutcome::Added(id) = q.insert(observation(7, 3), Action::Call(2), chart, None, 0)
        else {
            panic!("chart item not added");
        };
        let miss = q.answer(&id, "call", 1).unwrap();
        assert!(!miss.correct);
        assert_eq!(miss.graded.grade, Grade::Wrong);
        assert_eq!(miss.graded.source, Source::Chart);
        let hit = q.answer(&id, "fold", 2).unwrap();
        assert!(hit.correct);
        assert_eq!(hit.graded.grade, Grade::Best);

        let mut unlabeled = GradedDecision::from_chart(Grade::Blunder);
        unlabeled.better_action = None;
        q.insert(observation(8, 1), Action::Call(2), unlabeled, None, 0);
        assert_eq!(q.answer("8:1", "fold", 1), Err(ReviewError::Ungradable));
    }

    #[test]
    fn queue_roundtrips_through_json_and_old_files_default() {
        let mut q = ReviewQueue::default();
        let id = add(&mut q, 1, BLUNDER, 0);
        add(&mut q, 2, INACCURACY, 0);
        q.answer(&id, "check", 1).unwrap();
        q.mark_stale("other", THRESHOLD_VERSION);
        let text = serde_json::to_string_pretty(&q).unwrap();
        let back: ReviewQueue = serde_json::from_str(&text).unwrap();
        assert_eq!(back, q);
        assert!(text.contains("\"version\": 1"));
        let empty: ReviewQueue = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, ReviewQueue::default());
        // Unknown top-level fields from a newer writer are tolerated.
        let newer: ReviewQueue =
            serde_json::from_str(r#"{"version":1,"future_field":true}"#).unwrap();
        assert!(newer.items.is_empty());
    }
}
