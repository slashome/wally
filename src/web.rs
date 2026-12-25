//! Images found on the web: asking a search engine for large, wide images, and
//! downloading one into a folder.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use ureq::Agent;

use crate::library;

/// How many results a page of results holds.
pub const PAGE_SIZE: usize = 35;

/// How much of an image `details` reads to find its size, in bytes.
const HEADER_BYTES: u64 = 128 * 1024;

/// The largest thumbnail `thumbnail` accepts, in bytes.
const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

/// The largest image `download` accepts, in bytes.
const MAX_IMAGE_BYTES: u64 = 200 * 1024 * 1024;

/// The browser wally introduces itself as: the engines answer a bare client
/// with a page meant for robots.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// A search engine `wally find` can ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    /// Bing Images, read from its page of results: no account needed.
    #[default]
    Bing,
}

impl Provider {
    /// Every provider, in the order the help lists them.
    pub const ALL: [Provider; 1] = [Provider::Bing];

    /// The provider as written on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Bing => "bing",
        }
    }
}

impl FromStr for Provider {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        Provider::ALL
            .into_iter()
            .find(|p| p.name() == s)
            .with_context(|| {
                let names: Vec<_> = Provider::ALL.iter().map(|p| p.name()).collect();
                format!("unknown provider `{s}`: one of {}", names.join(", "))
            })
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The smallest size a result may have, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinSize {
    /// The smallest width.
    pub width: u32,
    /// The smallest height.
    pub height: u32,
}

impl Default for MinSize {
    fn default() -> Self {
        MinSize {
            width: 1920,
            height: 1080,
        }
    }
}

impl FromStr for MinSize {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parsed = s
            .split_once(['x', 'X', '×'])
            .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)));
        match parsed {
            Some((width, height)) if width > 0 && height > 0 => Ok(MinSize { width, height }),
            _ => bail!("`{s}` is not a size: width x height, such as 2560x1440"),
        }
    }
}

impl fmt::Display for MinSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// An image a search found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hit {
    /// The title of the image, as the engine gives it.
    pub title: String,
    /// The image itself, full size.
    pub image: String,
    /// The page the image comes from.
    pub page: String,
    /// A small copy of the image, hosted by the engine.
    pub thumbnail: String,
}

impl Hit {
    /// The host of the page the image comes from, `www.` left out.
    pub fn site(&self) -> &str {
        let rest = self.page.split_once("://").map_or(&*self.page, |(_, r)| r);
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        host.strip_prefix("www.").unwrap_or(host)
    }
}

/// The size of an image found on the web.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Details {
    /// Its width, in pixels.
    pub width: u32,
    /// Its height, in pixels.
    pub height: u32,
    /// Its weight, in bytes, when the server tells.
    pub bytes: Option<u64>,
}

/// The HTTP client every request goes through.
fn agent() -> Agent {
    Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// The images `provider` finds for `words`, wide and at least `min` in size,
/// on the page of results `page` (the first is 1).
pub fn search(provider: Provider, words: &[String], min: MinSize, page: usize) -> Result<Vec<Hit>> {
    match provider {
        Provider::Bing => bing(words, min, page),
    }
}

/// Asks Bing Images, filtered on a minimum size and a wide aspect.
fn bing(words: &[String], min: MinSize, page: usize) -> Result<Vec<Hit>> {
    let first = page.saturating_sub(1) * PAGE_SIZE;
    let html = agent()
        .get("https://www.bing.com/images/async")
        .query("q", words.join(" "))
        .query("first", first.to_string())
        .query("count", PAGE_SIZE.to_string())
        .query(
            "qft",
            format!(
                "+filterui:imagesize-custom_{}_{}+filterui:aspect-wide",
                min.width, min.height
            ),
        )
        .query("mmasync", "1")
        .call()
        .context("Bing did not answer")?
        .body_mut()
        .read_to_string()
        .context("cannot read the answer of Bing")?;
    let hits = parse_bing(&html)?;
    if hits.is_empty() && html.to_ascii_lowercase().contains("captcha") {
        bail!("Bing refused the search and asks to prove it is not a robot; try again later");
    }
    Ok(hits)
}

/// The metadata Bing attaches to each result, in its `m` attribute.
#[derive(Deserialize)]
struct BingMeta {
    #[serde(default)]
    t: String,
    murl: String,
    #[serde(default)]
    purl: String,
    #[serde(default)]
    turl: String,
}

/// The results of a page of Bing Images.
fn parse_bing(html: &str) -> Result<Vec<Hit>> {
    let anchor = Regex::new(r#"<a\b[^>]*\bclass="iusc"[^>]*>"#)?;
    let meta = Regex::new(r#"\bm="([^"]*)""#)?;
    let mut hits = Vec::new();
    for tag in anchor.find_iter(html) {
        let Some(attribute) = meta.captures(tag.as_str()) else {
            continue;
        };
        let json = html_escape::decode_html_entities(&attribute[1]);
        let Ok(m) = serde_json::from_str::<BingMeta>(&json) else {
            continue;
        };
        hits.push(Hit {
            title: html_escape::decode_html_entities(m.t.trim()).into_owned(),
            image: encode_url(&m.murl),
            page: encode_url(&m.purl),
            thumbnail: encode_url(&m.turl),
        });
    }
    Ok(hits)
}

/// The width, height and weight of the image at `url`, read from its first
/// bytes only.
pub fn details(url: &str) -> Result<Details> {
    let mut response = agent()
        .get(url)
        .header("Range", format!("bytes=0-{}", HEADER_BYTES - 1))
        .call()
        .with_context(|| format!("cannot reach {url}"))?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let bytes = match header("content-range") {
        Some(range) => total_of_range(&range),
        None => header("content-length").and_then(|l| l.trim().parse().ok()),
    };
    let mut head = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(HEADER_BYTES)
        .read_to_end(&mut head)
        .with_context(|| format!("cannot read {url}"))?;
    let size = imagesize::blob_size(&head).with_context(|| format!("{url} is not an image"))?;
    Ok(Details {
        width: u32::try_from(size.width)?,
        height: u32::try_from(size.height)?,
        bytes,
    })
}

/// The whole length a `Content-Range` header gives, as in `bytes 0-99/4000`.
fn total_of_range(range: &str) -> Option<u64> {
    range.rsplit_once('/')?.1.trim().parse().ok()
}

/// The thumbnail of `hit`, sized for a preview, as encoded bytes: the
/// thumbnail service of Bing scales its copies on demand.
pub fn thumbnail(hit: &Hit) -> Result<Vec<u8>> {
    let url = preview_url(&hit.thumbnail);
    agent()
        .get(&url)
        .call()
        .with_context(|| format!("cannot reach {url}"))?
        .body_mut()
        .with_config()
        .limit(MAX_THUMBNAIL_BYTES)
        .read_to_vec()
        .with_context(|| format!("cannot read {url}"))
}

/// The address of a copy of `thumbnail` scaled to 1200x800, when it is one
/// of Bing's.
pub fn preview_url(thumbnail: &str) -> String {
    if !thumbnail.contains(".mm.bing.net/th") {
        return thumbnail.to_string();
    }
    let separator = if thumbnail.contains('?') { '&' } else { '?' };
    format!("{thumbnail}{separator}w=1200&h=800&c=7")
}

/// `bytes` written for a person: `840 KB`, `4.2 MB`.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB * KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else {
        format!("{:.1} MB", b / KB / KB)
    }
}

/// `url` with the characters an address may not hold raw, such as spaces and
/// accents, percent-encoded; the escapes already there are kept.
fn encode_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for byte in url.bytes() {
        if byte.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The extension of an image of MIME type `mime`, if macOS can show it.
fn extension_of(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next().unwrap_or(mime).trim();
    Some(match essence.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/gif" => "gif",
        "image/tiff" => "tiff",
        "image/bmp" => "bmp",
        _ => return None,
    })
}

/// How an image added from the web is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Naming<'a> {
    /// The name its address gives it, after this prefix (possibly empty).
    Prefix(&'a str),
    /// This name, chosen by hand: no prefix, the extension added if missing.
    Named(&'a str),
}

/// `text` with every character a file name had better not hold replaced by
/// `-`, and no `-` or `.` at either end.
fn clean(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    cleaned.trim_matches(['-', '.']).to_string()
}

/// The name the address `url` gives its image, without extension, and the
/// extension: the one of the address when it is an image's, else the one
/// `mime` calls for.
fn address_name(url: &str, mime: &str) -> (String, String) {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or("");
    let cleaned = clean(&percent_decode(last));
    let name = if cleaned.is_empty() {
        "image".to_string()
    } else {
        cleaned
    };
    if library::is_image(Path::new(&name))
        && let Some((stem, extension)) = name.rsplit_once('.')
    {
        return (stem.to_string(), extension.to_string());
    }
    (name, extension_of(mime).unwrap_or("jpg").to_string())
}

/// The name, without extension, wally gives the image of `url` when none is
/// chosen and no prefix is set.
pub fn suggested_name(url: &str) -> String {
    address_name(url, "").0
}

/// The file name to save the image of `url`, of MIME type `mime`, as.
fn file_name(url: &str, mime: &str, naming: Naming) -> String {
    let (stem, extension) = address_name(url, mime);
    match naming {
        Naming::Prefix(prefix) => format!("{}{stem}.{extension}", clean(prefix)),
        Naming::Named(name) => {
            let name = clean(name);
            if name.is_empty() {
                format!("{stem}.{extension}")
            } else if library::is_image(Path::new(&name)) {
                name
            } else {
                format!("{name}.{extension}")
            }
        }
    }
}

/// `text` with its `%XX` escapes decoded, kept as is where they are not UTF-8.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// `folder/name`, or `folder/<stem>-2.<ext>` and so on when it is taken.
fn free_path(folder: &Path, name: &str) -> PathBuf {
    let candidate = folder.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    (2..)
        .map(|n| folder.join(format!("{stem}-{n}.{extension}")))
        .find(|p| !p.exists())
        .expect("an unbounded range always yields a free name")
}

/// The image at `url`, full size, as encoded bytes. Refuses what is not an
/// image.
pub fn original(url: &str) -> Result<Vec<u8>> {
    fetch_image(url).map(|(bytes, _)| bytes)
}

/// The image at `url` as encoded bytes, and its MIME type when the server
/// gives one. Refuses what is not an image macOS can show.
fn fetch_image(url: &str) -> Result<(Vec<u8>, String)> {
    let mut response = agent()
        .get(url)
        .call()
        .with_context(|| format!("cannot download {url}"))?;
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !mime.is_empty() && extension_of(&mime).is_none() {
        bail!("{url} is not an image macOS can show ({mime})");
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_IMAGE_BYTES)
        .read_to_vec()
        .with_context(|| format!("cannot download {url}"))?;
    Ok((bytes, mime))
}

/// Downloads the image at `url` into `folder`, created if missing, named as
/// `naming` says, and returns where it landed. Refuses what is not an image.
pub fn download(url: &str, folder: &Path, naming: Naming) -> Result<PathBuf> {
    let (bytes, mime) = fetch_image(url)?;
    fs::create_dir_all(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    let path = free_path(folder, &file_name(url, &mime, naming));
    let draft = path.with_extension("part");
    fs::write(&draft, &bytes).with_context(|| format!("cannot write {}", draft.display()))?;
    fs::rename(&draft, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BING_PAGE: &str = r#"<div class="imgpt"><a class="iusc" style="height:110px" m="{&quot;cid&quot;:&quot;4dIgJ96f&quot;,&quot;purl&quot;:&quot;https://www.example.com/forest.htm&quot;,&quot;murl&quot;:&quot;https://img.example.com/forest.jpg?w=2000&quot;,&quot;turl&quot;:&quot;https://ts2.mm.bing.net/th?id=OIP.4d&amp;pid=15.1&quot;,&quot;t&quot;:&quot;For&#234;t &amp;amp; brume&quot;}" href="/images/search?view=detailV2"></a></div>
<a class="iusc" m="not json" href="/x"></a>
<a class="other" m="{&quot;murl&quot;:&quot;https://elsewhere/a.png&quot;}"></a>
<a href="/y" class="iusc" m="{&quot;murl&quot;:&quot;https://img.example.com/sea.png&quot;}"></a>"#;

    #[test]
    fn the_results_of_bing_are_read_from_their_metadata() {
        let hits = parse_bing(BING_PAGE).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Forêt & brume");
        assert_eq!(hits[0].image, "https://img.example.com/forest.jpg?w=2000");
        assert_eq!(hits[0].page, "https://www.example.com/forest.htm");
        assert_eq!(
            hits[0].thumbnail,
            "https://ts2.mm.bing.net/th?id=OIP.4d&pid=15.1"
        );
        assert_eq!(hits[0].site(), "example.com");
        assert_eq!(hits[1].image, "https://img.example.com/sea.png");
        assert_eq!(hits[1].site(), "");
    }

    #[test]
    fn a_page_without_results_gives_none() {
        assert!(
            parse_bing("<html><body>nothing</body></html>")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_provider_is_named_on_the_command_line() {
        assert_eq!("bing".parse::<Provider>().unwrap(), Provider::Bing);
        assert!("duckduckgo".parse::<Provider>().is_err());
    }

    #[test]
    fn the_file_name_comes_from_the_url_and_the_type() {
        assert_eq!(
            file_name(
                "https://x/a/For%C3%AAt%20brume.JPG?w=2000",
                "",
                Naming::Prefix("")
            ),
            "Forêt-brume.JPG"
        );
        assert_eq!(
            file_name("https://x/photo-123?id=4", "image/webp", Naming::Prefix("")),
            "photo-123.webp"
        );
        assert_eq!(
            file_name("https://x/", "image/png; q=1", Naming::Prefix("")),
            "image.png"
        );
        assert_eq!(
            file_name("https://x/page.php", "image/jpeg", Naming::Prefix("")),
            "page.php.jpg"
        );
    }

    #[test]
    fn a_prefix_goes_before_the_name_of_the_address_only() {
        let url = "https://x/Site%204.jpg";
        assert_eq!(file_name(url, "", Naming::Prefix("zzz_")), "zzz_Site-4.jpg");
        assert_eq!(
            file_name(
                url,
                "",
                Naming::Named("people_activism_christian-des-pallieres_04")
            ),
            "people_activism_christian-des-pallieres_04.jpg"
        );
        assert_eq!(file_name(url, "", Naming::Named("sea.png")), "sea.png");
        assert_eq!(file_name(url, "", Naming::Named(" / ")), "Site-4.jpg");
        assert_eq!(
            file_name(
                "https://x/photo?id=4",
                "image/webp",
                Naming::Named("photo à trier")
            ),
            "photo-à-trier.webp"
        );
        assert_eq!(suggested_name(url), "Site-4");
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_path(dir.path(), "a.jpg"), dir.path().join("a.jpg"));
        fs::write(dir.path().join("a.jpg"), b"").unwrap();
        fs::write(dir.path().join("a-2.jpg"), b"").unwrap();
        assert_eq!(free_path(dir.path(), "a.jpg"), dir.path().join("a-3.jpg"));
    }

    #[test]
    fn an_address_is_encoded_where_it_has_to_be() {
        assert_eq!(
            encode_url("https://x/2025-09/Site 4.jpg"),
            "https://x/2025-09/Site%204.jpg"
        );
        assert_eq!(
            encode_url("https://x/Clémence.jpg"),
            "https://x/Cl%C3%A9mence.jpg"
        );
        assert_eq!(
            encode_url("https://x/a%20b.jpg?w=1&h=2#top"),
            "https://x/a%20b.jpg?w=1&h=2#top"
        );
        assert_eq!(
            file_name(&encode_url("https://x/Site 4.jpg"), "", Naming::Prefix("")),
            "Site-4.jpg"
        );
    }

    #[test]
    fn a_minimum_size_is_a_width_by_a_height() {
        let size = "2560x1440".parse::<MinSize>().unwrap();
        assert_eq!((size.width, size.height), (2560, 1440));
        assert_eq!(
            "3840 × 2160".parse::<MinSize>().unwrap().to_string(),
            "3840x2160"
        );
        assert!("2560".parse::<MinSize>().is_err());
        assert!("0x1080".parse::<MinSize>().is_err());
        assert_eq!(MinSize::default().to_string(), "1920x1080");
    }

    #[test]
    fn a_bing_thumbnail_is_asked_for_at_preview_size() {
        assert_eq!(
            preview_url("https://ts1.mm.bing.net/th?id=OIP.Yn&pid=15.1"),
            "https://ts1.mm.bing.net/th?id=OIP.Yn&pid=15.1&w=1200&h=800&c=7"
        );
        assert_eq!(
            preview_url("https://tse2.mm.bing.net/th/id/OIP.Yn"),
            "https://tse2.mm.bing.net/th/id/OIP.Yn?w=1200&h=800&c=7"
        );
        assert_eq!(preview_url("https://x/a.jpg"), "https://x/a.jpg");
    }

    #[test]
    fn the_weight_is_the_total_of_the_range() {
        assert_eq!(total_of_range("bytes 0-131071/444342"), Some(444_342));
        assert_eq!(total_of_range("bytes 0-99/*"), None);
        assert_eq!(total_of_range("nonsense"), None);
    }

    #[test]
    fn a_weight_is_written_in_kilobytes_or_megabytes() {
        assert_eq!(human_size(12), "1 KB");
        assert_eq!(human_size(444_342), "434 KB");
        assert_eq!(human_size(7_678_902), "7.3 MB");
    }

    #[test]
    fn only_the_types_macos_shows_are_images() {
        assert_eq!(extension_of("image/jpeg"), Some("jpg"));
        assert_eq!(extension_of("IMAGE/PNG; charset=binary"), Some("png"));
        assert_eq!(extension_of("text/html"), None);
    }
}
