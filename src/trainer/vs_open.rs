//! The OpenFelt baseline "vs open" chart: what to do with each starting hand
//! when exactly one player has raised first in and nobody else has entered.
//! The table grader, the preflop coach and the facing-raise drill all read it.
//!
//! # What the chart is
//!
//! "OpenFelt baseline, not solver output." The data in `vs_open_data.txt` was
//! authored in-repo from general six-handed defending conventions for 100 big
//! blind stacks, facing a single open raise of a standard size (about 2.5 to 3
//! big blinds). It is a reviewed teaching baseline, not the result of a
//! computation. For each of your seats (HJ, CO, BTN, SB, BB) and each opener
//! that acts before you (UTG, HJ, CO, BTN, SB), every one of the 169 starting
//! hand classes is one of three responses:
//!
//! * [`Response::Reraise`]: re-raise (3-bet).
//! * [`Response::Call`].
//! * [`Response::Fold`].
//!
//! To keep the data small, openers under the gun and in the hijack share one
//! range ([`OpenerGroup::Early`]). The conventions the data follows are listed
//! at the top of the data file: tighter against early opens, wider against late
//! ones, the big blind defends widest by calling, and the small blind mostly
//! re-raises or folds.
//!
//! # Which spots it covers
//!
//! [`facing_open`] decides whether a preflop decision is one this chart covers:
//! one open raise (a raise, not an all-in) to at most [`MAX_OPEN_BIG_BLINDS`]
//! big blinds, no limpers before it, no callers or further raises after it,
//! and your first action of the hand. Anything else is not graded, with a
//! specific reason. Opens from a min-raise up to that cap are graded with the
//! same chart; the data assumes about 2.5 to 3 big blinds.
//!
//! # Chart grades
//!
//! [`grade`] compares a chosen response with the chart. It is a chart grade,
//! not an EV calculation:
//!
//! 1. The chart's response: [`Grade::Best`].
//! 2. Folding a premium hand (QQ+ and AK, listed in the data file), which
//!    re-raises in every spot: [`Grade::Blunder`].
//! 3. Call and Fold confused for a hand next to the continue line, or Call and
//!    Re-raise confused for a hand next to the re-raise line:
//!    [`Grade::Inaccuracy`]. A hand is next to a line when one of the four cells
//!    sharing an edge with it in the 13x13 grid is on the other side of that
//!    line in the same spot. For a pair, the next higher and next lower pairs
//!    count as neighbours too, since pairs run along the diagonal.
//! 4. Re-raising a hand that folds in every spot of this chart: [`Grade::Blunder`].
//! 5. Anything else: [`Grade::Wrong`].

use super::{
    chart::{self, HandClass, Position},
    coaching::chart_position_of,
    facts::Observation,
    grade::{Grade, CHART_CHOICES},
};
use crate::game::{actions::Action, deck::Rank};
use std::sync::OnceLock;

/// What the chart assumes, in words.
pub const VS_OPEN_ASSUMPTIONS: &str =
    "6-max, 100bb, one open raise of about 2.5 to 3bb, everyone else folded";

/// Largest open, in big blinds, still graded with this chart.
pub const MAX_OPEN_BIG_BLINDS: u32 = 4;

const DATA: &str = include_str!("vs_open_data.txt");

/// Your seat when facing an open. Under the gun never faces one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hero {
    Hj,
    Co,
    Btn,
    Sb,
    Bb,
}

impl Hero {
    pub const ALL: [Hero; 5] = [Hero::Hj, Hero::Co, Hero::Btn, Hero::Sb, Hero::Bb];

    /// Preflop acting order: UTG is 0, so HJ is 1 and BB is 5.
    fn order(self) -> usize {
        self as usize + 1
    }

    /// The hero seat for an opening-chart seat; `None` for UTG.
    pub fn from_position(position: Position) -> Option<Hero> {
        match position {
            Position::Utg => None,
            Position::Hj => Some(Hero::Hj),
            Position::Co => Some(Hero::Co),
            Position::Btn => Some(Hero::Btn),
            Position::Sb => Some(Hero::Sb),
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Hero::Hj => "HJ",
            Hero::Co => "CO",
            Hero::Btn => "BTN",
            Hero::Sb => "SB",
            Hero::Bb => "BB",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Hero::Hj => "Hijack",
            Hero::Co => "Cutoff",
            Hero::Btn => "Button",
            Hero::Sb => "Small blind",
            Hero::Bb => "Big blind",
        }
    }

    /// Where the hand is played, as in "on the button".
    pub fn at(self) -> &'static str {
        match self {
            Hero::Hj => "in the hijack",
            Hero::Co => "in the cutoff",
            Hero::Btn => "on the button",
            Hero::Sb => "in the small blind",
            Hero::Bb => "in the big blind",
        }
    }
}

/// Openers that share one range in the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpenerGroup {
    /// Under the gun or hijack.
    Early,
    Co,
    Btn,
    Sb,
}

impl OpenerGroup {
    pub const ALL: [OpenerGroup; 4] = [
        OpenerGroup::Early,
        OpenerGroup::Co,
        OpenerGroup::Btn,
        OpenerGroup::Sb,
    ];

    pub fn of(opener: Position) -> Self {
        match opener {
            Position::Utg | Position::Hj => OpenerGroup::Early,
            Position::Co => OpenerGroup::Co,
            Position::Btn => OpenerGroup::Btn,
            Position::Sb => OpenerGroup::Sb,
        }
    }

    fn data_key(self) -> &'static str {
        match self {
            OpenerGroup::Early => "EP",
            OpenerGroup::Co => "CO",
            OpenerGroup::Btn => "BTN",
            OpenerGroup::Sb => "SB",
        }
    }

    /// The earliest opener in the group, which decides which seats face it.
    fn earliest(self) -> Position {
        match self {
            OpenerGroup::Early => Position::Utg,
            OpenerGroup::Co => Position::Co,
            OpenerGroup::Btn => Position::Btn,
            OpenerGroup::Sb => Position::Sb,
        }
    }
}

/// A seat facing an open from an earlier seat. Only valid pairs exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Spot {
    hero: Hero,
    opener: Position,
}

impl Spot {
    /// `None` unless the opener acts before the hero.
    pub fn new(hero: Hero, opener: Position) -> Option<Self> {
        ((opener as usize) < hero.order()).then_some(Self { hero, opener })
    }

    pub fn hero(self) -> Hero {
        self.hero
    }

    pub fn opener(self) -> Position {
        self.opener
    }

    /// Every valid hero and opener pair, fifteen in all.
    pub fn all() -> Vec<Spot> {
        Hero::ALL
            .into_iter()
            .flat_map(|hero| {
                Position::ALL
                    .into_iter()
                    .filter_map(move |o| Spot::new(hero, o))
            })
            .collect()
    }

    /// The openers this hero can face, earliest first.
    pub fn openers(hero: Hero) -> Vec<Position> {
        Position::ALL
            .into_iter()
            .filter(|o| Spot::new(hero, *o).is_some())
            .collect()
    }

    fn group(self) -> OpenerGroup {
        OpenerGroup::of(self.opener)
    }

    /// "Button vs CO open".
    pub fn title(self) -> String {
        format!("{} vs {} open", self.hero.name(), self.opener.short())
    }
}

fn group_valid(hero: Hero, group: OpenerGroup) -> bool {
    Spot::new(hero, group.earliest()).is_some()
}

/// What to do with a hand facing one open raise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Response {
    Reraise,
    Call,
    Fold,
}

impl Response {
    /// Drill answer order: keys 1, 2 and 3.
    pub const ALL: [Response; 3] = [Response::Reraise, Response::Call, Response::Fold];

    pub fn name(self) -> &'static str {
        match self {
            Response::Reraise => "Re-raise (3-bet)",
            Response::Call => "Call",
            Response::Fold => "Fold",
        }
    }

    /// Grid glyph; colour is never the only signal.
    pub fn glyph(self) -> char {
        match self {
            Response::Reraise => 'R',
            Response::Call => 'C',
            Response::Fold => '.',
        }
    }

    pub fn continues(self) -> bool {
        self != Response::Fold
    }

    /// The table choice this stands for. "Raise" means a re-raise here.
    pub fn chart_choice(self) -> &'static str {
        match self {
            Response::Fold => CHART_CHOICES[0],
            Response::Call => CHART_CHOICES[1],
            Response::Reraise => CHART_CHOICES[2],
        }
    }

    /// The response a table action stands for. `wager` is the bet faced; an
    /// all-in for no more than that is a call.
    pub fn from_action(action: &Action, wager: u32) -> Self {
        match action {
            Action::Fold => Response::Fold,
            Action::Check | Action::Call(_) => Response::Call,
            Action::AllIn(to) if *to <= wager => Response::Call,
            Action::Bet(_) | Action::Raise(_) | Action::AllIn(_) => Response::Reraise,
        }
    }
}

#[derive(Debug)]
struct VsChart {
    /// Indexed by hero, then opener group; `None` for pairs that cannot occur.
    spots: [[Option<[Response; 169]>; 4]; 5],
    premium: [bool; 169],
}

fn data() -> &'static VsChart {
    static CHART: OnceLock<VsChart> = OnceLock::new();
    CHART.get_or_init(|| parse(DATA).expect("vs_open_data.txt is valid"))
}

fn parse(text: &str) -> Result<VsChart, String> {
    type Lists = [[Option<Vec<HandClass>>; 4]; 5];
    let mut continues: Lists = Default::default();
    let mut reraises: Lists = Default::default();
    let mut premium = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (head, list) = line
            .split_once(':')
            .ok_or_else(|| format!("missing ':' in {line:?}"))?;
        let classes = chart::expand_list(list)?;
        let words: Vec<&str> = head.split_whitespace().collect();
        if words == ["PREMIUM"] {
            if premium.replace(classes).is_some() {
                return Err("PREMIUM given twice".into());
            }
            continue;
        }
        let [hero, "vs", group, field] = words[..] else {
            return Err(format!("expected '<seat> vs <opener> <field>' in {line:?}"));
        };
        let hero = Hero::ALL
            .into_iter()
            .find(|h| h.short() == hero)
            .ok_or_else(|| format!("unknown seat {hero:?}"))?;
        let group = OpenerGroup::ALL
            .into_iter()
            .find(|g| g.data_key() == group)
            .ok_or_else(|| format!("unknown opener group {group:?}"))?;
        if !group_valid(hero, group) {
            return Err(format!(
                "{} never faces an open from {group:?}",
                hero.short()
            ));
        }
        let slot = match field {
            "continue" => &mut continues[hero as usize][group as usize],
            "reraise" => &mut reraises[hero as usize][group as usize],
            other => return Err(format!("unknown field {other:?}")),
        };
        if slot.replace(classes).is_some() {
            return Err(format!("{head} given twice"));
        }
    }
    let mut spots: [[Option<[Response; 169]>; 4]; 5] = [[None; 4]; 5];
    for hero in Hero::ALL {
        for group in OpenerGroup::ALL
            .into_iter()
            .filter(|g| group_valid(hero, *g))
        {
            let name = format!("{} vs {}", hero.short(), group.data_key());
            let (h, g) = (hero as usize, group as usize);
            let cont = continues[h][g]
                .as_ref()
                .ok_or_else(|| format!("{name} continue range missing"))?;
            let rer = reraises[h][g]
                .as_ref()
                .ok_or_else(|| format!("{name} reraise range missing"))?;
            let mut cells = [Response::Fold; 169];
            for class in cont {
                cells[class.index()] = Response::Call;
            }
            for class in rer {
                if cells[class.index()] != Response::Call {
                    return Err(format!(
                        "{name} reraise {class} is not in its continue range"
                    ));
                }
                cells[class.index()] = Response::Reraise;
            }
            spots[h][g] = Some(cells);
        }
    }
    let mut premiums = [false; 169];
    for class in premium.ok_or("PREMIUM list missing")? {
        premiums[class.index()] = true;
    }
    Ok(VsChart {
        spots,
        premium: premiums,
    })
}

/// The chart's response for this hand in this spot.
pub fn response(spot: Spot, class: HandClass) -> Response {
    data().spots[spot.hero as usize][spot.group() as usize]
        .as_ref()
        .expect("every valid spot has data")[class.index()]
}

/// True for the hands listed as premium (QQ+ and AK).
pub fn is_premium(class: HandClass) -> bool {
    data().premium[class.index()]
}

fn share(spot: Spot, keep: impl Fn(Response) -> bool) -> f64 {
    let combos: u32 = HandClass::all()
        .into_iter()
        .filter(|c| keep(response(spot, *c)))
        .map(HandClass::combos)
        .sum();
    f64::from(combos) / 1326.0
}

/// Share of the 1326 two-card combinations that continue (call or re-raise).
pub fn continue_share(spot: Spot) -> f64 {
    share(spot, Response::continues)
}

/// Share of the 1326 two-card combinations that re-raise.
pub fn reraise_share(spot: Spot) -> f64 {
    share(spot, |r| r == Response::Reraise)
}

/// True when this hand folds in every spot of the chart.
pub fn folds_everywhere(class: HandClass) -> bool {
    Spot::all()
        .into_iter()
        .all(|spot| response(spot, class) == Response::Fold)
}

/// True when a grid neighbour sharing an edge sits on the other side of the
/// line drawn by `side` in this spot.
fn near_line(spot: Spot, class: HandClass, side: impl Fn(Response) -> bool) -> bool {
    let here = side(response(spot, class));
    let (row, col) = class.cell();
    let mut neighbours = vec![
        (row.wrapping_sub(1), col),
        (row + 1, col),
        (row, col.wrapping_sub(1)),
        (row, col + 1),
    ];
    if class.is_pair() {
        // Pairs sit on the diagonal: the next pairs up and down count too.
        neighbours.extend([
            (row.wrapping_sub(1), col.wrapping_sub(1)),
            (row + 1, col + 1),
        ]);
    }
    neighbours
        .into_iter()
        .filter(|(r, c)| *r < 13 && *c < 13)
        .any(|(r, c)| side(response(spot, HandClass::at_cell(r, c))) != here)
}

/// True when a neighbour is on the other side of the continue/fold line.
pub fn near_continue_line(spot: Spot, class: HandClass) -> bool {
    near_line(spot, class, Response::continues)
}

/// True when a neighbour is on the other side of the re-raise line.
pub fn near_reraise_line(spot: Spot, class: HandClass) -> bool {
    near_line(spot, class, |r| r == Response::Reraise)
}

/// Chart grade for choosing `chosen` with this hand in this spot. See the
/// module docs for the rules; this is not an EV measure.
pub fn grade(spot: Spot, class: HandClass, chosen: Response) -> Grade {
    use Response::*;
    let correct = response(spot, class);
    if chosen == correct {
        return Grade::Best;
    }
    if chosen == Fold && is_premium(class) {
        return Grade::Blunder;
    }
    match (correct, chosen) {
        (Call, Fold) | (Fold, Call) if near_continue_line(spot, class) => return Grade::Inaccuracy,
        (Call, Reraise) | (Reraise, Call) if near_reraise_line(spot, class) => {
            return Grade::Inaccuracy
        }
        _ => {}
    }
    if chosen == Reraise && folds_everywhere(class) {
        return Grade::Blunder;
    }
    Grade::Wrong
}

/// The 13x13 chart for one spot as text, the given hand bracketed, plus a
/// legend line. 41 columns wide, 15 lines.
pub fn grid_lines(spot: Spot, highlight: Option<HandClass>) -> Vec<String> {
    let mut lines = chart::grid(|c| response(spot, c).glyph(), highlight);
    lines.push("R Re-raise  C Call  . Fold  [x] this hand  (suited: above the pairs)".into());
    lines
}

/// One rule-generated sentence explaining the chart's response for this hand.
/// Uses no digits so it is safe inside coaching text.
pub fn reason(spot: Spot, class: HandClass) -> String {
    let from = format!("a raise from {}", spot.opener.phrase());
    let early = OpenerGroup::of(spot.opener) == OpenerGroup::Early;
    let wheel_ace = class.is_suited() && class.hi == Rank::Ace && class.lo <= Rank::Five;
    match response(spot, class) {
        Response::Reraise if is_premium(class) => {
            "Hands this strong are ahead of any opening range, so re-raise to build the pot.".into()
        }
        Response::Reraise if wheel_ace => format!(
            "A suited wheel ace blocks the best aces and can still make a straight or flush, so it is a good re-raise against {from}."
        ),
        Response::Reraise => {
            format!("This hand is well ahead of {from}, so re-raise for value instead of calling.")
        }
        Response::Call if spot.hero == Hero::Bb => format!(
            "You already have a big blind in the pot and close the action, so this hand is worth a call against {from}."
        ),
        Response::Call if class.is_pair() => {
            format!("Pocket pairs can flop a set, so call {from} and see a flop.")
        }
        Response::Call if class.is_suited() => format!(
            "Suited cards play well after the flop, so call {from} rather than re-raise."
        ),
        Response::Call => {
            format!("This hand is good enough to call {from} but not strong enough to re-raise.")
        }
        Response::Fold if spot.hero == Hero::Sb => format!(
            "The small blind plays out of position with the big blind still behind, so fold this hand against {from}."
        ),
        Response::Fold if early => format!(
            "An early-position raise shows a strong range, and this hand is too often dominated to continue against {from}."
        ),
        Response::Fold => format!(
            "Even against a wide range, this hand is too weak to continue against {from} {}.",
            spot.hero.at()
        ),
    }
}

/// Why a preflop decision facing action is or is not a spot this chart
/// grades. `Ok` carries the spot; `Err` a short reason (under sixty-five
/// characters, no digits) for "Not graded: ...".
pub fn facing_open(o: &Observation) -> Result<Spot, &'static str> {
    let entering: Vec<(crate::game::seat::SeatId, Action)> = o
        .history
        .iter()
        .filter(|(_, action)| !matches!(action, Action::Fold | Action::Check))
        .copied()
        .collect();
    let Some(&(opener_seat, open)) = entering.first() else {
        return Err("no raise to face; chart covers a single open raise");
    };
    if entering.iter().any(|(seat, _)| *seat == o.actor) {
        return Err("you already entered the pot; chart covers first action only");
    }
    let to = match open {
        Action::Call(_) => return Err("limpers before you; chart covers a single open raise only"),
        Action::AllIn(_) => return Err("the opener is all-in; chart assumes deep stacks"),
        Action::Raise(to) | Action::Bet(to) => to,
        Action::Fold | Action::Check => unreachable!("filtered above"),
    };
    if entering[1..]
        .iter()
        .any(|(_, action)| matches!(action, Action::Raise(_) | Action::Bet(_)))
        || entering[1..]
            .iter()
            .any(|(_, action)| matches!(action, Action::AllIn(a) if *a > to))
    {
        return Err("facing more than one raise; chart covers a single open only");
    }
    if entering.len() > 1 {
        return Err("callers before you; chart covers a single open raise only");
    }
    if to > o.big_blind_chips.saturating_mul(MAX_OPEN_BIG_BLINDS) {
        return Err("open is larger than the chart's standard size");
    }
    let hero = if o.actor == o.big_blind {
        Some(Hero::Bb)
    } else {
        chart_position_of(o, o.actor).and_then(Hero::from_position)
    };
    let opener = chart_position_of(o, opener_seat);
    hero.zip(opener)
        .and_then(|(hero, opener)| Spot::new(hero, opener))
        .ok_or("the opener's seat is not before yours in the chart")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(text: &str) -> HandClass {
        HandClass::parse(text).unwrap()
    }

    fn spot(hero: Hero, opener: Position) -> Spot {
        Spot::new(hero, opener).unwrap()
    }

    #[test]
    fn every_valid_spot_covers_all_169_classes() {
        let spots = Spot::all();
        assert_eq!(spots.len(), 15);
        for s in &spots {
            let mut counts = [0u32; 3];
            for c in HandClass::all() {
                counts[response(*s, c) as usize] += c.combos();
            }
            assert_eq!(counts.iter().sum::<u32>(), 1326, "{}", s.title());
            assert!(counts[0] > 0 && counts[2] > 0, "{}", s.title());
        }
        assert!(Spot::new(Hero::Hj, Position::Hj).is_none());
        assert!(Spot::new(Hero::Btn, Position::Sb).is_none());
        assert!(Spot::new(Hero::Bb, Position::Sb).is_some());
        assert_eq!(Spot::openers(Hero::Hj), [Position::Utg]);
        assert_eq!(Spot::openers(Hero::Bb).len(), 5);
    }

    #[test]
    fn data_errors_are_reported() {
        let base = "PREMIUM: AA\n";
        assert!(parse(base).unwrap_err().contains("missing"));
        assert!(parse("HJ vs CO continue: AA\n")
            .unwrap_err()
            .contains("never faces"));
        let bad = DATA.replace("HJ vs EP reraise: QQ+", "HJ vs EP reraise: 22 QQ+");
        assert!(parse(&bad)
            .unwrap_err()
            .contains("not in its continue range"));
    }

    #[test]
    fn continue_shares_fall_in_sensible_bands() {
        use Hero as H;
        use Position as P;
        // (hero, opener, lowest continue share, highest continue share)
        let bands = [
            (H::Hj, P::Utg, 0.06, 0.12),
            (H::Co, P::Hj, 0.07, 0.13),
            (H::Btn, P::Utg, 0.09, 0.15),
            (H::Btn, P::Co, 0.13, 0.20),
            (H::Sb, P::Utg, 0.06, 0.12),
            (H::Sb, P::Btn, 0.15, 0.23),
            (H::Bb, P::Utg, 0.18, 0.28),
            (H::Bb, P::Co, 0.26, 0.36),
            (H::Bb, P::Btn, 0.50, 0.60),
            (H::Bb, P::Sb, 0.55, 0.68),
        ];
        for (hero, opener, low, high) in bands {
            let s = spot(hero, opener);
            let share = continue_share(s);
            assert!(
                (low..=high).contains(&share),
                "{} continues {:.1}%",
                s.title(),
                share * 100.0
            );
        }
        for s in Spot::all() {
            let rr = reraise_share(s);
            assert!((0.025..=0.15).contains(&rr), "{} 3-bets {rr}", s.title());
        }
        // The big blind continues mostly by calling; the small blind mostly by
        // re-raising.
        for opener in Spot::openers(H::Bb) {
            let s = spot(H::Bb, opener);
            assert!(reraise_share(s) * 2.0 < continue_share(s), "{}", s.title());
        }
        for opener in Spot::openers(H::Sb) {
            let s = spot(H::Sb, opener);
            assert!(reraise_share(s) * 2.0 > continue_share(s), "{}", s.title());
        }
        // The big blind defends widest against every opener.
        for opener in [P::Utg, P::Hj, P::Co, P::Btn] {
            for hero in Hero::ALL {
                if let Some(s) = Spot::new(hero, opener) {
                    assert!(continue_share(spot(H::Bb, opener)) >= continue_share(s));
                }
            }
        }
    }

    #[test]
    fn continue_ranges_widen_against_later_openers() {
        for hero in Hero::ALL {
            let openers = Spot::openers(hero);
            for pair in openers.windows(2) {
                let (early, late) = (spot(hero, pair[0]), spot(hero, pair[1]));
                for c in HandClass::all() {
                    if response(early, c).continues() {
                        assert!(
                            response(late, c).continues(),
                            "{c} continues in {} but not {}",
                            early.title(),
                            late.title()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reraises_are_continues_and_premiums_reraise_everywhere() {
        for s in Spot::all() {
            for c in HandClass::all() {
                if response(s, c) == Response::Reraise {
                    assert!(response(s, c).continues());
                    assert!(!folds_everywhere(c));
                    // A hand re-raised against an opener still continues
                    // against every later opener from the same seat.
                    for later in Spot::openers(s.hero())
                        .into_iter()
                        .filter(|o| *o > s.opener())
                    {
                        assert!(response(spot(s.hero(), later), c).continues(), "{c}");
                    }
                }
            }
            for text in ["AA", "KK", "QQ", "AKs", "AKo"] {
                assert!(is_premium(class(text)));
                assert_eq!(response(s, class(text)), Response::Reraise, "{}", s.title());
            }
            assert_eq!(response(s, class("72o")), Response::Fold);
        }
        assert!(!is_premium(class("JJ")));
        assert!(folds_everywhere(class("72o")));
    }

    #[test]
    fn grades_follow_the_documented_rules() {
        let bb_btn = spot(Hero::Bb, Position::Btn);
        let hj_utg = spot(Hero::Hj, Position::Utg);
        assert_eq!(grade(hj_utg, class("AA"), Response::Reraise), Grade::Best);
        assert_eq!(grade(hj_utg, class("AKo"), Response::Fold), Grade::Blunder);
        // AA is surrounded by re-raises, so calling it is not next to the line.
        assert!(!near_reraise_line(hj_utg, class("AA")));
        assert_eq!(grade(hj_utg, class("AA"), Response::Call), Grade::Wrong);
        // JJ calls, QQ above it re-raises: a Call/Re-raise mix-up is close.
        assert_eq!(response(hj_utg, class("JJ")), Response::Call);
        assert_eq!(
            grade(hj_utg, class("JJ"), Response::Reraise),
            Grade::Inaccuracy
        );
        assert_eq!(
            grade(hj_utg, class("QQ"), Response::Call),
            Grade::Inaccuracy
        );
        // 77 calls and 66 folds: both sit on the continue line.
        assert_eq!(
            grade(hj_utg, class("66"), Response::Call),
            Grade::Inaccuracy
        );
        assert_eq!(
            grade(hj_utg, class("77"), Response::Fold),
            Grade::Inaccuracy
        );
        // Folding a mid-range call deep inside the range: wrong.
        assert!(!near_continue_line(bb_btn, class("KTo")));
        assert_eq!(grade(bb_btn, class("KTo"), Response::Fold), Grade::Wrong);
        // Re-raising trash that folds everywhere is a blunder; calling it is wrong.
        assert_eq!(
            grade(bb_btn, class("72o"), Response::Reraise),
            Grade::Blunder
        );
        assert_eq!(grade(hj_utg, class("72o"), Response::Call), Grade::Wrong);
        // Re-raising a hand that only folds here (it continues elsewhere) is wrong.
        assert_eq!(grade(hj_utg, class("K9o"), Response::Reraise), Grade::Wrong);
    }

    #[test]
    fn grid_brackets_the_hand_and_uses_the_three_glyphs() {
        let lines = grid_lines(spot(Hero::Btn, Position::Co), Some(class("A5s")));
        assert_eq!(lines.len(), 15);
        assert!(lines[1].starts_with("A  R "), "{}", lines[1]);
        assert_eq!(lines.iter().filter(|l| l.contains('[')).count(), 2);
        assert!(lines.iter().all(|l| l.chars().count() <= 80));
        assert!(lines[14].starts_with("R Re-raise  C Call  . Fold"));
        let glyphs: std::collections::BTreeSet<char> = lines[1..14]
            .iter()
            .flat_map(|l| l[2..].chars())
            .filter(|c| !matches!(c, ' ' | '[' | ']'))
            .collect();
        assert_eq!(glyphs, ['.', 'C', 'R'].into_iter().collect());
    }

    #[test]
    fn reasons_are_one_sentence_without_digits_or_dashes() {
        for s in Spot::all() {
            for c in HandClass::all() {
                let text = reason(s, c);
                assert!(text.ends_with('.'), "{text}");
                assert_eq!(text.matches(". ").count(), 0, "{text}");
                assert!(!text
                    .chars()
                    .any(|ch| ch.is_ascii_digit() || ch == '\u{2014}'));
            }
        }
    }
}
