use super::*;
use serde_json::json;

#[test]
fn navigation_context_validates_only_bounded_absolute_filesystem_paths() {
    let context = NavigationContext::decode(&json!({
        "directory": "/checkout/sub", "project_root": "/checkout"
    }))
    .unwrap();
    assert_eq!(context.search_root(), std::path::Path::new("/checkout"));
    let directory_only = NavigationContext::decode(&json!({"directory":"/checkout/sub"})).unwrap();
    assert_eq!(
        directory_only.search_root(),
        std::path::Path::new("/checkout/sub")
    );
    assert_eq!(
        directory_only,
        NavigationContext::decode(&json!({
            "directory":"/checkout/sub", "project_root":null
        }))
        .unwrap()
    );
    for invalid in [
        json!(null),
        json!({}),
        json!({"directory":"cards:project"}),
        json!({"directory":crate::frontend::virtual_path("cards:project/packet.org").unwrap()}),
        json!({"directory":"relative"}),
        json!({"directory":12}),
        json!({"directory":"/checkout", "project_root":"relative"}),
        json!({"directory":"/checkout", "project_root":12}),
        json!({"directory":"/bad\u{0000}path"}),
        json!({"directory":format!("/{}", "a".repeat(8192))}),
    ] {
        assert!(NavigationContext::decode(&invalid).is_err(), "{invalid}");
    }
}
