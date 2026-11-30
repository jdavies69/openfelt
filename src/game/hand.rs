use super::deck::{Card, Rank};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HandRank {
    HighCard = 0,
    Pair = 1,
    TwoPair = 2,
    ThreeOfAKind = 3,
    Straight = 4,
    Flush = 5,
    FullHouse = 6,
    FourOfAKind = 7,
    StraightFlush = 8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandEvaluation {
    pub rank: HandRank,
    /// Category-defining ranks followed by every remaining kicker, strongest first.
    pub kickers: Vec<Rank>,
    pub description: String,
}

impl HandEvaluation {
    /// Returns a normalized strength value between 0.0 and 1.0
    pub fn strength(&self) -> f64 {
        let base = self.rank as u32 as f64 / 8.0;
        let kicker_bonus = if !self.kickers.is_empty() {
            (self.kickers[0] as u32 as f64 - 2.0) / 12.0 * 0.1
        } else {
            0.0
        };
        (base + kicker_bonus).min(1.0)
    }
}

pub fn evaluate_hand(hole_cards: &[Card], board: &[Card]) -> HandEvaluation {
    let mut all_cards: Vec<Card> = hole_cards.to_vec();
    all_cards.extend(board);

    if all_cards.len() < 5 {
        return evaluate_partial(&all_cards);
    }

    evaluate_best_five(hole_cards, board)
        .map(|(evaluation, _)| evaluation)
        .unwrap_or_else(|| HandEvaluation {
            rank: HandRank::HighCard,
            kickers: vec![],
            description: "Unknown".to_string(),
        })
}

/// Returns the evaluated hand and one deterministic five-card realization of
/// it. This is suitable for showing which cards play after those cards are
/// legitimately visible; callers must still enforce projection privacy.
pub fn evaluate_best_five(
    hole_cards: &[Card],
    board: &[Card],
) -> Option<(HandEvaluation, Vec<Card>)> {
    let mut all_cards = hole_cards.to_vec();
    all_cards.extend(board);
    let mut best: Option<(HandEvaluation, Vec<Card>)> = None;
    for cards in combinations(&all_cards, 5) {
        let evaluation = evaluate_five(&cards);
        let replaces = best.as_ref().is_none_or(|(current, _)| {
            evaluation
                .rank
                .cmp(&current.rank)
                .then_with(|| evaluation.kickers.cmp(&current.kickers))
                .is_gt()
        });
        if replaces {
            best = Some((evaluation, cards));
        }
    }
    best
}

/// A compact, allocation-free showdown value for five to seven cards.
///
/// Higher values beat lower values and equal values tie. The ordering is the
/// same as comparing `evaluate_hand` results by `(rank, kickers)`, which is how
/// showdowns are settled; the tests below check this over a large seeded
/// sample. The category sits in bits 20..24 and up to five kicker ranks follow
/// in four-bit groups, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandValue(u32);

impl HandValue {
    pub fn category(self) -> HandRank {
        match self.0 >> 20 {
            0 => HandRank::HighCard,
            1 => HandRank::Pair,
            2 => HandRank::TwoPair,
            3 => HandRank::ThreeOfAKind,
            4 => HandRank::Straight,
            5 => HandRank::Flush,
            6 => HandRank::FullHouse,
            7 => HandRank::FourOfAKind,
            _ => HandRank::StraightFlush,
        }
    }

    fn pack(category: HandRank, kickers: &[u32]) -> Self {
        let mut value = (category as u32) << 20;
        for (index, kicker) in kickers.iter().take(5).enumerate() {
            value |= kicker << (16 - 4 * index);
        }
        Self(value)
    }
}

/// One bit per card: bit `16 * suit + rank`, with ranks numbered 2 to 14.
/// Distinct cards never share a bit, so `a & b != 0` means the sets collide.
pub fn card_bit(card: Card) -> u64 {
    let suit = match card.suit {
        super::deck::Suit::Spades => 0,
        super::deck::Suit::Hearts => 1,
        super::deck::Suit::Diamonds => 2,
        super::deck::Suit::Clubs => 3,
    };
    1u64 << (16 * suit + card.rank as u32)
}

pub fn cards_bits(cards: &[Card]) -> u64 {
    cards.iter().fold(0, |bits, card| bits | card_bit(*card))
}

/// Fast showdown value of five to seven distinct cards.
pub fn hand_value(cards: &[Card]) -> HandValue {
    debug_assert!((5..=7).contains(&cards.len()));
    hand_value_from_bits(cards_bits(cards))
}

/// Fast showdown value of a card set built with [`card_bit`]. The set must
/// hold five to seven distinct cards. With at most seven cards a flush rules
/// out four of a kind and a full house, so the flush test can come first.
pub fn hand_value_from_bits(bits: u64) -> HandValue {
    debug_assert!((5..=7).contains(&bits.count_ones()));
    let suits = [
        (bits & 0xFFFF) as u32,
        ((bits >> 16) & 0xFFFF) as u32,
        ((bits >> 32) & 0xFFFF) as u32,
        ((bits >> 48) & 0xFFFF) as u32,
    ];
    for suit in suits {
        if suit.count_ones() >= 5 {
            if let Some(high) = straight_high_bit(suit) {
                return HandValue::pack(HandRank::StraightFlush, &[high]);
            }
            return HandValue::pack(HandRank::Flush, &top_ranks(suit, 5));
        }
    }
    let [s0, s1, s2, s3] = suits;
    let any = s0 | s1 | s2 | s3;
    let four = s0 & s1 & s2 & s3;
    let three_plus = (s0 & s1 & s2) | (s0 & s1 & s3) | (s0 & s2 & s3) | (s1 & s2 & s3);
    let two_plus = (s0 & s1) | (s0 & s2) | (s0 & s3) | (s1 & s2) | (s1 & s3) | (s2 & s3);
    if four != 0 {
        let quad = highest(four);
        let kicker = highest(any & !(1 << quad));
        return HandValue::pack(HandRank::FourOfAKind, &[quad, kicker]);
    }
    if three_plus != 0 {
        let trips = highest(three_plus);
        let paired = two_plus & !(1 << trips);
        if paired != 0 {
            return HandValue::pack(HandRank::FullHouse, &[trips, highest(paired)]);
        }
    }
    if let Some(high) = straight_high_bit(any) {
        return HandValue::pack(HandRank::Straight, &[high]);
    }
    if three_plus != 0 {
        let trips = highest(three_plus);
        let rest = top_ranks(any & !(1 << trips), 2);
        return HandValue::pack(HandRank::ThreeOfAKind, &[trips, rest[0], rest[1]]);
    }
    if two_plus.count_ones() >= 2 {
        let high = highest(two_plus);
        let low = highest(two_plus & !(1 << high));
        let kicker = highest(any & !(1 << high) & !(1 << low));
        return HandValue::pack(HandRank::TwoPair, &[high, low, kicker]);
    }
    if two_plus != 0 {
        let pair = highest(two_plus);
        let rest = top_ranks(any & !(1 << pair), 3);
        return HandValue::pack(HandRank::Pair, &[pair, rest[0], rest[1], rest[2]]);
    }
    HandValue::pack(HandRank::HighCard, &top_ranks(any, 5))
}

fn highest(mask: u32) -> u32 {
    debug_assert!(mask != 0);
    31 - mask.leading_zeros()
}

/// The `count` highest ranks in a mask, strongest first, without allocating.
fn top_ranks(mut mask: u32, count: usize) -> [u32; 5] {
    let mut ranks = [0; 5];
    for slot in ranks.iter_mut().take(count) {
        if mask == 0 {
            break;
        }
        *slot = highest(mask);
        mask &= !(1 << *slot);
    }
    ranks
}

/// High rank of the best straight in a rank mask, treating the ace as one too.
fn straight_high_bit(mask: u32) -> Option<u32> {
    let with_low_ace = mask | ((mask >> 14) & 1) << 1;
    let runs = with_low_ace
        & (with_low_ace << 1)
        & (with_low_ace << 2)
        & (with_low_ace << 3)
        & (with_low_ace << 4);
    (runs != 0).then(|| highest(runs))
}

fn evaluate_partial(cards: &[Card]) -> HandEvaluation {
    // Handle empty cards case
    if cards.is_empty() {
        return HandEvaluation {
            rank: HandRank::HighCard,
            kickers: vec![],
            description: "No cards".to_string(),
        };
    }

    // For partial boards, estimate hand strength
    let mut rank_counts: HashMap<Rank, u8> = HashMap::new();
    for card in cards {
        *rank_counts.entry(card.rank).or_insert(0) += 1;
    }

    let mut pairs = 0;
    let mut trips = false;
    let mut highest_paired_rank = None;

    for (&rank, &count) in &rank_counts {
        match count {
            2 => {
                pairs += 1;
                if highest_paired_rank.is_none() || rank > highest_paired_rank.unwrap() {
                    highest_paired_rank = Some(rank);
                }
            }
            3 => trips = true,
            4 => {
                return HandEvaluation {
                    rank: HandRank::FourOfAKind,
                    kickers: vec![rank],
                    description: format!("Four of a kind, {}", rank_name(rank)),
                }
            }
            _ => {}
        }
    }

    if trips {
        let trip_rank = rank_counts
            .iter()
            .find(|(_, &c)| c == 3)
            .map(|(&r, _)| r)
            .unwrap();
        return HandEvaluation {
            rank: HandRank::ThreeOfAKind,
            kickers: vec![trip_rank],
            description: format!("Three of a kind, {}", rank_name(trip_rank)),
        };
    }

    if pairs >= 2 {
        return HandEvaluation {
            rank: HandRank::TwoPair,
            kickers: highest_paired_rank.into_iter().collect(),
            description: "Two pair".to_string(),
        };
    }

    if pairs == 1 {
        let pair_rank = highest_paired_rank.unwrap();
        return HandEvaluation {
            rank: HandRank::Pair,
            kickers: vec![pair_rank],
            description: format!("Pair of {}", rank_name(pair_rank)),
        };
    }

    let mut ranks: Vec<Rank> = cards.iter().map(|c| c.rank).collect();
    ranks.sort_by(|a, b| b.cmp(a));

    let high_card = ranks[0];
    HandEvaluation {
        rank: HandRank::HighCard,
        kickers: ranks,
        description: format!("{} high", rank_name(high_card)),
    }
}

fn evaluate_five(cards: &[Card]) -> HandEvaluation {
    let mut rank_counts: HashMap<Rank, u8> = HashMap::new();
    let mut suit_counts: HashMap<super::deck::Suit, u8> = HashMap::new();

    for card in cards {
        *rank_counts.entry(card.rank).or_insert(0) += 1;
        *suit_counts.entry(card.suit).or_insert(0) += 1;
    }

    let is_flush = suit_counts.values().any(|&c| c >= 5);

    let mut ranks: Vec<Rank> = cards.iter().map(|c| c.rank).collect();
    ranks.sort_by(|a, b| b.cmp(a));
    ranks.dedup();

    let straight_high = check_straight(&ranks);

    // Check for straight flush
    if is_flush {
        if let Some(high) = straight_high {
            return HandEvaluation {
                rank: HandRank::StraightFlush,
                kickers: vec![high],
                description: format!("{} high straight flush", rank_name(high)),
            };
        }
    }

    // Four of a kind
    if let Some((&rank, _)) = rank_counts.iter().find(|(_, &c)| c == 4) {
        return HandEvaluation {
            rank: HandRank::FourOfAKind,
            kickers: std::iter::once(rank)
                .chain(ranks.iter().copied().filter(|&other| other != rank))
                .collect(),
            description: format!("Four of a kind, {}", rank_name(rank)),
        };
    }

    // Full house
    let trips = rank_counts.iter().find(|(_, &c)| c == 3).map(|(&r, _)| r);
    let pair = rank_counts.iter().find(|(_, &c)| c == 2).map(|(&r, _)| r);

    if let (Some(trips), Some(pair)) = (trips, pair) {
        return HandEvaluation {
            rank: HandRank::FullHouse,
            kickers: vec![trips, pair],
            description: format!(
                "Full house, {} full of {}",
                rank_name(trips),
                rank_name(pair)
            ),
        };
    }

    if is_flush {
        return HandEvaluation {
            rank: HandRank::Flush,
            kickers: ranks.clone(),
            description: format!("{} high flush", rank_name(ranks[0])),
        };
    }

    if let Some(high) = straight_high {
        return HandEvaluation {
            rank: HandRank::Straight,
            kickers: vec![high],
            description: format!("{} high straight", rank_name(high)),
        };
    }

    if let Some(trip_rank) = trips {
        return HandEvaluation {
            rank: HandRank::ThreeOfAKind,
            kickers: std::iter::once(trip_rank)
                .chain(ranks.iter().copied().filter(|&rank| rank != trip_rank))
                .collect(),
            description: format!("Three of a kind, {}", rank_name(trip_rank)),
        };
    }

    // Two pair
    let pairs: Vec<Rank> = rank_counts
        .iter()
        .filter(|(_, &c)| c == 2)
        .map(|(&r, _)| r)
        .collect();

    if pairs.len() >= 2 {
        let mut sorted_pairs = pairs.clone();
        sorted_pairs.sort_by(|a, b| b.cmp(a));
        let high_pair = sorted_pairs[0];
        let low_pair = sorted_pairs[1];
        sorted_pairs.extend(
            ranks
                .iter()
                .copied()
                .filter(|&rank| rank != high_pair && rank != low_pair),
        );
        return HandEvaluation {
            rank: HandRank::TwoPair,
            kickers: sorted_pairs,
            description: format!(
                "Two pair, {} and {}",
                rank_name(high_pair),
                rank_name(low_pair)
            ),
        };
    }

    // One pair
    if pairs.len() == 1 {
        return HandEvaluation {
            rank: HandRank::Pair,
            kickers: std::iter::once(pairs[0])
                .chain(ranks.iter().copied().filter(|&rank| rank != pairs[0]))
                .collect(),
            description: format!("Pair of {}", rank_name(pairs[0])),
        };
    }

    // High card
    HandEvaluation {
        rank: HandRank::HighCard,
        kickers: ranks,
        description: format!(
            "{} high",
            rank_name(cards.iter().map(|c| c.rank).max().unwrap())
        ),
    }
}

/// Returns the high card of the straight if one exists, None otherwise.
/// For a wheel (A-2-3-4-5), returns Five (not Ace) since it's the lowest straight.
fn check_straight(sorted_ranks: &[Rank]) -> Option<Rank> {
    if sorted_ranks.len() < 5 {
        return None;
    }

    // Check for wheel (A-2-3-4-5) - returns Five as high card
    let values: Vec<u8> = sorted_ranks.iter().map(|r| *r as u8).collect();
    if values.contains(&14)
        && values.contains(&2)
        && values.contains(&3)
        && values.contains(&4)
        && values.contains(&5)
    {
        return Some(Rank::Five);
    }

    // Check for regular straight
    for window in sorted_ranks.windows(5) {
        let vals: Vec<u8> = window.iter().map(|r| *r as u8).collect();
        if vals[0] as i8 - vals[4] as i8 == 4 {
            return Some(window[0]); // Highest card in the window
        }
    }

    None
}

fn combinations(cards: &[Card], k: usize) -> Vec<Vec<Card>> {
    if k == 0 {
        return vec![vec![]];
    }
    if cards.len() < k {
        return vec![];
    }

    let mut result = Vec::new();
    for (i, &card) in cards.iter().enumerate() {
        let rest = &cards[i + 1..];
        for mut combo in combinations(rest, k - 1) {
            combo.insert(0, card);
            result.push(combo);
        }
    }
    result
}

fn rank_name(rank: Rank) -> &'static str {
    match rank {
        Rank::Two => "twos",
        Rank::Three => "threes",
        Rank::Four => "fours",
        Rank::Five => "fives",
        Rank::Six => "sixes",
        Rank::Seven => "sevens",
        Rank::Eight => "eights",
        Rank::Nine => "nines",
        Rank::Ten => "tens",
        Rank::Jack => "jacks",
        Rank::Queen => "queens",
        Rank::King => "kings",
        Rank::Ace => "aces",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::deck::Suit;

    #[test]
    fn test_pair() {
        let cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Spades),
        ];
        let eval = evaluate_five(&cards);
        assert_eq!(eval.rank, HandRank::Pair);
    }

    #[test]
    fn test_flush() {
        let cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
        ];
        let eval = evaluate_five(&cards);
        assert_eq!(eval.rank, HandRank::Flush);
    }

    #[test]
    fn test_straight() {
        let cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Spades),
        ];
        let eval = evaluate_five(&cards);
        assert_eq!(eval.rank, HandRank::Straight);
    }

    #[test]
    fn test_wheel_straight() {
        // Wheel: A-2-3-4-5 should have Five as high card
        let wheel = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Spades),
        ];
        let wheel_eval = evaluate_five(&wheel);
        assert_eq!(wheel_eval.rank, HandRank::Straight);
        assert_eq!(wheel_eval.kickers[0], Rank::Five);

        // Six-high straight: 2-3-4-5-6 should beat wheel
        let six_high = vec![
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Spades),
        ];
        let six_eval = evaluate_five(&six_high);
        assert_eq!(six_eval.rank, HandRank::Straight);
        assert_eq!(six_eval.kickers[0], Rank::Six);

        // Six-high should beat wheel (Five < Six)
        assert!(six_eval.kickers > wheel_eval.kickers);
    }

    #[test]
    fn best_five_identifies_the_cards_that_play() {
        let hole = [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
        ];
        let board = [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Spades),
        ];

        let (evaluation, cards) = evaluate_best_five(&hole, &board).unwrap();
        assert_eq!(evaluation.rank, HandRank::Straight);
        assert_eq!(cards, board);
    }

    #[test]
    fn best_five_two_pair_uses_the_ace_from_the_played_hand() {
        use Rank::*;
        use Suit::*;
        let hole = [Card::new(Jack, Spades), Card::new(Two, Hearts)];
        let board = [
            Card::new(Four, Spades),
            Card::new(Two, Diamonds),
            Card::new(Ace, Spades),
            Card::new(Six, Diamonds),
            Card::new(Jack, Hearts),
        ];
        let (evaluation, cards) = evaluate_best_five(&hole, &board).unwrap();
        assert_eq!(evaluation.rank, HandRank::TwoPair);
        assert_eq!(evaluation.kickers, [Jack, Two, Ace]);
        assert_eq!(cards, [hole[0], hole[1], board[1], board[2], board[4]]);
        // Selection strength must not depend on deal/enumeration order.
        let mut reversed = board;
        reversed.reverse();
        let (other, other_cards) = evaluate_best_five(&hole, &reversed).unwrap();
        assert_eq!(evaluation, other);
        assert!(cards.iter().all(|card| other_cards.contains(card)));
    }

    #[test]
    fn complete_kicker_vectors_break_every_duplicate_rank_tie() {
        use Rank::*;
        let cases = [
            (
                HandRank::Pair,
                [Jack, Jack, Ace, King, Nine],
                [Jack, Jack, Ace, King, Eight],
                vec![Jack, Ace, King, Nine],
            ),
            (
                HandRank::TwoPair,
                [Jack, Jack, Two, Two, Ace],
                [Jack, Jack, Two, Two, King],
                vec![Jack, Two, Ace],
            ),
            (
                HandRank::ThreeOfAKind,
                [Jack, Jack, Jack, Ace, King],
                [Jack, Jack, Jack, Ace, Queen],
                vec![Jack, Ace, King],
            ),
            (
                HandRank::FourOfAKind,
                [Jack, Jack, Jack, Jack, Ace],
                [Jack, Jack, Jack, Jack, King],
                vec![Jack, Ace],
            ),
        ];
        for (category, stronger, weaker, expected) in cases {
            let make_cards = |ranks: [Rank; 5]| {
                let suits = [
                    Suit::Spades,
                    Suit::Hearts,
                    Suit::Diamonds,
                    Suit::Clubs,
                    Suit::Spades,
                ];
                std::array::from_fn::<_, 5, _>(|i| Card::new(ranks[i], suits[i]))
            };
            let strong_cards = make_cards(stronger);
            let weak_cards = make_cards(weaker);
            let strong = evaluate_hand(&strong_cards[..2], &strong_cards[2..]);
            let weak = evaluate_hand(&weak_cards[..2], &weak_cards[2..]);
            assert_eq!(strong.rank, category);
            assert_eq!(weak.rank, category);
            assert_eq!(strong.kickers, expected);
            assert!(strong.kickers > weak.kickers, "{category:?}");
        }
    }

    #[test]
    fn board_two_pair_with_ace_kicker_still_ties_unplayed_hole_cards() {
        use Rank::*;
        use Suit::*;
        let board = [
            (Jack, Spades),
            (Jack, Hearts),
            (Two, Spades),
            (Two, Hearts),
            (Ace, Clubs),
        ]
        .map(|(rank, suit)| Card::new(rank, suit));
        for hole in [
            [Card::new(Four, Clubs), Card::new(Five, Diamonds)],
            [Card::new(Six, Clubs), Card::new(Seven, Diamonds)],
        ] {
            let (evaluation, cards) = evaluate_best_five(&hole, &board).unwrap();
            assert_eq!(evaluation.kickers, [Jack, Two, Ace]);
            assert_eq!(cards, board);
        }
    }

    #[test]
    fn test_straight_flush() {
        // Royal flush: A♠ K♠ Q♠ J♠ T♠
        let royal = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Ten, Suit::Spades),
        ];
        let eval = evaluate_five(&royal);
        assert_eq!(eval.rank, HandRank::StraightFlush);
        assert_eq!(eval.kickers[0], Rank::Ace);
    }

    #[test]
    fn test_straight_with_mixed_suits_is_not_straight_flush() {
        // A♠ K♠ Q♠ J♠ T♥ - straight but only 4 same suit (not flush, not straight flush)
        let cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Ten, Suit::Hearts), // Different suit
        ];
        let eval = evaluate_five(&cards);
        // This is just a straight, not a flush (only 4 spades)
        assert_eq!(eval.rank, HandRank::Straight);
    }

    fn seeded_deals(seed: u64, count: usize, size: usize) -> Vec<Vec<Card>> {
        use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
        let suits = [Suit::Spades, Suit::Hearts, Suit::Diamonds, Suit::Clubs];
        let deck: Vec<Card> = suits
            .iter()
            .flat_map(|suit| Rank::ALL.map(|rank| Card::new(rank, *suit)))
            .collect();
        let mut rng = StdRng::seed_from_u64(seed);
        (0..count)
            .map(|_| deck.choose_multiple(&mut rng, size).copied().collect())
            .collect()
    }

    fn reference_value(cards: &[Card]) -> HandValue {
        let evaluation = evaluate_hand(&cards[..2], &cards[2..]);
        let kickers: Vec<u32> = evaluation.kickers.iter().map(|rank| *rank as u32).collect();
        assert!(kickers.len() <= 5, "{evaluation:?}");
        HandValue::pack(evaluation.rank, &kickers)
    }

    #[test]
    fn fast_value_matches_the_reference_evaluator_on_seeded_deals() {
        for size in 5..=7 {
            let deals = seeded_deals(0x5EED + size as u64, 40_000, size);
            for cards in &deals {
                let fast = hand_value(cards);
                assert_eq!(fast, reference_value(cards), "{cards:?}");
                assert_eq!(
                    fast.category(),
                    evaluate_hand(&cards[..2], &cards[2..]).rank
                );
            }
        }
    }

    #[test]
    fn fast_value_orders_hands_like_the_showdown_comparison() {
        let deals = seeded_deals(77, 20_000, 7);
        for pair in deals.chunks(2) {
            let left = evaluate_hand(&pair[0][..2], &pair[0][2..]);
            let right = evaluate_hand(&pair[1][..2], &pair[1][2..]);
            let reference = left
                .rank
                .cmp(&right.rank)
                .then_with(|| left.kickers.cmp(&right.kickers));
            assert_eq!(hand_value(&pair[0]).cmp(&hand_value(&pair[1])), reference);
        }
    }

    #[test]
    fn fast_value_handles_every_category_and_the_wheel() {
        use Rank::*;
        use Suit::*;
        let hand = |cards: &[(Rank, Suit)]| {
            hand_value(
                &cards
                    .iter()
                    .map(|(rank, suit)| Card::new(*rank, *suit))
                    .collect::<Vec<_>>(),
            )
        };
        let cases = [
            (
                hand(&[
                    (Ace, Hearts),
                    (Two, Hearts),
                    (Three, Hearts),
                    (Four, Hearts),
                    (Five, Hearts),
                    (King, Clubs),
                    (King, Spades),
                ]),
                HandRank::StraightFlush,
            ),
            (
                hand(&[
                    (Nine, Hearts),
                    (Nine, Clubs),
                    (Nine, Spades),
                    (Nine, Diamonds),
                    (Two, Hearts),
                    (Three, Clubs),
                    (Four, Spades),
                ]),
                HandRank::FourOfAKind,
            ),
            (
                hand(&[
                    (Nine, Hearts),
                    (Nine, Clubs),
                    (Nine, Spades),
                    (Two, Diamonds),
                    (Two, Hearts),
                    (Two, Clubs),
                    (Four, Spades),
                ]),
                HandRank::FullHouse,
            ),
            (
                hand(&[
                    (Ace, Spades),
                    (Two, Hearts),
                    (Three, Clubs),
                    (Four, Diamonds),
                    (Five, Spades),
                    (King, Clubs),
                    (Queen, Hearts),
                ]),
                HandRank::Straight,
            ),
            (
                hand(&[
                    (Ace, Spades),
                    (Ace, Hearts),
                    (King, Clubs),
                    (King, Diamonds),
                    (Queen, Spades),
                    (Queen, Clubs),
                    (Two, Hearts),
                ]),
                HandRank::TwoPair,
            ),
        ];
        for (value, category) in cases {
            assert_eq!(value.category(), category);
        }
        let wheel = hand(&[
            (Ace, Spades),
            (Two, Hearts),
            (Three, Clubs),
            (Four, Diamonds),
            (Five, Spades),
        ]);
        let six_high = hand(&[
            (Six, Spades),
            (Two, Hearts),
            (Three, Clubs),
            (Four, Diamonds),
            (Five, Spades),
        ]);
        assert!(six_high > wheel);
    }

    #[test]
    fn test_flush_without_straight() {
        // A♠ K♠ Q♠ J♠ 9♠ - flush but not a straight (gap at T)
        let cards = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
        ];
        let eval = evaluate_five(&cards);
        assert_eq!(eval.rank, HandRank::Flush);
    }
}
