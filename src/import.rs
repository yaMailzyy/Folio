//! Background import worker. Parsing happens off the UI thread; results are
//! handed back through a channel and inserted into the library by the app.
//!
//! A small fixed pool keeps memory bounded when a reader drops an entire
//! folder onto the window. Previously one OS thread (and one full document
//! parse) was started per file, which could exhaust RAM on large imports.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::doc::load_document;
use crate::model::Document;

/// Parsing is CPU and allocation heavy, so two workers are enough to keep the
/// pipeline busy without letting many books decompress at the same time.
const IMPORT_WORKERS: usize = 2;

pub struct ImportResult {
    pub path: PathBuf,
    pub open_when_done: bool,
    pub result: Result<Document, String>,
}

struct ImportJob {
    path: PathBuf,
    open_when_done: bool,
}

pub struct Importer {
    jobs: Option<Sender<ImportJob>>,
    result_sender: Sender<ImportResult>,
    receiver: Receiver<ImportResult>,
    pub pending: usize,
}

impl Default for Importer {
    fn default() -> Self {
        Self::new()
    }
}

impl Importer {
    pub fn new() -> Self {
        let (result_sender, receiver) = channel::<ImportResult>();
        Self {
            jobs: None,
            result_sender,
            receiver,
            pending: 0,
        }
    }

    fn start_workers(&mut self) {
        if self.jobs.is_some() {
            return;
        }
        let (job_sender, job_receiver) = channel::<ImportJob>();
        let job_receiver = Arc::new(Mutex::new(job_receiver));
        let mut started = 0;
        for index in 0..IMPORT_WORKERS {
            let job_receiver = Arc::clone(&job_receiver);
            let result_sender = self.result_sender.clone();
            if std::thread::Builder::new()
                .name(format!("folio-import-{index}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let guard = match job_receiver.lock() {
                                Ok(guard) => guard,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            guard.recv()
                        };
                        let Ok(job) = job else {
                            break;
                        };
                        let result = load_document(&job.path).map_err(|error| error.to_string());
                        if result_sender
                            .send(ImportResult {
                                path: job.path,
                                open_when_done: job.open_when_done,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .is_ok()
            {
                started += 1;
            }
        }
        if started > 0 {
            self.jobs = Some(job_sender);
        }
    }

    pub fn submit(&mut self, paths: Vec<PathBuf>, open_when_done: bool) {
        self.start_workers();
        let Some(jobs) = &self.jobs else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        for path in paths {
            if !path.is_file() || !crate::util::supported_extension(&path) {
                continue;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            // Opening the first dropped/imported file is the friendly default.
            let open = open_when_done && self.pending == 0;
            self.pending += 1;
            if jobs
                .send(ImportJob {
                    path,
                    open_when_done: open,
                })
                .is_err()
            {
                self.pending = self.pending.saturating_sub(1);
            }
        }
    }

    pub fn poll(&mut self) -> Vec<ImportResult> {
        let mut results = Vec::new();
        while let Ok(result) = self.receiver.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            results.push(result);
        }
        results
    }

    pub fn is_empty(&self) -> bool {
        self.pending == 0
    }
}

pub fn pick_files() -> Vec<PathBuf> {
    let files = rfd::FileDialog::new()
        .add_filter(
            "Books",
            &[
                "epub", "pdf", "fb2", "txt", "md", "markdown", "html", "htm", "xhtml",
            ],
        )
        .add_filter("All files", &["*"])
        .pick_files();
    files.unwrap_or_default()
}

pub fn pick_font() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("Fonts", &["ttf", "otf", "ttc", "otc"])
        .add_filter("All files", &["*"])
        .pick_file()
}

pub fn path_is_book(path: &Path) -> bool {
    path.is_file() && crate::util::supported_extension(path)
}
