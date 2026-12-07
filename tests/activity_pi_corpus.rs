//! synthetic terminal bytes pass through the parser and persisted activity protocol.

use team_machine::activity::{Activity, ActivitySink, PiPtyParser, ToolStatus};
use team_machine::events::{Event, EventLog, read_all};

#[test]
fn synthetic_pi_cast_decodes_tools_question_and_answer() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("events.jsonl");
    let mut parser = PiPtyParser::new(ActivitySink::new(EventLog::create(path.clone()).unwrap()));
    let cast = include_str!("fixtures/pi/synthetic-1/activity.cast");
    for line in cast.lines().skip(1) {
        let event: (f64, String, String) = serde_json::from_str(line).unwrap();
        parser.feed(event.2.as_bytes());
    }
    parser.finish();
    let rows: Vec<_> = read_all(&path)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event {
            Event::Activity { activity, .. } => Some(activity),
            _ => None,
        })
        .collect();
    let tools: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Activity::ToolCall {
                tool,
                args_preview,
                status,
                ..
            } => Some((tool.as_str(), args_preview.as_str(), *status)),
            _ => None,
        })
        .collect();
    let expected: Vec<_> = [
        ("read", "/tmp/demo/README.md"),
        ("edit", "/tmp/demo/app.js"),
        ("grep", "/alpha/ in /tmp/demo"),
        ("bash", "node /tmp/demo/check.js"),
        ("bash", "node /tmp/demo/fixed.js"),
    ]
    .into_iter()
    .flat_map(|(tool, args)| {
        [
            (tool, args, ToolStatus::Running),
            (tool, args, ToolStatus::Done),
        ]
    })
    .collect();
    assert_eq!(tools, expected);
    assert!(rows.iter().any(|row| matches!(row, Activity::Question { prompt, .. } if prompt == "Should we choose alpha or beta?")));
    assert!(rows.iter().any(
        |row| matches!(row, Activity::AssistantMessage { text, .. } if text.contains("DONE_DEMO"))
    ));
}
