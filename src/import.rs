//! Background import worker. Parsing happens off the UI thread; results are
//! handed back through a channel and inserted into the library by the app.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::doc::load_document;
use crate::model::Document;

pub struct ImportResult {
    pub path: PathBuf,
    pub open_when_done: bool,
    pub result: Result<Document, String>,
}

pub struct Importer {
    sender: Sender<ImportResult>,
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
        let (sender, receiver) = channel();
        Self {
            sender,
            receiver,
            pending: 0,
        }
    }

    pub fn submit(&mut self, paths: Vec<PathBuf>, open_when_done: bool) {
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
            let sender = self.sender.clone();
            std::thread::spawn(move || {
                let result = load_document(&path).map_err(|error| error.to_string());
                let _ = sender.send(ImportResult {
                    path,
                    open_when_done: open,
                    result,
                });
            });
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

pub fn path_is_book(path: &Path) -> bool {
    path.is_file() && crate::util::supported_extension(path)
}
