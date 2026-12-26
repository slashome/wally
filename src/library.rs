//! The images of the sources: walking the folders, and searching them by name.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use regex::RegexBuilder;

/// The extensions macOS can show as a wallpaper, lowercase.
pub const EXTENSIONS: [&str; 11] = [
    "jpg", "jpeg", "png", "heic", "heif", "tif", "tiff", "webp", "avif", "gif", "bmp",
];

/// Whether `path` names an image, by its extension.
pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Every image of `sources`, sorted by path, each once. Hidden files are
/// skipped; subfolders are walked when `recursive` is set. A source that
/// cannot be read is skipped.
pub fn scan(sources: &[PathBuf], recursive: bool) -> Vec<PathBuf> {
    let mut images = BTreeSet::new();
    for source in sources {
        walk(source, recursive, &mut images);
    }
    images.into_iter().collect()
}

/// Adds the images of `dir` to `images`.
fn walk(dir: &Path, recursive: bool, images: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() && recursive => walk(&path, recursive, images),
            Ok(t) if !t.is_dir() && is_image(&path) => {
                images.insert(path);
            }
            _ => {}
        }
    }
}

/// The images whose file name matches every one of `words`, case ignored.
/// With `regex`, each word is an extended regular expression.
pub fn search(images: &[PathBuf], words: &[String], regex: bool) -> Result<Vec<PathBuf>> {
    let matchers = words
        .iter()
        .map(|w| {
            let pattern = if regex { w.clone() } else { regex::escape(w) };
            RegexBuilder::new(&pattern)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("`{w}` is not a regular expression"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(images
        .iter()
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            matchers.iter().all(|m| m.is_match(&name))
        })
        .cloned()
        .collect())
}

/// `text` lowercased, accents dropped, cut into words on everything that is
/// not a letter or a digit.
fn slug_words(text: &str) -> Vec<String> {
    let mut plain = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        match c {
            'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => plain.push('a'),
            'ç' => plain.push('c'),
            'é' | 'è' | 'ê' | 'ë' => plain.push('e'),
            'î' | 'ï' | 'í' | 'ì' => plain.push('i'),
            'ô' | 'ö' | 'ó' | 'ò' | 'õ' => plain.push('o'),
            'û' | 'ü' | 'ú' | 'ù' => plain.push('u'),
            'ÿ' => plain.push('y'),
            'ñ' => plain.push('n'),
            'œ' => plain.push_str("oe"),
            'æ' => plain.push_str("ae"),
            c if c.is_ascii_alphanumeric() => plain.push(c),
            _ => plain.push(' '),
        }
    }
    plain.split_whitespace().map(str::to_string).collect()
}

/// The name, without extension, the next image of the subject `words` would
/// take in the nomenclature of `images` (`<domain>_<path>_<subject>_<NN>`):
/// the path of the classified images whose subject holds every word, the
/// most exact subject first, then the most frequent, and the number after
/// theirs. `None` when no classified image is of that subject.
pub fn suggest_name(images: &[PathBuf], words: &[String]) -> Option<String> {
    let wanted: Vec<String> = words.iter().flat_map(|w| slug_words(w)).collect();
    if wanted.is_empty() {
        return None;
    }
    let stems: Vec<String> = images
        .iter()
        .filter_map(|p| p.file_stem()?.to_str().map(str::to_string))
        .filter(|stem| !stem.starts_with("zzz_"))
        .collect();
    let mut bases: Vec<(String, usize, usize)> = Vec::new();
    for stem in &stems {
        let segments: Vec<&str> = stem.split('_').collect();
        for (i, segment) in segments.iter().enumerate() {
            let tokens: Vec<&str> = segment.split('-').collect();
            if !wanted.iter().all(|w| tokens.contains(&w.as_str())) {
                continue;
            }
            let base = segments[..=i].join("_");
            let extra = tokens.len() - wanted.len().min(tokens.len());
            match bases.iter_mut().find(|(b, _, _)| *b == base) {
                Some((_, _, count)) => *count += 1,
                None => bases.push((base, extra, 1)),
            }
            break;
        }
    }
    let (base, _, _) = bases
        .into_iter()
        .min_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)))?;
    let last = stems
        .iter()
        .filter_map(|stem| {
            if *stem == base {
                return Some(1);
            }
            let rest = stem.strip_prefix(&base)?.strip_prefix('_')?;
            (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
                .then(|| rest.parse::<u32>().ok())
                .flatten()
        })
        .max()
        .unwrap_or(0);
    Some(format!("{base}_{:02}", last + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn only_visible_images_are_found_and_subfolders_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("b.JPG"));
        touch(&root.join("a.webp"));
        touch(&root.join("notes.txt"));
        touch(&root.join(".hidden.png"));
        touch(&root.join("deep/c.png"));
        let flat = scan(&[root.to_path_buf()], false);
        assert_eq!(flat, vec![root.join("a.webp"), root.join("b.JPG")]);
        let deep = scan(&[root.to_path_buf(), root.join("deep")], true);
        assert_eq!(deep.len(), 3);
    }

    #[test]
    fn a_missing_source_is_skipped() {
        assert!(scan(&[PathBuf::from("/nowhere/at/all")], false).is_empty());
    }

    fn library(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| PathBuf::from(format!("/w/{n}")))
            .collect()
    }

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn a_name_follows_the_nomenclature_of_the_subject() {
        let images = library(&[
            "people_activism_christian-and-marie-france-des-pallieres_01.jpg",
            "people_activism_christian-and-marie-france-des-pallieres_02.jpg",
            "people_activism_christian-des-pallieres_landfill.jpg",
            "people_cinema_bourvil_01.jpg",
            "people_cinema_bourvil_wine.jpeg",
            "people_cinema_bourvil-and-louis-de-funes.jpg",
            "people_exploration_mike-horn_01.jpeg",
            "people_exploration_mike-horn_02.jpeg",
            "people_exploration_mike-horn_siberia.jpeg",
            "people_exploration_patrick-deixonne.jpg",
            "zzz_patrick-deixonne-plastique.jpg",
            "nature_forest_misty_09.jpg",
        ]);
        let suggest = |q: &str| suggest_name(&images, &words(q));
        assert_eq!(
            suggest("Christian des Pallières").as_deref(),
            Some("people_activism_christian-des-pallieres_01")
        );
        assert_eq!(
            suggest("bourvil").as_deref(),
            Some("people_cinema_bourvil_02")
        );
        assert_eq!(
            suggest("mike horn").as_deref(),
            Some("people_exploration_mike-horn_03")
        );
        assert_eq!(
            suggest("patrick deixonne").as_deref(),
            Some("people_exploration_patrick-deixonne_02")
        );
        assert_eq!(suggest("misty").as_deref(), Some("nature_forest_misty_10"));
        assert_eq!(
            suggest("louis de funès").as_deref(),
            Some("people_cinema_bourvil-and-louis-de-funes_02")
        );
        assert_eq!(suggest("emma goldman"), None);
        assert_eq!(suggest("  "), None);
    }

    #[test]
    fn every_word_has_to_match_in_any_order_and_case() {
        let images: Vec<PathBuf> = [
            "/w/Dark-Forest.jpg",
            "/w/forest-light.png",
            "/w/dark/sea.png",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let words = vec!["forest".to_string(), "DARK".to_string()];
        assert_eq!(
            search(&images, &words, false).unwrap(),
            vec![images[0].clone()]
        );
        let regex = vec![r"^forest.*\.png$".to_string()];
        assert_eq!(
            search(&images, &regex, true).unwrap(),
            vec![images[1].clone()]
        );
        assert_eq!(search(&images, &[], false).unwrap().len(), 3);
        assert!(search(&images, &["(".to_string()], true).is_err());
    }
}
