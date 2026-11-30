//! Opponent range model fitted to the trainer's bots.
//!
//! Weights never inspect an opponent's cards or condition an opponent range on
//! the hero's private cards. They are fitted to the trainer's own opponents
//! (learning plan section 6.3): grades mean "best against these bots", not
//! against equilibrium play.
//!
//! Two views share one weighting function:
//! - [`ranges`] builds the river solver's range strings for exactly two players.
//! - [`opponent_combos`] builds weighted concrete combinations for any street
//!   and any number of active players, for equity estimates.
//!
//! Both start every holding equally likely, as dealt, and multiply one
//! likelihood per public action the seat took:
//! P(action class | hand class, betting situation), read from the fitted
//! table in [`super::range_table`]. Each action is scored only against the
//! board visible on that action's street.
//! The solver view counts actions on completed streets only, because the river
//! solver replays the current street's actions itself. The combination view
//! also counts the current street's actions, so a bet the hero faces right now
//! narrows the opponent's range for equity and grading.

use super::facts::{Decision, Observation};
use super::range_table::{self, hand_class, street_index, visible_cards};
use crate::game::{
    deck::{Card, Rank, Suit},
    multiway::MultiwayPhase,
    seat::SeatId,
    table::HandParticipation,
};

/// Version of the river solver's range model returned by [`ranges`].
/// `-v1` was a hand-written strength heuristic with a position prior; `-v3`
/// uses the fitted action table and a uniform prior.
pub const RANGE_MODEL_VERSION: &str = "public-action-fitted-v3";

/// Version of the any-street combination model returned by [`opponent_combos`].
/// It uses the same weights as [`RANGE_MODEL_VERSION`] and adds card removal
/// for the hero. `-v1` ignored the current street's actions, `-v2` added them
/// to the heuristic, `-v3` replaces the heuristic with the fitted table.
pub const COMBO_MODEL_VERSION: &str = "public-action-fitted-combos-v3";

/// Smallest weight any board-compatible combination keeps, relative to the
/// heaviest one. No holding is ever ruled out by the model alone.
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

    let (oop, oop_examples) = weighted_range(observation, oop_seat);
    let (ip, ip_examples) = weighted_range(observation, ip_seat);
    Ok(LiveRanges {
        oop,
        ip,
        oop_seat,
        ip_seat,
        model_version: RANGE_MODEL_VERSION.into(),
        assumptions: vec![
            format!("Range model: {RANGE_MODEL_VERSION}."),
            "Ranges start every holding equally likely and use public actions through the turn only.".into(),
            "Each action is weighed by how often the trainer's bots take it with that hand class, measured in simulation; only cards public on that action's street count, and river action is replayed by the solver.".into(),
            "Weights are fitted to the trainer's default bots, not a GTO range; against other players they are only an approximation.".into(),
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
    let weighted = raw_weights(observation, seat, Streets::ThroughCurrent);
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
        "Opponent ranges are fitted to how the trainer's default bots play, measured in simulation; they are not GTO ranges.".into(),
        "Every holding starts equally likely; every public action so far, including the current street, reweights it by how often the bots take that action with that hand class, so a bet you face narrows that player's range.".into(),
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

/// Which of a seat's public actions feed its weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Streets {
    /// Streets before the decision street only (the river solver view).
    Completed,
    /// Completed streets plus the decision street so far (the equity view).
    ThroughCurrent,
}

/// Unnormalized weights for every combination compatible with the public
/// board, from the seat's actions on the streets `streets` selects. Every
/// holding starts at weight one; each action multiplies in the fitted
/// likelihood of that action for the holding's class on that street's board.
fn raw_weights(observation: &Observation, seat: SeatId, streets: Streets) -> Vec<([Card; 2], f64)> {
    let decision_street = street_index(observation.phase);
    let actions = range_table::seat_actions(observation, seat)
        .into_iter()
        .filter(|action| match streets {
            Streets::Completed => action.street < decision_street,
            Streets::ThroughCurrent => action.street <= decision_street,
        })
        .collect::<Vec<_>>();
    let table = range_table::fitted();
    candidate_combos(&observation.board)
        .into_iter()
        .map(|cards| {
            let mut classes = [None; 4];
            let mut weight = 1.0;
            for action in &actions {
                let street = usize::from(action.street);
                let class = *classes[street].get_or_insert_with(|| {
                    let visible = visible_cards(action.street).min(observation.board.len());
                    hand_class(cards, &observation.board[..visible])
                });
                weight *= table.likelihood(action.situation, class, action.action);
            }
            (cards, weight)
        })
        .collect()
}

fn maximum_weight(weighted: &[([Card; 2], f64)]) -> f64 {
    weighted
        .iter()
        .map(|(_, weight)| *weight)
        .fold(0.0_f64, f64::max)
        .max(f64::MIN_POSITIVE)
}

fn weighted_range(observation: &Observation, seat: SeatId) -> (String, Vec<String>) {
    let mut combos = raw_weights(observation, seat, Streets::Completed);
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
    use crate::game::{
        actions::Action,
        hand::{evaluate_hand, HandRank},
        multiway::MultiwayLegalActions,
        table::HandParticipation,
    };
    use crate::trainer::facts::{PublicAction, PublicSeat};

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
        // A turn decision after a flop bet: the flop bet is scored on the flop
        // alone, so a different turn card leaves the weight of every
        // combination it does not remove unchanged.
        let mut turn = observation();
        turn.phase = MultiwayPhase::Turn;
        turn.board.truncate(4);
        turn.public_history = vec![PublicAction {
            phase: MultiwayPhase::Flop,
            seat: seat(1),
            action: Action::Bet(8),
            wager_after: 8,
        }];
        let mut other_turn = turn.clone();
        other_turn.board[3] = card(Rank::Ace, Suit::Diamonds);
        let first = opponent_combos(&turn, seat(1)).unwrap();
        let second = opponent_combos(&other_turn, seat(1)).unwrap();
        let second = second
            .combos
            .iter()
            .map(|combo| (combo.cards, combo.weight))
            .collect::<std::collections::HashMap<_, _>>();
        let mut shared = 0;
        for combo in &first.combos {
            if let Some(weight) = second.get(&combo.cards) {
                assert_eq!(*weight, combo.weight, "{:?}", combo.cards);
                shared += 1;
            }
        }
        assert!(shared > 900);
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

    /// Weighted share of the range whose made hand on the board passes `keep`.
    fn share(
        observation: &Observation,
        combos: &OpponentCombos,
        keep: impl Fn(HandRank) -> bool,
    ) -> f64 {
        let mut kept = 0.0;
        let mut total = 0.0;
        for combo in &combos.combos {
            total += combo.weight;
            if keep(evaluate_hand(&combo.cards, &observation.board).rank) {
                kept += combo.weight;
            }
        }
        kept / total
    }

    /// Weighted share of the range holding two pair or better on the board.
    fn strong_share(observation: &Observation, combos: &OpponentCombos) -> f64 {
        share(observation, combos, |rank| rank >= HandRank::TwoPair)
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
        let check_range = opponent_combos(&checked, seat(1)).unwrap();
        let bet_range = opponent_combos(&big_bet, seat(1)).unwrap();
        let after_check = strong_share(&checked, &check_range);
        let after_bet = strong_share(&big_bet, &bet_range);
        assert!(
            after_bet > after_check * 1.5,
            "bet {after_bet:.3} vs check {after_check:.3}"
        );
        // The bots bet the river almost only with two pair or better, so the
        // fitted model keeps little weight on hands without a pair.
        let air = share(&big_bet, &bet_range, |rank| rank == HandRank::HighCard);
        assert!(after_bet > 0.7, "two pair or better {after_bet:.3}");
        assert!(air < 0.1, "high card {air:.3}");
    }

    #[test]
    fn a_seat_that_has_not_acted_is_uniform_over_unseen_cards() {
        let mut preflop = observation();
        preflop.phase = MultiwayPhase::Preflop;
        preflop.board.clear();
        preflop.public_history.clear();
        let combos = opponent_combos(&preflop, seat(1)).unwrap();
        assert_eq!(combos.combos.len(), 1_225);
        assert!(combos.combos.iter().all(|combo| combo.weight == 1.0));
        // A preflop raise moves weight to premium holdings.
        preflop.public_history.push(PublicAction {
            phase: MultiwayPhase::Preflop,
            seat: seat(1),
            action: Action::Raise(6),
            wager_after: 6,
        });
        let raised = opponent_combos(&preflop, seat(1)).unwrap();
        let weight_of = |first: Card, second: Card| {
            raised
                .combos
                .iter()
                .find(|combo| combo.cards.contains(&first) && combo.cards.contains(&second))
                .unwrap()
                .weight
        };
        let kings = weight_of(
            card(Rank::King, Suit::Spades),
            card(Rank::King, Suit::Hearts),
        );
        let trash = weight_of(
            card(Rank::Seven, Suit::Clubs),
            card(Rank::Two, Suit::Diamonds),
        );
        assert!(kings > 10.0 * trash, "KK {kings} vs 72o {trash}");
    }

    #[test]
    fn calls_cap_the_range_below_the_hands_that_would_raise() {
        // Facing a turn bet, the bots raise their strongest hands about half
        // the time and call with the rest of what they continue with, so a
        // raise holds more two pair or better than a call does.
        let mut turn = observation();
        turn.phase = MultiwayPhase::Turn;
        turn.board.truncate(4);
        turn.actor = seat(1);
        turn.public_history
            .retain(|action| action.phase == MultiwayPhase::Preflop);
        turn.public_history.push(PublicAction {
            phase: MultiwayPhase::Turn,
            seat: seat(1),
            action: Action::Bet(6),
            wager_after: 6,
        });
        let with = |action: Action, wager_after: u32| {
            let mut spot = turn.clone();
            spot.public_history.push(PublicAction {
                phase: MultiwayPhase::Turn,
                seat: seat(0),
                action,
                wager_after,
            });
            let range = opponent_combos(&spot, seat(0)).unwrap();
            strong_share(&spot, &range)
        };
        let called = with(Action::Call(6), 6);
        let raised = with(Action::Raise(24), 24);
        assert!(raised > called, "raise {raised:.3} vs call {called:.3}");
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
