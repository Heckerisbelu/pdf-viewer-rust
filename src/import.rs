//! Loads files on a background thread, asking for passwords when needed.

use crate::session::Session;
use eframe::egui;
use pdf_render::OpenError;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Purpose {
    Open,
    Insert { at: usize },
    Combine,
}

enum Outcome {
    Loaded(Box<Session>),
    Password { wrong: bool },
    Failed(String),
}

enum State {
    Loading(Receiver<Outcome>),
    Password { wrong: bool, input: String },
}

pub struct Import {
    pub purpose: Purpose,
    files: Vec<PathBuf>,
    done: Vec<Session>,
    state: State,
}

pub enum Step {
    Busy,
    /// Show the password prompt.
    Ask,
    Finished(Purpose, Vec<Session>),
    Failed(PathBuf, String),
}

fn load(ctx: &egui::Context, path: PathBuf, password: Option<String>) -> Receiver<Outcome> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let stamp = crate::session::stamp(&path); // before reading, to notice any later change
        let outcome = match std::fs::read(&path) {
            Err(e) => Outcome::Failed(match e.kind() {
                std::io::ErrorKind::NotFound => "The file no longer exists.".into(),
                std::io::ErrorKind::PermissionDenied => "Access to the file was denied.".into(),
                _ => e.to_string(),
            }),
            Ok(bytes) => match pdf_render::normalize(bytes, password.as_deref()) {
                Ok(n) => {
                    let mut s = Session::opened(n.editor, n.bytes, Some(path), stamp);
                    s.was_encrypted = n.was_encrypted;
                    s.read_only = n.changes_restricted;
                    s.no_printing = n.printing_restricted;
                    Outcome::Loaded(Box::new(s))
                }
                Err(OpenError::PasswordRequired) => Outcome::Password { wrong: false },
                Err(OpenError::WrongPassword) => Outcome::Password { wrong: true },
                Err(e) => Outcome::Failed(e.to_string()),
            },
        };
        let _ = tx.send(outcome);
        ctx.request_repaint();
    });
    rx
}

impl Import {
    /// `files` must not be empty.
    pub fn start(ctx: &egui::Context, purpose: Purpose, files: Vec<PathBuf>) -> Self {
        let state = State::Loading(load(ctx, files[0].clone(), None));
        Self { purpose, files, done: vec![], state }
    }

    fn file(&self) -> &PathBuf {
        &self.files[self.done.len()]
    }

    pub fn file_name(&self) -> String {
        self.file().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Password text and whether the previous attempt was wrong.
    pub fn password_prompt(&mut self) -> Option<(&mut String, bool)> {
        match &mut self.state {
            State::Password { wrong, input } => Some((input, *wrong)),
            State::Loading(_) => None,
        }
    }

    pub fn submit_password(&mut self, ctx: &egui::Context) {
        if let State::Password { input, .. } = &mut self.state {
            let password = std::mem::take(input);
            self.state = State::Loading(load(ctx, self.file().clone(), Some(password)));
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> Step {
        let State::Loading(rx) = &self.state else { return Step::Ask };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => Step::Busy,
            Err(TryRecvError::Disconnected) => {
                Step::Failed(self.file().clone(), "The file could not be read; it may be damaged.".into())
            }
            Ok(Outcome::Failed(m)) => Step::Failed(self.file().clone(), m),
            Ok(Outcome::Password { wrong }) => {
                self.state = State::Password { wrong, input: String::new() };
                Step::Ask
            }
            Ok(Outcome::Loaded(s)) => {
                if (s.read_only || s.no_printing) && self.purpose != Purpose::Open {
                    let m = "Its author does not allow its pages to be reused.";
                    return Step::Failed(self.file().clone(), m.into());
                }
                self.done.push(*s);
                if self.done.len() == self.files.len() {
                    return Step::Finished(self.purpose, std::mem::take(&mut self.done));
                }
                self.state = State::Loading(load(ctx, self.file().clone(), None));
                Step::Busy
            }
        }
    }
}
