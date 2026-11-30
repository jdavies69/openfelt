//! Range-aware equity and a "what beats me" breakdown for one decision.
//!
//! Everything here is computed from the hero's frozen [`Observation`] and
//! nothing else: the hero's two cards, the public board, the public seats and
//! the street-tagged public action history. Opponents' real cards and the
//! undealt deck are never available to this module.
//!
//! Assumptions, stated plainly:
//! - Opponent holdings come from [`ranges::opponent_combos`], a model of the
//!   trainer's default bots fitted in simulation over public actions (see
//!   `docs/research/range-model-calibration.md`). It is not an equilibrium
//!   range and fits other players only approximately. Every number below
//!   inherits that limitation.
//! - Equity is the hero's expected share of the pot if every remaining board
//!   card is dealt and nobody bets or folds again. Future betting, fold equity
//!   and side pots are ignored, so it is an estimate, not an EV.
//! - Tied hands split the pot equally among the tied players.
//! - Opponent ranges are treated as independent except for card removal: two
//!   players cannot hold the same card.
//!
//! Methods:
//! - One opponent with a flop, turn or river board: exact weighted enumeration
//!   of every opponent combination and every runout. A flop needs about one
//!   million showdowns, which the allocation-free [`hand_value_from_bits`]
//!   keeps well inside the panel budget.
//! - Two or more opponents, or any preflop spot: seeded Monte Carlo. Exact
//!   preflop enumeration needs about 1.7 million boards per opponent holding,
//!   so it is sampled even heads-up. The seed comes from the hand id and
//!   revision, so the same decision always gives the same numbers. With the
//!   default 10,000 samples the standard error is at most half a percentage
//!   point; display whole percentages only.

use super::facts::{Facts, Observation};
use super::ranges::{self, WeightedCombo};
use crate::game::{
    deck::{Card, Rank, Suit},
    hand::{card_bit, cards_bits, hand_value_from_bits, HandRank, HandValue},
    seat::SeatId,
};

/// Version of the equity calculation, independent of the range model version.
pub const EQUITY_MODEL_VERSION: &str = "range-equity-v1";

/// Monte Carlo samples used when exact enumeration is not chosen.
pub const DEFAULT_SAMPLES: u32 = 10_000;

/// Every hand category, weakest first, indexed by `HandRank as usize`.
pub const CATEGORIES: [HandRank; 9] = [
    HandRank::HighCard,
    HandRank::Pair,
    HandRank::TwoPair,
    HandRank::ThreeOfAKind,
    HandRank::Straight,
    HandRank::Flush,
    HandRank::FullHouse,
    HandRank::FourOfAKind,
    HandRank::StraightFlush,
];

/// How an [`EquityResult`] was computed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EquityMethod {
    /// Every weighted opponent holding against every runout. No sampling error.
    Exact { showdowns: u64 },
    /// Seeded random deals. `standard_error` is the standard error of `equity`.
    MonteCarlo {
        samples: u32,
        seed: u64,
        standard_error: f64,
    },
}

/// Probabilities over all runouts and opponent holdings, weighted by range.
#[derive(Debug, Clone, PartialEq)]
pub struct EquityResult {
    /// Hero's expected share of the pot at showdown, ties split.
    pub equity: f64,
    /// Share of outcomes where the hero beats every opponent.
    pub win: f64,
    /// Share of outcomes where the hero ties for the best hand.
    pub tie: f64,
    /// Share of outcomes where some opponent beats the hero.
    pub lose: f64,
    /// `lose` split by the best opponent hand's category, indexed by
    /// `HandRank as usize`. The entries sum to `lose`.
    pub beaten_by: [f64; 9],
    pub method: EquityMethod,
}

impl EquityResult {
    /// Categories that beat the hero, most frequent first, zero shares omitted.
    pub fn beaten_by_categories(&self) -> Vec<(HandRank, f64)> {
        let mut shares = CATEGORIES
            .iter()
            .map(|category| (*category, self.beaten_by[*category as usize]))
            .filter(|(_, share)| *share > 0.0)
            .collect::<Vec<_>>();
        shares.sort_by(|left, right| right.1.total_cmp(&left.1));
        shares
    }

    pub fn standard_error(&self) -> Option<f64> {
        match self.method {
            EquityMethod::Exact { .. } => None,
            EquityMethod::MonteCarlo { standard_error, .. } => Some(standard_error),
        }
    }
}

/// The price of continuing, from the same pot arithmetic as [`Facts`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub call_cost: u32,
    /// Chips the hero can win after calling, including the call itself.
    pub pot_after_call: u32,
    /// `call_cost / pot_after_call`, or `None` when there is nothing to call.
    pub required_equity: Option<f64>,
}

/// Equity needed to break even on a call, ignoring future betting.
pub fn price(observation: &Observation) -> Price {
    let facts = Facts::calculate(observation);
    let required_equity = (facts.call_cost > 0 && facts.contestable_pot_after_call > 0)
        .then(|| f64::from(facts.call_cost) / f64::from(facts.contestable_pot_after_call));
    Price {
        call_cost: facts.call_cost,
        pot_after_call: facts.contestable_pot_after_call,
        required_equity,
    }
}

/// Everything the equity panel needs for one decision.
#[derive(Debug, Clone, PartialEq)]
pub struct EquityReport {
    pub hand_id: u64,
    pub revision: u64,
    pub opponents: Vec<SeatId>,
    pub result: EquityResult,
    pub price: Price,
    pub range_model_version: &'static str,
    pub equity_model_version: &'static str,
    pub assumptions: Vec<String>,
}

/// Equity for the hero at this decision with the default sample count.
///
/// The only input is the frozen public observation, so the result cannot
/// depend on opponents' real cards or the undealt deck.
pub fn equity_report(observation: &Observation) -> Result<EquityReport, String> {
    equity_report_with_samples(observation, DEFAULT_SAMPLES)
}

pub fn equity_report_with_samples(
    observation: &Observation,
    samples: u32,
) -> Result<EquityReport, String> {
    let hero = hero_cards(observation)?;
    let opponents = ranges::all_opponent_combos(observation)?;
    if opponents.is_empty() {
        return Err("Equity needs at least one opponent still in the hand".into());
    }
    let combos = opponents
        .iter()
        .map(|range| range.combos.clone())
        .collect::<Vec<_>>();
    let result = equity_against_ranges(
        hero,
        &observation.board,
        &combos,
        samples,
        decision_seed(observation),
    )?;
    let mut assumptions = ranges::combo_model_assumptions();
    assumptions.extend([
        format!("Equity model: {EQUITY_MODEL_VERSION}."),
        "Equity is your share of the pot if all remaining cards are dealt with no more betting; future betting, folds and side pots are ignored, so it is an estimate.".into(),
        "Tied hands split the pot equally.".into(),
        "Opponent ranges are independent apart from card removal.".into(),
    ]);
    assumptions.push(match result.method {
        EquityMethod::Exact { showdowns } => {
            format!("Exact: every weighted opponent holding and runout ({showdowns} showdowns).")
        }
        EquityMethod::MonteCarlo {
            samples,
            standard_error,
            ..
        } => format!(
            "Monte Carlo: {samples} seeded samples, standard error {:.1} percentage points; read whole percentages only.",
            100.0 * standard_error
        ),
    });
    Ok(EquityReport {
        hand_id: observation.hand_id,
        revision: observation.revision,
        opponents: opponents.iter().map(|range| range.seat).collect(),
        result,
        price: price(observation),
        range_model_version: ranges::COMBO_MODEL_VERSION,
        equity_model_version: EQUITY_MODEL_VERSION,
        assumptions,
    })
}

/// Deterministic Monte Carlo seed for one decision.
pub fn decision_seed(observation: &Observation) -> u64 {
    let mut mixer = SplitMix64(observation.hand_id ^ 0x6F70_656E_6665_6C74);
    let first = mixer.next_u64();
    SplitMix64(first ^ observation.revision).next_u64()
}

/// Chooses exact enumeration for one opponent on a flop, turn or river, and
/// seeded Monte Carlo otherwise.
pub fn equity_against_ranges(
    hero: [Card; 2],
    board: &[Card],
    opponents: &[Vec<WeightedCombo>],
    samples: u32,
    seed: u64,
) -> Result<EquityResult, String> {
    if opponents.len() == 1 && board.len() >= 3 {
        exact_heads_up(hero, board, &opponents[0])
    } else {
        monte_carlo(hero, board, opponents, samples, seed)
    }
}

/// Exact weighted enumeration against one opponent. Each valid (holding,
/// runout) pair carries the holding's weight; every holding has the same
/// number of valid runouts, so this is the exact range-weighted probability.
pub fn exact_heads_up(
    hero: [Card; 2],
    board: &[Card],
    combos: &[WeightedCombo],
) -> Result<EquityResult, String> {
    let dead = validate_cards(hero, board)?;
    if board.len() < 3 {
        return Err("Exact enumeration needs at least a flop".into());
    }
    let hero_bits = cards_bits(&hero);
    let board_bits = cards_bits(board);
    let holdings = live_holdings(combos, dead);
    if holdings.is_empty() {
        return Err("The opponent has no possible holdings".into());
    }
    let deck = remaining_deck(dead);
    let mut tally = Tally::default();
    let mut showdowns = 0_u64;
    let mut runout = |extra: u64| {
        let full_board = board_bits | extra;
        let hero_value = hand_value_from_bits(hero_bits | full_board);
        for (bits, weight) in &holdings {
            if bits & extra != 0 {
                continue;
            }
            let value = hand_value_from_bits(bits | full_board);
            tally.add_heads_up(hero_value, value, *weight);
            showdowns += 1;
        }
    };
    match 5 - board.len() {
        0 => runout(0),
        1 => deck.iter().for_each(|card| runout(*card)),
        _ => {
            for (index, first) in deck.iter().enumerate() {
                for second in &deck[index + 1..] {
                    runout(first | second);
                }
            }
        }
    }
    let result = tally.finish(EquityMethod::Exact { showdowns })?;
    Ok(result)
}

/// Seeded Monte Carlo against one or more opponents. Each sample draws every
/// opponent's holding by weight, rejects the whole draw if two holdings share
/// a card, then deals the rest of the board uniformly from the unseen cards.
pub fn monte_carlo(
    hero: [Card; 2],
    board: &[Card],
    opponents: &[Vec<WeightedCombo>],
    samples: u32,
    seed: u64,
) -> Result<EquityResult, String> {
    let dead = validate_cards(hero, board)?;
    if opponents.is_empty() {
        return Err("Equity needs at least one opponent".into());
    }
    if samples == 0 {
        return Err("Monte Carlo needs at least one sample".into());
    }
    let samplers = opponents
        .iter()
        .map(|combos| WeightedSampler::new(live_holdings(combos, dead)))
        .collect::<Option<Vec<_>>>()
        .ok_or("An opponent has no possible holdings")?;
    let hero_bits = cards_bits(&hero);
    let board_bits = cards_bits(board);
    let deck = remaining_deck(dead);
    let needed = 5 - board.len();
    let mut rng = SplitMix64(seed);
    let mut tally = Tally::default();
    let mut values = Vec::with_capacity(samplers.len());
    let mut drawn = Vec::with_capacity(samplers.len());
    let mut share_sum = 0.0_f64;
    let mut share_squares = 0.0_f64;
    let attempt_limit = 1_000 + 1_000 * u64::from(samples);
    let mut attempts = 0_u64;
    for _ in 0..samples {
        let opponents_bits = loop {
            attempts += 1;
            if attempts > attempt_limit {
                return Err("Opponent ranges leave no compatible deal".into());
            }
            drawn.clear();
            let mut used = 0_u64;
            let mut collided = false;
            for sampler in &samplers {
                let bits = sampler.draw(&mut rng);
                collided |= used & bits != 0;
                used |= bits;
                drawn.push(bits);
            }
            if !collided {
                break used;
            }
        };
        let mut used = dead | opponents_bits;
        let mut full_board = board_bits;
        for _ in 0..needed {
            let card = loop {
                let card = deck[rng.below(deck.len())];
                if used & card == 0 {
                    break card;
                }
            };
            used |= card;
            full_board |= card;
        }
        values.clear();
        values.extend(
            drawn
                .iter()
                .map(|bits| hand_value_from_bits(bits | full_board)),
        );
        let hero_value = hand_value_from_bits(hero_bits | full_board);
        let share = tally.add_multiway(hero_value, &values);
        share_sum += share;
        share_squares += share * share;
    }
    let count = f64::from(samples);
    let mean = share_sum / count;
    let variance = if samples > 1 {
        ((share_squares - count * mean * mean) / (count - 1.0)).max(0.0)
    } else {
        0.0
    };
    tally.finish(EquityMethod::MonteCarlo {
        samples,
        seed,
        standard_error: (variance / count).sqrt(),
    })
}

fn hero_cards(observation: &Observation) -> Result<[Card; 2], String> {
    match observation.hole_cards.as_slice() {
        [first, second] => Ok([*first, *second]),
        _ => Err("The hero must hold exactly two cards".into()),
    }
}

fn validate_cards(hero: [Card; 2], board: &[Card]) -> Result<u64, String> {
    if board.len() > 5 {
        return Err("A board has at most five cards".into());
    }
    let all = hero.iter().chain(board).copied().collect::<Vec<_>>();
    let bits = cards_bits(&all);
    if bits.count_ones() as usize != all.len() {
        return Err("The hero's cards and the board must be distinct".into());
    }
    Ok(bits)
}

fn live_holdings(combos: &[WeightedCombo], dead: u64) -> Vec<(u64, f64)> {
    combos
        .iter()
        .filter(|combo| combo.weight > 0.0 && combo.cards[0] != combo.cards[1])
        .map(|combo| (cards_bits(&combo.cards), combo.weight))
        .filter(|(bits, _)| bits & dead == 0)
        .collect()
}

fn remaining_deck(dead: u64) -> Vec<u64> {
    let suits = [Suit::Spades, Suit::Hearts, Suit::Diamonds, Suit::Clubs];
    suits
        .iter()
        .flat_map(|suit| Rank::ALL.map(|rank| card_bit(Card::new(rank, *suit))))
        .filter(|bit| bit & dead == 0)
        .collect()
}

#[derive(Default)]
struct Tally {
    total: f64,
    win: f64,
    tie: f64,
    share: f64,
    beaten_by: [f64; 9],
}

impl Tally {
    fn add_heads_up(&mut self, hero: HandValue, opponent: HandValue, weight: f64) {
        self.total += weight;
        match hero.cmp(&opponent) {
            std::cmp::Ordering::Greater => {
                self.win += weight;
                self.share += weight;
            }
            std::cmp::Ordering::Equal => {
                self.tie += weight;
                self.share += 0.5 * weight;
            }
            std::cmp::Ordering::Less => self.beaten_by[opponent.category() as usize] += weight,
        }
    }

    /// Records one equally weighted deal and returns the hero's pot share.
    fn add_multiway(&mut self, hero: HandValue, opponents: &[HandValue]) -> f64 {
        self.total += 1.0;
        let best = *opponents.iter().max().expect("at least one opponent");
        let share = match hero.cmp(&best) {
            std::cmp::Ordering::Greater => {
                self.win += 1.0;
                1.0
            }
            std::cmp::Ordering::Equal => {
                let tied = opponents.iter().filter(|value| **value == best).count();
                self.tie += 1.0;
                1.0 / (tied + 1) as f64
            }
            std::cmp::Ordering::Less => {
                self.beaten_by[best.category() as usize] += 1.0;
                0.0
            }
        };
        self.share += share;
        share
    }

    fn finish(self, method: EquityMethod) -> Result<EquityResult, String> {
        if self.total <= 0.0 {
            return Err("No showdown is possible with these ranges".into());
        }
        let beaten_by = self.beaten_by.map(|weight| weight / self.total);
        Ok(EquityResult {
            equity: (self.share / self.total).clamp(0.0, 1.0),
            win: self.win / self.total,
            tie: self.tie / self.total,
            lose: beaten_by.iter().sum(),
            beaten_by,
            method,
        })
    }
}

/// Cumulative-weight sampler over one opponent's possible holdings.
struct WeightedSampler {
    bits: Vec<u64>,
    cumulative: Vec<f64>,
}

impl WeightedSampler {
    fn new(holdings: Vec<(u64, f64)>) -> Option<Self> {
        if holdings.is_empty() {
            return None;
        }
        let mut total = 0.0;
        let mut bits = Vec::with_capacity(holdings.len());
        let mut cumulative = Vec::with_capacity(holdings.len());
        for (holding, weight) in holdings {
            total += weight;
            bits.push(holding);
            cumulative.push(total);
        }
        Some(Self { bits, cumulative })
    }

    fn draw(&self, rng: &mut SplitMix64) -> u64 {
        let total = *self.cumulative.last().expect("non-empty sampler");
        let target = rng.unit() * total;
        let index = self
            .cumulative
            .partition_point(|cumulative| *cumulative <= target)
            .min(self.bits.len() - 1);
        self.bits[index]
    }
}

/// SplitMix64: a tiny, portable generator, so seeded results never change
/// with a dependency upgrade.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1_u64 << 53) as f64)
    }

    /// Uniform in `0..bound`.
    fn below(&mut self, bound: usize) -> usize {
        ((u128::from(self.next_u64()) * bound as u128) >> 64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{
        actions::Action,
        hand::evaluate_hand,
        multiway::{MultiwayLegalActions, MultiwayPhase},
        table::HandParticipation,
    };
    use crate::trainer::facts::{PublicAction, PublicSeat};
    use Rank::*;
    use Suit::*;

    fn c(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    fn only(cards: [Card; 2]) -> Vec<WeightedCombo> {
        vec![WeightedCombo { cards, weight: 1.0 }]
    }

    fn every_combo(dead: &[Card]) -> Vec<WeightedCombo> {
        let deck = full_deck()
            .into_iter()
            .filter(|card| !dead.contains(card))
            .collect::<Vec<_>>();
        let mut combos = Vec::new();
        for (index, first) in deck.iter().enumerate() {
            for second in &deck[index + 1..] {
                combos.push(WeightedCombo {
                    cards: [*first, *second],
                    weight: 1.0,
                });
            }
        }
        combos
    }

    fn full_deck() -> Vec<Card> {
        [Spades, Hearts, Diamonds, Clubs]
            .iter()
            .flat_map(|suit| Rank::ALL.map(|rank| c(rank, *suit)))
            .collect()
    }

    fn assert_consistent(result: &EquityResult) {
        let tolerance = 1e-9;
        assert!((0.0..=1.0).contains(&result.equity), "{result:?}");
        for share in [result.win, result.tie, result.lose] {
            assert!(
                (-tolerance..=1.0 + tolerance).contains(&share),
                "{result:?}"
            );
        }
        assert!(result.beaten_by.iter().all(|share| *share >= 0.0));
        let beaten: f64 = result.beaten_by.iter().sum();
        assert!((beaten - result.lose).abs() < tolerance, "{result:?}");
        assert!(
            (result.lose - (1.0 - result.win - result.tie)).abs() < tolerance,
            "{result:?}"
        );
        assert!(result.equity >= result.win - tolerance);
        assert!(result.equity <= result.win + result.tie + tolerance);
    }

    fn seat(index: u8) -> SeatId {
        SeatId::new(index).unwrap()
    }

    fn public_seat(index: u8, participation: HandParticipation) -> PublicSeat {
        PublicSeat {
            seat: seat(index),
            stack: 180,
            street_contribution: 0,
            hand_contribution: 20,
            participation,
        }
    }

    fn turn_observation() -> Observation {
        Observation {
            hand_id: 41,
            revision: 6,
            actor: seat(0),
            button: seat(1),
            small_blind: seat(1),
            big_blind: seat(0),
            big_blind_chips: 2,
            phase: MultiwayPhase::Turn,
            hole_cards: vec![c(Ace, Hearts), c(Ace, Diamonds)],
            board: vec![
                c(King, Clubs),
                c(Four, Clubs),
                c(Two, Diamonds),
                c(Nine, Spades),
            ],
            seats: vec![
                PublicSeat {
                    seat: seat(0),
                    stack: 180,
                    street_contribution: 0,
                    hand_contribution: 20,
                    participation: HandParticipation::Live,
                },
                PublicSeat {
                    seat: seat(1),
                    stack: 168,
                    street_contribution: 12,
                    hand_contribution: 32,
                    participation: HandParticipation::Live,
                },
            ],
            pot: 52,
            wager: 12,
            legal: MultiwayLegalActions {
                can_fold: true,
                can_check: false,
                call_amount: Some(12),
                min_bet_to: None,
                min_raise_to: Some(24),
                all_in_to: 180,
                raise_reopened: true,
            },
            history: vec![
                (seat(1), Action::Raise(6)),
                (seat(0), Action::Call(4)),
                (seat(0), Action::Check),
                (seat(1), Action::Bet(14)),
                (seat(0), Action::Call(14)),
                (seat(1), Action::Bet(12)),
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
                    action: Action::Bet(14),
                    wager_after: 14,
                },
                PublicAction {
                    phase: MultiwayPhase::Flop,
                    seat: seat(0),
                    action: Action::Call(14),
                    wager_after: 14,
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
    fn river_nuts_wins_everything() {
        // Royal flush in spades; nothing in any range can tie or beat it.
        let hero = [c(Ten, Spades), c(Three, Clubs)];
        let board = [
            c(Ace, Spades),
            c(King, Spades),
            c(Queen, Spades),
            c(Jack, Spades),
            c(Two, Hearts),
        ];
        let dead = [hero.as_slice(), board.as_slice()].concat();
        let result = exact_heads_up(hero, &board, &every_combo(&dead)).unwrap();
        assert_eq!(result.equity, 1.0);
        assert_eq!(result.win, 1.0);
        assert_eq!(result.lose, 0.0);
        assert_eq!(result.method, EquityMethod::Exact { showdowns: 990 });
        assert_consistent(&result);
    }

    #[test]
    fn drawing_dead_has_zero_equity_and_names_the_winner() {
        // Opponent holds quad aces on the turn. The best the hero can make is a
        // full house, so all 44 rivers lose to four of a kind.
        let hero = [c(Two, Clubs), c(Three, Diamonds)];
        let board = [
            c(Ace, Hearts),
            c(Ace, Diamonds),
            c(King, Hearts),
            c(King, Diamonds),
        ];
        let result = exact_heads_up(hero, &board, &only([c(Ace, Spades), c(Ace, Clubs)])).unwrap();
        assert_eq!(result.equity, 0.0);
        assert_eq!(result.lose, 1.0);
        assert_eq!(result.beaten_by[HandRank::FourOfAKind as usize], 1.0);
        assert_eq!(
            result.beaten_by_categories(),
            [(HandRank::FourOfAKind, 1.0)]
        );
        assert_eq!(result.method, EquityMethod::Exact { showdowns: 44 });
    }

    #[test]
    fn identical_hands_chop() {
        let hero = [c(Ace, Hearts), c(King, Diamonds)];
        let board = [
            c(Two, Spades),
            c(Seven, Hearts),
            c(Nine, Diamonds),
            c(Ten, Clubs),
            c(Three, Clubs),
        ];
        let result = exact_heads_up(hero, &board, &only([c(Ace, Clubs), c(King, Spades)])).unwrap();
        assert_eq!(result.equity, 0.5);
        assert_eq!(result.tie, 1.0);
        assert_eq!(result.lose, 0.0);
        assert_consistent(&result);
    }

    #[test]
    fn turn_overpair_against_a_flush_draw_counts_outs() {
        // Hero A♥A♦ against 8♣7♣ on K♣ 4♣ 2♦ 9♠. Unseen cards: 52 - 2 - 4 - 2 = 44.
        // The opponent wins only with a club: 13 clubs less K♣ 4♣ 8♣ 7♣ = 9 outs
        // (A♣ gives the hero trips, which still lose to the flush). No single
        // river makes the opponent a straight (needs two of 5, 6, T, J) and
        // pairing the 8 or 7 still loses to aces. Equity = (44 - 9) / 44.
        let hero = [c(Ace, Hearts), c(Ace, Diamonds)];
        let board = [
            c(King, Clubs),
            c(Four, Clubs),
            c(Two, Diamonds),
            c(Nine, Spades),
        ];
        let result =
            exact_heads_up(hero, &board, &only([c(Eight, Clubs), c(Seven, Clubs)])).unwrap();
        assert!((result.equity - 35.0 / 44.0).abs() < 1e-12, "{result:?}");
        assert!((result.beaten_by[HandRank::Flush as usize] - 9.0 / 44.0).abs() < 1e-12);
        assert_eq!(result.tie, 0.0);
        assert_consistent(&result);
    }

    #[test]
    fn flop_single_combo_matches_an_independent_brute_force() {
        let hero = [c(Queen, Hearts), c(Jack, Hearts)];
        let villain = [c(Ten, Spades), c(Ten, Clubs)];
        let board = [c(Ten, Hearts), c(Nine, Diamonds), c(Two, Hearts)];
        let result = exact_heads_up(hero, &board, &only(villain)).unwrap();

        // Plain reference: deal every turn and river pair, evaluate both hands
        // with the full reference evaluator, compare by (category, kickers).
        let unseen = full_deck()
            .into_iter()
            .filter(|card| !hero.contains(card) && !villain.contains(card) && !board.contains(card))
            .collect::<Vec<_>>();
        let (mut wins, mut ties, mut losses, mut deals) = (0.0, 0.0, 0.0, 0.0);
        for first in 0..unseen.len() {
            for second in first + 1..unseen.len() {
                let mut full = board.to_vec();
                full.push(unseen[first]);
                full.push(unseen[second]);
                let mine = evaluate_hand(&hero, &full);
                let theirs = evaluate_hand(&villain, &full);
                match mine
                    .rank
                    .cmp(&theirs.rank)
                    .then_with(|| mine.kickers.cmp(&theirs.kickers))
                {
                    std::cmp::Ordering::Greater => wins += 1.0,
                    std::cmp::Ordering::Equal => ties += 1.0,
                    std::cmp::Ordering::Less => losses += 1.0,
                }
                deals += 1.0;
            }
        }
        assert_eq!(deals, 990.0);
        assert!((result.win - wins / deals).abs() < 1e-12);
        assert!((result.tie - ties / deals).abs() < 1e-12);
        assert!((result.lose - losses / deals).abs() < 1e-12);
        assert!((result.equity - (wins + 0.5 * ties) / deals).abs() < 1e-12);
        assert_consistent(&result);
    }

    #[test]
    fn monte_carlo_agrees_with_exact_on_a_heads_up_turn() {
        let observation = turn_observation();
        let range = ranges::opponent_combos(&observation, seat(1)).unwrap();
        let hero = [observation.hole_cards[0], observation.hole_cards[1]];
        let exact = exact_heads_up(hero, &observation.board, &range.combos).unwrap();
        let sampled = monte_carlo(hero, &observation.board, &[range.combos], 10_000, 7).unwrap();
        let error = sampled.standard_error().unwrap();
        assert!(error > 0.0 && error <= 0.005, "{error}");
        assert!(
            (sampled.equity - exact.equity).abs() <= 3.0 * error,
            "exact {} sampled {} se {error}",
            exact.equity,
            sampled.equity
        );
        assert_consistent(&exact);
        assert_consistent(&sampled);
    }

    #[test]
    fn report_uses_exact_heads_up_and_the_facts_price() {
        let observation = turn_observation();
        let report = equity_report(&observation).unwrap();
        assert_eq!(report.opponents, [seat(1)]);
        assert!(matches!(report.result.method, EquityMethod::Exact { .. }));
        assert_eq!(report.range_model_version, ranges::COMBO_MODEL_VERSION);
        assert_eq!(report.equity_model_version, EQUITY_MODEL_VERSION);
        let facts = Facts::calculate(&observation);
        assert_eq!(report.price.call_cost, 12);
        assert_eq!(
            report.price.pot_after_call,
            facts.contestable_pot_after_call
        );
        assert_eq!(report.price.pot_after_call, 64);
        assert_eq!(report.price.required_equity, Some(12.0 / 64.0));
        assert!(report
            .assumptions
            .iter()
            .any(|line| line.contains("fitted") && line.contains("not GTO")));
        assert!(report
            .assumptions
            .iter()
            .any(|line| line.contains("future betting")));
        assert_consistent(&report.result);
        let mut checking = observation.clone();
        checking.wager = 0;
        checking.seats[1].street_contribution = 0;
        assert_eq!(price(&checking).required_equity, None);
    }

    #[test]
    fn multiway_and_preflop_reports_are_seeded_monte_carlo() {
        let mut multiway = turn_observation();
        multiway.seats.push(public_seat(2, HandParticipation::Live));
        multiway
            .seats
            .push(public_seat(3, HandParticipation::Folded));
        let report = equity_report(&multiway).unwrap();
        assert_eq!(report.opponents, [seat(1), seat(2)]);
        let EquityMethod::MonteCarlo {
            samples,
            seed,
            standard_error,
        } = report.result.method
        else {
            panic!("multiway must sample");
        };
        assert_eq!(samples, DEFAULT_SAMPLES);
        assert_eq!(seed, decision_seed(&multiway));
        assert!(standard_error <= 0.005);
        assert_consistent(&report.result);
        assert_eq!(report, equity_report(&multiway).unwrap());
        let mut next_revision = multiway.clone();
        next_revision.revision += 1;
        assert_ne!(decision_seed(&multiway), decision_seed(&next_revision));

        let mut preflop = turn_observation();
        preflop.phase = MultiwayPhase::Preflop;
        preflop.board.clear();
        preflop.public_history.truncate(1);
        preflop.history.truncate(1);
        let report = equity_report_with_samples(&preflop, 2_000).unwrap();
        assert!(matches!(
            report.result.method,
            EquityMethod::MonteCarlo { samples: 2_000, .. }
        ));
        assert_consistent(&report.result);
        // Aces against a broad range are a big favourite but not a lock.
        assert!(report.result.equity > 0.7 && report.result.equity < 0.95);
    }

    #[test]
    fn seeded_random_spots_keep_every_share_consistent_and_deterministic() {
        let mut rng = SplitMix64(2026);
        let deck = full_deck();
        for spot in 0..24 {
            let mut cards = deck.clone();
            for index in (1..cards.len()).rev() {
                cards.swap(index, rng.below(index + 1));
            }
            let hero = [cards[0], cards[1]];
            let board_size = [0, 3, 4, 5][spot % 4];
            let board = cards[2..2 + board_size].to_vec();
            let opponents = 1 + spot % 3;
            let dead = [hero.as_slice(), board.as_slice()].concat();
            let ranges = (0..opponents)
                .map(|_| {
                    // A random sparse range keeps debug-build flops quick.
                    let mut range = Vec::new();
                    for combo in every_combo(&dead) {
                        if rng.unit() < 0.08 {
                            range.push(WeightedCombo {
                                weight: 0.05 + rng.unit(),
                                ..combo
                            });
                        }
                    }
                    range
                })
                .collect::<Vec<_>>();
            let first = equity_against_ranges(hero, &board, &ranges, 1_500, spot as u64).unwrap();
            let again = equity_against_ranges(hero, &board, &ranges, 1_500, spot as u64).unwrap();
            assert_eq!(first, again);
            assert_consistent(&first);
            let exact_expected = opponents == 1 && board_size >= 3;
            assert_eq!(
                matches!(first.method, EquityMethod::Exact { .. }),
                exact_expected
            );
        }
    }

    #[test]
    fn invalid_inputs_fail_closed() {
        let hero = [c(Ace, Hearts), c(Ace, Diamonds)];
        let board = [c(Ace, Hearts), c(Two, Clubs), c(Three, Clubs)];
        assert!(exact_heads_up(hero, &board, &only([c(Four, Spades), c(Five, Spades)])).is_err());
        let board = [c(King, Clubs), c(Two, Clubs), c(Three, Clubs)];
        // The only holding is blocked by the hero's cards.
        assert!(exact_heads_up(hero, &board, &only([c(Ace, Hearts), c(Five, Spades)])).is_err());
        assert!(monte_carlo(hero, &board, &[], 100, 1).is_err());
        assert!(monte_carlo(
            hero,
            &board,
            &[only([c(Four, Spades), c(Five, Spades)])],
            0,
            1
        )
        .is_err());
        // Two opponents who can only hold the same cards never get a legal deal.
        let same = only([c(Four, Spades), c(Five, Spades)]);
        assert!(monte_carlo(hero, &board, &[same.clone(), same], 10, 1).is_err());
    }

    #[test]
    fn equity_ignores_opponents_real_cards() {
        use crate::trainer::{hero, storage::Settings, Session};
        let mut checked = 0;
        for seed in 0..40 {
            let mut session =
                Session::new_seeded_for_evaluation(Settings::default(), seed).unwrap();
            for _ in 0..200 {
                if session.hand.to_act == Some(hero()) || session.finished() {
                    break;
                }
                session.step_bot().unwrap();
            }
            if session.finished() {
                continue;
            }
            let before = session.observation(hero()).unwrap();
            let Ok(report) = equity_report_with_samples(&before, 1_000) else {
                continue;
            };
            // Swap every opponent's private cards for different ones. The
            // public view, and so the equity report, must not move.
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
            assert_ne!(count, 1);
            let after = session.observation(hero()).unwrap();
            assert_eq!(before, after);
            assert_eq!(report, equity_report_with_samples(&after, 1_000).unwrap());
            checked += 1;
            if checked == 3 {
                break;
            }
        }
        assert!(checked > 0);
    }

    /// Release-build timing check. Run with:
    /// `cargo test --release --lib trainer::equity -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn benchmark_equity_panel_timings() {
        use std::time::Instant;
        let hero = [c(Ace, Hearts), c(Queen, Diamonds)];
        let flop = [c(King, Clubs), c(Four, Clubs), c(Two, Diamonds)];
        let dead = [hero.as_slice(), flop.as_slice()].concat();
        let full = every_combo(&dead);
        let time = |label: &str, run: &dyn Fn() -> EquityResult| {
            run();
            let runs = 5;
            let start = Instant::now();
            let mut result = None;
            for _ in 0..runs {
                result = Some(run());
            }
            let elapsed = start.elapsed() / runs;
            let result = result.unwrap();
            println!(
                "{label}: {:.1} ms, equity {:.4}, method {:?}",
                elapsed.as_secs_f64() * 1_000.0,
                result.equity,
                result.method
            );
            elapsed
        };
        let heads_up_flop = time("heads-up flop exact, 1,081 combos", &|| {
            exact_heads_up(hero, &flop, &full).unwrap()
        });
        let multiway_flop = time("3 opponents flop, 10k samples", &|| {
            monte_carlo(
                hero,
                &flop,
                &[full.clone(), full.clone(), full.clone()],
                DEFAULT_SAMPLES,
                9,
            )
            .unwrap()
        });
        let preflop_dead = hero.to_vec();
        let preflop_full = every_combo(&preflop_dead);
        let multiway_preflop = time("5 opponents preflop, 10k samples", &|| {
            monte_carlo(
                hero,
                &[],
                &vec![preflop_full.clone(); 5],
                DEFAULT_SAMPLES,
                9,
            )
            .unwrap()
        });
        let mut flop_observation = turn_observation();
        flop_observation.phase = MultiwayPhase::Flop;
        flop_observation.board.truncate(3);
        flop_observation
            .public_history
            .retain(|action| action.phase == MultiwayPhase::Preflop);
        let report = time("full report, heads-up flop with range model", &|| {
            equity_report(&flop_observation).unwrap().result
        });
        let mut multiway_observation = flop_observation.clone();
        multiway_observation
            .seats
            .push(public_seat(2, HandParticipation::Live));
        multiway_observation
            .seats
            .push(public_seat(3, HandParticipation::Live));
        let multiway_report = time("full report, 3 opponents flop with range model", &|| {
            equity_report(&multiway_observation).unwrap().result
        });
        println!(
            "budgets: heads-up {:?} / 200 ms, multiway {:?} {:?} / 500 ms, reports {:?} {:?}",
            heads_up_flop, multiway_flop, multiway_preflop, report, multiway_report
        );
    }
}
