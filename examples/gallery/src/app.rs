//! The window: state, messages, update, view.
//!
//! Deliberately thin. Everything that decides anything lives in
//! [`crate::pipeline`] and [`crate::color`]; this module moves their results
//! onto the screen and routes user input back. That split is what lets `--headless` exercise the same behaviour with no display.
//!
//! Work runs off the UI thread via [`iced::Task::perform`], one source at a
//! time, so a large RAW cannot freeze the window.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use iced::widget::{Space, button, column, container, image, row, rule, scrollable, slider, text};
use iced::{Alignment, Element, Fill, Length, Task, Theme};

use crate::pipeline::{self, RawSettings, Source};
use crate::render::{self, Preview};

/// Launch the window.
pub fn run(initial: Vec<PathBuf>) -> iced::Result {
    iced::application(
        move || {
            let state = State::default();
            let task = if initial.is_empty() {
                Task::none()
            } else {
                Task::done(Message::FilesChosen(initial.clone()))
            };
            (state, task)
        },
        State::update,
        State::view,
    )
    .title("rawshift gallery")
    // Annotated so the closure infers as higher-ranked over the borrow.
    .theme(|_state: &State| Theme::Dark)
    .run()
}

/// One decoded source.
#[derive(Debug, Clone)]
pub struct Row {
    source: Source,
    preview: Preview,
}

#[derive(Default)]
pub struct State {
    raw: RawSettings,
    rows: Vec<Row>,
    /// Paths still waiting to be processed, so the UI can show progress and
    /// stay responsive between them.
    queue: Vec<PathBuf>,
    /// Files that could not even be decoded, shown as their own placeholders.
    rejected: Vec<(PathBuf, String)>,
    /// The file the worker has, if it is running.
    in_flight: Option<InFlight>,
    banner: String,
}

/// The source being processed off-thread.
struct InFlight {
    path: PathBuf,
    /// Set when the user cleared or re-ran the list meanwhile. The worker cannot
    /// be stopped, so its result is dropped when it arrives.
    discard: bool,
}

/// What processing one source gave: its row, or the path and why it failed.
type Processed = Result<Row, (PathBuf, String)>;

#[derive(Debug, Clone)]
pub enum Message {
    Browse,
    FilesChosen(Vec<PathBuf>),
    /// One source finished processing off-thread.
    ///
    /// `Arc` because `Message` must be `Clone` while a row holds full decoded
    /// images — cloning those per message would copy the pixels.
    SourceDone(Arc<Processed>),
    Clear,
    Rerun,
    RawGamma(f32),
}

impl State {
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Browse => {
                return Task::perform(pick_files(), Message::FilesChosen);
            }
            Message::FilesChosen(paths) => {
                if paths.is_empty() {
                    return Task::none();
                }
                self.queue.extend(paths);
                return self.pump();
            }
            Message::SourceDone(result) => {
                // A result is stale once the list was emptied after it started.
                if !self.in_flight.take().is_some_and(|job| job.discard) {
                    match Arc::unwrap_or_clone(result) {
                        Ok(row) => self.rows.push(row),
                        Err(rejected) => self.rejected.push(rejected),
                    }
                }
                return self.pump();
            }
            Message::Clear => self.reset(),
            Message::Rerun => {
                let mut paths: Vec<PathBuf> = self
                    .rows
                    .iter()
                    .map(|r| r.source.path.clone())
                    .chain(self.rejected.iter().map(|(p, _)| p.clone()))
                    .collect();
                // The current source started with the old settings, so it runs
                // again, unless an earlier Clear or Re-run already dropped it.
                if let Some(job) = &self.in_flight
                    && !job.discard
                {
                    paths.push(job.path.clone());
                }
                paths.append(&mut self.queue);
                self.reset();
                self.queue = paths;
                return self.pump();
            }
            Message::RawGamma(gamma) => self.raw.gamma = gamma,
        }
        Task::none()
    }

    /// Empty the list, including the result of the source being processed.
    fn reset(&mut self) {
        self.rows.clear();
        self.rejected.clear();
        self.queue.clear();
        if let Some(job) = &mut self.in_flight {
            job.discard = true;
        }
    }

    /// Start the next queued file, if the worker is free.
    ///
    /// One at a time rather than a fan-out: RAW development is already
    /// internally parallel (rayon), and processing several large sources at
    /// once would compete for the same cores while making the UI's progress
    /// report meaningless.
    fn pump(&mut self) -> Task<Message> {
        if self.in_flight.is_some() || self.queue.is_empty() {
            return Task::none();
        }
        let path = self.queue.remove(0);
        let raw = self.raw;
        self.in_flight = Some(InFlight {
            path: path.clone(),
            discard: false,
        });
        Task::perform(on_worker(path, move |path| process(path, raw)), |result| {
            Message::SourceDone(Arc::new(result))
        })
    }

    fn view(&self) -> Element<'_, Message> {
        let banner = if self.banner.is_empty() {
            crate::backend_banner()
        } else {
            self.banner.clone()
        };

        let header = column![
            row![
                text("rawshift gallery").size(22),
                Space::new().width(Fill),
                button("Add images…").on_press(Message::Browse),
                button("Re-run").on_press(Message::Rerun),
                button("Clear").on_press(Message::Clear),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(banner).size(12),
        ]
        .spacing(4);

        let status = if self.in_flight.is_some() || !self.queue.is_empty() {
            text(format!("working… {} queued", self.queue.len())).size(12)
        } else if self.rows.is_empty() && self.rejected.is_empty() {
            text("No images loaded. Use “Add images…” to pick some.").size(13)
        } else {
            text(format!(
                "{} image(s), {} rejected",
                self.rows.len(),
                self.rejected.len()
            ))
            .size(12)
        };

        let body = row![
            container(scrollable(self.settings_panel()).height(Fill))
                .width(Length::Fixed(320.0))
                .padding(8),
            rule::vertical(1),
            container(scrollable(self.results()).height(Fill).width(Fill)).padding(8),
        ];

        column![
            container(header).padding(10),
            rule::horizontal(1),
            container(status).padding([4, 10]),
            body,
        ]
        .into()
    }

    fn settings_panel(&self) -> Element<'_, Message> {
        column![
            text("RAW development").size(16),
            row![
                text(format!("gamma {:.2}", self.raw.gamma)).size(12),
                Space::new().width(Fill),
                slider(1.0..=3.0, self.raw.gamma, Message::RawGamma).step(0.05_f32),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(6)
        .into()
    }

    fn results(&self) -> Element<'_, Message> {
        let mut out = column![].spacing(16);

        for (path, error) in &self.rejected {
            out = out.push(placeholder_card(
                &format!("{}", path.display()),
                error,
                240.0,
            ));
        }

        for row_data in &self.rows {
            out = out.push(self.result_row(row_data));
        }

        out.into()
    }

    fn result_row<'a>(&'a self, row_data: &'a Row) -> Element<'a, Message> {
        let mut details = column![text(crate::headless::summarise(&row_data.source)).size(12)];
        for (key, value) in crate::color::describe(&row_data.preview.report) {
            details = details.push(text(format!("{key}: {value}")).size(11));
        }

        column![
            text(row_data.source.name()).size(15),
            row![
                image(row_data.preview.handle.clone())
                    .width(Length::Fixed(360.0))
                    .height(Length::Fixed(270.0)),
                details.spacing(3),
            ]
            .spacing(10),
        ]
        .spacing(4)
        .into()
    }
}

/// The empty image placeholder carrying an error message.
fn placeholder_card<'a>(title: &str, error: &str, height: f32) -> Element<'a, Message> {
    column![
        text(title.to_owned()).size(11),
        container(
            container(text(error.to_owned()).size(11))
                .padding(8)
                .center_x(Fill)
                .center_y(Fill)
        )
        .width(Length::Fixed(220.0))
        .height(Length::Fixed(height))
        .style(container::bordered_box),
    ]
    .spacing(3)
    .into()
}

/// Run `work` for one source on a blocking worker.
///
/// A panic becomes an error under the source's own path, so the user sees which
/// file caused it and Re-run tries that file again.
async fn on_worker(
    path: PathBuf,
    work: impl FnOnce(&Path) -> Processed + Send + 'static,
) -> Processed {
    let source = path.clone();
    tokio::task::spawn_blocking(move || work(&source))
        .await
        .unwrap_or_else(|e| Err((path, format!("worker panicked: {e}"))))
}

/// Decode one source and build its preview.
///
/// Runs on a blocking worker; returns everything the UI needs so the update
/// handler does no image work of its own.
fn process(path: &Path, raw: RawSettings) -> Processed {
    let source = pipeline::load_source(path, raw).map_err(|e| (path.to_path_buf(), e))?;
    Ok(Row {
        preview: render::preview(&source.image, &source.metadata),
        source,
    })
}

/// The native file picker.
async fn pick_files() -> Vec<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose images")
        .pick_files()
        .await
        .map(|files| files.into_iter().map(|f| f.path().to_path_buf()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::TestDir;

    #[test]
    fn clear_empties_every_collection() {
        let mut state = State::default();
        state.rejected.push((PathBuf::from("a"), "bad".into()));
        state.queue.push(PathBuf::from("b"));
        let _ = state.update(Message::Clear);
        assert!(state.rejected.is_empty());
        assert!(state.queue.is_empty());
        assert!(state.rows.is_empty());
    }

    /// Does what the worker does with the source in flight, and delivers it.
    /// The tasks that `update` returns are dropped, so nothing else runs.
    fn finish_current(state: &mut State) {
        let path = state.in_flight.as_ref().expect("busy").path.clone();
        let result = process(&path, state.raw);
        let _ = state.update(Message::SourceDone(Arc::new(result)));
    }

    fn row_paths(state: &State) -> Vec<PathBuf> {
        state.rows.iter().map(|r| r.source.path.clone()).collect()
    }

    fn current(state: &State) -> Option<&Path> {
        state.in_flight.as_ref().map(|job| job.path.as_path())
    }

    #[test]
    fn queued_files_run_one_at_a_time() {
        let dir = TestDir::new("queue");
        let (a, b) = (dir.write_png("a.png"), dir.write("b.png", b"broken"));
        let mut state = State::default();
        let _ = state.update(Message::FilesChosen(vec![a.clone(), b.clone()]));
        assert_eq!(current(&state), Some(a.as_path()));
        assert_eq!(state.queue, std::slice::from_ref(&b));

        finish_current(&mut state);
        assert_eq!(row_paths(&state), [a]);
        assert_eq!(current(&state), Some(b.as_path()));

        finish_current(&mut state);
        assert_eq!(state.rejected.len(), 1);
        assert_eq!(state.rejected[0].0, b);
        assert!(state.in_flight.is_none() && state.queue.is_empty());
    }

    #[test]
    fn a_row_has_a_preview_of_its_source() {
        let dir = TestDir::new("previews");
        let row = process(&dir.write_png("a.png"), RawSettings::default()).expect("it loads");
        assert_eq!(
            (row.source.image.width(), row.source.image.height()),
            (4, 4)
        );
        assert!(matches!(
            row.preview.handle,
            image::Handle::Rgba {
                width: 4,
                height: 4,
                ..
            }
        ));
    }

    #[test]
    fn rerun_while_busy_keeps_every_file() {
        let dir = TestDir::new("rerun");
        let paths = ["a.png", "b.png", "c.png"].map(|name| dir.write_png(name));
        let mut state = State::default();
        let _ = state.update(Message::FilesChosen(paths.to_vec()));
        finish_current(&mut state);

        // `a` is done, `b` is in flight, and `c` waits. Pressing it twice must
        // not queue `b` twice.
        let _ = state.update(Message::Rerun);
        let _ = state.update(Message::Rerun);
        assert_eq!(state.queue, paths);

        // The result with the old settings is dropped, and `b` runs again.
        finish_current(&mut state);
        assert!(state.rows.is_empty());
        for _ in &paths {
            finish_current(&mut state);
        }
        assert_eq!(row_paths(&state), paths);
        assert!(state.in_flight.is_none());
    }

    #[test]
    fn clear_while_busy_drops_the_result() {
        let dir = TestDir::new("clear");
        let mut state = State::default();
        let _ = state.update(Message::FilesChosen(vec![dir.write_png("a.png")]));

        let _ = state.update(Message::Clear);
        // A file chosen meanwhile is not part of what was cleared.
        let next = dir.write_png("next.png");
        let _ = state.update(Message::FilesChosen(vec![next.clone()]));

        finish_current(&mut state);
        assert!(state.rows.is_empty() && state.rejected.is_empty());
        finish_current(&mut state);
        assert_eq!(row_paths(&state), [next]);
    }

    #[test]
    fn a_worker_panic_is_reported_under_the_source() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime starts");
        let path = PathBuf::from("photo.dng");
        let result = runtime.block_on(on_worker(path.clone(), |_| panic!("decoder bug")));
        let (reported, error) = result.expect_err("a panic is a failure");
        assert_eq!(reported, path);
        assert!(error.contains("worker panicked"), "got: {error}");
    }
}
