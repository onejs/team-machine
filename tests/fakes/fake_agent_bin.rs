use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug)]
struct Args {
    mode: Mode,
}

#[derive(Debug)]
enum Mode {
    Replay {
        cast: PathBuf,
        fast: bool,
        speed: f64,
    },
    Ask {
        ui: String,
        question: String,
    },
}

#[derive(Debug)]
struct ReplayArgs {
    cast: PathBuf,
    fast: bool,
    speed: f64,
}

#[derive(Debug, Deserialize)]
struct CastHeader {
    width: u16,
    height: u16,
}

#[derive(Debug, Deserialize)]
struct CastEvent(f64, String, String);

fn main() {
    if let Err(error) = run() {
        eprintln!("fake_agent_bin: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = parse_args(std::env::args_os().skip(1))?;
    match args.mode {
        Mode::Replay { cast, fast, speed } => replay_cast(ReplayArgs { cast, fast, speed }),
        Mode::Ask { ui, question } => ask_question(&ui, &question),
    }
}

fn replay_cast(args: ReplayArgs) -> Result<()> {
    let file = File::open(&args.cast).with_context(|| format!("open {}", args.cast.display()))?;
    let mut lines = BufReader::new(file).lines();

    let header_line = lines
        .next()
        .transpose()
        .with_context(|| format!("read {}", args.cast.display()))?
        .context("cast file is empty")?;
    let header: CastHeader = serde_json::from_str(&header_line)
        .with_context(|| format!("parse cast header in {}", args.cast.display()))?;
    if header.width == 0 || header.height == 0 {
        bail!("cast header width and height must be non-zero");
    }

    let mut stdout = io::stdout().lock();
    let mut previous_time = 0.0_f64;
    for line in lines {
        let line = line.with_context(|| format!("read {}", args.cast.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let event: CastEvent = serde_json::from_str(&line)
            .with_context(|| format!("parse cast event in {}", args.cast.display()))?;
        if event.0.is_sign_negative() {
            bail!("cast event timestamp must be non-negative");
        }
        if event.0 < previous_time {
            bail!("cast event timestamps must be monotonic");
        }
        if event.1 != "o" {
            previous_time = event.0;
            continue;
        }
        let delay = event.0 - previous_time;
        previous_time = event.0;
        if !args.fast && delay > 0.0 {
            let scaled = delay / args.speed;
            std::thread::sleep(Duration::from_secs_f64(scaled));
        }
        stdout
            .write_all(event.2.as_bytes())
            .context("write replay bytes")?;
        stdout.flush().context("flush replay bytes")?;
    }

    Ok(())
}

fn ask_question(ui: &str, question: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    match ui {
        "claude" => {
            writeln!(stdout, "⏺ I need a quick choice.")?;
            writeln!(stdout, "{question}")?;
            writeln!(stdout, "❯ 1. alpha")?;
            writeln!(stdout, "  2. beta")?;
        }
        "codex" => {
            writeln!(stdout, "• {question}")?;
        }
        "pi" => {
            writeln!(stdout, "Working...")?;
            writeln!(stdout, "{question}")?;
        }
        other => bail!("unknown ask ui `{other}`"),
    }
    stdout.flush().context("flush question")?;

    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .context("read question answer")?;
    let answer = strip_bracketed_paste(&answer).trim().to_string();
    writeln!(stdout, "ANSWER_RECEIVED:{answer}")?;
    writeln!(stdout, "DONE_TM_QA_{}", ui.to_ascii_uppercase())?;
    stdout.flush().context("flush answer receipt")?;
    Ok(())
}

fn strip_bracketed_paste(input: &str) -> String {
    input.replace("\x1b[200~", "").replace("\x1b[201~", "")
}

fn parse_args<I>(raw_args: I) -> Result<Args>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut cast = None;
    let mut fast = false;
    let mut speed = 1.0_f64;
    let mut ask_ui = None;
    let mut question = "Which route should I use: alpha or beta?".to_string();
    let mut args = raw_args.into_iter();

    while let Some(arg) = args.next() {
        match arg.to_string_lossy().as_ref() {
            "--ask-ui" => {
                let value = args.next().context("--ask-ui requires a harness name")?;
                ask_ui = Some(value.to_string_lossy().to_string());
            }
            "--question" => {
                let value = args.next().context("--question requires text")?;
                question = value.to_string_lossy().to_string();
            }
            "--cast" => {
                let value = args.next().context("--cast requires a path")?;
                cast = Some(PathBuf::from(value));
            }
            "--fast" => fast = true,
            "--settings" => {
                let _ = args.next().context("--settings requires a path")?;
            }
            "--dangerously-skip-permissions" => {}
            "--permission-mode" => {
                let _ = args.next().context("--permission-mode requires a value")?;
            }
            other if other.starts_with("--permission-mode=") => {}
            "--session-dir" => {
                let _ = args.next().context("--session-dir requires a path")?;
            }
            other if other.starts_with("--session-dir=") => {}
            "--speed" => {
                let value = args.next().context("--speed requires a number")?;
                speed = value
                    .to_string_lossy()
                    .parse::<f64>()
                    .context("--speed must be a positive number")?;
                if !speed.is_finite() || speed <= 0.0 {
                    bail!("--speed must be a positive number");
                }
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let mode = if let Some(ui) = ask_ui {
        Mode::Ask { ui, question }
    } else {
        Mode::Replay {
            cast: cast.context("missing --cast <path>")?,
            fast,
            speed,
        }
    };
    Ok(Args { mode })
}
