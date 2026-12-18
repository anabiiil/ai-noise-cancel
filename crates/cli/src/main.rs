use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anc_ai::AiWorker;
use anc_cli::{calibrate_wav, process_wav, OfflineOpts};
use anc_dsp::EnhancerSource;
use anc_dsp::{Calibration, Mode};
use anc_engine::{
    list_inputs, list_outputs, DeviceInfo, DeviceKey, Engine, EngineConfig, SharedParams,
};
use anyhow::{bail, Context};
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
        /// AI cleanup: DeepFilterNet instead of the spectral denoiser.
        #[arg(long)]
        ai: bool,
    },
    /// Measure a calibration from a silence and a speech recording; prints JSON.
    Calibrate {
        silence: PathBuf,
        speech: PathBuf,
        /// Distance the speech was recorded at, in cm.
        #[arg(long, default_value_t = 15.0)]
        cm: f32,
    },
    /// List audio inputs and outputs; virtual mics are marked.
    Devices,
    /// Run the live engine from a mic to an output device.
    Run {
        /// Input device id or name (a unique part of the name is enough).
        #[arg(long)]
        input: String,
        /// Output device id or name (a unique part of the name is enough).
        #[arg(long)]
        output: String,
        /// Calibration JSON as printed by `anc calibrate`.
        #[arg(long)]
        cal_json: PathBuf,
        /// How long to run, in seconds.
        #[arg(long, default_value_t = 30.0)]
        seconds: f32,
        /// Use only this input channel (0-based); default averages all.
        #[arg(long)]
        channel: Option<usize>,
        /// Maximum distance that still passes, in cm.
        #[arg(long, default_value_t = 30.0)]
        max_cm: f32,
        /// Noise suppression strength, 0 to 1.
        #[arg(long, default_value_t = 0.4)]
        strength: f32,
        /// Closed-gate attenuation in dB (e.g. -30); omit for a full mute.
        #[arg(long, allow_negative_numbers = true)]
        range_db: Option<f32>,
        /// Run in bypass (Off) instead of Normal.
        #[arg(long)]
        bypass: bool,
        /// AI cleanup: DeepFilterNet instead of the spectral denoiser.
        #[arg(long)]
        ai: bool,
    },
}

fn print_devices(title: &str, devices: &[DeviceInfo]) {
    println!("{title}:");
    for d in devices {
        let mark = if d.is_virtual_mic {
            "  [virtual mic]"
        } else {
            ""
        };
        println!(
            "  {}  ({} ch, {} Hz)  id={}{mark}",
            d.key.name, d.channels, d.sample_rate, d.key.id
        );
    }
}

/// Finds a device by exact id, exact name (case-insensitive), or a unique
/// part of its name.
fn resolve(query: &str, devices: &[DeviceInfo], kind: &str) -> anyhow::Result<DeviceKey> {
    if let Some(d) = devices.iter().find(|d| d.key.id == query) {
        return Ok(d.key.clone());
    }
    let q = query.to_lowercase();
    if let Some(d) = devices.iter().find(|d| d.key.name.to_lowercase() == q) {
        return Ok(d.key.clone());
    }
    let hits: Vec<&DeviceInfo> = devices
        .iter()
        .filter(|d| d.key.name.to_lowercase().contains(&q))
        .collect();
    match hits.as_slice() {
        [d] => Ok(d.key.clone()),
        [] => bail!("no {kind} device matches \"{query}\"; see `anc devices`"),
        _ => bail!(
            "\"{query}\" matches several {kind} devices: {}",
            hits.iter()
                .map(|d| d.key.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

struct RunOpts {
    input: String,
    output: String,
    cal_json: PathBuf,
    seconds: f32,
    channel: Option<usize>,
    max_cm: f32,
    strength: f32,
    range_db: Option<f32>,
    bypass: bool,
    ai: bool,
}

fn run(o: RunOpts) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(&o.cal_json)
        .with_context(|| format!("cannot read {}", o.cal_json.display()))?;
    let cal: Calibration = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a calibration", o.cal_json.display()))?;
    let input = resolve(&o.input, &list_inputs(), "input")?;
    let output = resolve(&o.output, &list_outputs(), "output")?;
    println!("input:  {} ({})", input.name, input.id);
    println!("output: {} ({})", output.name, output.id);

    let params = Arc::new(SharedParams::new());
    params.set_all(o.max_cm, o.strength, o.range_db, Some(cal));
    params.set_mode(if o.bypass { Mode::Off } else { Mode::Normal });
    params.set_ai_cleanup(o.ai);
    let worker = if o.ai {
        Some(Arc::new(AiWorker::spawn()?))
    } else {
        None
    };
    let engine = Engine::start_with_ai(
        EngineConfig {
            input,
            output,
            input_channel: o.channel,
        },
        params,
        worker.clone().map(|w| w as Arc<dyn EnhancerSource>),
    )?;

    let start = Instant::now();
    let end = Duration::from_secs_f32(o.seconds.max(0.0));
    let (mut lat_min, mut lat_max) = (f32::MAX, 0.0f32);
    while start.elapsed() < end {
        std::thread::sleep(Duration::from_millis(500));
        let m = engine.meter();
        let lat = engine.latency_ms();
        lat_min = lat_min.min(lat);
        lat_max = lat_max.max(lat);
        let (under, over) = engine.xruns();
        let info = engine.stream_info();
        let ai = match (&worker, engine.ai_state()) {
            (Some(w), Some(state)) => {
                let s = w.stats();
                format!(
                    "  ai {state:?} active {} misses {} off {} hop {:.2}/{:.2} ms",
                    engine.ai_active(),
                    engine.ai_misses(),
                    engine.ai_auto_disabled(),
                    s.avg_ms,
                    s.max_ms
                )
            }
            _ => String::new(),
        };
        let dist = m
            .distance_cm
            .map(|d| format!("{d:5.0} cm"))
            .unwrap_or_else(|| "    - cm".into());
        println!(
            "{:5.1}s  level {:6.1} dB  thr {:6.1} dB  gate {}  dist {dist}  latency_ms {lat:5.1}  \
             xruns under {under} over {over}  {:?}  in {} Hz/{}  out {} Hz/{}  target {}{ai}",
            start.elapsed().as_secs_f32(),
            m.level_db,
            m.threshold_db,
            if m.gate_open { "OPEN  " } else { "closed" },
            engine.status(),
            info.input_rate,
            info.input_block,
            info.output_rate,
            info.output_block,
            info.target_fill,
        );
    }
    let (under, over) = engine.xruns();
    println!("done: latency_ms {lat_min:.1}..{lat_max:.1}, underruns {under}, overruns {over}");
    engine.stop();
    Ok(())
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
            ai,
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
                ai,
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
        Command::Devices => {
            print_devices("Inputs", &list_inputs());
            print_devices("Outputs", &list_outputs());
            Ok(())
        }
        Command::Run {
            input,
            output,
            cal_json,
            seconds,
            channel,
            max_cm,
            strength,
            range_db,
            bypass,
            ai,
        } => run(RunOpts {
            input,
            output,
            cal_json,
            seconds,
            channel,
            max_cm,
            strength,
            range_db,
            bypass,
            ai,
        }),
    }
}
