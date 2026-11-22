use super::*;
use crate::tui::ScreenSize;
use crate::tui::window::{
    BodyMinimum, CandidateCapacity, LayoutCache, LayoutRequest, PanelSpace, ResponsivePolicy,
};
use std::cell::Cell;

fn inputs(width: usize) -> HeaderInputs {
    HeaderInputs {
        offset: 120,
        top: 12,
        projection: 1,
        outline: 2,
        folds: 3,
        narrowing: None,
        theme: 4,
        geometry: request(width).into(),
        pending: false,
        headerless: false,
    }
}

fn request(width: usize) -> LayoutRequest {
    LayoutRequest::for_screen(
        ScreenSize { width, height: 30 },
        PanelSpace {
            active: false,
            capacity: CandidateCapacity::Exact(0),
        },
        BodyMinimum(1),
        false,
    )
}

struct Outline {
    inputs: Cell<HeaderInputs>,
    lookups: Cell<usize>,
    visibility: Cell<usize>,
    ranges: Cell<usize>,
}

impl HeaderOutline for Outline {
    type Context<'a> = ();
    fn header_inputs(&self, _: HeaderAnchor) -> Option<HeaderInputs> {
        Some(self.inputs.get())
    }
    fn header_entry(&self, _: HeaderAnchor, _: &()) -> Option<usize> {
        self.lookups.set(self.lookups.get() + 1);
        Some(match self.inputs.get().offset {
            200..300 => 1,
            400..500 => 2,
            _ => 0,
        })
    }
    fn header_node_range(&self, entry: usize, offset: usize) -> Option<(usize, usize)> {
        self.ranges.set(self.ranges.get() + 1);
        Some(match entry {
            1 => (200, 300),
            2 => (400, 500),
            _ if offset < 200 => (100, 200),
            _ if offset < 400 => (300, 400),
            _ => (500, 900),
        })
    }
    fn outline_parent(&self, entry: usize, _: &()) -> Option<usize> {
        (entry != 0).then_some(0)
    }
    fn entry_on_screen(&self, _: usize, _: &()) -> bool {
        self.visibility.set(self.visibility.get() + 1);
        false
    }
    fn entry_segment(&self, entry: usize, label: &mut String, _: &()) -> (usize, usize) {
        label.push_str(["parent", "first child", "second child"][entry]);
        (entry, entry + 1)
    }
}

fn outline(width: usize) -> Outline {
    Outline {
        inputs: Cell::new(inputs(width)),
        lookups: Cell::new(0),
        visibility: Cell::new(0),
        ranges: Cell::new(0),
    }
}

#[test]
fn header_range_reuses_only_the_same_deepest_node() {
    for width in [100, 54] {
        let outline = outline(width);
        let mut header = HeaderLine::default();
        let now = Instant::now();
        assert!(header.refresh(&outline, now));
        for (offset, expected_node, expected_lookups) in [
            (130, 0, 1),
            (220, 1, 2),
            (250, 1, 2),
            (420, 2, 3),
            (450, 2, 3),
            (600, 0, 4),
            (650, 0, 4),
        ] {
            let before = (
                outline.lookups.get(),
                outline.visibility.get(),
                outline.ranges.get(),
            );
            let mut inputs = outline.inputs.get();
            inputs.offset = offset;
            outline.inputs.set(inputs);
            header.refresh(&outline, now);
            assert_eq!(outline.lookups.get(), expected_lookups);
            assert_eq!(header.reuse.unwrap().terminal, Some(expected_node));
            if before.0 == expected_lookups {
                assert_eq!(
                    (
                        outline.lookups.get(),
                        outline.visibility.get(),
                        outline.ranges.get()
                    ),
                    before
                );
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for offset in 650..700 {
                let mut inputs = outline.inputs.get();
                inputs.offset = offset;
                outline.inputs.set(inputs);
                assert!(!header.refresh(&outline, now));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(outline.lookups.get(), 4);
    }
}

#[test]
fn scrolling_top_reuses_section_but_rechecks_visibility() {
    for width in [100, 54] {
        let outline = outline(width);
        let mut header = HeaderLine::default();
        let now = Instant::now();
        header.refresh(&outline, now);
        let visibility = outline.visibility.get();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for step in 1..=20 {
                let mut inputs = outline.inputs.get();
                inputs.offset = 120 + step;
                inputs.top = 12 + step;
                outline.inputs.set(inputs);
                header.refresh(&outline, now);
            }
        });
        assert_eq!(outline.lookups.get(), 1);
        assert_eq!(outline.ranges.get(), 1);
        assert_eq!(outline.visibility.get(), visibility + 20);
        assert_eq!(allocations, 0);
    }
}

#[test]
fn every_header_and_layout_input_invalidates_without_allocating() {
    let outline = outline(100);
    let now = Instant::now();
    let mut header = HeaderLine::default();
    header.refresh(&outline, now);
    let cache = LayoutCache::<crate::tui::window::LayoutKey>::default();
    let resolves = Cell::new(0);
    let resolve = || {
        resolves.set(resolves.get() + 1);
        ResponsivePolicy::resolve(request(100))
    };
    cache.get(outline.inputs.get().into(), resolve);
    let mut changed = outline.inputs.get();
    let mut keys = Vec::new();
    changed.offset += 1;
    keys.push(changed); // Point stays out of the layout key.
    changed.top += 1;
    keys.push(changed);
    changed.projection += 1;
    keys.push(changed);
    changed.outline += 1;
    keys.push(changed);
    changed.folds += 1;
    keys.push(changed);
    changed.narrowing = Some((100, 900));
    keys.push(changed);
    changed.theme += 1;
    keys.push(changed);
    changed.geometry = request(54).into();
    keys.push(changed);
    changed.pending = true;
    keys.push(changed);
    changed.headerless = true;
    keys.push(changed);
    for (index, key) in keys.iter().copied().enumerate() {
        outline.inputs.set(key);
        let before = outline.lookups.get();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            cache.get(key.into(), resolve);
            cache.get(key.into(), resolve);
            header.refresh(&outline, now);
            assert!(!header.refresh(&outline, now));
        });
        assert_eq!(allocations, 0);
        assert_eq!(resolves.get(), index + 1);
        assert_eq!(outline.lookups.get(), before + usize::from(index > 1));
    }
    let before = outline.lookups.get();
    header.note_pace(Some(now + HEADER_HOLD));
    header.refresh(&outline, now);
    assert_eq!(outline.lookups.get(), before);
    header.refresh(&outline, now + HEADER_HOLD);
    assert_eq!(outline.lookups.get(), before);
}
