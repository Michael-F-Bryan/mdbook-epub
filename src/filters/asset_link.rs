use crate::errors::Error;
use crate::resources::asset::{Asset, AssetKind};
use crate::resources::resource::EMBEDDED_URL_START;
use crate::resources::retrieve::ContentRetriever;
use html_parser::{Dom, Node};
use pulldown_cmark::{CowStr, Event, Tag};
use regex::Captures;
use std::collections::HashMap;
use std::ffi::OsString;
use std::iter;
use std::path::{Component, Path};
use std::sync::LazyLock;
use tracing::{debug, error, trace};
use url::Url;

/// Matches `href="..."` / `href='...'` attributes in raw HTML events.
static HREF_ATTR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"(href\s*=\s*["'])([^"']*)(["'])"#).unwrap());

/// Filter is used for replacing remote urls with local images downloaded from internet
pub struct AssetRemoteLinkFilter<'a> {
    // Keeps pairs: 'remote url' | 'asset'
    assets: &'a mut HashMap<String, Asset>,
    depth: usize,
    download_handler: &'a dyn ContentRetriever,
}

impl<'a> AssetRemoteLinkFilter<'a> {
    pub(crate) fn new(
        assets: &'a mut HashMap<String, Asset>,
        depth: usize,
        handler: &'a dyn ContentRetriever,
    ) -> Self {
        Self {
            assets,
            depth,
            download_handler: handler,
        }
    }

    /// Do processing of chapter's content and replace 'remote link' by 'local file name'
    pub(crate) fn apply(&mut self, event: Event<'a>) -> Event<'a> {
        debug!("AssetLinkFilter: Processing Event = {:?}", &event);
        match event {
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => self.handle_image_tag(link_type, dest_url, title, id),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                // Rewrite local `.md` links (e.g. other chapters) to the generated
                // `.html` files, mirroring mdbook's HTML renderer.
                let fixed = fix_link(dest_url);
                debug!("Fixed local md link to: {:?}", fixed);
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: fixed,
                    title,
                    id,
                })
            }
            Event::Html(html) | Event::InlineHtml(html) => self.handle_html(html),
            _ => event,
        }
    }

    fn handle_image_tag(
        &mut self,
        link_type: pulldown_cmark::LinkType,
        dest_url: CowStr<'a>,
        title: CowStr<'a>,
        id: CowStr<'a>,
    ) -> Event<'a> {
        let url_str = dest_url.as_ref(); // var shadowing
        debug!("Lookup for asset: by {}", &url_str);
        if let Some(asset) = self.assets.get_mut(&url_str.to_string()).cloned() {
            match asset.source {
                AssetKind::Remote(_) => {
                    debug!("Compare: {} vs {}", &asset.original_link, &url_str);
                    // Check equality of remote_url and dest_url
                    if asset.original_link.as_str() == url_str {
                        debug!("1. Found URL '{}' by Event", &url_str);
                        match self.process_asset(&asset, url_str) {
                            Ok(new_file_name) => {
                                debug!("SUCCESSFULLY downloaded resource by URL '{}'", &url_str);
                                let depth = self.depth;
                                let new = compute_path_prefix(
                                    depth,
                                    Path::new(new_file_name.as_str()),
                                    Some(&asset),
                                );
                                debug!(
                                    "Create new Event for URL '{}' and new file name = {}",
                                    &url_str, &new
                                );
                                return Event::Start(Tag::Image {
                                    link_type,
                                    dest_url: CowStr::from(new),
                                    title: title.to_owned(),
                                    id: id.to_owned(),
                                });
                            }
                            Err(error) => {
                                error!(
                                    "Can't download resource by URL '{}' for chapter '{}'. Error = {}",
                                    &url_str, &title, error
                                );
                            }
                        }
                    }
                }
                AssetKind::Local(_) => {
                    // local image/resource
                    // left dest_url as is from MD
                    return Event::Start(Tag::Image {
                        link_type,
                        dest_url: CowStr::from(asset.original_link),
                        title: title.to_owned(),
                        id: id.to_owned(),
                    });
                }
                AssetKind::Embedded => {
                    debug!("Embedded URL '{}' by Event", &url_str);
                    return Event::Start(Tag::Image {
                        link_type,
                        dest_url: CowStr::from(asset.original_link),
                        title: title.to_owned(),
                        id: id.to_owned(),
                    });
                }
            }
        } else {
            error!("No asset found by URL: '{}'", url_str);
        }
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        })
    }

    fn handle_html(&mut self, html: CowStr<'a>) -> Event<'a> {
        let mut found_links = Vec::new();
        if let Ok(dom) = Dom::parse(&html.clone().into_string()) {
            for item in dom.children {
                match item {
                    Node::Element(ref element) if element.name == "img" => {
                        if let Some(dest_url) = &element.attributes["src"]
                            && Url::parse(dest_url).is_ok()
                        {
                            debug!("Found a valid remote img src:\"{}\".", dest_url);
                            if let Some(asset) = self.assets.get_mut(dest_url).cloned() {
                                debug!("Lookup Remote asset: by {}", &dest_url);
                                if let AssetKind::Remote(ref _remote_url) = asset.source {
                                    debug!("Compare: {} vs {}", &asset.original_link, &dest_url);
                                    // Check equality of remote_url and dest_url
                                    if asset.original_link.as_str() == dest_url.as_str() {
                                        debug!("1. Found URL '{}' by Event", &dest_url);
                                        match self.process_asset(&asset, dest_url) {
                                            Ok(_) => {
                                                debug!(
                                                    "SUCCESSFULLY downloaded resource by URL '{}'",
                                                    &dest_url
                                                );
                                            }
                                            Err(error) => {
                                                error!(
                                                    "Can't download resource by URL '{}'. Error = {}",
                                                    &dest_url, error
                                                );
                                            }
                                        }
                                    }
                                }
                            }

                            found_links.push(dest_url.clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        // Rewrite local `.md` hrefs to `.html`, mirroring mdbook's HTML renderer.
        // This also handles inline `<a>` tags which are split into separate
        // raw-HTML events (one fragment per tag) and so can't be rebuilt via DOM.
        let fixed_html = fix_html_links(&html);

        if found_links.is_empty() && fixed_html.as_ref() == html.as_ref() {
            Event::Html(html)
        } else {
            found_links.dedup();
            let mut content = fixed_html.into_string();
            debug!("3. found_links\n'{:?}'", &found_links);
            for original_link in found_links {
                debug!("original_link = '{}'", &original_link);
                trace!("1. assets\n'{:?}'", &self.assets);

                if let Some(asset) = self.assets.get(&original_link) {
                    let depth = self.depth;
                    let new = compute_path_prefix(depth, asset.filename.as_path(), Some(asset));

                    trace!("old content before replacement\n{}", &content);
                    trace!(
                        "{:?}, link '{}' is replaced by '{}'",
                        asset, &original_link, &new
                    );
                    // REAL SRC REPLACING happens here...
                    content = content.replace(&original_link, new.as_str());
                    trace!("new content after replacement\n{}", &content);
                } else if !original_link.trim().starts_with(EMBEDDED_URL_START) {
                    // embedded resource is NOT an error
                    error!("Asset was not found by original_link: {}", original_link);
                    unreachable!("{original_link} should be replaced, but it doesn't.");
                }
            }
            Event::Html(CowStr::from(content))
        }
    }

    fn process_asset(
        &mut self,
        asset: &Asset,
        link_key: &str,
        // old_key: &str,
    ) -> Result<String, Error> {
        trace!("1. DUMP assets:\n{:?}\n", self.assets);
        let asset_link = asset.original_link.clone();
        match self.download_handler.download(asset) {
            Ok(updated_data) => {
                let updated_asset = asset.with_updated_fields(updated_data);
                // replaced previous asset by new, updated one
                self.assets
                    .insert(link_key.to_string(), updated_asset.clone());
                trace!("2. DUMP assets:\n{:?}", self.assets);
                Ok(updated_asset.filename.to_string_lossy().to_string())
            }
            Err(error) => {
                error!("Downloading '{}' has failed: '{error}'", &asset_link);
                Err(error)
            }
        }
    }
}

/// Rewrites local `.md` links inside HTML `href` attributes to `.html`.
/// The source HTML may be a partial tag (an inline `<a>` opening/closing tag),
/// so the fix is applied textually rather than through a parsed DOM.
fn fix_html_links(html: &str) -> CowStr<'_> {
    CowStr::from(HREF_ATTR.replace_all(html, |caps: &Captures<'_>| {
        let dest = &caps[2];
        if dest.starts_with('#') || has_scheme(dest) {
            return caps[0].to_string();
        }
        if let Some((path, fragment)) = dest.split_once('#') {
            if let Some(stripped) = path.strip_suffix(".md") {
                return format!("{}{}.html#{}{}", &caps[1], stripped, fragment, &caps[3]);
            }
        } else if let Some(stripped) = dest.strip_suffix(".md") {
            return format!("{}{}.html{}", &caps[1], stripped, &caps[3]);
        }
        caps[0].to_string()
    }))
}

/// Modifies links to work with the generated HTML, mirroring mdbook's HTML renderer.
/// For local paths, this changes the `.md` extension to `.html` (keeping any `#anchor`).
/// Fragment-only links (e.g. `#section`) and links with a scheme (e.g. `https://`)
/// are left as-is.
fn fix_link<'a>(link: CowStr<'a>) -> CowStr<'a> {
    // Fragment-only link (e.g. `#section`).
    if link.starts_with('#') {
        return link;
    }
    // Don't modify links with schemes like `https://`.
    if has_scheme(&link) {
        return link;
    }
    // This is a relative local link, change the `.md` extension to `.html`.
    if let Some((path, fragment)) = link.split_once('#') {
        if let Some(stripped) = path.strip_suffix(".md") {
            return CowStr::from(format!("{}.html#{}", stripped, fragment));
        }
    } else if let Some(stripped) = link.strip_suffix(".md") {
        return CowStr::from(format!("{}.html", stripped));
    }
    link
}

/// Checks whether the link starts with a URI scheme (e.g. `https://`).
/// Mirrors mdbook's `^[a-z][a-z0-9+.-]*:` scheme regex.
fn has_scheme(link: &str) -> bool {
    match link.split_once(':') {
        Some((scheme, _)) => {
            let mut chars = scheme.chars();
            match chars.next() {
                Some(c) if c.is_ascii_lowercase() => {}
                _ => return false,
            }
            chars.all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '.' | '-')
            })
        }
        None => false,
    }
}

// Important code for correct computation of resource source on local file system.
// depth - how deep is folder's inclusion level
// path - current path to resource to be analysed
// asset - we need only true/false value (currently None/Some)
fn compute_path_prefix(depth: usize, path: &Path, asset: Option<&Asset>) -> String {
    let mut fsp = OsString::new();

    if path.starts_with("..") {
        for (i, component) in path.components().enumerate() {
            if i > 0 {
                fsp.push("/");
            }
            fsp.push(component);
        }
    } else {
        let mut first_component = true;
        for component in path.components() {
            // Skip root directory component for absolute paths
            if matches!(component, Component::RootDir) {
                continue;
            }
            // Add separator "/" between components (but not before the first one)
            if !first_component {
                fsp.push("/");
            }

            fsp.push(component);
            first_component = false;
        }
    }

    let filename = fsp
        .into_string()
        .unwrap_or_else(|orig| orig.to_string_lossy().to_string());

    if has_no_prefix_in_name(filename.as_str()) && asset.is_none() {
        filename
    } else {
        (0..depth)
            .map(|_| "..")
            .chain(iter::once(filename.as_str()))
            .collect::<Vec<_>>()
            .join("/")
    }
}

fn has_no_prefix_in_name(path: &str) -> bool {
    let path = Path::new(path);
    let mut components = path.components();
    match components.next() {
        Some(Component::Normal(_)) => {
            // Если это первый и единственный компонент - это просто имя файла
            components.next().is_none()
        }
        _ => false, // Есть префиксы (ParentDir, RootDir, CurDir, Prefix и т.д.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_has_prefix_in_file_name_linux() {
        assert!(!has_no_prefix_in_name("../../../dir/file.txt")); // prefixes
        assert!(has_no_prefix_in_name("file.txt")); // no prefixes
        assert!(!has_no_prefix_in_name("./file.txt")); // prefix
        assert!(!has_no_prefix_in_name("/file.txt")); // absolute path
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_has_prefix_in_file_name_windows() {
        assert!(!has_no_prefix_in_name("..\\..\\..\\dir\\file.txt")); // prefixes
        assert!(has_no_prefix_in_name("file.txt")); // no prefixes
        assert!(!has_no_prefix_in_name("C:\\Users\\file.txt")); // prefixes (Windows)
        assert!(!has_no_prefix_in_name(".\\file.txt")); // prefix
        assert!(!has_no_prefix_in_name("\\file.txt")); // absolute path
    }

    #[test]
    fn test_compute_path_prefix_zero_depth() {
        let path = Path::new("file.txt");
        assert_eq!(compute_path_prefix(0, path, None), "file.txt");

        let path = Path::new("dir/file.txt");
        assert_eq!(compute_path_prefix(0, path, None), "dir/file.txt");
    }

    #[test]
    fn test_compute_path_prefix_with_depth() {
        let path = Path::new("file.txt");
        assert_eq!(compute_path_prefix(0, path, None), "file.txt");
        assert_eq!(compute_path_prefix(1, path, None), "file.txt");
        assert_eq!(compute_path_prefix(2, path, None), "file.txt");
        assert_eq!(compute_path_prefix(3, path, None), "file.txt");
    }

    #[test]
    fn test_compute_path_prefix_with_complex_path() {
        let path = Path::new("dir1/dir2/file.txt");
        assert_eq!(compute_path_prefix(1, path, None), "../dir1/dir2/file.txt");
        assert_eq!(
            compute_path_prefix(2, path, None),
            "../../dir1/dir2/file.txt"
        );
    }

    #[test]
    fn test_compute_path_prefix_with_absolute_path() {
        let path = Path::new("/dir1/dir2/file.txt");
        assert_eq!(compute_path_prefix(1, path, None), "../dir1/dir2/file.txt");
        assert_eq!(
            compute_path_prefix(2, path, None),
            "../../dir1/dir2/file.txt"
        );
    }

    #[test]
    fn test_compute_path_prefix_with_empty_path() {
        let path = Path::new("");
        assert_eq!(compute_path_prefix(1, path, None), "../");
        assert_eq!(compute_path_prefix(2, path, None), "../../");
    }

    #[test]
    fn test_compute_path_prefix_with_unicode() {
        let path = Path::new("директория/файл.txt");
        assert_eq!(compute_path_prefix(1, path, None), "../директория/файл.txt");
        assert_eq!(
            compute_path_prefix(2, path, None),
            "../../директория/файл.txt"
        );
    }

    #[test]
    fn test_compute_path_prefix_with_spaces() {
        let path = Path::new("my documents/important file.txt");
        assert_eq!(
            compute_path_prefix(1, path, None),
            "../my documents/important file.txt"
        );
    }

    #[test]
    fn test_compute_path_prefix_large_depth() {
        let path = Path::new("../file.txt");
        let expected = "../../../../../../file.txt";
        assert_eq!(compute_path_prefix(5, path, None), expected);
    }

    #[test]
    fn test_compute_path_prefix_root_only() {
        let path = Path::new("/");
        assert_eq!(compute_path_prefix(1, path, None), "../");
        assert_eq!(compute_path_prefix(2, path, None), "../../");
    }

    #[test]
    fn test_compute_path_prefix_dot_paths() {
        let path = Path::new("./file.txt");
        assert_eq!(compute_path_prefix(1, path, None), ".././file.txt");

        let path = Path::new("../file.txt");
        assert_eq!(compute_path_prefix(1, path, None), "../../file.txt");
    }

    #[test]
    fn test_fix_link_converts_markdown_extension() {
        assert_eq!(
            fix_link(CowStr::from("chapter36.md")).as_ref(),
            "chapter36.html"
        );
        assert_eq!(
            fix_link(CowStr::from("chapter36.md#foo")).as_ref(),
            "chapter36.html#foo"
        );
        assert_eq!(
            fix_link(CowStr::from("../chapter2.md")).as_ref(),
            "../chapter2.html"
        );
        assert_eq!(
            fix_link(CowStr::from("chapter_1/index.md#intro")).as_ref(),
            "chapter_1/index.html#intro"
        );
    }

    #[test]
    fn test_fix_link_leaves_non_markdown_links_unchanged() {
        assert_eq!(
            fix_link(CowStr::from("https://example.com/a.md")).as_ref(),
            "https://example.com/a.md"
        );
        assert_eq!(fix_link(CowStr::from("#section")).as_ref(), "#section");
        assert_eq!(
            fix_link(CowStr::from("chapter36.html")).as_ref(),
            "chapter36.html"
        );
        assert_eq!(fix_link(CowStr::from("image.png")).as_ref(), "image.png");
        assert_eq!(
            fix_link(CowStr::from("mailto:test@example.com")).as_ref(),
            "mailto:test@example.com"
        );
        assert_eq!(fix_link(CowStr::from("")).as_ref(), "");
    }

    #[test]
    fn test_fix_link_with_fragment() {
        let link = "chapter36.md#intro";
        assert_eq!(
            fix_link(CowStr::from(link)).as_ref(),
            "chapter36.html#intro"
        );

        let link = "a.md#b.md";
        assert_eq!(fix_link(CowStr::from(link)).as_ref(), "a.html#b.md");
    }
}
