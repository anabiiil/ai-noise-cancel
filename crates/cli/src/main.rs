use std::path::PathBuf;

use anc_cli::{calibrate_wav, process_wav, OfflineOpts};
use anc_dsp::Calibration;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "anc", about = "Distance-gate noise suppressor tools")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Process a WAV file with the Normal-mode pipeline (mono 48 kHz f32 out).
    Process {
        input: PathBuf,
        output: PathBuf,
        /// Calibrated speech level in dBFS.
        #[arg(long, allow_negative_numbers = true)]
        cal_db: f32,
        /// Distance the calibration was recorded at, in cm.
        #[arg(long)]
        cal_cm: f32,
        /// Maximum distance that still passes, in cm.
        #[arg(long, default_value_t = 30.0)]
        max_cm: f32,
        /// Noise suppression strength, 0 to 1.
        #[arg(long, default_value_t = 0.4)]
        strength: f32,
        /// Closed-gate attenuation in dB (e.g. -30); omit for a full mute.
        #[arg(long, allow_negative_numbers = true)]
        range_db: Option<f32>,
    },
    /// Measure a calibration from a silence and a speech recording; prints JSON.
    Calibrate {
        silence: PathBuf,
        speech: PathBuf,
        /// Distance the speech was recorded at, in cm.
        #[arg(long, default_value_t = 15.0)]
        cm: f32,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Process {
            input,
            output,
            cal_db,
            cal_cm,
            max_cm,
            strength,
            range_db,
        } => {
            let opts = OfflineOpts {
                cal: Calibration {
                    level_db: cal_db,
                    distance_cm: cal_cm,
                    // Only used for the live distance meter, not for gating.
                    noise_floor_db: -120.0,
                },
                max_distance_cm: max_cm,
                noise_strength: strength,
                range_db,
            };
            process_wav(&input, &output, &opts)
        }
        Command::Calibrate {
            silence,
            speech,
            cm,
        } => {
            let cal = calibrate_wav(&silence, &speech, cm)?;
            println!("{}", serde_json::to_string_pretty(&cal)?);
            Ok(())
        }
    }
}
