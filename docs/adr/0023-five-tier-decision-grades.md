# ADR 0023: Five-tier decision grades

- State: Accepted
- Date: 2026-11-30
- Owners: Product / Engineering
- Related stories: LEARNING_PLAN.md phases 0 and 3

## Context

Feedback today is a free-text `assessment` string ("reconsider" marks doubt) plus
solver EV loss for heads-up river spots only. The learning plan needs one ordered
grade that the table, review, drills and progress all share, and that can feed a
review queue.

## Decision drivers

- One vocabulary everywhere, readable without colour.
- Grade decisions, not outcomes.
- Every grade names its source; ungradeable spots say so.
- Comparable across pot sizes.

## Options considered

### Option A: strategy frequency

Grade by how often the solver chooses the action. Rejected: a rarely chosen
action can have nearly equal EV, so frequency overstates mistakes.

### Option B: EV loss in big blinds

Simple, but a 2 bb loss is trivial in a 200 bb pot and severe in a 6 bb pot.

### Option C: EV loss as a share of the pot

One scale across pot sizes; maps naturally to "how much of what was at stake did
you give up".

## Decision

Option C. `src/trainer/grade.rs` defines `Grade` (Best, Correct, Inaccuracy,
Wrong, Blunder), `Source` (Solver, Estimate, Chart) and `GradeOutcome`
(`Graded` or `NotGraded { reason }`). Starting thresholds, versioned as
`pot-share-v1`: Best under 0.5% of the pot, Correct under 2%, Inaccuracy under 6%,
Wrong under 15%, Blunder at 15% or more. Preflop chart grades carry a tier but no
EV number. Inaccuracy or worse enters the review queue.

## Consequences

### Positive

- One type for every surface; storable and versioned.
- Explicit `NotGraded` keeps multiway and unsupported spots honest.

### Negative

- Thresholds are an initial judgement, not derived from data.
- Pot share overweights small absolute errors in tiny pots; preflop uses chart
  grades partly for this reason.

### Follow-up

- Calibrate thresholds over a simulated sample before grades ship at the table.
- Stored grades carry `threshold_version` and `range_model_version`.

## Evidence

Unit tests in `src/trainer/grade.rs` cover boundaries, monotonicity, invalid
input and serialization.

## Revisit when

Calibration shows a competent bot graded Wrong or worse on more than a small
share of decisions, or players report tiers that contradict the shown EV.
