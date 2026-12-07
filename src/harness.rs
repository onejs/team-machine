use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    Claude,
    Codex,
    #[serde(rename = "opencode", alias = "open-code")]
    OpenCode,
    /// pi (`@mariozechner/pi-coding-agent`). A tier-1 harness whose
    /// activity is decoded by the universal PTY parser — its RPC mode is
    /// headless and its session JSONL lacks question structure
    /// (`plans/r3-api-spike.md`).
    Pi,
    /// xAI Grok Build CLI. Configured control sessions use its ACP stdio
    /// protocol; interactive TUI wrappers keep the terminal and tail
    /// `updates.jsonl` for conversation activity.
    Grok,
    /// Google Antigravity CLI (`agy`). Team Machine preserves its rich
    /// interactive terminal because print mode is a separate, minimal runtime.
    Agy,
    /// Muse Code CLI (`muse`). The interactive TUI stays the runtime;
    /// activity tails the on-disk `session.jsonl` the way grok tails
    /// `updates.jsonl` (`muse exec --json` is a separate one-shot path).
    Muse,
    /// fx agent core embedded directly into the Team Machine process. Unlike
    /// process-backed harnesses this has no child executable or PTY.
    Fx,
    Shell,
    #[default]
    Other,
}

/// The longest submission Claude still reads as typed text. Claude Code treats
/// any input chunk past about 800 characters as a paste (probed on 2.1.278:
/// 747 bytes arrived as typed, 943 arrived wrapped). Counted in bytes, which
/// is never less than Claude's character count, with margin below the cut.
const CLAUDE_TYPED_TEXT_LIMIT: usize = 700;

/// the first line of a Team Machine agent-mail envelope (`src/control.rs`).
fn has_agent_mail_header(text: &str) -> bool {
    text.lines().next().is_some_and(|line| {
        crate::diag::strip_message_prefix(line)
            .is_some_and(|rest| rest.trim_start().starts_with("agent mail from "))
    })
}

impl Harness {
    /// True when this harness runs a conversation, so its event log records
    /// turns and prompts whenever it is doing anything at all.
    ///
    /// A plain command (`Shell`) or an unrecognized binary (`Other`) can
    /// legitimately run for hours while recording nothing — a build, a server,
    /// a `sleep` — so an empty log says nothing about whether it is working.
    /// Only a conversation harness can be judged empty by what its log holds.
    pub fn has_conversation_turns(self) -> bool {
        match self {
            Harness::Claude
            | Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Agy
            | Harness::Muse
            | Harness::Fx => true,
            Harness::Shell | Harness::Other => false,
        }
    }

    pub(crate) fn supports_native_compaction(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    pub(crate) fn supports_read_only_isolation(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    pub(crate) fn uses_separate_runtime_process(self) -> bool {
        self == Self::Codex
    }

    pub(crate) fn assistant_text_is_terminal_output(self) -> bool {
        matches!(self, Harness::Shell | Harness::Other)
    }

    pub fn detect(argv: &[impl AsRef<OsStr>]) -> Self {
        let Some(first) = argv.first() else {
            return Harness::Other;
        };
        let path = Path::new(first.as_ref());
        let base = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        match base {
            "claude" => Harness::Claude,
            "codex" => Harness::Codex,
            "opencode" | "opencode-ai" => Harness::OpenCode,
            "pi" => Harness::Pi,
            "grok" => Harness::Grok,
            "agy" => Harness::Agy,
            "muse" => Harness::Muse,
            "fx" => Harness::Fx,
            "bash" | "zsh" | "sh" | "fish" => Harness::Shell,
            _ => Harness::Other,
        }
    }

    pub(crate) fn autoupdate_opt_out(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Agy => &[("AGY_CLI_DISABLE_AUTO_UPDATE", "1")],
            Self::Muse => &[("MUSE_NO_AUTO_UPDATE", "1"), ("MUSE_LAUNCHER_INSTALL", "0")],
            Self::OpenCode => &[("OPENCODE_DISABLE_AUTOUPDATE", "1")],
            Self::Grok => &[("GROK_DISABLE_AUTOUPDATER", "1")],
            _ => &[],
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "claude" => Some(Harness::Claude),
            "codex" => Some(Harness::Codex),
            "opencode" | "opencode-ai" => Some(Harness::OpenCode),
            "pi" => Some(Harness::Pi),
            "grok" => Some(Harness::Grok),
            "agy" => Some(Harness::Agy),
            "muse" => Some(Harness::Muse),
            "fx" => Some(Harness::Fx),
            "shell" => Some(Harness::Shell),
            "other" => Some(Harness::Other),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::OpenCode => "opencode",
            Harness::Pi => "pi",
            Harness::Grok => "grok",
            Harness::Agy => "agy",
            Harness::Muse => "muse",
            Harness::Fx => "fx",
            Harness::Shell => "shell",
            Harness::Other => "other",
        }
    }

    /// The harness-native session id named by an explicit resume command.
    /// Shorthands such as `claude --continue` and `codex resume --last` do not
    /// identify one session and therefore return `None`.
    pub fn native_resume_id(self, argv: &[impl AsRef<OsStr>]) -> Option<String> {
        let args: Vec<String> = argv
            .iter()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned())
            .collect();
        let flag_value = |names: &[&str]| -> Option<String> {
            for (index, arg) in args.iter().enumerate() {
                for name in names {
                    if arg == name
                        && let Some(value) = args.get(index + 1)
                    {
                        let value = value.trim();
                        if !value.is_empty() && !value.starts_with('-') {
                            return Some(value.to_string());
                        }
                    }
                    if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                        let value = value.trim();
                        if !value.is_empty() {
                            return Some(value.to_string());
                        }
                    }
                }
            }
            None
        };
        let id = match self {
            Harness::Claude => flag_value(&["--resume", "-r"]),
            Harness::Codex => {
                let resume = args.iter().position(|arg| arg == "resume")?;
                args.iter()
                    .skip(resume + 1)
                    .find(|arg| !arg.starts_with('-'))
                    .cloned()
            }
            Harness::Pi | Harness::OpenCode => flag_value(&["--session"]),
            Harness::Grok => flag_value(&["--resume", "-r"]),
            Harness::Agy => flag_value(&["--conversation"]),
            Harness::Muse => {
                let resume = args.iter().position(|arg| arg == "resume")?;
                args.iter()
                    .skip(resume + 1)
                    .find(|arg| !arg.starts_with('-'))
                    .cloned()
            }
            Harness::Fx => None,
            Harness::Shell | Harness::Other => None,
        }?;
        let id = id.trim().to_string();
        (!id.is_empty()).then_some(id)
    }

    /// Which activity source this harness uses (`remote.md` §5, the R3
    /// API spike). `"native"` for harnesses with a validated structured
    /// API (codex, claude, opencode, grok, agy, muse); `"pty"` for the
    /// universal parser (pi, shells, unknown harnesses). Static — there is
    /// no runtime fallback. This is the R3 contribution to the phase-6
    /// harness adapter metadata, which surfaces it on the `tm _session`
    /// record.
    #[allow(dead_code)]
    pub fn activity_source(self) -> &'static str {
        crate::activity::source_for(self).as_str()
    }

    /// Raw bytes that interrupt this harness's input plane. Agent terminals
    /// use Escape; shells use Ctrl-C.
    pub fn interrupt_sequence(self) -> &'static [u8] {
        match self {
            Harness::Claude => b"\x1b\x1b",
            Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Agy
            | Harness::Muse
            | Harness::Fx => b"\x1b",
            Harness::Shell | Harness::Other => b"\x03",
        }
    }

    /// Whether this harness's TUI keeps painting while a tool call runs.
    /// Claude ticks the call's elapsed time every second, so a silent terminal
    /// under an open call means the process froze. Antigravity paints nothing
    /// during a long command, so silence there proves nothing.
    pub fn repaints_while_tool_runs(self) -> bool {
        matches!(self, Harness::Claude)
    }

    /// bytes for submitting user text through a PTY. agent TUIs get a
    /// bracketed paste so multiline manager feedback lands as one prompt;
    /// shells get literal text because no application necessarily enabled
    /// bracketed paste mode. Claude is the exception: it now tags every
    /// bracketed paste as `<pasted_content>` and refuses instructions in it
    /// unless the user also typed, so Claude gets ordinary typed text up to
    /// [`CLAUDE_TYPED_TEXT_LIMIT`]. Past that Claude treats the typed burst as a
    /// paste anyway: it wraps every ~1 KiB read as its own `<pasted_content>`
    /// chip and can drop a whole chunk, so a long message arrives cut. A long
    /// message goes as one bracketed paste, which arrives whole.
    pub fn submitted_text_payload(self, text: &str) -> Vec<u8> {
        let sanitized = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
        match self {
            Harness::Claude if sanitized.len() <= CLAUDE_TYPED_TEXT_LIMIT => {
                // typed, not pasted: raw bytes with carriage returns
                // normalized to newlines so no `\r` in the body can submit
                // early. the submit `\r` that follows is a real keypress.
                sanitized
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .into_bytes()
            }
            Harness::Claude if has_agent_mail_header(&sanitized) => {
                // the header line is typed so the sender and the agent-origin
                // label reach Claude as plain input; only the body that is too
                // long to type goes as the one bracketed paste. nothing is
                // added or reworded, so the envelope claims no more than before.
                let (header, body) = sanitized
                    .split_once('\n')
                    .unwrap_or((sanitized.as_str(), ""));
                let mut bytes = Vec::with_capacity(sanitized.len() + 16);
                bytes.extend_from_slice(header.as_bytes());
                bytes.push(b'\n');
                bytes.extend_from_slice(b"\x1b[200~");
                bytes.extend_from_slice(body.as_bytes());
                bytes.extend_from_slice(b"\x1b[201~");
                bytes
            }
            Harness::Claude
            | Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Agy
            | Harness::Muse => {
                let mut bytes = Vec::with_capacity(sanitized.len() + b"\x1b[200~\x1b[201~".len());
                bytes.extend_from_slice(b"\x1b[200~");
                bytes.extend_from_slice(sanitized.as_bytes());
                bytes.extend_from_slice(b"\x1b[201~");
                bytes
            }
            Harness::Fx | Harness::Shell | Harness::Other => sanitized.into_bytes(),
        }
    }

    /// Whether a submitted turn needs confirmation that the harness actually
    /// started a turn. Agent TUIs can swallow the submit `\r` (a bracketed
    /// paste chip that has not finalized, or a typed burst the composer has
    /// not ingested yet), parking the text unsubmitted — so their submission
    /// must be confirmed (and retried). A shell/other child reads plain text
    /// terminated by `\r` through its line discipline, which submits
    /// synchronously with the write; there is nothing to confirm and no
    /// harness-native user-message event to confirm against.
    pub fn requires_submit_confirmation(self) -> bool {
        match self {
            Harness::Claude
            | Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Agy
            | Harness::Muse => true,
            Harness::Fx | Harness::Shell | Harness::Other => false,
        }
    }

    pub fn submit_after_text_delay(self, text: &str) -> Option<Duration> {
        match self {
            Harness::Claude
            | Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Agy
            | Harness::Muse => {
                // agent TUIs need a beat to ingest submitted text before Enter
                // will submit it. bracketed-paste harnesses debounce into a
                // "[Pasted text +N lines]" chip; Claude takes typed text but
                // still needs the burst ingested first. a short single-line
                // submit lands almost immediately, but a large or multiline one
                // needs longer — otherwise the submit `\r` lands as a newline
                // and the message parks in the composer, unsent (observed: a
                // 75-line handoff stuck until a human hit Enter). scale the
                // wait with the payload's size/shape.
                let newlines = text.bytes().filter(|&b| b == b'\n').count() as u64;
                let makes_chip = newlines > 0 || text.len() > 80;
                let ms = if makes_chip {
                    (600 + newlines * 12).min(2000)
                } else {
                    200
                };
                Some(Duration::from_millis(ms))
            }
            Harness::Fx | Harness::Shell | Harness::Other => None,
        }
    }

    /// First-run onboarding pickers that prove this harness will never reach
    /// its composer without human input. agy draws "Select login method"
    /// transiently inside its sign-in spinner while loading a stored token
    /// (primary-64 r46044: splash, spinner, picker, then a ready composer), so
    /// that lead is no evidence for agy: a missing token or incomplete
    /// onboarding is refused before launch by the agy launch blocker instead.
    pub fn onboarding_leads(self) -> &'static [&'static str] {
        match self {
            Harness::Agy => &[
                "choose your color scheme",
                "choose the text style that looks best",
            ],
            // claude also stops on its project-settings approval when a
            // tracked .claude/settings.local.json pre-approves tool grants.
            // it is keyed by the repo root, not the worktree, so the trust
            // seeding does not close it and accepting it is the owner's call:
            // report it instead of typing the first prompt into it.
            Harness::Claude => &[
                "choose your color scheme",
                "choose the text style that looks best",
                "select login method",
                "folder pre-approves",
            ],
            _ => &[
                "choose your color scheme",
                "choose the text style that looks best",
                "select login method",
            ],
        }
    }

    /// Whether the screen is one the harness draws before it takes input and
    /// then leaves unchanged while it loads. agy's sign-in splash and its bare
    /// footer sit silent until the model status marks the composer live, for
    /// as long as sign-in and hydration take (a7060 on alpha-24: footer drawn at
    /// 2s, still bare when a 10s silence bound failed the start).
    pub fn is_loading_screen(self, recent_text: &str) -> bool {
        match self {
            Harness::Agy => {
                !self.is_prompt_ready(recent_text)
                    && (recent_text.contains("? for shortcuts")
                        || recent_text.contains("Signing in"))
            }
            // codex draws a kilobytes-wide banner with "loading", then stays
            // silent while it boots its MCP servers; a loaded machine stretches
            // that past the 10s silence bound (p66971, p65827 on primary-128). the
            // spawn wait consults this only before the composer is live.
            Harness::Codex => {
                recent_text.contains("OpenAI Codex") && recent_text.contains("loading")
            }
            _ => false,
        }
    }

    /// Whether the harness TUI has finished booting and rendered its prompt/composer
    /// in the terminal, ready to accept keyboard/bracketed-paste input.
    pub fn is_prompt_ready(self, recent_text: &str) -> bool {
        match self {
            // only the hydrated footer: agy paints "? for shortcuts" before
            // its composer is live, and a first prompt pasted then is echoed
            // but never submitted — the spawn dies confirming a turn that
            // never starts (primary-64 r45993: idle on the bare footer, prompt
            // parked above an empty box, no turn). cold-start hydration
            // re-renders the footer with the model status ("Model · effort")
            // once the input box accepts input (r46011 painted it before
            // injection and started its turn), so readiness needs both.
            Harness::Agy => recent_text.contains("? for shortcuts") && recent_text.contains('·'),
            Harness::Claude => {
                recent_text.contains('❯')
                    || recent_text.contains('›')
                    || recent_text.contains('>')
                    || recent_text.contains("Claude Code")
                    || recent_text.contains("ClaudeCode")
                    || recent_text.contains("shortcuts")
            }
            Harness::Codex => {
                recent_text.contains('❯')
                    || recent_text.contains('›')
                    || recent_text.contains('>')
                    || recent_text.contains("OpenAI Codex")
                    || recent_text.contains("/help")
            }
            Harness::Grok => {
                recent_text.contains('❯')
                    || recent_text.contains('›')
                    || recent_text.contains('>')
                    || recent_text.contains("Grok")
                    || recent_text.contains("shortcuts")
            }
            // only the composer glyph: the launcher prints "Muse Code updated
            // 1.3.0-R3401.1 -> 1.4.0-R4161.1" before the TUI exists, and a
            // first prompt pasted then is echoed by the cooked tty and dropped
            // when the TUI takes the terminal, so the spawn dies at startup.
            Harness::Muse => recent_text.contains('❯'),
            // only the composer: opencode paints boot text and a cycling
            // model footer before its input box is live, and a first prompt
            // pasted then sits in the composer unsubmitted — the spawn dies
            // confirming a turn that never starts (m70253/m70237/m70236:
            // deepseek runs idle on a footer cycling Flint before DeepSeek,
            // text parked, zero turns). the placeholder only renders once the
            // input box accepts input, so readiness needs it or a glyph.
            Harness::OpenCode => {
                recent_text.to_ascii_lowercase().contains("ask anything")
                    || recent_text.contains('❯')
                    || recent_text.contains('›')
                    || recent_text.contains('>')
            }
            Harness::Pi => {
                recent_text.contains('❯')
                    || recent_text.contains('›')
                    || recent_text.contains('>')
                    || !recent_text.is_empty()
            }
            Harness::Shell => shell_input_ready(recent_text),
            Harness::Fx | Harness::Other => !recent_text.is_empty(),
        }
    }

    /// Whether recent terminal output shows a turn already generating. agy
    /// renders `Generating...` the moment a submitted prompt starts, several
    /// seconds before the first session-log step row exists on a cold start,
    /// so the spawn and send gates accept it as turn-start evidence alongside
    /// the native user-message event.
    pub fn shows_turn_started(self, recent_text: &str) -> bool {
        match self {
            Harness::Agy => {
                recent_text.contains("Generating...")
                    || recent_text.contains("Loading...")
                    || recent_text.contains("Working...")
            }
            // drawn only once a submitted prompt reached its hooks; a slow
            // UserPromptSubmit hook holds back every other turn signal
            Harness::Claude => recent_text.contains("running UserPromptSubmit hook"),
            _ => false,
        }
    }
}

/// whether a shell session's recent output proves the shell is past its
/// initializer and accepting input. an interactive shell proves it by
/// printing its prompt; a command or script proves liveness with a
/// completed line, and its stdin buffer holds typeahead from spawn either
/// way. an unfinished line with no prompt sigil is still starting: a
/// banner typed over too early lets an initializer that reads stdin
/// consume the first prompt before the real shell exists. empty output
/// stays ready — a silent `read` waits for input from spawn.
///
/// two honest limits. an initializer banner that ends in a prompt sigil
/// is indistinguishable from a prompt, and an interactive shell with a
/// fully custom prompt (no sigil at all) never reads ready and fails
/// startup loudly. no active probe closes either gap: a newline probe
/// is consumed as stdin data by script children, and a newline-free
/// probe is echoed by the line discipline whether or not any reader
/// exists, so its echo proves nothing.
fn shell_input_ready(recent_text: &str) -> bool {
    if recent_text.is_empty() || recent_text.ends_with('\n') {
        return true;
    }
    shell_prompt_on_last_line(recent_text)
}

/// whether the unfinished last line ends in a shell prompt sigil: `$`/`#`
/// (sh/bash), `%` (zsh), `>` (fish, repls), `❯›»➜` (fancy prompts), `:`
/// (`read -p` scripts), `]` (`[work]`-style prompts). biased toward ready:
/// a missed prompt aborts startup, while an early delivery only typeaheads
/// into the stdin buffer.
fn shell_prompt_on_last_line(recent_text: &str) -> bool {
    let last = recent_text.rsplit('\n').next().unwrap_or("");
    let trimmed = last.trim_end_matches([' ', '\t', '\r']);
    trimmed.chars().last().is_some_and(|sigil| {
        matches!(
            sigil,
            '$' | '#' | '%' | '>' | '❯' | '›' | '»' | '➜' | ':' | ']'
        )
    })
}

/// Compiled markers we use for coarse state detection. The patterns are
/// matched against decoded, ANSI-stripped recent output.
pub struct Markers {
    pub tool_call: Vec<&'static str>,
    pub thinking: Vec<&'static str>,
}

impl Markers {
    pub fn for_harness(harness: Harness) -> Self {
        match harness {
            Harness::Claude => Markers {
                tool_call: vec![
                    "● Bash(",
                    "● Read(",
                    "● Write(",
                    "● Edit(",
                    "● Grep(",
                    "● Glob(",
                    "● TaskCreate",
                    "● WebFetch",
                    "● WebSearch",
                ],
                thinking: vec!["✻ ", "✺ ", "✶ ", "✳ ", "✢ ", "* Thinking"],
            },
            Harness::Codex => Markers {
                tool_call: vec!["[tool ", "running tool"],
                thinking: vec!["thinking…", "Thinking..."],
            },
            Harness::OpenCode => Markers {
                tool_call: vec!["tool", "Tool"],
                thinking: vec!["Thinking", "Working"],
            },
            // pi prints a `⠋ Working...` spinner while the model runs;
            // tool boundaries are recovered by the activity decoder, not
            // by coarse markers, so `tool_call` stays empty here.
            Harness::Pi => Markers {
                tool_call: vec![],
                thinking: vec!["Working..."],
            },
            Harness::Grok
            | Harness::Agy
            | Harness::Muse
            | Harness::Fx
            | Harness::Shell
            | Harness::Other => Markers {
                tool_call: vec![],
                thinking: vec![],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CLAUDE_TYPED_TEXT_LIMIT, Harness};

    #[test]
    fn harness_prompt_readiness_uses_the_harness_footer_or_prompt() {
        {
            // ran on agy 1.2.11 (primary-64 r45993/r46011): the bare hint paints
            // before the composer is live, the model status only once it is.
            assert!(!Harness::Agy.is_prompt_ready(
                "Welcome to the Antigravity CLI. You are currently not signed in.\n⣷  Signing in..."
            ));
            assert!(!Harness::Agy.is_prompt_ready(
            "────────────────────────────────\n>\n────────────────────────────────\n? for shortcuts\n"
        ));
            assert!(
                Harness::Agy.is_prompt_ready(
                    "? for shortcutsGemini 3.8 Flash · low\n (Google AI Ultra)\n> "
                )
            );
        }

        {
            // an initializer banner with no prompt sigil is still starting;
            // typing the first prompt over it lets a stdin-draining initializer
            // eat the prompt before the real shell exists (t-mv6v722v-10av0).
            for recent in [
                "BOOT-BANNER",
                "Downloading 50 percent",
                "price: $5",
                "TRACE...",
                "sh-5.2",
                "有点长",
            ] {
                assert!(
                    !Harness::Shell.is_prompt_ready(recent),
                    "{recent:?} must not read as an input-ready shell"
                );
            }
            // a prompt of any common shape, a completed script line, or silence
            // (a `read` waits for input from spawn) all prove input readiness.
            for recent in [
                "",
                "hi\n",
                "BOOT-BANNER\n",
                "$ ",
                "$",
                "sh-3.2$ ",
                "# ",
                "% ",
                "> ",
                "❯ ",
                "› ",
                "» ",
                "➜ ",
                "name: ",
                "[work] ",
                "-first\nsecond$ ",
                "banner\n$ ",
                // "Downloading 50%" also matches (trailing `%`): a zsh prompt
                // outranks a progress line, and an early delivery only typeaheads.
                "Downloading 50%",
            ] {
                assert!(
                    Harness::Shell.is_prompt_ready(recent),
                    "{recent:?} must read as an input-ready shell"
                );
            }
            // unknown harnesses keep the old optimistic rule.
            assert!(Harness::Other.is_prompt_ready("BOOT-BANNER"));
            assert!(!Harness::Other.is_prompt_ready(""));
        }
    }

    #[test]
    fn harness_paste_preserves_complete_and_sanitized_input() {
        {
            let long = "x".repeat(CLAUDE_TYPED_TEXT_LIMIT + 1);
            let mut expected = b"\x1b[200~".to_vec();
            expected.extend_from_slice(long.as_bytes());
            expected.extend_from_slice(b"\x1b[201~");
            assert_eq!(Harness::Claude.submitted_text_payload(&long), expected);
            let short = "x".repeat(CLAUDE_TYPED_TEXT_LIMIT);
            assert_eq!(
                Harness::Claude.submitted_text_payload(&short),
                short.into_bytes()
            );
        }

        {
            assert_eq!(
                Harness::Codex.submitted_text_payload("hi"),
                b"\x1b[200~hi\x1b[201~".to_vec()
            );
            // Claude takes ordinary typed text: no bracketed markers, paste
            // markers stripped, carriage returns normalized to newlines.
            assert_eq!(
                Harness::Claude.submitted_text_payload("\x1b[200~hi\x1b[201~"),
                b"hi".to_vec()
            );
            assert_eq!(
                Harness::Claude.submitted_text_payload("a\r\nb\rc"),
                b"a\nb\nc".to_vec()
            );
        }
    }
}
