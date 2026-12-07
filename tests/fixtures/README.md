# Synthetic harness fixtures

Committed PTY fixtures contain hand-authored demo content only. Keep recorded
sessions outside this repository, including throwaway sessions that can still
capture local paths, login details or unrelated terminal output.

The small asciinema v2 files under `<harness>/synthetic-1/` exercise ANSI redraw,
chrome filtering and pi tool/question decoding. The shell smoke fixture supplies
a minimal asciinema example. All committed test snapshots and terminal examples
are plain text in Git so their full contents are reviewable without fetching
LFS objects. Matching metadata records terminal dimensions and synthetic origin.

Run the existing focused checks with:

```sh
scripts/build/cargo.ts test --test harness_fixture_integration cast_
scripts/build/cargo.ts test --lib synthetic_casts_preserve_content_and_strip_chrome
scripts/build/cargo.ts test --test activity_pi_corpus
```

`terminal/alt_screen_sgr_osc.json` is an escaped-byte fixture for attach replay,
including strikethrough and OSC 8 hyperlinks. Other directories contain small
protocol examples for their respective parsers.
