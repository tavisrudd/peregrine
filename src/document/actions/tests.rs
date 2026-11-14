use super::*;
#[test]
fn action_lookup_is_exact_and_allocation_free() {
    let facts = PreparedActions {
        spans: vec![SourceAction {
            hover: false,
            start: 1,
            end: 4,
            id: ActionId(7),
        }],
        provider: None,
    };
    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        (facts.at(0), facts.at(1), facts.at(3), facts.at(4))
    });
    assert_eq!(result, (None, Some(ActionId(7)), Some(ActionId(7)), None));
    assert_eq!(allocations, 0);
}
#[test]
fn annotations_require_disjoint_utf8_and_a_retained_provider() {
    let span = |start, end| SourceAction {
        hover: false,
        start,
        end,
        id: ActionId(0),
    };
    assert!(validate_spans("a界b", &[span(1, 4)]).is_ok());
    assert!(validate_spans("a界b", &[span(1, 2)]).is_err());
    assert!(validate_spans("a界b", &[span(1, 4), span(3, 5)]).is_err());
    assert!(
        PreparedActions {
            spans: vec![span(1, 4)],
            provider: None
        }
        .validate("a界b")
        .is_err()
    );
}
