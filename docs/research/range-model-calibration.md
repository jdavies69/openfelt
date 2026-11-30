# Range model calibration against the trainer's bots

Measured 2026-11-30 at commit `e1ab867` plus the harness added with this
document. This is the measurement step of learning plan section 6.3. It does
not change the model; fitting is a recommended follow-up. The fit has since been applied; see "Fitted model (v3)" at the end.

Model measured: `public-action-heuristic-combos-v1` (`COMBO_MODEL_VERSION` in
`src/trainer/ranges.rs`), the weights behind `opponent_combos` and, through
the same weighting function, the river solver's `ranges()`.

## Reproduce

```sh
cargo run --release --bin range_calibration -- --hands 20000 --seed 1
cargo run --release --bin range_calibration -- --hands 20000 --seed 1 --format json
# other opponent settings
cargo run --release --bin range_calibration -- --hands 20000 --seed 1 --profile recreational
cargo run --release --bin range_calibration -- --hands 20000 --seed 1 --style loose
cargo run --release --bin range_calibration -- --hands 20000 --seed 1 --difficulty beginner
```

The run is deterministic for a given seed and settings; the report contains no
timings (they go to stderr). On four shared cores one 20,000-hand run took
128 to 227 seconds after the release build.

## Setup

- Engine and bots: the real `MultiwayHand` engine and the real trainer opponent
  `trainer::policy::Opponent`, each bot deciding from the same `Observation`
  that `trainer::Session::observation` builds. Six seats, blinds 1/2, every
  seat 100bb at the start of every hand, button rotating one seat per hand,
  every seat (including seat 0, the hero seat at the real table) played by the
  same bot settings. Hand `i` uses deck seed `mix(seed, i)`; each bot gets its
  own derived seed.
- Why not `Session` directly: `Session::new` seeds its bots with
  `rand::random()`, so a session is not reproducible even when built with
  `new_seeded_for_evaluation`. The harness repeats the few lines of glue
  (`new_seeded_with_forced_posts`, `Opponent::new`, projection to
  `Observation`, `apply_command`) instead.
- Samples: at every bot decision, for every other seat still live or all-in,
  the harness asks `opponent_combos` what the deciding seat should believe.
  This is how the trainer uses the model: the hero decides, and every live
  opponent is modeled. One sample is one (decision, modeled seat) pair.
- Public input only: the model input is built by `public_model_input` from the
  spectator projection (which carries no hole cards and is rejected if it
  does), the public action history, and the deciding seat's own two cards,
  which the model uses for card removal only, as it does for the hero. The
  modeled seat's real cards are read only afterwards, to score the prediction.
  A test swaps the modeled seat's hidden cards for unused cards and checks the
  model input and prediction are unchanged.

## Metrics

1. **Bits over uniform.** For each sample, `log2(p * n)`, where `p` is the
   model's normalized probability of the true holding and `n` the number of
   combinations it weighs (board and observer cards removed). Zero means no
   better than a uniform guess over the same combinations; negative means
   worse. The mean is the model's average log-likelihood gain, the most direct
   single test of a probability model. For scale, a uniform guess over about
   1,000 combinations carries about 10 bits of uncertainty.
2. **Bucket calibration.** Holdings are grouped into classes: ten preflop
   classes (pairs TT+, AK/AQ, pairs 22-99, other two broadway, suited ace,
   suited gap at most 2, offsuit ace, other suited, offsuit with one T+,
   offsuit trash) and eight postflop made-hand classes on the visible board
   (air, draw without pair, weak pair, top pair or overpair, two pair, trips or
   set, straight or flush, full house or better; draws do not count on the
   river; "two pair" includes one pair on a paired board). Predicted is the
   mean model mass on a class; observed is how often the true holding was in
   it; uniform is the mean share of combinations in it. Bucket TV is the total
   variation distance between mean predicted and observed class frequencies.
3. **Slices.** By street; by the modeled seat's last action on a completed
   street (the only actions the model reads); and by its action already taken
   on the current street (which the model ignores).
4. **Held-out reference.** Fit on even-numbered hands, score on odd-numbered
   hands, keyed by a line context (street, the model's in-position flag, the
   seat's completed-street actions as F/X/C/B):
   - fitted bucket table: class frequency per line, uniform inside a class;
   - heuristic x bucket multipliers: the heuristic's mass on each class scaled
     by a fitted per-line, per-class multiplier and renormalized, shape inside
     a class unchanged (shrunk to street-level multipliers with 20
     pseudo-samples);
   - the same multipliers keyed by a line that also includes the seat's
     current-street actions.

   These are not proposed models. They bound what a cheap fit could gain and
   attribute that gain.

Uncertainty is one standard error with each hand as a cluster, since samples in
a hand are correlated.

## Measured results

### Headline, trainer default opponents (seed 1, 20,000 hands)

Fundamentals profile, balanced style, practiced difficulty: 231,327 bot
decisions, 566,023 scored predictions.

| Street | Samples | Bits over uniform | Share of samples above uniform | Bucket TV, model | Bucket TV, uniform |
|---|---:|---:|---:|---:|---:|
| preflop | 382,821 | +0.031 ± 0.001 | 54.2% | 0.077 | 0.124 |
| flop | 62,743 | +0.220 ± 0.002 | 74.8% | 0.077 | 0.098 |
| turn | 61,011 | +0.250 ± 0.003 | 75.3% | 0.084 | 0.108 |
| river | 59,448 | +0.291 ± 0.003 | 75.5% | 0.092 | 0.107 |

Seed 2 (same settings) gave +0.031, +0.220, +0.251 and +0.290 bits, inside
one standard error of seed 1 on every street.

### Held-out reference, trainer default (seed 1, scored on odd hands)

| Street | Heuristic | Fitted bucket table | Heuristic x multipliers, completed-street line | Same, line incl. current street |
|---|---:|---:|---:|---:|
| preflop | +0.032 ± 0.001 | +0.064 ± 0.002 | +0.060 ± 0.002 | +0.289 ± 0.004 |
| flop | +0.219 ± 0.003 | -0.028 ± 0.006 | +0.262 ± 0.005 | +0.368 ± 0.007 |
| turn | +0.249 ± 0.004 | -0.039 ± 0.009 | +0.325 ± 0.006 | +0.458 ± 0.007 |
| river | +0.294 ± 0.005 | -0.061 ± 0.009 | +0.372 ± 0.007 | +0.509 ± 0.007 |

### By the seat's current-street action (ignored by the model), default

| Street | Seat's action this street | Samples | Bits over uniform |
|---|---|---:|---:|
| preflop | none yet | 300,000 | -0.025 ± 0.001 |
| preflop | call | 66,203 | +0.223 ± 0.002 |
| preflop | bet/raise | 16,618 | +0.290 ± 0.005 |
| flop | none yet | 29,217 | +0.262 ± 0.002 |
| flop | check | 27,211 | +0.153 ± 0.003 |
| flop | bet/raise | 4,867 | +0.339 ± 0.009 |
| river | bet/raise | 13,617 | +0.355 ± 0.007 |

### By the seat's last completed-street action, default

| Street | Last completed-street action | Samples | Bits over uniform |
|---|---|---:|---:|
| flop | check (big blind checked preflop) | 18,612 | -0.035 ± 0.003 |
| flop | call | 41,150 | +0.309 ± 0.003 |
| flop | bet/raise | 2,981 | +0.584 ± 0.015 |
| turn | check | 53,105 | +0.206 ± 0.002 |
| turn | call | 4,809 | +0.338 ± 0.016 |
| turn | bet/raise | 3,097 | +0.858 ± 0.017 |
| river | check | 44,855 | +0.227 ± 0.003 |
| river | call | 8,745 | +0.309 ± 0.013 |
| river | bet/raise | 5,848 | +0.755 ± 0.014 |

### Largest class gaps, default (cells with at least 400 samples)

| Street | Last completed-street action | Class | Samples | Predicted | Observed |
|---|---|---|---:|---:|---:|
| turn | bet/raise | air | 3,097 | 0.334 | 0.054 |
| turn | bet/raise | two pair | 3,097 | 0.248 | 0.525 |
| river | bet/raise | air | 5,848 | 0.248 | 0.030 |
| river | bet/raise | two pair | 5,848 | 0.333 | 0.529 |
| flop | bet/raise | air | 2,981 | 0.529 | 0.391 |
| turn | call | air | 4,809 | 0.360 | 0.245 |
| flop | call | air | 41,150 | 0.545 | 0.435 |
| flop | bet/raise | top pair or overpair | 2,981 | 0.115 | 0.221 |
| river | call | two pair | 8,745 | 0.325 | 0.417 |
| turn | bet/raise | trips or set | 3,097 | 0.114 | 0.198 |
| turn | bet/raise | weak pair | 3,097 | 0.099 | 0.026 |
| river | call | air | 8,745 | 0.267 | 0.204 |

Other default cells: after a river-completed call, full house or better is
predicted 0.127 and observed 0.072. Preflop overall, the model puts 0.279 on
"offsuit, one T+" (observed 0.244) and 0.120 on "other two broadway"
(observed 0.153).

### Opponent settings (seed 1, 20,000 hands each), bits over uniform

Each row changes one setting from the default.

| Opponents | Predictions | Preflop | Flop | Turn | River | River, multipliers incl. current street (held out) |
|---|---:|---:|---:|---:|---:|---:|
| default (fundamentals, balanced, practiced) | 566,023 | +0.031 | +0.220 | +0.250 | +0.291 | +0.509 |
| profile recreational | 573,588 | +0.032 | +0.223 | +0.257 | +0.304 | +0.529 |
| profile competent | 564,461 | +0.031 | +0.219 | +0.247 | +0.286 | +0.505 |
| style tight | 558,069 | +0.031 | +0.222 | +0.251 | +0.290 | +0.535 |
| style loose | 666,944 | +0.035 | +0.197 | +0.227 | +0.267 | +0.468 |
| difficulty beginner | 825,950 | +0.017 | +0.096 | +0.123 | +0.160 | +0.380 |

Standard errors are 0.001 preflop and 0.002 to 0.004 postflop in every row.
The largest-gap cells are the same for every setting: after a completed-street
bet or raise the model predicts 0.33 air on the turn and 0.25 on the river,
against observed 0.03 to 0.10.

Full output of the default run is in the appendix.

## Interpretation

This section is my reading of the numbers above, not a measurement.

1. **The model is better than uniform on every street, but only a little.**
   About 0.2 to 0.3 bits postflop and 0.03 bits preflop, against roughly 10
   bits of uncertainty in a uniform guess. At class level it is only modestly
   closer to the truth than uniform (TV 0.077 to 0.092 against 0.098 to 0.124).
   Equity and solver grades built on it are therefore close to "equity against
   a slightly tilted random hand".
2. **Bets and raises are far stronger signals than the model allows.** The
   trainer bots bet or raise postflop almost only with two pair or better
   (plus about 3% bluffs times aggression). After such an action the truth is
   about 85 to 95% two pair or better; the model keeps 25 to 33% on air. The
   cause is visible in `action_likelihood`: hand strength is `rank / 8` plus a
   small kicker term, so the bet likelihood is linear in that scale and two
   pair (strength about 0.3) is only two to three times as likely to bet as air. The
   bots act on a threshold, so the true ratio is more than tenfold.
3. **Calls are also capped, which the model ignores.** Calling is modeled as
   increasing in strength, but the bots raise their strongest hands, so after
   a river call full house or better is overpredicted (0.127 against 0.072)
   while two pair is underpredicted. After a flop call, air is overpredicted
   (0.545 against 0.435) because the bots continue mainly with a pair or draw.
4. **The preflop position prior costs accuracy before anyone acts.** At deal
   every holding is equally likely. For seats that have not yet acted on the
   current street (300,000 of 382,821 preflop samples) the model is worse than
   uniform (-0.025 bits; class TV 0.061 against 0.005 for uniform). The same
   happens when the big blind checks its option (-0.035 bits on the flop): the
   check carries little information but the prior still leans to strong hands.
5. **Ignoring current-street actions is the single largest loss.** The
   held-out multipliers that see the current street gain +0.23 bits preflop
   and +0.10 to +0.14 bits postflop over the same multipliers without it. This
   is exactly the narrowing the parallel `ranges.rs` change adds; this harness
   can measure it once that lands (the report prints `COMBO_MODEL_VERSION`).
6. **Class tables alone are worse than the heuristic postflop.** A fitted
   postflop class table with uniform weights inside each class scores below
   zero, because the postflop classes ignore preflop information that the
   heuristic carries. The useful fit keeps the heuristic's within-class shape
   and corrects class totals: +0.04 (flop) to +0.08 (turn, river) bits held
   out with completed-street lines only.
7. **The beginner difficulty is the hardest case.** With a 25% mistake rate
   the bots call more loosely and every street drops to roughly half the
   default gain. A fitted model must be fitted per difficulty (and per style,
   which moves the numbers less).

## Recommendation for fitting (follow-up, not applied)

1. Land current-street narrowing first (in progress elsewhere), then rerun this
   harness with the new `COMBO_MODEL_VERSION`. Expected gain, from the held-out
   line-including-current-street multipliers: about +0.23 bits preflop and
   +0.10 to +0.14 bits postflop for the default opponents. A heuristic version
   will likely recover only part of it.
2. Replace the linear `strength` likelihood with a fitted table
   `P(action class | hand class, street, facing a bet or not, opponent
   settings)`, estimated from this simulator. Hand classes can be the ones used
   here, so the fit keeps the model explainable ("bots who bet the turn hold
   two pair or better 89% of the time"). The held-out multiplier experiment is a
   lower bound on the gain: +0.03 preflop, +0.04 flop, +0.08 turn, +0.08 river
   bits over the current heuristic with completed-street information alone.
3. Remove or flatten the preflop position prior for seats that have not
   voluntarily acted; let preflop actions carry the information.
4. Fit per trainer opponent setting (at least per difficulty), and record the
   setting in the model version so stored grades stay traceable.
5. Keep this harness as the regression gate: a fitted model should beat the
   current heuristic's bits over uniform on every street for each setting on a
   held-out seed, with the numbers in this document as the baseline.
6. Add an equity-level check next: the hero's equity against the model range
   versus against the true holding. Bits measure the range, not the grade
   error directly.

## Caveats

- Every seat, including the hero seat, is a bot. A human hero changes which
  lines the bots face (for example how often they face a raise), so the mix of
  samples at a real table differs; the per-slice numbers transfer better than
  the overall means.
- Stacks reset to 100bb every hand; the trainer carries stacks between hands.
  Bot RNGs are seeded per hand; the trainer seeds each bot once per session.
  Neither changes the bots' decision rules.
- Samples are taken at every decision by every seat, so preflop dominates the
  counts and hands with many decisions weigh more. Clustered standard errors
  account for the correlation, not for that weighting.
- The classes are coarse and chosen by me; "two pair" includes one pair on a
  paired board. Different classes would move the calibration tables, not the
  bits-over-uniform numbers, which are computed per combination.
- The held-out references are fitted to these bots and these classes; they
  measure what the bots do, not equilibrium play (as learning plan 6.3
  accepts).

## Appendix: full default report

Output of `cargo run --release --bin range_calibration -- --hands 20000 --seed 1`:

Model `public-action-heuristic-combos-v1`; 20000 hands, seed 1, 6 seats, 100bb; opponents Fundamentals/Balanced/Practiced (aggression 0.55, bluff 0.03, mistake 0.05).

231327 bot decisions, 566023 scored predictions. Uncertainty is one hand-clustered standard error.

| Street | Samples | Mean combos | Bits over uniform | Share above uniform | Bucket TV (model) | Bucket TV (uniform) |
|---|---:|---:|---:|---:|---:|---:|
| preflop | 382821 | 1225 | +0.031 ± 0.001 | 54.2% | 0.077 | 0.124 |
| flop | 62743 | 1081 | +0.220 ± 0.002 | 74.8% | 0.077 | 0.098 |
| turn | 61011 | 1035 | +0.250 ± 0.003 | 75.3% | 0.084 | 0.108 |
| river | 59448 | 990 | +0.291 ± 0.003 | 75.5% | 0.092 | 0.107 |

By the seat's last completed-street action:

| Street | Slice | Samples | Bits over uniform | Bucket TV (model) | Bucket TV (uniform) |
|---|---|---:|---:|---:|---:|
| preflop | none | 382821 | +0.031 ± 0.001 | 0.077 | 0.124 |
| flop | check | 18612 | -0.035 ± 0.003 | 0.019 | 0.014 |
| flop | call | 41150 | +0.309 ± 0.003 | 0.111 | 0.135 |
| flop | bet/raise | 2981 | +0.584 ± 0.015 | 0.193 | 0.230 |
| turn | check | 53105 | +0.206 ± 0.002 | 0.068 | 0.082 |
| turn | call | 4809 | +0.338 ± 0.016 | 0.143 | 0.203 |
| turn | bet/raise | 3097 | +0.858 ± 0.017 | 0.437 | 0.535 |
| river | check | 44855 | +0.227 ± 0.003 | 0.067 | 0.071 |
| river | call | 8745 | +0.309 ± 0.013 | 0.125 | 0.143 |
| river | bet/raise | 5848 | +0.755 ± 0.014 | 0.293 | 0.402 |

By the seat's action already taken on the current street (ignored by the model):

| Street | Slice | Samples | Bits over uniform | Bucket TV (model) | Bucket TV (uniform) |
|---|---|---:|---:|---:|---:|
| preflop | none | 300000 | -0.025 ± 0.001 | 0.061 | 0.005 |
| preflop | call | 66203 | +0.223 ± 0.002 | 0.543 | 0.595 |
| preflop | bet/raise | 16618 | +0.290 ± 0.005 | 0.560 | 0.579 |
| flop | none | 29217 | +0.262 ± 0.002 | 0.071 | 0.091 |
| flop | check | 27211 | +0.153 ± 0.003 | 0.032 | 0.044 |
| flop | call | 1448 | +0.224 ± 0.012 | 0.194 | 0.220 |
| flop | bet/raise | 4867 | +0.339 ± 0.009 | 0.626 | 0.643 |
| turn | none | 26838 | +0.286 ± 0.003 | 0.062 | 0.084 |
| turn | check | 23304 | +0.169 ± 0.003 | 0.069 | 0.062 |
| turn | call | 2302 | +0.242 ± 0.012 | 0.142 | 0.153 |
| turn | bet/raise | 8567 | +0.359 ± 0.008 | 0.529 | 0.557 |
| river | none | 24020 | +0.328 ± 0.004 | 0.059 | 0.074 |
| river | check | 18433 | +0.202 ± 0.005 | 0.113 | 0.102 |
| river | call | 3378 | +0.246 ± 0.010 | 0.103 | 0.106 |
| river | bet/raise | 13617 | +0.355 ± 0.007 | 0.393 | 0.418 |

Held-out reference (fit on even hands, scored on odd hands), bits over uniform:

| Street | Samples | Heuristic | Fitted bucket table | Heuristic x bucket multipliers (completed-street line) | Heuristic x bucket multipliers (line incl. current street) |
|---|---:|---:|---:|---:|---:|
| preflop | 191677 | +0.032 ± 0.001 | +0.064 ± 0.002 | +0.060 ± 0.002 | +0.289 ± 0.004 |
| flop | 31472 | +0.219 ± 0.003 | -0.028 ± 0.006 | +0.262 ± 0.005 | +0.368 ± 0.007 |
| turn | 30627 | +0.249 ± 0.004 | -0.039 ± 0.009 | +0.325 ± 0.006 | +0.458 ± 0.007 |
| river | 29778 | +0.294 ± 0.005 | -0.061 ± 0.009 | +0.372 ± 0.007 | +0.509 ± 0.007 |

Largest bucket gaps (street x last completed-street action, at least 400 samples):

| Street | Slice | Bucket | Samples | Predicted | Observed |
|---|---|---|---:|---:|---:|
| turn | bet/raise | air (no pair, no draw) | 3097 | 0.334 | 0.054 |
| turn | bet/raise | two pair | 3097 | 0.248 | 0.525 |
| river | bet/raise | air (no pair, no draw) | 5848 | 0.248 | 0.030 |
| river | bet/raise | two pair | 5848 | 0.333 | 0.529 |
| flop | bet/raise | air (no pair, no draw) | 2981 | 0.529 | 0.391 |
| turn | call | air (no pair, no draw) | 4809 | 0.360 | 0.245 |
| flop | call | air (no pair, no draw) | 41150 | 0.545 | 0.435 |
| flop | bet/raise | top pair or overpair | 2981 | 0.115 | 0.221 |
| river | call | two pair | 8745 | 0.325 | 0.417 |
| turn | bet/raise | trips or set | 3097 | 0.114 | 0.198 |
| turn | bet/raise | weak pair | 3097 | 0.099 | 0.026 |
| river | call | air (no pair, no draw) | 8745 | 0.267 | 0.204 |

Calibration, preflop (all), 382821 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| pair TT+ | 0.033 | 0.040 | 0.023 |
| AK, AQ | 0.033 | 0.041 | 0.024 |
| pair 22-99 | 0.042 | 0.056 | 0.036 |
| other two broadway | 0.120 | 0.153 | 0.096 |
| suited ace | 0.028 | 0.038 | 0.024 |
| suited gap<=2 | 0.050 | 0.044 | 0.048 |
| offsuit ace | 0.075 | 0.060 | 0.072 |
| other suited | 0.136 | 0.113 | 0.133 |
| offsuit, one T+ | 0.279 | 0.244 | 0.290 |
| offsuit trash | 0.205 | 0.211 | 0.253 |

Calibration, flop (all), 62743 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.547 | 0.471 | 0.567 |
| draw, no pair | 0.064 | 0.062 | 0.064 |
| weak pair | 0.190 | 0.197 | 0.194 |
| top pair or overpair | 0.106 | 0.129 | 0.090 |
| two pair | 0.057 | 0.085 | 0.052 |
| trips or set | 0.028 | 0.043 | 0.025 |
| straight or flush | 0.006 | 0.008 | 0.006 |
| full house+ | 0.003 | 0.005 | 0.002 |

Calibration, turn (all), 61011 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.387 | 0.316 | 0.403 |
| draw, no pair | 0.107 | 0.096 | 0.109 |
| weak pair | 0.200 | 0.198 | 0.206 |
| top pair or overpair | 0.077 | 0.101 | 0.065 |
| two pair | 0.139 | 0.179 | 0.133 |
| trips or set | 0.047 | 0.059 | 0.044 |
| straight or flush | 0.027 | 0.035 | 0.028 |
| full house+ | 0.016 | 0.015 | 0.012 |

Calibration, river (all), 59448 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.353 | 0.281 | 0.374 |
| draw, no pair | 0.000 | 0.000 | 0.000 |
| weak pair | 0.163 | 0.155 | 0.169 |
| top pair or overpair | 0.048 | 0.068 | 0.040 |
| two pair | 0.253 | 0.309 | 0.252 |
| trips or set | 0.056 | 0.064 | 0.055 |
| straight or flush | 0.078 | 0.085 | 0.076 |
| full house+ | 0.049 | 0.038 | 0.034 |

Calibration, flop (last completed-street action: check), 18612 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.554 | 0.564 | 0.566 |
| draw, no pair | 0.065 | 0.065 | 0.064 |
| weak pair | 0.192 | 0.191 | 0.197 |
| top pair or overpair | 0.102 | 0.084 | 0.090 |
| two pair | 0.053 | 0.062 | 0.051 |
| trips or set | 0.025 | 0.026 | 0.024 |
| straight or flush | 0.006 | 0.006 | 0.006 |
| full house+ | 0.002 | 0.003 | 0.002 |

Calibration, flop (last completed-street action: call), 41150 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.545 | 0.435 | 0.568 |
| draw, no pair | 0.063 | 0.062 | 0.064 |
| weak pair | 0.190 | 0.202 | 0.192 |
| top pair or overpair | 0.107 | 0.142 | 0.090 |
| two pair | 0.058 | 0.095 | 0.053 |
| trips or set | 0.028 | 0.049 | 0.026 |
| straight or flush | 0.006 | 0.009 | 0.006 |
| full house+ | 0.003 | 0.006 | 0.002 |

Calibration, flop (last completed-street action: bet/raise), 2981 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.529 | 0.391 | 0.563 |
| draw, no pair | 0.063 | 0.053 | 0.065 |
| weak pair | 0.196 | 0.151 | 0.197 |
| top pair or overpair | 0.115 | 0.221 | 0.090 |
| two pair | 0.059 | 0.107 | 0.051 |
| trips or set | 0.030 | 0.061 | 0.026 |
| straight or flush | 0.006 | 0.008 | 0.006 |
| full house+ | 0.003 | 0.009 | 0.002 |

Calibration, turn (last completed-street action: check), 53105 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.393 | 0.338 | 0.399 |
| draw, no pair | 0.110 | 0.102 | 0.110 |
| weak pair | 0.217 | 0.214 | 0.224 |
| top pair or overpair | 0.083 | 0.111 | 0.070 |
| two pair | 0.124 | 0.148 | 0.122 |
| trips or set | 0.037 | 0.046 | 0.036 |
| straight or flush | 0.028 | 0.034 | 0.029 |
| full house+ | 0.009 | 0.008 | 0.009 |

Calibration, turn (last completed-street action: call), 4809 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.360 | 0.245 | 0.430 |
| draw, no pair | 0.084 | 0.079 | 0.097 |
| weak pair | 0.086 | 0.141 | 0.085 |
| top pair or overpair | 0.035 | 0.049 | 0.027 |
| two pair | 0.240 | 0.300 | 0.209 |
| trips or set | 0.114 | 0.109 | 0.103 |
| straight or flush | 0.022 | 0.037 | 0.018 |
| full house+ | 0.057 | 0.041 | 0.031 |

Calibration, turn (last completed-street action: bet/raise), 3097 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.334 | 0.054 | 0.426 |
| draw, no pair | 0.079 | 0.021 | 0.099 |
| weak pair | 0.099 | 0.026 | 0.095 |
| top pair or overpair | 0.042 | 0.016 | 0.030 |
| two pair | 0.248 | 0.525 | 0.207 |
| trips or set | 0.114 | 0.198 | 0.094 |
| straight or flush | 0.025 | 0.054 | 0.019 |
| full house+ | 0.059 | 0.108 | 0.029 |

Calibration, river (last completed-street action: check), 44855 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.383 | 0.328 | 0.381 |
| draw, no pair | 0.000 | 0.000 | 0.000 |
| weak pair | 0.193 | 0.187 | 0.198 |
| top pair or overpair | 0.056 | 0.082 | 0.047 |
| two pair | 0.228 | 0.260 | 0.229 |
| trips or set | 0.045 | 0.049 | 0.044 |
| straight or flush | 0.072 | 0.077 | 0.076 |
| full house+ | 0.024 | 0.018 | 0.024 |

Calibration, river (last completed-street action: call), 8745 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.267 | 0.204 | 0.347 |
| draw, no pair | 0.000 | 0.000 | 0.000 |
| weak pair | 0.072 | 0.080 | 0.077 |
| top pair or overpair | 0.023 | 0.035 | 0.018 |
| two pair | 0.325 | 0.417 | 0.323 |
| trips or set | 0.091 | 0.103 | 0.091 |
| straight or flush | 0.094 | 0.088 | 0.075 |
| full house+ | 0.127 | 0.072 | 0.068 |

Calibration, river (last completed-street action: bet/raise), 5848 samples:

| Bucket | Predicted | Observed | Uniform |
|---|---:|---:|---:|
| air (no pair, no draw) | 0.248 | 0.030 | 0.355 |
| draw, no pair | 0.000 | 0.000 | 0.000 |
| weak pair | 0.076 | 0.018 | 0.084 |
| top pair or overpair | 0.025 | 0.008 | 0.020 |
| two pair | 0.333 | 0.529 | 0.323 |
| trips or set | 0.092 | 0.128 | 0.083 |
| straight or flush | 0.101 | 0.143 | 0.075 |
| full house+ | 0.124 | 0.143 | 0.062 |

## Rerun after current-street narrowing (model v2), 2026-11-30

Command: `cargo run --release --bin range_calibration -- --hands 5000 --seed 1`
(5,000 hands, 141,982 predictions). Note: the harness's "ignored by the model"
column labels predate v2; v2 now uses current-street actions.

| Street | v1 bits over uniform (20,000 hands) | v2 bits over uniform (5,000 hands) |
|---|---:|---:|
| Preflop | +0.031 ± 0.001 | +0.053 ± 0.002 |
| Flop | +0.220 ± 0.002 | +0.266 ± 0.006 |
| Turn | +0.250 ± 0.003 | +0.310 ± 0.007 |
| River | +0.291 ± 0.003 | +0.338 ± 0.009 |

The largest miscalibration remains: after a bet or raise on the turn the model
puts 0.297 on air versus 0.062 observed, and 0.260 on two pair or better versus
0.521 observed (river: 0.196 vs 0.028 air, 0.310 vs 0.530 two pair).

Consequence for grading (interpretation): facing a bet, modeled equity is too
high, so Estimate grades are lenient on calls and can wrongly penalize correct
folds. Fold grades from the Estimate source should not be trusted until the
action likelihood is fitted (recommendation 2 above).

## Fitted model (v3), 2026-11-30

Model `public-action-fitted-combos-v3` (`COMBO_MODEL_VERSION`) and
`public-action-fitted-v3` (`RANGE_MODEL_VERSION`). This applies
recommendations 2 and 3 above. One weighting function in
`src/trainer/ranges.rs` still feeds both `opponent_combos` (equity and
Estimate grades) and the river solver's `ranges()`.

### Method

- **Prior.** Every holding starts equally likely, as dealt. The position
  prior is gone; position enters only through the preflop actions it changes.
  A seat that has not acted is uniform over the unseen cards.
- **Likelihood.** Each public action of the seat multiplies the weight by
  P(action class | hand class, betting situation), read from a fitted table
  (`src/trainer/range_table.rs`, data in `src/trainer/range_table_data.txt`).
  - Action classes: fold; check or call (including an all-in that only calls);
    bet or raise (including an all-in that raises).
  - Hand classes are computed from the candidate combination and the board
    visible on that action's street only. Preflop (10): TT+, AK/AQ, 22-99,
    other two broadway, suited ace, suited connector (gap at most 1, seven
    high or better), offsuit ace, J8+ style high cards, other suited, other.
    Postflop (9): air, draw (the bots' own test: four to a flush or four
    consecutive ranks among all cards, river included), board pair only, weak
    pair, top pair or overpair, two pair (including a pair on a paired board),
    trips or set, straight or flush, full house or better. The classes follow
    the features the bots' rules read, so a class carries what a bot reacts to.
  - Situations are rebuilt from public data (blinds, then each action's
    `wager_after`). Postflop: unopened, facing a call of at most 4 big blinds,
    facing more. Preflop: big blind option, limped pot, raised pot with a call
    of at most 4 big blinds, raised pot costing more; each split by late
    position (cutoff, button, small blind) or not. 4 big blinds is the default
    bots' price limit.
- **Smoothing.** Per situation, action frequencies get one pseudo-count per
  action; per hand class, 8 pseudo-observations follow the situation's
  frequencies. Every likelihood is strictly positive and an unseen cell
  carries no information. Weights are normalized to the heaviest combination
  with a floor of 0.0001, so no holding is ever ruled out.
- **Opponent settings.** The table is fitted to the trainer's default
  opponents (fundamentals, balanced, practiced). `Decision` and the grader do
  not carry the opponent settings, so the model cannot switch tables per
  setting without a grader change (see remaining gaps).

### Data

```sh
cargo run --release --locked --bin range_calibration -- --fit --hands 200000 --seed 1001 > src/trainer/range_table_data.txt
```

200,000 hands (2,319,670 bot decisions), about 15 seconds after the release
build. The output is deterministic (rerun and diffed); the file holds 151
count rows plus a provenance header, and a test round-trips it.

### Held-out results

Fit on seed 1001, scored on a different seed (2) with the harness:
`cargo run --release --locked --bin range_calibration -- --hands 5000 --seed 2`
(142,000 predictions each). v2 is the model at `1162127`.

| Street | v2 bits over uniform | v3 bits over uniform | v2 bucket TV | v3 bucket TV | uniform bucket TV |
|---|---:|---:|---:|---:|---:|
| preflop | +0.052 ± 0.002 | +0.297 ± 0.006 | 0.076 | 0.004 | 0.123 |
| flop | +0.256 ± 0.006 | +1.083 ± 0.020 | 0.075 | 0.004 | 0.100 |
| turn | +0.304 ± 0.007 | +1.235 ± 0.022 | 0.080 | 0.013 | 0.104 |
| river | +0.340 ± 0.008 | +1.383 ± 0.024 | 0.074 | 0.014 | 0.097 |

Preflop, seats that have not acted are now exactly uniform (+0.000 against
-0.025 for v2), which is why only 16.7% of preflop samples sit above uniform:
the rest equal it.

Bet and raise slices, bits over uniform:

| Slice | Street | v2 | v3 |
|---|---|---:|---:|
| last completed-street action bet/raise | flop | +0.603 ± 0.032 | +2.114 ± 0.120 |
| last completed-street action bet/raise | turn | +0.947 ± 0.049 | +2.582 ± 0.121 |
| last completed-street action bet/raise | river | +0.885 ± 0.038 | +2.447 ± 0.081 |
| current-street action bet/raise | preflop | +0.514 ± 0.023 | +1.861 ± 0.080 |
| current-street action bet/raise | flop | +0.774 ± 0.033 | +2.390 ± 0.102 |
| current-street action bet/raise | turn | +0.805 ± 0.032 | +2.335 ± 0.072 |
| current-street action bet/raise | river | +0.592 ± 0.024 | +1.938 ± 0.053 |

The current-street bet/raise slice is the grading case: the opponent has just
bet or raised and the hero must respond.

Bucket gaps, predicted / observed. The harness now also prints the largest
gaps by current-street action.

| Street | Slice | Bucket | v2 | v3 |
|---|---|---|---:|---:|
| turn | last completed bet/raise | air | 0.291 / 0.082 | 0.057 / 0.082 |
| turn | last completed bet/raise | two pair | 0.246 / 0.503 | 0.510 / 0.503 |
| river | last completed bet/raise | air | 0.210 / 0.039 | 0.036 / 0.039 |
| river | last completed bet/raise | two pair | 0.314 / 0.516 | 0.536 / 0.516 |
| turn | current bet/raise | air | 0.277 / 0.034 | 0.043 / 0.034 |
| turn | current bet/raise | two pair | 0.260 / 0.561 | 0.578 / 0.561 |
| river | current bet/raise | air | 0.200 / 0.026 | 0.022 / 0.026 |
| river | current bet/raise | two pair | 0.307 / 0.545 | 0.574 / 0.545 |
| flop | current bet/raise | air | 0.460 / 0.118 | 0.100 / 0.118 |
| flop | current bet/raise | two pair | 0.152 / 0.488 | 0.486 / 0.488 |
| river | last completed call | full house+ | 0.153 / 0.055 | 0.064 / 0.055 |

In v3 the largest gap in either top-12 list of the default run is 0.035
(river, current-street call, two pair: 0.366 against 0.331). The harness's
own even/odd held-out multipliers no longer improve on v3 (river +1.364
plain, +1.356 with multipliers), so a per-line class correction has nothing
left to add at these sample sizes.

### Other opponent settings (beginner difficulty, seed 2, 5,000 hands)

| Street | v2 | v3 (fitted to practiced) |
|---|---:|---:|
| preflop | +0.031 ± 0.002 | +0.037 ± 0.008 |
| flop | +0.127 ± 0.005 | +0.104 ± 0.020 |
| turn | +0.174 ± 0.006 | +0.245 ± 0.021 |
| river | +0.201 ± 0.007 | +0.366 ± 0.024 |

Beginner bots add a 20% chance of calling anything. The practiced table
treats those calls as rare, so v3 underweights weak holdings after a beginner
calls (preflop call: other two broadway predicted 0.427 against 0.251
observed; flop call: air 0.361 against 0.473). Bets stay well modeled. For
beginners the flop is no better than v2; turn and river are.

### Grade calibration before and after

`cargo test --release --locked --lib trainer::grader::tests::calibration -- --ignored --nocapture`,
defaults (2,000 hands, 40 river solves), hero = competent bot. Thresholds
unchanged. Tiers: best, correct, inaccuracy, wrong, blunder.

Before (v2, `1162127`):

| Source/action | Total | Best | Correct | Inacc. | Wrong | Blunder | Wrong or worse |
|---|---:|---:|---:|---:|---:|---:|---:|
| chart/call | 181 | 0 | 0 | 169 | 0 | 12 | 6.6% |
| chart/fold | 579 | 413 | 0 | 101 | 65 | 0 | 11.2% |
| chart/raise | 40 | 27 | 0 | 5 | 0 | 8 | 20.0% |
| estimate/call | 172 | 111 | 3 | 6 | 17 | 35 | 30.2% |
| estimate/fold | 74 | 53 | 0 | 4 | 5 | 12 | 23.0% |
| solver/call | 24 | 11 | 0 | 4 | 4 | 5 | 37.5% |
| solver/fold | 1 | 1 | 0 | 0 | 0 | 0 | 0.0% |
| solver/raise | 14 | 5 | 5 | 2 | 2 | 0 | 14.3% |

After (v3):

| Source/action | Total | Best | Correct | Inacc. | Wrong | Blunder | Wrong or worse |
|---|---:|---:|---:|---:|---:|---:|---:|
| chart/call | 181 | 0 | 0 | 169 | 0 | 12 | 6.6% |
| chart/fold | 579 | 413 | 0 | 101 | 65 | 0 | 11.2% |
| chart/raise | 40 | 27 | 0 | 5 | 0 | 8 | 20.0% |
| estimate/call | 172 | 78 | 0 | 8 | 21 | 65 | 50.0% |
| estimate/fold | 74 | 71 | 0 | 2 | 1 | 0 | 1.4% |
| solver/call | 24 | 13 | 1 | 3 | 2 | 5 | 29.2% |
| solver/fold | 1 | 1 | 0 | 0 | 0 | 0 | 0.0% |
| solver/raise | 14 | 4 | 3 | 4 | 2 | 1 | 21.4% |

Not-graded counts and the one solver failure are unchanged. Estimate overall:
246 graded, 28.0% wrong or worse before, 35.4% after. Solver overall: 28.2%
before, 25.6% after. Chart grades do not use the range model.

Reading (interpretation): wrongly penalized folds are gone (estimate/fold
wrong or worse 23.0% to 1.4%). The estimate now penalizes many more calls:
the competent hero bot calls a bet of up to 3 big blinds with any pair or
draw, and the default bots bet almost only with two pair or better, so those
calls lose against these bots. That is the intended meaning ("best against
these bots"), but call grades also inherit the estimate's limits: equity
ignores future betting, so draws and implied odds are undervalued.

### Remaining gaps

1. **Opponent settings.** The table fits the default opponents only. Beginner
   difficulty and looser profiles call much more widely. A table per
   difficulty (and style) is one `--fit` run each, but selecting it needs the
   opponent settings on `Decision` or in the grader's call to
   `equity_report`, which this change does not touch.
2. **Bet sizing.** The bots bet two thirds of the pot with made hands and one
   third with bluffs. The table separates calls only by cost (at most 4 big
   blinds, or more), not by bet size relative to the pot.
3. **Price limit.** "Cheap" uses the default bots' 4 big blind limit; the
   recreational (10), competent (3), tight and loose settings move it.
4. **Weight floor.** The 0.0001 floor limits how far repeated bets can
   exclude air; the bots' true odds after three bets are lower.
5. **Hero is a bot.** As before, every seat in the simulation is a bot; the
   situations a human hero creates (for example large raises) are rarer in the
   fit data and rely more on smoothing.
