//! The gallery `wally search` opens in a terminal: the images of the sources
//! that match, in a table on the left, a preview of the selected one on the
//! right, and a key to put it on a screen.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use image::DynamicImage;
use image::imageops::FilterType;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect, Size};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};

use crate::paths;
use crate::web;

/// The largest an image is kept in memory for its preview, in pixels.
const PREVIEW_WIDTH: u32 = 2560;
const PREVIEW_HEIGHT: u32 = 1600;

/// How many rows Page Up and Page Down move.
const PAGE_STEP: usize = 10;

/// How long the gallery waits for a key before it looks at the reports.
const TICK: Duration = Duration::from_millis(50);

/// The size of an image of the sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Details {
    width: u32,
    height: u32,
    bytes: u64,
}

/// Where the preview of an image stands.
#[derive(Default)]
enum Preview {
    /// Not asked for yet.
    #[default]
    Unasked,
    /// Being read.
    Pending,
    /// Read and scaled down.
    Ready(DynamicImage),
    /// Unreadable.
    Failed,
}

/// What a background thread reports.
enum Report {
    /// The size of the image at an index, if it could be read.
    Details(usize, Option<Details>),
    /// The image at an index, scaled down for its preview, if it could be read.
    Preview(usize, Option<DynamicImage>),
}

/// The preview on screen: the image it shows, the area it was fitted to, and
/// the image encoded for the terminal.
struct Shown {
    index: usize,
    area: Rect,
    image: Option<Protocol>,
}

/// The state of the gallery.
struct Gallery<'a> {
    title: &'a str,
    images: Vec<PathBuf>,
    details: Vec<Option<Details>>,
    asked: HashSet<usize>,
    previews: Vec<Preview>,
    table: TableState,
    status: String,
    shown: Option<Shown>,
    reports: Sender<Report>,
}

/// Opens the gallery on `images`, titled `title`. `show` puts an image on the
/// first screen and says where it went.
pub fn run(
    title: &str,
    images: Vec<PathBuf>,
    show: &dyn Fn(&Path) -> Result<String>,
) -> Result<()> {
    let mut terminal = ratatui::init();
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let (sender, receiver) = mpsc::channel();
    let count = images.len();
    let mut gallery = Gallery {
        title,
        images,
        details: vec![None; count],
        asked: HashSet::new(),
        previews: (0..count).map(|_| Preview::Unasked).collect(),
        table: TableState::default(),
        status: String::new(),
        shown: None,
        reports: sender,
    };
    gallery.select(0);
    let outcome = gallery.event_loop(&mut terminal, &picker, &receiver, show);
    ratatui::restore();
    outcome
}

impl Gallery<'_> {
    /// Draws, reads the keys and the reports, until the gallery is left.
    fn event_loop(
        &mut self,
        terminal: &mut DefaultTerminal,
        picker: &Picker,
        receiver: &Receiver<Report>,
        show: &dyn Fn(&Path) -> Result<String>,
    ) -> Result<()> {
        loop {
            terminal.draw(|frame| self.draw(frame, picker))?;
            if event::poll(TICK)?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && !self.key(key, show)
            {
                return Ok(());
            }
            while let Ok(report) = receiver.try_recv() {
                self.receive(report);
            }
        }
    }

    /// Takes a report of a background thread into account.
    fn receive(&mut self, report: Report) {
        match report {
            Report::Details(index, details) => {
                if let Some(slot) = self.details.get_mut(index) {
                    *slot = details;
                }
            }
            Report::Preview(index, image) => {
                if let Some(slot) = self.previews.get_mut(index) {
                    *slot = image.map_or(Preview::Failed, Preview::Ready);
                }
                if self.shown.as_ref().is_some_and(|s| s.index == index) {
                    self.shown = None;
                }
            }
        }
    }

    /// Acts on `key`; false when it leaves the gallery.
    fn key(&mut self, key: KeyEvent, show: &dyn Fn(&Path) -> Result<String>) -> bool {
        let last = self.images.len().saturating_sub(1);
        let selected = self.table.selected().unwrap_or(0);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Down | KeyCode::Char('j') => self.select(selected + 1),
            KeyCode::Up | KeyCode::Char('k') => self.select(selected.saturating_sub(1)),
            KeyCode::PageDown => self.select(selected + PAGE_STEP),
            KeyCode::PageUp => self.select(selected.saturating_sub(PAGE_STEP)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(last),
            KeyCode::Enter | KeyCode::Char('s') => {
                if let Some(image) = self.selected() {
                    self.status = match show(&image) {
                        Ok(said) => format!("shown: {said}"),
                        Err(e) => format!("{e:#}"),
                    };
                }
            }
            KeyCode::Char('o') => self.open(&[]),
            KeyCode::Char('f') => self.open(&["-R"]),
            _ => {}
        }
        true
    }

    /// Selects the row at `index`, kept within the list, and reads its image
    /// for the preview.
    fn select(&mut self, index: usize) {
        let index = index.min(self.images.len().saturating_sub(1));
        self.table.select(Some(index));
        self.fetch_preview(index);
    }

    /// The image selected.
    fn selected(&self) -> Option<PathBuf> {
        self.images.get(self.table.selected()?).cloned()
    }

    /// Opens the selected image with `open` and `flags`: in its application,
    /// or in the Finder with `-R`.
    fn open(&mut self, flags: &[&str]) {
        let Some(image) = self.selected() else {
            return;
        };
        self.status = match Command::new("open").args(flags).arg(&image).status() {
            Ok(s) if s.success() => format!("opened {}", paths::tilde(&image)),
            _ => format!("cannot open {}", paths::tilde(&image)),
        };
    }

    /// Reads the size of the images at `indexes` in the background, each once:
    /// only the rows on screen, a source in iCloud downloading what is read.
    fn fetch_details(&mut self, indexes: impl Iterator<Item = usize>) {
        let wanted: Vec<(usize, PathBuf)> = indexes
            .filter(|i| self.asked.insert(*i))
            .filter_map(|i| Some((i, self.images.get(i)?.clone())))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let reports = self.reports.clone();
        thread::spawn(move || {
            for (index, path) in wanted {
                let _ = reports.send(Report::Details(index, details_of(&path)));
            }
        });
    }

    /// Reads the image at `index` for its preview in the background, once.
    fn fetch_preview(&mut self, index: usize) {
        match self.previews.get_mut(index) {
            Some(slot @ Preview::Unasked) => *slot = Preview::Pending,
            _ => return,
        }
        let (reports, path) = (self.reports.clone(), self.images[index].clone());
        thread::spawn(move || {
            let _ = reports.send(Report::Preview(index, preview_of(&path)));
        });
    }

    /// Draws the gallery.
    fn draw(&mut self, frame: &mut Frame, picker: &Picker) {
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
        let [list, side] =
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
                .areas(body);
        self.draw_table(frame, list);
        self.draw_side(frame, side, picker);
        frame.render_widget(self.footer(), footer);
    }

    /// Draws the table of images, and reads the size of those on screen.
    fn draw_table(&mut self, frame: &mut Frame, area: Rect) {
        let header = Row::new(["#", "size", "weight", "name"])
            .style(Style::new().add_modifier(Modifier::BOLD));
        let rows = self.images.iter().enumerate().map(|(n, path)| {
            let (size, weight) = columns(self.details[n], self.asked.contains(&n));
            Row::new([
                (n + 1).to_string(),
                size,
                weight,
                path.file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ])
        });
        let title = format!(" {} · {} images ", self.title, self.images.len());
        let table = Table::new(
            rows,
            [
                Constraint::Length(5),
                Constraint::Length(11),
                Constraint::Length(8),
                Constraint::Fill(1),
            ],
        )
        .header(header)
        .block(Block::bordered().title(title))
        .row_highlight_style(Style::new().reversed());
        frame.render_stateful_widget(table, area, &mut self.table);
        let visible = usize::from(area.height.saturating_sub(3));
        let first = self.table.offset();
        self.fetch_details(first..first + visible);
    }

    /// Draws the preview of the selected image and its path.
    fn draw_side(&mut self, frame: &mut Frame, area: Rect, picker: &Picker) {
        let block = Block::bordered().title(" preview ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [image_area, caption] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(2)]).areas(inner);
        let Some(index) = self.table.selected() else {
            return;
        };
        if !self
            .shown
            .as_ref()
            .is_some_and(|s| s.index == index && s.area == image_area)
        {
            self.shown = Some(Shown {
                index,
                area: image_area,
                image: self.encode(index, image_area, picker),
            });
        }
        match (&self.shown, &self.previews[index]) {
            (
                Some(Shown {
                    image: Some(image), ..
                }),
                _,
            ) => {
                frame.render_widget(Image::new(image), image_area);
            }
            (_, Preview::Failed) => {
                frame.render_widget(Paragraph::new("no preview").dim(), image_area)
            }
            _ => frame.render_widget(Paragraph::new("loading…").dim(), image_area),
        }
        frame.render_widget(
            Paragraph::new(Line::from(paths::tilde(&self.images[index]).dim()))
                .wrap(Wrap { trim: true }),
            caption,
        );
    }

    /// The image at `index`, scaled to fill `area` and encoded for the
    /// terminal, once it has been read.
    fn encode(&self, index: usize, area: Rect, picker: &Picker) -> Option<Protocol> {
        let Preview::Ready(image) = self.previews.get(index)? else {
            return None;
        };
        picker
            .new_protocol(
                image.clone(),
                Size::new(area.width, area.height),
                Resize::Scale(Some(FilterType::Triangle)),
            )
            .ok()
    }

    /// The line of keys, and what happened last.
    fn footer(&self) -> Line<'_> {
        let keys = [
            ("↑↓", "move"),
            ("⏎", "show"),
            ("o", "open"),
            ("f", "reveal in Finder"),
            ("q", "quit"),
        ];
        let mut spans: Vec<Span> = keys
            .iter()
            .flat_map(|(key, what)| [Span::from(*key).bold(), Span::from(format!(" {what}  "))])
            .collect();
        spans.push(Span::from(self.status.as_str()).dim());
        Line::from(spans)
    }
}

/// The size and weight of the image at `path`, read from its first bytes.
fn details_of(path: &Path) -> Option<Details> {
    let size = imagesize::size(path).ok()?;
    Some(Details {
        width: u32::try_from(size.width).ok()?,
        height: u32::try_from(size.height).ok()?,
        bytes: fs::metadata(path).ok()?.len(),
    })
}

/// The image at `path`, scaled down for a preview: read by wally, or
/// converted by `sips` for the formats it cannot read, such as AVIF.
fn preview_of(path: &Path) -> Option<DynamicImage> {
    let image = image::open(path).ok().or_else(|| converted(path))?;
    Some(
        if image.width() > PREVIEW_WIDTH || image.height() > PREVIEW_HEIGHT {
            image.thumbnail(PREVIEW_WIDTH, PREVIEW_HEIGHT)
        } else {
            image
        },
    )
}

/// The image at `path` converted to JPEG by macOS's `sips`, read back.
fn converted(path: &Path) -> Option<DynamicImage> {
    let out = std::env::temp_dir().join(format!("wally-preview-{}.jpg", std::process::id()));
    let ok = Command::new("sips")
        .args(["-s", "format", "jpeg", "-Z", &PREVIEW_WIDTH.to_string()])
        .arg(path)
        .arg("--out")
        .arg(&out)
        .output()
        .is_ok_and(|o| o.status.success());
    let image = ok.then(|| image::open(&out).ok()).flatten();
    let _ = fs::remove_file(&out);
    image
}

/// The size and weight columns of an image: `…` while asked for, `?` when
/// unreadable, blank before it is asked for.
fn columns(details: Option<Details>, asked: bool) -> (String, String) {
    match (details, asked) {
        (Some(d), _) => (
            format!("{}×{}", d.width, d.height),
            web::human_size(d.bytes),
        ),
        (None, true) => ("…".into(), "…".into()),
        (None, false) => (String::new(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_columns_say_what_is_known_of_a_size() {
        let known = Details {
            width: 3840,
            height: 2160,
            bytes: 7_678_902,
        };
        assert_eq!(
            columns(Some(known), true),
            ("3840×2160".into(), "7.3 MB".into())
        );
        assert_eq!(columns(None, true), ("…".into(), "…".into()));
        assert_eq!(columns(None, false), (String::new(), String::new()));
    }

    #[test]
    fn a_local_image_tells_its_size_and_weight() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        DynamicImage::new_rgb8(64, 36).save(&path).unwrap();
        let details = details_of(&path).unwrap();
        assert_eq!((details.width, details.height), (64, 36));
        assert!(details.bytes > 0);
        assert!(preview_of(&path).is_some());
        assert!(details_of(&dir.path().join("missing.png")).is_none());
    }
}
