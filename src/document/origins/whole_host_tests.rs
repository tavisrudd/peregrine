use super::*;
#[test]
fn whole_host_proof_accepts_owned_identity_and_rejects_sections_or_other_snapshots() {
    let resource = ResourceData::new(b"* Question\n- [ ] Answer\n".to_vec(), None);
    let owned = resource.text().unwrap().to_owned();
    assert_ne!(owned.as_ptr(), resource.text().unwrap().as_ptr());
    let proof = Origins::identity(&owned, std::path::Path::new("survey.org"), resource.clone());
    let (whole, allocations) =
        crate::alloc_count::count_allocations(|| proof.copies_whole(&resource, owned.len()));
    assert!(whole);
    assert_eq!(allocations, 0);
    assert!(!proof.copies_whole(&resource, 4));
    let replacement = ResourceData::new(owned.into_bytes(), None);
    assert!(!proof.copies_whole(&replacement, replacement.bytes.len()));
}
