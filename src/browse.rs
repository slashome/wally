//! The browser `wally find` opens in a terminal: the results in a table on the
//! left, a preview of the selected one on the right, the arrows to move
//! through them, and a key to add one to a source.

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

use crate::web::{self, Details, Hit, MinSize, Naming, Provider};
use crate::{library, paths};

/// How close to the end of the list the selection gets before the next page
/// of results loads.
const LOOKAHEAD: usize = 5;

/// How many rows Page Up and Page Down move.
const PAGE_STEP: usize = 10;

/// The largest an original is kept in memory for its preview, in pixels.
const PREVIEW_WIDTH: u32 = 2560;
const PREVIEW_HEIGHT: u32 = 1600;

/// How long the browser waits for a key before it looks at the reports.
const TICK: Duration = Duration::from_millis(50);

/// What the browser does with the image it downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    /// Nothing more: it joins the source.
    Keep,
    /// Put it on the first screen.
    Show,
}

/// What a background thread reports.
enum Report {
    /// A page of results, by its number.
    Page(usize, Result<Vec<Hit>>),
    /// The size of the result at an index.
    Details(usize, Option<Details>),
    /// The thumbnail of the result at an index, encoded.
    Thumbnail(usize, Option<Vec<u8>>),
    /// The image of the result at an index, full size or nearly.
    Original(usize, Option<DynamicImage>),
    /// An image downloaded, or why not.
    Added(Result<PathBuf>, Then),
}

/// Something fetched in the background.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Fetch<T> {
    /// Still on its way.
    #[default]
    Pending,
    /// Arrived.
    Ready(T),
    /// Could not be had.
    Failed,
}

impl<T> From<Option<T>> for Fetch<T> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Fetch::Failed, Fetch::Ready)
    }
}

/// A result, with what is known of it so far.
struct Entry {
    /// The result itself.
    hit: Hit,
    /// Its width, height and weight.
    details: Fetch<Details>,
    /// Its thumbnail, encoded.
    thumbnail: Fetch<Vec<u8>>,
    /// The image itself, once the result has been selected.
    original: Option<Fetch<DynamicImage>>,
}

/// The preview on screen: the result it shows, the area it was fitted to, and
/// the image encoded for the terminal.
struct Preview {
    index: usize,
    area: Rect,
    image: Option<Protocol>,
}

/// Where and how the browser saves the images chosen.
pub struct Saving {
    /// The folder they go to.
    pub folder: PathBuf,
    /// What their name starts with when it is not chosen by hand.
    pub prefix: String,
    /// The images of the sources, whose names the name proposed for an image
    /// follows.
    pub library: Vec<PathBuf>,
}

/// The state of the browser.
struct Browser<'a> {
    provider: Provider,
    words: &'a [String],
    min: MinSize,
    saving: Saving,
    renaming: Option<String>,
    entries: Vec<Entry>,
    table: TableState,
    last_page: usize,
    loading: bool,
    exhausted: bool,
    status: String,
    preview: Option<Preview>,
    reports: Sender<Report>,
}

/// Opens the browser on `hits`, page `page` of what `provider` found for
/// `words` at least `min` in size, and saves the images chosen as `saving`
/// says. `show` puts an image on the first screen and says where it went.
pub fn run(
    provider: Provider,
    words: &[String],
    min: MinSize,
    page: usize,
    hits: Vec<Hit>,
    saving: Saving,
    show: &dyn Fn(&Path) -> Result<String>,
) -> Result<()> {
    let mut terminal = ratatui::init();
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let (sender, receiver) = mpsc::channel();
    let status = format!("adds go to {}", paths::tilde(&saving.folder));
    let mut browser = Browser {
        provider,
        words,
        min,
        saving,
        renaming: None,
        entries: Vec::new(),
        table: TableState::default(),
        last_page: page,
        loading: false,
        exhausted: false,
        status,
        preview: None,
        reports: sender,
    };
    browser.append(hits);
    browser.select(0);
    let outcome = browser.event_loop(&mut terminal, &picker, &receiver, show);
    ratatui::restore();
    outcome
}

impl Browser<'_> {
    /// Draws, reads the keys and the reports, until the browser is left.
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
                && !self.key(key)
            {
                return Ok(());
            }
            while let Ok(report) = receiver.try_recv() {
                self.receive(report, show);
            }
        }
    }

    /// Adds `hits` to the list and fetches their size and thumbnail.
    fn append(&mut self, hits: Vec<Hit>) {
        for hit in hits {
            let index = self.entries.len();
            self.fetch(index, &hit);
            self.entries.push(Entry {
                hit,
                details: Fetch::Pending,
                thumbnail: Fetch::Pending,
                original: None,
            });
        }
    }

    /// Fetches the size and the thumbnail of `hit`, at `index`, in the
    /// background.
    fn fetch(&self, index: usize, hit: &Hit) {
        let (reports, image) = (self.reports.clone(), hit.image.clone());
        thread::spawn(move || {
            let details = web::details(&image).ok();
            let _ = reports.send(Report::Details(index, details));
        });
        let (reports, hit) = (self.reports.clone(), hit.clone());
        thread::spawn(move || {
            let thumbnail = web::thumbnail(&hit).ok();
            let _ = reports.send(Report::Thumbnail(index, thumbnail));
        });
    }

    /// Fetches the image of the selected result in the background, scaled
    /// down to what a preview can show, unless it was already asked for.
    fn fetch_original(&mut self) {
        let Some(index) = self.table.selected() else {
            return;
        };
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.original.is_some() {
            return;
        }
        entry.original = Some(Fetch::Pending);
        let (reports, url) = (self.reports.clone(), entry.hit.image.clone());
        thread::spawn(move || {
            let image = web::original(&url)
                .ok()
                .and_then(|bytes| image::load_from_memory(&bytes).ok())
                .map(|image| {
                    if image.width() > PREVIEW_WIDTH || image.height() > PREVIEW_HEIGHT {
                        image.thumbnail(PREVIEW_WIDTH, PREVIEW_HEIGHT)
                    } else {
                        image
                    }
                });
            let _ = reports.send(Report::Original(index, image));
        });
    }

    /// Loads the next page of results when the selection nears the end.
    fn load_more(&mut self) {
        let selected = self.table.selected().unwrap_or(0);
        if self.loading || self.exhausted || selected + LOOKAHEAD < self.entries.len() {
            return;
        }
        self.loading = true;
        let page = self.last_page + 1;
        let (reports, provider, words, min) = (
            self.reports.clone(),
            self.provider,
            self.words.to_vec(),
            self.min,
        );
        thread::spawn(move || {
            let _ = reports.send(Report::Page(page, web::search(provider, &words, min, page)));
        });
    }

    /// Takes a report of a background thread into account.
    fn receive(&mut self, report: Report, show: &dyn Fn(&Path) -> Result<String>) {
        match report {
            Report::Page(page, Ok(hits)) => {
                self.loading = false;
                self.last_page = page;
                self.exhausted = hits.is_empty();
                self.append(hits);
            }
            Report::Page(_, Err(e)) => {
                self.loading = false;
                self.exhausted = true;
                self.status = format!("{e:#}");
            }
            Report::Details(index, details) => {
                if let Some(entry) = self.entries.get_mut(index) {
                    entry.details = details.into();
                }
            }
            Report::Thumbnail(index, thumbnail) => {
                if let Some(entry) = self.entries.get_mut(index) {
                    entry.thumbnail = thumbnail.into();
                }
                if self.preview.as_ref().is_some_and(|p| p.index == index) {
                    self.preview = None;
                }
            }
            Report::Original(index, image) => {
                if let Some(entry) = self.entries.get_mut(index) {
                    entry.original = Some(image.into());
                }
                if self.preview.as_ref().is_some_and(|p| p.index == index) {
                    self.preview = None;
                }
            }
            Report::Added(Ok(image), Then::Keep) => {
                self.status = format!("added {}", paths::tilde(&image));
                self.saving.library.push(image);
            }
            Report::Added(Ok(image), Then::Show) => {
                self.saving.library.push(image.clone());
                self.status = match show(&image) {
                    Ok(said) => format!("added and shown: {said}"),
                    Err(e) => format!("added {}, not shown: {e:#}", paths::tilde(&image)),
                };
            }
            Report::Added(Err(e), _) => self.status = format!("{e:#}"),
        }
    }

    /// Acts on `key`; false when it leaves the browser.
    fn key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        if self.renaming.is_some() {
            self.rename_key(key.code);
            return true;
        }
        let last = self.entries.len().saturating_sub(1);
        let selected = self.table.selected().unwrap_or(0);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Down | KeyCode::Char('j') => self.select(selected + 1),
            KeyCode::Up | KeyCode::Char('k') => self.select(selected.saturating_sub(1)),
            KeyCode::PageDown => self.select(selected + PAGE_STEP),
            KeyCode::PageUp => self.select(selected.saturating_sub(PAGE_STEP)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(last),
            KeyCode::Enter => self.add(Then::Keep, None),
            KeyCode::Char('s') => self.add(Then::Show, None),
            KeyCode::Char('r') => self.renaming = self.proposed_name(),
            KeyCode::Char('o') => self.open(|hit| hit.image.clone()),
            KeyCode::Char('p') => self.open(|hit| hit.page.clone()),
            _ => {}
        }
        true
    }

    /// The name proposed for the selected image: the next of its subject in
    /// the nomenclature of the library, else the name of its address.
    fn proposed_name(&self) -> Option<String> {
        let entry = self.selected()?;
        Some(
            library::suggest_name(&self.saving.library, self.words)
                .unwrap_or_else(|| web::suggested_name(&entry.hit.image)),
        )
    }

    /// Edits the name typed for the selected image: Enter adds it under that
    /// name, Escape gives up.
    fn rename_key(&mut self, code: KeyCode) {
        let Some(name) = self.renaming.as_mut() else {
            return;
        };
        match code {
            KeyCode::Char(c) => name.push(c),
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::Esc => self.renaming = None,
            KeyCode::Enter => {
                let name = self.renaming.take().unwrap_or_default();
                self.add(Then::Keep, Some(name));
            }
            _ => {}
        }
    }

    /// Selects the row at `index`, kept within the list, and loads more when
    /// it nears the end.
    fn select(&mut self, index: usize) {
        self.table
            .select(Some(index.min(self.entries.len().saturating_sub(1))));
        self.fetch_original();
        self.load_more();
    }

    /// The result selected.
    fn selected(&self) -> Option<&Entry> {
        self.entries.get(self.table.selected()?)
    }

    /// Downloads the selected image into the folder, in the background.
    /// Downloads the selected image into the folder, in the background: under
    /// `name` when one was typed and differs from the one suggested, else
    /// under the name of its address after the prefix.
    fn add(&mut self, then: Then, name: Option<String>) {
        let Some(entry) = self.selected() else {
            return;
        };
        let image = entry.hit.image.clone();
        let name = name.filter(|n| *n != web::suggested_name(&image));
        let (reports, folder, prefix) = (
            self.reports.clone(),
            self.saving.folder.clone(),
            self.saving.prefix.clone(),
        );
        self.status = format!("downloading {}…", entry.hit.site());
        thread::spawn(move || {
            let naming = match &name {
                Some(name) => Naming::Named(name),
                None => Naming::Prefix(&prefix),
            };
            let _ = reports.send(Report::Added(web::download(&image, &folder, naming), then));
        });
    }

    /// Opens the address `address` picks in the selected result, with the
    /// application macOS gives it.
    fn open(&mut self, address: fn(&Hit) -> String) {
        let Some(url) = self.selected().map(|e| address(&e.hit)) else {
            return;
        };
        self.status = match Command::new("open").arg(&url).status() {
            Ok(s) if s.success() => format!("opened {url}"),
            _ => format!("cannot open {url}"),
        };
    }

    /// Draws the browser.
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

    /// Draws the table of results.
    fn draw_table(&mut self, frame: &mut Frame, area: Rect) {
        let header = Row::new(["#", "size", "weight", "site", "title"])
            .style(Style::new().add_modifier(Modifier::BOLD));
        let rows = self.entries.iter().enumerate().map(|(n, e)| {
            let (size, weight) = columns(&e.details);
            Row::new([
                (n + 1).to_string(),
                size,
                weight,
                e.hit.site().to_string(),
                e.hit.title.clone(),
            ])
        });
        let more = match (self.loading, self.exhausted) {
            (true, _) => " · loading more…",
            (false, true) => " · no more",
            (false, false) => "",
        };
        let title = format!(
            " {} · {} · {}+ · {} images{more} ",
            self.words.join(" "),
            self.provider,
            self.min,
            self.entries.len()
        );
        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Length(11),
                Constraint::Length(8),
                Constraint::Length(18),
                Constraint::Fill(1),
            ],
        )
        .header(header)
        .block(Block::bordered().title(title))
        .row_highlight_style(Style::new().reversed());
        frame.render_stateful_widget(table, area, &mut self.table);
    }

    /// Draws the preview of the selected result, its title and its page.
    fn draw_side(&mut self, frame: &mut Frame, area: Rect, picker: &Picker) {
        let Some(index) = self.table.selected() else {
            return;
        };
        let quality = match self.entries[index].original {
            Some(Fetch::Ready(_)) => "full size",
            Some(Fetch::Failed) => "thumbnail, the image itself cannot be read",
            _ => "thumbnail, loading the image…",
        };
        let block = Block::bordered().title(format!(" preview · {quality} "));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [image_area, caption] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(3)]).areas(inner);
        if !self
            .preview
            .as_ref()
            .is_some_and(|p| p.index == index && p.area == image_area)
        {
            self.preview = Some(Preview {
                index,
                area: image_area,
                image: self.encode(index, image_area, picker),
            });
        }
        let entry = &self.entries[index];
        match (&self.preview, &entry.thumbnail) {
            (
                Some(Preview {
                    image: Some(image), ..
                }),
                _,
            ) => {
                frame.render_widget(Image::new(image), image_area);
            }
            (_, Fetch::Pending) => {
                frame.render_widget(Paragraph::new("loading…").dim(), image_area)
            }
            _ => frame.render_widget(Paragraph::new("no preview").dim(), image_area),
        }
        let caption_text = vec![
            Line::from(entry.hit.title.clone().bold()),
            Line::from(entry.hit.page.clone().dim()),
        ];
        frame.render_widget(
            Paragraph::new(caption_text).wrap(Wrap { trim: true }),
            caption,
        );
    }

    /// The image of the result at `index`, or its thumbnail until it comes,
    /// scaled to fill `area` and encoded for the terminal.
    fn encode(&self, index: usize, area: Rect, picker: &Picker) -> Option<Protocol> {
        let entry = self.entries.get(index)?;
        let image = match (&entry.original, &entry.thumbnail) {
            (Some(Fetch::Ready(original)), _) => original.clone(),
            (_, Fetch::Ready(bytes)) => image::load_from_memory(bytes).ok()?,
            _ => return None,
        };
        picker
            .new_protocol(
                image,
                Size::new(area.width, area.height),
                Resize::Scale(Some(FilterType::Triangle)),
            )
            .ok()
    }

    /// The line of keys, and what happened last.
    fn footer(&self) -> Line<'_> {
        if let Some(name) = &self.renaming {
            return Line::from(vec![
                Span::from("name: ").bold(),
                Span::from(format!("{name}▏  ")),
                Span::from("⏎").bold(),
                Span::from(" add  "),
                Span::from("esc").bold(),
                Span::from(" cancel"),
            ]);
        }
        let keys = [
            ("↑↓", "move"),
            ("⏎", "add"),
            ("r", "add as…"),
            ("s", "add and show"),
            ("o", "open image"),
            ("p", "open page"),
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

/// The size and weight columns of a result.
fn columns(details: &Fetch<Details>) -> (String, String) {
    match details {
        Fetch::Pending => ("…".into(), "…".into()),
        Fetch::Failed => ("?".into(), "?".into()),
        Fetch::Ready(d) => (
            format!("{}×{}", d.width, d.height),
            d.bytes.map_or("?".into(), web::human_size),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_columns_say_what_is_known_of_a_size() {
        assert_eq!(columns(&Fetch::Pending), ("…".into(), "…".into()));
        assert_eq!(columns(&Fetch::Failed), ("?".into(), "?".into()));
        let known = Details {
            width: 3840,
            height: 2160,
            bytes: Some(7_678_902),
        };
        assert_eq!(
            columns(&Fetch::Ready(known)),
            ("3840×2160".into(), "7.3 MB".into())
        );
        let weightless = Details {
            bytes: None,
            ..known
        };
        assert_eq!(columns(&Fetch::Ready(weightless)).1, "?");
    }

    #[test]
    fn a_missing_fetch_is_a_failure() {
        assert_eq!(Fetch::from(Some(1)), Fetch::Ready(1));
        assert_eq!(Fetch::<u8>::from(None), Fetch::Failed);
    }
}
