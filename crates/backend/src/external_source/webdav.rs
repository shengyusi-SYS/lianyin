use super::{ExternalEntry, ExternalSourceError, ExternalVersion, base_url, check_status, client};
use lianyin_share::structs::{external_source::ExternalSourceConnection, music::Music};
use quick_xml::{NsReader, events::Event, name::ResolveResult};

pub(crate) struct DavDirectory {
    pub is_directory: bool,
    pub files: Vec<ExternalEntry>,
    pub directories: Vec<String>,
    pub partial: bool,
    pub failed_hrefs: Vec<String>,
}
#[derive(Default)]
struct Properties {
    resource_type: bool,
    collection: bool,
    size: Option<u64>,
    etag: Option<String>,
    modified: Option<String>,
}

/// Resolve against the configured root, reject aliases outside that namespace.
pub(crate) fn href_url(connection: &ExternalSourceConnection, href: &str) -> Result<url::Url, ExternalSourceError> {
    let base = base_url(connection)?;
    let mut url = base.join(href).map_err(|_| ExternalSourceError::InvalidAddress)?;
    if url.path().trim_end_matches('/') == base.path().trim_end_matches('/') {
        url.set_path(base.path());
    }
    if url.origin() != base.origin()
        || !url.path().starts_with(base.path())
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ExternalSourceError::InvalidAddress);
    }
    Ok(url)
}
pub(crate) fn request(
    connection: &ExternalSourceConnection,
    href: &str,
) -> Result<reqwest::RequestBuilder, ExternalSourceError> {
    Ok(client()?
        .get(href_url(connection, href)?)
        .basic_auth(&connection.username, Some(&connection.password)))
}
pub(crate) async fn directory(
    connection: &ExternalSourceConnection,
    href: &str,
) -> Result<DavDirectory, ExternalSourceError> {
    propfind(connection, href, "1").await
}

pub(crate) async fn check(connection: &ExternalSourceConnection) -> Result<(), ExternalSourceError> {
    if !propfind(connection, base_url(connection)?.path(), "0")
        .await?
        .is_directory
    {
        return Err(ExternalSourceError::InvalidAddress);
    }
    Ok(())
}

#[tracing::instrument(name = "diagnostic_context", skip_all, fields(stage = "webdav_propfind", depth, item_key = %crate::favorite_sync::catalog_update::diagnostics::item_key(href)))]
async fn propfind(
    connection: &ExternalSourceConnection,
    href: &str,
    depth: &str,
) -> Result<DavDirectory, ExternalSourceError> {
    let url = href_url(connection, href)?;
    // Connection checks must not enumerate children or ask a virtual filesystem
    // to prepare audio sizes/tags. The catalog worker requests those separately.
    // Names-first enumeration also avoids preparing every child's audio
    // representation merely to report sizes and ETags on virtual servers.
    let body = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:displayname/></d:prop></d:propfind>"#;
    let response = client()?
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").map_err(|_| ExternalSourceError::Protocol)?,
            url.clone(),
        )
        .basic_auth(&connection.username, Some(&connection.password))
        .timeout(super::REQUEST_TIMEOUT)
        .header("Depth", depth)
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(body)
        .send()
        .await
        .map_err(super::transport_error)?;
    check_status(response.status())?;
    if response.status().as_u16() != 207 {
        return Err(ExternalSourceError::Protocol);
    }
    let bytes = response.bytes().await.map_err(super::transport_error)?;
    parse(connection, &url, &bytes)
}
fn parse(
    connection: &ExternalSourceConnection,
    current: &url::Url,
    bytes: &[u8],
) -> Result<DavDirectory, ExternalSourceError> {
    let mut reader = NsReader::from_reader(bytes);
    // Text and entity references are separate events. Preserve fragments until
    // the element closes, then trim only the complete scalar value.
    let mut stack: Vec<(Vec<u8>, String)> = Vec::new();
    let mut href = String::new();
    let mut properties = Properties::default();
    let mut accepted = Properties::default();
    let mut status = String::new();
    let mut got_properties = false;
    let mut saw_multistatus = false;
    let mut result = DavDirectory {
        is_directory: false,
        files: vec![],
        directories: vec![],
        partial: false,
        failed_hrefs: vec![],
    };
    loop {
        let (namespace, event) = reader
            .read_resolved_event()
            .map_err(|_| ExternalSourceError::Protocol)?;
        let dav = matches!(namespace, ResolveResult::Bound(ns) if ns.as_ref() == b"DAV:");
        match event {
            Event::Start(e) => {
                let name = if dav {
                    e.local_name().as_ref().to_vec()
                } else {
                    Vec::new()
                };
                if name == b"multistatus" {
                    saw_multistatus = true;
                }
                if name == b"response" {
                    href.clear();
                    status.clear();
                    accepted = Properties::default();
                    got_properties = false;
                }
                if name == b"propstat" {
                    properties = Properties::default();
                    status.clear();
                }
                if name == b"resourcetype" {
                    properties.resource_type = true;
                }
                if name == b"collection" {
                    properties.collection = true;
                }
                stack.push((name, String::new()));
            }
            Event::Empty(e) if dav && e.local_name().as_ref() == b"resourcetype" => properties.resource_type = true,
            Event::Empty(e) if dav && e.local_name().as_ref() == b"collection" => properties.collection = true,
            Event::Empty(e) if dav && e.local_name().as_ref() == b"multistatus" => saw_multistatus = true,
            Event::Text(e) => {
                let text = e.xml10_content().map_err(|_| ExternalSourceError::Protocol)?;
                if let Some((_, value)) = stack.last_mut() {
                    value.push_str(&text);
                }
            }
            Event::CData(e) => {
                let text = e.xml10_content().map_err(|_| ExternalSourceError::Protocol)?;
                if let Some((_, value)) = stack.last_mut() {
                    value.push_str(&text);
                }
            }
            Event::GeneralRef(e) => {
                if let Some((_, value)) = stack.last_mut() {
                    if let Some(character) = e.resolve_char_ref().map_err(|_| ExternalSourceError::Protocol)? {
                        value.push(character);
                    } else {
                        let name = e.decode().map_err(|_| ExternalSourceError::Protocol)?;
                        let text =
                            quick_xml::escape::resolve_predefined_entity(&name).ok_or(ExternalSourceError::Protocol)?;
                        value.push_str(text);
                    }
                }
            }
            Event::End(_) => {
                let (name, text) = stack.pop().ok_or(ExternalSourceError::Protocol)?;
                let text = text.trim();
                match Some(name.as_slice()) {
                    Some(b"href") => href = text.to_owned(),
                    Some(b"status") => status = text.to_owned(),
                    Some(b"getcontentlength") => {
                        properties.size = Some(text.parse().map_err(|_| ExternalSourceError::Protocol)?)
                    }
                    Some(b"getetag") => properties.etag = Some(text.to_owned()),
                    Some(b"getlastmodified") => properties.modified = Some(text.to_owned()),
                    Some(b"propstat") if status.split_whitespace().nth(1) == Some("200") => {
                        accepted.resource_type |= properties.resource_type;
                        accepted.collection |= properties.collection;
                        accepted.size = properties.size.or(accepted.size);
                        accepted.etag = properties.etag.take().or(accepted.etag);
                        accepted.modified = properties.modified.take().or(accepted.modified);
                        got_properties = true;
                    }
                    Some(b"response") => {
                        // An empty successful resourcetype means a file; missing or failed
                        // type information cannot establish directory absence.
                        if !got_properties || !accepted.resource_type {
                            let status_code = status
                                .split_whitespace()
                                .nth(1)
                                .and_then(|code| code.parse::<u16>().ok());
                            tracing::warn!(item_key = %crate::favorite_sync::catalog_update::diagnostics::item_key(&href),
                                ?status_code, got_properties, resource_type = accepted.resource_type,
                                "WebDAV entry lacks usable type properties");
                            if href.is_empty() {
                                result.partial = true;
                            } else {
                                let failed = href_url(connection, &href)?;
                                if !failed.path().starts_with(current.path()) {
                                    return Err(ExternalSourceError::Protocol);
                                }
                                result.failed_hrefs.push(failed.path().to_owned());
                            }
                            continue;
                        }
                        let url = href_url(connection, &href)?;
                        if accepted.collection
                            && url.path().trim_end_matches('/') == current.path().trim_end_matches('/')
                        {
                            result.is_directory = true;
                            continue;
                        }
                        // Depth 1 must not let a server response escape the requested subtree.
                        if !url.path().starts_with(current.path()) {
                            return Err(ExternalSourceError::Protocol);
                        }
                        // A server may violate Depth:1 while staying inside the subtree.
                        // Preserve positive observations, but never settle a negative diff.
                        let tail = url.path().strip_prefix(current.path()).unwrap_or_default();
                        if tail.trim_end_matches('/').contains('/') {
                            result.partial = true;
                        }
                        if accepted.collection {
                            result
                                .directories
                                .push(format!("{}/", url.path().trim_end_matches('/')));
                            continue;
                        }
                        let name = url.path_segments().and_then(|mut s| s.next_back()).unwrap_or_default();
                        let name = decode_name(name)?;
                        let extension = name.rsplit('.').next().unwrap_or_default().to_owned();
                        if lianyin_media::metadata::normalize_audio_format(&extension).is_none() {
                            continue;
                        }
                        let mut music = Music::default();
                        music.meta.title = name.clone();
                        music.meta.file_name = name;
                        music.meta.size = accepted.size.unwrap_or(0);
                        music.detail.format = lianyin_media::normalize_audio_format(&extension)
                            .unwrap_or(&extension)
                            .to_owned();
                        result.files.push(ExternalEntry {
                            native_id: url.path().to_owned(),
                            music,
                            version: ExternalVersion {
                                byte_observed: false,
                                size: accepted.size,
                                etag: accepted.etag.take().filter(|value| !value.starts_with("W/")),
                                last_modified: accepted.modified.take(),
                            },
                        });
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_multistatus || !stack.is_empty() {
        return Err(ExternalSourceError::Protocol);
    }
    Ok(result)
}
pub(crate) fn decode_name(value: &str) -> Result<String, ExternalSourceError> {
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map(|value| value.into_owned())
        .map_err(|_| ExternalSourceError::Protocol)
}
