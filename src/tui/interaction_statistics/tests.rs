use super::*;

pub(in crate::tui) struct SnapshotObserver {
    pub(in crate::tui) columns: std::sync::atomic::AtomicUsize,
    pub(in crate::tui) row_groups: std::sync::atomic::AtomicUsize,
    pub(in crate::tui) replies: std::sync::atomic::AtomicUsize,
    pub(in crate::tui) reached: std::sync::mpsc::SyncSender<()>,
    pub(in crate::tui) resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl SnapshotObserver {
    pub(super) fn column(&self, column: usize) {
        self.columns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if column == 0 {
            self.reached.send(()).unwrap();
            self.resume.lock().unwrap().recv().unwrap();
        }
    }
}

struct Fixture;
impl Fixture {
    fn plot(samples: &VecDeque<Sample>, version: u64, columns: usize) -> TimelinePlot {
        TimelinePlot::new(
            samples,
            version,
            columns,
            &crate::worker::WorkerPermit::for_test(),
            None,
        )
        .unwrap()
    }
    fn groups(
        samples: &VecDeque<Sample>,
        commands: &HashMap<crate::event_trace::EventId, String>,
    ) -> Vec<Distribution> {
        distribution_groups(samples, commands, &crate::worker::WorkerPermit::for_test()).unwrap()
    }
    fn charts(groups: &[Distribution]) -> Vec<Distribution> {
        chart_groups(groups, &crate::worker::WorkerPermit::for_test()).unwrap()
    }
    fn summary(groups: &[Distribution], width: usize) -> Vec<StyledLine> {
        summary_rows(groups, width, &crate::worker::WorkerPermit::for_test()).unwrap()
    }
    fn distribution(
        group: &Distribution,
        columns: usize,
        minimum: u64,
        maximum: u64,
        actions: Option<&mut super::super::interaction_chart_selection::Builder>,
    ) -> Vec<StyledLine> {
        distribution_lines(
            group,
            columns,
            minimum,
            maximum,
            actions,
            &crate::worker::WorkerPermit::for_test(),
        )
        .unwrap()
    }
}
impl Fixture {
    fn lines(plot: &TimelinePlot) -> Vec<String> {
        plot.lines(&crate::worker::WorkerPermit::for_test(), None)
            .unwrap()
    }
    fn styled_lines(
        plot: &TimelinePlot,
        builder: Option<&mut super::super::interaction_chart_selection::Builder>,
    ) -> Vec<StyledLine> {
        plot.styled_lines_with_actions(builder, &crate::worker::WorkerPermit::for_test())
            .unwrap()
    }
    fn snapshot(
        stats: &Statistics,
        width: usize,
        memory: bool,
        details: Vec<OrgNode>,
        commands: &HashMap<crate::event_trace::EventId, String>,
        frozen: Option<std::sync::Arc<super::super::interaction_chart_selection::FrozenDetails>>,
    ) -> Snapshot {
        stats
            .snapshot_details(
                width,
                memory,
                details,
                commands,
                frozen.unwrap_or_else(|| {
                    std::sync::Arc::new(super::super::interaction_chart_selection::FrozenDetails {
                        trace: VecDeque::new(),
                        samples: stats.recent_events(),
                        catalog: crate::test_fixtures::catalog(),
                    })
                }),
                &crate::worker::WorkerPermit::for_test(),
                None,
            )
            .unwrap()
    }
}

fn axis_column(text: &str) -> usize {
    timeline_axis(text).expect("chart row has an axis").0
}

fn axis_display_column(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(&text[..axis_column(text)])
}

#[test]
fn configured_recent_rings_wrap_without_allocations_and_keep_lifetime_buckets() {
    for capacity in [64, 97] {
        let mut stats = Statistics::with_capacity(capacity);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for index in 0..capacity * 3 {
                stats.record(
                    Kind::Key,
                    Outcome::Presented,
                    Duration::from_micros(index as u64),
                );
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(stats.recent.len(), capacity);
        assert_eq!(stats.presented.iter().sum::<u64>(), (capacity * 3) as u64);
        assert_eq!(
            stats.count(Kind::Key, Outcome::Presented),
            (capacity * 3) as u64
        );
        assert_eq!(
            stats.recent.front().unwrap().elapsed_us,
            (capacity * 2) as u64
        );
        let output: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(output["recent_capacity"], capacity);
    }
}

#[test]
fn asynchronous_previews_have_only_their_own_distribution() {
    let preview = Kind::ALL
        .into_iter()
        .find(|kind| kind.name() == "Asynchronous previews")
        .expect("asynchronous previews need their own typed category");
    let mut stats = Statistics::default();
    stats.record_event_with_feedback(
        Some(crate::event_trace::EventId(1)),
        Kind::Key,
        Outcome::Presented,
        Duration::from_micros(100),
        None,
    );
    stats.record_event_with_feedback(
        Some(crate::event_trace::EventId(2)),
        preview,
        Outcome::Presented,
        Duration::from_millis(120),
        None,
    );
    stats.record(preview, Outcome::Cancelled, Duration::from_millis(150));
    stats.record(preview, Outcome::Failed, Duration::from_millis(200));
    let commands = HashMap::from([
        (crate::event_trace::EventId(1), "core/menu-next".to_owned()),
        (crate::event_trace::EventId(2), "core/menu-next".to_owned()),
    ]);
    let groups = Fixture::groups(&stats.recent, &commands);
    assert_eq!(groups[0].values, [100]);
    let own = groups
        .iter()
        .find(|group| group.kind == Some(preview))
        .unwrap();
    assert_eq!(own.values, [120_000]);
    assert_eq!(own.members, [1]);
    let command = groups
        .iter()
        .find(|group| group.name == "core/menu-next")
        .unwrap();
    assert_eq!(command.values, [100]);
    assert_eq!(command.members, [0]);
    let plot = Fixture::plot(&stats.recent, stats.version, 24);
    let mut changed = stats.recent.clone();
    changed[1].elapsed_us = 40;
    let other = Fixture::plot(&changed, stats.version, 24);
    assert!(
        plot.cells
            .iter()
            .zip(&other.cells)
            .all(|(a, b)| a.band == b.band)
    );
    let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(dump["recent_samples"][1]["kind"], "async_preview");
}

#[test]
fn startup_is_grey_and_separate_from_interaction_percentiles_but_selectable() {
    for startup_us in [45, 12_000, 50_000] {
        let sample = |kind, elapsed_us| Sample {
            context: EventContext::default(),
            event_id: None,
            kind,
            elapsed_us,
            first_response_us: None,
            outcome: Outcome::Presented,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        };
        let samples = VecDeque::from([
            sample(Kind::Startup, startup_us),
            sample(Kind::Key, 100),
            sample(Kind::Mouse, 200),
        ]);
        let groups = Fixture::groups(&samples, &HashMap::new());
        assert_eq!(groups[0].values, [100, 200]);
        assert_eq!(groups[0].members, [1, 2]);
        let startups: Vec<_> = groups.iter().filter(|group| group.startup).collect();
        assert_eq!(
            startups.len(),
            2,
            "origin and command-category startup rows"
        );
        for group in startups {
            assert_eq!(group.values, [startup_us]);
            assert_eq!(group.members, [0]);
        }
        for row in Fixture::summary(&groups, 120)
            .iter()
            .filter(|row| row.text.contains("Startup"))
        {
            let number_faces: Vec<_> = row
                .faces
                .iter()
                .filter(|span| {
                    row.text[span.start..span.end]
                        .chars()
                        .any(|c| c.is_ascii_digit())
                })
                .collect();
            assert!(!number_faces.is_empty());
            assert!(
                number_faces
                    .iter()
                    .all(|span| span.face == faces::STATS_TABLE_COMMAND
                        || span.face == faces::STATS_TABLE_EVENT)
            );
        }
        let plot = Fixture::plot(&samples, 3, 24);
        let cell = plot
            .member_ranges
            .iter()
            .position(|range| plot.members[range.clone()].contains(&0))
            .unwrap();
        assert_eq!(plot.cells[cell].count, 1);
        assert_eq!(plot.cells[cell].face(), faces::STATS_TABLE_COMMAND);
        // Undrawn records take no column, so compare against a startup at
        // another latency rather than removing it.
        let mut other_startup = samples.clone();
        other_startup[0].elapsed_us = if startup_us == 50_000 { 45 } else { 50_000 };
        let bands = Fixture::plot(&other_startup, 3, 24);
        assert!(
            plot.cells
                .iter()
                .zip(&bands.cells)
                .all(|(left, right)| left.band == right.band),
            "startup must not influence rolling interaction percentiles"
        );
        let charts = Fixture::charts(&groups);
        assert_eq!(charts[0].members, [1, 2]);
        assert_eq!(charts.iter().filter(|group| group.startup).count(), 2);
    }
}

#[test]
fn startup_only_and_slow_startup_snapshots_keep_independent_histogram_ranges() {
    for width in [54, 100] {
        for with_key in [false, true] {
            let mut stats = Statistics::default();
            stats.record(
                Kind::Startup,
                Outcome::Presented,
                Duration::from_millis(120),
            );
            if with_key {
                stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
            }
            let snapshot = stats.snapshot(width);
            let (overview, breakdowns) = snapshot
                .projection
                .split_once("Latency breakdowns")
                .unwrap();
            assert!(
                !overview.contains("30fps"),
                "startup must not stretch All interactions"
            );
            assert!(
                breakdowns.contains("30fps"),
                "startup histograms need their own sufficient range"
            );
            assert_eq!(stats.count(Kind::Startup, Outcome::Presented), 1);
            let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
            assert_eq!(dump["recent_samples"][0]["kind"], "startup");
            assert_eq!(dump["recent_samples"][0]["completed_result_us"], 120_000);
        }
    }
}

#[test]
fn grouped_distributions_share_retained_presented_population_and_exact_commands() {
    let samples = VecDeque::from([
        Sample {
            context: EventContext::default(),
            event_id: Some(crate::event_trace::EventId(1)),
            kind: Kind::Key,
            elapsed_us: 10,
            first_response_us: None,
            outcome: Outcome::Presented,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        },
        Sample {
            context: EventContext::default(),
            event_id: Some(crate::event_trace::EventId(2)),
            kind: Kind::Mouse,
            elapsed_us: 200,
            first_response_us: None,
            outcome: Outcome::Presented,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        },
        Sample {
            context: EventContext::default(),
            event_id: Some(crate::event_trace::EventId(3)),
            kind: Kind::Key,
            elapsed_us: 9000,
            first_response_us: None,
            outcome: Outcome::Coalesced,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        },
    ]);
    let commands = HashMap::from([
        (crate::event_trace::EventId(1), "core/forward-char".into()),
        (crate::event_trace::EventId(3), "core/unrelated".into()),
    ]);
    let groups = Fixture::groups(&samples, &commands);
    assert_eq!(groups[0].values, vec![10, 200]);
    assert_eq!(
        groups
            .iter()
            .filter(|g| g.kind.is_some())
            .map(|g| g.values.len())
            .sum::<usize>(),
        2
    );
    assert_eq!(
        groups
            .iter()
            .filter(|g| g.command)
            .map(|g| g.values.len())
            .sum::<usize>(),
        2
    );
    assert_eq!(
        groups.iter().find(|g| g.name == "Unknown").unwrap().values,
        vec![200]
    );
    assert!(!groups.iter().any(|g| g.name == "core/unrelated"));
}

#[test]
fn summary_separates_origin_and_command_partitions_without_implied_worker_parent() {
    let samples: VecDeque<_> = [Kind::Key, Kind::Key, Kind::Worker]
        .into_iter()
        .enumerate()
        .map(|(index, kind)| Sample {
            context: EventContext::default(),
            event_id: Some(crate::event_trace::EventId(index as u64 + 1)),
            kind,
            elapsed_us: 100,
            first_response_us: None,
            outcome: Outcome::Presented,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        })
        .collect();
    let commands = HashMap::from([(crate::event_trace::EventId(3), "core/test-worker".into())]);
    let groups = Fixture::groups(&samples, &commands);
    let total = groups[0].values.len();
    let origin_total: usize = groups
        .iter()
        .filter(|group| group.kind.is_some())
        .map(|group| group.values.len())
        .sum();
    let command_total: usize = groups
        .iter()
        .filter(|group| group.command)
        .map(|group| group.values.len())
        .sum();
    assert_eq!((total, origin_total, command_total), (3, 3, 3));
    assert_eq!(
        groups
            .iter()
            .find(|group| group.kind == Some(Kind::Worker))
            .unwrap()
            .values
            .len(),
        1
    );
    assert_eq!(
        groups
            .iter()
            .find(|group| group.unnamed)
            .unwrap()
            .values
            .len(),
        2
    );
    let rows = Fixture::summary(&groups, 94);
    let origin = rows
        .iter()
        .position(|row| row.text == "By event origin")
        .unwrap();
    let worker = rows
        .iter()
        .position(|row| row.text.starts_with(" Worker"))
        .unwrap();
    let command = rows
        .iter()
        .position(|row| row.text == "By UI command (all origins)")
        .unwrap();
    let unknown = rows
        .iter()
        .position(|row| row.text.contains("Unknown"))
        .unwrap();
    assert!(origin < worker && worker < command && command < unknown);
    assert!(rows[unknown].text.starts_with(" C"));
    assert!(!rows[unknown].text.starts_with("  "));
    assert_eq!(rows[origin].faces[0].face, faces::STATS_TABLE_HEADER);
    assert_eq!(rows[command].faces[0].face, faces::STATS_TABLE_HEADER);
}

#[test]
fn command_categories_separate_known_origins_from_missing_dispatch_and_survive_chart_cap() {
    let kinds = [
        Kind::Key,
        Kind::Mouse,
        Kind::Wheel,
        Kind::Paste,
        Kind::Socket,
        Kind::File,
        Kind::Timer,
        Kind::Focus,
        Kind::Resize,
        Kind::Worker,
        Kind::File,
    ];
    let samples: VecDeque<_> = kinds
        .into_iter()
        .chain(std::iter::repeat_n(Kind::Key, 15))
        .enumerate()
        .map(|(index, kind)| Sample {
            context: EventContext::default(),
            event_id: Some(crate::event_trace::EventId(index as u64 + 1)),
            kind,
            elapsed_us: 100 + index as u64,
            first_response_us: None,
            outcome: Outcome::Presented,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        })
        .collect();
    let commands: HashMap<_, _> = (11..=26)
        .map(|id| {
            (
                crate::event_trace::EventId(id),
                format!("core/command-{id}"),
            )
        })
        .collect();
    let groups = Fixture::groups(&samples, &commands);
    let unknown = groups.iter().find(|group| group.name == "Unknown").unwrap();
    assert_eq!(unknown.members, vec![0, 1, 2, 3, 4]);
    for (label, member) in [
        ("No UI command · File", 5),
        ("No UI command · Timer", 6),
        ("No UI command · Focus", 7),
        ("No UI command · Resize", 8),
        ("Unattributed worker", 9),
    ] {
        let group = groups.iter().find(|group| group.name == label).unwrap();
        assert!(group.command && group.unnamed);
        assert_eq!(group.members, vec![member]);
    }
    assert_eq!(
        groups
            .iter()
            .find(|group| group.name == "core/command-11")
            .unwrap()
            .members,
        vec![10]
    );
    for partition in [false, true] {
        let mut members: Vec<_> = groups
            .iter()
            .filter(|group| {
                if partition {
                    group.command
                } else {
                    group.kind.is_some()
                }
            })
            .flat_map(|group| group.members.iter().copied())
            .collect();
        members.sort_unstable();
        assert_eq!(members, (0..samples.len()).collect::<Vec<_>>());
    }
    let charts = Fixture::charts(&groups);
    for group in groups.iter().filter(|group| group.command && group.unnamed) {
        assert!(
            charts
                .iter()
                .any(|chart| chart.name == group.name && chart.members == group.members)
        );
    }
    assert_eq!(
        charts
            .iter()
            .filter(|group| group.command && !group.unnamed && group.name != "Other commands")
            .count(),
        12
    );
    assert_eq!(
        charts
            .iter()
            .find(|group| group.name == "Other commands")
            .unwrap()
            .values
            .len(),
        4
    );
    assert_eq!(
        charts
            .iter()
            .filter(|group| group.command)
            .map(|group| group.values.len())
            .sum::<usize>(),
        samples.len()
    );
}

#[test]
fn rare_slow_command_keeps_chart_and_other_commands_preserves_population() {
    let mut groups = vec![Distribution {
        startup: false,
        members: Vec::new(),
        name: "All".into(),
        kind: None,
        command: false,
        unnamed: false,
        values: vec![1; 20],
    }];
    for i in 0..20 {
        groups.push(Distribution {
            startup: false,
            members: Vec::new(),
            name: format!("command-{i}"),
            kind: None,
            command: true,
            unnamed: false,
            values: vec![20 - i],
        });
    }
    groups.push(Distribution {
        startup: false,
        members: Vec::new(),
        name: "Unknown".into(),
        kind: None,
        command: true,
        unnamed: true,
        values: vec![4],
    });
    let charts = Fixture::charts(&groups);
    assert!(charts.iter().any(|g| g.name == "command-0"));
    assert!(charts.iter().any(|g| g.name == "Unknown"));
    assert_eq!(
        charts
            .iter()
            .filter(|g| g.command)
            .map(|g| g.values.len())
            .sum::<usize>(),
        21
    );
    assert_eq!(
        charts
            .iter()
            .find(|g| g.name == "Other commands")
            .unwrap()
            .values
            .len(),
        8
    );
    assert_eq!(Fixture::summary(&groups, 48).len(), groups.len() + 2);
}

#[test]
fn frozen_view_shades_duration_units_in_charts_prose_and_detail_tables() {
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(17));
    stats.record(Kind::Key, Outcome::Presented, Duration::from_millis(5));
    let mut details = OrgNode::new(None, "Phase details");
    details.body.push(OrgBlock::Paragraph(vec![
        "Percentiles: p95 2.50 ms; delay 20 µs. Names: forms and core/10ms-command.".into(),
    ]));
    details.body.push(OrgBlock::Table(vec![
        vec!["Phase".into(), "Retained wall time".into()],
        vec!["Dispatch".into(), "100 µs / 2.50 ms".into()],
    ]));
    for width in [54, 100] {
        let frozen = Fixture::snapshot(
            &stats,
            width,
            false,
            vec![details.clone()],
            &HashMap::new(),
            None,
        )
        .projection;
        crate::document::validate_appearance(&frozen, &frozen.appearance).unwrap();
        for (needle, unit) in [
            ("17µs", "µs"),
            ("5.0ms", "ms"),
            ("10µs", "µs"),
            ("10 µs", "µs"),
            ("50 ms", "ms"),
            ("p95 2.50 ms", "ms"),
            ("20 µs", "µs"),
            ("100 µs / 2.50 ms", "ms"),
        ] {
            let start = frozen
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle}"))
                + needle.len()
                - unit.len();
            let end = start + unit.len();
            assert!(
                frozen.appearance.iter().any(|span| span.start <= start
                    && span.end >= end
                    && span.face == duration_unit_face(unit)),
                "unshaded {needle}"
            );
        }
        let name = frozen.find("core/10ms-command").unwrap() + "core/10".len();
        assert!(!frozen.appearance.iter().any(|span| span.start <= name
            && span.end > name
            && span.face == faces::STATS_SUMMARY));
        frozen.actions.validate(&frozen).unwrap();
    }
}

#[test]
fn duration_unit_shading_preserves_numeric_faces_and_backgrounds() {
    let mut projection = crate::org_node::write_blocks(
        &[OrgBlock::StyledLiteral(vec![StyledLine {
            text: "λ 17µs 2.50ms".into(),
            faces: vec![SourceFace {
                start: 0,
                end: "λ 17µs 2.50ms".len(),
                face: faces::STATS_KEY,
                background: Some(faces::STATS_P95),
            }],
            actions: Vec::new(),
        }])],
        100,
    );
    shade_duration_units(&mut projection);
    crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
    for (needle, face) in [
        ("17", faces::STATS_KEY),
        ("µs", faces::STATS_TABLE_MICROSECONDS),
        ("2.50", faces::STATS_KEY),
        ("ms", faces::STATS_SUMMARY),
    ] {
        let start = projection.find(needle).unwrap();
        let span = projection
            .appearance
            .iter()
            .find(|span| span.start <= start && span.end >= start + needle.len())
            .unwrap();
        assert_eq!(span.face, face);
        assert_eq!(span.background, Some(faces::STATS_P95));
    }
}

#[test]
fn timeline_reference_labels_axes_and_dots_use_their_own_faces() {
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
    stats.record(Kind::Key, Outcome::Presented, Duration::from_millis(50));
    let plot = Fixture::plot(&stats.recent, stats.version, 2);
    let lines = plot.styled_lines();
    for (us, label, face) in [
        (8_333, "120fps", faces::STATS_120FPS),
        (16_667, "60fps", faces::STATS_GUIDE),
    ] {
        let reference = &lines[timeline_row(us) / 4];
        assert!(reference.text.contains(&format!("{label} │┄┄")));
        assert!(!reference.text.contains('\x1b'));
        for (start, character) in reference
            .text
            .char_indices()
            .filter(|(_, c)| !c.is_whitespace())
        {
            assert!(reference.faces.iter().any(|span| span.start <= start
                && span.end >= start + character.len_utf8()
                && span.face == face));
        }
    }
    let fast_row = timeline_row(8_333) / 4;
    assert_eq!(fast_row, timeline_row(10_000) / 4);
    assert!(!lines[fast_row].text.contains("10 ms"));
    let ordinary = &lines[0];
    assert!(pere_text::strip_ansi(&ordinary.text).contains("50 ms ┤"));
    let axis = axis_display_column(&ordinary.text);
    for label in ["50 ms", "1 ms", "100 µs", "10 µs"] {
        let line = lines.iter().find(|line| line.text.contains(label)).unwrap();
        let plain = pere_text::strip_ansi(&line.text);
        let (column, glyph) = timeline_axis(&plain).unwrap();
        assert_eq!(glyph, '┤', "missing tick for {label}");
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(&plain[..column]),
            axis,
            "scale tick shifted the plot for {label}"
        );
    }
    for line in &lines[..TIMELINE_ROWS] {
        let plain = pere_text::strip_ansi(&line.text);
        if plain.contains("60fps") || plain.contains("120fps") || plain.starts_with("       ") {
            let (column, glyph) = timeline_axis(&plain).unwrap();
            assert_eq!(glyph, '│', "reference or unlabelled row changed: {plain}");
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(&plain[..column]),
                axis,
                "reference or unlabelled row shifted"
            );
        }
    }
    assert!(
        !ordinary
            .faces
            .iter()
            .any(|span| span.start < axis_column(&ordinary.text) + '┤'.len_utf8())
    );
}

#[test]
fn frame_reference_legend_is_colored_and_does_not_replace_event_faces() {
    let mut stats = Statistics::default();
    for us in [100, 8_333, 50_000] {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
    }
    let plot = Fixture::plot(&stats.recent, stats.version, 3);
    let legend = origin_legend(&stats.recent, &plot);
    for (label, face) in [
        ("120fps", faces::STATS_120FPS),
        ("60fps", faces::STATS_GUIDE),
    ] {
        let line = legend
            .iter()
            .find(|line| line.text.contains(label))
            .unwrap();
        let start = line.text.find(label).unwrap();
        assert!(line.faces.iter().any(|span| span.start <= start
            && span.end >= start + label.len()
            && span.face == face));
    }
    assert!(legend.iter().all(|line| !line.text.contains('\x1b')
        && unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= 42));
    assert!(!legend.iter().any(|line| line.text.contains("30fps")));
    let lines = plot.styled_lines();
    let reference = &lines[timeline_row(8_333) / 4];
    let start = axis_column(&reference.text) + timeline_axis(&reference.text).unwrap().1.len_utf8();
    let (offset, character) = reference.text[start..].char_indices().nth(1).unwrap();
    assert!(
        reference
            .faces
            .iter()
            .any(|span| span.start == start + offset
                && span.end == start + offset + character.len_utf8()
                && span.face == faces::STATS_KEY)
    );
}

#[test]
fn summary_table_uses_compact_greyscale_values_and_separate_unicode_unit_faces() {
    let groups = [
        Distribution {
            startup: false,
            members: Vec::new(),
            name: "All interactions".into(),
            kind: None,
            command: false,
            unnamed: false,
            values: vec![10, 1000, 1_000_000],
        },
        Distribution {
            startup: false,
            members: Vec::new(),
            name: "Key".into(),
            kind: Some(Kind::Key),
            command: false,
            unnamed: false,
            values: vec![10, 1000, 1_000_000],
        },
        Distribution {
            startup: false,
            members: Vec::new(),
            name: "ext/δ-source-lookup".into(),
            kind: None,
            command: true,
            unnamed: false,
            values: vec![10, 1000, 1_000_000],
        },
    ];
    for width in [54usize, 100, 200] {
        let rows = Fixture::summary(&groups, width - 6);
        assert_eq!(rows[0].faces.len(), 1);
        assert_eq!(rows[0].faces[0].face, faces::STATS_TABLE_HEADER);
        assert!(
            rows.iter()
                .all(|row| unicode_width::UnicodeWidthStr::width(row.text.as_str()) <= width - 6)
        );
        assert!(
            unicode_width::UnicodeWidthStr::width(rows[0].text.as_str()) <= 74,
            "wide tables must stay compact"
        );
        assert!(rows[1].text.starts_with("All"));
        assert_eq!(rows[2].text, "By event origin");
        assert!(rows[3].text.starts_with(" Key"));
        assert_eq!(rows[4].text, "By UI command (all origins)");
        assert!(rows[5].text.starts_with(" C1"));
        for (row, face) in [1, 3, 5].into_iter().map(|index| &rows[index]).zip([
            faces::STATS_TABLE_AGGREGATE,
            faces::STATS_TABLE_EVENT,
            faces::STATS_TABLE_COMMAND,
        ]) {
            let mut end = 0;
            for span in &row.faces {
                assert_eq!(span.start, end);
                assert!(
                    row.text.is_char_boundary(span.start) && row.text.is_char_boundary(span.end)
                );
                let text = &row.text[span.start..span.end];
                if span.face == faces::STATS_SUMMARY {
                    std::assert_matches!(text, "ms" | "s", "unexpected dim field {text:?}");
                } else if span.face == faces::STATS_TABLE_MICROSECONDS {
                    assert_eq!(text, "µs");
                } else if faces::is_stats_table_duration(span.face) {
                    assert!(text.parse::<f64>().is_ok(), "non-numeric duration {text:?}");
                } else {
                    assert_eq!(span.face, face);
                }
                assert!(span.background.is_none());
                end = span.end;
            }
            assert_eq!(end, row.text.len());
        }
        let projection = crate::org_node::write_blocks(&[OrgBlock::StyledLiteral(rows)], 100);
        crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
    }
}

#[test]
fn chart_annotations_retain_exact_members_and_use_full_allocated_width() {
    let mut stats = Statistics::default();
    for us in [100, 100, 500, 20_000].repeat(100) {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
    }
    for width in [54usize, 100, 200] {
        let plot = Fixture::plot(&stats.recent, stats.version, width - 16);
        assert_eq!(plot.columns, width - 16);
        let frozen =
            std::sync::Arc::new(super::super::interaction_chart_selection::FrozenDetails {
                trace: VecDeque::new(),
                samples: stats.recent_events(),
                catalog: crate::test_fixtures::catalog(),
            });
        let mut builder = super::super::interaction_chart_selection::Builder::new(frozen);
        let rows = Fixture::styled_lines(&plot, Some(&mut builder));
        let annotated = rows.iter().flat_map(|row| row.actions.iter());
        assert_eq!(
            annotated.count(),
            plot.cells.iter().filter(|cell| cell.count > 0).count()
        );
        for row in rows {
            crate::document::actions::validate_spans(&row.text, &row.actions).unwrap();
            for action in row.actions {
                assert!(
                    row.text[action.start..action.end]
                        .chars()
                        .all(|c| ('⠀'..='⣿').contains(&c))
                );
            }
        }
        let snapshot = stats.snapshot(width);
        assert!(snapshot.projection.actions.provider.is_some());
        assert!(!snapshot.projection.actions.spans.is_empty());
        snapshot
            .projection
            .actions
            .validate(&snapshot.projection.text)
            .unwrap();
    }
}
#[test]
fn summary_table_colors_exact_budget_boundaries_and_keeps_units_grey() {
    let distinct: std::collections::HashSet<_> = (0..=33_000)
        .step_by(25)
        .map(faces::stats_table_duration)
        .collect();
    assert_eq!(
        distinct.len(),
        16 + 101,
        "latencies must use the green ramp and every blended step"
    );
    let between = |us: u64| {
        let face = faces::stats_table_duration(us);
        assert!(faces::STATS_TABLE_SLOW.contains(face), "{us} µs");
        face
    };
    for (us, expected) in [
        (0, faces::STATS_TABLE_FAST_00),
        (45, faces::STATS_TABLE_FAST_00),
        (7999, faces::STATS_TABLE_FAST_15),
        (8000, faces::STATS_TABLE_OVER_BUDGET),
        (8001, faces::STATS_TABLE_OVER_BUDGET),
        (8250, between(8250)),
        (12_000, faces::STATS_TABLE_SLOW_12MS),
        (16_999, between(16_750)),
        (17_000, faces::STATS_TABLE_SLOW_17MS),
        (21_000, between(21_000)),
        (25_000, faces::STATS_TABLE_SLOW_25MS),
        (32_999, between(32_750)),
        (33_000, faces::STATS_TABLE_OVER_FRAME),
        (1_000_000, faces::STATS_TABLE_OVER_FRAME),
    ] {
        let groups = [Distribution {
            startup: false,
            members: Vec::new(),
            name: "All interactions".into(),
            kind: None,
            command: false,
            unnamed: false,
            values: vec![us],
        }];
        let rows = Fixture::summary(&groups, 94);
        let row = &rows[1];
        let value = compact_us(us);
        let unit = if us < 1000 {
            "µs"
        } else if us < 1_000_000 {
            "ms"
        } else {
            "s"
        };
        for (start, _) in row.text.match_indices(&value) {
            let numeric = row.faces.iter().find(|span| span.start == start).unwrap();
            assert_eq!(numeric.face, expected, "{us} µs");
            let unit_start = start + value.len() - unit.len();
            let suffix = row
                .faces
                .iter()
                .find(|span| span.start == unit_start)
                .unwrap();
            assert_eq!(
                suffix.face,
                if unit == "µs" {
                    faces::STATS_TABLE_MICROSECONDS
                } else {
                    faces::STATS_SUMMARY
                }
            );
        }
        let projection = crate::org_node::write_blocks(&[OrgBlock::StyledLiteral(rows)], 100);
        crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
    }
}

#[test]
fn distribution_axis_starts_at_its_floor_and_keeps_faster_results() {
    let group = Distribution {
        startup: false,
        members: Vec::new(),
        name: "All interactions".into(),
        kind: None,
        command: false,
        unnamed: false,
        values: vec![5, 9, 45, 804, 1_700, 13_000],
    };
    let lines = Fixture::distribution(&group, 100, DISTRIBUTION_FLOOR_US, 17_500, None);
    let text: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
    assert!(text[0].contains("cnt:6 min:5µs"), "{text:?}");
    let ticks = text
        .iter()
        .find(|line| line.contains("µs") && !line.contains("cnt:"))
        .unwrap();
    let start = ticks
        .find("10µs")
        .unwrap_or_else(|| panic!("floor tick: {text:#?}"));
    assert!(ticks[..start].trim().is_empty(), "{ticks}");
    // Both sub-10 µs results stay in the first column; 45 µs gets
    // its own bar a few columns in.
    let bars = text
        .iter()
        .find(|line| line.trim_start().starts_with("10 │"))
        .unwrap();
    let row: Vec<char> = bars.split('│').nth(1).unwrap().chars().collect();
    assert_eq!(row[0], '▄', "two results in the first column: {bars}");
    assert_eq!(row[20], '▂', "45 µs stays separate from the floor: {bars}");
}

#[test]
fn distribution_matches_reference_axes_markers_and_responsive_widths() {
    let group = Distribution {
        startup: false,
        members: Vec::new(),
        name: "Key".into(),
        kind: Some(Kind::Key),
        command: false,
        unnamed: false,
        values: vec![0, 1, 10, 50, 100, 1000, 100_000],
    };
    for width in [54usize, 100, 200] {
        let lines = Fixture::distribution(&group, width - 12, 1, 100_000, None);
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for marker in [
            "120fps",
            "60fps",
            "┊",
            "└",
            "┼",
            "p50",
            "p75",
            "p95",
            "cnt:7",
            "min:0µs",
            "max:100ms",
        ] {
            assert!(joined.contains(marker), "missing {marker}: {joined}");
        }
        assert!(
            lines
                .iter()
                .all(|line| unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= width - 6)
        );
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.face == faces::STATS_DISTRIBUTION)
        );
        assert!(
            !lines
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.face == faces::STATS_KEY)
        );
        for (label, face) in [
            ("120fps", faces::STATS_120FPS),
            ("60fps", faces::STATS_GUIDE),
            ("30fps", faces::STATS_30FPS),
            ("p50", faces::STATS_P50_MARKER),
            ("p75", faces::STATS_P75_MARKER),
            ("p95", faces::STATS_P95_MARKER),
        ] {
            assert!(
                lines
                    .iter()
                    .any(|line| line
                        .text
                        .find(label)
                        .is_some_and(|start| line.faces.iter().any(|span| span.start <= start
                            && span.end >= start + label.len()
                            && span.face == face))),
                "uncolored {label}"
            );
        }
        assert_eq!(joined.matches("120fps").count(), 1);
        if width == 54 {
            let fast = lines
                .iter()
                .position(|line| line.text.contains("120fps"))
                .unwrap();
            let standard = lines
                .iter()
                .position(|line| line.text.contains("60fps"))
                .unwrap();
            assert_ne!(fast, standard, "colliding labels need separate rows");
        }
        let column =
            ((8_333_f64.log10() / 100_000_f64.log10()) * (width - 13) as f64).round() as usize;
        assert!(
            lines.iter().any(|line| {
                let Some((axis, glyph)) = timeline_axis(&line.text) else {
                    return false;
                };
                let grid = &line.text[axis + glyph.len_utf8()..];
                let Some((offset, '┊')) = grid.char_indices().nth(column) else {
                    return false;
                };
                let start = axis + glyph.len_utf8() + offset;
                line.faces.iter().any(|span| {
                    span.start <= start
                        && span.end >= start + '┊'.len_utf8()
                        && span.face == faces::STATS_120FPS
                })
            }),
            "8,333 us guide missing or uncolored"
        );
        assert!(
            lines.iter().any(
                |line| unicode_width::UnicodeWidthStr::width(line.text.as_str()) >= width - 12
            )
        );
        assert!(!joined.contains('\x1b'));
    }
}

#[test]
fn bucket_boundaries_cover_zero_and_duration_extremes() {
    for (us, expected) in [(0, 0), (1, 1), (2, 2), (3, 2), (4, 3), (u64::MAX, 64)] {
        assert_eq!(bucket(us), expected);
    }
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::MAX);
    assert_eq!(stats.presented[64], 1);
}

#[test]
fn timeline_overflow_count_is_explicit_and_excludes_other_outcomes() {
    let mut stats = Statistics::default();
    for (outcome, us) in [
        (Outcome::Presented, 50_000),
        (Outcome::Presented, 50_001),
        (Outcome::Presented, 2_000_000),
        (Outcome::Cancelled, 3_000_000),
    ] {
        stats.record(Kind::Key, outcome, Duration::from_micros(us));
    }
    assert_eq!(stats.plot_overflow(), 2);
    assert!(stats.snapshot(54).projection.contains("Above 50 ms: 2"));
    let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(dump["recent_plot"]["presented_above_ceiling"], 2);
    assert_eq!(dump["recent_samples"][2]["completed_result_us"], 2_000_000);
}

#[test]
fn quantiles_are_exact_recent_nearest_rank() {
    let values = [1, 10, 20, 100];
    assert_eq!(quantile(&[], 50, 100), None);
    assert_eq!(quantile(&values, 0, 1), Some(1));
    assert_eq!(quantile(&values, 50, 100), Some(10));
    assert_eq!(quantile(&values, 95, 100), Some(100));
    assert_eq!(quantile(&values, 1, 1), Some(100));
}

#[test]
fn lifecycle_outcomes_remain_separate_from_success_histogram() {
    let mut stats = Statistics::default();
    for kind in Kind::ALL {
        for outcome in Outcome::ALL {
            stats.record(kind, outcome, Duration::from_micros(120));
        }
    }
    assert_eq!(stats.version, (Kind::ALL.len() * Outcome::ALL.len()) as u64);
    assert_eq!(stats.counts, [[1; Outcome::ALL.len()]; Kind::ALL.len()]);
    assert_eq!(
        stats.presented.iter().sum::<u64>(),
        Kind::ALL
            .iter()
            .filter(|kind| **kind != Kind::AsyncPreview)
            .count() as u64
    );
    let snapshot = stats.snapshot(54);
    assert_eq!(
        snapshot.version,
        (Kind::ALL.len() * Outcome::ALL.len()) as u64
    );
    assert!(snapshot.projection.contains("Telemetry dropped"));
    assert!(snapshot.projection.contains("origin → flush"));
    assert!(snapshot.projection.contains("60fps"));
    assert!(!snapshot.projection.contains('\x1b'));
}

#[test]
fn frozen_charts_and_tables_fit_phone_and_desktop_widths() {
    let mut stats = Statistics::default();
    for kind in Kind::ALL {
        for outcome in Outcome::ALL {
            stats.record(kind, outcome, Duration::from_micros(20_000));
        }
    }
    // Exercise the longest count and latency labels as well as ordinary
    // samples; neither may force an example's bar onto another row.
    stats.presented[64] = u64::MAX;
    for width in [54, 100, 200] {
        let snapshot = stats.snapshot(width);
        let rendered = crate::render::render_view_with_layout(
            &snapshot.projection,
            width,
            false,
            &crate::folds::Folds::new(),
            false,
            crate::render::ParagraphLayout::for_mode(&crate::mode::INTERACTION_STATS_MODE),
            snapshot.projection.literal_view(),
        )
        .text;
        let plain_rendered = pere_text::strip_ansi(&rendered);
        for line in rendered.lines() {
            let plain = pere_text::strip_ansi(line);
            assert!(
                unicode_width::UnicodeWidthStr::width(plain.as_str()) <= width,
                "rendered line exceeds {width} columns: {plain:?}"
            );
        }
        for bar in snapshot
            .projection
            .lines()
            .filter(|line| line.contains('█'))
        {
            assert!(
                plain_rendered.lines().any(|line| line.contains(
                    bar.replace(crate::document::MARKDOWN_PROSE_ESCAPE, "")
                        .trim()
                )),
                "histogram bar wrapped at {width} columns: {bar:?}\n{plain_rendered}"
            );
        }
        assert!(
            !plain_rendered.contains('↪'),
            "chart continuation at {width} columns: {plain_rendered}"
        );
        assert!(snapshot.projection.contains("Lifetime origins"));
        assert!(snapshot.projection.contains("Latency breakdowns"));
        let histogram = snapshot.projection.find("cnt:").unwrap();
        let timeline = snapshot.projection.find("Recent events").unwrap();
        let breakdowns = snapshot.projection.find("Latency breakdowns").unwrap();
        assert!(histogram < timeline && timeline < breakdowns);
        assert!(snapshot.projection.contains("Telemetry dropped"));
    }
}

#[test]
fn warm_recording_wraps_without_allocating_or_losing_lifetime_counts() {
    let mut stats = Statistics::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for index in 0..RECENT_CAPACITY * 3 {
            stats.record(
                Kind::Wheel,
                Outcome::Presented,
                Duration::from_micros(index as u64),
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(stats.recent.len(), RECENT_CAPACITY);
    assert_eq!(
        stats.recent.front().unwrap().elapsed_us,
        (RECENT_CAPACITY * 2) as u64
    );
    assert_eq!(
        stats.counts[Kind::Wheel as usize][Outcome::Presented as usize],
        (RECENT_CAPACITY * 3) as u64
    );
    assert_eq!(
        stats.presented.iter().sum::<u64>(),
        (RECENT_CAPACITY * 3) as u64
    );
}

#[test]
fn frozen_snapshots_and_narrow_plots_are_stable() {
    let mut stats = Statistics::default();
    let old = stats.snapshot(0);
    stats.record(Kind::Mouse, Outcome::Presented, Duration::ZERO);
    stats.record(Kind::Key, Outcome::Cancelled, Duration::from_secs(1));
    let new = stats.snapshot(1);
    assert_eq!(old.version, 0);
    assert_eq!(new.version, 2);
    assert!(old.projection.contains("No recent presented interactions."));
    assert!(!new.projection.contains("No recent presented interactions."));
    assert_eq!(
        timeline(&stats.recent, stats.version, 1).len(),
        TIMELINE_ROWS + 2
    );
}

#[test]
fn ordinal_plot_clamps_outliers_and_gives_nonpresented_records_no_position() {
    assert_eq!(timeline_row(0), TIMELINE_ROWS * 4 - 1);
    assert_eq!(timeline_row(4), timeline_row(0));
    assert_eq!(timeline_row(10), timeline_row(0));
    assert!(timeline_row(45) < timeline_row(10));
    assert!(timeline_row(100) < timeline_row(45));
    assert_eq!(timeline_row(u64::MAX), 0);
    assert_eq!(timeline_row(50_000), 0);
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(17));
    stats.record(Kind::Key, Outcome::Coalesced, Duration::from_millis(1));
    stats.record(Kind::Key, Outcome::Presented, Duration::from_secs(1));
    let plot = Fixture::plot(&stats.recent, stats.version, 5);
    assert_eq!(plot.columns, 2, "one column per drawn event");
    assert_eq!(plot.cells.iter().map(|cell| cell.count).sum::<u32>(), 2);
    assert_eq!(plot.cells[(timeline_row(17) / 4) * 2].count, 1);
    assert_eq!(plot.cells[1].count, 1);
    assert_eq!(
        Fixture::lines(&plot).last().unwrap(),
        "2 presented · #1 → #3"
    );
    let reference = timeline_row(TIMELINE_FRAME_US) / 4;
    assert!(Fixture::lines(&plot)[reference].contains("60fps"));
    assert!(Fixture::lines(&plot)[reference].contains("┄┄"));
    assert!(Fixture::lines(&plot)[TIMELINE_ROWS - 1].contains("10 µs"));
    let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(exported["recent_plot"]["floor_us"], 10);
    assert_eq!(exported["recent_samples"][0]["completed_result_us"], 17);
    assert_eq!(
        exported["recent_samples"][2]["completed_result_us"],
        1_000_000
    );
}

/// Every column belongs to a drawn event whatever mix of undrawn records
/// surrounds the presented ones, and selection members stay exact.
#[test]
fn timeline_columns_all_hold_drawn_events_among_timer_and_undrawn_records() {
    for (columns, presented_runs) in [(84usize, 40usize), (84, 300), (38, 600), (1, 3)] {
        let mut stats = Statistics::default();
        let mut drawn = Vec::new();
        for run in 0..presented_runs {
            // A burst of undrawn records, then a key and a timer result.
            for outcome in [
                Outcome::Coalesced,
                Outcome::Coalesced,
                Outcome::Cancelled,
                Outcome::NoChange,
                Outcome::Failed,
            ] {
                stats.record(Kind::Wheel, outcome, Duration::from_micros(300));
            }
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(200));
            drawn.push(stats.recent.len() - 1);
            if run % 3 == 0 {
                stats.record(Kind::Timer, Outcome::Presented, Duration::from_micros(900));
                drawn.push(stats.recent.len() - 1);
                stats.record(Kind::Timer, Outcome::NoChange, Duration::from_micros(40));
            }
        }
        let plot = Fixture::plot(&stats.recent, stats.version, columns);
        assert_eq!(plot.columns, columns.min(drawn.len()));
        for column in 0..plot.columns {
            assert!(
                (0..TIMELINE_ROWS).any(|row| plot.cells[row * plot.columns + column].count > 0),
                "empty column {column} of {}",
                plot.columns
            );
        }
        let mut members = plot.members.clone();
        members.sort_unstable();
        assert_eq!(
            members, drawn,
            "every drawn event is selectable exactly once"
        );
        let first = stats.version - stats.recent.len() as u64 + 1;
        assert_eq!(
            Fixture::lines(&plot).last().unwrap(),
            &format!(
                "{} presented · #{} → #{}",
                drawn.len(),
                first + drawn[0] as u64,
                first + *drawn.last().unwrap() as u64
            )
        );
    }
}

#[test]
fn cached_memory_plots_once_per_sample_and_overview_reports_age() {
    let mut stats = Statistics::default();
    let first = Instant::now() - Duration::from_secs(5);
    for index in 0..4 {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
        let sampled_at = first + Duration::from_secs(index / 2);
        stats.record_memory(40_000, 0, sampled_at);
    }
    assert_eq!(
        stats
            .recent
            .iter()
            .map(|sample| sample.memory_fresh)
            .collect::<Vec<_>>(),
        [true, false, true, false]
    );
    let plot = Fixture::plot(&stats.recent, stats.version, 38);
    assert_eq!(
        plot.memory_dots
            .iter()
            .map(|dots| dots.count_ones())
            .sum::<u32>(),
        2
    );
    let overview = stats.snapshot(100).projection;
    assert!(overview.contains("latest 39.1 MiB · sample age"));
    assert!(overview.contains("ms at snapshot"));
    assert!(!overview.contains("current 39.1 MiB"));
    let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert!(dump["memory"]["sample_age_ms"].as_u64().unwrap() >= 4000);
    assert_eq!(dump["recent_samples"][1]["memory_sample_fresh"], false);
    assert_eq!(dump["recent_samples"][2]["memory_sample_fresh"], true);
}

/// Platform memory from a mix of drawn and undrawn records, with some
/// drawn records unsampled.
fn memory_mix() -> Statistics {
    let mut stats = Statistics::default();
    for index in 0..400u32 {
        let us = [80, 400, 2_000, 9_000][index as usize % 4];
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
        stats.record_memory(40_000 + index * 50, 0, Instant::now());
        stats.record(Kind::Wheel, Outcome::Coalesced, Duration::from_micros(us));
        stats.record_memory(30_000, 0, Instant::now());
        if index % 7 == 0 {
            stats.record(Kind::Timer, Outcome::Presented, Duration::from_micros(700));
        }
    }
    stats
}

/// The column of a styled plot row's character at a byte offset.
fn plot_column(text: &str, start: usize) -> usize {
    let prefix = axis_column(text) + timeline_axis(text).unwrap().1.len_utf8();
    text[prefix..start].chars().count()
}

/// The timeline draws no memory marks and keeps its full width; the
/// memory plot below uses the same gutter and the same events per
/// column, with its own scale over drawn records only.
#[test]
fn memory_plot_shares_timeline_columns_and_timeline_has_no_memory_marks() {
    let stats = memory_mix();
    for width in [54usize, 100] {
        let plot = Fixture::plot(&stats.recent, stats.version, width - 16);
        assert_eq!(
            plot.columns,
            width - 16,
            "the timeline regains its scale columns"
        );
        let (low, high) = plot.memory_range.unwrap();
        assert!(
            (40_000..41_000).contains(&low),
            "undrawn samples set no scale: {low}"
        );
        assert_eq!(high, 40_000 + 399 * 50);
        let styled = plot.styled_lines();
        assert_eq!(styled.len(), TIMELINE_ROWS + MEMORY_ROWS + 3);
        let gutter = axis_display_column(&styled[0].text);
        for line in &styled[..TIMELINE_ROWS] {
            let prefix = axis_column(&line.text) + timeline_axis(&line.text).unwrap().1.len_utf8();
            assert!(
                line.text[prefix..]
                    .chars()
                    .all(|c| c == ' ' || c == '┄' || ('⠁'..='⣿').contains(&c))
            );
            assert_eq!(line.text[prefix..].chars().count(), plot.columns);
            assert!(
                line.faces
                    .iter()
                    .all(|span| span.face != faces::STATS_MEMORY)
            );
        }
        assert_eq!(
            styled[TIMELINE_ROWS].text,
            format!("       ├{}", "─".repeat(plot.columns))
        );
        let memory = &styled[TIMELINE_ROWS + 1..TIMELINE_ROWS + 1 + MEMORY_ROWS];
        assert!(
            memory[0]
                .text
                .starts_with(&format!("{:>6} │", compact_kib(high)))
        );
        assert!(
            memory[MEMORY_ROWS - 1]
                .text
                .starts_with(&format!("{:>6} │", compact_kib(low)))
        );
        for line in memory {
            // Same x origin: the gutter is the timeline's.
            assert_eq!(axis_display_column(&line.text), gutter);
            let prefix = gutter + '│'.len_utf8();
            assert_eq!(line.text[prefix..].chars().count(), plot.columns);
            for span in line.faces.iter().filter(|span| span.start >= prefix) {
                assert_eq!(span.face, faces::STATS_MEMORY);
                assert_eq!(span.background, None);
                assert!(('⠁'..='⣿').contains(&line.text[span.start..].chars().next().unwrap()));
            }
        }
        for column in 0..plot.columns {
            let mut timeline: Vec<_> = (0..TIMELINE_ROWS)
                .flat_map(|row| {
                    plot.members[plot.member_ranges[row * plot.columns + column].clone()]
                        .iter()
                        .copied()
                })
                .collect();
            timeline.sort_unstable();
            assert!(!timeline.is_empty(), "column {column}");
            assert_eq!(timeline, plot.column_members(column), "column {column}");
            assert!(
                timeline
                    .iter()
                    .all(|index| stats.recent[*index].outcome == Outcome::Presented)
            );
            let sampled = timeline
                .iter()
                .any(|index| stats.recent[*index].memory_kib != 0);
            let dotted =
                (0..MEMORY_ROWS).any(|row| plot.memory_dots[row * plot.columns + column] != 0);
            assert_eq!(sampled, dotted, "column {column}");
        }
        let snapshot = stats.snapshot(width);
        let rendered = crate::render::render_view_with_layout(
            &snapshot.projection,
            width,
            false,
            &crate::folds::Folds::new(),
            false,
            crate::render::ParagraphLayout::for_mode(&crate::mode::INTERACTION_STATS_MODE),
            snapshot.projection.literal_view(),
        )
        .text;
        let rendered = pere_text::strip_ansi(&rendered);
        for line in rendered.lines() {
            assert!(
                unicode_width::UnicodeWidthStr::width(line) <= width,
                "{width}: {line:?}"
            );
        }
        // Both plots start at the same display column.
        let axis = |prefix: &str| {
            let line = rendered
                .lines()
                .find(|line| line.trim_start().starts_with(prefix))
                .unwrap();
            unicode_width::UnicodeWidthStr::width(&line[..axis_column(line)])
        };
        assert_eq!(axis("50 ms"), axis(&compact_kib(high)));
        assert!(snapshot.projection.contains("latest 29.3 MiB · sample age"));
        assert!(snapshot.projection.contains("min 29.3 MiB · max 58.5 MiB"));
    }
    let mut unsampled = Statistics::default();
    unsampled.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
    let plot = Fixture::plot(&unsampled.recent, unsampled.version, 38);
    assert!(plot.memory_range.is_none());
    assert_eq!(Fixture::lines(&plot).len(), TIMELINE_ROWS + 2);
    assert!(Fixture::lines(&plot)[TIMELINE_ROWS].starts_with("       └"));
}

/// A memory cell selects through the shared chart selection exactly the
/// events of the timeline column above it.
#[test]
fn memory_plot_cells_select_the_events_of_the_timeline_column_above() {
    let stats = memory_mix();
    let plot = Fixture::plot(&stats.recent, stats.version, 38);
    let frozen = std::sync::Arc::new(super::super::interaction_chart_selection::FrozenDetails {
        trace: VecDeque::new(),
        samples: stats.recent_events(),
        catalog: crate::test_fixtures::catalog(),
    });
    let mut builder = super::super::interaction_chart_selection::Builder::new(frozen);
    let rows = Fixture::styled_lines(&plot, Some(&mut builder));
    let mut timeline = Vec::new();
    let mut memory = Vec::new();
    for (row, line) in rows.iter().enumerate() {
        crate::document::actions::validate_spans(&line.text, &line.actions).unwrap();
        for action in &line.actions {
            let entry = (plot_column(&line.text, action.start), action.id);
            if row < TIMELINE_ROWS {
                timeline.push(entry);
            } else {
                assert!((TIMELINE_ROWS + 1..=TIMELINE_ROWS + MEMORY_ROWS).contains(&row));
                assert!(!action.hover);
                memory.push(entry);
            }
        }
    }
    let dotted = plot.memory_dots.iter().filter(|dots| **dots != 0).count();
    assert_eq!(memory.len(), dotted);
    assert!(memory.len() >= plot.columns);
    let counts: Vec<_> = (0..plot.columns)
        .map(|column| plot.column_members(column).len())
        .collect();
    let provider = builder.finish();
    crate::worker::WorkerJob::spawn("Memory column selection test", move |permit| {
        for (column, id) in &memory {
            let mut expected: Vec<_> = timeline
                .iter()
                .chain(memory.iter())
                .filter(|(other, _)| other == column)
                .map(|(_, id)| *id)
                .collect();
            expected.sort_unstable_by_key(|id| id.0);
            assert_eq!(provider.related_actions(*id, permit)?, expected);
            let list = provider.prepare(*id, permit)?;
            assert!(
                list.projection
                    .text
                    .contains(&format!("{} retained contributors", counts[*column]))
            );
        }
        // A timeline cell links to the memory cells of its own column.
        for (column, id) in &timeline {
            let related = provider.related_actions(*id, permit)?;
            for (other, memory_id) in &memory {
                assert_eq!(related.contains(memory_id), other == column);
            }
        }
        Ok(())
    })
    .wait_result()
    .unwrap();
}

/// Idle samples never become interaction records: the same input with
/// sampling on and off yields identical ordinals, statistics and timeline.
#[test]
fn idle_memory_samples_leave_records_statistics_and_timeline_unchanged() {
    let mut off = Statistics::default();
    let mut on = Statistics::default();
    for index in 0..300u32 {
        let us = u64::from(50 + index * 37 % 9_000);
        let outcome = if index % 4 == 0 {
            Outcome::Coalesced
        } else {
            Outcome::Presented
        };
        for stats in [&mut off, &mut on] {
            stats.record(Kind::Key, outcome, Duration::from_micros(us));
            stats.record_memory(40_000 + index, 0, Instant::now());
        }
        for tick in 0..3 {
            on.record_idle_memory(
                index * 1500 + tick * 500,
                39_000 + index * 2,
                Instant::now(),
            );
        }
    }
    assert_eq!(on.idle_memory.len(), 900);
    assert_eq!(on.version, off.version);
    assert_eq!(on.counts, off.counts);
    assert_eq!(on.presented, off.presented);
    let events = |stats: &Statistics| {
        stats
            .recent_events()
            .iter()
            .map(|event| (event.ordinal, event.kind, event.outcome, event.elapsed_us))
            .collect::<Vec<_>>()
    };
    assert_eq!(events(&on), events(&off));
    for columns in [38, 78] {
        let left = Fixture::plot(&on.recent, on.version, columns);
        let right = Fixture::plot(&off.recent, off.version, columns);
        assert_eq!(Fixture::lines(&left), Fixture::lines(&right));
        assert_eq!(left.members, right.members);
    }
    let dump = |stats: &Statistics| {
        let value: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        (
            value["recent_samples"].clone(),
            value["lifetime_counts"].clone(),
        )
    };
    assert_eq!(dump(&on), dump(&off));
    let exported: serde_json::Value = serde_json::from_str(&on.dump_json()).unwrap();
    let idle = exported["memory"]["idle_samples"].as_array().unwrap();
    assert_eq!(idle.len(), 900);
    assert_eq!(idle[1]["at_ms"], 500);
    assert_eq!(idle[1]["memory_kib"], 39_000);
    let snapshot = on.snapshot(100).projection;
    assert!(snapshot.contains("900 idle samples over 7 min 29 s"));
    assert!(!off.snapshot(100).projection.contains("idle samples"));
}

#[test]
fn idle_memory_ring_is_bounded_and_warm_wrapping_allocates_nothing() {
    let mut stats = Statistics::default();
    stats.record_idle_memory(0, 1, Instant::now());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for index in 1..(IDLE_MEMORY_CAPACITY as u32 * 2) {
            stats.record_idle_memory(index * 500, 1 + index, Instant::now());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(stats.idle_memory.len(), IDLE_MEMORY_CAPACITY);
    assert_eq!(stats.latest_memory_kib, IDLE_MEMORY_CAPACITY as u32 * 2);
    for width in [54usize, 100] {
        let lines = idle_memory_strip(&stats.idle_memory, width - 16 - IDLE_SCALE_WIDTH);
        for line in &lines {
            assert!(
                unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= width - 2,
                "{line:?}"
            );
        }
        let plotted: usize = lines
            .iter()
            .map(|line| {
                line.text
                    .chars()
                    .filter(|c| MEMORY_GLYPHS.contains(c))
                    .count()
            })
            .sum();
        assert_eq!(
            plotted,
            width - 16 - IDLE_SCALE_WIDTH,
            "one point per column"
        );
    }
}

/// Exactly one button shows; it runs its named command and opens no
/// inspection preview.
#[test]
fn memory_sampling_button_names_the_applicable_command() {
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
    for (sampling, label, command) in [
        (false, "[Start memory sampling]", START_MEMORY_SAMPLING),
        (true, "[Stop memory sampling]", STOP_MEMORY_SAMPLING),
    ] {
        let projection =
            Fixture::snapshot(&stats, 100, sampling, Vec::new(), &HashMap::new(), None).projection;
        assert!(projection.contains(label));
        assert!(!projection.contains(if sampling {
            "[Start memory sampling]"
        } else {
            "[Stop memory sampling]"
        }));
        let start = projection.text.find(label).unwrap();
        let id = projection.actions.at(start + 1).expect("button action");
        let provider = projection.actions.provider.as_ref().unwrap();
        assert_eq!(provider.button(id), Some(command));
        assert!(!provider.preview_on_point(id));
        assert!(
            provider
                .prepare(id, &crate::worker::WorkerPermit::for_test())
                .is_err()
        );
    }
}

#[test]
fn ordinal_plot_retains_density_and_nested_rolling_percentile_bands() {
    let mut stats = Statistics::default();
    for (us, count) in [(4, 50), (100, 25), (1000, 20), (50_000, 5)] {
        for _ in 0..count {
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
        }
    }
    let plot = Fixture::plot(&stats.recent, stats.version, 1);
    assert_eq!(plot.cells.iter().map(|cell| cell.count).sum::<u32>(), 100);
    assert_eq!(plot.cells[TIMELINE_ROWS - 1].count, 50);
    assert_eq!(plot.cells[timeline_row(4) / 4].band, TimelineBand::P50);
    assert_eq!(plot.cells[timeline_row(100) / 4].band, TimelineBand::P75);
    assert_eq!(plot.cells[timeline_row(1000) / 4].band, TimelineBand::P95);
    assert_eq!(plot.cells[0].band, TimelineBand::None);
    let snapshot = stats.snapshot(54);
    assert!(
        snapshot.projection.find("Recent events").unwrap()
            < snapshot.projection.find("Lifetime outcomes").unwrap()
    );
}

#[test]
fn explicit_json_export_preserves_paired_observations_and_missing_feedback() {
    let mut stats = Statistics::default();
    stats.record_with_feedback(
        Kind::Key,
        Outcome::Presented,
        Duration::from_micros(20_000),
        Some(Duration::from_micros(5_000)),
    );
    stats.record(Kind::Wheel, Outcome::Cancelled, Duration::from_micros(30));
    stats.record_with_feedback(
        Kind::Mouse,
        Outcome::Coalesced,
        Duration::from_micros(120),
        Some(Duration::from_micros(80)),
    );
    stats.record(Kind::Paste, Outcome::InputDropped, Duration::ZERO);
    stats.record(Kind::Resize, Outcome::Dropped, Duration::ZERO);
    let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(exported["schema_version"], 2);
    assert_eq!(exported["lifetime_records"], 5);
    assert_eq!(exported["units"], "microseconds");
    assert_eq!(exported["process_id"], std::process::id());
    assert!(exported["captured_at_unix_ms"].is_u64());
    let pairs = exported["recent_samples"].as_array().unwrap();
    assert_eq!(pairs[0]["kind"], "key");
    assert_eq!(pairs[0]["completed_result_us"], 20_000);
    assert_eq!(pairs[0]["first_response_us"], 5_000);
    assert_eq!(pairs[1]["outcome"], "cancelled");
    assert_eq!(pairs[1]["outcome_elapsed_us"], 30);
    assert!(pairs[1]["completed_result_us"].is_null());
    assert!(pairs[1]["first_response_us"].is_null());
    assert_eq!(pairs[2]["first_response_us"], 80);
    assert!(pairs[2]["completed_result_us"].is_null());
    assert_eq!(pairs[3]["outcome"], "input_dropped");
    assert_eq!(pairs[4]["outcome"], "telemetry_dropped");
    let histogram = &exported["histogram"];
    assert_eq!(histogram["completed_result_counts"][bucket(20_000)], 1);
    assert_eq!(histogram["first_response_counts"][bucket(5_000)], 1);
    assert_eq!(histogram["first_response_counts"][bucket(80)], 1);
    assert_eq!(
        stats.feedback_counts[Kind::Wheel as usize][Outcome::Cancelled as usize],
        0
    );
    assert!(!stats.snapshot(100).projection.contains("first_response"));
    assert!(!stats.snapshot(100).projection.contains("First response"));
}

#[test]
fn paired_recording_keeps_feedback_lifetime_counts_without_allocations() {
    let mut stats = Statistics::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for index in 0..RECENT_CAPACITY * 3 {
            stats.record_with_feedback(
                Kind::Mouse,
                Outcome::Presented,
                Duration::from_micros(index as u64),
                Some(Duration::from_micros(index as u64 / 2)),
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(stats.recent.len(), RECENT_CAPACITY);
    assert_eq!(
        stats.first_response.iter().sum::<u64>(),
        (RECENT_CAPACITY * 3) as u64
    );
    assert_eq!(
        stats.feedback_counts[Kind::Mouse as usize][Outcome::Presented as usize],
        (RECENT_CAPACITY * 3) as u64
    );
    let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(
        exported["recent_samples"][0]["record_ordinal"],
        RECENT_CAPACITY * 2 + 1
    );
    assert_eq!(
        exported["recent_samples"][0]["first_response_us"],
        RECENT_CAPACITY
    );
    assert_eq!(
        exported["recent_samples"][RECENT_CAPACITY - 1]["record_ordinal"],
        RECENT_CAPACITY * 3
    );
}
#[test]
fn event_types_survive_shared_braille_cells_and_frozen_projection() {
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
    stats.record(Kind::Mouse, Outcome::Presented, Duration::from_micros(100));
    let plot = Fixture::plot(&stats.recent, stats.version, 1);
    let cell = &plot.cells[timeline_row(100) / 4];
    assert_eq!(cell.face(), faces::STATS_MIXED);
    assert!(
        origin_legend(&stats.recent, &plot)
            .iter()
            .any(|line| line.text.contains("Mixed"))
    );
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
    let plot = Fixture::plot(&stats.recent, stats.version, 1);
    assert_eq!(plot.cells[timeline_row(100) / 4].face(), Kind::Key.face());
    let frozen = stats.snapshot(54).projection;
    assert!(!frozen.appearance.is_empty());
    assert!(
        frozen
            .appearance
            .iter()
            .all(|span| frozen.text.is_char_boundary(span.start)
                && frozen.text.is_char_boundary(span.end))
    );
    let text = frozen.text.clone();
    stats.record(Kind::Worker, Outcome::Presented, Duration::from_millis(50));
    assert_eq!(
        frozen.text, text,
        "the displayed snapshot cannot consult live telemetry"
    );
}

#[test]
fn event_identity_is_distinct_from_completion_ordinal_and_details_are_last() {
    let mut stats = Statistics::default();
    for id in [91, 7] {
        stats.record_event_with_feedback(
            Some(crate::event_trace::EventId(id)),
            Kind::Key,
            Outcome::Presented,
            Duration::from_millis(2),
            None,
        );
    }
    let events = stats.recent_events();
    assert_eq!(
        events
            .iter()
            .map(|sample| (sample.ordinal, sample.event_id.unwrap().0))
            .collect::<Vec<_>>(),
        vec![(1, 91), (2, 7)]
    );
    let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
    assert_eq!(dump["recent_samples"][0]["event_id"], 91);
    let report = Fixture::snapshot(
        &stats,
        54,
        false,
        vec![
            OrgNode::new(None, "Trace transport"),
            OrgNode::new(None, "Slowest interaction spans"),
        ],
        &HashMap::new(),
        None,
    );
    let last = report.projection.text.rsplit_once("\n* ").unwrap().1;
    assert!(last.starts_with("Slowest interaction spans\n"), "{last}");
}
#[test]
fn percentiles_are_background_bands_and_event_color_is_independent_of_latency() {
    let mut stats = Statistics::default();
    for us in [10, 100, 1_000, 10_000] {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
    }
    let plot = Fixture::plot(&stats.recent, stats.version, 1);
    let styled = plot.styled_lines();
    for face in [faces::STATS_P50, faces::STATS_P75, faces::STATS_P95] {
        assert!(
            styled
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.background == Some(face))
        );
    }
    for (row, line) in styled.iter().take(TIMELINE_ROWS).enumerate() {
        assert!(!line.text.chars().any(|ch| matches!(ch, '─' | '┈' | '╌')));
        if plot.cells[row].count != 0 {
            let start = axis_column(&line.text) + timeline_axis(&line.text).unwrap().1.len_utf8();
            let end = start + line.text[start..].chars().next().unwrap().len_utf8();
            assert!(line.faces.iter().any(|span| span.start <= start
                && span.end >= end
                && span.face == Kind::Key.face()));
        }
    }
}

#[test]
fn cancelled_permit_stops_before_timeline_row_text_is_built() {
    let mut stats = Statistics::default();
    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
    let plot = Fixture::plot(&stats.recent, stats.version, 24);
    let rows = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = std::sync::Arc::clone(&rows);
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
    let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(0);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(0);
    let job = crate::worker::WorkerJob::spawn_service("cancel row text test", move |permit| {
        started_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
        let result = plot.lines(permit, Some(&observed));
        done_tx.send(result.is_err()).unwrap();
        Ok(())
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    job.cancel();
    resume_tx.send(()).unwrap();
    assert!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(rows.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn context_records_use_the_supplied_cancellation_check() {
    let mut stats = Statistics::default();
    for _ in 0..600 {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(1));
    }
    let mut checks = 0;
    let result = stats.context_records_checked(&mut || {
        checks += 1;
        if checks == 2 {
            Err("cancelled")
        } else {
            Ok(())
        }
    });
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(checks, 2);
    let checked = stats
        .context_records_checked(&mut || Ok::<_, String>(()))
        .unwrap();
    let normal = stats
        .context_records(&crate::worker::WorkerPermit::for_test())
        .unwrap();
    assert_eq!(checked.len(), normal.len());
}

#[test]
fn statistics_dump_checks_cancellation_during_preparation_and_serialization() {
    let mut stats = Statistics::default();
    for _ in 0..600 {
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(1));
    }
    for stop_at in [2, 6] {
        let mut checks = 0;
        let result = stats.dump_json_checked(&mut || {
            checks += 1;
            if checks == stop_at {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(checks, stop_at);
    }
}
