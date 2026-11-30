//! Private local settings and learning history; never accepts credential fields.
use super::{
    facts::{Decision, Feedback},
    policy::PolicySettings,
    review_queue::{ReviewQueue, REVIEW_QUEUE_VERSION},
    skills::{SkillMap, SKILLS_VERSION},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub seats: u8,
    pub small_blind: u32,
    pub big_blind: u32,
    pub opponents: PolicySettings,
    pub coaching: CoachingMode,
    /// Opt-in local solver feedback for supported heads-up river decisions.
    pub solver_feedback: bool,
    /// Learn pauses after each decision; Play continues and reviews at hand end.
    pub practice_pace: PracticePace,
    pub cloud: super::provider::ProviderSettings,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, Default)]
#[serde(rename_all = "snake_case")]
pub enum PracticePace {
    #[default]
    Learn,
    Play,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, Default)]
#[serde(rename_all = "snake_case")]
pub enum CoachingMode {
    #[default]
    Local,
    Off,
    Openai,
    Anthropic,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            seats: 6,
            small_blind: 1,
            big_blind: 2,
            opponents: PolicySettings::default(),
            coaching: CoachingMode::Local,
            solver_feedback: false,
            practice_pace: PracticePace::Learn,
            cloud: super::provider::ProviderSettings::default(),
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !(2..=9).contains(&self.seats)
            || self.small_blind == 0
            || self.small_blind >= self.big_blind
            || self.big_blind > 10_000
        {
            return Err("Use 2–9 seats and blinds 0 < small < big <= 10000".into());
        }
        for rate in [
            self.opponents.aggression,
            self.opponents.bluff_rate,
            self.opponents.mistake_rate,
        ] {
            if !rate.is_finite() || !(0.0..=1.0).contains(&rate) {
                return Err("Policy probabilities must be between 0 and 1".into());
            }
        }
        self.cloud.validate()?;
        Ok(())
    }
}
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Progress {
    pub hands: u64,
    pub decisions: u64,
    pub profit_chips: i64,
    pub concepts: BTreeMap<String, u64>,
    /// Drill outcomes are distinct from passive concept exposure during hands.
    pub drills: BTreeMap<String, DrillProgress>,
    /// Local heuristic assessments. Exposure alone is not treated as a weakness.
    pub review_patterns: BTreeMap<String, ReviewPattern>,
}
impl Progress {
    pub fn note_review(&mut self, concept: &str, assessment: &str) {
        if concept.is_empty() {
            return;
        }
        let entry = self.review_patterns.entry(concept.to_string()).or_default();
        entry.seen += 1;
        if assessment == "reconsider" {
            entry.reconsider += 1;
        }
    }
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DrillProgress {
    pub attempts: u64,
    pub correct: u64,
    pub completed_sets: u64,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewPattern {
    pub seen: u64,
    pub reconsider: u64,
}
pub struct Store {
    pub root: PathBuf,
}
impl Store {
    pub fn default_location() -> Result<Self, String> {
        Ok(Self {
            root: dirs::data_local_dir()
                .ok_or("No local data directory")?
                .join("openfelt"),
        })
    }
    pub fn settings(&self) -> Result<Settings, String> {
        self.load("settings.json")
    }
    pub fn has_settings(&self) -> bool {
        self.root.join("settings.json").is_file()
    }
    pub fn progress(&self) -> Result<Progress, String> {
        self.load("progress.json")
    }
    /// Learn review queue. A file written by a newer schema is refused and preserved.
    pub fn review_queue(&self) -> Result<ReviewQueue, String> {
        let queue: ReviewQueue = self.load(REVIEW_QUEUE_FILE)?;
        check_version(REVIEW_QUEUE_FILE, queue.version, REVIEW_QUEUE_VERSION)?;
        Ok(queue)
    }
    pub fn save_review_queue(&self, queue: &ReviewQueue) -> Result<(), String> {
        self.save(REVIEW_QUEUE_FILE, queue)
    }
    /// Skill map. A file written by a newer schema is refused and preserved.
    pub fn skills(&self) -> Result<SkillMap, String> {
        let map: SkillMap = self.load(SKILLS_FILE)?;
        check_version(SKILLS_FILE, map.version, SKILLS_VERSION)?;
        Ok(map)
    }
    pub fn save_skills(&self, map: &SkillMap) -> Result<(), String> {
        self.save(SKILLS_FILE, map)
    }
    fn load<T: serde::de::DeserializeOwned + Default>(&self, name: &str) -> Result<T, String> {
        match fs::read(self.root.join(name)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| format!("Invalid {name}; original preserved")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(_) => Err(format!("Cannot read {name}")),
        }
    }
    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> Result<(), String> {
        self.prepare()?;
        let tmp = self.root.join(format!("{name}.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| "Cannot serialize local state")?;
        let mut file = private_file(&tmp, false)?;
        file.write_all(&bytes)
            .map_err(|_| "Cannot write local state")?;
        file.sync_all().map_err(|_| "Cannot sync local state")?;
        fs::rename(tmp, self.root.join(name)).map_err(|_| "Cannot save local state".into())
    }
    pub fn decision(&self, d: &Decision, f: &Feedback) -> Result<(), String> {
        self.append(
            "decisions.jsonl",
            &serde_json::json!({"decision":d,"feedback":f}),
        )
    }
    pub fn append<T: Serialize>(&self, name: &str, value: &T) -> Result<(), String> {
        self.prepare()?;
        let mut file = private_file(&self.root.join(name), true)?;
        let mut bytes = serde_json::to_vec(value).map_err(|_| "Cannot serialize history")?;
        bytes.push(b'\n');
        file.write_all(&bytes)
            .map_err(|_| "Cannot write history".into())
    }
    fn prepare(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root).map_err(|_| "Cannot create OpenFelt data directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))
                .map_err(|_| "Cannot protect data directory")?;
        }
        Ok(())
    }
}
pub const REVIEW_QUEUE_FILE: &str = "review_queue.json";
pub const SKILLS_FILE: &str = "skills.json";
fn check_version(name: &str, found: u32, supported: u32) -> Result<(), String> {
    if found > supported {
        Err(format!(
            "{name} was written by a newer OpenFelt; original preserved"
        ))
    } else {
        Ok(())
    }
}
fn private_file(path: &Path, append: bool) -> Result<fs::File, String> {
    let mut options = OpenOptions::new();
    options
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|_| "Cannot open private state file".into())
}

#[cfg(test)]
mod tests {
    use super::{CoachingMode, PracticePace, Progress, Settings, Store};
    use crate::game::actions::Action;
    use crate::trainer::{
        grade::{GradedDecision, Source},
        review_queue::{tests::observation, ReviewQueue},
        skills::{Check, CheckKind, SkillMap, Subskill},
    };

    fn temp_store() -> Store {
        Store {
            root: std::env::temp_dir()
                .join(format!("openfelt-learn-storage-{}", rand::random::<u64>())),
        }
    }

    #[test]
    fn committed_old_settings_and_progress_still_load() {
        let settings: Settings = serde_json::from_str(include_str!(
            "../../tests/fixtures/storage/settings_v1.json"
        ))
        .unwrap();
        assert_eq!(settings.seats, 4);
        assert!(settings.solver_feedback);
        assert_eq!(settings.practice_pace, PracticePace::Play);
        assert_eq!(settings.coaching, CoachingMode::Local);
        settings.validate().unwrap();
        let progress: Progress = serde_json::from_str(include_str!(
            "../../tests/fixtures/storage/progress_v1.json"
        ))
        .unwrap();
        assert_eq!((progress.hands, progress.decisions), (12, 31));
        assert_eq!(progress.profit_chips, -18);
        assert_eq!(progress.drills["preflop"].correct, 7);
        assert_eq!(progress.review_patterns["pot_odds"].reconsider, 1);
    }

    #[test]
    fn old_decision_records_load_and_graded_records_roundtrip() {
        use crate::trainer::{
            facts::{Decision, Feedback},
            grade::GradeOutcome,
        };
        #[derive(serde::Deserialize, serde::Serialize)]
        struct Line {
            decision: Decision,
            feedback: Feedback,
        }
        let text = include_str!("../../tests/fixtures/storage/decision_v1.jsonl");
        assert!(!text.contains("graded"));
        let old: Line = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(old.feedback.graded, None);
        assert_eq!(old.decision.accepted_action, Action::Call(2));
        // An ungraded record serializes exactly as before.
        let again: serde_json::Value = serde_json::to_value(&old).unwrap();
        assert_eq!(
            again,
            serde_json::from_str::<serde_json::Value>(text).unwrap()
        );
        let mut graded = old;
        graded.feedback.graded = Some(GradeOutcome::Graded(
            GradedDecision::from_ev_loss(Source::Estimate, 3.0, 50).unwrap(),
        ));
        let text = serde_json::to_string(&graded).unwrap();
        let back: Line = serde_json::from_str(&text).unwrap();
        assert_eq!(back.feedback.graded, graded.feedback.graded);
    }

    #[test]
    fn review_queue_and_skills_persist_privately_and_preserve_bad_files() {
        let store = temp_store();
        assert_eq!(store.review_queue().unwrap(), ReviewQueue::default());
        assert_eq!(store.skills().unwrap(), SkillMap::default());

        let mut queue = ReviewQueue::default();
        let mut graded = GradedDecision::from_ev_loss(Source::Estimate, 10.0, 40).unwrap();
        graded.better_action = Some("check".into());
        queue.insert(observation(5, 2), Action::Bet(20), graded, None, 100);
        store.save_review_queue(&queue).unwrap();
        assert_eq!(store.review_queue().unwrap(), queue);

        let mut skills = SkillMap::default();
        skills.record(Check {
            subskill: Subskill::Position,
            id: "q1".into(),
            correct: true,
            day: 100,
            kind: CheckKind::Drill,
        });
        store.save_skills(&skills).unwrap();
        assert_eq!(store.skills().unwrap(), skills);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in [super::REVIEW_QUEUE_FILE, super::SKILLS_FILE] {
                let mode = std::fs::metadata(store.root.join(name))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600, "{name}");
            }
        }

        let path = store.root.join(super::REVIEW_QUEUE_FILE);
        std::fs::write(&path, b"{not json").unwrap();
        assert!(store
            .review_queue()
            .unwrap_err()
            .contains("original preserved"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");

        let path = store.root.join(super::SKILLS_FILE);
        std::fs::write(&path, br#"{"version":99}"#).unwrap();
        assert!(store.skills().unwrap_err().contains("newer OpenFelt"));
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"version":99}"#);
        std::fs::remove_dir_all(&store.root).unwrap();
    }

    #[test]
    fn solver_feedback_defaults_off_for_existing_settings_and_roundtrips() {
        let old = serde_json::json!({"seats": 2, "small_blind": 1, "big_blind": 2});
        let mut settings: Settings = serde_json::from_value(old).unwrap();
        assert!(!settings.solver_feedback);
        assert_eq!(settings.practice_pace, PracticePace::Learn);
        settings.solver_feedback = true;
        settings.practice_pace = PracticePace::Play;
        let saved = serde_json::to_string(&settings).unwrap();
        let reloaded = serde_json::from_str::<Settings>(&saved).unwrap();
        assert!(reloaded.solver_feedback);
        assert_eq!(reloaded.practice_pace, PracticePace::Play);
    }
}
