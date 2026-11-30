//! Explainable public-history range assumptions.
//!
//! These weights are a bounded teaching heuristic. They are not calibrated
//! posteriors and never inspect an opponent's cards or condition an opponent
//! range on the hero's private cards.
//!
//! Two views share one weighting function:
//! - [`ranges`] builds the river solver's range strings for exactly two players.
//! - [`opponent_combos`] builds weighted concrete combinations for any street
//!   and any number of active players, for equity estimates.
//!
//! Both weight a combination by a position prior times one likelihood per
//! public action the seat took. Each action is scored only against the board
//! visible on that action's street, using one likelihood function.
//! The solver view counts actions on completed streets only, because the river
//! solver replays the current street's actions itself. The combination view
//! also counts the current street's actions, so a bet the hero faces right now
//! narrows the opponent's range for equity and grading.

use super::facts::{Decision, Observation, PublicAction};
use crate::game::{
    actions::Action,
    deck::{Card, Rank, Suit},
    hand::evaluate_hand,
    multiway::MultiwayPhase,
    seat::SeatId,
    table::HandParticipation,
};

pub const RANGE_MODEL_VERSION: &str = "public-action-heuristic-v1";

/// Version of the any-street combination model returned by [`opponent_combos`].
/// It reuses the river weights unchanged and adds card removal for the hero.
/// `-v2` adds the current street's public actions (`-v1` ignored them).
pub const COMBO_MODEL_VERSION: &str = "public-action-heuristic-combos-v2";

/// Smallest weight any board-compatible combination keeps, relative to the
/// heaviest one. No holding is ever ruled out by the heuristic alone.
const WEIGHT_FLOOR: f64 = 0.000_1;

/// One concrete opponent holding and its relative weight in `(0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeightedCombo {
    pub cards: [Card; 2],
    pub weight: f64,
}

/// The modeled holdings of one live opponent at a decision.
#[derive(Debug, Clone, PartialEq)]
pub struct OpponentCombos {
    pub seat: SeatId,
    /// True when this seat acts last postflop among the players still in.
    pub in_position: bool,
    /// Combinations that conflict with neither the board nor the hero's cards.
    pub combos: Vec<WeightedCombo>,
    pub model_version: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRanges {
    pub oop: String,
    pub ip: String,
    pub oop_seat: SeatId,
    pub ip_seat: SeatId,
    pub model_version: String,
    pub assumptions: Vec<String>,
}

/// Builds full, positive weighted ranges in `[OOP, IP]` seat order using only
/// public positions, the public board, and actions before the river.
pub fn ranges(decision: &Decision) -> Result<LiveRanges, String> {
    ranges_from_observation(&decision.observation)
}

fn ranges_from_observation(observation: &Observation) -> Result<LiveRanges, String> {
    if observation.phase != MultiwayPhase::River || observation.board.len() != 5 {
        return Err("Live solver ranges require a five-card river decision".into());
    }
    if observation.public_history.is_empty() {
        return Err("Live solver ranges require street-aware public action history".into());
    }
    let active = active_seats(observation);
    if active.len() != 2 {
        return Err("Live solver ranges require exactly two active players".into());
    }
    // Postflop action begins clockwise after the button. With two players left,
    // the later of those two positions is IP even when the button has folded.
    let ip_seat = last_to_act(observation, &active);
    let oop_seat = active
        .iter()
        .copied()
        .find(|seat| *seat != ip_seat)
        .expect("two distinct active seats");

    let (oop, oop_examples) = weighted_range(observation, oop_seat, false);
    let (ip, ip_examples) = weighted_range(observation, ip_seat, true);
    Ok(LiveRanges {
        oop,
        ip,
        oop_seat,
        ip_seat,
        model_version: RANGE_MODEL_VERSION.into(),
        assumptions: vec![
            format!("Range model: {RANGE_MODEL_VERSION}."),
            "Ranges use a broad positive preflop position prior and public actions through the turn only.".into(),
            "Action likelihood uses only cards public on that action's street; river action is replayed by the solver.".into(),
            "Weights are an explainable teaching heuristic, not a calibrated posterior or GTO range.".into(),
            "Opponent weights do not use the hero's private cards; the final public river board removes impossible combinations.".into(),
            format!("OOP highest-weight examples: {}.", oop_examples.join(", ")),
            format!("IP highest-weight examples: {}.", ip_examples.join(", ")),
        ],
    })
}

/// Weighted concrete holdings for one live opponent, on any street and with
/// any number of active players.
///
/// Only public information is read: positions, the public board and the
/// street-tagged public action history. The hero's own cards are used for card
/// removal only. Weights are normalized against the heaviest board-compatible
/// combination before hero cards are removed, so changing the hero's cards
/// never changes the weight of a combination that remains possible.
pub fn opponent_combos(observation: &Observation, seat: SeatId) -> Result<OpponentCombos, String> {
    let visible = match observation.phase {
        MultiwayPhase::Preflop => 0,
        MultiwayPhase::Flop => 3,
        MultiwayPhase::Turn => 4,
        MultiwayPhase::River => 5,
        MultiwayPhase::Showdown | MultiwayPhase::HandComplete => {
            return Err("Opponent ranges need a decision before showdown".into())
        }
    };
    if observation.board.len() != visible {
        return Err("The public board does not match the decision street".into());
    }
    if observation.hole_cards.len() != 2 {
        return Err("The hero must hold exactly two cards".into());
    }
    if observation.public_history.is_empty() && !observation.history.is_empty() {
        return Err("Opponent ranges require street-aware public action history".into());
    }
    if seat == observation.actor {
        return Err("The hero is not an opponent".into());
    }
    let active = active_seats(observation);
    if !active.contains(&seat) {
        return Err("Opponent ranges are only modeled for players still in the hand".into());
    }
    let in_position = last_to_act(observation, &active) == seat;
    let weighted = raw_weights(observation, seat, in_position, Streets::ThroughCurrent);
    let maximum = maximum_weight(&weighted);
    let combos = weighted
        .into_iter()
        .filter(|(cards, _)| {
            !observation.hole_cards.contains(&cards[0])
                && !observation.hole_cards.contains(&cards[1])
        })
        .map(|(cards, weight)| WeightedCombo {
            cards,
            weight: (weight / maximum).clamp(WEIGHT_FLOOR, 1.0),
        })
        .collect();
    Ok(OpponentCombos {
        seat,
        in_position,
        combos,
        model_version: COMBO_MODEL_VERSION,
    })
}

/// Modeled holdings for every live opponent, in seat order.
pub fn all_opponent_combos(observation: &Observation) -> Result<Vec<OpponentCombos>, String> {
    active_seats(observation)
        .into_iter()
        .filter(|seat| *seat != observation.actor)
        .map(|seat| opponent_combos(observation, seat))
        .collect()
}

/// Plain statements of what the any-street combination model assumes.
pub fn combo_model_assumptions() -> Vec<String> {
    vec![
        format!("Range model: {COMBO_MODEL_VERSION} (weights from {RANGE_MODEL_VERSION})."),
        "Opponent ranges are an explainable teaching heuristic, not a calibrated posterior or GTO range; their accuracy has not been measured yet.".into(),
        "Weights use a broad preflop position prior and every public action so far, including the current street, so a bet you face narrows that player's range.".into(),
        "Each action is scored only against the board public on that action's street.".into(),
        "The hero's cards only remove impossible combinations; they never change an opponent's weights.".into(),
    ]
}

fn active_seats(observation: &Observation) -> Vec<SeatId> {
    observation
        .seats
        .iter()
        .filter(|seat| {
            matches!(
                seat.participation,
                HandParticipation::Live | HandParticipation::AllIn
            )
        })
        .map(|seat| seat.seat)
        .collect()
}

/// The active seat that acts last postflop: the latest clockwise after the
/// button, where the button itself counts as the latest.
fn last_to_act(observation: &Observation, active: &[SeatId]) -> SeatId {
    let table_size = observation.seats.len() as u8;
    let distance_after_button = |seat: SeatId| {
        let distance = (seat.as_u8() + table_size - observation.button.as_u8()) % table_size;
        if distance == 0 {
            table_size
        } else {
            distance
        }
    };
    *active
        .iter()
        .max_by_key(|seat| distance_after_button(**seat))
        .expect("at least one active seat")
}

fn street_index(phase: MultiwayPhase) -> u8 {
    match phase {
        MultiwayPhase::Preflop => 0,
        MultiwayPhase::Flop => 1,
        MultiwayPhase::Turn => 2,
        MultiwayPhase::River | MultiwayPhase::Showdown | MultiwayPhase::HandComplete => 3,
    }
}

/// Which of a seat's public actions feed its weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Streets {
    /// Streets before the decision street only (the river solver view).
    Completed,
    /// Completed streets plus the decision street so far (the equity view).
    ThroughCurrent,
}

/// Unnormalized weights for every combination compatible with the public
/// board, from the seat's actions on the streets `streets` selects.
fn raw_weights(
    observation: &Observation,
    seat: SeatId,
    in_position: bool,
    streets: Streets,
) -> Vec<([Card; 2], f64)> {
    let decision_street = street_index(observation.phase);
    let actions = observation
        .public_history
        .iter()
        .filter(|action| {
            action.seat == seat
                && match streets {
                    Streets::Completed => street_index(action.phase) < decision_street,
                    Streets::ThroughCurrent => street_index(action.phase) <= decision_street,
                }
        })
        .collect::<Vec<_>>();
    candidate_combos(&observation.board)
        .into_iter()
        .map(|cards| {
            let mut weight = preflop_prior(cards, in_position);
            for action in &actions {
                weight *= action_likelihood(
                    cards,
                    action,
                    &observation.board,
                    observation.big_blind_chips,
                );
            }
            (cards, weight.max(WEIGHT_FLOOR))
        })
        .collect()
}

fn maximum_weight(weighted: &[([Card; 2], f64)]) -> f64 {
    weighted
        .iter()
        .map(|(_, weight)| *weight)
        .fold(0.0_f64, f64::max)
        .max(WEIGHT_FLOOR)
}

fn weighted_range(
    observation: &Observation,
    seat: SeatId,
    in_position: bool,
) -> (String, Vec<String>) {
    let mut combos = raw_weights(observation, seat, in_position, Streets::Completed);
    let maximum = maximum_weight(&combos);
    let mut examples = combos.clone();
    examples.sort_by(|left, right| right.1.total_cmp(&left.1));
    let examples = examples
        .into_iter()
        .take(8)
        .map(|(cards, weight)| {
            format!(
                "{}{} ({:.0}%)",
                card_code(cards[0]),
                card_code(cards[1]),
                100.0 * weight / maximum
            )
        })
        .collect();
    let serialized = combos
        .drain(..)
        .map(|(cards, weight)| {
            format!(
                "{}{}:{:.4}",
                card_code(cards[0]),
                card_code(cards[1]),
                (weight / maximum).clamp(WEIGHT_FLOOR, 1.0)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    (serialized, examples)
}

fn candidate_combos(board: &[Card]) -> Vec<[Card; 2]> {
    let suits = [Suit::Spades, Suit::Hearts, Suit::Diamonds, Suit::Clubs];
    let deck = Rank::ALL
        .iter()
        .rev()
        .flat_map(|rank| suits.map(|suit| Card::new(*rank, suit)))
        .filter(|card| !board.contains(card))
        .collect::<Vec<_>>();
    let mut result = Vec::with_capacity(deck.len() * deck.len() / 2);
    for first in 0..deck.len() {
        for second in first + 1..deck.len() {
            result.push([deck[first], deck[second]]);
        }
    }
    result
}

fn preflop_prior(cards: [Card; 2], in_position: bool) -> f64 {
    let high = cards[0].rank.max(cards[1].rank) as u8 as f64;
    let low = cards[0].rank.min(cards[1].rank) as u8 as f64;
    let pair = cards[0].rank == cards[1].rank;
    let suited = cards[0].suit == cards[1].suit;
    let gap = (high - low).abs();
    let strength = if pair {
        0.45 + high / 28.0
    } else {
        0.08 + (high + low) / 42.0 + if suited { 0.10 } else { 0.0 } + (4.0 - gap).max(0.0) * 0.025
    }
    .clamp(0.05, 1.0);
    if in_position {
        0.28 + 0.72 * strength
    } else {
        0.16 + 0.84 * strength
    }
}

fn action_likelihood(
    cards: [Card; 2],
    public_action: &PublicAction,
    board: &[Card],
    big_blind: u32,
) -> f64 {
    let visible = match public_action.phase {
        MultiwayPhase::Preflop => 0,
        MultiwayPhase::Flop => 3,
        MultiwayPhase::Turn => 4,
        MultiwayPhase::River | MultiwayPhase::Showdown | MultiwayPhase::HandComplete => 5,
    }
    .min(board.len());
    let strength = evaluate_hand(&cards, &board[..visible]).strength();
    let base = match public_action.action {
        Action::Fold => 0.08 + 0.82 * (1.0 - strength),
        Action::Check => 0.55 + 0.35 * (1.0 - strength),
        Action::Call(_) => 0.25 + 0.75 * strength,
        Action::Bet(_) | Action::Raise(_) | Action::AllIn(_) => 0.12 + 0.88 * strength,
    };
    let wager_bb = f64::from(public_action.wager_after) / f64::from(big_blind.max(1));
    let sizing_tilt = 1.0 + wager_bb.ln_1p().min(5.0) * 0.08 * (strength - 0.5);
    (base * sizing_tilt).max(0.01)
}

fn card_code(card: Card) -> String {
    let rank = match card.rank {
        Rank::Ten => "T",
        _ => card.rank.symbol(),
    };
    let suit = match card.suit {
        Suit::Spades => 's',
        Suit::Hearts => 'h',
        Suit::Diamonds => 'd',
        Suit::Clubs => 'c',
    };
    format!("{rank}{suit}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{multiway::MultiwayLegalActions, table::HandParticipation};
    use crate::trainer::facts::PublicSeat;

    fn seat(index: u8) -> SeatId {
        SeatId::new(index).unwrap()
    }

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    fn observation() -> Observation {
        Observation {
            hand_id: 1,
            revision: 8,
            actor: seat(0),
            button: seat(1),
            small_blind: seat(1),
            big_blind: seat(0),
            big_blind_chips: 2,
            phase: MultiwayPhase::River,
            hole_cards: vec![card(Rank::Ace, Suit::Spades), card(Rank::Ace, Suit::Hearts)],
            board: vec![
                card(Rank::Two, Suit::Spades),
                card(Rank::Three, Suit::Hearts),
                card(Rank::Four, Suit::Diamonds),
                card(Rank::Six, Suit::Clubs),
                card(Rank::Seven, Suit::Spades),
            ],
            seats: vec![
                PublicSeat {
                    seat: seat(0),
                    stack: 100,
                    street_contribution: 0,
                    hand_contribution: 20,
                    participation: HandParticipation::Live,
                },
                PublicSeat {
                    seat: seat(1),
                    stack: 100,
                    street_contribution: 0,
                    hand_contribution: 20,
                    participation: HandParticipation::Live,
                },
            ],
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
            public_history: vec![
                PublicAction {
                    phase: MultiwayPhase::Preflop,
                    seat: seat(1),
                    action: Action::Raise(6),
                    wager_after: 6,
                },
                PublicAction {
                    phase: MultiwayPhase::Flop,
                    seat: seat(0),
                    action: Action::Check,
                    wager_after: 0,
                },
                PublicAction {
                    phase: MultiwayPhase::Turn,
                    seat: seat(1),
                    action: Action::Bet(12),
                    wager_after: 12,
                },
            ],
        }
    }

    #[test]
    fn full_ranges_and_opponent_weights_ignore_hero_private_cards() {
        let original = ranges_from_observation(&observation()).unwrap();
        let mut changed = observation();
        changed.hole_cards = vec![
            card(Rank::King, Suit::Spades),
            card(Rank::Queen, Suit::Spades),
        ];
        let changed = ranges_from_observation(&changed).unwrap();
        assert_eq!(original, changed);
        assert_eq!(original.oop.split(',').count(), 1_081);
        assert_eq!(original.ip.split(',').count(), 1_081);
        let _: postflop_solver::Range = original.oop.parse().unwrap();
        let _: postflop_solver::Range = original.ip.parse().unwrap();
        assert_eq!((original.oop_seat, original.ip_seat), (seat(0), seat(1)));
    }

    #[test]
    fn action_strength_uses_only_the_board_known_on_that_street() {
        let action = PublicAction {
            phase: MultiwayPhase::Flop,
            seat: seat(0),
            action: Action::Bet(8),
            wager_after: 8,
        };
        let cards = [card(Rank::Ace, Suit::Clubs), card(Rank::King, Suit::Clubs)];
        let first = observation().board;
        let mut different_future = first.clone();
        different_future[3] = card(Rank::Ace, Suit::Diamonds);
        different_future[4] = card(Rank::King, Suit::Diamonds);
        assert_eq!(
            action_likelihood(cards, &action, &first, 2),
            action_likelihood(cards, &action, &different_future, 2)
        );
    }

    #[test]
    fn river_actions_do_not_feed_the_root_range_model() {
        let baseline = ranges_from_observation(&observation()).unwrap();
        let mut with_river_action = observation();
        with_river_action.public_history.push(PublicAction {
            phase: MultiwayPhase::River,
            seat: seat(1),
            action: Action::AllIn(100),
            wager_after: 100,
        });
        assert_eq!(
            baseline,
            ranges_from_observation(&with_river_action).unwrap()
        );
    }

    #[test]
    fn position_uses_live_order_when_the_button_folded() {
        let mut three_handed = observation();
        three_handed.button = seat(0);
        three_handed.actor = seat(1);
        three_handed.seats = vec![
            PublicSeat {
                seat: seat(0),
                stack: 90,
                street_contribution: 0,
                hand_contribution: 10,
                participation: HandParticipation::Folded,
            },
            PublicSeat {
                seat: seat(1),
                stack: 100,
                street_contribution: 0,
                hand_contribution: 20,
                participation: HandParticipation::Live,
            },
            PublicSeat {
                seat: seat(2),
                stack: 100,
                street_contribution: 0,
                hand_contribution: 20,
                participation: HandParticipation::Live,
            },
        ];
        let inferred = ranges_from_observation(&three_handed).unwrap();
        assert_eq!((inferred.oop_seat, inferred.ip_seat), (seat(1), seat(2)));
    }

    #[test]
    fn legacy_river_without_street_history_fails_closed() {
        let mut legacy = observation();
        legacy.public_history.clear();
        assert!(ranges_from_observation(&legacy)
            .unwrap_err()
            .contains("street-aware public action history"));
    }

    fn parse_range_string(range: &str) -> Vec<(String, f64)> {
        range
            .split(',')
            .map(|entry| {
                let (cards, weight) = entry.split_once(':').unwrap();
                (cards.to_string(), weight.parse().unwrap())
            })
            .collect()
    }

    fn combo_code(cards: [Card; 2]) -> String {
        format!("{}{}", card_code(cards[0]), card_code(cards[1]))
    }

    #[test]
    fn river_combos_agree_with_the_solver_range_strings() {
        let solver = ranges_from_observation(&observation()).unwrap();
        for (seat, range) in [(solver.oop_seat, &solver.oop), (solver.ip_seat, &solver.ip)] {
            // The solver ranges do not depend on who acts, so view each seat
            // as the opponent of the other one.
            let mut observation = observation();
            observation.actor = if seat == solver.oop_seat {
                solver.ip_seat
            } else {
                solver.oop_seat
            };
            let combos = opponent_combos(&observation, seat).unwrap();
            assert_eq!(combos.in_position, seat == solver.ip_seat);
            assert_eq!(combos.model_version, COMBO_MODEL_VERSION);
            let by_code = combos
                .combos
                .iter()
                .map(|combo| (combo_code(combo.cards), combo.weight))
                .collect::<std::collections::HashMap<_, _>>();
            let parsed = parse_range_string(range);
            let mut compared = 0;
            for (code, solver_weight) in &parsed {
                let blocked = observation
                    .hole_cards
                    .iter()
                    .any(|card| code.contains(&card_code(*card)));
                match by_code.get(code) {
                    Some(weight) => {
                        assert!(!blocked);
                        // The solver string rounds to four decimals.
                        assert!(
                            (weight - solver_weight).abs() <= 0.000_05 + 1e-12,
                            "{code}: {weight} vs {solver_weight}"
                        );
                        compared += 1;
                    }
                    None => assert!(blocked, "{code} missing"),
                }
            }
            // 1,081 board-compatible combinations less the 91 that hold a hero card.
            assert_eq!(compared, 1_081 - 91);
            assert_eq!(compared, by_code.len());
        }
    }

    #[test]
    fn hero_cards_only_remove_combinations_and_never_reweight() {
        for phase_board in [0usize, 3, 4, 5] {
            let mut base = observation();
            base.phase = match phase_board {
                0 => MultiwayPhase::Preflop,
                3 => MultiwayPhase::Flop,
                4 => MultiwayPhase::Turn,
                _ => MultiwayPhase::River,
            };
            base.board.truncate(phase_board);
            let mut moved = base.clone();
            moved.hole_cards = vec![
                card(Rank::King, Suit::Spades),
                card(Rank::Queen, Suit::Spades),
            ];
            for seat in [seat(1)] {
                let original = opponent_combos(&base, seat).unwrap();
                let changed = opponent_combos(&moved, seat).unwrap();
                let changed_by_cards = changed
                    .combos
                    .iter()
                    .map(|combo| (combo.cards, combo.weight))
                    .collect::<Vec<_>>();
                let all_hero = base
                    .hole_cards
                    .iter()
                    .chain(&moved.hole_cards)
                    .copied()
                    .collect::<Vec<_>>();
                let mut shared = 0;
                for combo in &original.combos {
                    if all_hero.contains(&combo.cards[0]) || all_hero.contains(&combo.cards[1]) {
                        continue;
                    }
                    let other = changed_by_cards
                        .iter()
                        .find(|(cards, _)| *cards == combo.cards)
                        .expect("combination kept");
                    assert_eq!(other.1, combo.weight, "{:?}", combo.cards);
                    shared += 1;
                }
                assert!(shared > 900);
                for combo in original.combos.iter().chain(&changed.combos) {
                    assert!(combo.weight > 0.0 && combo.weight <= 1.0);
                }
                assert!(original.combos.iter().all(|combo| !base
                    .hole_cards
                    .contains(&combo.cards[0])
                    && !base.hole_cards.contains(&combo.cards[1])
                    && !base.board.contains(&combo.cards[0])
                    && !base.board.contains(&combo.cards[1])));
            }
        }
    }

    #[test]
    fn current_street_actions_change_combo_weights_but_not_solver_ranges() {
        let mut turn = observation();
        turn.phase = MultiwayPhase::Turn;
        turn.board.truncate(4);
        turn.public_history
            .retain(|action| action.phase != MultiwayPhase::Turn);
        let baseline = opponent_combos(&turn, seat(1)).unwrap();
        let mut with_turn_bet = turn.clone();
        with_turn_bet.public_history.push(PublicAction {
            phase: MultiwayPhase::Turn,
            seat: seat(1),
            action: Action::Bet(12),
            wager_after: 12,
        });
        assert_ne!(baseline, opponent_combos(&with_turn_bet, seat(1)).unwrap());
        // The hero's own current-street action never reweights the opponent.
        let mut with_hero_check = turn.clone();
        with_hero_check.public_history.push(PublicAction {
            phase: MultiwayPhase::Turn,
            seat: seat(0),
            action: Action::Check,
            wager_after: 0,
        });
        assert_eq!(
            baseline,
            opponent_combos(&with_hero_check, seat(1)).unwrap()
        );
        // The solver's root ranges still ignore the current street.
        let river = observation();
        let mut river_bet = river.clone();
        river_bet.public_history.push(PublicAction {
            phase: MultiwayPhase::River,
            seat: seat(1),
            action: Action::Bet(30),
            wager_after: 30,
        });
        assert_eq!(
            ranges_from_observation(&river).unwrap(),
            ranges_from_observation(&river_bet).unwrap()
        );
        assert_ne!(
            opponent_combos(&river, seat(1)).unwrap(),
            opponent_combos(&river_bet, seat(1)).unwrap()
        );
    }

    /// Weighted share of the range holding two pair or better on the board.
    fn strong_share(observation: &Observation, combos: &OpponentCombos) -> f64 {
        let mut strong = 0.0;
        let mut total = 0.0;
        for combo in &combos.combos {
            total += combo.weight;
            if evaluate_hand(&combo.cards, &observation.board).rank
                >= crate::game::hand::HandRank::TwoPair
            {
                strong += combo.weight;
            }
        }
        strong / total
    }

    #[test]
    fn facing_a_large_bet_narrows_toward_stronger_made_hands() {
        let river = observation();
        let mut checked = river.clone();
        checked.public_history.push(PublicAction {
            phase: MultiwayPhase::River,
            seat: seat(1),
            action: Action::Check,
            wager_after: 0,
        });
        let mut big_bet = river.clone();
        big_bet.public_history.push(PublicAction {
            phase: MultiwayPhase::River,
            seat: seat(1),
            action: Action::Bet(40),
            wager_after: 40,
        });
        let after_check = strong_share(&checked, &opponent_combos(&checked, seat(1)).unwrap());
        let after_bet = strong_share(&big_bet, &opponent_combos(&big_bet, seat(1)).unwrap());
        assert!(
            after_bet > after_check * 1.5,
            "bet {after_bet:.3} vs check {after_check:.3}"
        );
    }

    #[test]
    fn multiway_combos_cover_every_live_opponent_and_reject_bad_requests() {
        let mut three = observation();
        three.seats.push(PublicSeat {
            seat: seat(2),
            stack: 100,
            street_contribution: 0,
            hand_contribution: 20,
            participation: HandParticipation::Live,
        });
        let all = all_opponent_combos(&three).unwrap();
        assert_eq!(
            all.iter().map(|range| range.seat).collect::<Vec<_>>(),
            [seat(1), seat(2)]
        );
        // Button is seat 1, so seat 0 then seat 2 act before it postflop.
        assert!(all[0].in_position && !all[1].in_position);
        assert!(opponent_combos(&three, seat(0)).is_err());
        three.seats[2].participation = HandParticipation::Folded;
        assert!(opponent_combos(&three, seat(2)).is_err());
        let mut wrong_board = observation();
        wrong_board.board.pop();
        assert!(opponent_combos(&wrong_board, seat(1)).is_err());
        let mut legacy = observation();
        legacy.public_history.clear();
        legacy.history = vec![(seat(1), Action::Raise(6))];
        assert!(opponent_combos(&legacy, seat(1)).is_err());
    }
}
