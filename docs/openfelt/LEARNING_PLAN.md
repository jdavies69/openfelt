# Learning plan: Play, Review, Drill

Status: proposal, 2026-11-30. Nothing in this document is implemented yet.
Owner decisions still open are listed in section 11.

## 1. Goal

Take a player who knows nothing about poker to a competent, theory-grounded
No-Limit Hold'em player, using only the local app.

"Expert" is deliberately not the promise. Expert play also depends on adjusting
to real opponents, and heuristic bots cannot teach that. The plan states what the
app can certify at each stage (section 9) and stops there.

Requested features this plan covers:

1. A starting-hand drill: see two cards, pick the category.
2. The probability that other hands beat you while you play.
3. A five-tier grade on decisions: best, correct, inaccuracy, wrong, blunder.
4. A plain explanation of why a blunder was a blunder.
5. A learning mode that drills the hands you played badly.
6. A visible path from beginner upward (skill map, placement, spaced review).

## 2. Design principles

These are the rules every slice is checked against.

1. **One loop, three verbs.** Play a hand, Review the grade, Drill the mistakes.
   Every screen belongs to exactly one of the three.
2. **One grade scale everywhere.** The same five tiers, icons and words appear at
   the table, in review, in drills and in progress. No second vocabulary.
3. **One line first, detail on request.** The default feedback is a single verdict
   line and one reason. `?` expands it. Nothing else is shown unasked.
4. **Every number names its source.** Each grade and percentage carries one of
   three labels: `Solver`, `Estimate`, or `Chart`. A spot the app cannot grade
   honestly says "not graded" instead of guessing. This follows CONTRIBUTING.md:
   numerical claims must be tied to tested computations and stated assumptions.
5. **Grade the decision, never the outcome.** A good call that loses is still
   good. The drill queue is fed by grades only, never by chips won or lost.
6. **No new required setup.** Defaults work on first launch. No account, key,
   download or setting is needed for any feature in phases 1 to 5.
7. **Never depend on colour alone.** Each tier has an icon and a word as well as a
   colour, so it reads on monochrome terminals and for colour-blind players.
8. **One source of truth per fact.** One preflop chart, one range model, one
   grading function. Coach, drill and grader all read the same data.

## 3. What exists today, and the gaps

| Area | Exists | Gap |
|---|---|---|
| Decision capture | Frozen pre-decision `Observation` and `Decision`, saved to `decisions.jsonl` and the replay archive (`src/trainer/facts.rs`, `storage.rs`, `replay.rs`) | Per-action EVs and grades are not stored, so a saved spot cannot be re-asked without re-solving |
| Solver | Vendored `postflop-solver`, live review of heads-up river spots only, 5 s / 128 MB / 1,000-iteration limits (`live_solver.rs`) | No turn or flop; serialization was removed from the vendored copy (`vendor/postflop-solver/OPENFELT.md`), so there is no way to store solved trees |
| Ranges | Heuristic public-action range model, river only (`ranges.rs`, `public-action-heuristic-v1`) | Needed on every street for equity and for turn/flop solving; accuracy is unmeasured |
| Equity | `estimate_uniform_equity` in `src/training/policy.rs`, used by bots, against random hands | Not shown to the player; not range-aware; README says no equity is claimed |
| Preflop | Position-aware bands in `coaching.rs` (`preflop_band`, `table_position`) and a tier matrix in `src/bot/preflop.rs` | Two separate encodings; neither is a 13x13 chart a player can study |
| Drills | Four topics of fixed multiple-choice questions (`drills.rs`), progress counts, a recommendation rule | Not generated from cards; not built from the player's own mistakes; no scheduling |
| Assessment | Free-text `assessment` string, where "reconsider" marks a doubt | No ordered grade type, no EV basis outside river |
| Progress | `Progress` with concept counts and drill totals | No skill levels, no trend, no placement |

## 4. The player experience

### 4.1 Home

The existing home keeps its routes. One new entry, **Learn**, opens the drill
queue and the skill map. Exact key assignments are fixed in phase 0 against the
current key map in `src/trainer/tui.rs` (`G`, `V`, `R`, `S`, `B`, `W`, `Q`, `?`
are taken). Proposed: `L` for Learn.

### 4.2 At the table, after each decision

Learn pace already pauses after every decision. The pause panel becomes:

```
 ✓ Correct      -0.3 bb     Solver · modeled ranges
 You win 34% against their likely hands. The call needs 29%.
 Ahead of you now: flush 9% · two pair or better 14% · bigger pair 21%
 [?] why    [Enter] continue
```

Line 1 is the grade, the cost in big blinds, and the source. Line 2 is the single
most important reason. Line 3 answers "what beats me". Play pace shows only line 1
as a brief status and saves the rest for review.

### 4.3 Hand-chart drill

```
 Position: Button, nobody has entered the pot
   A♠ 8♠
 [1] Raise   [2] Raise if no one has raised   [3] Fold
```

One keypress answers. The reply shows the correct category, the 13x13 chart with
this hand highlighted, and one sentence of reason. Ten hands per set.

### 4.4 Learn (the mistake queue)

Learn shows "7 spots due". Each spot rebuilds the exact frozen table from the
player's own saved hand and asks "What do you do?" The answer is graded against
the stored result at once, with the same panel as 4.2. A spot answered correctly
moves further out; a miss comes back sooner.

### 4.5 Progress

```
 Poker fundamentals                         overall: ████░░░░░░ 41%
 ------------------------------------------------------------------
 Rules and hand rankings   [██████████]  5/5
 Starting hands            [██████░░░░]  3/5  <- current focus
 Position                  [████░░░░░░]  2/5
 Pot odds and equity       [██░░░░░░░░]  1/5
 ------------------------------------------------------------------
 Last 200 decisions: 4.1 blunders per 100 (was 7.8)
```

## 5. The grading model

This is the core design decision, so it gets an ADR before any code (phase 0).

### 5.1 The five tiers

A grade is the EV given up by the chosen action compared with the best action
for the same hand at the same decision, expressed as a share of the pot. Using
pot share keeps one scale across small and large pots.

| Tier | Icon | Proposed threshold (EV lost, % of pot) |
|---|---|---|
| Best move | ✓✓ | under 0.5%, or the top-EV action |
| Correct move | ✓ | under 2% |
| Inaccuracy | ⓘ | under 6% |
| Wrong move | ! | under 15% |
| Blunder | ▲ | 15% or more |

These thresholds are my starting values, not GTO Wizard's (I do not know theirs).
Phase 3 calibrates them against a fixture set before they ship. Grades use EV,
not strategy frequency: a rarely chosen action with near-equal EV is still
correct. A grade is only issued when the solve converged within limits.

### 5.2 Which source grades which spot

| Spot | Source label | Method | Confidence it is feasible |
|---|---|---|---|
| Preflop | `Chart` | Compare the action with the app's position-aware chart. Tier comes from how far the hand is from the boundary, not from an EV number | High |
| Preflop, facing exactly one standard open raise | `Chart` | Compare the action with the facing-one-raise ("vs open") chart in `src/trainer/vs_open.rs`: re-raise, call or fold by your seat and the opener's. Tier rules as above. Limpers, callers, several raises and large opens stay "Not graded" | Shipped |
| Postflop, heads-up, river | `Solver` | Existing live solver | High (already shipped) |
| Postflop, heads-up, turn | `Solver` | Extend the live solver one street | Moderate. The repo's only timing (14 ms) used five-combination ranges; realistic ranges are untested |
| Postflop, heads-up, flop | `Solver` | Background solve with a larger budget that attaches late, as river review already can; or a precomputed library (phase 6) | Low until benchmarked. Flop trees may exceed the current 128 MB / 5 s limits by a wide margin |
| Postflop, three or more players, facing a bet | `Estimate` | Equity against modeled ranges versus the price of the call | High to compute; the result ignores future betting, so it is labeled an estimate |
| Postflop, three or more players, betting or raising | none | "Not graded", with the equity panel still shown | n/a |

The solver handles two players only. Multiway spots cannot get solver grades,
from this solver or any commercial one.

### 5.3 "Why was it a blunder"

The explanation is assembled from computed facts by a fixed template. No language
model writes numbers. Template parts, in order:

1. What you did and what it cost (`Folded. Cost 6.1 bb.`).
2. The better action and its margin.
3. The one driving reason, chosen by rule: price versus equity, what the
   opponent's range contains, or chart position.
4. The top three hand types that beat you and how often.

Optional cloud coaching may rephrase these facts. The existing response validator
rejects numeric claims; it will be changed to allow only numbers present in the
supplied facts, and reject any other.

## 6. Technical design

### 6.1 New and changed modules

| Module | Change |
|---|---|
| `src/trainer/grade.rs` (new) | `Grade` enum (five tiers plus `NotGraded`), `Source` enum, `GradedDecision { grade, ev_loss_chips, pot_share, source, per_action_ev, reasons }`. Pure functions, no I/O |
| `src/trainer/chart.rs` (new) | The 13x13 chart per position, loaded from one reviewed data file. `coaching::preflop_band` and the bots' preflop tiers are migrated to read it |
| `src/trainer/equity.rs` (new) | Range-aware equity and "what beats me" breakdown. Exact enumeration heads-up on flop, turn and river; seeded Monte Carlo multiway |
| `src/trainer/ranges.rs` | Generalise from river-only to any street. Bump `RANGE_MODEL_VERSION` |
| `src/trainer/live_solver.rs` | Add turn eligibility and tree building behind a benchmark gate; return per-action EVs |
| `src/trainer/review_queue.rs` (new) | Scheduling and persistence of due spots |
| `src/trainer/skills.rs` (new) | Subskill definitions, level rules, placement |
| `src/trainer/drills.rs` | Add generated card-based questions beside the fixed ones |
| `src/trainer/facts.rs` | `Feedback` gains an optional `graded` field with `#[serde(default)]`; the free-text `assessment` stays for old records |
| `src/trainer/storage.rs` | New files `review_queue.json` and `skills.json`; `Progress` unchanged except additive fields |

### 6.2 Equity accuracy

- Heads-up river: enumerate every opponent holding in range (at most 990). Exact.
- Heads-up turn and flop: enumerate remaining board cards too. Flop is about one
  million evaluations; this needs a benchmark but should be well under a second.
- Multiway: Monte Carlo with a fixed seed per decision. At 10,000 samples the
  standard error is at most 0.5 percentage points (sqrt(0.25 / 10,000)), so
  display whole percentages only.
- Opponent ranges never use the hero's hole cards except to remove impossible
  combinations, and never read real opponent cards. This matches the existing
  boundary in `ranges.rs` and gets its own regression test.

### 6.3 The range model is the load-bearing assumption

Every equity figure and every solver grade depends on the opponent ranges, and
today's model is a hand-written heuristic that has never been measured. If the
ranges are wrong, the grades are confidently wrong. Mitigation, built into phase 2:

1. The opponents are the app's own bots, so their true behaviour is knowable.
   Use the existing arena (`src/training/arena.rs`) to simulate each bot profile
   and record how often each holding takes each public action.
2. Compare the heuristic range model with those measured frequencies and report
   the gap as a tested number.
3. If the gap is large, fit the range model to the measured frequencies.

Consequence to accept knowingly: grades then mean "best against these bots", not
"equilibrium play". For a beginner that is acceptable and more honest than an
unmeasured guess. It is stated in the UI assumptions.

### 6.4 Learning mode scheduling

A Leitner box scheduler: five boxes, with gaps of 1, 3, 7, 14 and 30 days and a
floor of "next session". A correct answer moves the spot up one box; a miss sends
it to box 1. A spot leaves the queue after a correct answer in box 5.

Chosen over SM-2 style ease factors because it has no tuning parameters and the
player can understand exactly why a spot came back.

- Entry rule: any decision graded inaccuracy or worse. Blunders enter first.
- Daily cap of 20 due spots so the queue never becomes a wall.
- Each queue item stores the frozen `Observation`, the per-action EVs, the grade
  source and the range model version. Drilling never needs a re-solve.
- If the range model version changes, stored items are marked stale and
  re-graded lazily, not silently reinterpreted.
- Bet sizes offered in a drill are the sizes in the stored solver tree, plus the
  size the player originally chose.

Known weakness: replaying the identical hand rewards memorising the answer. From
box 3 upward, where a sibling spot exists (same concept and structure, different
cards), the sibling is asked instead. Siblings depend on phase 6; until then the
identical spot is used and this limit is stated.

### 6.5 Skill map

Subskills, in teaching order:

1. Rules and hand rankings
2. Starting hands
3. Position
4. Pot odds and equity
5. Outs and draws
6. Value betting and bluffing
7. Bet sizing
8. Reading the board and ranges

Levels run 0 to 5 with the meanings in the tutoring method this is modeled on.
Level rules are strict and computed, never self-reported:

- A level rises only after two or more independent correct checks, at least one
  of them on a later day than the player last saw the answer.
- Levels 1 to 3 come from generated drill questions. Level 4 requires table
  evidence: at least 50 graded decisions in that subskill with an
  inaccuracy-or-worse rate under a set bar. Level 5 requires passing edge-case
  questions for the subskill.
- A failed spaced review lowers the level by one.
- Placement: five questions on first opening Learn, easy to hard, no teaching
  until they are done. It can be skipped; skipping starts everything at 0.
- The map recommends a focus. It never locks content.

### 6.6 Storage and compatibility

- All new fields are additive with `#[serde(default)]`, following the existing
  pattern in `storage.rs`. Old `settings.json`, `progress.json` and history lines
  must keep loading; a test loads committed old-format fixtures.
- New files are written through the existing atomic write-then-rename path with
  owner-only permissions.
- Each stored grade carries a schema version, the range model version and the
  threshold version, so past grades can be told apart from re-grades.

### 6.7 Performance and responsiveness

- All equity and solver work runs off the render thread with cancellation and
  stale-hand rejection, reusing the pattern already used for river review.
- Budgets, to be confirmed by benchmark and then enforced by test: equity panel
  under 200 ms heads-up and under 500 ms multiway; turn solve inside the current
  5 s limit or it is not enabled.
- Input is never blocked. A result that arrives late attaches to the saved
  decision, as river review already does.

## 7. Delivery phases

Each phase ships on its own, leaves the app working, and updates README claims.
Sizes are relative (S, M, L) and low confidence; the repo's own point estimates
should replace them at sprint planning.

| Phase | Delivers | Size | Depends on |
|---|---|---|---|
| 0. Foundations | ADR for the grading model; ADR for the review scheduler; `Grade` and `Source` types; key-map decision; old-format fixture tests | S | none |
| 1. Hand-chart drill | Reviewed chart data file; `chart.rs`; generated drill with chart view; coach and bots migrated to the one chart | M | 0 |
| 2. Equity panel | Any-street ranges; `equity.rs`; "what beats me" breakdown; range model measured against bot behaviour; README equity wording updated | L | 0 |
| 3. Five-tier grading | River and turn solver grades; multiway estimate grades; chart grades preflop; fact-template explanations; threshold calibration | L | 1, 2 |
| 4. Learn mode | Review queue, scheduler, drill-from-saved-spot screen | M | 3 |
| 5. Skill map | Subskills, level rules, placement, progress screen and trend | M | 1, 4 |
| 6. Solution library (stretch) | Offline batch solver binary, compact strategy format, flop grades, sibling spots | L | 3 |

Phase 1 is first because it is the smallest slice with visible value and it
forces the single-chart refactor that phases 3 and 5 need.

Phase 6 is a stretch on purpose. It needs a storage format written from scratch
(the vendored solver's serialization was removed), and its disk and compute cost
are unknown until a benchmark is run. Decide after phase 3's flop benchmark.

## 8. Quality gates

Applied to every phase, in addition to the existing rule of formatting, Clippy
with warnings denied, and the locked all-target test suite.

- **Reference checks for every number.** Equity results are tested against
  independently computed reference values for a fixture set of known matchups.
  Solver grades are tested against a fixture set with hand-checked EVs.
- **Determinism.** Seeded tests: the same decision always yields the same grade.
- **Information boundary.** A test asserts that no grade, equity figure or
  explanation changes when the opponents' real cards or the undealt deck change.
- **Property tests.** Equity is within 0 to 1; probabilities in the "what beats
  me" breakdown never exceed the losing share; grade tier is monotonic in EV loss.
- **Threshold calibration.** Before phase 3 ships, run the grader over a large
  simulated sample and confirm the tier distribution is sane (for example, a
  competent bot should not be graded as blundering most hands).
- **Terminal checks.** New screens fit 80 x 30; PTY tests cover the new flows
  alongside `scripts/test_solver_pty.py`.
- **Honest wording.** README and in-app text are updated in the same change as
  the feature. Anything not implemented stays out of the README.
- **No network.** CI and every feature in phases 1 to 5 run with no API key.

## 9. What each stage lets the app say about a player

| After | The app can state |
|---|---|
| Phase 1 | The player knows which hands to play from which seat, per the app's chart |
| Phase 2 | The player can see how often they are ahead and what beats them |
| Phase 3 | The player's decisions are graded, with a blunder rate per 100 decisions |
| Phase 4 | The player's repeat mistakes are being drilled and retention is measured |
| Phase 5 | The player has reached a stated level in each of eight fundamentals |

The app will not state that a player is an expert, or that play is "GTO".

Success is measured by trend, shown on the progress screen: blunders per 100
decisions, average EV lost per decision, and the share of drilled spots answered
correctly on first re-ask.

## 10. Risks

| Risk | Effect | Response |
|---|---|---|
| Range model is inaccurate | Grades and equity are wrong but look precise | Measure against bot behaviour in phase 2 before any grade ships; show assumptions; version the model |
| Turn or flop solving is too slow or too large | Fewer spots get solver grades | Benchmark gate; fall back to "not graded"; flop deferred to phase 6 |
| Training against bots teaches beating bots | Skills transfer poorly to real players | Stated in the UI; out of scope to fix here |
| Preflop chart is an opinion, not a solve | Chart grades are disputed | Label `Chart`; publish the chart's provenance; accept listed alternatives near boundaries |
| Too much on screen | Feature becomes noise, breaks principle 3 | One-line default; a design review of each screen at 80 x 30 before merge |
| Identical-spot drilling becomes memorising | Queue shows false mastery | Sibling spots in phase 6; level 4 requires fresh table evidence, not drills |

## 11. Decisions needed from the owner

| # | Decision | Recommendation |
|---|---|---|
| 1 | Chart content. The supplied chart ignores position and omits offsuit hands | Ship a position-aware chart as the main drill. Offer the supplied chart as an optional warm-up level, labeled as a simplification |
| 2 | Where the position-aware chart comes from. The vendored solver cannot solve preflop | Author one chart in-repo, reviewed, labeled "OpenFelt baseline, not solver output" |
| 3 | Grade thresholds in 5.1 | Accept as starting values; calibrate in phase 3 |
| 4 | Grades against bot-fitted ranges (6.3) | Accept, with the limitation shown in the UI |
| 5 | Is the equity panel on by default | On in Learn pace, off in Play pace |
| 6 | Whether to pursue phase 6 | Decide after the phase 3 flop benchmark |
