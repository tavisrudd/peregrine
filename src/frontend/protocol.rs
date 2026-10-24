//! Reviewed V1 decoding and URI routing. No buffer or window state lives here.
use serde_json::Value;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
const ROOT: &str = "/@ov-frontend";
const MAX_RECORD: usize = 32 * 1024 * 1024;
const MAX_PENDING: usize = 32;
/// Text admission is the same for launch envelopes and ordinary fs.read replies.
pub(super) const MAX_SNAPSHOT_TEXT_BYTES: usize = 16 * 1024 * 1024;
#[derive(Clone)]
pub(crate) struct Provider {
    pub(crate) id: String,
    pub(crate) schemes: Vec<String>,
    pub(crate) scopes: Vec<String>,
    pub(crate) list: bool,
}
#[derive(Clone)]
pub(crate) struct Configuration {
    pub(crate) providers: Vec<Provider>,
    pub(crate) record_bytes: usize,
    pub(crate) pending: usize,
    pub(crate) initial_resource: Option<Arc<InitialResource>>,
}
/// One bounded launch envelope, decoded by the socket worker and consumed by
/// ordinary resource loading. Configuration clones share ownership of its bytes.
pub(crate) struct InitialResource {
    pub(crate) uri: String,
    pub(crate) canonical: String,
    pub(crate) data: Mutex<Option<Value>>,
}
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) session: String,
    pub(crate) connection: String,
    pub(crate) frame: String,
    pub(crate) window: String,
    pub(crate) buffer: Option<String>,
}
pub(crate) enum Control {
    Initialize(Configuration),
    Snapshot,
    Subscribe(Vec<String>),
    Open {
        target: Target,
        uri: String,
        revision: Option<String>,
        search: Option<String>,
        line: Option<usize>,
    },
    Execute {
        target: Target,
        command: String,
    },
    Shutdown,
    Cancel(String),
}
impl Control {
    /// The protocol method that carried this control, for trace causes.
    pub(crate) fn method(&self) -> &'static str {
        match self {
            Self::Initialize(_) => "session.initialize",
            Self::Snapshot => "session.snapshot",
            Self::Subscribe(_) => "session.subscribe",
            Self::Open { uri, .. } if uri.is_empty() => "ui.jump",
            Self::Open { .. } => "ui.open",
            Self::Execute { .. } => "ui.execute",
            Self::Shutdown => "session.shutdown",
            Self::Cancel(_) => "request.cancel",
        }
    }
}
pub(crate) struct Request {
    pub(crate) id: String,
    pub(crate) control: Control,
}

pub(crate) fn in_scope(resource: &str, scope: &str) -> bool {
    fn canonical(value: &str) -> Option<std::borrow::Cow<'_, str>> {
        if let Some(tail) = value.strip_prefix("https://") {
            Some(std::borrow::Cow::Owned(format!(
                "https://{}",
                Https::normalized(tail).ok()?
            )))
        } else {
            Some(std::borrow::Cow::Borrowed(value))
        }
    }
    let (Some(resource), Some(scope)) = (canonical(resource), canonical(scope)) else {
        return false;
    };
    resource == scope
        || resource.strip_prefix(scope.as_ref()).is_some_and(|tail| {
            scope.ends_with(['/', ':']) || tail.starts_with('/') || tail.starts_with('?')
        })
}
pub(crate) fn field(value: &Value, name: &str, max: usize) -> Result<String, String> {
    value[name]
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| format!("invalid {name}"))
}
fn target(params: &Value) -> Result<Target, String> {
    Ok(Target {
        session: field(params, "session", 64)?,
        connection: field(params, "connection", 64)?,
        frame: field(params, "frame", 64)?,
        window: field(params, "window", 64)?,
        buffer: params
            .get("buffer")
            .map(|_| field(params, "buffer", 64))
            .transpose()?,
    })
}
fn configuration(params: &Value) -> Result<Configuration, String> {
    if params["version"].as_u64() != Some(1) {
        return Err("unsupported frontend version".into());
    }
    let entries = params["providers"]
        .as_array()
        .filter(|entries| !entries.is_empty() && entries.len() <= 16)
        .ok_or("expected 1–16 providers")?;
    let mut providers: Vec<Provider> = Vec::new();
    let mut scopes: Vec<String> = Vec::new();
    let mut schemes = std::collections::HashSet::new();
    for entry in entries {
        let id = field(entry, "id", 64)?;
        if providers.iter().any(|provider| provider.id == id) {
            return Err("duplicate provider ID".into());
        }
        let offered_schemes = entry["schemes"]
            .as_array()
            .filter(|items| !items.is_empty() && items.len() <= 16)
            .ok_or("invalid provider schemes")?;
        let mut claimed_schemes = Vec::new();
        for scheme in offered_schemes {
            let scheme = scheme
                .as_str()
                .filter(|scheme| valid_scheme(scheme) && !reserved_scheme(scheme))
                .ok_or("invalid or reserved provider scheme")?;
            if !schemes.insert(scheme.to_owned()) {
                return Err("duplicate registered scheme".into());
            }
            claimed_schemes.push(scheme.to_owned());
        }
        let capabilities = entry["capabilities"]
            .as_array()
            .ok_or("missing capabilities")?;
        if !["read", "resolve"]
            .iter()
            .all(|name| capabilities.iter().any(|item| item.as_str() == Some(name)))
            || capabilities
                .iter()
                .any(|item| !matches!(item.as_str(), Some("read" | "resolve" | "list")))
        {
            return Err("provider needs read/resolve and optional list".into());
        }
        let offered = entry["scopes"]
            .as_array()
            .filter(|entries| !entries.is_empty() && entries.len() <= 16)
            .ok_or("invalid provider scopes")?;
        let mut claimed = Vec::new();
        for item in offered {
            let scope = item
                .as_str()
                .filter(|scope| scope.len() <= 8192)
                .ok_or("invalid provider scope")?;
            let (scheme, _) = scope.split_once(':').ok_or("invalid provider scope")?;
            if !claimed_schemes.iter().any(|claimed| claimed == scheme)
                || virtual_path(scope).is_err()
            {
                return Err("invalid provider scope".into());
            }
            if scopes
                .iter()
                .any(|old| in_scope(scope, old) || in_scope(old, scope))
            {
                return Err("overlapping provider scopes".into());
            }
            scopes.push(scope.to_owned());
            claimed.push(scope.to_owned());
        }
        providers.push(Provider {
            id,
            schemes: claimed_schemes,
            scopes: claimed,
            list: capabilities
                .iter()
                .any(|item| item.as_str() == Some("list")),
        });
    }
    let limit = |key: &str, maximum: usize, minimum: usize| {
        params["limits"][key]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value >= minimum)
            .map(|value| value.min(maximum))
            .ok_or_else(|| format!("invalid {key}"))
    };
    let record_bytes = limit("record_bytes", MAX_RECORD, 4096)?;
    let initial_resource = params
        .get("initial_resource")
        .map(|value| {
            let uri = field(value, "uri", 8192)?;
            let canonical = value
                .get("canonical_uri")
                .map(|_| field(value, "canonical_uri", 8192))
                .transpose()?
                .unwrap_or_else(|| uri.clone());
            virtual_path(&uri).map_err(|error| error.to_string())?;
            virtual_path(&canonical).map_err(|error| error.to_string())?;
            let provider = |uri: &str| {
                providers
                    .iter()
                    .position(|provider| provider.scopes.iter().any(|scope| in_scope(uri, scope)))
            };
            if provider(&uri).is_none() || provider(&uri) != provider(&canonical) {
                return Err("initial resource outside its provider scope".to_owned());
            }
            field(value, "revision", 256)?;
            if value["text"]
                .as_str()
                .is_none_or(|text| text.len() > MAX_SNAPSHOT_TEXT_BYTES)
                || serde_json::to_vec(value)
                    .map_err(|error| error.to_string())?
                    .len()
                    > record_bytes
            {
                return Err("initial resource exceeds negotiated bounds".to_owned());
            }
            Ok(Arc::new(InitialResource {
                uri,
                canonical,
                data: Mutex::new(Some(value.clone())),
            }))
        })
        .transpose()?;
    Ok(Configuration {
        providers,
        record_bytes,
        pending: limit("pending_requests", MAX_PENDING, 1)?,
        initial_resource,
    })
}

pub(crate) fn decode_control(method: &str, params: &Value) -> Result<Control, String> {
    match method {
        "session.initialize" => configuration(params).map(Control::Initialize),
        "session.snapshot" => Ok(Control::Snapshot),
        "session.shutdown" => Ok(Control::Shutdown),
        "session.subscribe" => {
            let names = params["events"]
                .as_array()
                .filter(|names| names.len() <= 3)
                .ok_or("invalid subscriptions")?;
            let names: Result<Vec<_>, _> = names
                .iter()
                .map(|name| {
                    name.as_str()
                        .filter(|name| {
                            matches!(*name, "buffer.opened" | "buffer.closed" | "window.changed")
                        })
                        .map(str::to_owned)
                        .ok_or("unsupported subscription")
                })
                .collect();
            Ok(Control::Subscribe(names?))
        }
        "request.cancel" => Ok(Control::Cancel(field(params, "id", 128)?)),
        "ui.open" | "ui.jump" => {
            let target = target(params)?;
            let uri = if method == "ui.open" {
                field(params, "uri", 8192)?
            } else {
                String::new()
            };
            if !uri.is_empty() {
                virtual_path(&uri).map_err(|error| error.to_string())?;
            }
            let revision = params
                .get("revision")
                .map(|_| field(params, "revision", 256))
                .transpose()?;
            let line = params
                .get("line")
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|line| usize::try_from(line).ok())
                        .filter(|line| *line > 0)
                        .ok_or("invalid source line")
                })
                .transpose()?;
            if ["line", "id", "heading", "anchor"]
                .iter()
                .filter(|key| params.get(**key).is_some())
                .count()
                > 1
            {
                return Err("conflicting semantic targets".into());
            }
            let search = [("id", "id:"), ("heading", "*"), ("anchor", "#")]
                .iter()
                .find_map(|(name, prefix)| {
                    params
                        .get(*name)
                        .map(|_| field(params, name, 8192).map(|value| format!("{prefix}{value}")))
                })
                .transpose()?;
            if method == "ui.jump" && line.is_none() && search.is_none() {
                return Err("jump needs a semantic target".into());
            }
            Ok(Control::Open {
                target,
                uri,
                revision,
                search,
                line,
            })
        }
        "ui.execute" => {
            let target = target(params)?;
            let name = field(params, "command", 128)?;
            let command = name;
            Ok(Control::Execute { target, command })
        }
        _ => Err("unknown method".into()),
    }
}

/// Protocol adapters own URI encoding; loading and navigation remain shared.
trait ResourceProtocol: Sync {
    fn scheme(&self) -> &'static str;
    fn encode(&self, resource: &str) -> io::Result<PathBuf>;
    fn decode(&self, resource: &Path) -> Option<String>;
}
struct Vfs;
impl ResourceProtocol for Vfs {
    fn scheme(&self) -> &'static str {
        "vfs"
    }
    fn encode(&self, resource: &str) -> io::Result<PathBuf> {
        let resource = resource.strip_suffix('/').unwrap_or(resource);
        if !resource.is_empty()
            && (resource.starts_with('/')
                || resource.contains(['\\', '?', '#'])
                || resource
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == ".."))
        {
            return Err(io::Error::other("invalid virtual resource URI"));
        }
        Ok(PathBuf::from(resource))
    }
    fn decode(&self, resource: &Path) -> Option<String> {
        resource
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
            .then(|| resource.to_str().map(str::to_owned))
            .flatten()
    }
}
struct Https;
impl Https {
    fn normalized(resource: &str) -> io::Result<String> {
        if resource.is_empty() {
            return Ok(String::new());
        }
        if resource.starts_with('/')
            || resource.contains(['#', '\\'])
            || resource.len() > 8192
            || resource.bytes().any(|byte| byte <= 0x20 || byte == 0x7f)
        {
            return Err(io::Error::other("invalid HTTPS resource URI"));
        }
        let url = url::Url::parse(&format!("https://{resource}")).map_err(io::Error::other)?;
        if !url.username().is_empty() || url.password().is_some() || !url.has_host() {
            return Err(io::Error::other("HTTPS credentials are unsupported"));
        }
        if !resource.contains(['/', '?']) {
            Ok(url.authority().to_owned())
        } else {
            Ok(url.as_str().trim_start_matches("https://").to_owned())
        }
    }
}
impl ResourceProtocol for Https {
    fn scheme(&self) -> &'static str {
        "https"
    }

    fn encode(&self, resource: &str) -> io::Result<PathBuf> {
        if resource.is_empty() {
            return Ok(PathBuf::new());
        }
        let resource = Self::normalized(resource)?;
        // URL punctuation is never interpreted as a filesystem component.
        // The .org suffix tells the ordinary mode loader what the controller returns.
        let mut path = PathBuf::new();
        for part in resource.split('/') {
            let encoded: String = part
                .bytes()
                .flat_map(|byte| {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    [
                        char::from(HEX[(byte >> 4) as usize]),
                        char::from(HEX[(byte & 15) as usize]),
                    ]
                })
                .collect();
            path.push(if encoded.is_empty() { "-" } else { &encoded });
        }
        path.push("document.org");
        Ok(path)
    }
    fn decode(&self, resource: &Path) -> Option<String> {
        if resource.as_os_str().is_empty() {
            return Some(String::new());
        }
        let mut parts = Vec::new();
        for part in resource.components() {
            let encoded = part.as_os_str().to_str()?;
            if encoded == "document.org" {
                continue;
            }
            if encoded == "-" {
                parts.push(String::new());
                continue;
            }
            if encoded.len() % 2 != 0 {
                return None;
            }
            let bytes: Option<Vec<u8>> = encoded
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let high = char::from(pair[0]).to_digit(16)?;
                    let low = char::from(pair[1]).to_digit(16)?;
                    Some((high * 16 + low) as u8)
                })
                .collect();
            parts.push(String::from_utf8(bytes?).ok()?);
        }
        Some(parts.join("/"))
    }
}
static PROTOCOLS: [&dyn ResourceProtocol; 2] = [&Vfs, &Https];

fn protocol(scheme: &str) -> Option<&'static dyn ResourceProtocol> {
    PROTOCOLS
        .iter()
        .copied()
        .find(|protocol| protocol.scheme() == scheme)
        .or_else(|| {
            (!scheme.is_empty()
                && scheme.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"+-.".contains(&byte)
                }))
            .then_some(&Vfs as &dyn ResourceProtocol)
        })
}

fn valid_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme.len() <= 32
        && scheme.as_bytes()[0].is_ascii_lowercase()
        && scheme.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"+-.".contains(&byte)
        })
}
fn reserved_scheme(scheme: &str) -> bool {
    matches!(
        scheme,
        "file" | "file-rev" | "stdin" | "id" | "mailto" | "javascript" | "data"
    )
}
pub(crate) fn virtual_path(uri: &str) -> io::Result<PathBuf> {
    if uri.len() > 8192 || uri.chars().any(char::is_control) {
        return Err(io::Error::other("invalid resource URI"));
    }
    let (scheme, resource) = uri
        .split_once(':')
        .ok_or_else(|| io::Error::other("expected resource URI"))?;
    if !valid_scheme(scheme) || reserved_scheme(scheme) {
        return Err(io::Error::other("unsupported resource protocol"));
    }
    let (style, resource) = resource
        .strip_prefix("//")
        .map_or(("opaque", resource), |rest| ("authority", rest));
    let style = match (style, resource.ends_with('/')) {
        ("opaque", true) => "opaque-directory",
        ("authority", true) => "authority-directory",
        (style, _) => style,
    };
    let protocol =
        protocol(scheme).ok_or_else(|| io::Error::other("unsupported resource protocol"))?;
    Ok(Path::new(ROOT)
        .join(scheme)
        .join(style)
        .join(protocol.encode(resource)?))
}
pub(crate) fn uri(path: &Path) -> Option<String> {
    let mut parts = path.strip_prefix(ROOT).ok()?.components();
    let scheme = parts.next()?.as_os_str().to_str()?;
    let style = parts.next()?.as_os_str().to_str()?;
    let protocol = protocol(scheme)?;
    let delimiter = match style {
        "opaque" | "opaque-directory" => ":",
        "authority" | "authority-directory" => "://",
        _ => return None,
    };
    let mut resource = protocol.decode(parts.as_path())?;
    if style.ends_with("-directory") && !resource.ends_with('/') {
        resource.push('/');
    }
    Some(format!("{scheme}{delimiter}{resource}"))
}
pub(crate) fn is_virtual(path: &Path) -> bool {
    path.starts_with(ROOT)
}
#[cfg(test)]
pub(crate) fn directory_contains(root: &Path, child: &Path) -> bool {
    let (Some(root), Some(child)) = (uri(root), uri(child)) else {
        return false;
    };
    let root = root.trim_end_matches('/');
    child
        .strip_prefix(root)
        .is_some_and(|tail| root.ends_with(':') || tail.starts_with('/'))
}
pub(crate) fn directory(path: &Path) -> Option<PathBuf> {
    let value = uri(path)?;
    let (scheme, rest) = value.split_once(':')?;
    let rest = rest.trim_end_matches('/');
    let parent = rest.rsplit_once('/').map_or("", |(parent, _)| parent);
    virtual_path(&format!(
        "{scheme}:{}{}",
        parent,
        if parent.is_empty() { "" } else { "/" }
    ))
    .ok()
}
pub(crate) fn root(path: &Path) -> Option<PathBuf> {
    virtual_path(&format!("{}:", uri(path)?.split_once(':')?.0)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn initial_parameters() -> Value {
        json!({
            "version":1,
            "providers":[
                {"id":"cards", "schemes":["vfs"], "scopes":["vfs://cards"], "capabilities":["read", "resolve"]},
                {"id":"other", "schemes":["cards"], "scopes":["cards:other"], "capabilities":["read", "resolve"]}
            ],
            "limits":{"record_bytes":MAX_RECORD, "pending_requests":MAX_PENDING},
            "initial_resource":{"uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
                "revision":"launch-version", "text":"* Launch\n"}
        })
    }

    #[test]
    fn initial_resource_rejects_invalid_uri_scope_provider_and_revision() {
        for (field, value) in [
            ("uri", json!("file:/tmp/launch.org")),
            ("uri", json!("vfs://outsiders/launch.org")),
            ("uri", json!("vfs://cards/launch\n")),
            ("canonical_uri", json!("cards:other/launch.org")),
            ("canonical_uri", json!("vfs://outsiders/launch.org")),
            ("revision", json!("")),
            ("revision", json!("bad\nrevision")),
            ("text", Value::Null),
        ] {
            let mut params = initial_parameters();
            params["initial_resource"][field] = value;
            assert!(configuration(&params).is_err(), "accepted invalid {field}");
        }
    }

    #[test]
    fn initial_resource_respects_record_and_text_bounds() {
        let mut params = initial_parameters();
        params["limits"]["record_bytes"] = json!(4096);
        params["initial_resource"]["text"] = json!("x".repeat(4096));
        assert!(configuration(&params).err().unwrap().contains("bounds"));
        params["limits"]["record_bytes"] = json!(MAX_RECORD);
        params["initial_resource"]["text"] = json!("é".repeat(MAX_SNAPSHOT_TEXT_BYTES / 2));
        assert!(configuration(&params).is_ok());
        params["initial_resource"]["text"] = json!("x".repeat(MAX_SNAPSHOT_TEXT_BYTES + 1));
        assert!(configuration(&params).err().unwrap().contains("bounds"));
    }

    #[test]
    fn initial_resource_configuration_clones_share_one_envelope() {
        let original = configuration(&initial_parameters()).unwrap();
        let cloned = original.clone();
        let first = original.initial_resource.unwrap();
        let second = cloned.initial_resource.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(first.data.lock().unwrap().take().is_some());
        assert!(second.data.lock().unwrap().is_none());
    }

    #[test]
    fn registered_uri_identity_preserves_directory_and_scheme() {
        for value in [
            "cards:C252",
            "cards:C252/",
            "cards:notes/",
            "cards:files/notes/C252/index.org",
            "test.scheme:items/",
        ] {
            assert_eq!(uri(&virtual_path(value).unwrap()).as_deref(), Some(value));
        }
        assert_ne!(
            virtual_path("cards:C252").unwrap(),
            virtual_path("cards:C252/").unwrap()
        );
        assert!(directory_contains(
            &virtual_path("cards:notes/").unwrap(),
            &virtual_path("cards:notes/a.org").unwrap()
        ));
        assert!(!directory_contains(
            &virtual_path("cards:notes/").unwrap(),
            &virtual_path("cards:notes-other/a.org").unwrap()
        ));
    }
    #[test]
    fn https_directory_identity_retains_one_trailing_slash() {
        for address in ["https://example.com/", "https://example.com/docs/"] {
            assert_eq!(
                uri(&virtual_path(address).unwrap()).as_deref(),
                Some(address)
            );
        }
    }
}
