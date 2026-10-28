use super::*;
#[test]
fn reload_support_requires_a_retained_target_and_a_current_local_revision() {
    let memory = ResourceData::new(b"text".to_vec(), None);
    assert!(!memory.can_reload());
    let local = ResourceData::from_file(b"text".to_vec(), None, std::path::Path::new("local.org"));
    assert!(local.can_reload());
    let historical = ResourceData::from_file(
        b"text".to_vec(),
        Some("revision".into()),
        std::path::Path::new("local.org"),
    );
    assert!(!historical.can_reload());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(local.can_reload());
        assert!(local.has_physical_origin());
    });
    assert_eq!(allocations, 0);
}
