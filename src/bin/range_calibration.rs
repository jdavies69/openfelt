//! Measures the trainer's opponent range model against the trainer's own bots.
//!
//! Example: `cargo run --release --bin range_calibration -- --hands 20000 --seed 1`
//!
//! With `--fit`, it instead counts the bots' actions by hand class and betting
//! situation and prints the range model's data file:
//! `cargo run --release --locked --bin range_calibration -- --fit --hands 200000 --seed 1001 > src/trainer/range_table_data.txt`
use clap::{Parser, ValueEnum};
use std::time::Instant;
use terminal_poker::trainer::policy::{Difficulty, Profile, Style};
use terminal_poker::training::range_calibration::{
    fit, render_fit, render_markdown, run, CalibrationConfig,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Markdown,
    Json,
}

#[derive(Parser)]
#[command(
    about = "Score the public-action range model against seeded hands played by the trainer's bots"
)]
struct Args {
    /// Number of seeded hands to simulate.
    #[arg(long, default_value_t = 20_000)]
    hands: u64,
    /// Base seed; every hand and bot derives its own seed from it.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Opponent profile; defaults to the trainer's default.
    #[arg(long, value_enum)]
    profile: Option<Profile>,
    /// Opponent style; defaults to the trainer's default.
    #[arg(long, value_enum)]
    style: Option<Style>,
    /// Opponent difficulty; defaults to the trainer's default.
    #[arg(long, value_enum)]
    difficulty: Option<Difficulty>,
    #[arg(long, value_enum, default_value_t = Format::Markdown)]
    format: Format,
    /// Print the fitted range table data file instead of a calibration report.
    #[arg(long)]
    fit: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let mut config = CalibrationConfig::trainer_default(args.hands, args.seed);
    if let Some(profile) = args.profile {
        config.opponents.profile = profile;
    }
    if let Some(style) = args.style {
        config.opponents.style = style;
    }
    if let Some(difficulty) = args.difficulty {
        config.opponents.difficulty = difficulty;
    }
    let started = Instant::now();
    if args.fit {
        let (counts, decisions) = fit(&config)?;
        eprintln!(
            "fitted {} hands, {} bot decisions in {:.1}s",
            config.hands,
            decisions,
            started.elapsed().as_secs_f64()
        );
        print!("{}", render_fit(&config, &counts, decisions));
        return Ok(());
    }
    let report = run(&config)?;
    eprintln!(
        "simulated {} hands, {} predictions in {:.1}s",
        config.hands,
        report.samples,
        started.elapsed().as_secs_f64()
    );
    match args.format {
        Format::Markdown => print!("{}", render_markdown(&report)),
        Format::Json => println!("{}", serde_json::to_string_pretty(&report)?),
    }
    Ok(())
}
