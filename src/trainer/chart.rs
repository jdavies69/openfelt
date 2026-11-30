//! The OpenFelt baseline preflop chart: the single source of truth for
//! unopened-pot starting-hand advice. The hand-chart drill and the preflop
//! coach both read it.
//!
//! # What the chart is
//!
//! "OpenFelt baseline, not solver output." The data in `chart_data.txt` was
//! authored in-repo from general six-handed opening conventions for 100 big
//! blind stacks when nobody has entered the pot yet ("raise first in"). It is a
//! reviewed teaching baseline, not the result of a computation. Each of the five
//! seats that can open (UTG, HJ, CO, BTN, SB; the big blind never acts first in
//! an unopened pot) puts every one of the 169 starting-hand classes into one of
//! three categories:
//!
//! * [`Category::Strong`]: raise, and keep playing if re-raised.
//! * [`Category::Open`]: raise if no one has raised yet.
//! * [`Category::Fold`].
//!
//! The file also carries the owner's simplified warm-up chart (pairs and suited
//! hands only, ignoring position), see [`warmup_category`].
//!
//! # Chart grades
//!
//! [`grade`] compares a chosen category with the chart. It is a chart grade,
//! not an EV calculation, and always carries [`Source::Chart`]:
//!
//! 1. The chart's category: [`Grade::Best`].
//! 2. Folding a Strong hand: [`Grade::Blunder`].
//! 3. Open and Fold confused for a hand next to the raise/fold line:
//!    [`Grade::Inaccuracy`]. A hand is next to the line when one of the four
//!    cells sharing an edge with it in the 13x13 grid is on the other side of
//!    the raise/fold line at the same seat (one side is Fold, the other is
//!    Open or Strong).
//! 4. Raising a hand that is Fold from every seat, when rule 3 does not apply:
//!    [`Grade::Blunder`].
//! 5. Anything else: [`Grade::Wrong`].
//!
//! [`Source::Chart`]: super::grade::Source::Chart

use super::grade::Grade;
use crate::game::deck::{Card, Rank};
use std::{fmt, sync::OnceLock};

/// Shown wherever the chart is shown.
pub const CHART_LABEL: &str = "OpenFelt baseline, not solver output";
/// Shown wherever the warm-up chart is shown.
pub const WARMUP_LABEL: &str =
    "Simplified warm-up chart: pairs and suited hands only, ignores position";
/// The assumptions behind the position-aware chart, in words.
pub const CHART_ASSUMPTIONS: &str = "6-max, 100bb, unopened pot (raise first in)";

const DATA: &str = include_str!("chart_data.txt");

/// Ranks from Ace down to Two, the order of grid rows and columns.
const GRID_RANKS: [Rank; 13] = [
    Rank::Ace,
    Rank::King,
    Rank::Queen,
    Rank::Jack,
    Rank::Ten,
    Rank::Nine,
    Rank::Eight,
    Rank::Seven,
    Rank::Six,
    Rank::Five,
    Rank::Four,
    Rank::Three,
    Rank::Two,
];

fn grid_index(rank: Rank) -> usize {
    14 - rank as usize
}

/// Single-character rank used in hand-class names ("T" for ten).
pub fn rank_char(rank: Rank) -> char {
    match rank {
        Rank::Ace => 'A',
        Rank::King => 'K',
        Rank::Queen => 'Q',
        Rank::Jack => 'J',
        Rank::Ten => 'T',
        other => char::from(b'0' + other as u8),
    }
}

fn rank_from_char(c: char) -> Option<Rank> {
    GRID_RANKS.into_iter().find(|r| rank_char(*r) == c)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandKind {
    Pair,
    Suited,
    Offsuit,
}

/// One of the 169 starting-hand classes. `hi >= lo`; pairs have `hi == lo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandClass {
    pub hi: Rank,
    pub lo: Rank,
    pub kind: HandKind,
}

impl HandClass {
    /// Builds the class of two hole cards, independent of their order.
    pub fn from_cards(a: Card, b: Card) -> Self {
        let (hi, lo) = if a.rank >= b.rank {
            (a.rank, b.rank)
        } else {
            (b.rank, a.rank)
        };
        let kind = if hi == lo {
            HandKind::Pair
        } else if a.suit == b.suit {
            HandKind::Suited
        } else {
            HandKind::Offsuit
        };
        Self { hi, lo, kind }
    }

    /// Parses "AA", "AKs" or "AKo".
    pub fn parse(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        let hi = rank_from_char(chars.next()?)?;
        let lo = rank_from_char(chars.next()?)?;
        let kind = match (chars.next(), hi == lo) {
            (None, true) => HandKind::Pair,
            (Some('s'), false) => HandKind::Suited,
            (Some('o'), false) => HandKind::Offsuit,
            _ => return None,
        };
        if chars.next().is_some() || lo > hi {
            return None;
        }
        Some(Self { hi, lo, kind })
    }

    /// The class at a grid cell: pairs on the diagonal, suited above and right,
    /// offsuit below and left. Row and column 0 are Aces.
    pub fn at_cell(row: usize, col: usize) -> Self {
        let (r, c) = (GRID_RANKS[row], GRID_RANKS[col]);
        match row.cmp(&col) {
            std::cmp::Ordering::Equal => Self {
                hi: r,
                lo: r,
                kind: HandKind::Pair,
            },
            std::cmp::Ordering::Less => Self {
                hi: r,
                lo: c,
                kind: HandKind::Suited,
            },
            std::cmp::Ordering::Greater => Self {
                hi: c,
                lo: r,
                kind: HandKind::Offsuit,
            },
        }
    }

    /// `(row, col)` of this class in the 13x13 grid.
    pub fn cell(self) -> (usize, usize) {
        let (h, l) = (grid_index(self.hi), grid_index(self.lo));
        match self.kind {
            HandKind::Pair | HandKind::Suited => (h, l),
            HandKind::Offsuit => (l, h),
        }
    }

    /// Position of this class in grid order, `0..169`.
    pub(super) fn index(self) -> usize {
        let (row, col) = self.cell();
        row * 13 + col
    }

    /// All 169 classes in grid order (row by row from AA).
    pub fn all() -> Vec<Self> {
        (0..13)
            .flat_map(|row| (0..13).map(move |col| Self::at_cell(row, col)))
            .collect()
    }

    /// Number of two-card combinations in this class (6, 4 or 12).
    pub fn combos(self) -> u32 {
        match self.kind {
            HandKind::Pair => 6,
            HandKind::Suited => 4,
            HandKind::Offsuit => 12,
        }
    }

    pub fn is_pair(self) -> bool {
        self.kind == HandKind::Pair
    }

    pub fn is_suited(self) -> bool {
        self.kind == HandKind::Suited
    }

    /// Rank distance between the two cards (0 for pairs, 1 for connectors).
    pub fn gap(self) -> u8 {
        self.hi as u8 - self.lo as u8
    }
}

impl fmt::Display for HandClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let suffix = match self.kind {
            HandKind::Pair => "",
            HandKind::Suited => "s",
            HandKind::Offsuit => "o",
        };
        write!(f, "{}{}{}", rank_char(self.hi), rank_char(self.lo), suffix)
    }
}

/// A seat that can be first to enter an unopened six-handed pot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Position {
    Utg,
    Hj,
    Co,
    Btn,
    Sb,
}

impl Position {
    pub const ALL: [Position; 5] = [
        Position::Utg,
        Position::Hj,
        Position::Co,
        Position::Btn,
        Position::Sb,
    ];

    pub fn short(self) -> &'static str {
        match self {
            Position::Utg => "UTG",
            Position::Hj => "HJ",
            Position::Co => "CO",
            Position::Btn => "BTN",
            Position::Sb => "SB",
        }
    }

    /// Capitalised seat name, as in "Position: Button".
    pub fn name(self) -> &'static str {
        match self {
            Position::Utg => "Under the gun",
            Position::Hj => "Hijack",
            Position::Co => "Cutoff",
            Position::Btn => "Button",
            Position::Sb => "Small blind",
        }
    }

    /// Seat name for use inside a sentence, as in "from the cutoff".
    pub fn phrase(self) -> &'static str {
        match self {
            Position::Utg => "under the gun",
            Position::Hj => "the hijack",
            Position::Co => "the cutoff",
            Position::Btn => "the button",
            Position::Sb => "the small blind",
        }
    }

    /// Where the hand is played, as in "A♠8♠ on the button".
    pub fn at(self) -> &'static str {
        match self {
            Position::Utg => "under the gun",
            Position::Hj => "in the hijack",
            Position::Co => "in the cutoff",
            Position::Btn => "on the button",
            Position::Sb => "in the small blind",
        }
    }

    /// Who still acts after this seat, without digits (coaching text forbids them).
    pub fn behind(self) -> &'static str {
        match self {
            Position::Utg => "with five players still to act",
            Position::Hj => "with four players still to act",
            Position::Co => "with three players still to act",
            Position::Btn => "with only the blinds left to act",
            Position::Sb => "with only the big blind left to act",
        }
    }

    fn data_key(self) -> &'static str {
        self.short()
    }
}

/// Category of a hand at one seat of the position-aware chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Strong,
    Open,
    Fold,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Strong, Category::Open, Category::Fold];

    pub fn name(self) -> &'static str {
        match self {
            Category::Strong => "Strong",
            Category::Open => "Open",
            Category::Fold => "Fold",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Category::Strong => "Raise, and keep playing if re-raised",
            Category::Open => "Raise if no one has raised yet",
            Category::Fold => "Fold",
        }
    }

    /// Grid glyph; colour is never the only signal.
    pub fn glyph(self) -> char {
        match self {
            Category::Strong => 'S',
            Category::Open => 'O',
            Category::Fold => '.',
        }
    }

    pub fn raises(self) -> bool {
        self != Category::Fold
    }
}

/// Category of a hand in the simplified warm-up chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WarmupCategory {
    Playable,
    PlayableToAnExtent,
    UntilFirstRaise,
    Unplayable,
}

impl WarmupCategory {
    pub const ALL: [WarmupCategory; 4] = [
        WarmupCategory::Playable,
        WarmupCategory::PlayableToAnExtent,
        WarmupCategory::UntilFirstRaise,
        WarmupCategory::Unplayable,
    ];

    pub fn description(self) -> &'static str {
        match self {
            WarmupCategory::Playable => "Playable",
            WarmupCategory::PlayableToAnExtent => "Playable to an extent",
            WarmupCategory::UntilFirstRaise => "Playable until the first raise",
            WarmupCategory::Unplayable => "Unplayable (check/fold only)",
        }
    }

    pub fn glyph(self) -> char {
        match self {
            WarmupCategory::Playable => 'P',
            WarmupCategory::PlayableToAnExtent => 'E',
            WarmupCategory::UntilFirstRaise => 'U',
            WarmupCategory::Unplayable => '.',
        }
    }

    fn data_key(self) -> &'static str {
        match self {
            WarmupCategory::Playable => "playable",
            WarmupCategory::PlayableToAnExtent => "extent",
            WarmupCategory::UntilFirstRaise => "until_raise",
            WarmupCategory::Unplayable => "unplayable",
        }
    }
}

struct Chart {
    seats: [[Category; 169]; 5],
    warmup: [Option<WarmupCategory>; 169],
}

fn chart() -> &'static Chart {
    static CHART: OnceLock<Chart> = OnceLock::new();
    CHART.get_or_init(|| parse_chart(DATA).expect("chart_data.txt is valid"))
}

/// Expands one range token ("77+", "A2s+", "KQo", "JJ") into classes.
fn expand(token: &str) -> Result<Vec<HandClass>, String> {
    let (base, plus) = match token.strip_suffix('+') {
        Some(base) => (base, true),
        None => (token, false),
    };
    let class = HandClass::parse(base).ok_or_else(|| format!("bad hand class {token:?}"))?;
    if !plus {
        return Ok(vec![class]);
    }
    let ranks = Rank::ALL;
    Ok(match class.kind {
        HandKind::Pair => ranks
            .into_iter()
            .filter(|r| *r >= class.hi)
            .map(|r| HandClass {
                hi: r,
                lo: r,
                kind: HandKind::Pair,
            })
            .collect(),
        kind => ranks
            .into_iter()
            .filter(|r| *r >= class.lo && *r < class.hi)
            .map(|r| HandClass {
                hi: class.hi,
                lo: r,
                kind,
            })
            .collect(),
    })
}

pub(super) fn expand_list(list: &str) -> Result<Vec<HandClass>, String> {
    let mut out = Vec::new();
    for token in list.split_whitespace() {
        out.extend(expand(token)?);
    }
    Ok(out)
}

fn parse_chart(data: &str) -> Result<Chart, String> {
    let mut opens: [Option<Vec<HandClass>>; 5] = Default::default();
    let mut strongs: [Option<Vec<HandClass>>; 5] = Default::default();
    let mut warmup = [None; 169];
    for line in data.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (head, list) = line
            .split_once(':')
            .ok_or_else(|| format!("missing ':' in {line:?}"))?;
        let mut words = head.split_whitespace();
        let (key, field) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let classes = expand_list(list)?;
        if key == "WARMUP" {
            let category = WarmupCategory::ALL
                .into_iter()
                .find(|c| c.data_key() == field)
                .ok_or_else(|| format!("unknown warm-up category {field:?}"))?;
            for class in classes {
                if class.kind == HandKind::Offsuit {
                    return Err(format!("warm-up chart lists offsuit {class}"));
                }
                if warmup[class.index()].replace(category).is_some() {
                    return Err(format!("warm-up chart lists {class} twice"));
                }
            }
            continue;
        }
        let seat = Position::ALL
            .iter()
            .position(|p| p.data_key() == key)
            .ok_or_else(|| format!("unknown seat {key:?}"))?;
        let slot = match field {
            "open" => &mut opens[seat],
            "strong" => &mut strongs[seat],
            other => return Err(format!("unknown field {other:?}")),
        };
        if slot.replace(classes).is_some() {
            return Err(format!("{key} {field} given twice"));
        }
    }
    let mut seats = [[Category::Fold; 169]; 5];
    for (seat, cells) in seats.iter_mut().enumerate() {
        let name = Position::ALL[seat].short();
        let open = opens[seat]
            .as_ref()
            .ok_or_else(|| format!("{name} open range missing"))?;
        let strong = strongs[seat]
            .as_ref()
            .ok_or_else(|| format!("{name} strong range missing"))?;
        for class in open {
            cells[class.index()] = Category::Open;
        }
        for class in strong {
            if cells[class.index()] != Category::Open {
                return Err(format!("{name} strong {class} is not in its open range"));
            }
            cells[class.index()] = Category::Strong;
        }
    }
    Ok(Chart { seats, warmup })
}

/// The chart's category for this hand at this seat.
pub fn category(position: Position, class: HandClass) -> Category {
    chart().seats[position as usize][class.index()]
}

/// The warm-up chart's category; `None` for offsuit hands, which it omits.
pub fn warmup_category(class: HandClass) -> Option<WarmupCategory> {
    chart().warmup[class.index()]
}

/// Share of the 1326 two-card combinations this seat raises.
pub fn raise_share(position: Position) -> f64 {
    let combos: u32 = HandClass::all()
        .into_iter()
        .filter(|c| category(position, *c).raises())
        .map(HandClass::combos)
        .sum();
    f64::from(combos) / 1326.0
}

/// True when no seat raises this hand.
pub fn folds_everywhere(class: HandClass) -> bool {
    Position::ALL
        .iter()
        .all(|p| category(*p, class) == Category::Fold)
}

/// True when a grid neighbour sharing an edge sits on the other side of the
/// raise/fold line at this seat. See the module docs.
pub fn near_raise_line(position: Position, class: HandClass) -> bool {
    let raises = category(position, class).raises();
    let (row, col) = class.cell();
    let neighbours = [
        (row.wrapping_sub(1), col),
        (row + 1, col),
        (row, col.wrapping_sub(1)),
        (row, col + 1),
    ];
    neighbours
        .into_iter()
        .filter(|(r, c)| *r < 13 && *c < 13)
        .any(|(r, c)| category(position, HandClass::at_cell(r, c)).raises() != raises)
}

/// Chart grade for choosing `chosen` with this hand at this seat. See the
/// module docs for the rules; this is not an EV measure.
pub fn grade(position: Position, class: HandClass, chosen: Category) -> Grade {
    let correct = category(position, class);
    if chosen == correct {
        return Grade::Best;
    }
    if correct == Category::Strong && chosen == Category::Fold {
        return Grade::Blunder;
    }
    let open_fold_mixup = matches!(
        (correct, chosen),
        (Category::Open, Category::Fold) | (Category::Fold, Category::Open)
    );
    if open_fold_mixup && near_raise_line(position, class) {
        return Grade::Inaccuracy;
    }
    if chosen.raises() && folds_everywhere(class) {
        return Grade::Blunder;
    }
    Grade::Wrong
}

/// A 13x13 grid of one glyph per class, the given hand bracketed.
pub(super) fn grid(cell: impl Fn(HandClass) -> char, highlight: Option<HandClass>) -> Vec<String> {
    let mut lines = Vec::with_capacity(14);
    let mut header = String::from("  ");
    for rank in GRID_RANKS {
        header.push(' ');
        header.push(rank_char(rank));
        header.push(' ');
    }
    lines.push(header.trim_end().to_string());
    for (row, rank) in GRID_RANKS.into_iter().enumerate() {
        let mut line = String::new();
        line.push(rank_char(rank));
        line.push(' ');
        for col in 0..13 {
            let class = HandClass::at_cell(row, col);
            let glyph = cell(class);
            if highlight == Some(class) {
                line.push('[');
                line.push(glyph);
                line.push(']');
            } else {
                line.push(' ');
                line.push(glyph);
                line.push(' ');
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

/// The 13x13 chart for one seat as text, the given hand bracketed, plus a
/// legend line. 41 columns wide, 15 lines.
pub fn grid_lines(position: Position, highlight: Option<HandClass>) -> Vec<String> {
    let mut lines = grid(|c| category(position, c).glyph(), highlight);
    lines.push("S Strong  O Open  . Fold  [x] this hand  (suited: above the pairs)".into());
    lines
}

/// The warm-up chart as text. Offsuit cells are blank because the chart
/// leaves them out.
pub fn warmup_grid_lines(highlight: Option<HandClass>) -> Vec<String> {
    let mut lines = grid(
        |c| warmup_category(c).map_or(' ', WarmupCategory::glyph),
        highlight,
    );
    lines.push("P Playable  E To an extent  U Until first raise  . Unplayable  [x] hand".into());
    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Pair,
    SuitedAce,
    Broadway,
    SuitedConnected,
    SuitedHighCard,
    OffsuitHighCard,
    Other,
}

fn shape(class: HandClass) -> Shape {
    if class.is_pair() {
        Shape::Pair
    } else if class.is_suited() && class.hi == Rank::Ace {
        Shape::SuitedAce
    } else if class.lo >= Rank::Ten {
        Shape::Broadway
    } else if class.is_suited() && class.gap() <= 2 {
        Shape::SuitedConnected
    } else if class.is_suited() && class.hi >= Rank::Jack {
        Shape::SuitedHighCard
    } else if class.hi >= Rank::Jack {
        Shape::OffsuitHighCard
    } else {
        Shape::Other
    }
}

/// One rule-generated sentence explaining the chart's category for this hand.
/// Uses no digits so it is safe inside coaching text.
pub fn reason(position: Position, class: HandClass) -> String {
    let behind = position.behind();
    match (category(position, class), shape(class)) {
        (Category::Strong, Shape::Pair) => {
            "Big pairs are ahead of most hands, so raise and keep playing if someone re-raises."
                .into()
        }
        (Category::Strong, _) => "High cards like these dominate the hands that call, so raise and keep playing if someone re-raises.".into(),
        (Category::Open, Shape::Pair) => {
            format!("Pocket pairs can flop a set, which makes this one worth a raise {behind}.")
        }
        (Category::Open, Shape::SuitedAce) => format!(
            "Suited aces make the best flush and play well {behind}, but fold if someone re-raises."
        ),
        (Category::Open, Shape::Broadway) => format!(
            "Two high cards make top pair with a good kicker often enough to raise {behind}."
        ),
        (Category::Open, Shape::SuitedConnected) => format!(
            "Suited cards close in rank make straights and flushes, enough to raise {behind}."
        ),
        (Category::Open, Shape::SuitedHighCard) => format!(
            "A suited high card can make a flush or top pair, which is enough to raise {behind}."
        ),
        (Category::Open, _) => format!(
            "This hand is marginal, but the blinds often fold, so it is worth a raise {behind}."
        ),
        (Category::Fold, Shape::Pair) => format!(
            "Small pairs rarely flop a set, so this one is not worth a raise {behind}."
        ),
        (Category::Fold, Shape::SuitedAce) => format!(
            "A weak suited ace is often beaten by a better ace, so it is not worth a raise {behind}."
        ),
        (Category::Fold, Shape::Broadway | Shape::OffsuitHighCard) => format!(
            "Offsuit high cards are often dominated by better ones, so fold {behind}."
        ),
        (Category::Fold, Shape::SuitedHighCard) => format!(
            "A high card with a weak suited kicker is often dominated, so fold {behind}."
        ),
        (Category::Fold, Shape::SuitedConnected) => format!(
            "Suited cards close in rank need cheap pots, and raising {behind} rarely gets one."
        ),
        (Category::Fold, Shape::Other) => {
            format!("This hand rarely makes a strong pair, straight or flush, so fold {behind}.")
        }
    }
}

/// One sentence explaining a warm-up category.
pub fn warmup_reason(category: WarmupCategory) -> &'static str {
    match category {
        WarmupCategory::Playable => {
            "This chart plays sevens or better and suited high cards from any seat."
        }
        WarmupCategory::PlayableToAnExtent => {
            "Medium pairs and suited cards with one high card are playable, but give them up when the betting gets big."
        }
        WarmupCategory::UntilFirstRaise => {
            "Small pairs, weak suited aces and kings, and suited connectors are worth a cheap look, but fold to a raise."
        }
        WarmupCategory::Unplayable => {
            "Suited cards without an ace, a king or a close connection are check or fold only."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::deck::Suit;

    fn class(text: &str) -> HandClass {
        HandClass::parse(text).unwrap()
    }

    #[test]
    fn data_parses_and_every_seat_covers_all_169_classes() {
        let all = HandClass::all();
        assert_eq!(all.len(), 169);
        let unique: std::collections::HashSet<_> = all.iter().collect();
        assert_eq!(unique.len(), 169);
        assert_eq!(all.iter().map(|c| c.combos()).sum::<u32>(), 1326);
        for position in Position::ALL {
            for c in &all {
                // Every class has exactly one category at every seat.
                let _ = category(position, *c);
            }
            assert_eq!(
                all.iter()
                    .filter(|c| category(position, **c) == Category::Fold)
                    .count()
                    + all
                        .iter()
                        .filter(|c| category(position, **c).raises())
                        .count(),
                169
            );
        }
    }

    #[test]
    fn raise_shares_fall_in_sensible_bands() {
        let bands = [
            (Position::Utg, 0.13, 0.17),
            (Position::Hj, 0.17, 0.21),
            (Position::Co, 0.25, 0.29),
            (Position::Btn, 0.42, 0.48),
            (Position::Sb, 0.37, 0.43),
        ];
        for (position, low, high) in bands {
            let share = raise_share(position);
            assert!(
                (low..=high).contains(&share),
                "{} raises {:.1}%",
                position.short(),
                share * 100.0
            );
        }
        for position in Position::ALL {
            let strong: u32 = HandClass::all()
                .into_iter()
                .filter(|c| category(position, *c) == Category::Strong)
                .map(HandClass::combos)
                .sum();
            assert!(
                (40..=90).contains(&strong),
                "{} strong combos {strong}",
                position.short()
            );
        }
    }

    #[test]
    fn ranges_are_nested_from_early_to_late_and_sb_within_button() {
        let chain = [Position::Utg, Position::Hj, Position::Co, Position::Btn];
        for pair in chain.windows(2) {
            for c in HandClass::all() {
                if category(pair[0], c).raises() {
                    assert!(
                        category(pair[1], c).raises(),
                        "{c} opens from {} but not {}",
                        pair[0].short(),
                        pair[1].short()
                    );
                }
            }
        }
        for c in HandClass::all() {
            if category(Position::Sb, c).raises() {
                assert!(category(Position::Btn, c).raises(), "{c} SB but not BTN");
            }
        }
        // Premiums are Strong everywhere.
        for text in ["AA", "KK", "QQ", "JJ", "TT", "AKs", "AQs", "AKo"] {
            for position in Position::ALL {
                assert_eq!(category(position, class(text)), Category::Strong);
            }
        }
        assert_eq!(category(Position::Utg, class("72o")), Category::Fold);
        assert_eq!(category(Position::Btn, class("A8s")), Category::Open);
    }

    #[test]
    fn warmup_chart_matches_the_owner_transcription_exactly() {
        let expected: [(WarmupCategory, &str); 4] = [
            (
                WarmupCategory::Playable,
                "AA KK QQ JJ TT 99 88 77 AK AQ AJ AT KQ KJ KT QJ QT JT J9 T9",
            ),
            (
                WarmupCategory::PlayableToAnExtent,
                "66 55 A9 A8 A7 A6 K9 Q9 Q8 J8 T8 98",
            ),
            (
                WarmupCategory::UntilFirstRaise,
                "44 33 22 A5 A4 A3 A2 K8 K7 K6 K5 K4 K3 K2 J7 T7 97 96 87 86 76 75 65 54",
            ),
            (
                WarmupCategory::Unplayable,
                "Q7 Q6 Q5 Q4 Q3 Q2 J6 J5 J4 J3 J2 T6 T5 T4 T3 T2 95 94 93 92 85 84 83 82 74 73 72 64 63 62 53 52 43 42 32",
            ),
        ];
        let mut seen = std::collections::HashSet::new();
        for (category, list) in expected {
            for token in list.split_whitespace() {
                let text = if token.as_bytes()[0] == token.as_bytes()[1] {
                    token.to_string()
                } else {
                    format!("{token}s")
                };
                let c = class(&text);
                assert_eq!(warmup_category(c), Some(category), "{text}");
                assert!(seen.insert(c), "{text} listed twice");
            }
        }
        assert_eq!(seen.len(), 13 + 78);
        for c in HandClass::all() {
            assert_eq!(warmup_category(c).is_some(), c.kind != HandKind::Offsuit);
        }
        assert_eq!(
            warmup_category(class("85s")),
            Some(WarmupCategory::Unplayable)
        );
    }

    #[test]
    fn hand_class_ignores_card_order_and_specific_suits() {
        let a = Card::new(Rank::Ace, Suit::Spades);
        let k = Card::new(Rank::King, Suit::Spades);
        let kh = Card::new(Rank::King, Suit::Hearts);
        assert_eq!(HandClass::from_cards(a, k), class("AKs"));
        assert_eq!(HandClass::from_cards(k, a), class("AKs"));
        assert_eq!(HandClass::from_cards(kh, a), class("AKo"));
        assert_eq!(
            HandClass::from_cards(
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Ace, Suit::Clubs)
            ),
            HandClass::from_cards(
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds)
            )
        );
        assert_eq!(HandClass::from_cards(k, kh), class("KK"));
        assert_eq!(class("T9s").to_string(), "T9s");
        assert!(HandClass::parse("AA s").is_none());
        assert!(HandClass::parse("KAs").is_none());
        assert!(HandClass::parse("AAs").is_none());
        for c in HandClass::all() {
            assert_eq!(HandClass::parse(&c.to_string()), Some(c));
            let (row, col) = c.cell();
            assert_eq!(HandClass::at_cell(row, col), c);
        }
    }

    #[test]
    fn grid_puts_aces_top_left_and_brackets_the_hand_in_its_cell() {
        let lines = grid_lines(Position::Btn, Some(class("A8s")));
        assert_eq!(lines.len(), 15);
        assert!(lines[0].starts_with("   A  K  Q"));
        assert!(lines[1].starts_with("A  S "), "{}", lines[1]);
        // A8s: row A, column 8 (index 6), suited side of the diagonal.
        let cell = &lines[1][2 + 6 * 3..2 + 7 * 3];
        assert_eq!(cell, "[O]");
        assert_eq!(lines.iter().filter(|l| l.contains('[')).count(), 2);
        // A8o sits below the diagonal: row 8, column A.
        let off = grid_lines(Position::Utg, Some(class("A8o")));
        assert_eq!(&off[7][2..5], "[.]");
        assert!(lines.iter().all(|l| l.chars().count() <= 80));
        let warm = warmup_grid_lines(Some(class("22")));
        assert!(warm[13].ends_with("[U]"), "{}", warm[13]);
        assert_eq!(&warm[2][2..5], "   ", "offsuit cells are blank");
    }

    #[test]
    fn chart_grades_follow_the_documented_rules() {
        let btn = Position::Btn;
        assert_eq!(grade(btn, class("A8s"), Category::Open), Grade::Best);
        assert_eq!(grade(btn, class("AA"), Category::Fold), Grade::Blunder);
        assert_eq!(grade(btn, class("AA"), Category::Open), Grade::Wrong);
        assert_eq!(grade(btn, class("A8s"), Category::Strong), Grade::Wrong);
        // 98o opens on the button; 97o (below it) folds, so both sit on the line.
        assert!(near_raise_line(btn, class("98o")));
        assert_eq!(grade(btn, class("98o"), Category::Fold), Grade::Inaccuracy);
        assert_eq!(grade(btn, class("97o"), Category::Open), Grade::Inaccuracy);
        // 72o folds everywhere and is far from any raise.
        assert!(folds_everywhere(class("72o")));
        assert!(!near_raise_line(btn, class("72o")));
        assert_eq!(grade(btn, class("72o"), Category::Open), Grade::Blunder);
        assert_eq!(grade(btn, class("72o"), Category::Strong), Grade::Blunder);
        // A hand deep inside the button range, folded: wrong but not a blunder.
        assert!(!near_raise_line(btn, class("KJs")));
        assert_eq!(grade(btn, class("KJs"), Category::Fold), Grade::Wrong);
        // Deep fold at UTG that the button opens: wrong, not a blunder.
        assert!(!near_raise_line(Position::Utg, class("85s")));
        assert_eq!(
            grade(Position::Utg, class("85s"), Category::Open),
            Grade::Wrong
        );
    }

    #[test]
    fn reasons_are_one_sentence_without_digits_or_dashes() {
        for position in Position::ALL {
            for c in HandClass::all() {
                let text = reason(position, c);
                assert!(text.ends_with('.'));
                assert_eq!(text.matches(". ").count(), 0, "{text}");
                assert!(!text
                    .chars()
                    .any(|ch| ch.is_ascii_digit() || ch == '\u{2014}'));
            }
        }
        assert!(reason(Position::Btn, class("A8s")).starts_with("Suited aces"));
    }
}
