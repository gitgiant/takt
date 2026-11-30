use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use taktd::dx7::Voice;
use taktd::midi::{self, MidiBackend};
use taktd::model::{Clip, Note, PPQ};
use taktd::player::{PlayTrack, Player, Snapshot};
use taktd::server;

#[derive(Parser)]
#[command(name = "taktd", version, about = "Takt daemon: MIDI, clock and project state")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon and serve the UI (default).
    Serve {
        /// Project folder; created if missing.
        #[arg(long, default_value = "projects/default")]
        project: PathBuf,
        #[arg(long, default_value = "127.0.0.1:7878")]
        bind: SocketAddr,
        /// Bearer token for non-loopback clients (required to bind beyond loopback).
        #[arg(long, env = "TAKT_TOKEN")]
        token: Option<String>,
        /// Extra Host names to accept, e.g. a Tailscale machine name.
        #[arg(long)]
        allow_host: Vec<String>,
        /// Also listen on this machine's Tailscale address, accept its MagicDNS
        /// names, and require a token (generated and saved once if not given).
        #[arg(long)]
        tailscale: bool,
        /// Built UI directory.
        #[arg(long)]
        ui: Option<PathBuf>,
        /// Model for writing from scratch. AI needs ANTHROPIC_API_KEY.
        #[arg(long, env = "TAKT_AI_MODEL", default_value = "claude-opus-5-5")]
        ai_model: String,
        /// Model for variations and other edits of existing notes.
        #[arg(long, env = "TAKT_AI_FAST_MODEL", default_value = "claude-haiku-5-5")]
        ai_fast_model: String,
    },
    /// List MIDI ports.
    Ports,
    /// M0 spike: quarter notes and MIDI clock to every output, then a jitter report.
    Spike {
        #[arg(long, default_value_t = 10.0)]
        seconds: f64,
        #[arg(long, default_value_t = 120.0)]
        bpm: f64,
        /// Port name patterns; default is every output.
        #[arg(long)]
        port: Vec<String>,
        #[arg(long, default_value_t = 1)]
        channel: u8,
    },
    /// Send a DX7 voice to a device's edit buffer (INIT VOICE by default).
    SendVoice {
        #[arg(long)]
        port: String,
        #[arg(long, default_value_t = 1)]
        channel: u8,
        /// A single-voice .syx file.
        #[arg(long, conflicts_with = "json")]
        syx: Option<PathBuf>,
        /// A voice as named parameters (.json).
        #[arg(long)]
        json: Option<PathBuf>,
        /// Also write the .syx that was sent.
        #[arg(long)]
        export: Option<PathBuf>,
    },
    /// Timing test over a loopback port (e.g. loopMIDI): play 16ths, measure arrival.
    Loopback {
        #[arg(long, default_value = "loopMIDI")]
        port: String,
        #[arg(long, default_value_t = 10.0)]
        seconds: f64,
        #[arg(long, default_value_t = 120.0)]
        bpm: f64,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "taktd=info".into()),
        )
        .init();
    let cli = Cli::parse();
    let backend = midi::default_backend();
    match cli.cmd.unwrap_or(Cmd::Serve {
        project: "projects/default".into(),
        bind: "127.0.0.1:7878".parse()?,
        token: std::env::var("TAKT_TOKEN").ok(),
        allow_host: vec![],
        tailscale: false,
        ui: None,
        ai_model: std::env::var("TAKT_AI_MODEL").unwrap_or_else(|_| "claude-opus-5-5".into()),
        ai_fast_model: std::env::var("TAKT_AI_FAST_MODEL").unwrap_or_else(|_| "claude-haiku-5-5".into()),
    }) {
        Cmd::Serve { project, bind, mut token, mut allow_host, tailscale, ui, ai_model, ai_fast_model } => {
            let ui_dir = ui.unwrap_or_else(default_ui_dir);
            let mut extra_binds = vec![];
            if tailscale {
                let net = taktd::tailscale::discover()?;
                let token = match &token {
                    Some(t) => t.clone(),
                    None => {
                        let (t, path) = taktd::tailscale::load_or_create_token()?;
                        println!("token saved in {} (delete it to make a new one)", path.display());
                        token = Some(t.clone());
                        t
                    }
                };
                if !bind.ip().is_unspecified() {
                    extra_binds.push(std::net::SocketAddr::new(net.ip, bind.port()));
                }
                allow_host.extend(net.hosts());
                let host = if net.dns_name.is_empty() { net.ip.to_string() } else { net.dns_name.clone() };
                println!("Tailscale: open http://{host}:{}/?token={token} on another device in your tailnet", bind.port());
            }
            let rt = tokio::runtime::Runtime::new()?;
            let ai = taktd::ai::Config { model: ai_model, fast_model: ai_fast_model };
            rt.block_on(server::serve(
                server::Config { project_dir: project, bind, extra_binds, token, allow_hosts: allow_host, ui_dir, ai },
                backend,
            ))
        }
        Cmd::Ports => {
            println!("outputs:");
            for p in backend.output_names() {
                println!("  {p}");
            }
            println!("inputs:");
            for p in backend.input_names() {
                println!("  {p}");
            }
            Ok(())
        }
        Cmd::Spike { seconds, bpm, port, channel } => spike(backend, seconds, bpm, port, channel),
        Cmd::SendVoice { port, channel, syx, json, export } => {
            let voice = match (syx, json) {
                (Some(p), _) => Voice::from_syx(&std::fs::read(&p)?).map_err(anyhow::Error::msg)?,
                (_, Some(p)) => serde_json::from_slice(&std::fs::read(&p)?).context("parse voice json")?,
                _ => Voice::init(),
            };
            let bytes = voice.to_syx(channel).map_err(anyhow::Error::msg)?;
            let (name, mut out) = backend.open_output(&port)?;
            out.send(&bytes)?;
            println!("sent '{}' ({} bytes) to {name} ch {channel}", voice.name, bytes.len());
            if let Some(p) = export {
                std::fs::write(&p, &bytes)?;
                println!("wrote {}", p.display());
            }
            Ok(())
        }
        Cmd::Loopback { port, seconds, bpm } => loopback(backend, &port, seconds, bpm),
    }
}

fn default_ui_dir() -> PathBuf {
    let local = PathBuf::from("ui/dist");
    if local.join("index.html").exists() {
        return local;
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("ui"))) {
        if dir.join("index.html").exists() {
            return dir;
        }
    }
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../ui/dist"))
}

fn pulse_clip(step: u32, len: u32, pitch: u8) -> Clip {
    Clip {
        clip: "spike".into(),
        device: "any".into(),
        length_ticks: len,
        key: "C".into(),
        scale: "major".into(),
        bpm: 120.0,
        notes: (0..len / step)
            .map(|i| Note { id: i as u64 + 1, pitch, start: i * step, length: step / 2, velocity: 100, muted: false, chance: 100 })
            .collect(),
        cc: vec![],
    }
}

fn spike(backend: Arc<dyn MidiBackend>, seconds: f64, bpm: f64, ports: Vec<String>, channel: u8) -> Result<()> {
    let ports = if ports.is_empty() { backend.output_names() } else { ports };
    if ports.is_empty() {
        bail!("no MIDI outputs found");
    }
    println!("playing quarter notes on ch {channel} at {bpm} bpm for {seconds}s to:");
    for p in &ports {
        println!("  {p}");
    }
    let snap = Snapshot {
        bpm,
        tracks: ports
            .iter()
            .map(|p| PlayTrack { port: p.clone(), channel, swing: 50, clip: pulse_clip(PPQ, PPQ * 4, 60) })
            .collect(),
        clock_out: ports.clone(),
        ..Default::default()
    };
    let player = Player::spawn(backend, snap);
    player.play(0);
    std::thread::sleep(Duration::from_secs_f64(seconds));
    player.stop();
    std::thread::sleep(Duration::from_millis(100));
    let j = player.status.jitter();
    for e in player.status.port_errors.lock().unwrap().iter() {
        println!("error: {e}");
    }
    println!(
        "scheduler lateness over {} events: mean {:.0} us, p99 {} us, max {} us",
        j.events, j.mean_us, j.p99_us, j.max_us
    );
    Ok(())
}

fn loopback(backend: Arc<dyn MidiBackend>, port: &str, seconds: f64, bpm: f64) -> Result<()> {
    let arrivals: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let a = arrivals.clone();
    let (in_name, _input) = backend.open_input(
        port,
        Box::new(move |t, m| {
            if m.len() == 3 && m[0] & 0xF0 == 0x90 && m[2] > 0 {
                a.lock().unwrap().push(t);
            }
        }),
    )?;
    println!("listening on {in_name}");
    let step = PPQ / 4;
    let snap = Snapshot {
        bpm,
        tracks: vec![PlayTrack { port: port.into(), channel: 1, swing: 50, clip: pulse_clip(step, PPQ * 4, 60) }],
        ..Default::default()
    };
    let player = Player::spawn(backend, snap);
    player.play(0);
    std::thread::sleep(Duration::from_secs_f64(seconds));
    player.stop();
    std::thread::sleep(Duration::from_millis(100));
    let t = arrivals.lock().unwrap().clone();
    if t.len() < 3 {
        bail!("received {} notes; is '{port}' a loopback port?", t.len());
    }
    // Compare each arrival to the grid anchored at the first one.
    let interval = 60.0 / bpm / 4.0;
    let mut dev: Vec<f64> = t
        .iter()
        .enumerate()
        .map(|(i, x)| ((x.duration_since(t[0]).as_secs_f64() - i as f64 * interval) * 1e6).abs())
        .collect();
    dev.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = dev.iter().sum::<f64>() / dev.len() as f64;
    println!(
        "{} notes received; deviation from grid: mean {:.0} us, p99 {:.0} us, max {:.0} us",
        t.len(),
        mean,
        dev[dev.len() * 99 / 100],
        dev[dev.len() - 1]
    );
    Ok(())
}
