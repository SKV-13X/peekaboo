//! File and app icons, fetched in the background and kept while they're useful.

use std::collections::HashMap;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::Duration;

use crate::app::{post, Ev};
use crate::gfx::Bmp;
use crate::pixels::Pixels;
use crate::sys;

#[derive(Default)]
pub struct Images {
    have: HashMap<String, Option<Bmp>>,
    worker: Option<Sender<(String, Job)>>,
}

enum Job {
    Icon(String, i32),
    Thumb(String, i32),
    Picture(String, u32),
}

impl Images {
    /// The icon Explorer shows for a file, folder, program or `shell:` name.
    pub fn icon(&mut self, path: &str, size: i32) -> Option<Bmp> {
        self.get(format!("i{size}:{path}"), || Job::Icon(path.into(), size))
    }
    /// A preview of a file, or its icon if it has none.
    pub fn thumb(&mut self, path: &str, size: i32) -> Option<Bmp> {
        self.get(format!("t{size}:{path}"), || Job::Thumb(path.into(), size))
    }
    /// A picture file, shrunk to at most `size`.
    pub fn picture(&mut self, path: &str, size: u32) -> Option<Bmp> {
        self.get(format!("p{size}:{path}"), || Job::Picture(path.into(), size))
    }

    fn get(&mut self, key: String, job: impl FnOnce() -> Job) -> Option<Bmp> {
        if let Some(b) = self.have.get(&key) {
            return b.clone();
        }
        if self.have.len() > 160 {
            self.have.clear();
        }
        self.have.insert(key.clone(), None);
        let mut work = (key, job());
        if let Some(w) = &self.worker {
            match w.send(work) {
                Ok(()) => return None,
                Err(e) => work = e.0, // the worker had gone home
            }
        }
        let (tx, rx) = channel::<(String, Job)>();
        let _ = tx.send(work);
        self.worker = Some(tx);
        std::thread::spawn(move || {
            let _com = sys::Com::sta();
            loop {
                match rx.recv_timeout(Duration::from_secs(8)) {
                    Ok((key, job)) => {
                        let px = match job {
                            Job::Icon(p, s) => Pixels::shell(&p, s, false),
                            Job::Thumb(p, s) => Pixels::shell(&p, s, true),
                            Job::Picture(p, s) => Pixels::open(&p, s),
                        };
                        post(Ev::Image(key, px));
                    }
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        None
    }

    pub fn arrived(&mut self, key: String, b: Option<Bmp>) {
        self.have.insert(key, b);
    }

    /// Lets go of pictures once a big window closes.
    pub fn trim(&mut self) {
        self.have.retain(|k, _| k.starts_with('i'));
    }
}
