//! Edge cases of reading and writing traces as JSON lines.

use evocation_core::*;
use serde_json::json;

fn entry(time: u64, text: &str) -> Entry {
    let event = Event::Note {
        node: NodeId(0),
        text: text.into(),
    };
    Entry {
        time: Time(time),
        event,
    }
}

#[test]
fn f64_payloads_survive_a_round_trip() {
    // Payloads are arbitrary JSON, so apps may send floats. Without serde_json's
    // `float_roundtrip` feature, parsing is approximate and the last digit can change.
    let entries = (1..10_000)
        .map(|i| Entry {
            time: Time(i),
            event: Event::Sent {
                from: Endpoint::Node(NodeId(0)),
                to: Endpoint::Node(NodeId(1)),
                payload: json!((i as f64).sqrt() * 1.1e-3),
            },
        })
        .collect();
    let trace = Trace { entries };
    // `assert!` rather than `assert_eq!`: a failure would print 10,000 entries.
    assert!(Trace::from_json_lines(&trace.to_json_lines()) == Ok(trace));
}

#[test]
fn blank_lines_are_skipped_but_still_counted() {
    let trace = Trace {
        entries: vec![entry(1, "a"), entry(2, "b")],
    };
    let mut lines = trace
        .to_json_lines()
        .lines()
        .map(String::from)
        .collect::<Vec<_>>();

    // Blank and whitespace-only lines are ignored.
    lines.insert(1, String::new());
    lines.push("   ".into());
    let text = lines.join("\n");
    assert_eq!(Trace::from_json_lines(&text), Ok(trace));

    // "not json" is the 3rd line of the text (one entry, one blank), so the error says 3.
    let text = format!("{}\n\nnot json\n", entry_line(1));
    let err = Trace::from_json_lines(&text).unwrap_err();
    assert!(err.starts_with("line 3:"), "{err}");
}

fn entry_line(time: u64) -> String {
    Trace {
        entries: vec![entry(time, "a")],
    }
    .to_json_lines()
    .trim_end()
    .to_string()
}
