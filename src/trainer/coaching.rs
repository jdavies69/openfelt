//! Deterministic teaching rules built only from a frozen pre-decision observation.
//! These are reviewed heuristics, not equity, EV, or solver output.
use super::chart::{self, HandClass};
use super::facts::{Decision, Feedback, Observation};
use super::vs_open::{self, Response};
use crate::bot::draws::detect_draws;
use crate::game::{
    actions::Action,
    deck::{Card, Rank},
    hand::{evaluate_hand, HandRank},
    multiway::MultiwayPhase,
    seat::SeatId,
    table::HandParticipation,
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TablePosition {
    Early,
    Middle,
    Late,
    SmallBlind,
    BigBlind,
}

pub fn table_position(o: &Observation) -> TablePosition {
    if o.actor == o.button {
        return TablePosition::Late;
    }
    if o.actor == o.small_blind {
        return TablePosition::SmallBlind;
    }
    if o.actor == o.big_blind {
        return TablePosition::BigBlind;
    }
    let active: Vec<_> = o
        .seats
        .iter()
        // Folded seats retain the position structure from the start of the hand.
        .filter(|s| s.participation != HandParticipation::NotDealt)
        .map(|s| s.seat)
        .collect();
    let button_index = active.iter().position(|s| *s == o.button).unwrap_or(0);
    let actor_index = active.iter().position(|s| *s == o.actor).unwrap_or(0);
    let distance_to_button = (button_index + active.len() - actor_index) % active.len();
    if distance_to_button <= 1 {
        TablePosition::Late
    } else {
        let early_from = match active.len() {
            0..=5 => 2,
            6 => 3,
            7..=8 => 4,
            _ => 5,
        };
        if distance_to_button >= early_from {
            TablePosition::Early
        } else {
            TablePosition::Middle
        }
    }
}

/// The baseline-chart seat for an unopened-pot decision, or `None` for the big
/// blind, which never opens an unopened pot. The button (including the heads-up
/// button, which also posts the small blind) maps to BTN; the small blind to SB;
/// other seats by distance from the button (one seat before it is CO, two is
/// HJ, and three or more is UTG, so tables larger than six use the UTG range
/// for every early seat).
pub fn chart_position(o: &Observation) -> Option<chart::Position> {
    chart_position_of(o, o.actor)
}

/// [`chart_position`] for any seat at the table, such as the player who
/// opened the pot.
pub fn chart_position_of(o: &Observation, seat: SeatId) -> Option<chart::Position> {
    if seat == o.button {
        return Some(chart::Position::Btn);
    }
    if seat == o.small_blind {
        return Some(chart::Position::Sb);
    }
    if seat == o.big_blind {
        return None;
    }
    let active: Vec<_> = o
        .seats
        .iter()
        .filter(|s| s.participation != HandParticipation::NotDealt)
        .map(|s| s.seat)
        .collect();
    let button_index = active.iter().position(|s| *s == o.button).unwrap_or(0);
    let actor_index = active.iter().position(|s| *s == seat).unwrap_or(0);
    let distance_to_button = (button_index + active.len() - actor_index) % active.len().max(1);
    Some(match distance_to_button {
        0 => chart::Position::Btn,
        1 => chart::Position::Co,
        2 => chart::Position::Hj,
        _ => chart::Position::Utg,
    })
}

/// Starting-hand bands used for preflop spots neither chart covers (limpers,
/// several raises, large opens) and for the big blind in an unopened pot.
/// Unopened-pot advice reads the baseline chart in [`chart`], and a single
/// standard open reads [`vs_open`], so the coach, the grader and the drills
/// agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreflopBand {
    Fold,
    LateOpen,
    Open,
    Strong,
    Premium,
}

pub fn preflop_band(o: &Observation) -> PreflopBand {
    let a = o.hole_cards[0];
    let b = o.hole_cards[1];
    let hi = (a.rank as u8).max(b.rank as u8);
    let lo = (a.rank as u8).min(b.rank as u8);
    let pair = a.rank == b.rank;
    let suited = a.suit == b.suit;
    let gap = hi.saturating_sub(lo);
    if pair && hi >= Rank::Ten as u8 || hi == Rank::Ace as u8 && lo >= Rank::Queen as u8 {
        PreflopBand::Premium
    } else if pair && hi >= Rank::Seven as u8
        || hi >= Rank::Queen as u8 && lo >= Rank::Ten as u8
        || hi == Rank::Ace as u8 && suited && lo >= Rank::Ten as u8
    {
        PreflopBand::Strong
    } else if pair
        || hi == Rank::Ace as u8 && lo >= Rank::Ten as u8
        || suited && hi >= Rank::Ten as u8 && lo >= Rank::Nine as u8
    {
        PreflopBand::Open
    } else if hi == Rank::Ace as u8 && suited
        || suited && hi >= Rank::Seven as u8 && gap <= 2
        || hi == Rank::King as u8 && lo >= Rank::Nine as u8
    {
        PreflopBand::LateOpen
    } else {
        PreflopBand::Fold
    }
}

fn action_kind(a: &Action) -> &'static str {
    match a {
        Action::Fold => "fold",
        Action::Check => "check",
        Action::Call(_) => "call",
        Action::Bet(_) | Action::Raise(_) => "raise",
        Action::AllIn(_) => "all-in",
    }
}
fn has_prior_raise(o: &Observation) -> bool {
    o.history
        .iter()
        .any(|(_, a)| matches!(a, Action::Raise(_) | Action::AllIn(_)))
}
fn has_prior_limp(o: &Observation) -> bool {
    o.history.iter().any(|(_, a)| matches!(a, Action::Call(_)))
}
fn price_description(d: &Decision) -> &'static str {
    if d.facts.call_cost == 0 {
        "no additional call"
    } else if d.facts.call_cost.saturating_mul(4) <= d.facts.contestable_pot_after_call {
        "a relatively small call"
    } else {
        "a material call"
    }
}
fn stack_description(d: &Decision) -> &'static str {
    let shortest = d
        .facts
        .effective_remaining_by_opponent
        .iter()
        .map(|(_, s)| *s)
        .min()
        .unwrap_or(0);
    if shortest <= d.observation.big_blind_chips.saturating_mul(12) {
        "short effective stacks"
    } else {
        "room for later betting"
    }
}

pub fn feedback(d: &Decision) -> Feedback {
    if d.observation.phase != MultiwayPhase::Preflop {
        return postflop_feedback(d);
    }
    let o = &d.observation;
    let band = preflop_band(o);
    let raised = has_prior_raise(o);
    let limped = !raised && has_prior_limp(o);
    let action = action_kind(&d.accepted_action);
    let facing_open = vs_open::facing_open(o).ok();
    let (assessment, concept, explanation, alternative) = if let Some(spot) = facing_open {
        facing_open_feedback(d, spot)
    } else if raised {
        match (band, action) {
            (PreflopBand::Premium, "raise" | "all-in") => ("reasonable", "Preflop facing a raise", "This hand is in the trainer's strongest starting band. Re-raising can build the pot with a strong holding; stack depth and the raiser's range still matter.".into(), Some("check_call".into())),
            (PreflopBand::Fold | PreflopBand::LateOpen, "fold") => ("reasonable", "Preflop facing a raise", "This hand is outside the trainer's continue range against prior aggression. Folding avoids paying with a hand that is often dominated.".into(), None),
            (PreflopBand::Fold, "call" | "raise" | "all-in") => ("reconsider", "Preflop facing a raise", "This hand is in the trainer's weakest band. Continuing needs a specific read this local heuristic does not have.".into(), Some("fold".into())),
            _ => ("uncertain", "Preflop facing a raise", format!("This spot can be close against prior aggression with {} and {}. The raiser's range can change the choice.", price_description(d), stack_description(d)), Some("fold".into())),
        }
    } else if limped {
        match (band, action) {
            (PreflopBand::Strong | PreflopBand::Premium, "raise") => ("reasonable", "Preflop after limpers", format!("This strong starting band can raise over limpers for value. {} affects how readily stacks may become committed.",stack_description(d)), Some("check_call".into())),
            (PreflopBand::Fold, "call" | "raise" | "all-in") => ("reconsider", "Preflop after limpers", format!("Limped action does not make the weakest starting band automatically playable, even with {}.",price_description(d)), Some("fold".into())),
            _ => ("uncertain", "Preflop after limpers", format!("Prior callers mean this is not an unopened pot. Weigh position, {}, and {} before adding chips.",price_description(d),stack_description(d)), Some("fold".into())),
        }
    } else {
        // Unopened pot: the baseline chart decides, except for the big blind,
        // which the chart does not cover and keeps the older band rule.
        let class = HandClass::from_cards(o.hole_cards[0], o.hole_cards[1]);
        let (in_range, position, guide, reason) = match chart_position(o) {
            Some(seat) => (
                chart::category(seat, class).raises(),
                seat.phrase(),
                "the baseline opening chart",
                format!(" {}", chart::reason(seat, class)),
            ),
            None => (
                band >= PreflopBand::LateOpen,
                "the big blind",
                "the local guide",
                String::new(),
            ),
        };
        match (in_range, action) {
            (true, "raise") => ("reasonable", "Preflop position-aware opening", format!("Raising is a reasonable way to enter an unopened pot with this hand from {position}. {} favors playing it for a raise.{reason}", capitalize(guide)), None),
            (false, "fold") => ("reasonable", "Preflop position-aware opening", format!("Folding saves chips with a hand {guide} folds from {position}. You can play more hands when fewer players remain behind you.{reason}"), None),
            (false, "call" | "raise" | "all-in") => ("reconsider", "Preflop position-aware opening", format!("Consider folding: {guide} treats this hand as too weak to enter from {position}. A specific read on your opponents could change that advice.{reason}"), Some("fold".into())),
            _ => ("uncertain", "Preflop position-aware opening", format!("Consider raising: {guide} includes this hand among those to open from {position}. It cannot confidently judge your {action} without knowing your opponents."), if o.legal.min_raise_to.is_some(){Some("raise".into())}else{None}),
        }
    };
    let basis = if facing_open.is_some() {
        "OpenFelt baseline chart for facing one standard open raise, six-handed, hundred big blinds; a reviewed teaching baseline, not a computation."
    } else if !raised && !limped && chart_position(o).is_some() {
        "OpenFelt baseline opening chart for six-handed, hundred big blind, unopened pots; a reviewed teaching baseline, not a computation."
    } else {
        "Agent-reviewed deterministic starting-hand bands; not a numerical strength calculation."
    };
    Feedback {
        version: 1,
        hand_id: o.hand_id,
        revision: o.revision,
        assessment: assessment.into(),
        explanation,
        concept: concept.into(),
        assumptions: vec![
            basis.into(),
            "Opponent ranges and table-specific reads are unknown.".into(),
        ],
        evidence_basis: "heuristic".into(),
        alternative_action: alternative,
        graded: None,
    }
}

/// Coaching for a decision facing one standard open, read from the vs-open
/// chart so it agrees with the grade and the facing-raise drill. The chart's
/// choice is "reasonable". Continuing with a hand the chart folds, or folding a
/// hand the chart re-raises, is "reconsider". Folding a hand the chart calls,
/// and mixing up Call and Re-raise, is "uncertain".
fn facing_open_feedback(
    d: &Decision,
    spot: vs_open::Spot,
) -> (&'static str, &'static str, String, Option<String>) {
    let o = &d.observation;
    let class = HandClass::from_cards(o.hole_cards[0], o.hole_cards[1]);
    let correct = vs_open::response(spot, class);
    let chosen = Response::from_action(&d.accepted_action, o.wager);
    let context = format!(
        "{} against a raise from {}",
        spot.hero().at(),
        spot.opener().phrase()
    );
    let reason = vs_open::reason(spot, class);
    let guide = "the baseline facing-a-raise chart";
    let alternative = match correct {
        Response::Fold => alt_fold(o),
        Response::Call => Some("check_call".into()),
        Response::Reraise => alt_raise(o).or_else(|| Some("check_call".into())),
    };
    let verb = |r: Response| match r {
        Response::Reraise => "re-raises",
        Response::Call => "calls",
        Response::Fold => "folds",
    };
    let (assessment, explanation) = if chosen == correct {
        let doing = match chosen {
            Response::Reraise => "Re-raising",
            Response::Call => "Calling",
            Response::Fold => "Folding",
        };
        (
            "reasonable",
            format!("{doing} matches {guide} with this hand {context}. {reason}"),
        )
    } else if correct == Response::Fold {
        (
            "reconsider",
            format!("Consider folding: {guide} folds this hand {context}. {reason}"),
        )
    } else if chosen == Response::Fold && correct == Response::Reraise {
        (
            "reconsider",
            format!("Consider re-raising: {guide} re-raises this hand {context}. {reason}"),
        )
    } else {
        (
            "uncertain",
            format!(
                "{} {} this hand {context}, though reads on the opener can change that. {reason}",
                capitalize(guide),
                verb(correct)
            ),
        )
    };
    let alternative = if chosen == correct { None } else { alternative };
    (
        assessment,
        "Preflop facing a raise",
        explanation,
        alternative,
    )
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn postflop_feedback(d: &Decision) -> Feedback {
    let o = &d.observation;
    let rank = evaluate_hand(&o.hole_cards, &o.board).rank;
    let draws = detect_draws(&o.hole_cards, &o.board);
    let made = made_label(rank);
    let draw = draw_label(draws.flush_draw, draws.oesd, draws.gutshot);
    let texture = board_texture(&o.board);
    let place = if matches!(table_position(o), TablePosition::Late) {
        "later position"
    } else {
        "with players still to act"
    };
    let price = price_description(d);
    let strong = rank >= HandRank::TwoPair;
    let paired = rank >= HandRank::Pair;
    let live_draw = draws.flush_draw || draws.oesd;
    let action = action_kind(&d.accepted_action);
    let (assessment, concept, explanation, alternative) = match action {
        "raise" | "all-in" if strong => (
            "reasonable",
            "Postflop: value betting",
            format!(
                "Betting {made} can ask worse hands to continue for value. {texture} You are {place}. Unknown ranges can still change whether this is the size or the line to choose."
            ),
            Some("check_call".into()),
        ),
        "raise" | "all-in" if !paired && !live_draw => (
            "reconsider",
            "Postflop: betting purpose",
            format!(
                "Betting {made} with {draw} needs a better hand that can fold. This heuristic cannot see that target. {texture}"
            ),
            Some("check_call".into()),
        ),
        "raise" | "all-in" => (
            "uncertain",
            "Postflop: betting purpose",
            format!(
                "A bet with {made} and {draw} can be value, a bluff, or both. {price} {texture} Name the hands that continue or fold before treating one purpose as established."
            ),
            Some("check_call".into()),
        ),
        "call" if strong => (
            "reasonable",
            "Postflop calling price",
            format!(
                "Calling with {made} continues with a strong shown hand and {price}. A raise is a separate value plan, not required by this rule."
            ),
            alt_raise(o),
        ),
        "call" if !paired && !live_draw && d.facts.call_cost > 0 => (
            "reconsider",
            "Postflop calling price",
            format!(
                "Calling with {made} and {draw} pays {price}. {texture} Continuing needs a reason this heuristic does not have."
            ),
            alt_fold(o),
        ),
        "call" => (
            "uncertain",
            "Postflop calling price",
            format!(
                "The call uses {price} with {made} and {draw}. {texture} Whether that price is attractive depends on ranges and future action, which this rule does not score."
            ),
            alt_fold(o).or_else(|| alt_raise(o)),
        ),
        "check" if strong => (
            "uncertain",
            "Postflop: value betting",
            format!(
                "Checking {made} can trap or miss a value bet. Both can be defensible {place}. {texture}"
            ),
            alt_raise(o),
        ),
        "check" => (
            "reasonable",
            "Postflop: free continuation",
            format!(
                "Checking adds no chips with {made} and {draw}. {texture} Reassess after later players act."
            ),
            alt_raise(o),
        ),
        _ if strong => (
            "reconsider",
            "Postflop: folding",
            format!(
                "Folding {made} gives up this pot. A continue was available. {texture} Future cards stay out of this review."
            ),
            Some("check_call".into()),
        ),
        _ if d.facts.call_cost > 0 && !paired && !live_draw => (
            "reasonable",
            "Postflop: folding",
            format!(
                "Folding {made} with {draw} avoids {price}. {texture} Future cards stay out of this review."
            ),
            Some("check_call".into()),
        ),
        _ => (
            "uncertain",
            "Postflop: folding",
            format!(
                "Folding preserves the remaining stack with {made} and {draw}. {texture} This rule does not prove the fold is required."
            ),
            Some("check_call".into()),
        ),
    };
    Feedback {
        version: 1,
        hand_id: o.hand_id,
        revision: o.revision,
        assessment: assessment.into(),
        explanation,
        concept: concept.into(),
        assumptions: vec![
            "Made-hand category and draw labels use only your cards and the current board.".into(),
            "No opponent range, future card, or numeric chance of winning is evaluated.".into(),
        ],
        evidence_basis: "heuristic".into(),
        alternative_action: alternative,
        graded: None,
    }
}

fn made_label(rank: HandRank) -> &'static str {
    match rank {
        HandRank::HighCard => "a high-card hand",
        HandRank::Pair => "one pair",
        HandRank::TwoPair => "two pair",
        HandRank::ThreeOfAKind => "three of a kind",
        HandRank::Straight => "a straight",
        HandRank::Flush => "a flush",
        HandRank::FullHouse => "a full house",
        HandRank::FourOfAKind => "four of a kind",
        HandRank::StraightFlush => "a straight flush",
    }
}

fn draw_label(flush: bool, open_ended: bool, gutshot: bool) -> &'static str {
    match (flush, open_ended, gutshot) {
        (true, true, _) | (true, _, true) => "a flush draw and a straight draw",
        (true, false, false) => "a flush draw",
        (false, true, _) => "an open-ended straight draw",
        (false, false, true) => "a gutshot straight draw",
        (false, false, false) => "no flush or open-ended straight draw",
    }
}

fn board_texture(board: &[Card]) -> &'static str {
    if board.len() < 3 {
        return "The board is not complete.";
    }
    let mut ranks = BTreeMap::new();
    let mut suits = BTreeMap::new();
    for card in board {
        *ranks.entry(card.rank).or_insert(0u8) += 1;
        *suits.entry(card.suit.symbol()).or_insert(0u8) += 1;
    }
    let paired = ranks.values().any(|count| *count >= 2);
    let suited = suits.values().any(|count| *count >= 3);
    match (paired, suited) {
        (true, true) => "The public board is paired and has several cards of one suit.",
        (true, false) => "The public board is paired.",
        (false, true) => "The public board has several cards of one suit.",
        (false, false) => "The public board is unpaired.",
    }
}

fn alt_fold(o: &Observation) -> Option<String> {
    o.legal.can_fold.then(|| "fold".into())
}

fn alt_raise(o: &Observation) -> Option<String> {
    (o.legal.min_raise_to.is_some() || o.legal.min_bet_to.is_some()).then(|| "raise".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        game::{
            deck::{Card, Rank, Suit},
            seat::SeatId,
        },
        trainer::{hero, storage::Settings, Session},
    };
    fn decision() -> Decision {
        let mut s = Session::new(Settings::default()).unwrap();
        while s.view().to_act != Some(hero()) {
            s.step_bot().unwrap();
        }
        let action = s.observation(hero()).unwrap().check_call();
        s.submit(action).unwrap().clone()
    }
    #[test]
    fn six_max_positions_keep_original_structure_after_folds() {
        let mut d = decision();
        let o = &mut d.observation;
        o.button = SeatId::new(0).unwrap();
        o.small_blind = SeatId::new(1).unwrap();
        o.big_blind = SeatId::new(2).unwrap();
        o.actor = SeatId::new(3).unwrap();
        o.seats[4].participation = HandParticipation::Folded;
        assert_eq!(table_position(o), TablePosition::Early);
        o.actor = SeatId::new(5).unwrap();
        assert_eq!(table_position(o), TablePosition::Late);
    }
    #[test]
    fn heads_up_button_small_blind_uses_late_opening_position() {
        let mut d = decision();
        d.observation.seats.truncate(2);
        d.observation.actor = SeatId::new(0).unwrap();
        d.observation.button = d.observation.actor;
        d.observation.small_blind = d.observation.actor;
        d.observation.big_blind = SeatId::new(1).unwrap();
        assert_eq!(table_position(&d.observation), TablePosition::Late);
    }
    #[test]
    fn guidance_changes_with_hand_position_and_prior_action() {
        let mut d = decision();
        d.observation.history.clear();
        d.observation.actor = d.observation.button;
        d.accepted_action = Action::Raise(d.observation.legal.min_raise_to.unwrap_or(6));
        d.observation.hole_cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ];
        let late = feedback(&d);
        assert_eq!(late.assessment, "reasonable");
        d.observation.actor = SeatId::new(3).unwrap();
        d.observation.hole_cards = vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ];
        let early = feedback(&d);
        assert_eq!(early.assessment, "reconsider");
        assert_ne!(late.explanation, early.explanation);
        d.observation
            .history
            .push((SeatId::new(4).unwrap(), Action::Raise(8)));
        assert_eq!(feedback(&d).concept, "Preflop facing a raise");
        d.observation.history = vec![(SeatId::new(4).unwrap(), Action::Call(2))];
        assert_eq!(feedback(&d).concept, "Preflop after limpers");
    }
    #[test]
    fn unopened_pot_coaching_agrees_with_the_baseline_chart() {
        use crate::trainer::provider::validate_feedback;
        let mut d = decision();
        let o = &mut d.observation;
        o.history.clear();
        o.button = SeatId::new(0).unwrap();
        o.small_blind = SeatId::new(1).unwrap();
        o.big_blind = SeatId::new(2).unwrap();
        let seats = [
            (3, chart::Position::Utg),
            (4, chart::Position::Hj),
            (5, chart::Position::Co),
            (0, chart::Position::Btn),
            (1, chart::Position::Sb),
        ];
        let raise = Action::Raise(d.observation.legal.min_raise_to.unwrap_or(6));
        for (seat, position) in seats {
            d.observation.actor = SeatId::new(seat).unwrap();
            assert_eq!(chart_position(&d.observation), Some(position));
            for class in HandClass::all() {
                let suit = |first: bool| match (class.kind, first) {
                    (chart::HandKind::Suited, _) | (_, true) => Suit::Spades,
                    _ => Suit::Hearts,
                };
                d.observation.hole_cards = vec![
                    Card::new(class.hi, suit(true)),
                    Card::new(class.lo, suit(false)),
                ];
                let opens = chart::category(position, class).raises();
                d.accepted_action = raise;
                let f = feedback(&d);
                let expected = if opens { "reasonable" } else { "reconsider" };
                assert_eq!(f.assessment, expected, "{class} from {}", position.short());
                assert!(validate_feedback(&f, &d).is_ok(), "{}", f.explanation);
                d.accepted_action = Action::Fold;
                let f = feedback(&d);
                let expected = if opens { "uncertain" } else { "reasonable" };
                assert_eq!(f.assessment, expected, "{class} fold {}", position.short());
                assert!(validate_feedback(&f, &d).is_ok(), "{}", f.explanation);
            }
        }
        d.observation.actor = SeatId::new(2).unwrap();
        assert_eq!(chart_position(&d.observation), None);
    }
    #[test]
    fn facing_one_open_coaching_agrees_with_the_vs_open_chart() {
        use crate::trainer::provider::validate_feedback;
        use vs_open::{Hero, Spot};
        let mut d = decision();
        let o = &mut d.observation;
        o.button = SeatId::new(0).unwrap();
        o.small_blind = SeatId::new(1).unwrap();
        o.big_blind = SeatId::new(2).unwrap();
        o.big_blind_chips = 2;
        o.legal.can_fold = true;
        o.legal.min_raise_to = Some(12);
        // Preflop acting order: UTG, HJ, CO, BTN, SB, BB.
        let order = [3u8, 4, 5, 0, 1, 2];
        let seat_of = |index: usize| SeatId::new(order[index]).unwrap();
        for spot in Spot::all() {
            let opener = spot.opener() as usize;
            let hero = spot.hero() as usize + 1;
            let mut history: Vec<_> = (0..opener).map(|i| (seat_of(i), Action::Fold)).collect();
            history.push((seat_of(opener), Action::Raise(6)));
            history.extend((opener + 1..hero).map(|i| (seat_of(i), Action::Fold)));
            d.observation.history = history;
            d.observation.actor = seat_of(hero);
            d.observation.wager = 6;
            assert_eq!(vs_open::facing_open(&d.observation), Ok(spot));
            for class in HandClass::all() {
                let suit = |first: bool| match (class.kind, first) {
                    (chart::HandKind::Suited, _) | (_, true) => Suit::Spades,
                    _ => Suit::Hearts,
                };
                d.observation.hole_cards = vec![
                    Card::new(class.hi, suit(true)),
                    Card::new(class.lo, suit(false)),
                ];
                let correct = vs_open::response(spot, class);
                for (action, chosen) in [
                    (Action::Raise(18), Response::Reraise),
                    (Action::Call(6), Response::Call),
                    (Action::Fold, Response::Fold),
                ] {
                    d.accepted_action = action;
                    let f = feedback(&d);
                    let expected = if chosen == correct {
                        "reasonable"
                    } else if correct == Response::Fold
                        || (chosen == Response::Fold && correct == Response::Reraise)
                    {
                        "reconsider"
                    } else {
                        "uncertain"
                    };
                    assert_eq!(
                        f.assessment,
                        expected,
                        "{class} {chosen:?} {}",
                        spot.title()
                    );
                    assert_eq!(f.concept, "Preflop facing a raise");
                    assert_eq!(f.alternative_action.is_none(), chosen == correct);
                    assert!(validate_feedback(&f, &d).is_ok(), "{}", f.explanation);
                }
            }
        }
        // A large open falls back to the older band rule, unchanged.
        let hero = Hero::Btn as usize + 1;
        d.observation.history = vec![(seat_of(0), Action::Raise(30))];
        d.observation
            .history
            .extend((1..hero).map(|i| (seat_of(i), Action::Fold)));
        d.observation.actor = seat_of(hero);
        assert!(vs_open::facing_open(&d.observation).is_err());
        d.observation.hole_cards = vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ];
        d.accepted_action = Action::Call(30);
        let f = feedback(&d);
        assert_eq!(f.assessment, "reconsider");
        assert!(f.explanation.contains("weakest band"));
    }
    #[test]
    fn postflop_guidance_uses_made_hand_draw_and_price_without_invented_numbers() {
        use crate::trainer::provider::validate_feedback;
        let mut d = decision();
        d.observation.phase = MultiwayPhase::Flop;
        d.observation.history.clear();
        d.observation.board = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
        ];
        d.observation.hole_cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
        ];
        d.observation.legal.can_check = true;
        d.observation.legal.can_fold = false;
        d.observation.legal.call_amount = None;
        d.observation.legal.min_bet_to = Some(2);
        d.accepted_action = Action::Bet(6);
        d.facts = super::super::facts::Facts::calculate(&d.observation);
        let value = feedback(&d);
        assert_eq!(value.assessment, "reasonable");
        assert_eq!(value.concept, "Postflop: value betting");
        assert!(value.explanation.contains("three of a kind"));
        validate_feedback(&value, &d).unwrap();

        d.observation.board = vec![
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Three, Suit::Clubs),
        ];
        d.observation.hole_cards = vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ];
        d.facts = super::super::facts::Facts::calculate(&d.observation);
        let air = feedback(&d);
        assert_eq!(air.assessment, "reconsider");
        assert_ne!(air.explanation, value.explanation);
        assert!(air.explanation.contains("high-card"));
        validate_feedback(&air, &d).unwrap();

        d.observation.legal.can_check = false;
        d.observation.legal.can_fold = true;
        d.observation.legal.call_amount = Some(20);
        d.observation.legal.min_bet_to = None;
        d.accepted_action = Action::Fold;
        d.facts = super::super::facts::Facts::calculate(&d.observation);
        let folded = feedback(&d);
        assert_eq!(folded.assessment, "reasonable");
        assert!(folded.explanation.contains("no flush"));
        for text in [&value.explanation, &air.explanation, &folded.explanation] {
            assert!(!text.chars().any(|c| c.is_ascii_digit()));
            assert!(!text.to_lowercase().contains("equity"));
        }
    }
}
