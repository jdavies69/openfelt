//! Grades one accepted table decision on the five-tier scale (ADR 0023).
//!
//! Which source grades which spot (LEARNING_PLAN.md section 5.2):
//!
//! - Preflop, unopened pot (only the blinds are in): `Chart`. The action maps
//!   to a chart choice: Fold is Fold, Check or Call (a limp) is Call, and Bet,
//!   Raise or All-in is Raise. The chart only says raise or fold, so a limp is
//!   graded by rule: where the chart folds, a limp is graded like an open
//!   (it enters a pot the chart stays out of); where the chart raises, a limp
//!   is an Inaccuracy (right hand, weaker way in). `better_action` names the
//!   chart's choice from [`CHART_CHOICES`] when it differs.
//! - Preflop facing exactly one open raise (no limpers before it, no callers or
//!   further raises after it, the open no larger than
//!   [`vs_open::MAX_OPEN_BIG_BLINDS`] big blinds, your first action of the
//!   hand): `Chart`, from the facing-one-raise chart in [`vs_open`]. Fold is
//!   Fold, Call is Call, and Raise or All-in is a re-raise (the chart choice
//!   "Raise"); an all-in for no more than the bet is a call. The tier follows
//!   [`vs_open::grade`]: the chart's choice is Best; folding QQ+ or AK is a
//!   Blunder; Call and Fold, or Call and Re-raise, confused next to the line
//!   is an Inaccuracy; re-raising a hand that folds in every spot is a Blunder;
//!   anything else is Wrong.
//! - Other preflop spots facing action (limpers, callers, several raises, a
//!   large or all-in open, a second action): not graded, each with its own
//!   reason.
//! - Postflop facing a bet, any number of players: `Estimate`. EV(Fold) = 0 and
//!   EV(Call) = equity * pot after call - call cost, with equity against the
//!   modeled ranges. Future betting is ignored. With side pots, the one equity
//!   figure is applied to every pot the player can win, which is a
//!   simplification. A raise is not graded (the estimate cannot value it), but
//!   the equity is still shown.
//! - Postflop with no bet to face: not graded, unless the solver grades it.
//! - Heads-up river (when local solver feedback is on): `Solver`, from the same
//!   solve as the existing solver feedback, replacing any estimate.
//!
//! Every reason sentence is built by template from computed numbers. No model
//! writes text here.

use super::{
    chart::{self, Category, HandClass},
    coaching::chart_position,
    equity::{self, EquityReport},
    facts::{Decision, Feedback},
    grade::{action_label, ActionEv, Grade, GradeOutcome, GradedDecision, Source, CHART_CHOICES},
    live_solver::{self, SolverEvs},
    ranges,
    vs_open::{self, Response},
};
use crate::game::{actions::Action, hand::HandRank, multiway::MultiwayPhase};
use std::sync::atomic::AtomicBool;

/// Equity figures shown beside a grade, all from one [`EquityReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct EquitySummary {
    /// Expected pot share at showdown, ties split.
    pub equity: f64,
    /// Equity a call needs, when there is a bet to call.
    pub required: Option<f64>,
    /// Up to three hand categories that beat the player, most frequent first.
    pub beaten_by: Vec<(HandRank, f64)>,
    /// True on the river, where "ahead of you" means right now.
    pub river: bool,
}

impl EquitySummary {
    pub fn from_report(report: &EquityReport, phase: MultiwayPhase) -> Self {
        Self {
            equity: report.result.equity,
            required: report.price.required_equity,
            beaten_by: report
                .result
                .beaten_by_categories()
                .into_iter()
                .take(3)
                .collect(),
            river: phase == MultiwayPhase::River,
        }
    }
}

/// A grade plus the equity the table panel shows for one decision.
#[derive(Debug, Clone, PartialEq)]
pub struct TableGrade {
    pub hand_id: u64,
    pub revision: u64,
    pub outcome: GradeOutcome,
    pub equity: Option<EquitySummary>,
}

/// What kind of spot a decision is, for choosing a grading source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    PreflopUnopened(chart::Position),
    /// Facing one standard open raise, graded by the vs-open chart.
    PreflopFacingOpen(vs_open::Spot),
    /// Any other preflop spot facing action, with the reason it is not graded.
    PreflopFacingAction(&'static str),
    PostflopFacingBet,
    PostflopNoBet,
}

pub fn spot(d: &Decision) -> Spot {
    let o = &d.observation;
    if o.phase == MultiwayPhase::Preflop {
        let entered = o
            .history
            .iter()
            .any(|(_, action)| !matches!(action, Action::Fold | Action::Check));
        match chart_position(o) {
            Some(position) if !entered => Spot::PreflopUnopened(position),
            _ => match vs_open::facing_open(o) {
                Ok(spot) => Spot::PreflopFacingOpen(spot),
                Err(reason) => Spot::PreflopFacingAction(reason),
            },
        }
    } else if o.call_cost() > 0 {
        Spot::PostflopFacingBet
    } else {
        Spot::PostflopNoBet
    }
}

/// The fast, synchronous grade: chart or estimate, never the solver.
pub fn grade_decision(d: &Decision) -> GradeOutcome {
    grade_table(d).outcome
}

/// Grades a preflop decision without computing equity, or returns `None` when
/// the grade needs equity (postflop). Safe to call on the render thread.
pub fn quick_grade(d: &Decision) -> Option<GradeOutcome> {
    match spot(d) {
        Spot::PreflopUnopened(position) => Some(chart_grade(d, position)),
        Spot::PreflopFacingOpen(spot) => Some(vs_open_grade(d, spot)),
        Spot::PreflopFacingAction(reason) => Some(not_graded(reason)),
        Spot::PostflopFacingBet | Spot::PostflopNoBet => None,
    }
}

/// Chart or estimate grade plus the equity summary. Equity work can take a
/// few hundred milliseconds on a flop, so call this off the render thread.
pub fn grade_table(d: &Decision) -> TableGrade {
    let o = &d.observation;
    let report = equity::equity_report(o);
    let summary = report
        .as_ref()
        .ok()
        .map(|report| EquitySummary::from_report(report, o.phase));
    let outcome = match quick_grade(d) {
        Some(outcome) => outcome,
        None => match spot(d) {
            Spot::PostflopFacingBet => match &report {
                Ok(report) => estimate_grade(d, report),
                Err(error) => not_graded(&format!("equity unavailable ({error})")),
            },
            _ => not_graded("no bet to call; only the heads-up river solver grades this"),
        },
    };
    TableGrade {
        hand_id: o.hand_id,
        revision: o.revision,
        outcome,
        equity: summary,
    }
}

/// True when the local river solver can grade this decision.
pub fn solver_eligible(d: &Decision) -> bool {
    live_solver::eligibility(d).is_ok()
}

/// One solve for a heads-up river decision: the existing solver feedback and
/// a `Solver` grade with every available action's EV.
pub fn solver_grade(
    d: &Decision,
    cancelled: &AtomicBool,
) -> Result<(Feedback, GradedDecision), String> {
    let (feedback, evs) = live_solver::solve_decision_graded(d, cancelled)?;
    let report = equity::equity_report(&d.observation).ok();
    let graded =
        grade_from_solver(d, &evs, report.as_ref()).ok_or("Solver values could not be graded")?;
    Ok((feedback, graded))
}

/// Builds a `Solver` grade from structured solver EVs. The pot share uses the
/// decision's pot.
pub fn grade_from_solver(
    d: &Decision,
    evs: &SolverEvs,
    report: Option<&EquityReport>,
) -> Option<GradedDecision> {
    let chosen = evs.actions.get(evs.chosen)?;
    let best = evs.actions.get(evs.best)?;
    let mut graded = GradedDecision::from_ev_loss(
        Source::Solver,
        best.ev_chips - chosen.ev_chips,
        d.observation.pot,
    )?;
    graded.per_action_ev = evs.actions.clone();
    graded.better_action = (evs.best != evs.chosen).then(|| best.action.clone());
    graded.range_model_version = Some(evs.range_model_version.clone());
    graded.reasons = ev_reasons(d, &graded, report);
    Some(graded)
}

fn not_graded(reason: &str) -> GradeOutcome {
    GradeOutcome::NotGraded {
        reason: reason.into(),
    }
}

/// The chart choice an action stands for.
pub fn chart_choice(action: &Action) -> &'static str {
    match action {
        Action::Fold => CHART_CHOICES[0],
        Action::Check | Action::Call(_) => CHART_CHOICES[1],
        Action::Bet(_) | Action::Raise(_) | Action::AllIn(_) => CHART_CHOICES[2],
    }
}

fn chart_grade(d: &Decision, position: chart::Position) -> GradeOutcome {
    let o = &d.observation;
    let class = HandClass::from_cards(o.hole_cards[0], o.hole_cards[1]);
    let correct = chart::category(position, class);
    let choice = chart_choice(&d.accepted_action);
    let grade = match choice {
        "Fold" => chart::grade(position, class, Category::Fold),
        "Raise" => chart::grade(
            position,
            class,
            if correct.raises() {
                correct
            } else {
                Category::Open
            },
        ),
        // A limp: graded like an open where the chart folds, and as an
        // Inaccuracy where the chart raises.
        _ if correct.raises() => Grade::Inaccuracy,
        _ => chart::grade(position, class, Category::Open),
    };
    let best = if correct.raises() {
        CHART_CHOICES[2]
    } else {
        CHART_CHOICES[0]
    };
    let mut graded = GradedDecision::from_chart(grade);
    graded.better_action = (best != choice).then(|| best.to_string());
    let mut reasons = vec![format!("{}.", did(&d.accepted_action))];
    if let Some(better) = &graded.better_action {
        reasons.push(format!(
            "Better: {better}, the chart's choice from {}.",
            position.phrase()
        ));
    }
    reasons.push(chart::reason(position, class));
    graded.reasons = reasons;
    GradeOutcome::Graded(graded)
}

/// Chart grade for a decision facing one open raise. See the module docs.
fn vs_open_grade(d: &Decision, spot: vs_open::Spot) -> GradeOutcome {
    let o = &d.observation;
    let class = HandClass::from_cards(o.hole_cards[0], o.hole_cards[1]);
    let correct = vs_open::response(spot, class);
    let chosen = Response::from_action(&d.accepted_action, o.wager);
    let mut graded = GradedDecision::from_chart(vs_open::grade(spot, class, chosen));
    let best = correct.chart_choice();
    graded.better_action = (correct != chosen).then(|| best.to_string());
    let mut reasons = vec![format!("{}.", did(&d.accepted_action))];
    if graded.better_action.is_some() {
        let label = if correct == Response::Reraise {
            "Raise (a re-raise)"
        } else {
            best
        };
        reasons.push(format!(
            "Better: {label}, the chart's choice {} against a raise from {}.",
            spot.hero().at(),
            spot.opener().phrase()
        ));
    }
    reasons.push(vs_open::reason(spot, class));
    graded.reasons = reasons;
    GradeOutcome::Graded(graded)
}

fn estimate_grade(d: &Decision, report: &EquityReport) -> GradeOutcome {
    let o = &d.observation;
    let call_cost = report.price.call_cost;
    let pot_after_call = report.price.pot_after_call;
    let calls = match d.accepted_action {
        Action::Fold => false,
        Action::Call(_) => true,
        // An all-in for no more than the current bet is a call.
        Action::AllIn(to) if to <= o.wager => true,
        _ => {
            return not_graded("raises are not graded; the estimate cannot value them");
        }
    };
    if call_cost == 0 || pot_after_call == 0 {
        return not_graded("no price to compare against");
    }
    let ev_call = report.result.equity * f64::from(pot_after_call) - f64::from(call_cost);
    let fold = ActionEv {
        action: action_label(&Action::Fold),
        ev_chips: 0.0,
    };
    let call = ActionEv {
        action: if calls {
            action_label(&d.accepted_action)
        } else {
            action_label(&Action::Call(call_cost))
        },
        ev_chips: ev_call,
    };
    let (chosen, other) = if calls {
        (&call, &fold)
    } else {
        (&fold, &call)
    };
    let loss = (other.ev_chips - chosen.ev_chips).max(0.0);
    let Some(mut graded) = GradedDecision::from_ev_loss(Source::Estimate, loss, o.pot) else {
        return not_graded("the estimate produced no finite value");
    };
    graded.per_action_ev = vec![fold.clone(), call.clone()];
    graded.better_action = (other.ev_chips > chosen.ev_chips).then(|| other.action.clone());
    graded.range_model_version = Some(ranges::COMBO_MODEL_VERSION.into());
    graded.reasons = ev_reasons(d, &graded, Some(report));
    GradeOutcome::Graded(graded)
}

/// Template reasons for an EV-based grade, in plan order: what you did and
/// what it cost, the better action and margin, one driving reason, and what
/// beats you.
fn ev_reasons(d: &Decision, graded: &GradedDecision, report: Option<&EquityReport>) -> Vec<String> {
    let bb = f64::from(d.observation.big_blind_chips.max(1));
    let cost = graded.ev_loss_chips / bb;
    let mut reasons = vec![if format_bb(cost) == "0.0" {
        format!(
            "{}. No cost against the best graded option.",
            did(&d.accepted_action)
        )
    } else {
        format!("{}. Cost {} bb.", did(&d.accepted_action), format_bb(cost))
    }];
    if let Some(better) = &graded.better_action {
        reasons.push(format!(
            "Better: {better}, worth {} bb more ({}).",
            format_bb(cost),
            graded.source.label()
        ));
    }
    if let Some(report) = report {
        let equity = percent(report.result.equity);
        reasons.push(match report.price.required_equity {
            Some(required) => format!(
                "Calling needs {} of the final pot; you have {equity} against their likely hands.",
                percent(required)
            ),
            None => format!("You have {equity} of the pot against their likely hands at showdown."),
        });
        if let Some(line) = beats_line(&EquitySummary::from_report(report, d.observation.phase)) {
            reasons.push(format!("{line}."));
        }
    }
    reasons
}

/// Past-tense description of the accepted action, from its canonical label.
fn did(action: &Action) -> String {
    match action {
        Action::Fold => "Folded".into(),
        Action::Check => "Checked".into(),
        Action::Call(_) => "Called".into(),
        Action::Bet(v) => format!("Bet {v}"),
        Action::Raise(v) => format!("Raised to {v}"),
        Action::AllIn(v) => format!("Went all-in to {v}"),
    }
}

fn format_bb(value: f64) -> String {
    let text = format!("{:.1}", value.max(0.0));
    if text == "-0.0" {
        "0.0".into()
    } else {
        text
    }
}

/// Whole percentages only: Monte Carlo results are not precise beyond that.
pub fn percent(share: f64) -> String {
    let whole = (share * 100.0).round();
    if whole < 1.0 && share > 0.0 {
        "<1%".into()
    } else {
        format!("{whole:.0}%")
    }
}

pub fn category_name(category: HandRank) -> &'static str {
    match category {
        HandRank::HighCard => "high card",
        HandRank::Pair => "pair",
        HandRank::TwoPair => "two pair",
        HandRank::ThreeOfAKind => "three of a kind",
        HandRank::Straight => "straight",
        HandRank::Flush => "flush",
        HandRank::FullHouse => "full house",
        HandRank::FourOfAKind => "four of a kind",
        HandRank::StraightFlush => "straight flush",
    }
}

/// Widest panel line, in characters, that fits inside the 80-column table.
pub const PANEL_WIDTH: usize = 76;

/// "What beats you", most frequent first, dropping trailing categories that
/// would not fit [`PANEL_WIDTH`].
fn beats_line(summary: &EquitySummary) -> Option<String> {
    let prefix = if summary.river {
        "Ahead of you now: "
    } else {
        "Beats you by the river: "
    };
    let mut line = String::new();
    for (category, share) in &summary.beaten_by {
        let part = format!("{} {}", category_name(*category), percent(*share));
        let candidate = if line.is_empty() {
            format!("{prefix}{part}")
        } else {
            format!("{line} · {part}")
        };
        if candidate.chars().count() > PANEL_WIDTH {
            break;
        }
        line = candidate;
    }
    (!line.is_empty()).then_some(line)
}

/// Line 1 of the table panel: the grade headline, or why there is none.
pub fn headline(outcome: &GradeOutcome, big_blind: u32) -> String {
    match outcome {
        GradeOutcome::Graded(graded) => graded.headline(big_blind),
        GradeOutcome::NotGraded { reason } => format!("Not graded: {reason}"),
    }
}

/// The table panel (LEARNING_PLAN.md 4.2): the headline, the equity
/// sentence, and what beats you. `None` for the grade means it is still being
/// computed.
pub fn panel_lines(
    outcome: Option<&GradeOutcome>,
    equity: Option<&EquitySummary>,
    big_blind: u32,
) -> Vec<String> {
    let mut lines = vec![match outcome {
        Some(outcome) => headline(outcome, big_blind),
        None => "Grading...".into(),
    }];
    if let Some(summary) = equity {
        let win = percent(summary.equity);
        lines.push(match summary.required {
            Some(required) => format!(
                "Estimate: you win {win} against their likely hands. The call needs {}.",
                percent(required)
            ),
            None => format!("Estimate: you win {win} against their likely hands."),
        });
        if let Some(line) = beats_line(summary) {
            lines.push(line);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{
        deck::{Card, Rank, Suit},
        multiway::MultiwayLegalActions,
        seat::SeatId,
        table::HandParticipation,
    };
    use crate::trainer::facts::{Facts, Observation, PublicAction, PublicSeat};
    use Rank::*;
    use Suit::*;

    fn c(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    fn seat(index: u8) -> SeatId {
        SeatId::new(index).unwrap()
    }

    fn public_seat(index: u8, stack: u32, street: u32, hand: u32) -> PublicSeat {
        PublicSeat {
            seat: seat(index),
            stack,
            street_contribution: street,
            hand_contribution: hand,
            participation: HandParticipation::Live,
        }
    }

    fn decision(observation: Observation, action: Action) -> Decision {
        let facts = Facts::calculate(&observation);
        Decision {
            version: 1,
            observation,
            accepted_action: action,
            facts,
        }
    }

    /// Six-handed, nobody in yet; the hero (seat 0) is on the button.
    fn preflop(hole: [Card; 2], history: Vec<(SeatId, Action)>) -> Observation {
        let mut seats = vec![public_seat(0, 200, 0, 0)];
        seats.push(public_seat(1, 199, 1, 1));
        seats.push(public_seat(2, 198, 2, 2));
        for index in 3..6 {
            seats.push(public_seat(index, 200, 0, 0));
        }
        let public_history = history
            .iter()
            .map(|(seat, action)| PublicAction {
                phase: MultiwayPhase::Preflop,
                seat: *seat,
                action: *action,
                wager_after: 2,
            })
            .collect();
        for (seat, action) in &history {
            if matches!(action, Action::Fold) {
                seats[seat.index()].participation = HandParticipation::Folded;
            }
        }
        Observation {
            hand_id: 7,
            revision: history.len() as u64,
            actor: seat(0),
            button: seat(0),
            small_blind: seat(1),
            big_blind: seat(2),
            big_blind_chips: 2,
            phase: MultiwayPhase::Preflop,
            hole_cards: hole.to_vec(),
            board: vec![],
            seats,
            pot: 3,
            wager: 2,
            legal: MultiwayLegalActions {
                can_fold: true,
                can_check: false,
                call_amount: Some(2),
                min_bet_to: None,
                min_raise_to: Some(4),
                all_in_to: 200,
                raise_reopened: true,
            },
            history: history.clone(),
            public_history,
        }
    }

    fn folds_to_button() -> Vec<(SeatId, Action)> {
        vec![
            (seat(3), Action::Fold),
            (seat(4), Action::Fold),
            (seat(5), Action::Fold),
        ]
    }

    /// Heads-up river: the opponent (seat 1) bets 30 into 40; hero to act.
    fn river_facing_bet() -> Observation {
        Observation {
            hand_id: 11,
            revision: 6,
            actor: seat(0),
            button: seat(1),
            small_blind: seat(1),
            big_blind: seat(0),
            big_blind_chips: 2,
            phase: MultiwayPhase::River,
            hole_cards: vec![c(Ace, Spades), c(King, Hearts)],
            board: vec![
                c(Ace, Hearts),
                c(Seven, Clubs),
                c(Four, Diamonds),
                c(Nine, Spades),
                c(Two, Clubs),
            ],
            seats: vec![public_seat(0, 180, 0, 20), public_seat(1, 150, 30, 50)],
            pot: 70,
            wager: 30,
            legal: MultiwayLegalActions {
                can_fold: true,
                can_check: false,
                call_amount: Some(30),
                min_bet_to: None,
                min_raise_to: Some(60),
                all_in_to: 180,
                raise_reopened: true,
            },
            history: vec![
                (seat(1), Action::Raise(6)),
                (seat(0), Action::Call(4)),
                (seat(0), Action::Check),
                (seat(1), Action::Check),
                (seat(0), Action::Check),
                (seat(1), Action::Bet(30)),
            ],
            public_history: vec![
                PublicAction {
                    phase: MultiwayPhase::Preflop,
                    seat: seat(1),
                    action: Action::Raise(6),
                    wager_after: 6,
                },
                PublicAction {
                    phase: MultiwayPhase::Preflop,
                    seat: seat(0),
                    action: Action::Call(4),
                    wager_after: 6,
                },
                PublicAction {
                    phase: MultiwayPhase::Flop,
                    seat: seat(0),
                    action: Action::Check,
                    wager_after: 0,
                },
                PublicAction {
                    phase: MultiwayPhase::Flop,
                    seat: seat(1),
                    action: Action::Check,
                    wager_after: 0,
                },
                PublicAction {
                    phase: MultiwayPhase::River,
                    seat: seat(0),
                    action: Action::Check,
                    wager_after: 0,
                },
                PublicAction {
                    phase: MultiwayPhase::River,
                    seat: seat(1),
                    action: Action::Bet(30),
                    wager_after: 30,
                },
            ],
        }
    }

    fn graded(outcome: GradeOutcome) -> GradedDecision {
        match outcome {
            GradeOutcome::Graded(graded) => graded,
            GradeOutcome::NotGraded { reason } => panic!("not graded: {reason}"),
        }
    }

    #[test]
    fn unopened_preflop_uses_the_chart() {
        // Aces raise from every seat; folding them is a blunder.
        let aces = [c(Ace, Spades), c(Ace, Hearts)];
        let raise = decision(preflop(aces, folds_to_button()), Action::Raise(5));
        assert_eq!(spot(&raise), Spot::PreflopUnopened(chart::Position::Btn));
        let best = graded(grade_decision(&raise));
        assert_eq!((best.grade, best.source), (Grade::Best, Source::Chart));
        assert_eq!(best.better_action, None);
        assert_eq!(best.ev_loss_chips, 0.0);
        let fold = graded(grade_decision(&decision(
            preflop(aces, folds_to_button()),
            Action::Fold,
        )));
        assert_eq!(fold.grade, Grade::Blunder);
        assert_eq!(fold.better_action.as_deref(), Some("Raise"));
        assert!(fold.reasons[0].starts_with("Folded"));
        // A limp with a hand the chart raises is an Inaccuracy.
        let limp = graded(grade_decision(&decision(
            preflop(aces, folds_to_button()),
            Action::Call(2),
        )));
        assert_eq!(limp.grade, Grade::Inaccuracy);
        assert_eq!(limp.better_action.as_deref(), Some("Raise"));
        // Seven-deuce offsuit folds everywhere; raising and limping it are
        // both graded like an open.
        let trash = [c(Seven, Spades), c(Two, Hearts)];
        let open = graded(grade_decision(&decision(
            preflop(trash, folds_to_button()),
            Action::Raise(5),
        )));
        let limp = graded(grade_decision(&decision(
            preflop(trash, folds_to_button()),
            Action::Call(2),
        )));
        assert_eq!(open.grade, Grade::Blunder);
        assert_eq!(limp.grade, open.grade);
        assert_eq!(limp.better_action.as_deref(), Some("Fold"));
        for label in [&open, &limp, &fold, &best]
            .iter()
            .filter_map(|g| g.better_action.as_deref())
        {
            assert!(CHART_CHOICES.contains(&label));
        }
    }

    /// The hero on the button facing `history`, holding `hole`.
    fn facing(hole: [Card; 2], history: Vec<(SeatId, Action)>, action: Action) -> Decision {
        let mut observation = preflop(hole, history);
        observation.wager = 6;
        observation.pot = 9;
        decision(observation, action)
    }

    fn not_graded_reason(d: &Decision) -> String {
        match grade_decision(d) {
            GradeOutcome::NotGraded { reason } => reason,
            GradeOutcome::Graded(g) => panic!("graded {g:?}"),
        }
    }

    #[test]
    fn preflop_facing_one_open_uses_the_vs_open_chart() {
        // The cutoff (seat 5) opens to three big blinds; the hero is on the button.
        let mut history = folds_to_button();
        history[2] = (seat(5), Action::Raise(6));
        let aces = [c(Ace, Spades), c(Ace, Hearts)];
        let btn_vs_co = vs_open::Spot::new(vs_open::Hero::Btn, chart::Position::Co).unwrap();
        let reraise = facing(aces, history.clone(), Action::Raise(18));
        assert_eq!(spot(&reraise), Spot::PreflopFacingOpen(btn_vs_co));
        let best = graded(grade_decision(&reraise));
        assert_eq!((best.grade, best.source), (Grade::Best, Source::Chart));
        assert_eq!(best.better_action, None);
        // An all-in re-raise is still a re-raise.
        let shove = graded(grade_decision(&facing(
            aces,
            history.clone(),
            Action::AllIn(200),
        )));
        assert_eq!(shove.grade, Grade::Best);
        // Folding aces is a blunder; calling them is wrong (no neighbour calls).
        let fold = graded(grade_decision(&facing(aces, history.clone(), Action::Fold)));
        assert_eq!(fold.grade, Grade::Blunder);
        assert_eq!(fold.better_action.as_deref(), Some("Raise"));
        assert_eq!(fold.reasons[0], "Folded.");
        assert_eq!(
            fold.reasons[1],
            "Better: Raise (a re-raise), the chart's choice on the button against a raise from the cutoff."
        );
        let call = graded(grade_decision(&facing(
            aces,
            history.clone(),
            Action::Call(6),
        )));
        assert_eq!(call.grade, Grade::Wrong);
        // Seven-deuce offsuit: folding is best, re-raising is a blunder.
        let trash = [c(Seven, Spades), c(Two, Hearts)];
        let folded = graded(grade_decision(&facing(
            trash,
            history.clone(),
            Action::Fold,
        )));
        assert_eq!(
            (folded.grade, folded.better_action.clone()),
            (Grade::Best, None)
        );
        let bluff = graded(grade_decision(&facing(
            trash,
            history.clone(),
            Action::Raise(18),
        )));
        assert_eq!(bluff.grade, Grade::Blunder);
        assert_eq!(bluff.better_action.as_deref(), Some("Fold"));
        // Pocket deuces call the cutoff from the button.
        let deuces = [c(Two, Spades), c(Two, Hearts)];
        let flat = graded(grade_decision(&facing(
            deuces,
            history.clone(),
            Action::Call(6),
        )));
        assert_eq!(flat.grade, Grade::Best);
        for g in [&best, &shove, &fold, &call, &folded, &bluff, &flat] {
            assert_eq!(g.source, Source::Chart);
            if let Some(label) = g.better_action.as_deref() {
                assert!(CHART_CHOICES.contains(&label));
            }
            // Only chip amounts actually bet appear as numbers.
            for reason in &g.reasons[1..] {
                assert!(numbers(reason).is_empty(), "{reason}");
            }
        }
        // The big blind facing a small-blind open.
        let mut history = folds_to_button();
        history.push((seat(0), Action::Fold));
        history.push((seat(1), Action::Raise(6)));
        let mut observation = preflop([c(King, Spades), c(Five, Hearts)], history);
        observation.actor = seat(2);
        let bb = decision(observation, Action::Call(4));
        assert_eq!(
            spot(&bb),
            Spot::PreflopFacingOpen(
                vs_open::Spot::new(vs_open::Hero::Bb, chart::Position::Sb).unwrap()
            )
        );
        assert_eq!(graded(grade_decision(&bb)).grade, Grade::Best);
    }

    #[test]
    fn other_preflop_spots_facing_action_are_not_graded_with_a_reason() {
        let aces = [c(Ace, Spades), c(Ace, Hearts)];
        let cases: [(Vec<(SeatId, Action)>, &str); 6] = [
            (
                vec![
                    (seat(3), Action::Raise(6)),
                    (seat(4), Action::Raise(18)),
                    (seat(5), Action::Fold),
                ],
                "more than one raise",
            ),
            (
                vec![
                    (seat(3), Action::Call(2)),
                    (seat(4), Action::Fold),
                    (seat(5), Action::Fold),
                ],
                "limpers",
            ),
            (
                vec![
                    (seat(3), Action::Call(2)),
                    (seat(4), Action::Raise(8)),
                    (seat(5), Action::Fold),
                ],
                "limpers",
            ),
            (
                vec![
                    (seat(3), Action::Raise(6)),
                    (seat(4), Action::Call(6)),
                    (seat(5), Action::Fold),
                ],
                "callers",
            ),
            (
                vec![
                    (seat(3), Action::Raise(20)),
                    (seat(4), Action::Fold),
                    (seat(5), Action::Fold),
                ],
                "larger",
            ),
            (
                vec![
                    (seat(3), Action::AllIn(6)),
                    (seat(4), Action::Fold),
                    (seat(5), Action::Fold),
                ],
                "all-in",
            ),
        ];
        for (history, expected) in cases {
            let d = facing(aces, history, Action::Raise(24));
            assert!(matches!(spot(&d), Spot::PreflopFacingAction(_)));
            let reason = not_graded_reason(&d);
            assert!(reason.contains(expected), "{reason}");
            assert!(numbers(&reason).is_empty(), "{reason}");
            assert!(headline(&grade_decision(&d), 2).chars().count() <= PANEL_WIDTH);
        }
        // The hero limped, then faced a raise: a second action is not graded.
        let mut history = folds_to_button();
        history.push((seat(0), Action::Call(2)));
        history.push((seat(1), Action::Raise(8)));
        let d = facing(aces, history, Action::Call(8));
        assert!(not_graded_reason(&d).contains("already entered"));
    }

    #[test]
    fn estimate_grades_call_and_fold_with_hand_computed_ev() {
        let observation = river_facing_bet();
        let report = equity::equity_report(&observation).unwrap();
        // Pot after call: 20 + 50 + 30 = 100. EV(Call) = equity * 100 - 30.
        assert_eq!(report.price.pot_after_call, 100);
        assert_eq!(report.price.call_cost, 30);
        let ev_call = report.result.equity * 100.0 - 30.0;
        let call = graded(grade_decision(&decision(
            observation.clone(),
            Action::Call(30),
        )));
        let fold = graded(grade_decision(&decision(observation.clone(), Action::Fold)));
        for g in [&call, &fold] {
            assert_eq!(g.source, Source::Estimate);
            assert_eq!(g.per_action_ev.len(), 2);
            assert_eq!(g.per_action_ev[0].action, "Fold");
            assert_eq!(g.per_action_ev[0].ev_chips, 0.0);
            assert_eq!(g.per_action_ev[1].action, "Call");
            assert!((g.per_action_ev[1].ev_chips - ev_call).abs() < 1e-9);
            assert_eq!(
                g.range_model_version.as_deref(),
                Some(ranges::COMBO_MODEL_VERSION)
            );
        }
        let (better, worse) = if ev_call > 0.0 {
            (&call, &fold)
        } else {
            (&fold, &call)
        };
        assert_eq!(better.ev_loss_chips, 0.0);
        assert_eq!(better.grade, Grade::Best);
        assert!((worse.ev_loss_chips - ev_call.abs()).abs() < 1e-9);
        assert!((worse.ev_loss_pot_share - ev_call.abs() / 70.0).abs() < 1e-9);
        assert_eq!(worse.grade, Grade::from_pot_share(ev_call.abs() / 70.0));
        assert!(worse.better_action.is_some());
        assert!(worse.reasons[0].contains("Cost"));
    }

    #[test]
    fn estimate_with_the_nuts_matches_hand_arithmetic() {
        // A royal flush the board cannot share: equity is exactly 1, so
        // EV(Call) = 1 * 100 - 30 = 70 chips and folding gives up all of it,
        // 70 / 70 of the pot: a Blunder costing 35.0 bb.
        let mut observation = river_facing_bet();
        observation.hole_cards = vec![c(Jack, Hearts), c(Ten, Hearts)];
        observation.board = vec![
            c(Ace, Hearts),
            c(King, Hearts),
            c(Queen, Hearts),
            c(Seven, Clubs),
            c(Two, Diamonds),
        ];
        let fold = graded(grade_decision(&decision(observation.clone(), Action::Fold)));
        assert_eq!(fold.per_action_ev[1].ev_chips, 70.0);
        assert_eq!(fold.ev_loss_chips, 70.0);
        assert_eq!(fold.ev_loss_pot_share, 1.0);
        assert_eq!(fold.grade, Grade::Blunder);
        assert_eq!(fold.reasons[0], "Folded. Cost 35.0 bb.");
        assert_eq!(
            fold.reasons[1],
            "Better: Call, worth 35.0 bb more (Estimate · equity vs price)."
        );
        assert_eq!(
            fold.reasons[2],
            "Calling needs 30% of the final pot; you have 100% against their likely hands."
        );
        assert_eq!(fold.reasons.len(), 3, "nothing beats the nuts");
        let call = graded(grade_decision(&decision(observation, Action::Call(30))));
        assert_eq!((call.grade, call.ev_loss_chips), (Grade::Best, 0.0));
        assert_eq!(call.better_action, None);
        assert_eq!(
            call.reasons[0],
            "Called. No cost against the best graded option."
        );
    }

    #[test]
    fn raises_facing_a_bet_are_not_graded_but_keep_equity() {
        let table = grade_table(&decision(river_facing_bet(), Action::Raise(90)));
        assert!(matches!(
            &table.outcome,
            GradeOutcome::NotGraded { reason } if reason.contains("raises")
        ));
        assert!(table.equity.is_some());
        let lines = panel_lines(Some(&table.outcome), table.equity.as_ref(), 2);
        assert!(lines[0].starts_with("Not graded"));
        assert!(lines[1].contains("The call needs"));
    }

    #[test]
    fn postflop_without_a_bet_is_not_graded() {
        let mut observation = river_facing_bet();
        observation.wager = 0;
        observation.seats[1].street_contribution = 0;
        observation.seats[1].hand_contribution = 20;
        observation.pot = 40;
        observation.history.pop();
        observation.public_history.pop();
        observation.revision = 5;
        observation.legal.can_check = true;
        observation.legal.call_amount = None;
        let check = decision(observation, Action::Check);
        assert_eq!(spot(&check), Spot::PostflopNoBet);
        let table = grade_table(&check);
        assert!(matches!(table.outcome, GradeOutcome::NotGraded { .. }));
        let lines = panel_lines(Some(&table.outcome), table.equity.as_ref(), 2);
        assert!(!lines[1].contains("call needs"));
    }

    fn numbers(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut current = String::new();
        for ch in text.chars().chain(std::iter::once(' ')) {
            if ch.is_ascii_digit() || (ch == '.' && !current.is_empty()) {
                current.push(ch);
            } else if !current.is_empty() {
                found.push(current.trim_end_matches('.').to_string());
                current.clear();
            }
        }
        found
    }

    #[test]
    fn reasons_use_only_numbers_from_computed_facts() {
        let observation = river_facing_bet();
        let report = equity::equity_report(&observation).unwrap();
        let mut allowed = vec![
            format!("{:.0}", (report.result.equity * 100.0).round()),
            format!(
                "{:.0}",
                (report.price.required_equity.unwrap() * 100.0).round()
            ),
            "30".to_string(),
        ];
        for (_, share) in report.result.beaten_by_categories().iter().take(3) {
            allowed.push(format!("{:.0}", (share * 100.0).round()));
        }
        for action in [Action::Fold, Action::Call(30)] {
            let g = graded(grade_decision(&decision(observation.clone(), action)));
            let mut facts = allowed.clone();
            facts.push(format_bb(g.ev_loss_chips / 2.0));
            for reason in &g.reasons {
                for number in numbers(reason) {
                    assert!(
                        facts.contains(&number),
                        "{number} in {reason:?} not in {facts:?}"
                    );
                }
            }
        }
        // Chart reasons carry no numbers at all except chip amounts actually bet.
        let chart = graded(grade_decision(&decision(
            preflop([c(Seven, Spades), c(Two, Hearts)], folds_to_button()),
            Action::Fold,
        )));
        for reason in &chart.reasons {
            assert!(numbers(reason).is_empty(), "{reason}");
        }
    }

    #[test]
    fn grades_are_deterministic() {
        let observation = river_facing_bet();
        let first = grade_table(&decision(observation.clone(), Action::Fold));
        let again = grade_table(&decision(observation, Action::Fold));
        assert_eq!(first, again);
        let mut multiway = river_facing_bet();
        multiway.seats.push(public_seat(2, 150, 0, 20));
        multiway.pot += 20;
        let first = grade_table(&decision(multiway.clone(), Action::Call(30)));
        assert_eq!(first, grade_table(&decision(multiway, Action::Call(30))));
    }

    #[test]
    fn grades_ignore_opponents_real_cards_and_the_deck() {
        use crate::trainer::{hero, storage::Settings, Session};
        let mut checked = 0;
        for seed in 0..60 {
            let mut session =
                Session::new_seeded_for_evaluation(Settings::default(), seed).unwrap();
            let mut target = None;
            for _ in 0..300 {
                if session.finished() {
                    break;
                }
                if session.view().to_act == Some(hero()) {
                    let observation = session.observation(hero()).unwrap();
                    if observation.phase != MultiwayPhase::Preflop
                        && observation.phase != MultiwayPhase::Flop
                    {
                        target = Some(observation);
                        break;
                    }
                    let action = observation.check_call();
                    session.submit(action).unwrap();
                    session.continue_hand();
                } else {
                    session.step_bot().unwrap();
                }
            }
            let Some(before) = target else { continue };
            let action = before.check_call();
            let original = grade_table(&decision(before.clone(), action));
            // Swap opponents' private cards. The grader's only input is the
            // frozen decision, so the undealt deck cannot reach it either.
            let mut opponents = session
                .hand
                .seats
                .iter_mut()
                .enumerate()
                .filter(|(index, _)| *index != hero().index())
                .filter_map(|(_, state)| state.as_mut())
                .collect::<Vec<_>>();
            let count = opponents.len();
            let held = opponents
                .iter()
                .map(|state| state.hole_cards.clone())
                .collect::<Vec<_>>();
            for (index, state) in opponents.iter_mut().enumerate() {
                state.hole_cards = held[(index + 1) % count].clone();
            }
            let after = session.observation(hero()).unwrap();
            assert_eq!(before, after);
            assert_eq!(original, grade_table(&decision(after, action)));
            checked += 1;
            if checked == 2 {
                break;
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn solver_evs_become_a_solver_grade() {
        let observation = river_facing_bet();
        let d = decision(observation.clone(), Action::Fold);
        let evs = SolverEvs {
            actions: vec![
                ActionEv {
                    action: "Fold".into(),
                    ev_chips: 0.0,
                },
                ActionEv {
                    action: "Call".into(),
                    ev_chips: 7.0,
                },
                ActionEv {
                    action: "All-in to 180".into(),
                    ev_chips: -20.0,
                },
            ],
            chosen: 0,
            best: 1,
            range_model_version: ranges::RANGE_MODEL_VERSION.into(),
        };
        let report = equity::equity_report(&observation).unwrap();
        let g = grade_from_solver(&d, &evs, Some(&report)).unwrap();
        assert_eq!(g.source, Source::Solver);
        assert_eq!(g.ev_loss_chips, 7.0);
        assert!((g.ev_loss_pot_share - 0.1).abs() < 1e-12);
        assert_eq!(g.grade, Grade::Wrong);
        assert_eq!(g.better_action.as_deref(), Some("Call"));
        assert_eq!(g.per_action_ev, evs.actions);
        assert_eq!(
            g.range_model_version.as_deref(),
            Some(ranges::RANGE_MODEL_VERSION)
        );
        assert_eq!(g.reasons[0], "Folded. Cost 3.5 bb.");
        assert!(g.reasons[1].starts_with("Better: Call, worth 3.5 bb more (Solver"));
        assert_eq!(
            g.headline(2),
            "! Wrong move   -3.5 bb   Solver · modeled ranges"
        );
    }

    /// Threshold calibration (LEARNING_PLAN.md section 8). Plays seeded hands
    /// with a `competent` heuristic bot in the hero seat and prints the tier
    /// distribution per source. Run in release:
    /// `cargo test --release --lib trainer::grader::tests::calibration -- --ignored --nocapture`
    /// `OPENFELT_CALIBRATION_HANDS` sets the hand count (default 2,000) and
    /// `OPENFELT_CALIBRATION_SOLVES` the number of river solves (default 40).
    #[test]
    #[ignore]
    fn calibration_tier_distribution_for_a_competent_bot() {
        use crate::trainer::{
            hero,
            policy::{Opponent, PolicySettings, Profile},
            storage::Settings,
            Session,
        };
        use std::collections::BTreeMap;
        let env = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let hands = env("OPENFELT_CALIBRATION_HANDS", 2_000);
        let mut solves_left = env("OPENFELT_CALIBRATION_SOLVES", 40);
        let competent = PolicySettings {
            profile: Profile::Competent,
            ..PolicySettings::default()
        };
        let mut tiers: BTreeMap<String, [u32; 5]> = BTreeMap::new();
        let mut not_graded: BTreeMap<String, u32> = BTreeMap::new();
        let mut solver_failures = 0;
        let mut tally = |source: String, grade: Grade| {
            tiers.entry(source).or_default()[grade as usize] += 1;
        };
        for seed in 0..hands {
            let settings = Settings::default();
            let mut session = Session::new_seeded_for_evaluation(settings.clone(), seed).unwrap();
            // Deterministic bots: every seat, hero included, is seeded.
            session.bots = (0..settings.seats)
                .map(|index| {
                    Opponent::new(seed * 31 + u64::from(index), settings.opponents.clone())
                })
                .collect();
            let mut hero_bot = Opponent::new(seed ^ 0xC0FFEE, competent.clone());
            for _ in 0..400 {
                if session.finished() {
                    break;
                }
                if session.view().to_act != Some(hero()) {
                    session.step_bot().unwrap();
                    continue;
                }
                let observation = session.observation(hero()).unwrap();
                let action = hero_bot.choose(&observation);
                let decision = session.submit(action).unwrap().clone();
                session.continue_hand();
                match grade_decision(&decision) {
                    GradeOutcome::Graded(g) => tally(
                        format!(
                            "{}/{}",
                            source_name(g.source),
                            chart_choice(&decision.accepted_action).to_lowercase()
                        ),
                        g.grade,
                    ),
                    GradeOutcome::NotGraded { reason } => {
                        *not_graded.entry(reason).or_default() += 1
                    }
                }
                if solves_left > 0 && solver_eligible(&decision) {
                    solves_left -= 1;
                    match solver_grade(&decision, &AtomicBool::new(false)) {
                        Ok((_, g)) => tally(
                            format!(
                                "solver/{}",
                                chart_choice(&decision.accepted_action).to_lowercase()
                            ),
                            g.grade,
                        ),
                        Err(_) => solver_failures += 1,
                    }
                }
            }
        }
        println!("Calibration: {hands} seeded six-handed hands, hero = competent bot");
        println!("source/action   total   best  correct  inacc  wrong  blunder  wrong-or-worse");
        println!("(action: fold; call = check, call or limp; raise = bet, raise or all-in)");
        for (source, counts) in &tiers {
            let total: u32 = counts.iter().sum();
            let bad = counts[3] + counts[4];
            println!(
                "{source:<15} {total:>6} {:>6} {:>8} {:>6} {:>6} {:>8}  {:>5.1}%",
                counts[0],
                counts[1],
                counts[2],
                counts[3],
                counts[4],
                100.0 * f64::from(bad) / f64::from(total.max(1))
            );
        }
        println!("solver failures (not converged or unsupported): {solver_failures}");
        for (reason, count) in &not_graded {
            println!("not graded {count:>6}: {reason}");
        }
    }

    fn source_name(source: Source) -> &'static str {
        match source {
            Source::Chart => "chart",
            Source::Estimate => "estimate",
            Source::Solver => "solver",
        }
    }

    #[test]
    fn panel_lines_fit_eighty_columns() {
        let summary = EquitySummary {
            equity: 0.344,
            required: Some(0.29),
            beaten_by: vec![
                (HandRank::StraightFlush, 0.004),
                (HandRank::FourOfAKind, 0.14),
                (HandRank::ThreeOfAKind, 0.21),
            ],
            river: false,
        };
        let graded = GradeOutcome::Graded(
            GradedDecision::from_ev_loss(Source::Estimate, 40.0, 400).unwrap(),
        );
        let lines = panel_lines(Some(&graded), Some(&summary), 2);
        assert_eq!(
            lines,
            [
                "! Wrong move   -20.0 bb   Estimate · equity vs price",
                "Estimate: you win 34% against their likely hands. The call needs 29%.",
                "Beats you by the river: straight flush <1% · four of a kind 14%",
            ]
            .map(String::from)
        );
        for line in &lines {
            assert!(line.chars().count() <= PANEL_WIDTH, "{line}");
        }
        for reason in [
            "you already entered the pot; chart covers first action only",
            "facing more than one raise; chart covers a single open only",
            "limpers before you; chart covers a single open raise only",
            "raises are not graded; the estimate cannot value them",
            "no bet to call; only the heads-up river solver grades this",
        ] {
            let line = headline(
                &GradeOutcome::NotGraded {
                    reason: reason.into(),
                },
                2,
            );
            assert!(line.chars().count() <= PANEL_WIDTH, "{line}");
        }
        assert_eq!(panel_lines(None, None, 2), ["Grading...".to_string()]);
    }
}
