//! process classification used by `scripts/fleet/watch-load.ts`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessClass {
    LegitJob,
    System,
    Harness,
    Nevertouch,
    Suspect,
}

impl ProcessClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LegitJob => "legit-job",
            Self::System => "system",
            Self::Harness => "harness",
            Self::Nevertouch => "nevertouch",
            Self::Suspect => "suspect",
        }
    }
}

impl std::fmt::Display for ProcessClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessClassification {
    pub class: ProcessClass,
    pub reason: String,
    pub killable: bool,
}

pub fn comm_base(comm: &str) -> String {
    let raw = comm.trim();
    let basename = raw.rsplit('/').next().unwrap_or(raw);
    basename.to_lowercase()
}

pub fn is_browser_base(base: &str) -> bool {
    matches!(
        base,
        "google chrome"
            | "chrome"
            | "chromium"
            | "headless_shell"
            | "safari"
            | "firefox"
            | "arc"
            | "brave"
            | "edge"
            | "microsoft edge"
            | "opera"
            | "vivaldi"
    ) || base.starts_with("google chrome")
        || base.starts_with("chrome")
        || base.starts_with("chromium")
        || base.starts_with("headless_shell")
        || base.starts_with("brave")
}

pub fn is_emulator_base(base: &str) -> bool {
    if matches!(
        base,
        "launchd_sim" | "backboardd" | "springboard" | "simmetalhost"
    ) {
        return true;
    }
    base.contains("simulator")
        || base.contains("qemu")
        || base.contains("emulator")
        || base.starts_with("virtualmachine")
        || base.starts_with("vmm")
}

pub fn is_harness_base(base: &str) -> bool {
    matches!(
        base,
        "opencode"
            | "claude"
            | "codex"
            | "muse"
            | "gemini"
            | "aider"
            | "crush"
            | "amp"
            | "cursor-agent"
            | "droid"
            | "pi-mono"
            | "openclaw"
            | "nanobot"
    )
}

pub(crate) fn is_ci_runner(base: &str) -> bool {
    matches!(
        base,
        "runner.worker" | "runner.listener" | "gitlab-runner" | "buildkite-agent"
    )
}

pub fn is_tm_control_base(base: &str) -> bool {
    matches!(base, "tm" | "tm-agent" | "team-machine")
}

pub fn is_script_runtime_base(base: &str) -> bool {
    matches!(
        base,
        "node" | "bun" | "deno" | "npx" | "pnpm" | "yarn" | "npm"
    )
}

pub fn is_python_base(base: &str) -> bool {
    base == "python"
        || base == "python3"
        || base == "pypy"
        || base == "pypy3"
        || base.starts_with("python3.")
}

pub fn is_direct_test_runner_base(base: &str) -> bool {
    matches!(
        base,
        "vitest" | "jest" | "pytest" | "mocha" | "ava" | "playwright" | "ctest"
    )
}

pub fn is_python_test_runner(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    for (i, &w) in words.iter().enumerate().skip(1) {
        if w == "pytest" || w == "unittest" {
            return true;
        }
        if w == "-m"
            && words
                .get(i + 1)
                .is_some_and(|&s| s == "pytest" || s == "unittest" || s == "test")
        {
            return true;
        }
        if w.starts_with("-mpytest") || w.starts_with("-munittest") || w.starts_with("-mtest") {
            return true;
        }
    }
    false
}

/// skips leading flags so `--unstable` does not mask the subcommand
pub fn is_deno_test_runner(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    for &w in words.iter().skip(1) {
        if w.starts_with('-') {
            continue;
        }
        return w == "test" || w == "check";
    }
    false
}

/// node and bun options whose value is the next word (`--opt value`), not a script
pub const JS_RUNTIME_VALUE_OPTIONS: &[&str] = &[
    "-C",
    "-r",
    "-F",
    "--allow-fs-read",
    "--allow-fs-write",
    "--build-snapshot-config",
    "--conditions",
    "--cpu-prof-dir",
    "--cpu-prof-interval",
    "--cpu-prof-name",
    "--cwd",
    "--diagnostic-dir",
    "--disable-proto",
    "--disable-warning",
    "--dns-result-order",
    "--elide-lines",
    "--env-file",
    "--env-file-if-exists",
    "--experimental-config-file",
    "--experimental-loader",
    "--experimental-sea-config",
    "--experimental-test-isolation",
    "--filter",
    "--heap-prof-dir",
    "--heap-prof-interval",
    "--heap-prof-name",
    "--heapsnapshot-near-heap-limit",
    "--heapsnapshot-signal",
    "--icu-data-dir",
    "--import",
    "--input-type",
    "--inspect-publish-uid",
    "--install",
    "--loader",
    "--localstorage-file",
    "--max-http-header-size",
    "--network-family-autoselection-attempt-timeout",
    "--open",
    "--preload",
    "--redirect-warnings",
    "--report-dir",
    "--report-directory",
    "--report-filename",
    "--report-signal",
    "--require",
    "--run",
    "--secure-heap",
    "--secure-heap-min",
    "--shell",
    "--snapshot-blob",
    "--test-concurrency",
    "--test-coverage-branches",
    "--test-coverage-exclude",
    "--test-coverage-functions",
    "--test-coverage-include",
    "--test-coverage-lines",
    "--test-global-setup",
    "--test-isolation",
    "--test-name-pattern",
    "--test-reporter",
    "--test-reporter-destination",
    "--test-shard",
    "--test-skip-pattern",
    "--test-timeout",
    "--title",
    "--tls-cipher-list",
    "--tls-keylog",
    "--trace-event-categories",
    "--trace-event-file-pattern",
    "--trace-require-module",
    "--unhandled-rejections",
    "--use-largepages",
    "--v8-pool-size",
    "--watch-path",
];

pub fn is_js_or_pkg_test_runner(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let mut idx = 1;
    while idx < words.len() && words[idx].starts_with('-') {
        if matches!(words[idx], "--" | "--run") {
            idx += 1;
            break;
        }
        if words[idx] == "--test" {
            return true;
        }
        idx += if JS_RUNTIME_VALUE_OPTIONS.contains(&words[idx]) {
            2
        } else {
            1
        };
    }
    if idx >= words.len() {
        return false;
    }
    let mut sub = words[idx];
    if sub == "run" || sub == "exec" || sub == "x" {
        idx += 1;
        while idx < words.len() && words[idx].starts_with('-') {
            idx += 1;
        }
        if idx >= words.len() {
            return false;
        }
        sub = words[idx];
    }

    if matches!(
        sub,
        "vitest" | "jest" | "mocha" | "ava" | "playwright" | "pytest" | "ctest" | "test" | "check"
    ) {
        return true;
    }
    if sub.starts_with("test:")
        || sub.starts_with("test-")
        || sub.starts_with("check:")
        || sub.starts_with("check-")
    {
        return true;
    }
    if sub.ends_with("/vitest")
        || sub.ends_with("/vitest.mjs")
        || sub.ends_with("/jest")
        || sub.ends_with("/jest.js")
        || sub.ends_with("/mocha")
        || sub.ends_with("/mocha.js")
        || sub.contains("/node_modules/vitest/")
        || sub.contains("/node_modules/jest/")
    {
        return true;
    }
    false
}

pub fn is_cargo_test_runner(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    for &w in words.iter().skip(1) {
        if w.starts_with('+') || w.starts_with('-') {
            continue;
        }
        return w == "test" || w == "nextest" || w == "bench";
    }
    false
}

/// standalone `cargo test` stays under compiler when active; `nextest` or `+toolchain test` counts as test_runner
pub fn is_cargo_test_exempt_from_compiler(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    if words
        .iter()
        .any(|&w| w == "nextest" || w.starts_with("nextest"))
    {
        return true;
    }
    if words.iter().any(|&w| w.starts_with('+')) && words.contains(&"test") {
        return true;
    }
    false
}

pub fn is_go_test_runner(args: &str) -> bool {
    let words: Vec<&str> = args.split_whitespace().collect();
    for &w in words.iter().skip(1) {
        if w.starts_with('-') {
            continue;
        }
        return w == "test";
    }
    false
}

pub fn classify(
    comm: &str,
    args: &str,
    uid: u32,
    sim_ancestor: bool,
    tm_ancestor: bool,
    interactive_ancestor: bool,
    ancestor_comms: &[String],
) -> ProcessClassification {
    let base = comm_base(comm);
    let ci_job = ancestor_comms
        .iter()
        .any(|comm| is_ci_runner(&comm_base(comm)));

    // sim-hosted apps have ordinary comm names under a launchd_sim ancestor
    if sim_ancestor {
        return ProcessClassification {
            class: ProcessClass::Suspect,
            reason: "simulator runtime (launchd_sim ancestor)".to_string(),
            killable: false,
        };
    }
    if is_emulator_base(&base) {
        return ProcessClassification {
            class: ProcessClass::Suspect,
            reason: "simulator/emulator runtime".to_string(),
            killable: false,
        };
    }

    // uid-0 (including sudo under a session tree) is always a system daemon
    if uid == 0 {
        return ProcessClassification {
            class: ProcessClass::System,
            reason: "uid-0 daemon".to_string(),
            killable: false,
        };
    }

    if tm_ancestor || is_harness_base(&base) {
        let actual_harness = is_harness_base(&base)
            || ancestor_comms
                .iter()
                .any(|comm| is_harness_base(&comm_base(comm)));
        return ProcessClassification {
            class: ProcessClass::Harness,
            reason: if actual_harness {
                "agent harness burning CPU"
            } else {
                "tm wrapper descendant"
            }
            .to_string(),
            killable: false,
        };
    }

    if matches!(
        base.as_str(),
        "kernel_task"
            | "launchd"
            | "tm"
            | "team-machine"
            | "windowserver"
            | "mds"
            | "mds_stores"
            | "logd"
            | "syslogd"
            | "configd"
            | "diskarbitrationd"
            | "hidd"
            | "coreaudiod"
            | "audiomxd"
            | "assetsd"
            | "photoanalysisd"
            | "mediaanalysisd"
            | "photolibraryd"
            | "bird"
            | "cloudd"
            | "nsurlsessiond"
    ) || base.starts_with("mdworker")
        || base.starts_with("mdimport")
    {
        return ProcessClassification {
            class: ProcessClass::System,
            reason: base,
            killable: false,
        };
    }

    if matches!(
        base.as_str(),
        "loginwindow"
            | "finder"
            | "dock"
            | "systemuiserver"
            | "controlcenter"
            | "notificationcenter"
            | "touchbarserver"
    ) || base.starts_with("screenshot")
    {
        return ProcessClassification {
            class: ProcessClass::Nevertouch,
            reason: "window system".to_string(),
            killable: false,
        };
    }

    if matches!(
        base.as_str(),
        "terminal"
            | "iterm2"
            | "ghostty"
            | "alacritty"
            | "kitty"
            | "wezterm"
            | "vscode"
            | "code"
            | "zed"
            | "xcode"
            | "cursor"
    ) || base.starts_with("sublime")
    {
        return ProcessClassification {
            class: ProcessClass::Nevertouch,
            reason: format!("interactive app ({base})"),
            killable: false,
        };
    }

    if matches!(
        base.as_str(),
        "safaridriver" | "chromedriver" | "geckodriver" | "msedgedriver" | "cua-driver"
    ) {
        return ProcessClassification {
            class: ProcessClass::Suspect,
            reason: "ui-automation driver".to_string(),
            killable: true,
        };
    }

    if is_browser_base(&base) {
        if args.contains("--headless")
            || args.contains("--remote-debugging-port")
            || args.contains("playwright")
            || args.contains("puppeteer")
            || args.contains("cua-driver")
        {
            if !ci_job {
                return ProcessClassification {
                    class: ProcessClass::Suspect,
                    reason: "headless browser (capture-shaped)".to_string(),
                    killable: false,
                };
            }
        } else {
            return ProcessClassification {
                class: ProcessClass::Nevertouch,
                reason: "headful browser, presumably user-owned".to_string(),
                killable: false,
            };
        }
    }

    let trimmed_args = args.trim_start();
    if trimmed_args.starts_with("/System/")
        || trimmed_args.starts_with("/usr/libexec/")
        || trimmed_args.starts_with("/usr/sbin/")
        || trimmed_args.starts_with("/Library/Apple/")
    {
        return ProcessClassification {
            class: ProcessClass::System,
            reason: format!("macOS daemon ({base})"),
            killable: false,
        };
    }

    if ci_job {
        return ProcessClassification {
            class: ProcessClass::LegitJob,
            reason: "CI runner ancestor".to_string(),
            killable: false,
        };
    }

    if matches!(
        base.as_str(),
        "cc1"
            | "cc1plus"
            | "clang"
            | "clang++"
            | "swiftc"
            | "swift-frontend"
            | "swift"
            | "rustc"
            | "cargo"
            | "rustdoc"
            | "go"
            | "gcc"
            | "g++"
            | "ld"
            | "lld"
            | "ar"
            | "as"
            | "cmake"
            | "ninja"
            | "wasm-opt"
            | "esbuild"
            | "tsc"
            | "make"
            | "gmake"
            | "bazel"
            | "buck2"
            | "sccache"
            | "ccache"
            | "dwarfdump"
            | "dsymutil"
            | "strip"
            | "codesign"
            | "altool"
            | "notarytool"
            | "ibtool"
            | "actool"
            | "xcodebuild"
            | "agvtool"
            | "ffmpeg"
            | "ffprobe"
            | "handbrakecli"
            | "dotnet"
            | "git"
            | "git-lfs"
            | "gh"
            | "rg"
            | "grep"
            | "find"
            | "fd"
            | "tar"
            | "rsync"
            | "7z"
            | "zip"
            | "unzip"
            | "gzip"
            | "bzip2"
            | "xz"
            | "zstd"
            | "brew"
            | "mas"
            | "softwareupdate"
            | "installer"
            | "pkgbuild"
            | "productbuild"
    ) || is_ci_runner(&base)
        || base.starts_with("ld64")
        || base.starts_with("xctest")
        || base.starts_with("instruments")
    {
        return ProcessClassification {
            class: ProcessClass::LegitJob,
            reason: base,
            killable: false,
        };
    }

    if args.contains("pytest")
        || args.contains("jest")
        || args.contains("vitest")
        || args.contains("mocha")
        || args.contains("rspec")
        || args.contains("gotest")
        || args.contains("cargo test")
        || args.contains("go test")
        || args.contains("bun test")
        || args.contains("detox")
        || args.contains("maestro")
        || args.contains("playwright test")
        || args.contains("tsc ")
        || args.contains("esbuild")
        || args.contains("vite ")
        || args.contains("webpack")
        || args.contains("rollup")
        || args.contains("metro")
        || args.contains("tsup")
        || args.contains("ffmpeg")
        || args.contains("ts-node")
        || args.contains("tsx ")
    {
        return ProcessClassification {
            class: ProcessClass::LegitJob,
            reason: "test/build-shaped args".to_string(),
            killable: false,
        };
    }

    if args.contains("release.ts")
        || args.contains("scripts/release")
        || args.contains("bun release")
        || args.trim_end().ends_with("release.sh")
    {
        return ProcessClassification {
            class: ProcessClass::Suspect,
            reason: "long-running release script".to_string(),
            killable: true,
        };
    }

    if interactive_ancestor {
        return ProcessClassification {
            class: ProcessClass::Nevertouch,
            reason: "interactive terminal session".to_string(),
            killable: false,
        };
    }

    ProcessClassification {
        class: ProcessClass::Suspect,
        reason: "no legit/system/interactive match".to_string(),
        killable: true,
    }
}

pub fn is_heavy_job(
    comm: &str,
    args: &str,
    sim_ancestor: bool,
    configured_classes: &[String],
) -> Option<&'static str> {
    let base = comm_base(comm);

    // tm control wrappers are not jobs; spawned children classify on their own comm
    if is_tm_control_base(&base) {
        return None;
    }

    // simulator ancestry is exclusive; passing the class in both positions blocks blank-token matches
    if sim_ancestor || is_emulator_base(&base) {
        return matches_class("simulator", "simulator", configured_classes).then_some("simulator");
    }

    if (matches!(
        base.as_str(),
        "xcodebuild" | "ibtool" | "actool" | "agvtool"
    ) || base.starts_with("xctest"))
        && matches_class("xcodebuild", &base, configured_classes)
    {
        return Some("xcodebuild");
    }

    let is_cargo_test_exempt = base == "cargo" && is_cargo_test_exempt_from_compiler(args);
    if (matches!(
        base.as_str(),
        "rustc"
            | "cargo"
            | "clang"
            | "clang++"
            | "swiftc"
            | "swift-frontend"
            | "swift"
            | "rustdoc"
            | "go"
            | "gcc"
            | "g++"
            | "cc1"
            | "cc1plus"
            | "ld"
            | "lld"
            | "cmake"
            | "ninja"
            | "wasm-opt"
            | "esbuild"
            | "tsc"
            | "make"
            | "gmake"
            | "bazel"
            | "buck2"
            | "sccache"
            | "ccache"
    ) || base.starts_with("ld64"))
        && (!is_cargo_test_exempt)
        && matches_class("compiler", &base, configured_classes)
    {
        return Some("compiler");
    }

    // caller checks ownership; cli launchers also run browsers directly
    let is_playwright_test_runner =
        (is_script_runtime_base(&base) || is_python_base(&base) || base == "playwright")
            && args.contains("playwright test");

    if ((is_browser_base(&base) && (args.contains("playwright") || args.contains("puppeteer")))
        || is_playwright_test_runner
        || base.starts_with("electron"))
        && (matches_class("playwright", &base, configured_classes)
            || matches_class("browser_test", &base, configured_classes))
    {
        return Some("playwright");
    }

    if matches!(base.as_str(), "ffmpeg" | "ffprobe" | "handbrakecli")
        && matches_class("ffmpeg", &base, configured_classes)
    {
        return Some("ffmpeg");
    }

    let is_test_runner = if is_direct_test_runner_base(&base) {
        true
    } else if base == "deno" {
        is_deno_test_runner(args)
    } else if matches!(
        base.as_str(),
        "node" | "bun" | "npx" | "pnpm" | "yarn" | "npm"
    ) {
        is_js_or_pkg_test_runner(args)
    } else if is_python_base(&base) {
        is_python_test_runner(args)
    } else if base == "cargo" {
        is_cargo_test_runner(args)
    } else if base == "go" {
        is_go_test_runner(args)
    } else {
        false
    };

    if is_test_runner
        && (matches_class("test_runner", &base, configured_classes)
            || matches_class("bun", &base, configured_classes))
    {
        return Some("test_runner");
    }

    None
}

fn matches_class(kind: &str, base: &str, configured_classes: &[String]) -> bool {
    if configured_classes.is_empty() {
        return true;
    }
    configured_classes.iter().any(|c| {
        let c_lower = c.to_lowercase();
        c_lower == kind
            || c_lower == base
            || (c_lower == "compilers" && kind == "compiler")
            || (c_lower == "simulators" && kind == "simulator")
            || (c_lower == "test_runners" && kind == "test_runner")
            || (c_lower == "tests" && kind == "test_runner")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_classification_preserves_protected_targets() {
        {
            for ancestor in [
                "/opt/actions/bin/Runner.Worker",
                "Runner.Listener",
                "gitlab-runner",
                "buildkite-agent",
            ] {
                for comm in ["chrome-headless", "Google Chrome for Testing"] {
                    let result = classify(
                        comm,
                        "chrome --headless",
                        1000,
                        false,
                        false,
                        false,
                        &[ancestor.into()],
                    );
                    assert_eq!(result.class, ProcessClass::LegitJob, "{comm}: {ancestor}");
                    assert!(!result.killable);
                }
            }
            for ancestors in [vec![], vec!["node --name=Runner.Worker".into()]] {
                assert_eq!(
                    classify(
                        "chrome-headless",
                        "chrome --headless",
                        1000,
                        false,
                        false,
                        false,
                        &ancestors
                    )
                    .class,
                    ProcessClass::Suspect
                );
            }
        }

        {
            let ancestors = vec!["Runner.Worker".into()];
            for (comm, args, uid, simulator, tm, expected) in [
                (
                    "chrome-headless",
                    "chrome --headless",
                    0,
                    false,
                    false,
                    ProcessClass::System,
                ),
                (
                    "chrome-headless",
                    "chrome --headless",
                    1000,
                    true,
                    false,
                    ProcessClass::Suspect,
                ),
                (
                    "chrome-headless",
                    "chrome --headless",
                    1000,
                    false,
                    true,
                    ProcessClass::Harness,
                ),
                (
                    "Google Chrome",
                    "chrome",
                    1000,
                    false,
                    false,
                    ProcessClass::Nevertouch,
                ),
            ] {
                let result = classify(comm, args, uid, simulator, tm, false, &ancestors);
                assert_eq!(result.class, expected);
                assert!(!result.killable);
            }
        }

        {
            let res = classify(
                "rustc",
                "rustc --crate-name rootbuild",
                0,
                false,
                true,
                false,
                &[],
            );
            assert_eq!(res.class, ProcessClass::System);
            assert!(!res.killable);
        }
    }

    #[test]
    fn cli_and_installed_app_are_not_browser_jobs() {
        assert_eq!(
            is_heavy_job(
                "desktop-app",
                "/Applications/DesktopApp.app/Contents/MacOS/DesktopApp",
                false,
                &[]
            ),
            None
        );
        assert_eq!(
            is_heavy_job("desktop-app", "desktop-app open", false, &[]),
            None
        );
    }
}
