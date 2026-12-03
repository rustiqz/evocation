//! `evocation tui`: a terminal viewer that steps through one run's trace.
//!
//! The scenario is run once, through `AppSpec.run`, before the viewer opens.
//! Stepping only moves a cursor over the finished trace: nothing is simulated
//! again. Everything shown at the cursor (the node table included) is rebuilt
//! from the trace entries up to it, the same way the web playground does.
//!
//! The drawing and the key handling are plain functions over [`Viewer`], so the
//! tests render into ratatui's `TestBackend` and press keys without a terminal.

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use evocation_core::{Endpoint, Entry, Event, Outcome, RunReport, Time};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, List, ListItem, Paragraph, Row, Table};
use serde_json::Value;

/// One finished run, and where the cursor is in its trace.
pub struct Viewer {
    /// "lock-service (buggy), seed 11" or "..., file f.json".
    title: String,
    nodes: u32,
    outcome: Outcome,
    entries: Vec<Entry>,
    cursor: usize,
    /// Timeline rows that fit on screen, from the last draw (for PgUp/PgDn).
    page: usize,
    /// While typing a time after `t`: the text typed so far.
    input: Option<String>,
    /// A one-line note for the help bar ("no violation in this run").
    note: Option<String>,
}

/// What a node looks like at the cursor.
#[derive(Clone, Default)]
struct NodeView {
    down: bool,
    paused: bool,
    /// Its latest `State` snapshot, if any since it last started.
    state: Option<Value>,
}

/// State fields shown in the node table, in this order, when present:
/// Raft's term, log length and commit index, the lock coordinator's holder and
/// token, the resource's highest token, a locker's phase.
const FIELDS: [&str; 7] = [
    "term", "log", "commit", "holder", "token", "highest", "phase",
];

/// Terminal colours live here so the viewer stays coherent on 256-colour terminals.
/// When NO_COLOR is present, every style is plain.
#[derive(Clone, Copy)]
struct Theme {
    accent: Style,
    secondary: Style,
    muted: Style,
    violation: Style,
    passed: Style,
    warning: Style,
    selected: Style,
    crashed: Style,
    paused: Style,
    heading: Style,
}

impl Theme {
    fn current() -> Self {
        Self::new(std::env::var_os("NO_COLOR").is_none())
    }

    fn new(colour: bool) -> Self {
        if !colour {
            return Self {
                accent: Style::default(),
                secondary: Style::default(),
                muted: Style::default(),
                violation: Style::default(),
                passed: Style::default(),
                warning: Style::default(),
                selected: Style::default(),
                crashed: Style::default(),
                paused: Style::default(),
                heading: Style::default(),
            };
        }
        Self {
            accent: Style::default()
                .fg(Color::Indexed(208))
                .add_modifier(Modifier::BOLD),
            secondary: Style::default().fg(Color::Indexed(97)),
            muted: Style::default().fg(Color::Indexed(244)),
            violation: Style::default()
                .fg(Color::Indexed(231))
                .bg(Color::Indexed(160))
                .add_modifier(Modifier::BOLD),
            passed: Style::default()
                .fg(Color::Indexed(16))
                .bg(Color::Indexed(34))
                .add_modifier(Modifier::BOLD),
            warning: Style::default()
                .fg(Color::Indexed(16))
                .bg(Color::Indexed(178))
                .add_modifier(Modifier::BOLD),
            selected: Style::default()
                .fg(Color::Indexed(231))
                .bg(Color::Indexed(97)),
            crashed: Style::default().fg(Color::Indexed(160)),
            paused: Style::default().fg(Color::Indexed(178)),
            heading: Style::default().add_modifier(Modifier::BOLD),
        }
    }
}

impl Viewer {
    /// `scenario_json` gives the node count; the report is the one run.
    pub fn new(title: String, scenario_json: &str, report: RunReport) -> Result<Viewer, String> {
        let scenario: Value =
            serde_json::from_str(scenario_json).map_err(|e| format!("bad scenario: {e}"))?;
        let nodes = scenario["nodes"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("bad scenario: no node count")?;
        if report.trace.entries.is_empty() {
            return Err("the run produced an empty trace".into());
        }
        Ok(Viewer {
            title,
            nodes,
            outcome: report.outcome,
            entries: report.trace.entries,
            cursor: 0,
            page: 20,
            input: None,
            note: None,
        })
    }

    fn last(&self) -> usize {
        self.entries.len() - 1
    }

    fn select(&mut self, index: usize) {
        self.cursor = index.min(self.last());
    }

    /// The trace index of the violation, if the run ended in one.
    fn violation_index(&self) -> Option<usize> {
        match self.outcome {
            Outcome::Violation { event_index, .. } => Some(event_index.min(self.last())),
            _ => None,
        }
    }

    /// The first entry at or after `time`, or the last one if there is none.
    fn index_at(&self, time: Time) -> usize {
        self.entries
            .iter()
            .position(|e| e.time >= time)
            .unwrap_or(self.last())
    }

    /// Handle one key press. Returns `true` when the viewer should close.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return true;
        }
        if let Some(text) = &mut self.input {
            match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() || c == '.' => text.push(c),
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let text = self.input.take().unwrap_or_default();
                    match parse_ms(&text) {
                        Some(time) => {
                            self.select(self.index_at(time));
                            self.note = None;
                        }
                        None => self.note = Some(format!("not a time in ms: '{text}'")),
                    }
                }
                _ => {}
            }
            return false;
        }
        self.note = None;
        let page = self.page.max(1);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Down | KeyCode::Char('j') => self.select(self.cursor + 1),
            KeyCode::Up | KeyCode::Char('k') => self.select(self.cursor.saturating_sub(1)),
            KeyCode::PageDown => self.select(self.cursor + page),
            KeyCode::PageUp => self.select(self.cursor.saturating_sub(page)),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(self.last()),
            KeyCode::Char('v') => match self.violation_index() {
                Some(index) => self.select(index),
                None => self.note = Some("no violation in this run".into()),
            },
            KeyCode::Char('t') => self.input = Some(String::new()),
            _ => {}
        }
        false
    }

    /// Every node as of the cursor, rebuilt from the trace (never simulated).
    fn node_views(&self) -> Vec<NodeView> {
        let mut nodes = vec![NodeView::default(); self.nodes as usize];
        for entry in &self.entries[..=self.cursor] {
            let (node, change): (u32, fn(&mut NodeView, &Event)) = match &entry.event {
                Event::State { node, .. } => (node.0, |v, e| {
                    if let Event::State { state, .. } = e {
                        v.state = Some(state.clone());
                    }
                }),
                Event::Crash { node } => (node.0, |v, _| {
                    *v = NodeView {
                        down: true,
                        ..NodeView::default()
                    }
                }),
                Event::Restart { node } => (node.0, |v, _| v.down = false),
                Event::Pause { node } => (node.0, |v, _| v.paused = true),
                Event::Resume { node } => (node.0, |v, _| v.paused = false),
                _ => continue,
            };
            if let Some(view) = nodes.get_mut(node as usize) {
                change(view, &entry.event);
            }
        }
        nodes
    }

    /// Draw the whole screen: header, timeline, node table, help line.
    pub fn draw(&mut self, frame: &mut Frame) {
        let [header, body, help] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)])
                .areas(body);
        self.draw_header(frame, header);
        self.draw_timeline(frame, left);
        self.draw_nodes(frame, right);
        self.draw_help(frame, help);
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let theme = Theme::current();
        let (banner, style) = match &self.outcome {
            Outcome::Violation {
                invariant,
                time,
                message,
                ..
            } => (
                format!(" VIOLATION of {invariant} at {}: {message}", seconds(*time)),
                theme.violation,
            ),
            Outcome::Completed => (" passed: no invariant violated".to_string(), theme.passed),
            Outcome::EventLimit => (
                " hit the event limit (a livelock?), counted as a failure".to_string(),
                theme.warning,
            ),
        };
        let at = &self.entries[self.cursor];
        let lines = vec![
            Line::from(vec![
                Span::styled("☾ evocation", theme.accent),
                Span::raw("  "),
                Span::styled(self.title.clone(), theme.heading),
            ]),
            Line::from(Span::styled(banner, style)),
            Line::from(Span::styled(
                format!(
                    "event {} of {} at {}",
                    self.cursor,
                    self.last(),
                    seconds(at.time)
                ),
                theme.muted,
            )),
        ];
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_timeline(&mut self, frame: &mut Frame, area: Rect) {
        let theme = Theme::current();
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme.secondary)
            .title_style(theme.accent)
            .title(" Timeline ");
        let rows = block.inner(area).height as usize;
        self.page = rows.max(1);
        // Keep the cursor about a third of the way down.
        let start = self
            .cursor
            .saturating_sub(rows / 3)
            .min(self.entries.len().saturating_sub(rows));
        let violation = self.violation_index();
        let items: Vec<ListItem> = self
            .entries
            .iter()
            .enumerate()
            .skip(start)
            .take(rows)
            .map(|(i, entry)| {
                let text = format!(
                    "{:>6} {:>11}  {}",
                    i,
                    seconds(entry.time),
                    describe(&entry.event)
                );
                let mut style = Style::default();
                if Some(i) == violation {
                    style = theme.crashed.add_modifier(Modifier::BOLD);
                }
                if i == self.cursor {
                    style = theme.selected;
                }
                ListItem::new(text).style(style)
            })
            .collect();
        frame.render_widget(List::new(items).block(block), area);
    }

    fn draw_nodes(&self, frame: &mut Frame, area: Rect) {
        let theme = Theme::current();
        let rows = self.node_views().into_iter().enumerate().map(|(id, v)| {
            let status = if v.down {
                "crashed"
            } else if v.paused {
                "paused"
            } else {
                "up"
            };
            let state = v.state.as_ref();
            let role = state
                .and_then(|s| s["role"].as_str())
                .unwrap_or("")
                .to_string();
            let fields = state.map(fields_of).unwrap_or_default();
            let style = match status {
                "crashed" => theme.crashed,
                "paused" => theme.paused,
                _ => Style::default(),
            };
            Row::new(vec![
                Cell::from(format!("n{id}")),
                Cell::from(status),
                Cell::from(role),
                Cell::from(fields),
            ])
            .style(style)
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(4),
                Constraint::Length(8),
                Constraint::Length(12),
                Constraint::Min(10),
            ],
        )
        .header(Row::new(vec!["node", "status", "role", "state"]).style(theme.heading))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.secondary)
                .title_style(theme.accent)
                .title(" Nodes "),
        );
        frame.render_widget(table, area);
    }

    fn draw_help(&self, frame: &mut Frame, area: Rect) {
        let text = match (&self.input, &self.note) {
            (Some(typed), _) => {
                format!(" jump to time (ms): {typed}_   Enter: jump   Esc: cancel")
            }
            (None, Some(note)) => format!(" {note}"),
            (None, None) => " up/down j/k: event   PgUp/PgDn: page   Home/End   \
                              v: violation   t: time (ms)   q: quit"
                .to_string(),
        };
        let theme = Theme::current();
        frame.render_widget(Paragraph::new(text).style(theme.secondary), area);
    }
}

/// Open the terminal, show the viewer until `q`, and restore the terminal.
/// `ratatui::try_init` also installs a panic hook that restores the terminal
/// before the panic message is printed.
pub fn show(mut viewer: Viewer) -> Result<(), String> {
    let mut terminal = ratatui::try_init().map_err(|e| format!("cannot open the terminal: {e}"))?;
    let result = (|| -> std::io::Result<()> {
        loop {
            terminal.draw(|frame| viewer.draw(frame))?;
            if let TermEvent::Key(key) = event::read()?
                && viewer.handle_key(key)
            {
                return Ok(());
            }
        }
    })();
    ratatui::restore();
    result.map_err(|e| format!("terminal error: {e}"))
}

/// "1129" or "1129.5" (milliseconds) as virtual time, exactly: no floats.
fn parse_ms(text: &str) -> Option<Time> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || frac.len() > 3
        || !(whole.bytes().chain(frac.bytes())).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let us_frac: u64 = format!("{frac:0<3}").parse().ok()?;
    let ms: u64 = whole.parse().ok()?;
    Some(Time(ms.checked_mul(1000)?.checked_add(us_frac)?))
}

/// Virtual time in seconds, to the microsecond, as the CLI prints it.
fn seconds(t: Time) -> String {
    format!("{}.{:06} s", t.0 / 1_000_000, t.0 % 1_000_000)
}

/// The table's state column: the interesting fields of a snapshot.
fn fields_of(state: &Value) -> String {
    FIELDS
        .iter()
        .filter_map(|&key| match &state[key] {
            Value::Null => None,
            Value::String(s) => Some(format!("{key} {s}")),
            v => Some(format!("{key} {v}")),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn endpoint(e: &Endpoint) -> String {
    match e {
        Endpoint::Node(n) => format!("n{}", n.0),
        Endpoint::Client(c) => format!("c{}", c.0),
    }
}

/// One trace event as one line of text (the same wording as the web page).
fn describe(event: &Event) -> String {
    let n = |node: &evocation_core::NodeId| format!("n{}", node.0);
    match event {
        Event::Start { node } => format!("{} starts", n(node)),
        Event::Sent { from, to, payload } => {
            format!("{} -> {} sent {payload}", endpoint(from), endpoint(to))
        }
        Event::Delivered { from, to, payload } => {
            format!("{} -> {} delivered {payload}", endpoint(from), endpoint(to))
        }
        Event::Dropped { from, to, reason } => {
            format!(
                "{} -> {} dropped ({reason:?})",
                endpoint(from),
                endpoint(to)
            )
        }
        Event::Duplicated { from, to } => {
            format!("{} -> {} duplicated", endpoint(from), endpoint(to))
        }
        Event::Invoke { id, node, request } => {
            format!("client op {} -> {}: {request}", id.op, n(node))
        }
        Event::Return { id, response } => format!("client op {} returns {response}", id.op),
        Event::TimerSet {
            node,
            id,
            after,
            timer,
        } => format!(
            "{} sets timer {} for {}: {timer}",
            n(node),
            id.0,
            seconds(Time(after.0))
        ),
        Event::TimerCancelled { node, id } => format!("{} cancels timer {}", n(node), id.0),
        Event::TimerFired { node, id } => format!("{} timer {} fires", n(node), id.0),
        Event::Crash { node } => format!("{} CRASHES", n(node)),
        Event::CrashLost { node, kept, lost } => {
            format!("{} loses {lost} unsynced disk ops (kept {kept})", n(node))
        }
        Event::DiskWiped { node } => format!("{} DISK WIPED", n(node)),
        Event::DiskSnapshot { node } => format!("{} disk snapshot taken", n(node)),
        Event::DiskRolledBack { node } => {
            format!("{} DISK ROLLED BACK to its snapshot", n(node))
        }
        Event::Restart { node } => format!("{} restarts", n(node)),
        Event::Pause { node } => format!("{} is PAUSED", n(node)),
        Event::Resume { node } => format!("{} resumes", n(node)),
        Event::Partition { links } => format!("partition: {} links cut", links.len()),
        Event::Heal { links } => format!("heal: {} links restored", links.len()),
        Event::ClockSkew {
            node,
            jump_us,
            rate_ppm,
        } => format!("{} clock jumps {jump_us} us, rate {rate_ppm} ppm", n(node)),
        Event::NetChanged { config } => format!(
            "network now: delay {}-{} us, drop {} ppm, dup {} ppm",
            config.delay_min.0, config.delay_max.0, config.drop_ppm, config.dup_ppm
        ),
        Event::DiskChange {
            node, op, key, len, ..
        } => format!("{} disk {op} {key} ({len} bytes)", n(node)),
        Event::Fsync { node } => format!("{} fsync", n(node)),
        Event::FsyncLied { node, unsaved } => {
            format!("{} fsync LIED: {unsaved} disk ops still unsaved", n(node))
        }
        Event::LyingDiskStart { node } => {
            format!("{} disk starts LYING (fsync saves nothing)", n(node))
        }
        Event::LyingDiskEnd { node } => format!("{} disk is honest again", n(node)),
        Event::SlowStart { node, factor } => {
            format!(
                "{} turns SLOW: its messages take {factor}x as long",
                n(node)
            )
        }
        Event::SlowEnd { node, factor } if *factor > 1 => {
            format!("{} slow window ends; still {factor}x slow", n(node))
        }
        Event::SlowEnd { node, .. } => format!("{} is back to normal speed", n(node)),
        Event::Note { node, text } => format!("{} note: {text}", n(node)),
        Event::State { node, state } => format!("{} state {state}", n(node)),
        Event::Violation { invariant, message } => {
            format!("VIOLATION of {invariant}: {message}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// The viewer for a seed of an app, as `evocation tui --seed` builds it.
    fn viewer(app: evocation_core::AppSpec, variant: &str, seed: u64) -> Viewer {
        let scenario = (app.generate)(variant, seed).unwrap();
        let report = (app.run)(variant, &scenario).unwrap();
        let title = format!("{} ({variant}), seed {seed}", app.name);
        Viewer::new(title, &scenario, report).unwrap()
    }

    /// Draw into a 140 x 40 test terminal; return the screen as text lines.
    fn screen(v: &mut Viewer) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal.draw(|f| v.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect()
    }

    fn press(v: &mut Viewer, code: KeyCode) -> bool {
        v.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(v: &mut Viewer, text: &str) {
        for c in text.chars() {
            press(v, KeyCode::Char(c));
        }
    }

    #[test]
    fn a_violation_shows_a_banner_with_the_invariant_and_its_time() {
        let mut v = viewer(lock_service::app(), "buggy", 11);
        let lines = screen(&mut v);
        assert!(
            lines[0].contains("lock-service (buggy), seed 11"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("VIOLATION of no-stale-write at 4.729088 s"),
            "{}",
            lines[1]
        );
        // The node table names the lock service's roles and its state.
        let text = lines.join("\n");
        assert!(text.contains("coordinator"), "{text}");
        assert!(text.contains("locker"), "{text}");
        assert!(
            text.contains("Timeline") && text.contains("Nodes"),
            "{text}"
        );
        assert!(lines[39].contains("v: violation") && lines[39].contains("q: quit"));
    }

    #[test]
    fn v_jumps_to_the_violation_event() {
        let mut v = viewer(lock_service::app(), "buggy", 11);
        assert_eq!(v.cursor, 0);
        assert!(!press(&mut v, KeyCode::Char('v')));
        assert_eq!(v.cursor, 1562); // "trace entry 1562", as `evocation run` prints
        assert!(matches!(v.entries[v.cursor].event, Event::Violation { .. }));
        let lines = screen(&mut v);
        assert!(
            lines[2].contains("event 1562 of 1562 at 4.729088 s"),
            "{}",
            lines[2]
        );
    }

    #[test]
    fn t_with_a_time_lands_on_the_first_event_at_or_after_it() {
        let mut v = viewer(lock_service::app(), "buggy", 11);
        press(&mut v, KeyCode::Char('t'));
        type_text(&mut v, "2500");
        assert!(screen(&mut v)[39].contains("jump to time (ms): 2500_"));
        press(&mut v, KeyCode::Enter);
        let at = v.cursor;
        assert!(v.entries[at].time >= Time(2_500_000));
        assert!(v.entries[at - 1].time < Time(2_500_000));
        // A fraction of a millisecond, and a time past the end.
        press(&mut v, KeyCode::Char('t'));
        type_text(&mut v, "0.5");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.cursor, v.index_at(Time(500)));
        press(&mut v, KeyCode::Char('t'));
        type_text(&mut v, "999999");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.cursor, v.last());
        // Bad input moves nothing and says so; Esc cancels.
        press(&mut v, KeyCode::Home);
        press(&mut v, KeyCode::Char('t'));
        type_text(&mut v, "1.2345");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.cursor, 0);
        assert!(screen(&mut v)[39].contains("not a time in ms"));
        press(&mut v, KeyCode::Char('t'));
        press(&mut v, KeyCode::Esc);
        assert!(v.input.is_none());
    }

    #[test]
    fn a_passing_run_says_passed_and_shows_raft_roles_and_terms() {
        let mut v = viewer(raft_kv::app(), "correct", 1);
        let lines = screen(&mut v);
        assert!(lines[1].contains("passed"), "{}", lines[1]);
        press(&mut v, KeyCode::Char('v'));
        assert!(screen(&mut v)[39].contains("no violation in this run"));
        press(&mut v, KeyCode::End);
        let text = screen(&mut v).join("\n");
        assert!(text.contains("leader") && text.contains("term "), "{text}");
    }

    #[test]
    fn stepping_keys_move_the_cursor_and_stay_in_the_trace() {
        let mut v = viewer(lock_service::app(), "buggy", 453);
        screen(&mut v); // sets the page size
        let page = v.page;
        press(&mut v, KeyCode::Up);
        assert_eq!(v.cursor, 0);
        press(&mut v, KeyCode::Down);
        press(&mut v, KeyCode::Char('j'));
        assert_eq!(v.cursor, 2);
        press(&mut v, KeyCode::Char('k'));
        assert_eq!(v.cursor, 1);
        press(&mut v, KeyCode::PageDown);
        assert_eq!(v.cursor, 1 + page);
        press(&mut v, KeyCode::PageUp);
        assert_eq!(v.cursor, 1);
        press(&mut v, KeyCode::End);
        assert_eq!(v.cursor, v.last());
        press(&mut v, KeyCode::Down);
        assert_eq!(v.cursor, v.last());
        press(&mut v, KeyCode::Home);
        assert_eq!(v.cursor, 0);
        assert!(press(&mut v, KeyCode::Char('q')));
    }

    #[test]
    fn the_node_table_follows_crashes_and_pauses_at_the_cursor() {
        // Seed 453: locker n2 is paused from 0.088364 s until 1.114182 s.
        let mut v = viewer(lock_service::app(), "buggy", 453);
        let row = |v: &mut Viewer| {
            screen(v)
                .into_iter()
                .find(|l| l.contains("│n2 "))
                .unwrap_or_default()
        };
        v.select(v.index_at(Time(100_000)));
        assert!(row(&mut v).contains("paused"), "{}", row(&mut v));
        v.select(v.index_at(Time(1_120_000)));
        assert!(row(&mut v).contains("up"), "{}", row(&mut v));
    }

    #[test]
    fn milliseconds_parse_exactly() {
        assert_eq!(parse_ms("1129"), Some(Time(1_129_000)));
        assert_eq!(parse_ms("0.5"), Some(Time(500)));
        assert_eq!(parse_ms("2.125"), Some(Time(2_125)));
        for bad in ["", ".", ".5", "1.2345", "1e3", "-1", "1.2.3"] {
            assert_eq!(parse_ms(bad), None, "{bad}");
        }
    }
}
