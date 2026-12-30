//! Embedded HTML preview backed by WebView2's virtual origin interception.
//!
//! The preview page lives at `https://waku-preview.local/<preview_id>/<relative>`.
//! `BrowserView`'s `WebResourceRequested` handler routes every request under
//! that origin to [`serve`]: the HTML document itself comes from the live
//! editor buffer (so unsaved edits preview without writing to disk), and every
//! relative stylesheet, script, or image is read through `WorkspaceClient`
//! from `root`. Because `WorkspaceClient` talks to whichever daemon owns the
//! workspace, local and remote (SSH/WSL) workspaces share one code path with
//! no `file://` origin and no loopback TCP server.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Context, Div, Entity, div};
use parking_lot::RwLock;
use uuid::Uuid;

use super::*;
use crate::browser::{PREVIEW_ORIGIN, WebResource, WebResourceProvider};

/// Per-asset ceiling; `read_workspace_bytes` also chunks larger requests.
const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;
/// Ceiling for embedded PDF documents served over the virtual origin.
const MAX_PDF_BYTES: u64 = 64 * 1024 * 1024;

enum PreviewContent {
    Html(RwLock<String>),
    Pdf,
}

pub struct HtmlPreviewSource {
    preview_id: Uuid,
    workspace: waku_client::WorkspaceClient,
    root: PathBuf,
    /// Workspace-relative path with `/` separators.
    main_relative: String,
    content: PreviewContent,
}

pub struct HtmlFilePreview {
    pub(super) view: Entity<crate::browser::BrowserView>,
    pub(super) source: Arc<HtmlPreviewSource>,
    pub(super) entry_url: String,
}

pub(super) fn is_html_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        })
}

pub(super) fn is_pdf_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

fn preview_url(preview_id: Uuid, relative_path: &str) -> String {
    let mut url = url::Url::parse(PREVIEW_ORIGIN).expect("static preview origin is valid");
    {
        let mut segments = url
            .path_segments_mut()
            .expect("https URL cannot be a cannot-be-a-base URL");
        segments.push(&preview_id.to_string());
        for segment in relative_path.replace('\\', "/").split('/') {
            if !segment.is_empty() {
                segments.push(segment);
            }
        }
    }
    url.into()
}

fn make_provider(source: Arc<HtmlPreviewSource>) -> WebResourceProvider {
    Arc::new(move |uri| serve(&source, uri))
}

impl Waku {
    pub(super) fn toggle_html_preview(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        let mut reload = false;
        if let Some(editor) = self.right_panel_file_editors.get_mut(relative_path) {
            editor.show_html_preview = !editor.show_html_preview;
            reload = editor.show_html_preview;
        }
        if reload {
            self.sync_html_preview_document(relative_path, cx);
        }
        cx.notify();
    }

    /// Copy the current editor buffer into the preview source and reload an
    /// already-open webview. First-time creation reads the buffer directly and
    /// loads the URL itself once the native host lands.
    pub(super) fn sync_html_preview_document(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        let Some(editor) = self.right_panel_file_editors.get(relative_path) else {
            return;
        };
        let content = editor.state.read(cx).content().to_owned();
        if let Some(preview) = &editor.html_preview {
            if let PreviewContent::Html(html) = &preview.source.content {
                *html.write() = content;
            }
            preview.view.update(cx, |view, cx| view.reload_page(cx));
        }
    }

    pub(super) fn refresh_html_preview(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        self.sync_html_preview_document(relative_path, cx);
    }

    pub(super) fn go_back_html_preview(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        if let Some(preview) = self
            .right_panel_file_editors
            .get(relative_path)
            .and_then(|editor| editor.html_preview.as_ref())
        {
            preview.view.update(cx, |view, cx| view.go_back_page(cx));
        }
    }

    pub(super) fn reset_html_preview_home(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        let Some(editor) = self.right_panel_file_editors.get(relative_path) else {
            return;
        };
        let content = editor.state.read(cx).content().to_owned();
        if let Some(preview) = &editor.html_preview {
            if let PreviewContent::Html(html) = &preview.source.content {
                *html.write() = content;
            }
            let entry_url = preview.entry_url.clone();
            preview
                .view
                .update(cx, |view, cx| view.navigate_to_url(entry_url, cx));
        }
    }

    pub(super) fn open_html_preview_devtools(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        if let Some(preview) = self
            .right_panel_file_editors
            .get(relative_path)
            .and_then(|editor| editor.html_preview.as_ref())
        {
            preview
                .view
                .update(cx, |view, _| view.open_devtools_window());
        }
    }

    pub(super) fn render_file_html_preview_body(
        &mut self,
        relative_path: &str,
        pane_width: f32,
        show_find_bar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if show_find_bar {
            self.sync_file_search_target(relative_path, cx);
        }
        let find_bar = if show_find_bar {
            self.render_file_search_bar(pane_width, false, window, cx)
        } else {
            None
        };
        let existing = self
            .right_panel_file_editors
            .get(relative_path)
            .and_then(|editor| editor.html_preview.as_ref())
            .map(|preview| preview.view.clone());

        let view = if let Some(view) = existing {
            view
        } else {
            let Some(root) = self.selected_workspace_path().map(Path::to_path_buf) else {
                return div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(Theme::current(cx).text_secondary)
                    .child(tr!("files.no_project_is_open"));
            };
            let Some(editor) = self.right_panel_file_editors.get(relative_path) else {
                return div();
            };
            let preview_id = Uuid::new_v4();
            let content = if is_pdf_file(relative_path) {
                PreviewContent::Pdf
            } else {
                PreviewContent::Html(RwLock::new(editor.state.read(cx).content().to_owned()))
            };
            let source = Arc::new(HtmlPreviewSource {
                preview_id,
                workspace: waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone()),
                root,
                main_relative: relative_path.replace('\\', "/"),
                content,
            });
            let url = preview_url(preview_id, relative_path);
            let provider = make_provider(source.clone());
            let view =
                cx.new(|cx| crate::browser::BrowserView::new_html_preview(window, cx, provider));
            // Native host creation is async: when it lands and navigates, the
            // app must re-render so `sync_browser_webviews` flips the portal
            // visible even if the window is otherwise idle.
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            view.update(cx, |view, cx| view.navigate_to_url(url.clone(), cx));
            if let Some(editor) = self.right_panel_file_editors.get_mut(relative_path) {
                editor.html_preview = Some(HtmlFilePreview {
                    view: view.clone(),
                    source,
                    entry_url: url,
                });
            }
            view
        };

        div()
            .key_context("FileEditorPane")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .children(find_bar)
            .child(div().flex_1().min_h_0().min_w_0().child(view))
    }
}

fn serve(source: &HtmlPreviewSource, uri: &str) -> WebResource {
    let resolved = resolve_request(source.preview_id, &source.main_relative, uri);
    match resolved {
        Ok(Resolved::MainDocument) => match &source.content {
            PreviewContent::Html(html) => WebResource {
                status: 200,
                content_type: "text/html; charset=utf-8",
                body: html.read().as_bytes().to_vec(),
            },
            PreviewContent::Pdf => {
                match markdown_images::read_workspace_bytes(
                    &source.workspace,
                    &source.root,
                    &source.main_relative,
                    MAX_PDF_BYTES,
                ) {
                    Ok(bytes) => WebResource {
                        status: 200,
                        content_type: "application/pdf",
                        body: bytes,
                    },
                    Err(error) => {
                        plain_text_error(404, format!("Unable to load PDF: {error}").as_bytes())
                    }
                }
            }
        },
        Ok(Resolved::File(relative_path)) => {
            if matches!(source.content, PreviewContent::Pdf) {
                return plain_text_error(404, b"Asset not found");
            }
            match markdown_images::read_workspace_bytes(
                &source.workspace,
                &source.root,
                &relative_path,
                MAX_ASSET_BYTES,
            ) {
                Ok(bytes) => WebResource {
                    status: 200,
                    content_type: mime_for_path(&relative_path),
                    body: bytes,
                },
                Err(_) => plain_text_error(404, b"Asset not found"),
            }
        }
        Err(status) => plain_text_error(status, b"Invalid preview request"),
    }
}

fn plain_text_error(status: i32, message: &[u8]) -> WebResource {
    WebResource {
        status,
        content_type: "text/plain; charset=utf-8",
        body: message.to_vec(),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    MainDocument,
    File(String),
}

/// Maps a virtual-origin URL back to either the main document or a safe
/// workspace-relative asset path. Rejects traversal (`..`, encoded slashes or
/// backslashes) and Windows drive prefixes (`C:`) so a request can never
/// escape `root` when the daemon joins `root + relative_path`.
fn resolve_request(preview_id: Uuid, main_relative: &str, uri: &str) -> Result<Resolved, i32> {
    let url = url::Url::parse(uri).map_err(|_| 400)?;
    if url.scheme() != "https" || url.host_str() != Some("waku-preview.local") {
        return Err(404);
    }
    let raw: Vec<&str> = url
        .path_segments()
        .map(Iterator::collect)
        .unwrap_or_default();
    let mut segments = Vec::with_capacity(raw.len());
    for segment in raw {
        segments.push(percent_decode_segment(segment).ok_or(400)?);
    }

    let expected_id = preview_id.to_string();
    if segments.first().map(String::as_str) != Some(expected_id.as_str()) {
        return Err(404);
    }
    let mut rest: Vec<String> = segments.into_iter().skip(1).collect();
    let directory = url.path().ends_with('/');
    if directory && rest.last().is_some_and(String::is_empty) {
        rest.pop();
    }
    if directory {
        rest.push("index.html".to_owned());
    }
    if rest.is_empty() {
        return Err(404);
    }
    for segment in &rest {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['/', '\\', ':', '\0'])
        {
            return Err(403);
        }
    }
    let joined = rest.join("/");
    if joined == main_relative {
        Ok(Resolved::MainDocument)
    } else {
        Ok(Resolved::File(joined))
    }
}

fn percent_decode_segment(raw: &str) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = hex(*bytes.get(i + 1)?)?;
            let low = hex(*bytes.get(i + 2)?)?;
            out.push((high << 4) | low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn mime_for_path(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "xml" => "application/xml",
        "txt" => "text/plain; charset=utf-8",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_urls_round_trip_encoded_file_names() {
        let id = Uuid::new_v4();
        for relative in [
            "index.html",
            "src/pages/demo page.html",
            "文档/设计 + (v2) #1?.html",
        ] {
            let url = preview_url(id, relative);
            assert_eq!(
                resolve_request(id, relative, &url),
                Ok(Resolved::MainDocument),
                "{relative}"
            );
        }
    }

    #[test]
    fn relative_assets_resolve_to_workspace_paths() {
        let id = Uuid::new_v4();
        let main = "pages/report.html";
        let base = preview_url(id, main);
        // `./style.css` and `../shared/app.js` resolved by a browser against `base`.
        for (uri, expected) in [
            (
                format!("https://waku-preview.local/{id}/pages/style.css"),
                Resolved::File("pages/style.css".into()),
            ),
            (
                format!("https://waku-preview.local/{id}/shared/app.js"),
                Resolved::File("shared/app.js".into()),
            ),
            (
                format!("https://waku-preview.local/{id}/pages/"),
                Resolved::File("pages/index.html".into()),
            ),
        ] {
            assert_eq!(resolve_request(id, main, &uri), Ok(expected));
        }
        assert!(base.contains("/pages/report.html"));
    }

    #[test]
    fn traversal_drive_and_foreign_requests_are_rejected() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let base = format!("https://waku-preview.local/{id}");
        for suffix in [
            "/../../secret.txt",
            "/pages/a%2Fb.css",
            "/pages/..%5Csecret.css",
            "/pages/%5C%5Cserver/share.css",
            "/C%3A/Windows/win.ini",
            "/pages/C%3A/foo.css",
            "/pages/a//b.css",
        ] {
            assert!(
                resolve_request(id, "index.html", &format!("{base}{suffix}")).is_err(),
                "{suffix} must be rejected"
            );
        }
        // `url::Url` normalizes dot segments before `path_segments()` runs, so
        // this collapses to `/<id>/secret.txt` — still inside the workspace
        // root and never a `..` path on the daemon.
        assert_eq!(
            resolve_request(id, "index.html", &format!("{base}/pages/%2E%2E/secret.txt")),
            Ok(Resolved::File("secret.txt".to_owned()))
        );
        assert!(
            resolve_request(id, "index.html", "https://waku-preview.local//index.html").is_err()
        );
        assert!(
            resolve_request(id, "index.html", &preview_url(other, "index.html")).is_err(),
            "another preview id must not match"
        );
        assert!(
            resolve_request(id, "index.html", "https://example.com/index.html").is_err(),
            "foreign hosts must not match"
        );
        assert_eq!(percent_decode_segment("%ZZ.css"), None);
        assert_eq!(percent_decode_segment("bad%4"), None);
    }

    #[test]
    fn mime_types_cover_web_assets() {
        assert_eq!(mime_for_path("a/style.CSS"), "text/css; charset=utf-8");
        assert_eq!(mime_for_path("a/app.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(mime_for_path("logo.svg"), "image/svg+xml");
        assert_eq!(mime_for_path("font.woff2"), "font/woff2");
        assert_eq!(mime_for_path("docs/spec.PDF"), "application/pdf");
        assert_eq!(mime_for_path("data.bin"), "application/octet-stream");
    }

    #[test]
    fn pdf_detection_and_url_resolution() {
        assert!(is_pdf_file("docs/report.pdf"));
        assert!(is_pdf_file("SPEC.PDF"));
        assert!(!is_pdf_file("docs/report.pdf.txt"));
        assert!(!is_pdf_file("index.html"));

        let id = Uuid::new_v4();
        let relative = "docs/季度报告 v1.pdf";
        let url = preview_url(id, relative);
        assert_eq!(
            resolve_request(id, relative, &url),
            Ok(Resolved::MainDocument)
        );
    }
}
