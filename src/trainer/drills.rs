//! Small reviewed offline drills. Answers are intentionally categorical and explain ambiguity.
//!
//! Four topics use fixed reviewed questions. The two hand-chart topics generate
//! their questions from a seeded RNG and the baseline chart in [`super::chart`]:
//! each question picks a seat uniformly (UTG, HJ, CO, BTN, SB), then one of the
//! 169 hand classes uniformly (not one of the 1326 combinations), then concrete
//! suits. Uniform classes show every cell of the chart equally often, so pairs
//! and suited hands appear more often than they are dealt at a table. The
//! warm-up draws only from its 13 pairs and 78 suited classes.
//!
//! The facing-raise topic is generated the same way from the vs-open chart in
//! [`super::vs_open`]: a seat uniformly from HJ, CO, BTN, SB and BB, then an
//! opener uniformly from the seats before it, then a hand class uniformly.
use super::{
    chart::{self, Category, HandClass, HandKind, Position, WarmupCategory},
    grade::{Grade, GradedDecision},
    skills::{Check, CheckKind, SkillMap, Subskill},
    storage::{DrillProgress, Progress},
    vs_open::{self, Response},
};
use crate::game::deck::{Card, Suit};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{BufRead, Write},
};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum DrillTopic {
    StartingHands,
    Position,
    CallingPrices,
    ValueBetting,
    /// Position-aware opening chart (OpenFelt baseline, not solver output).
    HandChart,
    /// The simplified warm-up chart: pairs and suited hands, no position.
    HandChartWarmup,
    /// Facing one open raise: re-raise, call or fold (OpenFelt baseline).
    FacingRaise,
}
impl DrillTopic {
    pub fn title(self) -> &'static str {
        match self {
            Self::StartingHands => "starting hands",
            Self::Position => "position",
            Self::CallingPrices => "calling prices",
            Self::ValueBetting => "value betting",
            Self::HandChart => "hand chart",
            Self::HandChartWarmup => "hand chart (warm-up)",
            Self::FacingRaise => "facing a raise",
        }
    }

    /// Every topic, in the order shown by `--stats`.
    pub const ALL: [DrillTopic; 7] = [
        Self::StartingHands,
        Self::Position,
        Self::CallingPrices,
        Self::ValueBetting,
        Self::HandChart,
        Self::HandChartWarmup,
        Self::FacingRaise,
    ];

    /// Key under which drill totals are stored in `progress.json`.
    pub fn progress_key(self) -> String {
        format!("{self:?}").to_ascii_lowercase()
    }

    /// The topic stored under a `progress.json` key, if any.
    pub fn from_progress_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.progress_key() == key)
    }

    /// True for topics whose questions are generated from the chart.
    pub fn is_generated(self) -> bool {
        matches!(
            self,
            Self::HandChart | Self::HandChartWarmup | Self::FacingRaise
        )
    }

    /// Questions per `--drill` set.
    pub fn set_size(self) -> usize {
        if self.is_generated() {
            10
        } else {
            3
        }
    }
}

/// The hand and seat behind a generated chart question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartSpot {
    Seat {
        position: Position,
        cards: [Card; 2],
    },
    Warmup {
        cards: [Card; 2],
    },
    /// Facing one open raise, from the vs-open chart.
    VsOpen {
        spot: vs_open::Spot,
        cards: [Card; 2],
    },
}

impl ChartSpot {
    pub fn class(self) -> HandClass {
        let (Self::Seat { cards, .. } | Self::Warmup { cards } | Self::VsOpen { cards, .. }) = self;
        HandClass::from_cards(cards[0], cards[1])
    }
}

#[derive(Debug, Clone)]
pub struct Question {
    pub prompt: Cow<'static, str>,
    pub choices: &'static [&'static str],
    pub accepted: &'static [usize],
    pub explanation: Cow<'static, str>,
    /// Set for generated hand-chart questions.
    pub spot: Option<ChartSpot>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub accepted: bool,
    pub explanation: Cow<'static, str>,
    /// Chart grade for position-aware and facing-raise chart questions; `None`
    /// elsewhere.
    pub grade: Option<Grade>,
}
pub fn grade(q: &Question, choice: usize) -> Answer {
    let grade = match q.spot {
        Some(spot @ ChartSpot::Seat { position, .. }) => Category::ALL
            .get(choice)
            .map(|chosen| chart::grade(position, spot.class(), *chosen)),
        Some(chart_spot @ ChartSpot::VsOpen { spot, .. }) => Response::ALL
            .get(choice)
            .map(|chosen| vs_open::grade(spot, chart_spot.class(), *chosen)),
        _ => None,
    };
    Answer {
        accepted: q.accepted.contains(&choice),
        explanation: q.explanation.clone(),
        grade,
    }
}

/// The chart shown after answering a generated question, with the hand
/// bracketed. Empty for fixed questions.
pub fn reveal_lines(q: &Question) -> Vec<String> {
    match q.spot {
        Some(spot @ ChartSpot::Seat { position, .. }) => {
            let mut lines = vec![format!("{} chart: {}", position.name(), chart::CHART_LABEL)];
            lines.extend(chart::grid_lines(position, Some(spot.class())));
            lines
        }
        Some(spot @ ChartSpot::Warmup { .. }) => {
            let mut lines = vec![chart::WARMUP_LABEL.to_string()];
            lines.extend(chart::warmup_grid_lines(Some(spot.class())));
            lines
        }
        Some(chart_spot @ ChartSpot::VsOpen { spot, .. }) => {
            let mut lines = vec![format!("{}: {}", spot.title(), chart::CHART_LABEL)];
            lines.extend(vs_open::grid_lines(spot, Some(chart_spot.class())));
            lines
        }
        None => Vec::new(),
    }
}

const SEAT_CHOICES: &[&str] = &[
    "Raise, and keep playing if re-raised",
    "Raise if no one has raised yet",
    "Fold",
];
const VS_OPEN_CHOICES: &[&str] = &["Re-raise (3-bet)", "Call", "Fold"];
const WARMUP_CHOICES: &[&str] = &[
    "Playable",
    "Playable to an extent",
    "Playable until the first raise",
    "Unplayable (check/fold only)",
];
static ACCEPT_ONE: [[usize; 1]; 4] = [[0], [1], [2], [3]];

/// Greedy word wrap so drill replies fit an 80-column terminal.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// One card as drill text, using "T" for ten so prompts match the chart grid.
pub fn card_text(card: Card) -> String {
    format!("{}{}", chart::rank_char(card.rank), card.suit.symbol())
}

fn hand_text(cards: [Card; 2]) -> String {
    format!("{}{}", card_text(cards[0]), card_text(cards[1]))
}

/// Human-readable name for a drill progress key, such as "hand chart (warm-up)"
/// for `handchartwarmup`. Unknown keys are returned unchanged.
pub fn topic_name(key: &str) -> String {
    DrillTopic::from_progress_key(key).map_or_else(|| key.to_string(), |t| t.title().to_string())
}

/// Stable skill-check id for a generated chart question: seat (or warm-up),
/// hand class and the set's seed.
pub fn chart_check_id(spot: ChartSpot, seed: u64) -> String {
    match spot {
        ChartSpot::Seat { position, .. } => {
            format!("chart:{}:{}:{seed}", position.short(), spot.class())
        }
        ChartSpot::Warmup { .. } => format!("chart:warmup:{}:{seed}", spot.class()),
        ChartSpot::VsOpen { spot: vs, .. } => format!(
            "vsopen:{}:{}:{}:{seed}",
            vs.hero().short(),
            vs.opener().short(),
            spot.class()
        ),
    }
}

fn seat_question(position: Position, cards: [Card; 2]) -> Question {
    let class = HandClass::from_cards(cards[0], cards[1]);
    let correct = chart::category(position, class);
    let index = Category::ALL
        .iter()
        .position(|c| *c == correct)
        .unwrap_or(2);
    let seat = position.at();
    Question {
        prompt: format!(
            "Position: {}, nobody has entered the pot\n   {} {}",
            position.name(),
            card_text(cards[0]),
            card_text(cards[1])
        )
        .into(),
        choices: SEAT_CHOICES,
        accepted: &ACCEPT_ONE[index],
        explanation: format!(
            "{} {seat}: {}. {}",
            hand_text(cards),
            correct.name(),
            chart::reason(position, class)
        )
        .into(),
        spot: Some(ChartSpot::Seat { position, cards }),
    }
}

fn vs_open_question(spot: vs_open::Spot, cards: [Card; 2]) -> Question {
    let class = HandClass::from_cards(cards[0], cards[1]);
    let correct = vs_open::response(spot, class);
    let index = Response::ALL
        .iter()
        .position(|r| *r == correct)
        .unwrap_or(2);
    let opener = spot.opener();
    Question {
        prompt: format!(
            "Position: {}, {} raises first in, everyone else folds\n   {} {}",
            spot.hero().name(),
            opener.short(),
            card_text(cards[0]),
            card_text(cards[1])
        )
        .into(),
        choices: VS_OPEN_CHOICES,
        accepted: &ACCEPT_ONE[index],
        explanation: format!(
            "{} {} against a raise from {}: {}. {}",
            hand_text(cards),
            spot.hero().at(),
            opener.phrase(),
            correct.name(),
            vs_open::reason(spot, class)
        )
        .into(),
        spot: Some(ChartSpot::VsOpen { spot, cards }),
    }
}

fn warmup_question(cards: [Card; 2]) -> Question {
    let class = HandClass::from_cards(cards[0], cards[1]);
    let correct = chart::warmup_category(class).unwrap_or(WarmupCategory::Unplayable);
    let index = WarmupCategory::ALL
        .iter()
        .position(|c| *c == correct)
        .unwrap_or(3);
    Question {
        prompt: format!(
            "Warm-up chart, any seat\n   {} {}",
            card_text(cards[0]),
            card_text(cards[1])
        )
        .into(),
        choices: WARMUP_CHOICES,
        accepted: &ACCEPT_ONE[index],
        explanation: format!(
            "{} in the warm-up chart: {}. {}",
            hand_text(cards),
            correct.description(),
            chart::warmup_reason(correct)
        )
        .into(),
        spot: Some(ChartSpot::Warmup { cards }),
    }
}

/// Concrete cards for a class with random suits.
fn deal(class: HandClass, rng: &mut StdRng) -> [Card; 2] {
    let mut suits = [Suit::Spades, Suit::Hearts, Suit::Diamonds, Suit::Clubs];
    suits.shuffle(rng);
    let second = if class.kind == HandKind::Suited {
        suits[0]
    } else {
        suits[1]
    };
    [Card::new(class.hi, suits[0]), Card::new(class.lo, second)]
}

/// Seeded chart questions; the same seed always yields the same set.
pub fn generate(topic: DrillTopic, seed: u64, count: usize) -> Vec<Question> {
    let mut rng = StdRng::seed_from_u64(seed);
    let classes = HandClass::all();
    let warmup: Vec<HandClass> = classes
        .iter()
        .copied()
        .filter(|c| c.kind != HandKind::Offsuit)
        .collect();
    (0..count)
        .map(|_| match topic {
            DrillTopic::HandChartWarmup => {
                let class = warmup[rng.gen_range(0..warmup.len())];
                warmup_question(deal(class, &mut rng))
            }
            DrillTopic::FacingRaise => {
                let hero = vs_open::Hero::ALL[rng.gen_range(0..vs_open::Hero::ALL.len())];
                let openers = vs_open::Spot::openers(hero);
                let opener = openers[rng.gen_range(0..openers.len())];
                let spot = vs_open::Spot::new(hero, opener).expect("opener acts first");
                let class = classes[rng.gen_range(0..classes.len())];
                vs_open_question(spot, deal(class, &mut rng))
            }
            _ => {
                let position = Position::ALL[rng.gen_range(0..Position::ALL.len())];
                let class = classes[rng.gen_range(0..classes.len())];
                seat_question(position, deal(class, &mut rng))
            }
        })
        .collect()
}

pub fn questions(topic: DrillTopic) -> Vec<Question> {
    match topic {
 DrillTopic::HandChart | DrillTopic::HandChartWarmup | DrillTopic::FacingRaise => generate(topic, 0, 20),
 DrillTopic::StartingHands=>vec![
  q("Six-handed, first to enter from early position with 7♣ 2♦. Baseline?", &["Fold","Call","Raise"], &[0], "This reviewed starting band folds weak, disconnected offsuit hands early."),
  q("Six-handed, unopened button with A♠ 8♠. Baseline?", &["Fold","Raise","Only call"], &[1], "A suited ace clears the trainer's late-position opening threshold."),
  q("Facing a raise with A♣ A♦ at deep stacks. Reasonable choices?", &["Fold","Call","Re-raise"], &[1,2], "Calling and re-raising can both be defensible. The exercise does not prescribe a solver frequency."),
  q("Facing a raise with K♣ 4♦ and no read. Baseline?", &["Continue","Fold","Always bluff re-raise"], &[1], "Weak offsuit kings are often dominated and sit outside this trainer's continue band."),],
 DrillTopic::Position=>vec![
  q("Why can the button usually open more hands than early position?", &["It acts later with fewer players remaining","Its cards are stronger","It pays no blinds"], &[0], "Position changes available information and how many players remain, not card strength."),
  q("Who normally acts first after the flop?", &["Button","First seat left of the button that can act","Last preflop raiser always"], &[1], "Postflop action begins left of the button and skips folded or all-in seats that cannot act; this is often, but not always, a blind."),
  q("Same marginal hand, unopened pot: where is a raise more defensible?", &["Early position","Button","Position never matters"], &[1], "Fewer players remain behind on the button."),
  q("What does position guarantee?", &["Profit","More information when acting later","Winning at showdown"], &[1], "Position supplies information; it does not guarantee an outcome."),],
 DrillTopic::CallingPrices=>vec![
  q("Pot is 20 before a 5-chip call. Contestable pot after calling?", &["20","25","30"], &[1], "The after-call pot includes the five chips you add: 25. This is arithmetic, not a claim the call is profitable."),
  q("You have 3 chips left facing 10. What is the legal call cost?", &["10","3","0"], &[1], "A call is capped by the remaining stack."),
  q("Does a cheap call automatically make a weak hand profitable?", &["Yes","No","Only on the river"], &[1], "Price is one input. Opponent ranges, future action, and the chance of winning still matter."),
  q("An opponent's unmatched excess is included in your contestable pot?", &["Always","Only if you can match it","Never any opponent chips"], &[1], "You can win only matched contribution layers for which you are eligible."),],
 DrillTopic::ValueBetting=>vec![
  q("A value bet primarily expects what?", &["Worse hands to call","Better hands to fold","Everyone to fold"], &[0], "Value comes from plausible worse hands continuing."),
  q("A bluff primarily expects what?", &["Worse hands to call","Better hands to fold","A guaranteed win"], &[1], "A bluff targets folds from hands that currently beat yours; success is never guaranteed."),
  q("You cannot name a worse hand that calls or a better hand that folds. Best review?", &["Bet automatically","Clarify the purpose before betting","Always all-in"], &[1], "A clear value or bluff target makes the betting plan reviewable."),
  q("Can checking a strong hand ever be defensible?", &["Yes, depending on ranges and action","Never","Only if all-in"], &[0], "Multiple lines can be defensible; this drill avoids declaring one universal action."),],
}
}
fn q(
    prompt: &'static str,
    choices: &'static [&'static str],
    accepted: &'static [usize],
    explanation: &'static str,
) -> Question {
    Question {
        prompt: prompt.into(),
        choices,
        accepted,
        explanation: explanation.into(),
        spot: None,
    }
}

pub fn selected(topic: DrillTopic, seed: u64, count: usize) -> Vec<Question> {
    if topic.is_generated() {
        return generate(topic, seed, count);
    }
    let mut all = questions(topic);
    all.shuffle(&mut StdRng::seed_from_u64(seed));
    all.truncate(count.min(all.len()));
    all
}
pub fn record(progress: &mut Progress, topic: DrillTopic, answers: &[bool]) {
    let p = progress.drills.entry(topic.progress_key()).or_default();
    p.attempts += answers.len() as u64;
    p.correct += answers.iter().filter(|a| **a).count() as u64;
    p.completed_sets += 1;
}
pub fn recommendation(progress: &Progress) -> Option<String> {
    recommendation_with(progress, &BTreeMap::new())
}

/// Practice advice backed by repeated local reconsiderations, explicit bookmarks, or drill scores.
/// One uncertain decision is not treated as a weakness.
pub fn recommendation_with(
    progress: &Progress,
    bookmarks: &BTreeMap<String, u64>,
) -> Option<String> {
    let pattern = progress
        .review_patterns
        .iter()
        .filter(|(concept, pattern)| pattern.reconsider >= 3 && drill_for(concept).is_some())
        .max_by_key(|(_, pattern)| (pattern.reconsider, pattern.seen));
    if let Some((concept, pattern)) = pattern {
        let (slug, title) = drill_for(concept)?;
        return Some(format!(
            "Practice {title}: {} reconsider assessments across {} decisions about {concept}. This is a repeated local heuristic pattern, not a solver grade. Run openfelt --drill {slug}.",
            pattern.reconsider, pattern.seen
        ));
    }
    let bookmark = bookmarks
        .iter()
        .filter(|(concept, count)| **count >= 1 && drill_for(concept).is_some())
        .max_by_key(|(_, count)| *count);
    if let Some((concept, count)) = bookmark {
        let (slug, title) = drill_for(concept)?;
        let spots = if *count == 1 { "decision" } else { "decisions" };
        return Some(format!(
            "Practice {title}: you bookmarked {count} {spots} about {concept}. Run openfelt --drill {slug}."
        ));
    }
    progress
        .drills
        .iter()
        .filter(|(_, p)| p.attempts >= 6)
        .min_by_key(|(_, p)| p.correct * 100 / p.attempts.max(1))
        .and_then(|(topic, p)| {
            let pct = p.correct * 100 / p.attempts.max(1);
            (pct < 75).then(|| {
                format!(
                    "Practice {}: {}/{} reviewed answers were accepted across {} completed sets.",
                    topic_name(topic),
                    p.correct,
                    p.attempts,
                    p.completed_sets
                )
            })
        })
}

fn drill_for(concept: &str) -> Option<(&'static str, &'static str)> {
    match concept {
        "Preflop position-aware opening" => Some(("hand-chart", "hand chart")),
        "Preflop after limpers" => Some(("position", "position")),
        "Preflop facing a raise" => Some(("facing-raise", "facing a raise")),
        "Postflop calling price" => Some(("calling-prices", "calling prices")),
        "Postflop: betting purpose" | "Postflop: value betting" => {
            Some(("value-betting", "value betting"))
        }
        _ => None,
    }
}

/// Maps reviewed coaching concepts to the closest available categorical drill.
/// These drills teach the related idea; they do not recreate a solver tree or
/// claim that the archived alternative is uniquely correct.
pub fn topic_for_concept(concept: &str) -> Option<DrillTopic> {
    match concept {
        "Preflop position-aware opening" => Some(DrillTopic::HandChart),
        "Preflop after limpers" => Some(DrillTopic::Position),
        "Preflop facing a raise" => Some(DrillTopic::FacingRaise),
        "Postflop calling price" => Some(DrillTopic::CallingPrices),
        "Postflop: betting purpose" | "Postflop: value betting" | "Heads-up river action EV" => {
            Some(DrillTopic::ValueBetting)
        }
        _ => None,
    }
}

/// Runs one drill set on a line-based terminal. For generated chart topics,
/// each answer is also recorded in `skills` as a `StartingHands` drill check on
/// day `today`, followed by `shown_answer` because the reply reveals the chart.
pub fn run<R: BufRead, W: Write>(
    topic: DrillTopic,
    seed: u64,
    input: &mut R,
    out: &mut W,
    progress: &mut Progress,
    mut skills: Option<&mut SkillMap>,
    today: u32,
) -> Result<(), String> {
    let basis = match topic {
        DrillTopic::HandChart => format!(
            "{}.\nAssumes {}. Keys 1 to 3, then Enter.",
            chart::CHART_LABEL,
            chart::CHART_ASSUMPTIONS
        ),
        DrillTopic::HandChartWarmup => {
            format!("{}.\nKeys 1 to 4, then Enter.", chart::WARMUP_LABEL)
        }
        DrillTopic::FacingRaise => format!(
            "{}.\nAssumes {}.\nKeys 1 to 3, then Enter.",
            chart::CHART_LABEL,
            vs_open::VS_OPEN_ASSUMPTIONS
        ),
        _ => "local reviewed heuristics; no solver claims".to_string(),
    };
    if topic.is_generated() {
        writeln!(out, "OpenFelt drill: {}\n{basis}", topic.title())
    } else {
        writeln!(out, "OpenFelt drill: {} ({basis})", topic.title())
    }
    .map_err(|_| "Cannot write drill")?;
    let set = selected(topic, seed, topic.set_size());
    let mut results = Vec::new();
    for (i, q) in set.iter().enumerate() {
        writeln!(out, "\n{}. {}", i + 1, q.prompt).map_err(|_| "Cannot write drill")?;
        for (j, c) in q.choices.iter().enumerate() {
            writeln!(out, "  {}. {}", j + 1, c).map_err(|_| "Cannot write drill")?;
        }
        write!(out, "> ").map_err(|_| "Cannot write drill")?;
        out.flush().map_err(|_| "Cannot write drill")?;
        let mut line = String::new();
        let bytes = input
            .read_line(&mut line)
            .map_err(|_| "Cannot read drill answer")?;
        if bytes == 0 || line.trim().eq_ignore_ascii_case("q") {
            return Err("Drill ended before completion; progress was not recorded".into());
        }
        let choice = line
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1));
        let answer = choice.map(|c| grade(q, c)).unwrap_or(Answer {
            accepted: false,
            explanation: q.explanation.clone(),
            grade: None,
        });
        results.push(answer.accepted);
        if let (Some(spot), Some(map)) = (q.spot, skills.as_deref_mut()) {
            map.record(Check {
                subskill: Subskill::StartingHands,
                id: chart_check_id(spot, seed),
                correct: answer.accepted,
                day: today,
                kind: CheckKind::Drill,
            });
            map.shown_answer(Subskill::StartingHands, today);
        }
        if q.spot.is_some() {
            if let Some(g) = answer.grade {
                writeln!(out, "{}", GradedDecision::from_chart(g).headline(0))
                    .map_err(|_| "Cannot write drill")?;
            }
            let verdict = format!(
                "{}: {}",
                if answer.accepted { "Correct" } else { "Review" },
                answer.explanation
            );
            for line in wrap(&verdict, 78).into_iter().chain(reveal_lines(q)) {
                writeln!(out, "{line}").map_err(|_| "Cannot write drill")?;
            }
            continue;
        }
        writeln!(
            out,
            "{} — {}",
            if answer.accepted {
                "Accepted"
            } else {
                "Review"
            },
            answer.explanation
        )
        .map_err(|_| "Cannot write drill")?;
    }
    record(progress, topic, &results);
    let note = if topic.is_generated() {
        "Each hand has one chart answer."
    } else {
        "Multiple defensible answers are accepted where listed."
    };
    writeln!(
        out,
        "\nSet complete: {}/{} accepted. {note}",
        results.iter().filter(|v| **v).count(),
        results.len()
    )
    .map_err(|_| "Cannot write drill")?;
    Ok(())
}

#[allow(dead_code)]
fn _keeps_type_documented(_: DrillProgress) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    fn every_topic_has_variants_and_only_declared_answers_score() {
        for topic in [
            DrillTopic::StartingHands,
            DrillTopic::Position,
            DrillTopic::CallingPrices,
            DrillTopic::ValueBetting,
        ] {
            let qs = questions(topic);
            assert!(qs.len() >= 4);
            for q in qs {
                assert!(!q.accepted.is_empty());
                for i in 0..q.choices.len() {
                    assert_eq!(grade(&q, i).accepted, q.accepted.contains(&i));
                }
            }
        }
        assert_ne!(
            selected(DrillTopic::Position, 1, 3)
                .iter()
                .map(|q| q.prompt.clone())
                .collect::<Vec<_>>(),
            selected(DrillTopic::Position, 2, 3)
                .iter()
                .map(|q| q.prompt.clone())
                .collect::<Vec<_>>()
        );
    }
    #[test]
    fn walkthrough_persists_attempts_separately_and_recommends_only_after_evidence() {
        let mut p = Progress::default();
        let mut output = Vec::new();
        run(
            DrillTopic::CallingPrices,
            7,
            &mut std::io::Cursor::new(b"1\n1\n1\n"),
            &mut output,
            &mut p,
            None,
            0,
        )
        .unwrap();
        assert_eq!(p.decisions, 0);
        let dp = p.drills.get("callingprices").unwrap();
        assert_eq!(dp.attempts, 3);
        assert_eq!(dp.completed_sets, 1);
        assert!(String::from_utf8(output).unwrap().contains("Set complete"));
        assert!(recommendation(&p).is_none());
        record(&mut p, DrillTopic::CallingPrices, &[false, false, false]);
        assert!(recommendation(&p).unwrap().contains("6 reviewed answers"));
    }
    #[test]
    fn truncated_input_does_not_record_a_completed_set() {
        let mut p = Progress::default();
        let mut out = Vec::new();
        assert!(run(
            DrillTopic::Position,
            3,
            &mut std::io::Cursor::new(b"1\n"),
            &mut out,
            &mut p,
            None,
            0
        )
        .is_err());
        assert!(p.drills.is_empty());
    }
    #[test]
    fn existing_topics_keep_fixed_questions_and_three_question_sets() {
        for topic in [
            DrillTopic::StartingHands,
            DrillTopic::Position,
            DrillTopic::CallingPrices,
            DrillTopic::ValueBetting,
        ] {
            assert!(!topic.is_generated());
            assert_eq!(topic.set_size(), 3);
            for q in questions(topic) {
                assert!(q.spot.is_none());
                assert!(reveal_lines(&q).is_empty());
                assert_eq!(grade(&q, 0).grade, None);
            }
        }
    }
    #[test]
    fn hand_chart_questions_are_seeded_and_agree_with_the_chart() {
        let a = generate(DrillTopic::HandChart, 42, 10);
        let b = generate(DrillTopic::HandChart, 42, 10);
        let c = generate(DrillTopic::HandChart, 43, 10);
        let spots = |qs: &[Question]| qs.iter().map(|q| q.spot).collect::<Vec<_>>();
        assert_eq!(spots(&a), spots(&b));
        assert_ne!(spots(&a), spots(&c));
        assert_eq!(selected(DrillTopic::HandChart, 42, 10).len(), 10);
        for q in generate(DrillTopic::HandChart, 9, 300) {
            let Some(spot @ ChartSpot::Seat { position, cards }) = q.spot else {
                panic!("seat question expected");
            };
            assert_ne!(cards[0], cards[1]);
            let correct = chart::category(position, spot.class());
            assert_eq!(q.choices.len(), 3);
            assert_eq!(q.accepted.len(), 1);
            assert_eq!(Category::ALL[q.accepted[0]], correct);
            let answer = grade(&q, q.accepted[0]);
            assert!(answer.accepted);
            assert_eq!(answer.grade, Some(Grade::Best));
            assert!(q.explanation.contains(&format!(": {}. ", correct.name())));
            assert!(!q.explanation.contains('\u{2014}'));
            let lines = reveal_lines(&q);
            assert!(lines[0].contains("OpenFelt baseline, not solver output"));
            assert_eq!(lines.iter().filter(|l| l.contains('[')).count(), 2);
        }
    }
    #[test]
    fn warmup_questions_deal_only_pairs_and_suited_hands() {
        let qs = generate(DrillTopic::HandChartWarmup, 5, 400);
        let mut seen = std::collections::HashSet::new();
        for q in &qs {
            let Some(spot @ ChartSpot::Warmup { cards }) = q.spot else {
                panic!("warm-up question expected");
            };
            assert!(cards[0].rank == cards[1].rank || cards[0].suit == cards[1].suit);
            let category = chart::warmup_category(spot.class()).unwrap();
            assert_eq!(q.choices.len(), 4);
            assert_eq!(WarmupCategory::ALL[q.accepted[0]], category);
            assert_eq!(grade(q, q.accepted[0]).grade, None);
            assert!(reveal_lines(q)[0].starts_with("Simplified warm-up chart"));
            seen.insert(spot.class());
        }
        assert!(seen.len() > 80, "classes drawn uniformly: {}", seen.len());
    }
    #[test]
    fn hand_chart_walkthrough_records_ten_answers_and_fits_the_terminal() {
        let mut p = Progress::default();
        let mut output = Vec::new();
        let input = "2\n".repeat(10);
        let mut skills = SkillMap::default();
        run(
            DrillTopic::HandChart,
            11,
            &mut std::io::Cursor::new(input.into_bytes()),
            &mut output,
            &mut p,
            Some(&mut skills),
            500,
        )
        .unwrap();
        assert_eq!(
            skills
                .state(Subskill::StartingHands)
                .unwrap()
                .last_shown_day,
            Some(500)
        );
        // A set answered entirely correctly keeps every distinct id as
        // evidence. All answers fall on the day the answer was shown, so the
        // level does not rise yet.
        let set = generate(DrillTopic::HandChart, 11, 10);
        let correct_input: String = set
            .iter()
            .map(|q| format!("{}\n", q.accepted[0] + 1))
            .collect();
        let mut skills = SkillMap::default();
        run(
            DrillTopic::HandChart,
            11,
            &mut std::io::Cursor::new(correct_input.into_bytes()),
            &mut Vec::new(),
            &mut Progress::default(),
            Some(&mut skills),
            500,
        )
        .unwrap();
        let state = skills.state(Subskill::StartingHands).unwrap();
        let expected = set
            .iter()
            .map(|q| chart_check_id(q.spot.unwrap(), 11))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(skills.level(Subskill::StartingHands), 0);
        assert_eq!(
            state
                .correct_since_change
                .iter()
                .map(|c| c.id.clone())
                .collect::<std::collections::BTreeSet<_>>(),
            expected
        );
        let dp = p.drills.get("handchart").unwrap();
        assert_eq!(dp.attempts, 10);
        assert_eq!(dp.completed_sets, 1);
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("OpenFelt baseline, not solver output"));
        assert!(text.contains("Chart · OpenFelt baseline"));
        assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");
        // One question with its reply stays within a 30-line screen.
        let first = text.split("\n2. ").next().unwrap();
        assert!(first.lines().count() <= 30, "{first}");
        let mut warm = Progress::default();
        run(
            DrillTopic::HandChartWarmup,
            11,
            &mut std::io::Cursor::new("4\n".repeat(10).into_bytes()),
            &mut Vec::new(),
            &mut warm,
            None,
            0,
        )
        .unwrap();
        assert_eq!(warm.drills["handchartwarmup"].attempts, 10);
    }
    #[test]
    fn facing_raise_questions_are_seeded_and_agree_with_the_vs_open_chart() {
        let spots = |qs: &[Question]| qs.iter().map(|q| q.spot).collect::<Vec<_>>();
        assert_eq!(
            spots(&generate(DrillTopic::FacingRaise, 42, 10)),
            spots(&generate(DrillTopic::FacingRaise, 42, 10))
        );
        assert_ne!(
            spots(&generate(DrillTopic::FacingRaise, 42, 10)),
            spots(&generate(DrillTopic::FacingRaise, 43, 10))
        );
        let mut pairs = std::collections::BTreeSet::new();
        for q in generate(DrillTopic::FacingRaise, 9, 600) {
            let Some(chart_spot @ ChartSpot::VsOpen { spot, cards }) = q.spot else {
                panic!("facing-raise question expected");
            };
            pairs.insert(spot);
            assert_ne!(cards[0], cards[1]);
            assert!(spot.opener() < chart::Position::Sb || spot.hero() == vs_open::Hero::Bb);
            let correct = vs_open::response(spot, chart_spot.class());
            assert_eq!(q.choices, ["Re-raise (3-bet)", "Call", "Fold"]);
            assert_eq!(Response::ALL[q.accepted[0]], correct);
            let answer = grade(&q, q.accepted[0]);
            assert!(answer.accepted);
            assert_eq!(answer.grade, Some(Grade::Best));
            for wrong in (0..3).filter(|i| *i != q.accepted[0]) {
                let g = grade(&q, wrong).grade.unwrap();
                assert!(g >= Grade::Inaccuracy, "{g:?}");
            }
            assert!(q.prompt.contains("raises first in"));
            assert!(q.explanation.contains(&format!(": {}. ", correct.name())));
            assert!(!q.explanation.contains('\u{2014}'));
            let lines = reveal_lines(&q);
            assert!(lines[0].contains("OpenFelt baseline, not solver output"));
            assert!(lines[0].starts_with(&spot.title()));
            assert_eq!(lines.iter().filter(|l| l.contains('[')).count(), 2);
            assert!(lines.last().unwrap().starts_with("R Re-raise"));
        }
        assert_eq!(pairs.len(), 15, "every hero and opener pair appears");
    }
    #[test]
    fn facing_raise_walkthrough_records_skill_checks_and_fits_the_terminal() {
        let set = generate(DrillTopic::FacingRaise, 21, 10);
        let input: String = set
            .iter()
            .map(|q| format!("{}\n", q.accepted[0] + 1))
            .collect();
        let mut p = Progress::default();
        let mut skills = SkillMap::default();
        let mut output = Vec::new();
        run(
            DrillTopic::FacingRaise,
            21,
            &mut std::io::Cursor::new(input.into_bytes()),
            &mut output,
            &mut p,
            Some(&mut skills),
            500,
        )
        .unwrap();
        let state = skills.state(Subskill::StartingHands).unwrap();
        assert_eq!(state.last_shown_day, Some(500));
        let ids = state
            .correct_since_change
            .iter()
            .map(|c| c.id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let expected = set
            .iter()
            .map(|q| chart_check_id(q.spot.unwrap(), 21))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids, expected);
        assert!(ids.iter().all(|id| id.starts_with("vsopen:")));
        let dp = p.drills.get("facingraise").unwrap();
        assert_eq!((dp.attempts, dp.correct, dp.completed_sets), (10, 10, 1));
        let text = String::from_utf8(output).unwrap();
        assert!(text
            .starts_with("OpenFelt drill: facing a raise\nOpenFelt baseline, not solver output."));
        assert!(text.contains("Keys 1 to 3"));
        assert!(
            text.contains("✓✓ Best move   Chart · OpenFelt baseline"),
            "{text}"
        );
        assert!(text.contains("Set complete: 10/10 accepted."));
        assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");
        let first = text.split("\n2. ").next().unwrap();
        assert!(first.lines().count() <= 30, "{first}");
    }
    #[test]
    fn facing_a_raise_routes_to_the_facing_raise_drill() {
        assert_eq!(
            topic_for_concept("Preflop facing a raise"),
            Some(DrillTopic::FacingRaise)
        );
        assert_eq!(
            drill_for("Preflop facing a raise"),
            Some(("facing-raise", "facing a raise"))
        );
        assert_eq!(DrillTopic::FacingRaise.progress_key(), "facingraise");
        assert_eq!(topic_name("facingraise"), "facing a raise");
        assert!(DrillTopic::FacingRaise.is_generated());
        assert_eq!(DrillTopic::FacingRaise.set_size(), 10);
        use clap::ValueEnum;
        assert_eq!(
            DrillTopic::FacingRaise
                .to_possible_value()
                .unwrap()
                .get_name(),
            "facing-raise"
        );
    }
    #[test]
    fn chart_prompts_use_t_for_ten_like_the_grid() {
        let ten = Card::new(crate::game::deck::Rank::Ten, Suit::Spades);
        assert!(card_text(ten).starts_with('T'));
        let mut saw_ten = false;
        for topic in [
            DrillTopic::HandChart,
            DrillTopic::HandChartWarmup,
            DrillTopic::FacingRaise,
        ] {
            for q in generate(topic, 3, 400) {
                assert!(!q.prompt.contains("10"), "{}", q.prompt);
                assert!(!q.explanation.contains("10"), "{}", q.explanation);
                saw_ten |= q.prompt.contains('T');
            }
        }
        assert!(saw_ten);
        let q = seat_question(
            Position::Btn,
            [ten, Card::new(crate::game::deck::Rank::Ace, Suit::Spades)],
        );
        assert!(q.prompt.contains("T♠\u{FE0E} A♠\u{FE0E}"));
        assert!(q.explanation.starts_with("T♠\u{FE0E}A♠\u{FE0E}"));
    }
    #[test]
    fn preflop_opening_routes_to_hand_chart_and_names_are_readable() {
        assert_eq!(
            topic_for_concept("Preflop position-aware opening"),
            Some(DrillTopic::HandChart)
        );
        assert_eq!(
            topic_for_concept("Preflop after limpers"),
            Some(DrillTopic::Position)
        );
        let mut p = Progress::default();
        for _ in 0..3 {
            p.note_review("Preflop position-aware opening", "reconsider");
        }
        let text = recommendation(&p).unwrap();
        assert!(text.contains("Practice hand chart:"), "{text}");
        assert!(text.contains("openfelt --drill hand-chart."), "{text}");
        assert_eq!(topic_name("handchartwarmup"), "hand chart (warm-up)");
        assert_eq!(topic_name("callingprices"), "calling prices");
        assert_eq!(topic_name("legacy"), "legacy");
        let mut weak = Progress::default();
        record(&mut weak, DrillTopic::HandChartWarmup, &[false; 6]);
        let text = recommendation(&weak).unwrap();
        assert!(
            text.starts_with("Practice hand chart (warm-up): 0/6"),
            "{text}"
        );
        for topic in DrillTopic::ALL {
            assert_eq!(
                DrillTopic::from_progress_key(&topic.progress_key()),
                Some(topic)
            );
        }
    }
    #[test]
    fn repeated_reconsiderations_and_bookmarks_recommend_with_evidence() {
        let mut p = Progress::default();
        p.note_review("Preflop facing a raise", "uncertain");
        p.note_review("Preflop facing a raise", "reconsider");
        assert!(recommendation(&p).is_none());
        p.note_review("Postflop: folding", "reconsider");
        p.note_review("Postflop: folding", "reconsider");
        p.note_review("Postflop: folding", "reconsider");
        assert!(
            recommendation(&p).is_none(),
            "uncertain postflop concepts are not graded"
        );
        p.note_review("Preflop facing a raise", "reconsider");
        p.note_review("Preflop facing a raise", "reasonable");
        assert!(
            recommendation(&p).is_none(),
            "two reconsiderations are not enough"
        );
        p.note_review("Preflop facing a raise", "reconsider");
        let text = recommendation(&p).unwrap();
        assert!(text.contains("3 reconsider assessments"));
        assert!(text.contains("Practice facing a raise"));
        assert!(text.contains("openfelt --drill facing-raise"));
        assert!(!text.contains("solver grade is"));
        let mut bookmarks = BTreeMap::new();
        bookmarks.insert("Postflop calling price".into(), 1);
        let marked = recommendation_with(&Progress::default(), &bookmarks).unwrap();
        assert!(marked.contains("bookmarked 1 decision"));
        assert!(marked.contains("calling prices"));
        assert!(!marked.to_ascii_lowercase().contains("weakness"));
    }
}
