//! Table-side grading state: background grade jobs, the grade attached to each
//! recent decision, and the feeds into the decision record, the Learn review
//! queue and the skill map.
//!
//! Grading never blocks the render thread. Chart grades are computed at once;
//! equity and estimate grades run on a worker thread; solver grades arrive
//! from the existing solver job. Each result is matched to its decision by
//! hand id and revision, so a late result can never land on another hand.
//! Saving failures never stop play; they surface as a status line.

use super::{
    facts::{Decision, Feedback},
    grade::{is_solver, GradeOutcome, GradedDecision},
    grader::{self, EquitySummary, TableGrade},
    review_queue::{self, ReviewQueue},
    skills::{subskill_for_decision, Check, CheckKind, SkillMap},
    storage::Store,
    Session,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc,
    },
    thread,
};

/// Most decisions whose grade state is kept in memory.
const MAX_RECORDS: usize = 64;
/// Most grade workers running at once; later decisions keep their quick grade.
const MAX_JOBS: usize = 16;

struct Job {
    hand_id: u64,
    revision: u64,
    cancel: Arc<AtomicBool>,
    result: Receiver<Option<TableGrade>>,
}

impl Job {
    fn start(decision: Decision) -> Self {
        let hand_id = decision.observation.hand_id;
        let revision = decision.observation.revision;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, result) = mpsc::channel();
        thread::spawn(move || {
            let graded =
                (!worker_cancel.load(Ordering::Relaxed)).then(|| grader::grade_table(&decision));
            let _ = sender.send(graded);
        });
        Self {
            hand_id,
            revision,
            cancel,
            result,
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Grade state of one accepted decision.
#[derive(Debug, Clone)]
pub struct GradeRecord {
    pub decision: Decision,
    pub concept: String,
    pub outcome: Option<GradeOutcome>,
    pub equity: Option<EquitySummary>,
    /// The equity worker has finished (or never started).
    pub equity_done: bool,
    /// A solver grade may still arrive, so the skill check waits for it.
    pub awaiting_solver: bool,
    pub skill_recorded: bool,
}

/// What a poll or result changed, for the caller's redraw and status line.
#[derive(Debug, Default)]
pub struct Update {
    pub redraw: bool,
    pub status: Option<String>,
}

#[derive(Default)]
pub struct Grading {
    jobs: Vec<Job>,
    records: Vec<GradeRecord>,
}

impl Grading {
    /// Starts grading a just-accepted decision. Attaches an immediate chart
    /// grade (or an immediate "not graded") to `feedback` so the first saved
    /// record already carries it, and starts the equity worker.
    pub fn begin(&mut self, decision: &Decision, feedback: &mut Feedback) {
        let quick = grader::quick_grade(decision);
        feedback.graded = quick.clone();
        let start_job = self.jobs.len() < MAX_JOBS;
        self.records.push(GradeRecord {
            decision: decision.clone(),
            concept: feedback.concept.clone(),
            outcome: None,
            equity: None,
            equity_done: !start_job,
            awaiting_solver: false,
            skill_recorded: false,
        });
        if self.records.len() > MAX_RECORDS {
            self.records.remove(0);
        }
        if start_job {
            self.jobs.push(Job::start(decision.clone()));
        }
    }

    /// Applies the immediate grade, after the decision record was saved.
    pub fn apply_quick(
        &mut self,
        decision: &Decision,
        session: &mut Session,
        store: &Store,
    ) -> Option<String> {
        let outcome = grader::quick_grade(decision)?;
        let o = &decision.observation;
        self.apply(o.hand_id, o.revision, Some(outcome), None, session, store)
    }

    /// Records whether a solver job was started for this decision. When none
    /// was, the skill check can be recorded as soon as the grade is known.
    pub fn set_awaiting_solver(
        &mut self,
        hand_id: u64,
        revision: u64,
        awaiting: bool,
        store: &Store,
    ) -> Option<String> {
        let index = self.index(hand_id, revision)?;
        self.records[index].awaiting_solver = awaiting;
        self.record_skill(index, store)
    }

    /// Collects finished grade workers.
    pub fn poll(&mut self, session: &mut Session, store: &Store) -> Update {
        let mut update = Update::default();
        let mut index = 0;
        while index < self.jobs.len() {
            let received = match self.jobs[index].result.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
            };
            let Some(result) = received else {
                index += 1;
                continue;
            };
            let job = self.jobs.remove(index);
            update.redraw = true;
            if let Some(record) = self.index(job.hand_id, job.revision) {
                self.records[record].equity_done = true;
            }
            // Stale-hand rejection: the result must name the job's decision.
            let Some(table) =
                result.filter(|t| t.hand_id == job.hand_id && t.revision == job.revision)
            else {
                continue;
            };
            let status = self.apply(
                table.hand_id,
                table.revision,
                Some(table.outcome),
                table.equity,
                session,
                store,
            );
            if status.is_some() {
                update.status = status;
            }
        }
        update
    }

    /// A solver job finished: attach its grade, or release the waiting skill
    /// check when it failed.
    pub fn solver_result(
        &mut self,
        hand_id: u64,
        revision: u64,
        graded: Option<GradedDecision>,
        session: &mut Session,
        store: &Store,
    ) -> Option<String> {
        let index = self.index(hand_id, revision)?;
        self.records[index].awaiting_solver = false;
        match graded {
            Some(graded) => self.apply(
                hand_id,
                revision,
                Some(GradeOutcome::Graded(graded)),
                None,
                session,
                store,
            ),
            None => self.record_skill(index, store),
        }
    }

    /// The grade headline for a decision, once a grade is known.
    pub fn headline(&self, hand_id: u64, revision: u64) -> Option<String> {
        let record = self.record(hand_id, revision)?;
        let outcome = record.outcome.as_ref()?;
        Some(grader::headline(
            outcome,
            record.decision.observation.big_blind_chips,
        ))
    }

    pub fn record(&self, hand_id: u64, revision: u64) -> Option<&GradeRecord> {
        self.index(hand_id, revision)
            .map(|index| &self.records[index])
    }

    /// The table panel for a decision: grade headline, equity, what beats you.
    pub fn panel_lines(&self, decision: &Decision) -> Vec<String> {
        let o = &decision.observation;
        let Some(record) = self.record(o.hand_id, o.revision) else {
            return Vec::new();
        };
        let mut lines = grader::panel_lines(
            record.outcome.as_ref(),
            record.equity.as_ref(),
            o.big_blind_chips,
        );
        if record.equity.is_none() && !record.equity_done {
            lines.push("Equity: calculating...".into());
        }
        lines
    }

    fn index(&self, hand_id: u64, revision: u64) -> Option<usize> {
        self.records.iter().position(|record| {
            record.decision.observation.hand_id == hand_id
                && record.decision.observation.revision == revision
        })
    }

    /// Attaches a grade and equity to one decision and feeds the record, the
    /// review queue and the skill map. Returns a status line when something
    /// worth saying happened (a save failure or, in Play pace, the grade).
    fn apply(
        &mut self,
        hand_id: u64,
        revision: u64,
        outcome: Option<GradeOutcome>,
        equity: Option<EquitySummary>,
        session: &mut Session,
        store: &Store,
    ) -> Option<String> {
        let index = self.index(hand_id, revision)?;
        let mut status = None;
        if equity.is_some() {
            self.records[index].equity = equity;
        }
        if let Some(outcome) = outcome {
            let record = &self.records[index];
            let downgrade = is_solver(record.outcome.as_ref()) && !is_solver(Some(&outcome));
            if !downgrade && record.outcome.as_ref() != Some(&outcome) {
                self.records[index].outcome = Some(outcome.clone());
                session.record_grade(hand_id, revision, &outcome);
                let line = serde_json::json!({
                    "hand_id": hand_id,
                    "revision": revision,
                    "graded": outcome,
                });
                if let Err(error) = store.append("grades.jsonl", &line) {
                    status = Some(format!("Grade not saved: {error}"));
                }
                if let Some(error) = self.feed_review_queue(index, store) {
                    status = Some(error);
                }
                let paused = session.coaching.as_ref().is_some_and(|d| {
                    d.observation.hand_id == hand_id && d.observation.revision == revision
                });
                if status.is_none() && !paused {
                    status = Some(format!(
                        "Last decision: {}",
                        grader::headline(
                            &outcome,
                            self.records[index].decision.observation.big_blind_chips
                        )
                    ));
                }
            }
        }
        if let Some(error) = self.record_skill(index, store) {
            status = Some(error);
        }
        status
    }

    /// Inaccuracy or worse enters the review queue; a changed grade re-grades
    /// an item already there (and removes it if the decision was fine).
    fn feed_review_queue(&self, index: usize, store: &Store) -> Option<String> {
        let record = &self.records[index];
        let Some(GradeOutcome::Graded(graded)) = &record.outcome else {
            return None;
        };
        let o = &record.decision.observation;
        let id = review_queue::item_id(o.hand_id, o.revision);
        let mut queue: ReviewQueue = match store.review_queue() {
            Ok(queue) => queue,
            Err(error) => return Some(format!("Review queue not updated: {error}")),
        };
        let changed = if queue.get(&id).is_some() {
            queue.regrade(&id, graded.clone()).is_ok()
        } else {
            matches!(
                queue.insert(
                    o.clone(),
                    record.decision.accepted_action,
                    graded.clone(),
                    Some(record.concept.clone()),
                    review_queue::today(),
                ),
                review_queue::InsertOutcome::Added(_)
            )
        };
        if changed {
            if let Err(error) = store.save_review_queue(&queue) {
                return Some(format!("Review queue not saved: {error}"));
            }
        }
        None
    }

    /// One table check per decision, once its final grade is known.
    fn record_skill(&mut self, index: usize, store: &Store) -> Option<String> {
        let record = &self.records[index];
        if record.skill_recorded || record.awaiting_solver {
            return None;
        }
        let graded = match &record.outcome {
            Some(GradeOutcome::Graded(graded)) => graded.clone(),
            Some(GradeOutcome::NotGraded { .. }) if record.equity_done => {
                self.records[index].skill_recorded = true;
                return None;
            }
            _ => return None,
        };
        if !record.equity_done && graded.source != super::grade::Source::Chart {
            return None;
        }
        // A chart grade is final at once; an estimate is final when its
        // worker reports; a solver grade is final when it arrives.
        let o = &record.decision.observation;
        let check = Check {
            subskill: subskill_for_decision(o, graded.source),
            id: review_queue::item_id(o.hand_id, o.revision),
            correct: !graded.grade.needs_review(),
            day: review_queue::today(),
            kind: CheckKind::Table,
        };
        self.records[index].skill_recorded = true;
        let mut map: SkillMap = match store.skills() {
            Ok(map) => map,
            Err(error) => return Some(format!("Skill map not updated: {error}")),
        };
        map.record(check);
        store
            .save_skills(&map)
            .err()
            .map(|error| format!("Skill map not saved: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::multiway::MultiwayPhase;
    use crate::trainer::{
        grade::{Grade, Source},
        hero,
        skills::Subskill,
        storage::Settings,
    };
    use std::time::{Duration, Instant};

    fn temp_store() -> Store {
        Store {
            root: std::env::temp_dir()
                .join(format!("openfelt-table-grades-{}", rand::random::<u64>())),
        }
    }

    /// Plays seeded hands, folding every preflop decision, until the hero
    /// folds a hand the chart raises.
    fn chart_blunder_session() -> (Session, Decision) {
        for seed in 0..400 {
            let mut session =
                Session::new_seeded_for_evaluation(Settings::default(), seed).unwrap();
            for _ in 0..60 {
                if session.finished() {
                    break;
                }
                if session.view().to_act != Some(hero()) {
                    session.step_bot().unwrap();
                    continue;
                }
                let observation = session.observation(hero()).unwrap();
                let decision = Decision {
                    version: 1,
                    facts: crate::trainer::facts::Facts::calculate(&observation),
                    observation,
                    accepted_action: crate::game::actions::Action::Fold,
                };
                let bad = matches!(
                    grader::quick_grade(&decision),
                    Some(GradeOutcome::Graded(g)) if g.grade.needs_review()
                );
                if bad && decision.observation.phase == MultiwayPhase::Preflop {
                    let accepted = session
                        .submit(crate::game::actions::Action::Fold)
                        .unwrap()
                        .clone();
                    return (session, accepted);
                }
                break;
            }
        }
        panic!("no seeded chart blunder found");
    }

    #[test]
    fn chart_grade_feeds_record_queue_and_skill_map() {
        let store = temp_store();
        let (mut session, decision) = chart_blunder_session();
        let mut grading = Grading::default();
        let mut feedback = crate::trainer::facts::local_feedback(&decision);
        grading.begin(&decision, &mut feedback);
        assert!(
            matches!(&feedback.graded, Some(GradeOutcome::Graded(g)) if g.source == Source::Chart)
        );
        store.decision(&decision, &feedback).unwrap();
        grading.apply_quick(&decision, &mut session, &store);
        assert!(grading
            .set_awaiting_solver(
                decision.observation.hand_id,
                decision.observation.revision,
                false,
                &store
            )
            .is_none());
        // Chart grades are final at once: queue and skill map already have it.
        let id = review_queue::item_id(decision.observation.hand_id, decision.observation.revision);
        let queue = store.review_queue().unwrap();
        let item = queue.get(&id).expect("queued");
        assert_eq!(item.graded.source, Source::Chart);
        assert!(item.graded.grade.needs_review());
        let skills = store.skills().unwrap();
        let state = skills.state(Subskill::StartingHands).expect("table check");
        assert_eq!(state.table_misses.iter().collect::<Vec<_>>(), [&true]);
        // The worker adds equity without recording a second check.
        let deadline = Instant::now() + Duration::from_secs(60);
        while grading
            .record(decision.observation.hand_id, decision.observation.revision)
            .is_some_and(|r| !r.equity_done)
        {
            grading.poll(&mut session, &store);
            assert!(Instant::now() < deadline, "grade worker timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        let record = grading
            .record(decision.observation.hand_id, decision.observation.revision)
            .unwrap();
        assert!(record.equity.is_some());
        let lines = grading.panel_lines(&decision);
        assert!(lines[0].contains("Chart · OpenFelt baseline"), "{lines:?}");
        assert!(lines[1].starts_with("Estimate: you win"), "{lines:?}");
        assert_eq!(
            store
                .skills()
                .unwrap()
                .state(Subskill::StartingHands)
                .unwrap()
                .table_misses
                .len(),
            1
        );
        // The replay record carries the grade.
        let saved = session
            .replay_decisions
            .iter()
            .chain(session.replay_ready.iter().flat_map(|hand| &hand.decisions))
            .find(|r| r.decision == decision)
            .map(|r| r.feedback.graded.clone());
        assert!(matches!(saved, Some(Some(GradeOutcome::Graded(_)))));
        let _ = std::fs::remove_dir_all(&store.root);
    }

    #[test]
    fn solver_grade_replaces_an_estimate_and_waits_for_the_skill_check() {
        let store = temp_store();
        let (mut session, decision) = chart_blunder_session();
        let mut grading = Grading::default();
        let mut feedback = crate::trainer::facts::local_feedback(&decision);
        grading.begin(&decision, &mut feedback);
        grading.jobs.clear();
        let (hand, revision) = (decision.observation.hand_id, decision.observation.revision);
        grading.set_awaiting_solver(hand, revision, true, &store);
        let records = &mut grading.records;
        records[0].equity_done = true;
        // Pretend the fast path produced an estimate first.
        let estimate = GradedDecision::from_ev_loss(Source::Estimate, 30.0, 100).unwrap();
        grading.apply(
            hand,
            revision,
            Some(GradeOutcome::Graded(estimate.clone())),
            None,
            &mut session,
            &store,
        );
        let id = review_queue::item_id(hand, revision);
        assert_eq!(
            store.review_queue().unwrap().get(&id).unwrap().graded.grade,
            Grade::Blunder
        );
        assert!(store
            .skills()
            .unwrap()
            .state(Subskill::PotOddsAndEquity)
            .is_none());
        // The solver says the decision was fine: the queue item leaves and the
        // one skill check is recorded as correct.
        let solver = GradedDecision::from_ev_loss(Source::Solver, 0.0, 100).unwrap();
        grading.solver_result(hand, revision, Some(solver.clone()), &mut session, &store);
        assert!(store.review_queue().unwrap().get(&id).is_none());
        let skills = store.skills().unwrap();
        let checks = skills
            .skills
            .values()
            .map(|s| s.table_misses.len())
            .sum::<usize>();
        assert_eq!(checks, 1);
        // A late estimate never replaces the solver grade.
        grading.apply(
            hand,
            revision,
            Some(GradeOutcome::Graded(estimate)),
            None,
            &mut session,
            &store,
        );
        assert_eq!(
            grading.record(hand, revision).unwrap().outcome,
            Some(GradeOutcome::Graded(solver))
        );
        let _ = std::fs::remove_dir_all(&store.root);
    }

    #[test]
    fn save_failures_surface_as_status_without_panicking() {
        // A store rooted at a file cannot be written.
        let file =
            std::env::temp_dir().join(format!("openfelt-not-a-dir-{}", rand::random::<u64>()));
        std::fs::write(&file, b"x").unwrap();
        let store = Store { root: file.clone() };
        let (mut session, decision) = chart_blunder_session();
        let mut grading = Grading::default();
        let mut feedback = crate::trainer::facts::local_feedback(&decision);
        grading.begin(&decision, &mut feedback);
        grading.jobs.clear();
        let status = grader::quick_grade(&decision).and_then(|outcome| {
            grading.apply(
                decision.observation.hand_id,
                decision.observation.revision,
                Some(outcome),
                None,
                &mut session,
                &store,
            )
        });
        assert!(status.is_some_and(|s| s.contains("not")));
        let _ = std::fs::remove_file(&file);
    }
}
