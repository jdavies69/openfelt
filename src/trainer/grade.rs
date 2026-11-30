//! The single five-tier decision grade shared by table review, drills and progress.
//!
//! A grade measures the EV a chosen action gave up against the best action for
//! the same holding at the same decision node, as a share of the pot. Grades
//! describe decisions, never outcomes. See `docs/adr/0023-five-tier-decision-grades.md`.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Version of the threshold table below. Stored with every grade so past grades
/// can be told apart from re-grades after calibration changes.
pub const THRESHOLD_VERSION: &str = "pot-share-v1";

/// Upper bounds (exclusive) of EV lost as a fraction of the pot, per tier.
/// Starting values pending calibration (LEARNING_PLAN.md section 5.1).
pub const BEST_BELOW: f64 = 0.005;
pub const CORRECT_BELOW: f64 = 0.02;
pub const INACCURACY_BELOW: f64 = 0.06;
pub const WRONG_BELOW: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grade {
    Best,
    Correct,
    Inaccuracy,
    Wrong,
    Blunder,
}

impl Grade {
    pub const ALL: [Grade; 5] = [
        Grade::Best,
        Grade::Correct,
        Grade::Inaccuracy,
        Grade::Wrong,
        Grade::Blunder,
    ];

    /// Classifies EV lost as a share of the pot. Negative or non-finite input is
    /// treated as no loss only when it is a tiny negative from float error;
    /// callers must reject non-finite values before grading.
    pub fn from_pot_share(ev_loss_share: f64) -> Grade {
        let share = ev_loss_share.max(0.0);
        if share < BEST_BELOW {
            Grade::Best
        } else if share < CORRECT_BELOW {
            Grade::Correct
        } else if share < INACCURACY_BELOW {
            Grade::Inaccuracy
        } else if share < WRONG_BELOW {
            Grade::Wrong
        } else {
            Grade::Blunder
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Grade::Best => "Best move",
            Grade::Correct => "Correct move",
            Grade::Inaccuracy => "Inaccuracy",
            Grade::Wrong => "Wrong move",
            Grade::Blunder => "Blunder",
        }
    }

    /// Icon that carries meaning without colour.
    pub fn icon(self) -> &'static str {
        match self {
            Grade::Best => "✓✓",
            Grade::Correct => "✓",
            Grade::Inaccuracy => "ⓘ",
            Grade::Wrong => "!",
            Grade::Blunder => "▲",
        }
    }

    /// True when the decision should enter the Learn review queue.
    pub fn needs_review(self) -> bool {
        self >= Grade::Inaccuracy
    }
}

impl fmt::Display for Grade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.icon(), self.label())
    }
}

/// Where a grade or number came from. Always shown beside the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Converged local solve of a heads-up spot under modeled ranges.
    Solver,
    /// Equity versus price, ignoring future betting.
    Estimate,
    /// Comparison with the OpenFelt baseline preflop chart.
    Chart,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Solver => "Solver · modeled ranges",
            Source::Estimate => "Estimate · equity vs price",
            Source::Chart => "Chart · OpenFelt baseline",
        }
    }
}

/// Canonical label for a table action. Grades store these strings in
/// `ActionEv::action`, `better_action` and review-queue answers, so every
/// producer and consumer must use this function rather than its own wording.
/// Amounts are street totals in chips ("Raise to 12" means a total of 12).
pub fn action_label(action: &crate::game::actions::Action) -> String {
    use crate::game::actions::Action;
    match action {
        Action::Fold => "Fold".into(),
        Action::Check => "Check".into(),
        Action::Call(_) => "Call".into(),
        Action::Bet(v) => format!("Bet {v}"),
        Action::Raise(v) => format!("Raise to {v}"),
        Action::AllIn(v) => format!("All-in to {v}"),
    }
}

/// True for a graded outcome whose source is the solver.
pub fn is_solver(outcome: Option<&GradeOutcome>) -> bool {
    matches!(outcome, Some(GradeOutcome::Graded(g)) if g.source == Source::Solver)
}

/// Answer choices for preflop chart-graded spots, which have no per-action EVs.
/// A chart grade stores one of these in `better_action` (or none when the
/// player's choice was already best).
pub const CHART_CHOICES: [&str; 3] = ["Fold", "Call", "Raise"];

/// EV of one available action for the hero's actual holding, in chips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionEv {
    pub action: String,
    pub ev_chips: f64,
}

/// A graded decision. Either a grade with its evidence, or an explicit reason
/// the decision was not graded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "status", rename_all = "snake_case")]
pub enum GradeOutcome {
    Graded(GradedDecision),
    NotGraded { reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradedDecision {
    pub grade: Grade,
    pub source: Source,
    /// EV given up versus the best action, in chips. Zero for chart grades.
    pub ev_loss_chips: f64,
    /// `ev_loss_chips / pot`, the quantity the tier is derived from.
    pub ev_loss_pot_share: f64,
    /// Per-action EVs when the source computes them (solver, estimate).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_action_ev: Vec<ActionEv>,
    /// Best action label, if different from the chosen one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub better_action: Option<String>,
    /// Ordered plain-language reasons built from computed facts only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub threshold_version: String,
    /// Range model version used, when ranges were involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_model_version: Option<String>,
}

impl GradedDecision {
    /// Builds a grade from an EV loss. Returns `None` for non-finite input or a
    /// non-positive pot, so callers fall back to `NotGraded`.
    pub fn from_ev_loss(source: Source, ev_loss_chips: f64, pot: u32) -> Option<Self> {
        if !ev_loss_chips.is_finite() || pot == 0 {
            return None;
        }
        let loss = ev_loss_chips.max(0.0);
        let share = loss / f64::from(pot);
        Some(Self {
            grade: Grade::from_pot_share(share),
            source,
            ev_loss_chips: loss,
            ev_loss_pot_share: share,
            per_action_ev: Vec::new(),
            better_action: None,
            reasons: Vec::new(),
            threshold_version: THRESHOLD_VERSION.into(),
            range_model_version: None,
        })
    }

    /// A chart grade carries a tier but no EV number.
    pub fn from_chart(grade: Grade) -> Self {
        Self {
            grade,
            source: Source::Chart,
            ev_loss_chips: 0.0,
            ev_loss_pot_share: 0.0,
            per_action_ev: Vec::new(),
            better_action: None,
            reasons: Vec::new(),
            threshold_version: THRESHOLD_VERSION.into(),
            range_model_version: None,
        }
    }

    /// One-line verdict: icon, label, cost in big blinds when known, source.
    pub fn headline(&self, big_blind_chips: u32) -> String {
        let cost = if self.source == Source::Chart || big_blind_chips == 0 {
            String::new()
        } else {
            format!(
                "   -{:.1} bb",
                self.ev_loss_chips / f64::from(big_blind_chips)
            )
        };
        format!("{}{}   {}", self.grade, cost, self.source.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_follow_threshold_boundaries() {
        assert_eq!(Grade::from_pot_share(0.0), Grade::Best);
        assert_eq!(Grade::from_pot_share(0.004_999), Grade::Best);
        assert_eq!(Grade::from_pot_share(0.005), Grade::Correct);
        assert_eq!(Grade::from_pot_share(0.02), Grade::Inaccuracy);
        assert_eq!(Grade::from_pot_share(0.06), Grade::Wrong);
        assert_eq!(Grade::from_pot_share(0.15), Grade::Blunder);
        assert_eq!(Grade::from_pot_share(5.0), Grade::Blunder);
        assert_eq!(Grade::from_pot_share(-0.000_1), Grade::Best);
    }

    #[test]
    fn grade_is_monotonic_in_loss() {
        let mut last = Grade::Best;
        for step in 0..=400 {
            let grade = Grade::from_pot_share(step as f64 / 1000.0);
            assert!(grade >= last, "grade decreased at {step}");
            last = grade;
        }
    }

    #[test]
    fn only_inaccuracy_or_worse_needs_review() {
        assert!(!Grade::Best.needs_review());
        assert!(!Grade::Correct.needs_review());
        assert!(Grade::Inaccuracy.needs_review());
        assert!(Grade::Wrong.needs_review());
        assert!(Grade::Blunder.needs_review());
    }

    #[test]
    fn invalid_inputs_are_not_graded() {
        assert!(GradedDecision::from_ev_loss(Source::Solver, f64::NAN, 100).is_none());
        assert!(GradedDecision::from_ev_loss(Source::Solver, f64::INFINITY, 100).is_none());
        assert!(GradedDecision::from_ev_loss(Source::Solver, 1.0, 0).is_none());
    }

    #[test]
    fn ev_loss_grade_and_headline() {
        let g = GradedDecision::from_ev_loss(Source::Solver, 12.2, 40).unwrap();
        assert_eq!(g.grade, Grade::Blunder);
        assert!((g.ev_loss_pot_share - 0.305).abs() < 1e-9);
        assert_eq!(
            g.headline(2),
            "▲ Blunder   -6.1 bb   Solver · modeled ranges"
        );
        let c = GradedDecision::from_chart(Grade::Correct);
        assert_eq!(c.headline(2), "✓ Correct move   Chart · OpenFelt baseline");
    }

    #[test]
    fn outcome_roundtrips_through_json() {
        let graded =
            GradeOutcome::Graded(GradedDecision::from_ev_loss(Source::Estimate, 3.0, 50).unwrap());
        let skipped = GradeOutcome::NotGraded {
            reason: "Multiway bet".into(),
        };
        for value in [graded, skipped] {
            let text = serde_json::to_string(&value).unwrap();
            assert_eq!(serde_json::from_str::<GradeOutcome>(&text).unwrap(), value);
        }
    }
}

#[cfg(test)]
mod label_tests {
    use super::*;
    use crate::game::actions::Action;

    #[test]
    fn canonical_action_labels() {
        assert_eq!(action_label(&Action::Fold), "Fold");
        assert_eq!(action_label(&Action::Check), "Check");
        assert_eq!(action_label(&Action::Call(7)), "Call");
        assert_eq!(action_label(&Action::Bet(10)), "Bet 10");
        assert_eq!(action_label(&Action::Raise(24)), "Raise to 24");
        assert_eq!(action_label(&Action::AllIn(200)), "All-in to 200");
    }
}
