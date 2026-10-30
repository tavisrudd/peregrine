use super::*;

/// A nested outline, one entry per line: `(line, depth, parent)`.
struct Outline {
    entries: Vec<(usize, usize, Option<usize>)>,
    point: usize,
    top: usize,
    rows: usize,
    holds: bool,
}

impl Outline {
    fn new() -> Self {
        // alpha (line 10) > inner (line 20); beta (line 60), top level.
        Self {
            entries: vec![(10, 1, None), (20, 2, Some(0)), (60, 1, None)],
            point: 25,
            top: 22,
            rows: 10,
            holds: true,
        }
    }
}

impl HeaderOutline for Outline {
    fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize> {
        let line = match anchor {
            HeaderAnchor::Point => self.point,
            HeaderAnchor::WindowStart => self.top,
        };
        let index = self
            .entries
            .partition_point(|entry| entry.0 <= line)
            .checked_sub(1)?;
        // A line after alpha's body (line 40 on) is at top level.
        (line < 40 || index == 2).then_some(index)
    }

    fn outline_parent(&self, entry: usize) -> Option<usize> {
        self.entries[entry].2
    }

    fn entry_on_screen(&self, entry: usize) -> bool {
        (self.top..self.top + self.rows).contains(&self.entries[entry].0)
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        label.push_str(["alpha", "inner", "beta"][entry]);
        (self.entries[entry].0, self.entries[entry].1)
    }

    fn header_may_hold(&self) -> bool {
        self.holds
    }
}

struct LinkedOutline {
    entry: Option<usize>,
    facts: [HeaderLinks; 2],
}
impl HeaderOutline for LinkedOutline {
    fn header_visibility(&self) -> HeaderVisibility {
        HeaderVisibility::Always
    }
    fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
        self.entry
    }
    fn outline_parent(&self, _: usize) -> Option<usize> {
        None
    }
    fn entry_on_screen(&self, _: usize) -> bool {
        false
    }
    fn entry_segment(&self, _: usize, label: &mut String) -> (usize, usize) {
        label.push_str("TODO Prefix :: 子-é same tail");
        (17, 1)
    }
    fn entry_links(&self, entry: usize) -> Option<HeaderLinks> {
        Some(self.facts[entry].clone())
    }
}
fn linked_outline() -> LinkedOutline {
    let doc = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "* Heading\n",
        std::path::Path::new("links.org"),
    );
    let make = |target: &str| HeaderLinks {
        revision: doc.revision(),
        label_prefix: 5,
        links: vec![crate::render::TitleLink {
            plain: 10..16,
            target: target.into(),
            offset: 2,
        }]
        .into(),
    };
    LinkedOutline {
        entry: Some(0),
        facts: [make("file:a.org"), make("file:b.org")],
    }
}
#[test]
fn inline_faces_are_cached_clipped_and_invalidated_independently_of_labels() {
    use std::cell::Cell;
    struct StyledOutline {
        revision: crate::document::PreparedRevision,
        preparations: Cell<usize>,
        heading: usize,
        visible: bool,
        colour: [u8; 3],
    }
    impl HeaderOutline for StyledOutline {
        fn header_visibility(&self) -> HeaderVisibility {
            HeaderVisibility::Always
        }
        fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
            self.visible.then_some(0)
        }
        fn outline_parent(&self, _: usize) -> Option<usize> {
            None
        }
        fn entry_on_screen(&self, _: usize) -> bool {
            false
        }
        fn entry_segment(&self, _: usize, label: &mut String) -> (usize, usize) {
            label.push_str("pré 界 ms tail");
            (self.heading, 1)
        }
        fn entry_face_key(&self, _: usize) -> Option<(crate::document::PreparedRevision, usize)> {
            Some((self.revision.clone(), self.heading))
        }
        fn entry_faces(&self, _: usize, label: &str, faces: &mut Vec<HeaderFace>) {
            self.preparations.set(self.preparations.get() + 1);
            let start = label.find("ms").unwrap();
            faces.push(HeaderFace {
                start,
                end: start + 2,
                fg: Some(self.colour),
                bg: None,
                attrs: pere_render::Face::ITALIC,
            });
        }
    }
    let mut outline = StyledOutline {
        revision: crate::document::OutlineDocument::org("one").revision(),
        preparations: Cell::new(0),
        heading: 0,
        visible: true,
        colour: [17, 37, 59],
    };
    let now = Instant::now();
    let mut header = HeaderLine::default();
    let mut canvas = Canvas::new(100, 1);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 1,
    };
    header.draw(&outline, &mut canvas, rect, now);
    let start = label_width("pré 界 ");
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[start].fg),
        Some(outline.colour)
    );
    assert_ne!(canvas.row(0)[start].attrs & pere_render::Face::ITALIC, 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            header.draw(&outline, &mut canvas, rect, now);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        outline.preparations.get(),
        1,
        "refresh misses also reuse faces"
    );
    let narrow = Rect {
        width: start + 2,
        ..rect
    };
    header.draw(&outline, &mut canvas, narrow, now);
    assert_eq!(
        outline.preparations.get(),
        1,
        "fitting does not prepare faces"
    );
    assert_eq!(
        canvas.row_text(0).chars().filter(|ch| *ch == '…').count(),
        1
    );
    assert_ne!(
        canvas.palette.rgb_of(canvas.row(0)[narrow.width - 1].fg),
        Some(outline.colour)
    );
    outline.heading = 1;
    header.draw(&outline, &mut canvas, rect, now);
    assert_eq!(outline.preparations.get(), 2);
    outline.heading = 0;
    header.draw(&outline, &mut canvas, rect, now);
    assert_eq!(
        outline.preparations.get(),
        2,
        "revisited headings stay prepared"
    );
    outline.revision = crate::document::OutlineDocument::org("two").revision();
    outline.colour = [71, 83, 97];
    header.draw(&outline, &mut canvas, rect, now);
    assert_eq!(outline.preparations.get(), 3);
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[start].fg),
        Some(outline.colour)
    );
    outline.visible = false;
    header.note_pace(Some(now + FAST_SCROLL_GAP));
    assert!(
        !header.refresh(&outline, now),
        "ordinary shrinking holds its snapshot"
    );
    faces::show_emphasis_markers();
    assert!(
        header.refresh(&outline, now),
        "a new theme cannot hold old RGB faces"
    );
    assert!(header.segments().is_empty());
    faces::activate(&[]);
}

#[test]
fn embedded_header_links_keep_individual_faces_and_hover_without_allocations() {
    let mut outline = linked_outline();
    let mut links = outline.facts[0].links.to_vec();
    links.push(crate::render::TitleLink {
        plain: 17..21,
        target: "file:second.org".into(),
        offset: 30,
    });
    outline.facts[0].links = links.into();
    let now = Instant::now();
    let mut header = HeaderLine::default();
    let mut canvas = Canvas::new(100, 1);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 1,
    };
    header.draw(&outline, &mut canvas, rect, now);
    let first = header.embedded_hits[0].start;
    let second = header.embedded_hits[1].start;
    assert_eq!(canvas.row_text(0).trim(), "TODO Prefix :: 子-é same tail");
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[first].fg),
        faces::LINK.fg
    );
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[second].fg),
        faces::LINK.fg
    );
    assert_eq!(canvas.row(0)[0].attrs & pere_render::Face::UNDERLINE, 0);
    assert_ne!(canvas.row(0)[first].attrs & pere_render::Face::UNDERLINE, 0);
    assert_ne!(
        canvas.row(0)[second].attrs & pere_render::Face::UNDERLINE,
        0
    );
    for column in [first, second] {
        assert!(header.set_pointer_hover(Some(column)));
        assert_eq!(
            header.hover(),
            None,
            "embedded hover must not underline the headline"
        );
        header.draw(&outline, &mut canvas, rect, now);
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[column].bg),
            faces::LINK_HOVER.bg
        );
        let other = if column == first { second } else { first };
        assert_ne!(canvas.row(0)[other].bg, canvas.row(0)[column].bg);
        assert_ne!(canvas.row(0)[0].bg, canvas.row(0)[column].bg);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            for column in [first, second] {
                header.set_pointer_hover(Some(column));
                header.draw(&outline, &mut canvas, rect, now);
            }
        }
    });
    assert_eq!(allocations, 0);
    assert!(header.set_pointer_hover(Some(0)));
    assert_eq!(header.hover(), Some(17));
    assert!(header.set_pointer_hover(None));
    assert!(!header.has_hover());
    // Clipped labels paint only surviving link cells, never the ellipsis.
    let narrow = Rect {
        width: first + 2,
        ..rect
    };
    header.draw(&outline, &mut canvas, narrow, now);
    let last = narrow.width - 1;
    assert!(!header.embedded_at(last));
    assert_eq!(canvas.row(0)[last].attrs & pere_render::Face::UNDERLINE, 0);
}

#[test]
fn embedded_links_keep_held_identity_and_reject_new_snapshots() {
    let mut outline = linked_outline();
    let mut header = HeaderLine::default();
    let now = Instant::now();
    header.refresh(&outline, now);
    header.lay_out(100);
    let revision = outline.facts[0].revision.clone();
    let column = header.embedded_hits[0].start;
    assert_eq!(
        header.link_hit(column, &revision).unwrap().target,
        "file:a.org"
    );
    assert_eq!(header.hit(0), Some(17));
    header.note_pace(Some(now + FAST_SCROLL_GAP));
    outline.entry = None;
    header.refresh(&outline, now);
    header.lay_out(100);
    assert_eq!(
        header.link_hit(column, &revision).unwrap().target,
        "file:a.org"
    );
    outline.entry = Some(1);
    assert!(header.refresh(&outline, now));
    header.lay_out(100);
    assert_eq!(
        header.link_hit(column, &revision).unwrap().target,
        "file:b.org"
    );
    let other = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "* Other\n",
        std::path::Path::new("links.org"),
    );
    assert!(header.link_hit(column, &other.revision()).is_none());
    for width in 0..30 {
        header.lay_out(width);
        for hit in &header.embedded_hits {
            assert!(hit.end <= width);
            assert!(hit.start < hit.end);
        }
        // The fitted ellipsis is chrome, never part of an embedded target.
        if let Some((_, LabelFit::Cut { width: fitted, .. })) =
            header.cache.as_deref().expect("laid out").fits.first()
        {
            if *fitted > 0 {
                assert!(header.link_hit(fitted - 1, &revision).is_none());
            }
        }
    }
}
#[test]
fn cleared_and_shortened_breadcrumbs_release_inactive_link_snapshots() {
    let outline = linked_outline();
    let mut deep = Breadcrumb::default();
    for _ in 0..3 {
        deep.push().2.push_str("label");
        deep.links[deep.len - 1] = Some(outline.facts[0].clone());
    }
    let mut shown = Breadcrumb::default();
    shown.copy_from(&deep);
    deep.clear();
    assert!(deep.links.iter().all(Option::is_none));
    deep.push().2.push_str("short");
    shown.copy_from(&deep);
    assert_eq!(shown.len, 1);
    assert!(shown.links.iter().all(Option::is_none));
    assert_eq!(shown.slots.len(), 3, "reusable label storage survives");
}

#[test]
fn warmed_linked_refresh_layout_and_holds_allocate_nothing() {
    let mut outline = linked_outline();
    let mut header = HeaderLine::default();
    let now = Instant::now();
    let run = |header: &mut HeaderLine, outline: &mut LinkedOutline| {
        for width in [100, 54] {
            for entry in [Some(0), Some(1), None, Some(0)] {
                outline.entry = entry;
                header.note_pace(Some(now + FAST_SCROLL_GAP));
                header.refresh(outline, now);
                header.lay_out(width);
            }
        }
    };
    run(&mut header, &mut outline);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            run(&mut header, &mut outline);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
#[ignore = "release affected-path measurement"]
fn linked_header_layout_harness() {
    let mut outline = linked_outline();
    let now = Instant::now();
    for width in [100, 54] {
        let started = Instant::now();
        let mut total_allocations = 0;
        for _ in 0..1000 {
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                let mut header = HeaderLine::default();
                header.refresh(&outline, now);
                header.lay_out(width);
                std::hint::black_box(header);
            });
            total_allocations += allocations;
        }
        println!(
            "linked_header_cold width={width} ns_per_layout={} allocations_per_layout={}",
            started.elapsed().as_nanos() / 1000,
            total_allocations / 1000
        );
        let mut header = HeaderLine::default();
        header.refresh(&outline, now);
        header.lay_out(width);
        let started = Instant::now();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..10000 {
                outline.entry = Some(0);
                header.refresh(&outline, now);
                header.lay_out(width);
                std::hint::black_box(&header);
            }
        });
        assert_eq!(allocations, 0);
        println!(
            "linked_header_warm width={width} ns_per_refresh={} allocations={allocations}",
            started.elapsed().as_nanos() / 10000
        );
    }
}

fn labels(header: &HeaderLine) -> Vec<&str> {
    header
        .segments()
        .iter()
        .map(|segment| segment.2.as_str())
        .collect()
}

fn at(start: Instant, millis: u64) -> Instant {
    start + Duration::from_millis(millis)
}

#[test]
fn last_equal_width_header_is_narrowed_and_hits_follow_fitted_labels() {
    let segments = vec![(1, 1, "abcd".into()), (2, 2, "efgh".into())];
    let (text, hits) = laid_out(&segments, 10, None);
    assert_eq!(pere_text::strip_ansi(&text), "abcd › ef…");
    assert_eq!(
        (hits[0].start, hits[0].end, hits[1].start, hits[1].end),
        (0, 4, 7, 10)
    );
    let (tiny, hits) = laid_out(&segments, 0, None);
    assert!(!pere_text::strip_ansi(&tiny).is_empty());
    assert_eq!(
        hits.len(),
        1,
        "minimum one-cell label remains canvas-clipped"
    );
}

#[test]
fn names_the_enclosing_entries_whose_rows_are_off_screen() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    assert!(header.refresh(&outline, start));
    assert_eq!(labels(&header), ["alpha", "inner"]);
    outline.top = 15;
    assert!(header.refresh(&outline, start));
    assert_eq!(labels(&header), ["alpha"]);
    assert!(!header.refresh(&outline, start), "unchanged");
}

#[test]
fn document_headers_omit_visible_org_and_markdown_parents() {
    use crate::{
        document::OutlineDocument,
        mode::{MARKDOWN_MODE, ORG_MODE},
    };
    for (mode, source, filename) in [
        (&ORG_MODE, "* Parent\n** Child\nBody.\n", "header.org"),
        (&MARKDOWN_MODE, "# Parent\n## Child\nBody.\n", "header.md"),
    ] {
        let path = std::path::Path::new(filename);
        let document = OutlineDocument::from_source(mode, source, path);
        let mut app = super::super::App::from_document(&document, path, 100, 30);
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap();
        app.top = 0;
        let child = app.header_entry(HeaderAnchor::Point).unwrap();
        assert!(app.entry_on_screen(child));
        assert!(app.entry_on_screen(app.outline_parent(child).unwrap()));
        app.with_header(|header, app| {
            header.refresh(app, Instant::now());
            assert!(header.segments().is_empty());
        });
    }
}

#[test]
fn a_changing_breadcrumb_draws_without_allocating_once_warm() {
    use crate::alloc_count::count_allocations;
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    let mut canvas = Canvas::new(80, 3);
    // (point, top): alpha > inner, then alpha, nothing, beta, and back;
    // at 80 columns and at 12, where the labels shorten.
    let states = [(25, 22), (25, 15), (45, 40), (65, 70), (25, 22)];
    let mut sweep = |header: &mut HeaderLine, canvas: &mut Canvas| {
        for width in [80, 12] {
            for (point, top) in states {
                outline.point = point;
                outline.top = top;
                header.draw(
                    &outline,
                    canvas,
                    Rect {
                        x: 0,
                        y: 0,
                        width,
                        height: 1,
                    },
                    start,
                );
            }
        }
    };
    sweep(&mut header, &mut canvas);
    let ((), count) = count_allocations(|| sweep(&mut header, &mut canvas));
    assert_eq!(count, 0, "a warm header allocated");
    assert_eq!(labels(&header), ["alpha", "inner"]);
}

#[test]
fn a_very_deep_breadcrumb_keeps_the_first_and_the_current_names() {
    let segments: Vec<Segment> = (1..=59)
        .map(|level| (level, level, format!("Level {level}")))
        .collect();
    for width in [100, 54, 30] {
        let (text, hits) = laid_out(&segments, width, None);
        let plain = pere_text::strip_ansi(&text);
        assert_eq!(label_width(&plain), width, "{plain:?}");
        assert!(plain.starts_with("Level 1"), "{width}: {plain:?}");
        assert!(plain.trim_end().ends_with("Level 59"), "{width}: {plain:?}");
        assert_eq!(hits.last().map(|hit| hit.offset), Some(59));
    }
}

#[test]
fn slow_motion_shows_a_shrinking_breadcrumb_at_once() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    header.refresh(&outline, start);
    // Not scrolling fast: point reaches top level, and the header
    // follows at once.
    header.note_pace(None);
    outline.point = 45;
    outline.top = 40;
    assert!(header.refresh(&outline, at(start, 10)));
    assert!(header.segments().is_empty());
    assert_eq!(header.due(), None);
    // Fast scrolling that has ended holds nothing either.
    outline.point = 25;
    outline.top = 22;
    header.refresh(&outline, at(start, 20));
    header.note_pace(Some(at(start, 30)));
    outline.top = 15;
    assert!(header.refresh(&outline, at(start, 30)));
    assert_eq!(labels(&header), ["alpha"]);
}

#[test]
fn fast_scrolling_holds_a_shrinking_breadcrumb_for_the_hold() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    header.refresh(&outline, start);
    header.note_pace(Some(at(start, 1000)));
    // Point leaves alpha for top level while scrolling fast: held.
    outline.point = 45;
    outline.top = 40;
    let held = at(start, 10);
    assert!(!header.refresh(&outline, held));
    assert_eq!(labels(&header), ["alpha", "inner"]);
    assert_eq!(header.due(), Some(held + HEADER_HOLD));
    let last = held + HEADER_HOLD - Duration::from_millis(1);
    assert!(!header.refresh(&outline, last));
    assert!(header.refresh(&outline, held + HEADER_HOLD));
    assert!(header.segments().is_empty());
    assert_eq!(
        header.due(),
        Some(at(start, 1000)),
        "the top row anchor ends with the fast scrolling"
    );
}

#[test]
fn a_hold_ends_when_fast_scrolling_ends_or_the_breadcrumb_changes() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    header.refresh(&outline, start);
    header.note_pace(Some(at(start, 50)));
    outline.top = 15;
    assert!(!header.refresh(&outline, at(start, 10)));
    assert_eq!(
        header.due(),
        Some(at(start, 50)),
        "fast scrolling ends first"
    );
    assert!(header.refresh(&outline, at(start, 50)));
    assert_eq!(labels(&header), ["alpha"]);
    // A breadcrumb that grows or changes is never held.
    header.note_pace(Some(at(start, 1000)));
    outline.point = 25;
    outline.top = 22;
    assert!(header.refresh(&outline, at(start, 60)));
    assert_eq!(labels(&header), ["alpha", "inner"]);
    outline.point = 65;
    outline.top = 65;
    assert!(header.refresh(&outline, at(start, 70)));
    assert_eq!(labels(&header), ["beta"]);
}

#[test]
fn a_due_hold_expires_without_a_refresh_and_is_not_held_again() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    header.refresh(&outline, start);
    header.note_pace(Some(at(start, 10_000)));
    outline.top = 15;
    assert!(!header.refresh(&outline, at(start, 10)));
    let due = at(start, 10) + HEADER_HOLD;
    assert!(!header.expire(due - Duration::from_millis(1)));
    assert_eq!(header.due(), Some(due));
    // A frame that does not draw the header: the hold still ends.
    assert!(header.expire(due));
    assert_eq!(header.due(), None);
    assert!(!header.expire(due + HEADER_HOLD));
    // Still scrolling fast, the next refresh shows the current state
    // instead of holding again.
    assert!(header.refresh(&outline, due + HEADER_HOLD));
    assert_eq!(labels(&header), ["alpha"]);
    assert_eq!(header.due(), Some(at(start, 10_000)));
}

#[test]
fn the_tree_is_never_held() {
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    header.refresh(&outline, start);
    header.note_pace(Some(at(start, 1000)));
    outline.holds = false;
    outline.top = 15;
    assert!(header.refresh(&outline, at(start, 10)));
    assert_eq!(labels(&header), ["alpha"]);
}

#[test]
fn fast_scrolling_follows_the_top_row_and_stopping_returns_to_point() {
    let start = Instant::now();
    let mut outline = Outline::new();
    outline.holds = false;
    let mut header = HeaderLine::default();
    // At rest the header follows point (line 25: alpha > inner), though
    // the top row (line 65) is in beta.
    outline.top = 65;
    header.refresh(&outline, start);
    assert_eq!(header.due(), None);
    // Fast scrolling down: the top row's section, not point's. A line
    // 45 point is above any heading, which would be empty.
    outline.point = 45;
    header.note_pace(Some(at(start, 150)));
    outline.top = 62;
    assert!(header.refresh(&outline, at(start, 50)));
    assert_eq!(labels(&header), ["beta"]);
    // Fast scrolling up leaves point on the bottom row; the header
    // still shows the top row's section.
    outline.point = 70;
    outline.top = 22;
    assert!(header.refresh(&outline, at(start, 60)));
    assert_eq!(labels(&header), ["alpha", "inner"]);
    // The end of the fast scrolling is a deadline, with no hold.
    assert_eq!(header.due(), Some(at(start, 150)));
    assert!(!header.expire(at(start, 149)));
    assert!(header.expire(at(start, 150)));
    assert_eq!(header.due(), None, "no further wakeup");
    // The next refresh follows point: beta (line 70).
    assert!(header.refresh(&outline, at(start, 150)));
    assert_eq!(labels(&header), ["beta"]);
    // Without scrolling fast, the top row never matters.
    header.note_pace(None);
    outline.top = 22;
    assert!(!header.refresh(&outline, at(start, 160)));
    assert_eq!(header.due(), None);
}

#[test]
fn a_warm_header_follows_the_top_row_without_allocating() {
    use crate::alloc_count::count_allocations;
    let start = Instant::now();
    let mut outline = Outline::new();
    let mut header = HeaderLine::default();
    let mut canvas = Canvas::new(80, 3);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 1,
    };
    let mut sweep = |header: &mut HeaderLine, canvas: &mut Canvas| {
        for (fast, top) in [(true, 22), (true, 65), (false, 65), (true, 22), (false, 22)] {
            outline.top = top;
            header.note_pace(fast.then(|| at(start, 100)));
            header.draw(&outline, canvas, rect, start);
            header.expire(at(start, 100));
        }
    };
    sweep(&mut header, &mut canvas);
    let ((), count) = count_allocations(|| sweep(&mut header, &mut canvas));
    assert_eq!(count, 0, "a warm header allocated");
}

#[test]
fn hits_follow_the_drawn_row() {
    let start = Instant::now();
    let outline = Outline::new();
    let mut header = HeaderLine::default();
    let (row, hits) = header.row(&outline, 80, start);
    assert!(row.contains("alpha"));
    assert_eq!(hits.len(), 2);
    assert_eq!(header.hit(hits[1].start), Some(20));
    assert_eq!(header.hit(79), None);
    assert!(header.set_hover(Some(20)));
    assert!(header.row(&outline, 80, start).0.contains("\x1b[4minner"));
}
