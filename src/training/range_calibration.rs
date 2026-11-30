//! Measures the trainer's public-action range model against the trainer's own bots.
//!
//! The opponents at the trainer table are [`crate::trainer::policy::Opponent`]
//! bots, so their true holdings at every decision are known to a simulator.
//! This harness plays seeded hands with the real engine and the real bots, and
//! at every decision asks the range model
//! ([`crate::trainer::ranges::opponent_combos`]) what the deciding seat should
//! believe about each other live seat. The model input is built only from the
//! spectator projection (public seats, board, pot), the public action history
//! and the deciding seat's own two cards, which the trainer also uses for card
//! removal. The hidden cards of the modeled seat are read only afterwards, to
//! score the prediction.
//!
//! Nothing here changes the model. The report states how far the model is from
//! the bots' measured behaviour, and how much a fitted table could gain on a
//! held-out half of the hands.

use std::collections::BTreeMap;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::game::{
    actions::Action,
    command::SeatCommand,
    deck::{Card, Suit},
    hand::{evaluate_hand, HandRank},
    multiway::{MultiwayActionRecord, MultiwayHand, MultiwayLegalActions, MultiwayPhase},
    seat::{SeatId, TableSize},
    table::HandParticipation,
};
use crate::protocol::{project_hand, HandId, ProjectionAudience, ProjectionKind, TableProjection};
use crate::trainer::{
    facts::{Observation, PublicAction, PublicSeat},
    policy::{Opponent, PolicySettings},
    range_table::{self, FitCounts},
    ranges::{opponent_combos, OpponentCombos, COMBO_MODEL_VERSION},
    storage::Settings,
};

pub const RANGE_CALIBRATION_REPORT_VERSION: u16 = 1;

/// Upper bound on actions in one simulated hand; the engine never needs this many.
const MAX_ACTIONS_PER_HAND: usize = 256;
/// Number of hand classes used for calibration on any one street.
pub const MAX_BUCKETS: usize = 10;
/// Strength of the street-level prior when the held-out reference table is fitted.
const CONTEXT_PRIOR_STRENGTH: f64 = 20.0;
/// Cells with fewer samples are left out of the "largest gaps" list.
const MIN_CELL_SAMPLES: usize = 400;

pub const PREFLOP_BUCKETS: [&str; MAX_BUCKETS] = [
    "pair TT+",
    "AK, AQ",
    "pair 22-99",
    "other two broadway",
    "suited ace",
    "suited gap<=2",
    "offsuit ace",
    "other suited",
    "offsuit, one T+",
    "offsuit trash",
];

pub const POSTFLOP_BUCKETS: [&str; 8] = [
    "air (no pair, no draw)",
    "draw, no pair",
    "weak pair",
    "top pair or overpair",
    "two pair",
    "trips or set",
    "straight or flush",
    "full house+",
];

/// What one calibration run simulates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationConfig {
    pub hands: u64,
    pub seed: u64,
    pub seats: u8,
    pub starting_stack_bb: u32,
    pub opponents: PolicySettings,
}

impl CalibrationConfig {
    /// The trainer's default table: six seats, 100 big blinds, default opponents.
    pub fn trainer_default(hands: u64, seed: u64) -> Self {
        let settings = Settings::default();
        Self {
            hands,
            seed,
            seats: settings.seats,
            starting_stack_bb: 100,
            opponents: settings.opponents,
        }
    }
}

/// Coarse public action class used for slicing and for the line context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ActionClass {
    Fold,
    Check,
    Call,
    /// Bet, raise or all-in.
    Aggressive,
}

impl ActionClass {
    pub fn of(action: Action) -> Self {
        match action {
            Action::Fold => Self::Fold,
            Action::Check => Self::Check,
            Action::Call(_) => Self::Call,
            Action::Bet(_) | Action::Raise(_) | Action::AllIn(_) => Self::Aggressive,
        }
    }
    fn code(self) -> u64 {
        match self {
            Self::Fold => 1,
            Self::Check => 2,
            Self::Call => 3,
            Self::Aggressive => 4,
        }
    }
    fn letter(code: u64) -> char {
        match code {
            1 => 'F',
            2 => 'X',
            3 => 'C',
            _ => 'B',
        }
    }
    pub fn label(slice: Option<Self>) -> &'static str {
        match slice {
            None => "none",
            Some(Self::Fold) => "fold",
            Some(Self::Check) => "check",
            Some(Self::Call) => "call",
            Some(Self::Aggressive) => "bet/raise",
        }
    }
}

/// One scored prediction: the model's belief about one live seat at one decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub hand_index: u64,
    /// 0 preflop, 1 flop, 2 turn, 3 river.
    pub street: u8,
    /// True when the model treated the seat as last to act postflop.
    pub in_position: bool,
    /// The seat's actions on completed streets, the only actions the model reads.
    pub line: u64,
    /// The seat's most recent action on a completed street.
    pub last_completed: Option<ActionClass>,
    /// The seat's most recent action on the current street (read by models v2 and later).
    pub current_street: Option<ActionClass>,
    pub true_bucket: u8,
    /// Number of combinations the model weighs (board and observer cards removed).
    pub combos: u16,
    /// Normalized model probability of the true holding.
    pub p_true: f64,
    /// Normalized model mass per bucket.
    pub bucket_mass: [f32; MAX_BUCKETS],
    /// Number of combinations per bucket.
    pub bucket_combos: [u16; MAX_BUCKETS],
    /// Line including the seat's actions on the current street.
    pub full_line: u64,
}

// ---------------------------------------------------------------------------
// Metric functions
// ---------------------------------------------------------------------------

/// Bits the model gains over a uniform guess on the same `combos` combinations
/// when the true holding had normalized probability `p_true`.
pub fn bits_over_uniform(p_true: f64, combos: usize) -> f64 {
    (p_true * combos as f64).log2()
}

/// Normalizes non-negative weights to probabilities.
pub fn normalize(weights: &[f64]) -> Vec<f64> {
    let total: f64 = weights.iter().sum();
    weights.iter().map(|weight| weight / total).collect()
}

/// Total variation distance between two distributions over the same classes.
pub fn total_variation(left: &[f64], right: &[f64]) -> f64 {
    0.5 * left
        .iter()
        .zip(right)
        .map(|(a, b)| (a - b).abs())
        .sum::<f64>()
}

/// Mean with a standard error that treats each hand as one cluster, because
/// predictions within a hand are correlated. Values must arrive grouped by
/// cluster; returns `(mean, standard_error, count)`.
pub fn clustered_mean(values: &[(u64, f64)]) -> (f64, f64, usize) {
    let count = values.len();
    if count == 0 {
        return (f64::NAN, f64::NAN, 0);
    }
    let mean = values.iter().map(|(_, value)| value).sum::<f64>() / count as f64;
    let mut clusters = 0usize;
    let mut squares = 0.0;
    let mut index = 0;
    while index < count {
        let cluster = values[index].0;
        let mut residual = 0.0;
        while index < count && values[index].0 == cluster {
            residual += values[index].1 - mean;
            index += 1;
        }
        squares += residual * residual;
        clusters += 1;
    }
    let se = if clusters > 1 {
        (clusters as f64 / (clusters as f64 - 1.0) * squares).sqrt() / count as f64
    } else {
        f64::NAN
    };
    (mean, se, count)
}

// ---------------------------------------------------------------------------
// Hand classes
// ---------------------------------------------------------------------------

/// Preflop class of a holding. See [`PREFLOP_BUCKETS`].
pub fn preflop_bucket(cards: [Card; 2]) -> u8 {
    let high = cards[0].rank.max(cards[1].rank) as u8;
    let low = cards[0].rank.min(cards[1].rank) as u8;
    let suited = cards[0].suit == cards[1].suit;
    if high == low {
        return if high >= 10 { 0 } else { 2 };
    }
    if high == 14 && low >= 12 {
        1
    } else if low >= 10 {
        3
    } else if high == 14 && suited {
        4
    } else if suited && high - low <= 2 {
        5
    } else if high == 14 {
        6
    } else if suited {
        7
    } else if high >= 10 {
        8
    } else {
        9
    }
}

/// Made-hand class of a holding on a flop, turn or river board. See [`POSTFLOP_BUCKETS`].
pub fn postflop_bucket(cards: [Card; 2], board: &[Card]) -> u8 {
    let evaluation = evaluate_hand(&cards, board);
    match evaluation.rank {
        HandRank::FullHouse | HandRank::FourOfAKind | HandRank::StraightFlush => 7,
        HandRank::Straight | HandRank::Flush => 6,
        HandRank::ThreeOfAKind => 5,
        HandRank::TwoPair => 4,
        HandRank::Pair => {
            let pair = evaluation.kickers[0];
            let uses_hole = cards.iter().any(|card| card.rank == pair);
            let top_board = board.iter().map(|card| card.rank).max().expect("board");
            if uses_hole && pair >= top_board {
                3
            } else if uses_hole {
                2
            } else if board.len() < 5 && has_draw(cards, board) {
                1
            } else {
                0
            }
        }
        HandRank::HighCard => {
            if board.len() < 5 && has_draw(cards, board) {
                1
            } else {
                0
            }
        }
    }
}

/// Four to a flush, or four consecutive ranks, using at least one hole card.
fn has_draw(cards: [Card; 2], board: &[Card]) -> bool {
    let all = cards.iter().chain(board).collect::<Vec<_>>();
    let flush = cards
        .iter()
        .any(|hole| all.iter().filter(|card| card.suit == hole.suit).count() == 4);
    if flush {
        return true;
    }
    let mut present = [false; 15];
    for card in &all {
        present[card.rank as usize] = true;
    }
    present[1] = present[14];
    let hole_values = cards
        .iter()
        .flat_map(|card| {
            let value = card.rank as usize;
            if value == 14 {
                vec![1, 14]
            } else {
                vec![value]
            }
        })
        .collect::<Vec<_>>();
    (1..=11).any(|start| {
        (start..start + 4).all(|value| present[value])
            && hole_values
                .iter()
                .any(|value| (start..start + 4).contains(value))
    })
}

fn bucket_labels(street: u8) -> &'static [&'static str] {
    if street == 0 {
        &PREFLOP_BUCKETS
    } else {
        &POSTFLOP_BUCKETS
    }
}

fn bucket(street: u8, cards: [Card; 2], board: &[Card]) -> u8 {
    if street == 0 {
        preflop_bucket(cards)
    } else {
        postflop_bucket(cards, board)
    }
}

// ---------------------------------------------------------------------------
// Public model input
// ---------------------------------------------------------------------------

/// Builds the range model's input from public data only: a spectator
/// projection, the public action history, and the observing seat's own cards
/// (used by the model for card removal only, as the trainer does for the hero).
///
/// Fails if the projection is not a spectator view or shows any hole cards.
pub fn public_model_input(
    spectator: &TableProjection,
    history: &[MultiwayActionRecord],
    observer: SeatId,
    observer_cards: &[Card],
) -> Result<Observation, String> {
    if spectator.audience != ProjectionKind::Spectator {
        return Err("The range model input must come from a spectator projection".into());
    }
    if spectator.seats.iter().any(|seat| seat.hole_cards.is_some()) {
        return Err("The spectator projection exposes hole cards".into());
    }
    if observer_cards.len() != 2 {
        return Err("The observer must hold two cards".into());
    }
    Ok(Observation {
        hand_id: spectator.hand_id.0,
        revision: history.len() as u64,
        actor: observer,
        button: spectator.button,
        small_blind: spectator.small_blind,
        big_blind: spectator.big_blind,
        big_blind_chips: spectator.big_blind_amount,
        phase: spectator.phase,
        hole_cards: observer_cards.to_vec(),
        board: spectator.board.clone(),
        seats: spectator
            .seats
            .iter()
            .map(|seat| PublicSeat {
                seat: seat.seat,
                stack: seat.stack,
                street_contribution: seat.street_contribution,
                hand_contribution: seat.hand_contribution,
                participation: seat.participation,
            })
            .collect(),
        pot: spectator.pot_total,
        wager: spectator.current_wager,
        // The range model never reads legal actions; spectators are not shown them.
        legal: spectator
            .legal_actions
            .clone()
            .unwrap_or(MultiwayLegalActions {
                can_fold: false,
                can_check: false,
                call_amount: None,
                min_bet_to: None,
                min_raise_to: None,
                all_in_to: 0,
                raise_reopened: false,
            }),
        history: history
            .iter()
            .map(|record| (record.seat, record.action))
            .collect(),
        public_history: history
            .iter()
            .map(|record| PublicAction {
                phase: record.phase,
                seat: record.seat,
                action: record.action,
                wager_after: record.wager_after,
            })
            .collect(),
    })
}

/// The deciding bot's own observation, built the same way as
/// `trainer::Session::observation`.
fn bot_observation(
    hand: &MultiwayHand,
    hand_id: u64,
    actor: SeatId,
) -> Result<Observation, String> {
    let projection = project_hand(hand, HandId(hand_id), ProjectionAudience::Player(actor))
        .map_err(|_| "Invalid player".to_string())?;
    let mut observation = Observation::from_projection(
        &projection,
        hand.action_history.len() as u64,
        hand.action_history
            .iter()
            .map(|record| (record.seat, record.action))
            .collect(),
    )?;
    observation.public_history = hand
        .action_history
        .iter()
        .map(|record| PublicAction {
            phase: record.phase,
            seat: record.seat,
            action: record.action,
            wager_after: record.wager_after,
        })
        .collect();
    Ok(observation)
}

/// The range model's prediction for `target` at the current decision, seen by
/// `observer`, computed from public data only.
pub fn model_prediction(
    hand: &MultiwayHand,
    hand_id: u64,
    observer: SeatId,
    target: SeatId,
) -> Result<OpponentCombos, String> {
    let spectator = project_hand(hand, HandId(hand_id), ProjectionAudience::Spectator)
        .map_err(|_| "Invalid spectator projection".to_string())?;
    let input = public_model_input(
        &spectator,
        &hand.action_history,
        observer,
        &hand.seat(observer).hole_cards,
    )?;
    opponent_combos(&input, target)
}

// ---------------------------------------------------------------------------
// Simulation
// ---------------------------------------------------------------------------

fn mix(seed: u64, stream: u64) -> u64 {
    // SplitMix64 finalizer over a combined value.
    let mut z = seed ^ stream.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn street_of(phase: MultiwayPhase) -> u8 {
    match phase {
        MultiwayPhase::Preflop => 0,
        MultiwayPhase::Flop => 1,
        MultiwayPhase::Turn => 2,
        _ => 3,
    }
}

fn card_index(card: Card) -> usize {
    let suit = match card.suit {
        Suit::Spades => 0,
        Suit::Hearts => 1,
        Suit::Diamonds => 2,
        Suit::Clubs => 3,
    };
    (card.rank as usize - 2) * 4 + suit
}

fn same_holding(left: [Card; 2], right: &[Card]) -> bool {
    (left[0] == right[0] && left[1] == right[1]) || (left[0] == right[1] && left[1] == right[0])
}

/// Bucket of every two-card holding on one board, indexed by card pair.
struct BucketTable {
    street: u8,
    board_len: usize,
    table: Vec<u8>,
}

impl BucketTable {
    fn new() -> Self {
        Self {
            street: u8::MAX,
            board_len: usize::MAX,
            table: vec![u8::MAX; 52 * 52],
        }
    }
    fn get(&mut self, street: u8, board: &[Card], cards: [Card; 2]) -> u8 {
        if self.street != street || self.board_len != board.len() {
            self.street = street;
            self.board_len = board.len();
            self.table.iter_mut().for_each(|entry| *entry = u8::MAX);
        }
        let (a, b) = (card_index(cards[0]), card_index(cards[1]));
        let key = a.min(b) * 52 + a.max(b);
        if self.table[key] == u8::MAX {
            self.table[key] = bucket(street, cards, board);
        }
        self.table[key]
    }
}

fn line_key(
    history: &[MultiwayActionRecord],
    target: SeatId,
    street: u8,
    in_position: bool,
) -> u64 {
    line_key_through(history, target, street, in_position, street)
}

/// Line key over the seat's actions on streets before `through`. With
/// `through == street` that is the completed streets the model reads; with
/// `through == street + 1` it also includes the current street.
fn line_key_through(
    history: &[MultiwayActionRecord],
    target: SeatId,
    street: u8,
    in_position: bool,
    through: u8,
) -> u64 {
    // Base-5 digits: street, position, then the seat's actions with a
    // separator (0) between streets. Capped at 12 digits.
    let mut key = u64::from(street) * 2 + u64::from(in_position);
    let mut digits = 0;
    for completed in 0..through {
        if completed > 0 {
            key *= 5;
            digits += 1;
        }
        for record in history
            .iter()
            .filter(|record| record.seat == target && street_of(record.phase) == completed)
        {
            if digits < 12 {
                key = key * 5 + ActionClass::of(record.action).code();
                digits += 1;
            }
        }
    }
    // Leading marker keeps keys of different lengths distinct.
    key + (digits as u64) * 1_000_000_000_000
}

/// Human-readable line: street, position flag and completed-street actions.
pub fn describe_line(key: u64) -> String {
    let digits = key / 1_000_000_000_000;
    let mut rest = key % 1_000_000_000_000;
    let mut letters = Vec::new();
    for _ in 0..digits {
        letters.push(rest % 5);
        rest /= 5;
    }
    let in_position = rest % 2 == 1;
    let street = rest / 2;
    letters.reverse();
    let line = letters
        .iter()
        .map(|code| {
            if *code == 0 {
                '/'
            } else {
                ActionClass::letter(*code)
            }
        })
        .collect::<String>();
    format!(
        "{} {} [{}]",
        STREETS[street as usize],
        if in_position { "IP" } else { "OOP" },
        if line.is_empty() { "-".into() } else { line }
    )
}

pub const STREETS: [&str; 4] = ["preflop", "flop", "turn", "river"];

/// Deals seeded hand `hand_index` and seeds one bot per seat.
fn deal(
    config: &CalibrationConfig,
    hand_index: u64,
) -> Result<(MultiwayHand, Vec<Opponent>), String> {
    let hand_seed = mix(config.seed, hand_index);
    let table = TableSize::new(config.seats).map_err(|error| error.to_string())?;
    let button = SeatId::new((hand_index % u64::from(config.seats)) as u8)
        .map_err(|_| "Invalid button".to_string())?;
    let chips = crate::game::state::BIG_BLIND * config.starting_stack_bb;
    let stacks = table.seats().map(|seat| (seat, chips)).collect::<Vec<_>>();
    let hand = MultiwayHand::new_seeded_with_forced_posts(table, button, &stacks, &[], hand_seed)
        .map_err(|error| error.to_string())?;
    let bots = table
        .seats()
        .map(|seat| {
            Opponent::new(
                mix(hand_seed, 1 + u64::from(seat.as_u8())),
                config.opponents.clone(),
            )
        })
        .collect::<Vec<_>>();
    Ok((hand, bots))
}

/// Simulates one seeded hand and scores the model at every decision.
pub fn simulate_hand(
    config: &CalibrationConfig,
    hand_index: u64,
) -> Result<(Vec<Sample>, u64), String> {
    let (mut hand, mut bots) = deal(config, hand_index)?;
    let hand_id = hand_index + 1;
    let mut samples = Vec::new();
    let mut buckets = BucketTable::new();
    for decisions in 0..MAX_ACTIONS_PER_HAND as u64 {
        if !matches!(
            hand.phase,
            MultiwayPhase::Preflop
                | MultiwayPhase::Flop
                | MultiwayPhase::Turn
                | MultiwayPhase::River
        ) {
            return Ok((samples, decisions));
        }
        let Some(actor) = hand.to_act else {
            return Ok((samples, decisions));
        };
        let street = street_of(hand.phase);
        let targets = hand
            .occupied_seats()
            .filter(|seat| {
                *seat != actor
                    && matches!(
                        hand.seat(*seat).participation,
                        HandParticipation::Live | HandParticipation::AllIn
                    )
            })
            .collect::<Vec<_>>();
        for target in targets {
            let prediction = model_prediction(&hand, hand_id, actor, target)?;
            let truth = hand.seat(target).hole_cards.clone();
            samples.push(score(
                &prediction,
                &truth,
                &hand,
                target,
                street,
                hand_index,
                &mut buckets,
            )?);
        }
        let observation = bot_observation(&hand, hand_id, actor)?;
        let action = bots[actor.index()].choose(&observation);
        hand.apply_command(SeatCommand::new(actor, action))
            .map_err(|error| error.to_string())?;
    }
    Err("Simulated hand exceeded the action limit".into())
}

fn score(
    prediction: &OpponentCombos,
    truth: &[Card],
    hand: &MultiwayHand,
    target: SeatId,
    street: u8,
    hand_index: u64,
    buckets: &mut BucketTable,
) -> Result<Sample, String> {
    let board = &hand.board;
    let total: f64 = prediction.combos.iter().map(|combo| combo.weight).sum();
    let mut bucket_mass = [0f64; MAX_BUCKETS];
    let mut bucket_combos = [0u16; MAX_BUCKETS];
    let mut true_weight = None;
    let mut true_bucket = 0;
    for combo in &prediction.combos {
        let class = buckets.get(street, board, combo.cards) as usize;
        bucket_mass[class] += combo.weight;
        bucket_combos[class] += 1;
        if same_holding(combo.cards, truth) {
            true_weight = Some(combo.weight);
            true_bucket = class;
        }
    }
    let true_weight =
        true_weight.ok_or("The true holding is missing from the model's combinations")?;
    let mut mass = [0f32; MAX_BUCKETS];
    for (slot, value) in mass.iter_mut().zip(bucket_mass) {
        *slot = (value / total) as f32;
    }
    let history = &hand.action_history;
    let last_completed = history
        .iter()
        .rev()
        .find(|record| record.seat == target && street_of(record.phase) < street)
        .map(|record| ActionClass::of(record.action));
    let current_street = history
        .iter()
        .rev()
        .find(|record| record.seat == target && street_of(record.phase) == street)
        .map(|record| ActionClass::of(record.action));
    Ok(Sample {
        hand_index,
        street,
        in_position: prediction.in_position,
        line: line_key(history, target, street, prediction.in_position),
        last_completed,
        current_street,
        true_bucket: true_bucket as u8,
        combos: prediction.combos.len() as u16,
        p_true: true_weight / total,
        bucket_mass: mass,
        bucket_combos,
        full_line: line_key_through(history, target, street, prediction.in_position, street + 1),
    })
}

/// Simulates every hand in `config`, in parallel, in a fixed order.
pub fn simulate(config: &CalibrationConfig) -> Result<(Vec<Sample>, u64), String> {
    let results = (0..config.hands)
        .into_par_iter()
        .map(|index| simulate_hand(config, index))
        .collect::<Result<Vec<_>, _>>()?;
    let mut decisions = 0;
    let mut samples = Vec::new();
    for (hand_samples, hand_decisions) in results {
        decisions += hand_decisions;
        samples.extend(hand_samples);
    }
    Ok((samples, decisions))
}

// ---------------------------------------------------------------------------
// Fit
// ---------------------------------------------------------------------------

/// Plays one seeded hand and counts, for every bot action, the actor's true
/// hand class (on the board visible at that street) against the action's
/// betting situation, as [`range_table::seat_actions`] derives it from public
/// data. Returns the counts and the number of bot decisions.
pub fn fit_hand(config: &CalibrationConfig, hand_index: u64) -> Result<(FitCounts, u64), String> {
    let (mut hand, mut bots) = deal(config, hand_index)?;
    let hand_id = hand_index + 1;
    // Public frame (seats, blinds, button) captured before any card is shown.
    let spectator = project_hand(&hand, HandId(hand_id), ProjectionAudience::Spectator)
        .map_err(|_| "Invalid spectator projection".to_string())?;
    let first_actor = hand.to_act.ok_or("No first actor")?;
    let mut frame = public_model_input(
        &spectator,
        &[],
        first_actor,
        &hand.seat(first_actor).hole_cards,
    )?;
    let mut decisions = 0;
    while matches!(
        hand.phase,
        MultiwayPhase::Preflop | MultiwayPhase::Flop | MultiwayPhase::Turn | MultiwayPhase::River
    ) {
        let Some(actor) = hand.to_act else {
            break;
        };
        if decisions >= MAX_ACTIONS_PER_HAND as u64 {
            return Err("Simulated hand exceeded the action limit".into());
        }
        let observation = bot_observation(&hand, hand_id, actor)?;
        let action = bots[actor.index()].choose(&observation);
        hand.apply_command(SeatCommand::new(actor, action))
            .map_err(|error| error.to_string())?;
        decisions += 1;
    }
    frame.public_history = hand
        .action_history
        .iter()
        .map(|record| PublicAction {
            phase: record.phase,
            seat: record.seat,
            action: record.action,
            wager_after: record.wager_after,
        })
        .collect();
    let mut counts = FitCounts::default();
    for seat in hand.occupied_seats() {
        let cards = hand.seat(seat).hole_cards.clone();
        let cards = [cards[0], cards[1]];
        for action in range_table::seat_actions(&frame, seat) {
            let visible = range_table::visible_cards(action.street).min(hand.board.len());
            let class = range_table::hand_class(cards, &hand.board[..visible]);
            counts.add(action.situation, class, action.action);
        }
    }
    Ok((counts, decisions))
}

/// Fits the range table on every hand in `config`. Deterministic: hands are
/// merged in index order.
pub fn fit(config: &CalibrationConfig) -> Result<(FitCounts, u64), String> {
    let results = (0..config.hands)
        .into_par_iter()
        .map(|index| fit_hand(config, index))
        .collect::<Result<Vec<_>, _>>()?;
    let mut counts = FitCounts::default();
    let mut decisions = 0;
    for (hand_counts, hand_decisions) in results {
        counts.merge(&hand_counts);
        decisions += hand_decisions;
    }
    Ok((counts, decisions))
}

/// The committed data file: provenance header plus the counts.
pub fn render_fit(config: &CalibrationConfig, counts: &FitCounts, decisions: u64) -> String {
    let opponents = &config.opponents;
    counts.render(&[
        "OpenFelt range model: bot action counts by hand class and betting situation.".into(),
        "Generated; do not edit by hand. Reproduce with:".into(),
        format!(
            "cargo run --release --locked --bin range_calibration -- --fit --hands {} --seed {} > src/trainer/range_table_data.txt",
            config.hands, config.seed
        ),
        format!(
            "{} seats, {}bb, opponents {:?}/{:?}/{:?} (aggression {}, bluff {}, mistake {}); {} hands, {} bot decisions.",
            config.seats,
            config.starting_stack_bb,
            opponents.profile,
            opponents.style,
            opponents.difficulty,
            opponents.aggression,
            opponents.bluff_rate,
            opponents.mistake_rate,
            config.hands,
            decisions
        ),
        "Classes and situations are defined in src/trainer/range_table.rs.".into(),
    ])
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub mean: f64,
    /// Hand-clustered standard error of the mean.
    pub se: f64,
    pub samples: usize,
}

impl Estimate {
    fn of(values: &[(u64, f64)]) -> Self {
        let (mean, se, samples) = clustered_mean(values);
        Self { mean, se, samples }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreetRow {
    pub street: String,
    pub samples: usize,
    pub mean_combos: f64,
    /// Mean bits gained over a uniform guess on the same combinations.
    pub bits_over_uniform: Estimate,
    /// Share of samples where the model put more weight on the true holding than uniform did.
    pub share_above_uniform: f64,
    /// Total variation between mean predicted and observed bucket frequencies.
    pub bucket_tv: f64,
    /// Same distance for a uniform guess over the same combinations.
    pub uniform_bucket_tv: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliceRow {
    pub street: String,
    pub slice: String,
    pub bits_over_uniform: Estimate,
    pub bucket_tv: f64,
    pub uniform_bucket_tv: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketRow {
    pub bucket: String,
    /// Mean model mass on this bucket.
    pub predicted: f64,
    /// Observed frequency of the true holding in this bucket.
    pub observed: f64,
    /// Mean share of combinations in this bucket (what uniform would predict).
    pub uniform: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationTable {
    pub street: String,
    pub slice: String,
    pub samples: usize,
    pub rows: Vec<BucketRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GapCell {
    pub street: String,
    pub slice: String,
    pub bucket: String,
    pub samples: usize,
    pub predicted: f64,
    pub observed: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceRow {
    pub street: String,
    /// The unchanged heuristic, scored on the held-out hands.
    pub heuristic: Estimate,
    /// A bucket-frequency table fitted on the other hands, uniform within a bucket.
    pub bucket_table: Estimate,
    /// The heuristic with one fitted multiplier per bucket and completed-street line.
    pub multiplier_completed_streets: Estimate,
    /// The same multipliers keyed by the line including current-street actions.
    pub multiplier_with_current_street: Estimate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RangeCalibrationReport {
    pub version: u16,
    pub model_version: String,
    pub config: CalibrationConfig,
    pub decisions: u64,
    pub samples: usize,
    pub headline: Vec<StreetRow>,
    pub by_last_completed_action: Vec<SliceRow>,
    pub by_current_street_action: Vec<SliceRow>,
    pub calibration: Vec<CalibrationTable>,
    pub largest_gaps: Vec<GapCell>,
    /// The same, grouped by the seat's action already taken on the current street.
    #[serde(default)]
    pub largest_gaps_current_street: Vec<GapCell>,
    pub held_out_reference: Vec<ReferenceRow>,
    pub notes: Vec<String>,
}

struct BucketSums {
    count: usize,
    predicted: [f64; MAX_BUCKETS],
    observed: [f64; MAX_BUCKETS],
    uniform: [f64; MAX_BUCKETS],
}

impl BucketSums {
    fn new() -> Self {
        Self {
            count: 0,
            predicted: [0.0; MAX_BUCKETS],
            observed: [0.0; MAX_BUCKETS],
            uniform: [0.0; MAX_BUCKETS],
        }
    }
    fn add(&mut self, sample: &Sample) {
        self.count += 1;
        for class in 0..MAX_BUCKETS {
            self.predicted[class] += f64::from(sample.bucket_mass[class]);
            self.uniform[class] +=
                f64::from(sample.bucket_combos[class]) / f64::from(sample.combos);
        }
        self.observed[sample.true_bucket as usize] += 1.0;
    }
    fn means(&self) -> ([f64; MAX_BUCKETS], [f64; MAX_BUCKETS], [f64; MAX_BUCKETS]) {
        let n = self.count.max(1) as f64;
        (
            self.predicted.map(|value| value / n),
            self.observed.map(|value| value / n),
            self.uniform.map(|value| value / n),
        )
    }
    fn tv(&self) -> (f64, f64) {
        let (predicted, observed, uniform) = self.means();
        (
            total_variation(&predicted, &observed),
            total_variation(&uniform, &observed),
        )
    }
}

fn bits(sample: &Sample) -> f64 {
    bits_over_uniform(sample.p_true, usize::from(sample.combos))
}

type SliceGroups = BTreeMap<(u8, Option<ActionClass>), (Vec<(u64, f64)>, BucketSums)>;

fn slice_rows(samples: &[Sample], key: impl Fn(&Sample) -> Option<ActionClass>) -> Vec<SliceRow> {
    let mut groups = SliceGroups::new();
    for sample in samples {
        let entry = groups
            .entry((sample.street, key(sample)))
            .or_insert_with(|| (Vec::new(), BucketSums::new()));
        entry.0.push((sample.hand_index, bits(sample)));
        entry.1.add(sample);
    }
    groups
        .into_iter()
        .map(|((street, slice), (values, sums))| {
            let (bucket_tv, uniform_bucket_tv) = sums.tv();
            SliceRow {
                street: STREETS[street as usize].into(),
                slice: ActionClass::label(slice).into(),
                bits_over_uniform: Estimate::of(&values),
                bucket_tv,
                uniform_bucket_tv,
            }
        })
        .collect()
}

fn calibration_table(street: u8, slice: &str, sums: &BucketSums) -> CalibrationTable {
    let (predicted, observed, uniform) = sums.means();
    CalibrationTable {
        street: STREETS[street as usize].into(),
        slice: slice.into(),
        samples: sums.count,
        rows: bucket_labels(street)
            .iter()
            .enumerate()
            .map(|(class, label)| BucketRow {
                bucket: (*label).into(),
                predicted: predicted[class],
                observed: observed[class],
                uniform: uniform[class],
            })
            .collect(),
    }
}

/// One multiplier per bucket, fitted on training hands, keyed by a line.
/// Applied to a sample, the heuristic's mass on each bucket is scaled by the
/// multiplier and renormalized; the shape within a bucket is unchanged.
pub struct BucketMultipliers {
    street: BTreeMap<u8, [f64; MAX_BUCKETS]>,
    line: BTreeMap<u64, [f64; MAX_BUCKETS]>,
}

impl BucketMultipliers {
    /// `key` picks the line each sample is grouped by.
    pub fn fit<'a>(
        samples: impl Iterator<Item = &'a Sample>,
        key: impl Fn(&Sample) -> u64,
    ) -> Self {
        type Sums = ([f64; MAX_BUCKETS], [f64; MAX_BUCKETS], f64);
        let mut street_sums: BTreeMap<u8, Sums> = BTreeMap::new();
        let mut line_sums: BTreeMap<u64, (u8, Sums)> = BTreeMap::new();
        for sample in samples {
            let add = |sums: &mut Sums| {
                for class in 0..MAX_BUCKETS {
                    sums.0[class] += f64::from(sample.bucket_mass[class]);
                }
                sums.1[sample.true_bucket as usize] += 1.0;
                sums.2 += 1.0;
            };
            add(street_sums.entry(sample.street).or_insert((
                [0.0; MAX_BUCKETS],
                [0.0; MAX_BUCKETS],
                0.0,
            )));
            add(&mut line_sums
                .entry(key(sample))
                .or_insert((sample.street, ([0.0; MAX_BUCKETS], [0.0; MAX_BUCKETS], 0.0)))
                .1);
        }
        // Street level: one pseudo-sample of agreement per bucket.
        let street = street_sums
            .iter()
            .map(|(street, (predicted, observed, _))| {
                let mut ratio = [1.0; MAX_BUCKETS];
                for class in 0..MAX_BUCKETS {
                    ratio[class] = (observed[class] + 1.0) / (predicted[class] + 1.0);
                }
                (*street, ratio)
            })
            .collect::<BTreeMap<_, _>>();
        // Line level: shrink towards the street ratio with CONTEXT_PRIOR_STRENGTH
        // pseudo-samples spread by the line's own predicted shares.
        let line = line_sums
            .into_iter()
            .map(|(key, (street_index, (predicted, observed, count)))| {
                let prior = street[&street_index];
                let mut ratio = [1.0; MAX_BUCKETS];
                for class in 0..MAX_BUCKETS {
                    let share = predicted[class] / count;
                    let pseudo = CONTEXT_PRIOR_STRENGTH * share;
                    if predicted[class] + pseudo > 0.0 {
                        ratio[class] =
                            (observed[class] + pseudo * prior[class]) / (predicted[class] + pseudo);
                    }
                }
                (key, ratio)
            })
            .collect();
        Self { street, line }
    }

    /// Probability of the true holding after rescaling the heuristic's buckets.
    pub fn rescaled_probability(&self, sample: &Sample, key: u64) -> Option<f64> {
        let ratio = self
            .line
            .get(&key)
            .or_else(|| self.street.get(&sample.street))?;
        let total: f64 = (0..MAX_BUCKETS)
            .map(|class| f64::from(sample.bucket_mass[class]) * ratio[class])
            .sum();
        Some(sample.p_true * ratio[sample.true_bucket as usize] / total)
    }
}

/// Bucket-frequency table fitted on training hands, keyed by line context.
struct FittedTable {
    street: BTreeMap<u8, [f64; MAX_BUCKETS]>,
    line: BTreeMap<u64, ([f64; MAX_BUCKETS], f64)>,
}

impl FittedTable {
    fn fit<'a>(samples: impl Iterator<Item = &'a Sample>) -> Self {
        let mut street_counts: BTreeMap<u8, [f64; MAX_BUCKETS]> = BTreeMap::new();
        let mut line_counts: BTreeMap<u64, (u8, [f64; MAX_BUCKETS], f64)> = BTreeMap::new();
        for sample in samples {
            street_counts
                .entry(sample.street)
                .or_insert([0.0; MAX_BUCKETS])[sample.true_bucket as usize] += 1.0;
            let entry =
                line_counts
                    .entry(sample.line)
                    .or_insert((sample.street, [0.0; MAX_BUCKETS], 0.0));
            entry.1[sample.true_bucket as usize] += 1.0;
            entry.2 += 1.0;
        }
        let street = street_counts
            .into_iter()
            .map(|(street, counts)| {
                let classes = bucket_labels(street).len();
                let total: f64 = counts.iter().sum();
                let mut probabilities = [0.0; MAX_BUCKETS];
                for class in 0..classes {
                    probabilities[class] = (counts[class] + 0.5) / (total + 0.5 * classes as f64);
                }
                (street, probabilities)
            })
            .collect::<BTreeMap<_, _>>();
        let line = line_counts
            .into_iter()
            .map(|(key, (street_index, counts, total))| {
                let prior = street[&street_index];
                let mut probabilities = [0.0; MAX_BUCKETS];
                for class in 0..MAX_BUCKETS {
                    probabilities[class] = (counts[class] + CONTEXT_PRIOR_STRENGTH * prior[class])
                        / (total + CONTEXT_PRIOR_STRENGTH);
                }
                (key, (probabilities, total))
            })
            .collect();
        Self { street, line }
    }

    /// Probability of each bucket for this sample's context, restricted to
    /// buckets that hold at least one combination.
    fn bucket_probability(&self, sample: &Sample) -> Option<f64> {
        let probabilities = self
            .line
            .get(&sample.line)
            .map(|(probabilities, _)| *probabilities)
            .or_else(|| self.street.get(&sample.street).copied())?;
        let available: f64 = (0..MAX_BUCKETS)
            .filter(|class| sample.bucket_combos[*class] > 0)
            .map(|class| probabilities[class])
            .sum();
        Some(probabilities[sample.true_bucket as usize] / available)
    }
}

/// Calibration tables (postflop) and the largest bucket gaps for samples
/// grouped by street and `key`.
fn sliced_calibration(
    samples: &[Sample],
    title: &str,
    key: impl Fn(&Sample) -> Option<ActionClass>,
) -> (Vec<CalibrationTable>, Vec<GapCell>) {
    let mut slice_sums: BTreeMap<(u8, Option<ActionClass>), BucketSums> = BTreeMap::new();
    for sample in samples {
        slice_sums
            .entry((sample.street, key(sample)))
            .or_insert_with(BucketSums::new)
            .add(sample);
    }
    let mut tables = Vec::new();
    let mut gaps = Vec::new();
    for ((street, slice), sums) in &slice_sums {
        if *street > 0 {
            tables.push(calibration_table(
                *street,
                &format!("{title}: {}", ActionClass::label(*slice)),
                sums,
            ));
        }
        if sums.count < MIN_CELL_SAMPLES {
            continue;
        }
        let (predicted, observed, _) = sums.means();
        for (class, label) in bucket_labels(*street).iter().enumerate() {
            gaps.push(GapCell {
                street: STREETS[*street as usize].into(),
                slice: ActionClass::label(*slice).into(),
                bucket: (*label).into(),
                samples: sums.count,
                predicted: predicted[class],
                observed: observed[class],
            });
        }
    }
    gaps.sort_by(|left, right| {
        (right.predicted - right.observed)
            .abs()
            .total_cmp(&(left.predicted - left.observed).abs())
    });
    gaps.truncate(12);
    (tables, gaps)
}

/// Builds the full report from simulated samples.
pub fn build_report(
    config: &CalibrationConfig,
    samples: &[Sample],
    decisions: u64,
) -> RangeCalibrationReport {
    let mut headline = Vec::new();
    let mut calibration = Vec::new();
    for street in 0..4u8 {
        let street_samples = samples.iter().filter(|sample| sample.street == street);
        let mut values = Vec::new();
        let mut sums = BucketSums::new();
        let mut above = 0usize;
        let mut combos = 0.0;
        for sample in street_samples {
            let gained = bits(sample);
            values.push((sample.hand_index, gained));
            if gained > 0.0 {
                above += 1;
            }
            combos += f64::from(sample.combos);
            sums.add(sample);
        }
        if values.is_empty() {
            continue;
        }
        let (bucket_tv, uniform_bucket_tv) = sums.tv();
        headline.push(StreetRow {
            street: STREETS[street as usize].into(),
            samples: values.len(),
            mean_combos: combos / values.len() as f64,
            bits_over_uniform: Estimate::of(&values),
            share_above_uniform: above as f64 / values.len() as f64,
            bucket_tv,
            uniform_bucket_tv,
        });
        calibration.push(calibration_table(street, "all", &sums));
    }

    // Calibration within slices by the seat's last completed-street action and
    // by its action already taken on the current street.
    let (completed_tables, largest_gaps) =
        sliced_calibration(samples, "last completed-street action", |s| {
            s.last_completed
        });
    let (current_tables, largest_gaps_current_street) =
        sliced_calibration(samples, "current-street action", |s| s.current_street);
    calibration.extend(completed_tables);
    calibration.extend(current_tables);

    // Held-out reference: fit on even hands, score on odd hands.
    let train = || samples.iter().filter(|sample| sample.hand_index % 2 == 0);
    let table = FittedTable::fit(train());
    let completed = BucketMultipliers::fit(train(), |sample| sample.line);
    let current = BucketMultipliers::fit(train(), |sample| sample.full_line);
    let mut held_out_reference = Vec::new();
    for street in 0..4u8 {
        let mut heuristic = Vec::new();
        let mut bucket_table = Vec::new();
        let mut multiplier_completed = Vec::new();
        let mut multiplier_current = Vec::new();
        for sample in samples
            .iter()
            .filter(|sample| sample.street == street && sample.hand_index % 2 == 1)
        {
            let Some(probability) = table.bucket_probability(sample) else {
                continue;
            };
            let n = usize::from(sample.combos);
            let count = f64::from(sample.bucket_combos[sample.true_bucket as usize]);
            heuristic.push((sample.hand_index, bits(sample)));
            bucket_table.push((sample.hand_index, bits_over_uniform(probability / count, n)));
            let rescaled = |fit: &BucketMultipliers, key| {
                fit.rescaled_probability(sample, key)
                    .map(|p| bits_over_uniform(p, n))
                    .unwrap_or_else(|| bits(sample))
            };
            multiplier_completed.push((sample.hand_index, rescaled(&completed, sample.line)));
            multiplier_current.push((sample.hand_index, rescaled(&current, sample.full_line)));
        }
        if heuristic.is_empty() {
            continue;
        }
        held_out_reference.push(ReferenceRow {
            street: STREETS[street as usize].into(),
            heuristic: Estimate::of(&heuristic),
            bucket_table: Estimate::of(&bucket_table),
            multiplier_completed_streets: Estimate::of(&multiplier_completed),
            multiplier_with_current_street: Estimate::of(&multiplier_current),
        });
    }

    RangeCalibrationReport {
        version: RANGE_CALIBRATION_REPORT_VERSION,
        model_version: COMBO_MODEL_VERSION.into(),
        config: config.clone(),
        decisions,
        samples: samples.len(),
        headline,
        by_last_completed_action: slice_rows(samples, |sample| sample.last_completed),
        by_current_street_action: slice_rows(samples, |sample| sample.current_street),
        calibration,
        largest_gaps,
        largest_gaps_current_street,
        held_out_reference,
        notes: vec![
            "One sample is one live seat modeled at one decision by another seat, using only public data and the deciding seat's own cards for card removal.".into(),
            "Bits over uniform: log2(model probability of the true holding x number of combinations the model weighs). Zero means no better than uniform; negative means worse.".into(),
            "Standard errors treat each hand as one cluster.".into(),
            "Held-out reference: bucket frequencies per line context (street, position flag, the seat's completed-street actions) fitted on even-numbered hands and scored on odd-numbered hands.".into(),
        ],
    }
}

/// Simulates and reports in one call.
pub fn run(config: &CalibrationConfig) -> Result<RangeCalibrationReport, String> {
    let (samples, decisions) = simulate(config)?;
    Ok(build_report(config, &samples, decisions))
}

fn estimate_cell(estimate: &Estimate) -> String {
    format!("{:+.3} ± {:.3}", estimate.mean, estimate.se)
}

/// Renders the report as Markdown tables.
pub fn render_markdown(report: &RangeCalibrationReport) -> String {
    let mut out = String::new();
    let config = &report.config;
    out.push_str(&format!(
        "Model `{}`; {} hands, seed {}, {} seats, {}bb; opponents {:?}/{:?}/{:?} (aggression {}, bluff {}, mistake {}).\n\n",
        report.model_version,
        config.hands,
        config.seed,
        config.seats,
        config.starting_stack_bb,
        config.opponents.profile,
        config.opponents.style,
        config.opponents.difficulty,
        config.opponents.aggression,
        config.opponents.bluff_rate,
        config.opponents.mistake_rate,
    ));
    out.push_str(&format!(
        "{} bot decisions, {} scored predictions. Uncertainty is one hand-clustered standard error.\n\n",
        report.decisions, report.samples
    ));
    out.push_str("| Street | Samples | Mean combos | Bits over uniform | Share above uniform | Bucket TV (model) | Bucket TV (uniform) |\n|---|---:|---:|---:|---:|---:|---:|\n");
    for row in &report.headline {
        out.push_str(&format!(
            "| {} | {} | {:.0} | {} | {:.1}% | {:.3} | {:.3} |\n",
            row.street,
            row.samples,
            row.mean_combos,
            estimate_cell(&row.bits_over_uniform),
            100.0 * row.share_above_uniform,
            row.bucket_tv,
            row.uniform_bucket_tv
        ));
    }
    for (title, rows) in [
        (
            "By the seat's last completed-street action",
            &report.by_last_completed_action,
        ),
        (
            "By the seat's action already taken on the current street",
            &report.by_current_street_action,
        ),
    ] {
        out.push_str(&format!("\n{title}:\n\n| Street | Slice | Samples | Bits over uniform | Bucket TV (model) | Bucket TV (uniform) |\n|---|---|---:|---:|---:|---:|\n"));
        for row in rows {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {:.3} | {:.3} |\n",
                row.street,
                row.slice,
                row.bits_over_uniform.samples,
                estimate_cell(&row.bits_over_uniform),
                row.bucket_tv,
                row.uniform_bucket_tv
            ));
        }
    }
    out.push_str("\nHeld-out reference (fit on even hands, scored on odd hands), bits over uniform:\n\n| Street | Samples | Heuristic | Fitted bucket table | Heuristic x bucket multipliers (completed-street line) | Heuristic x bucket multipliers (line incl. current street) |\n|---|---:|---:|---:|---:|---:|\n");
    for row in &report.held_out_reference {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            row.street,
            row.heuristic.samples,
            estimate_cell(&row.heuristic),
            estimate_cell(&row.bucket_table),
            estimate_cell(&row.multiplier_completed_streets),
            estimate_cell(&row.multiplier_with_current_street)
        ));
    }
    for (title, cells) in [
        ("last completed-street action", &report.largest_gaps),
        ("current-street action", &report.largest_gaps_current_street),
    ] {
        out.push_str(&format!("\nLargest bucket gaps (street x {title}, at least 400 samples):\n\n| Street | Slice | Bucket | Samples | Predicted | Observed |\n|---|---|---|---:|---:|---:|\n"));
        for cell in cells {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {:.3} | {:.3} |\n",
                cell.street, cell.slice, cell.bucket, cell.samples, cell.predicted, cell.observed
            ));
        }
    }
    for table in &report.calibration {
        out.push_str(&format!(
            "\nCalibration, {} ({}), {} samples:\n\n| Bucket | Predicted | Observed | Uniform |\n|---|---:|---:|---:|\n",
            table.street, table.slice, table.samples
        ));
        for row in &table.rows {
            out.push_str(&format!(
                "| {} | {:.3} | {:.3} | {:.3} |\n",
                row.bucket, row.predicted, row.observed, row.uniform
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::deck::Rank;

    fn card(rank: Rank, suit: Suit) -> Card {
        Card::new(rank, suit)
    }

    #[test]
    fn trainer_default_matches_the_trainer_table() {
        let settings = Settings::default();
        let config = CalibrationConfig::trainer_default(10, 1);
        assert_eq!(config.seats, 6);
        assert_eq!(config.seats, settings.seats);
        assert_eq!(settings.big_blind, crate::game::state::BIG_BLIND);
        assert_eq!(settings.small_blind, crate::game::state::SMALL_BLIND);
        assert_eq!(config.starting_stack_bb, 100);
        assert_eq!(
            serde_json::to_string(&config.opponents).unwrap(),
            serde_json::to_string(&PolicySettings::default()).unwrap()
        );
    }

    #[test]
    fn metric_functions_match_hand_computed_values() {
        // Weights 3:1 over two combinations, truth is the heavier one:
        // p = 0.75, uniform = 0.5, gain = log2(1.5).
        let probabilities = normalize(&[3.0, 1.0]);
        assert_eq!(probabilities, vec![0.75, 0.25]);
        assert!((bits_over_uniform(0.75, 2) - 1.5f64.log2()).abs() < 1e-12);
        assert!((bits_over_uniform(0.25, 2) - (-1.0)).abs() < 1e-12);
        assert_eq!(bits_over_uniform(0.25, 4), 0.0);
        // Expected gain when the truth follows the model exactly is the KL
        // divergence from uniform: 0.75*log2(1.5) + 0.25*log2(0.5).
        let expected = 0.75 * 1.5f64.log2() + 0.25 * 0.5f64.log2();
        let simulated = (0.75 * bits_over_uniform(0.75, 2)) + (0.25 * bits_over_uniform(0.25, 2));
        assert!((expected - simulated).abs() < 1e-12);
        assert!((total_variation(&[0.5, 0.5, 0.0], &[0.25, 0.25, 0.5]) - 0.5).abs() < 1e-12);
        assert_eq!(total_variation(&[0.2, 0.8], &[0.2, 0.8]), 0.0);
    }

    #[test]
    fn clustered_standard_error_matches_hand_computation() {
        // Two clusters: {1, 3} and {2}. Mean 2. Cluster residual sums: 0 and 0.
        let (mean, se, n) = clustered_mean(&[(0, 1.0), (0, 3.0), (1, 2.0)]);
        assert_eq!((mean, n), (2.0, 3));
        assert_eq!(se, 0.0);
        // Clusters {0}, {2}: mean 1, residuals -1 and +1, sum of squares 2,
        // se = sqrt(2/1 * 2) / 2 = 1.
        let (mean, se, _) = clustered_mean(&[(0, 0.0), (1, 2.0)]);
        assert_eq!(mean, 1.0);
        assert!((se - 1.0).abs() < 1e-12);
        // Independent singletons reduce to the ordinary standard error.
        let values = [(0, 1.0), (1, 2.0), (2, 3.0), (3, 6.0)];
        let (mean, se, _) = clustered_mean(&values);
        let variance = values.iter().map(|(_, v)| (v - mean).powi(2)).sum::<f64>() / 3.0;
        assert!((se - (variance / 4.0).sqrt()).abs() < 1e-12);
        assert!(clustered_mean(&[]).0.is_nan());
    }

    #[test]
    fn hand_classes_cover_the_expected_holdings() {
        use Rank::*;
        use Suit::*;
        let pairs = |a: Rank, b: Rank, same: bool| {
            [card(a, Spades), card(b, if same { Spades } else { Hearts })]
        };
        assert_eq!(preflop_bucket(pairs(Ten, Ten, false)), 0);
        assert_eq!(preflop_bucket(pairs(Nine, Nine, false)), 2);
        assert_eq!(preflop_bucket(pairs(Ace, Queen, false)), 1);
        assert_eq!(preflop_bucket(pairs(King, Ten, false)), 3);
        assert_eq!(preflop_bucket(pairs(Ace, Five, true)), 4);
        assert_eq!(preflop_bucket(pairs(Eight, Six, true)), 5);
        assert_eq!(preflop_bucket(pairs(Ace, Five, false)), 6);
        assert_eq!(preflop_bucket(pairs(King, Four, true)), 7);
        assert_eq!(preflop_bucket(pairs(Queen, Four, false)), 8);
        assert_eq!(preflop_bucket(pairs(Nine, Four, false)), 9);
        // The ten preflop classes partition all 1,326 holdings.
        let deck = Rank::ALL
            .iter()
            .flat_map(|rank| [Spades, Hearts, Diamonds, Clubs].map(|suit| card(*rank, suit)))
            .collect::<Vec<_>>();
        let mut counts = [0; MAX_BUCKETS];
        for first in 0..deck.len() {
            for second in first + 1..deck.len() {
                counts[preflop_bucket([deck[first], deck[second]]) as usize] += 1;
            }
        }
        assert_eq!(counts.iter().sum::<usize>(), 1_326);
        assert_eq!(counts[0], 5 * 6);
        assert_eq!(counts[1], 2 * 16);

        let board = [card(King, Hearts), card(Seven, Diamonds), card(Two, Hearts)];
        assert_eq!(
            postflop_bucket([card(Ace, Spades), card(Queen, Clubs)], &board),
            0
        );
        assert_eq!(
            postflop_bucket([card(Ace, Hearts), card(Five, Hearts)], &board),
            1
        );
        assert_eq!(
            postflop_bucket([card(Seven, Spades), card(Queen, Clubs)], &board),
            2
        );
        assert_eq!(
            postflop_bucket([card(King, Spades), card(Queen, Clubs)], &board),
            3
        );
        assert_eq!(
            postflop_bucket([card(Ace, Spades), card(Ace, Clubs)], &board),
            3
        );
        assert_eq!(
            postflop_bucket([card(King, Spades), card(Seven, Clubs)], &board),
            4
        );
        assert_eq!(
            postflop_bucket([card(Seven, Spades), card(Seven, Clubs)], &board),
            5
        );
        let straight_board = [card(Eight, Hearts), card(Nine, Diamonds), card(Two, Clubs)];
        assert_eq!(
            postflop_bucket([card(Ten, Spades), card(Jack, Clubs)], &straight_board),
            1
        );
        // River draws no longer count.
        let river = [
            card(King, Hearts),
            card(Seven, Diamonds),
            card(Two, Hearts),
            card(Three, Clubs),
            card(Nine, Spades),
        ];
        assert_eq!(
            postflop_bucket([card(Ace, Hearts), card(Five, Hearts)], &river),
            0
        );
    }

    fn tiny_sample(hand_index: u64, true_bucket: u8) -> Sample {
        // Four combinations, two per bucket, model weights 1:1:1:1, so the
        // model puts half its mass on each bucket.
        let mut bucket_mass = [0.0; MAX_BUCKETS];
        bucket_mass[0] = 0.5;
        bucket_mass[1] = 0.5;
        let mut bucket_combos = [0; MAX_BUCKETS];
        bucket_combos[0] = 2;
        bucket_combos[1] = 2;
        Sample {
            hand_index,
            street: 1,
            in_position: false,
            line: 7,
            last_completed: None,
            current_street: None,
            true_bucket,
            combos: 4,
            p_true: 0.25,
            bucket_mass,
            bucket_combos,
            full_line: 8,
        }
    }

    #[test]
    fn bucket_multipliers_move_mass_towards_observed_frequencies() {
        // Truth lands in bucket 0 three times out of four.
        let samples = [
            tiny_sample(0, 0),
            tiny_sample(1, 0),
            tiny_sample(2, 0),
            tiny_sample(3, 1),
        ];
        let fit = BucketMultipliers::fit(samples.iter(), |sample| sample.line);
        // Street ratios: (3 + 1) / (2 + 1) and (1 + 1) / (2 + 1).
        // Line ratios with 20 pseudo-samples at share 0.5:
        // (3 + 10 * 4/3) / (2 + 10) and (1 + 10 * 2/3) / (2 + 10).
        let up = (3.0 + 10.0 * 4.0 / 3.0) / 12.0;
        let down = (1.0 + 10.0 * 2.0 / 3.0) / 12.0;
        let expected_bucket_zero = 0.25 * up / (0.5 * up + 0.5 * down);
        let got = fit.rescaled_probability(&samples[0], 7).unwrap();
        assert!((got - expected_bucket_zero).abs() < 1e-6, "{got}");
        assert!(got > samples[0].p_true);
        // An unseen line falls back to the street ratios.
        let street_up = 4.0 / 3.0;
        let street_down = 2.0 / 3.0;
        let fallback = fit.rescaled_probability(&samples[3], 99).unwrap();
        let expected = 0.25 * street_down / (0.5 * street_up + 0.5 * street_down);
        assert!((fallback - expected).abs() < 1e-6, "{fallback}");
        // The report pieces agree with the hand computation: uniform gain is
        // zero because the model is flat inside each sample.
        assert_eq!(bits(&samples[0]), 0.0);
    }

    #[test]
    fn line_keys_round_trip_to_readable_lines() {
        let seat0 = SeatId::new(0).unwrap();
        let seat1 = SeatId::new(1).unwrap();
        let record = |phase, seat, action| MultiwayActionRecord {
            sequence: 0,
            phase,
            seat,
            action,
            wager_after: 0,
        };
        let history = vec![
            record(MultiwayPhase::Preflop, seat0, Action::Raise(6)),
            record(MultiwayPhase::Preflop, seat1, Action::Call(4)),
            record(MultiwayPhase::Preflop, seat0, Action::Call(12)),
            record(MultiwayPhase::Flop, seat0, Action::Check),
            record(MultiwayPhase::Turn, seat0, Action::Bet(10)),
        ];
        assert_eq!(
            describe_line(line_key(&history, seat0, 0, false)),
            "preflop OOP [-]"
        );
        assert_eq!(
            describe_line(line_key(&history, seat0, 2, true)),
            "turn IP [BC/X]"
        );
        assert_eq!(
            describe_line(line_key(&history, seat1, 3, false)),
            "river OOP [C//]"
        );
        assert_ne!(
            line_key(&history, seat0, 2, true),
            line_key(&history, seat0, 2, false)
        );
    }

    #[test]
    fn same_seed_gives_the_same_report_and_another_seed_does_not() {
        let config = CalibrationConfig::trainer_default(12, 7);
        let first = run(&config).unwrap();
        let second = run(&config).unwrap();
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
        assert_eq!(render_markdown(&first), render_markdown(&second));
        assert!(first.samples > 12);
        assert_eq!(first.headline[0].street, "preflop");
        let other = run(&CalibrationConfig::trainer_default(12, 8)).unwrap();
        assert_ne!(first.samples, 0);
        assert_ne!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&other).unwrap()
        );
        assert!(render_markdown(&first).contains("Bits over uniform"));
    }

    #[test]
    fn fit_is_deterministic_and_counts_every_bot_action() {
        let config = CalibrationConfig::trainer_default(40, 3);
        let (counts, decisions) = fit(&config).unwrap();
        let (again, _) = fit(&config).unwrap();
        assert_eq!(counts, again);
        let counted: u64 = counts.cells.values().flat_map(|cell| cell.iter()).sum();
        assert_eq!(counted, decisions);
        let text = render_fit(&config, &counts, decisions);
        assert!(text.contains("--fit --hands 40 --seed 3"));
        assert_eq!(FitCounts::parse(&text).unwrap(), counts);
        let (other, _) = fit(&CalibrationConfig::trainer_default(40, 4)).unwrap();
        assert_ne!(counts, other);
    }

    /// Plays a seeded hand to a postflop decision with at least two live seats.
    fn postflop_spot() -> (MultiwayHand, SeatId, SeatId) {
        let config = CalibrationConfig::trainer_default(1, 3);
        for index in 0..200u64 {
            let table = TableSize::new(6).unwrap();
            let stacks = table.seats().map(|seat| (seat, 200)).collect::<Vec<_>>();
            let mut hand = MultiwayHand::new_seeded_with_forced_posts(
                table,
                SeatId::new((index % 6) as u8).unwrap(),
                &stacks,
                &[],
                mix(config.seed, index),
            )
            .unwrap();
            let mut bots = table
                .seats()
                .map(|seat| {
                    Opponent::new(u64::from(seat.as_u8()) + index, config.opponents.clone())
                })
                .collect::<Vec<_>>();
            while let Some(actor) = hand.to_act {
                if matches!(hand.phase, MultiwayPhase::Turn) {
                    let target = hand.occupied_seats().find(|seat| {
                        *seat != actor && hand.seat(*seat).participation == HandParticipation::Live
                    });
                    if let Some(target) = target {
                        return (hand, actor, target);
                    }
                }
                let observation = bot_observation(&hand, 1, actor).unwrap();
                let action = bots[actor.index()].choose(&observation);
                hand.apply_command(SeatCommand::new(actor, action)).unwrap();
            }
        }
        panic!("no turn decision found");
    }

    #[test]
    fn model_input_is_public_and_ignores_the_target_hidden_cards() {
        let (hand, observer, target) = postflop_spot();
        let spectator = project_hand(&hand, HandId(1), ProjectionAudience::Spectator).unwrap();
        let input = public_model_input(
            &spectator,
            &hand.action_history,
            observer,
            &hand.seat(observer).hole_cards,
        )
        .unwrap();
        // The input carries the observer's cards and nothing private of anyone else.
        assert_eq!(input.hole_cards, hand.seat(observer).hole_cards);
        let serialized = serde_json::to_string(&input).unwrap();
        for seat in hand.occupied_seats().filter(|seat| *seat != observer) {
            for hidden in &hand.seat(seat).hole_cards {
                if !hand.board.contains(hidden) {
                    let mut other = input.clone();
                    other.hole_cards.clear();
                    assert!(!serde_json::to_string(&other)
                        .unwrap()
                        .contains(&serde_json::to_string(hidden).unwrap()));
                }
            }
        }
        assert!(serialized.contains("public_history"));

        // A player projection, which carries hole cards, is refused.
        let player = project_hand(&hand, HandId(1), ProjectionAudience::Player(observer)).unwrap();
        assert!(
            public_model_input(&player, &hand.action_history, observer, &input.hole_cards).is_err()
        );
        let mut leaky = spectator.clone();
        leaky.seats[target.index()].hole_cards = Some(hand.seat(target).hole_cards.clone());
        assert!(
            public_model_input(&leaky, &hand.action_history, observer, &input.hole_cards).is_err()
        );

        // Swapping the target's hidden cards for unused cards changes neither
        // the model input nor the model's prediction.
        let baseline = model_prediction(&hand, 1, observer, target).unwrap();
        let used = hand
            .occupied_seats()
            .flat_map(|seat| hand.seat(seat).hole_cards.clone())
            .chain(hand.board.iter().copied())
            .collect::<Vec<_>>();
        let unused = Rank::ALL
            .iter()
            .flat_map(|rank| {
                [Suit::Spades, Suit::Hearts, Suit::Diamonds, Suit::Clubs]
                    .map(|suit| card(*rank, suit))
            })
            .filter(|card| !used.contains(card))
            .take(2)
            .collect::<Vec<_>>();
        let mut swapped = hand.clone();
        swapped.seats[target.index()].as_mut().unwrap().hole_cards = unused;
        let swapped_spectator =
            project_hand(&swapped, HandId(1), ProjectionAudience::Spectator).unwrap();
        assert_eq!(
            public_model_input(
                &swapped_spectator,
                &swapped.action_history,
                observer,
                &swapped.seat(observer).hole_cards
            )
            .unwrap(),
            input
        );
        assert_eq!(
            model_prediction(&swapped, 1, observer, target).unwrap(),
            baseline
        );
    }
}
