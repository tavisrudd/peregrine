//! Org-owned native query preparation. Evaluation never owns a viewer facade.
use super::*;
use crate::document::Escapes;
use crate::mode::runtime::{self, Provider};
use crate::resource::ResourceData;
use std::sync::Mutex;

pub(crate) struct Preparation;
impl runtime::Preparation for Preparation {
    fn create(
        &self,
        mode: &'static crate::mode::MajorMode,
        _path: &Path,
        context: runtime::Context,
    ) -> Box<dyn Provider> {
        Box::new(Queries {
            mode,
            context,
            cache: Mutex::new(None),
        })
    }
}
struct Queries {
    context: runtime::Context,
    mode: &'static crate::mode::MajorMode,
    // Dependency facts stay with this buffer's feature authority. Publication
    // and periodic refresh will consume these through the same provider.
    cache: Mutex<Option<(runtime::Ticket, QueryIndex)>>,
}
impl Queries {
    fn admit_cache(&self, ticket: runtime::Ticket, index: QueryIndex) -> Result<(), String> {
        let mut cache = self.cache.lock().map_err(|_| "Query cache poisoned")?;
        if !self.context.current(ticket) {
            return Err("Query preparation superseded".into());
        }
        // The tag stays with the cache: request changes can race this write.
        // Any subsequent scheduling must check this exact tag against Context.
        *cache = Some((ticket, index));
        Ok(())
    }
}
impl Provider for Queries {
    fn prepare_immediate<'a>(
        &self,
        source: &'a str,
        _resource: &Arc<ResourceData>,
        path: &Path,
        escapes: Escapes,
        _ticket: runtime::Ticket,
    ) -> Option<Result<Projection<'a>, String>> {
        // UI entry points only inspect a bounded small input. Large resources
        // use cancellable preparation even when they contain no native query.
        if source.len() > 64 * 1024 && WorkerPermit::current().is_none() {
            return None;
        }
        (!has_queries(source)).then(|| Ok(self.mode.prepare_with(source, Some(path), escapes)))
    }
    fn prepare<'a>(
        &self,
        source: &'a str,
        resource: &Arc<ResourceData>,
        path: &Path,
        escapes: Escapes,
        ticket: runtime::Ticket,
        permit: &WorkerPermit,
    ) -> Result<Projection<'a>, String> {
        if !has_queries(source) {
            return Ok(self.mode.prepare_with(source, Some(path), escapes));
        }
        permit.check()?;
        let path = if crate::paths::is_stdin_buffer(path) {
            path.to_owned()
        } else {
            path.canonicalize()
                .map_err(|error| format!("{}: {error}", path.display()))?
        };
        let host = Arc::new(Source {
            path: path.clone(),
            resource: resource.clone(),
        });
        let projection = self.mode.prepare_with(source, Some(&path), escapes);
        let (projection, cache) = evaluate(permit, self.mode, projection, host)?;
        permit.check()?;
        self.admit_cache(ticket, cache)?;
        Ok(projection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::OutlineDocument;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = PathBuf::from(std::env::var_os("HOME").unwrap())
                .join(".cache/org-view/scratch")
                .join(format!(
                    "query-provider-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
        fn prepare(&self, text: &str) -> (OutlineDocument, Arc<ResourceData>) {
            let path = self.write("host.org", text);
            let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
            let document =
                OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource.clone(), &path)
                    .unwrap();
            (document, resource)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn member(id: &str, groups: &str, title: &str) -> String {
        format!("#+title: {title}\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: {id}\n:GROUPS: {groups}\n:END:\n* Content λ\n[[file:relative.org][member link]]\nBody\n")
    }
    fn host(format: &str) -> String {
        format!("* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Members\nBefore\n#+BEGIN: ov-query :scope \".\" :entries files :query \"(contains GROUPS $CARD_ID)\" :format {format} :columns \"@title,CARD_ID\" :sort \"@title\"\nold rows\n#+END:\n* After\nTail\n")
    }
    #[test]
    fn query_provider_prepares_tables_lists_empty_results_and_errors() {
        let fixture = Fixture::new();
        fixture.write("member.org", &member("C22", "C14 C99", "Selected"));
        fixture.write("other.org", &member("C23", "C140", "Excluded"));
        for format in ["table", "list"] {
            let (document, _) = fixture.prepare(&host(format));
            assert!(document.contains("Selected"), "{}", &*document);
            assert!(!document.contains("Excluded"));
            assert!(!document.contains("old rows"));
            assert!(document.contains("Before") && document.contains("Tail"));
        }
        let (empty, _) = fixture.prepare(&host("table").replace("$CARD_ID", "\\\"C999\\\""));
        assert!(empty.contains("No matches"), "{}", &*empty);
        let (invalid, _) =
            fixture.prepare(&host("table").replace("contains GROUPS", "unknown GROUPS"));
        assert!(invalid.contains("Query error"), "{}", &*invalid);
    }
    #[test]
    fn query_provider_includes_use_exact_generic_member_and_host_snapshots() {
        let fixture = Fixture::new();
        let member_text = member("C22", "C14", "Included");
        let member_path = fixture.write("member.org", &member_text);
        let (document, resource) = fixture.prepare(&host("include"));
        assert!(document.contains("** Content λ"), "{}", &*document);
        let heading = document.find("** Content λ").unwrap();
        let suffix = document.origins().resolve(heading + 2).unwrap();
        assert_eq!(suffix.source.path, member_path);
        assert_eq!(suffix.offset, member_text.find("* Content λ").unwrap() + 1);
        let target = document.find("file:relative.org").unwrap();
        let link = document.origins().resolve(target).unwrap();
        assert_eq!(link.offset, member_text.find("file:relative.org").unwrap());
        std::fs::write(&member_path, "changed disk bytes").unwrap();
        assert_eq!(source_text(&link.source), member_text);
        let tail = document
            .origins()
            .resolve(document.find("Tail").unwrap())
            .unwrap();
        assert!(Arc::ptr_eq(&tail.source.resource, &resource));
    }
    #[test]
    fn query_provider_sanitizes_host_and_members_without_changing_raw_origins() {
        let fixture = Fixture::new();
        let controls = "ESC \u{1b} C1 \u{85} bidi \u{202e} unchanged λ界";
        let member_text = format!("{}{}\n", member("C22", "C14", "Included"), controls);
        let member_path = fixture.write("member.org", &member_text);
        let host_text = format!("{}{}\n", host("include"), controls);
        let (document, host_resource) = fixture.prepare(&host_text);
        let safe = crate::input_safety::sanitize_text(Cow::Borrowed(controls));
        assert_eq!(document.matches(safe.as_ref()).count(), 2);
        assert!(!document.contains(['\u{1b}', '\u{85}', '\u{202e}']));
        let positions: Vec<_> = document
            .match_indices(safe.as_ref())
            .map(|(offset, _)| offset)
            .collect();
        for (index, position) in positions.into_iter().enumerate() {
            let raw = if index == 0 { &member_text } else { &host_text };
            let raw_start = raw.find(controls).unwrap();
            for unsafe_text in ["\u{1b}", "\u{85}", "\u{202e}"] {
                let offset = controls.find(unsafe_text).unwrap();
                let origin = document.origins().resolve(position + offset).unwrap();
                assert_eq!(origin.offset, raw_start + offset);
                assert_eq!(source_text(&origin.source), raw);
                if index == 0 {
                    assert_eq!(origin.source.path, member_path);
                } else {
                    assert!(Arc::ptr_eq(&origin.source.resource, &host_resource));
                }
                // Both ASCII replacement bytes for one C1 scalar name its start.
                if unsafe_text == "\u{85}" {
                    assert_eq!(
                        document
                            .origins()
                            .resolve(position + offset + 1)
                            .unwrap()
                            .offset,
                        origin.offset
                    );
                }
            }
            let offset = controls.find("λ界").unwrap();
            let origin = document.origins().resolve(position + offset).unwrap();
            assert_eq!(origin.offset, raw_start + offset);
        }
        assert_eq!(std::fs::read_to_string(member_path).unwrap(), member_text);
        assert_eq!(host_resource.text().unwrap(), host_text);
    }

    #[test]
    fn query_provider_rejects_nonidentity_host_projection_before_slicing() {
        let fixture = Fixture::new();
        let text = host("table");
        let path = fixture.write("host.org", &text);
        let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let host = Arc::new(Source { path, resource });
        let projection = Projection::plain(Cow::Owned(format!("prefix\n{text}")));
        let job = crate::worker::WorkerJob::spawn("transformed host fixture", move |permit| {
            evaluate(permit, &crate::mode::ORG_MODE, projection, host).map(|_| ())
        });
        let result = job.wait_result();
        assert!(result.unwrap_err().contains("identity host projection"));
    }

    #[test]
    fn query_provider_literals_cycles_and_repeated_includes_keep_distinct_semantics() {
        let fixture = Fixture::new();
        fixture.write("member.org", &member("C22", "C14", "Included"));
        let example_host = host("table");
        let envelope = &example_host[example_host.find("#+BEGIN:").unwrap()
            ..example_host.find("#+END:").unwrap() + "#+END:\n".len()];
        let literal = format!("#+begin_example\n{envelope}#+end_example\n* Outside\n");
        let (document, _) = fixture.prepare(&literal);
        assert_eq!(&*document, literal);
        let cycle = host("include")
            .replace(":scope \".\"", ":scope file")
            .replace("(contains GROUPS $CARD_ID)", "(exists CARD_ID)");
        let (document, _) = fixture.prepare(&cycle);
        assert!(document.contains("include cycle"), "{}", &*document);
        let text = host("include");
        let block =
            &text[text.find("#+BEGIN:").unwrap()..text.find("#+END:").unwrap() + "#+END:\n".len()];
        let repeated = format!("{text}{block}");
        let (document, _) = fixture.prepare(&repeated);
        let target = document.find("file:relative.org").unwrap();
        let origin = document.origins().resolve(target).unwrap();
        assert!(document.origins().locate(&origin).is_none());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let found = document.origins().resolve(target).unwrap();
                assert_eq!(found.line_column(), origin.line_column());
                assert!(document.origins().locate(&found).is_none());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn query_provider_uses_active_org_mode_for_an_extensionless_host() {
        let fixture = Fixture::new();
        let text = host("table")
            .replace(":scope \".\"", ":scope file")
            .replace("(contains GROUPS $CARD_ID)", "(exists CARD_ID)");
        let path = fixture.write("explicit-mode", &text);
        let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let document =
            OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
        assert!(document.contains("C14"), "{}", &*document);
        assert!(!document.contains("Query error"), "{}", &*document);
    }

    #[test]
    fn query_provider_rejects_late_cache_admission_and_invalidates_removed_queries() {
        use crate::worker::WorkerJob;
        let fixture = Fixture::new();
        fixture.write("member.org", &member("C22", "C14", "Included"));
        let text = host("table");
        let path = fixture.write("host.org", &text).canonicalize().unwrap();
        let old_resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let context = runtime::Context::for_test();
        let queries = Arc::new(Queries {
            mode: &crate::mode::ORG_MODE,
            context: context.clone(),
            cache: Mutex::new(None),
        });
        let old_ticket = context.request();
        let (ready, prepared) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let older_queries = queries.clone();
        let old_path = path.clone();
        let job = WorkerJob::spawn("query overlap fixture", move |permit| {
            let source = old_resource.text().unwrap();
            let host = Arc::new(Source {
                path: old_path.clone(),
                resource: old_resource.clone(),
            });
            let (_, index) = evaluate(
                permit,
                &crate::mode::ORG_MODE,
                Projection::plain(Cow::Borrowed(source)),
                host,
            )?;
            ready.send(()).unwrap();
            wait.recv().unwrap();
            older_queries.admit_cache(old_ticket, index)
        });
        prepared.recv().unwrap();
        let newer_ticket = context.request();
        let newer_resource =
            ResourceData::from_file(format!("{text}New host bytes\n").into_bytes(), None, &path);
        queries
            .prepare(
                newer_resource.text().unwrap(),
                &newer_resource,
                &path,
                Escapes::Dropped,
                newer_ticket,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        release.send(()).unwrap();
        assert!(job.wait_result().unwrap_err().contains("superseded"));
        {
            let cache = queries.cache.lock().unwrap();
            let (ticket, index) = cache.as_ref().unwrap();
            assert_eq!(*ticket, newer_ticket);
            assert!(context.current(*ticket));
            assert!(Arc::ptr_eq(&index.sources[&path].resource, &newer_resource));
        }
        let removed = ResourceData::new(b"* Queries removed\n".to_vec(), None);
        let removed_ticket = context.request();
        queries
            .prepare_immediate(
                removed.text().unwrap(),
                &removed,
                &path,
                Escapes::Dropped,
                removed_ticket,
            )
            .unwrap()
            .unwrap();
        let cache = queries.cache.lock().unwrap();
        assert!(!context.current(cache.as_ref().unwrap().0));
        assert!(queries.poll().is_none() && queries.due().is_none());
    }

    #[test]
    fn query_provider_no_marker_preparation_and_idle_poll_allocate_nothing() {
        let path = Path::new("ordinary.org");
        let resource = ResourceData::new(b"* Ordinary\nbody\n".to_vec(), None);
        let provider = Queries {
            mode: &crate::mode::ORG_MODE,
            context: runtime::Context::for_test(),
            cache: Mutex::new(None),
        };
        let text = resource.text().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let projection = provider
                    .prepare_immediate(
                        text,
                        &resource,
                        path,
                        Escapes::Dropped,
                        provider.context.request(),
                    )
                    .unwrap()
                    .unwrap();
                assert!(matches!(projection.text, Cow::Borrowed(_)));
                assert!(provider.poll().is_none());
                assert!(provider.due().is_none());
            }
        });
        assert_eq!(allocations, 0);
    }
}
